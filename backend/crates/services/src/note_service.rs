// backend/crates/services/src/note_service.rs

//! The notes of a challenge: listing, reading, writing, changing, tagging and
//! deleting them.
//!
//! Everyone who sees the workspace reads its notes. A Member writes some, and
//! only its author changes a note or its tags, an Admin included: there is no
//! history, so what someone else rewrote would be lost without a trace. An
//! Admin may delete one, which the feed records.
//!
//! Access is resolved as in `challenge_service`, whose `open_write` and
//! `locked_challenge` every write here goes through. The lock on the challenge
//! is what the rest leans on: writes on the notes of one challenge pass one at
//! a time, which holds the quota and the revisions, and a deletion of the
//! challenge in flight makes them find nothing. So nothing locks a note's own
//! row, and nothing may write one without that lock. The order of the locks is
//! in `docs/security-invariants.md`, "The locks of a challenge are taken in one
//! order".
//!
//! Refusals come in this order: the workspace (404), the role (403), an
//! archived workspace (409), the input (422), the challenge (404), the note
//! (404), whose it is (403), and last its revision (409) or, for a creation,
//! the quota (422). The end of the event refuses nothing here: notes are
//! progress, not metadata.
//!
//! A title or a body goes nowhere but the row and the response: not to the
//! feed, not to an error, not to a log line.

use std::collections::{BTreeSet, HashMap};

use domain::dto::note::{
    CreateNoteInput, NoteHead, NotePage, NoteResponse, NoteSummary, UpdateNoteInput,
};
use domain::dto::team::TeamRole;
use domain::entities::{challenge_note_tags, challenge_notes, challenges, tags, workspaces};
use domain::text::normalize_display_name;
use sea_orm::sea_query::{Expr, Func};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait,
    DatabaseConnection, DatabaseTransaction, DbErr, EntityTrait, PaginatorTrait, QueryFilter,
    QuerySelect, QueryTrait, TransactionTrait,
};
use uuid::Uuid;

use crate::activity_service::{self, ActivityEvent};
use crate::challenge_service::{self, ChallengeError, Scope};
use crate::page_cursor::{self, InvalidCursor, TimeCursor};
use crate::people;
use crate::quotas::{MAX_NOTES_PER_CHALLENGE, MAX_TAGS_PER_NOTE};
use crate::revision::{self, RevisionError};
use crate::tag_service::{self, TagSetError};

// The bounds of the `ck_challenge_notes_*` checks, in characters. Checked here
// too, so that a caller that skipped the route's validation gets a 422.
const TITLE_MAX_CHARS: usize = 200;
const BODY_MAX_CHARS: usize = 100_000;

/// The HTTP answer each variant is meant for is noted on it; the routes do the
/// mapping. None holds anything of the note's text.
#[derive(Debug, thiserror::Error)]
pub enum NoteError {
    /// 500, as `AppError::Db` answers it: the driver's message is logged,
    /// through `log_error::brief`, never returned.
    #[error(transparent)]
    Db(#[from] DbErr),

    /// As the challenge routes answer it: the workspace (404, 409), the role
    /// (403) and the challenge (404).
    #[error(transparent)]
    Challenge(#[from] ChallengeError),

    /// 422 for a tag the workspace cannot use, or too many of them; 500 for a
    /// failed query.
    #[error(transparent)]
    Tags(#[from] TagSetError),

    /// 404: no note of that id on this challenge. The same for a note of
    /// another challenge, of another workspace, and for an unknown id.
    #[error("note not found")]
    NoteNotFound,

    /// 403, as `not_note_author` rather than `insufficient_role`: no role
    /// would allow it.
    #[error("only the author changes a note")]
    NotAuthor,

    /// 409, both variants; see `RevisionError`.
    #[error(transparent)]
    Revision(#[from] RevisionError),

    /// 422, as `invalid_note_title`: no visible character, a control or a
    /// bidirectional control, or past 200 characters.
    #[error("title has no visible character, holds a control character, or is too long")]
    InvalidTitle,

    /// 422, as `note_body_too_long`.
    #[error("body is longer than 100000 characters")]
    BodyTooLong,

    /// 422, as `invalid_note_body`: U+0000, which Postgres text cannot hold.
    #[error("body holds a NUL character")]
    InvalidBody,

    /// 422, as `invalid_cursor`.
    #[error(transparent)]
    InvalidCursor(#[from] InvalidCursor),

    /// 422, as `note_quota_reached`: waiting does not help, deleting does.
    #[error("the challenge has as many notes as it may")]
    NoteQuotaReached,

    /// 500: a stored kind this code does not know, or a tag of another
    /// workspace on the note. One such note fails the whole list: the services
    /// cannot write it, so it is an incident, not a tag to leave out.
    #[error("note {0} has an unrecognized kind, or a foreign tag")]
    DataIntegrity(Uuid),
}

fn title_of(raw: &str) -> Result<String, NoteError> {
    normalize_display_name(raw, TITLE_MAX_CHARS).ok_or(NoteError::InvalidTitle)
}

/// Markdown, stored as written: neither trimmed nor its line ends converted,
/// and empty when it is. Only U+0000 is refused in it. Terminal escapes,
/// bidirectional controls and HTML go through, so whoever renders a body
/// sanitises it.
fn body_of(raw: String) -> Result<String, NoteError> {
    if raw.chars().count() > BODY_MAX_CHARS {
        return Err(NoteError::BodyTooLong);
    }
    if raw.contains('\0') {
        return Err(NoteError::InvalidBody);
    }
    Ok(raw)
}

/// How many notes each of `challenges` has, in one query however many they
/// are; one that has none is absent, and reads as 0.
///
/// Checks no access, which is why it takes challenges and not ids: whoever
/// holds one has read it through an operation that does.
pub async fn count_notes<C: ConnectionTrait>(
    conn: &C,
    challenges: &[challenges::Model],
) -> Result<HashMap<Uuid, u64>, DbErr> {
    let counts: Vec<(Uuid, i64)> = challenge_notes::Entity::find()
        .select_only()
        .column(challenge_notes::Column::ChallengeId)
        .column_as(challenge_notes::Column::Id.count(), "count")
        .filter(
            challenge_notes::Column::ChallengeId
                .is_in(challenges.iter().map(|challenge| challenge.id)),
        )
        .group_by(challenge_notes::Column::ChallengeId)
        .into_tuple()
        .all(conn)
        .await?;
    Ok(counts
        .into_iter()
        .map(|(challenge_id, count)| (challenge_id, count.unsigned_abs()))
        .collect())
}

/// Who wrote each note of a challenge, one entry a note, `None` once the
/// account is gone. For its deletion, under the challenge's lock.
pub(crate) async fn note_authors(
    txn: &DatabaseTransaction,
    challenge_id: Uuid,
) -> Result<Vec<Option<Uuid>>, DbErr> {
    challenge_notes::Entity::find()
        .select_only()
        .column(challenge_notes::Column::AuthorId)
        .filter(challenge_notes::Column::ChallengeId.eq(challenge_id))
        .into_tuple()
        .all(txn)
        .await
}

/// The tags each of these notes carries, by slug; one that has none is absent.
/// Not filtered by workspace: a tag of another one is refused by the response,
/// not left out in silence.
async fn load_tags<C: ConnectionTrait>(
    conn: &C,
    note_ids: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, Vec<tags::Model>>, DbErr> {
    let links = challenge_note_tags::Entity::find()
        .filter(challenge_note_tags::Column::NoteId.is_in(note_ids))
        .find_also_related(tags::Entity)
        .all(conn)
        .await?;

    let mut by_note: HashMap<Uuid, Vec<tags::Model>> = HashMap::new();
    for (link, tag) in links {
        by_note.entry(link.note_id).or_default().extend(tag);
    }
    for tags in by_note.values_mut() {
        tag_service::sort_by_slug(tags);
    }
    Ok(by_note)
}

/// The response of one note. In a write, built before the commit: one that
/// cannot be shown is then not written either.
async fn respond<C: ConnectionTrait>(
    conn: &C,
    note: challenge_notes::Model,
    challenge: &challenges::Model,
    workspace: &workspaces::Model,
) -> Result<NoteResponse, NoteError> {
    let id = note.id;
    let authors = people::load(conn, [note.author_id]).await?;
    let tags = load_tags(conn, [id]).await?.remove(&id).unwrap_or_default();
    NoteResponse::try_from_model(note, challenge, workspace, &authors, tags)
        .ok_or(NoteError::DataIntegrity(id))
}

/// The note of that id on `challenge`. Asked for in one query with both, so
/// that a note of anything else is no different from an unknown one.
async fn note_of<C: ConnectionTrait>(
    conn: &C,
    challenge: &challenges::Model,
    note_id: Uuid,
) -> Result<challenge_notes::Model, NoteError> {
    challenge_notes::Entity::find_by_id(note_id)
        .filter(challenge_notes::Column::ChallengeId.eq(challenge.id))
        .one(conn)
        .await?
        .ok_or(NoteError::NoteNotFound)
}

/// Notes on one page of `list_notes`. With the longest titles and excerpts and
/// every tag they may carry, a page is under 300 KiB: see the budget in
/// `work_slots`.
pub const NOTES_PER_PAGE: u64 = 50;

/// The notes of a challenge, newest first, a page at a time, with the start of
/// each body only: fifty whole ones would be some 20 MB. Any member.
pub async fn list_notes(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    cursor: Option<&str>,
) -> Result<NotePage, NoteError> {
    use challenge_notes::Column;

    let (workspace, challenge) =
        challenge_service::readable_challenge(db, workspace_id, actor_id, slug).await?;
    let notes = challenge_notes::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::ChallengeId,
            Column::AuthorId,
            Column::Kind,
            Column::Title,
            Column::Revision,
            Column::CreatedAt,
            Column::UpdatedAt,
        ])
        .expr_as(
            Func::cust("left")
                .arg(Expr::col(Column::Body))
                .arg(NoteSummary::START_CHARS),
            "start",
        )
        .filter(Column::ChallengeId.eq(challenge.id));
    let place = (Column::CreatedAt, Column::Id);
    let mut heads = page_cursor::latest_first(notes, place, cursor, NOTES_PER_PAGE)?
        .into_model::<NoteHead>()
        .all(db)
        .await?;
    let next_cursor = page_cursor::next_cursor(&mut heads, NOTES_PER_PAGE, |head| TimeCursor {
        at: head.created_at,
        id: head.id,
    });

    let authors = people::load(db, heads.iter().map(|head| head.author_id)).await?;
    let mut tags = load_tags(db, heads.iter().map(|head| head.id)).await?;
    let notes = heads
        .into_iter()
        .map(|head| {
            let id = head.id;
            let tags = tags.remove(&id).unwrap_or_default();
            NoteSummary::try_from_head(head, &challenge, &workspace, &authors, tags)
                .ok_or(NoteError::DataIntegrity(id))
        })
        .collect::<Result<_, _>>()?;
    Ok(NotePage { notes, next_cursor })
}

/// The bytes of a note's body, zero when there is no such note.
///
/// For what may be held in memory, before the body is read: it says nothing to
/// anyone, and checks nobody's access. `get_note` does.
pub async fn body_bytes(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    slug: &str,
    note_id: Uuid,
) -> Result<u64, NoteError> {
    let Ok(challenge) = challenge_service::challenge_by_slug(workspace_id, slug) else {
        return Ok(0);
    };
    let challenge = challenge
        .select_only()
        .column(challenges::Column::Id)
        .into_query();
    let bytes: Option<i32> = challenge_notes::Entity::find_by_id(note_id)
        .select_only()
        .expr(Expr::expr(
            Func::cust("octet_length").arg(Expr::col(challenge_notes::Column::Body)),
        ))
        .filter(challenge_notes::Column::ChallengeId.in_subquery(challenge))
        .into_tuple()
        .one(db)
        .await?;
    Ok(bytes.map_or(0, |bytes| u64::from(bytes.unsigned_abs())))
}

/// One note, whole. Any member.
pub async fn get_note(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    note_id: Uuid,
) -> Result<NoteResponse, NoteError> {
    let (workspace, challenge) =
        challenge_service::readable_challenge(db, workspace_id, actor_id, slug).await?;
    let note = note_of(db, &challenge, note_id).await?;
    respond(db, note, &challenge, &workspace).await
}

/// Writes a note on a challenge, at revision 1, by `actor_id`. Member and up,
/// after the event too.
pub async fn create_note(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    input: CreateNoteInput,
) -> Result<NoteResponse, NoteError> {
    let txn = db.begin().await?;
    let writer = challenge_service::open_write(&txn, workspace_id, actor_id).await?;
    let title = title_of(&input.title)?;
    let body = body_of(input.body)?;
    let (challenge, now) =
        challenge_service::locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    // Under the challenge's lock: a creation in flight has committed or gone.
    let count = challenge_notes::Entity::find()
        .filter(challenge_notes::Column::ChallengeId.eq(challenge.id))
        .count(&txn)
        .await?;
    if count >= MAX_NOTES_PER_CHALLENGE {
        return Err(NoteError::NoteQuotaReached);
    }

    let created = challenge_notes::ActiveModel {
        challenge_id: Set(challenge.id),
        author_id: Set(Some(actor_id)),
        kind: Set(input.kind.as_str().to_owned()),
        title: Set(title),
        body: Set(body),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::NoteAdded {
            note_id: created.id,
            challenge_id: challenge.id,
        },
    )
    .await?;

    let response = respond(&txn, created, &challenge, &writer.workspace).await?;
    txn.commit().await?;
    Ok(response)
}

/// Changes the title, the kind or the body of a note, from the revision the
/// caller read. Its author only, still a Member. The feed gets no line.
///
/// A change that is already what the note holds writes nothing and succeeds,
/// even from an older revision: there is nothing to erase, and a request sent
/// again after a lost answer is not a conflict. Any other change from another
/// revision than the current one is refused, and writes nothing.
pub async fn update_note(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    note_id: Uuid,
    input: UpdateNoteInput,
) -> Result<NoteResponse, NoteError> {
    let txn = db.begin().await?;
    let writer = challenge_service::open_write(&txn, workspace_id, actor_id).await?;
    let title = input.title.as_deref().map(title_of).transpose()?;
    let body = input.body.map(body_of).transpose()?;
    let kind = input.kind.map(|kind| kind.as_str().to_owned());
    let (challenge, now) =
        challenge_service::locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    // Read under the challenge's lock, as `revision` asks.
    let current = note_of(&txn, &challenge, note_id).await?;
    if current.author_id != Some(actor_id) {
        return Err(NoteError::NotAuthor);
    }

    let title = title.filter(|title| *title != current.title);
    let body = body.filter(|body| *body != current.body);
    let kind = kind.filter(|kind| *kind != current.kind);
    let note = if title.is_none() && body.is_none() && kind.is_none() {
        current
    } else {
        let mut patch = challenge_notes::ActiveModel {
            id: Unchanged(current.id),
            revision: Set(revision::next(current.revision, input.revision)?),
            updated_at: Set(now.into()),
            ..Default::default()
        };
        if let Some(title) = title {
            patch.title = Set(title);
        }
        if let Some(body) = body {
            patch.body = Set(body);
        }
        if let Some(kind) = kind {
            patch.kind = Set(kind);
        }
        patch.update(&txn).await?
    };

    let response = respond(&txn, note, &challenge, &writer.workspace).await?;
    txn.commit().await?;
    Ok(response)
}

/// Deletes a note, which the feed records whoever does it. Its author, still a
/// Member, or an Admin and up; with the author's account gone, only the
/// latter.
pub async fn delete_note(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    note_id: Uuid,
) -> Result<(), NoteError> {
    let txn = db.begin().await?;
    let writer = challenge_service::open_write(&txn, workspace_id, actor_id).await?;
    let (challenge, now) =
        challenge_service::locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;
    let note = note_of(&txn, &challenge, note_id).await?;
    if !writer.membership.satisfies(TeamRole::Admin) && note.author_id != Some(actor_id) {
        return Err(ChallengeError::InsufficientRole.into());
    }

    challenge_notes::Entity::delete_by_id(note.id)
        .exec(&txn)
        .await?;
    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::NoteDeleted {
            note_id: note.id,
            challenge_id: challenge.id,
            author_id: note.author_id,
        },
    )
    .await?;

    txn.commit().await?;
    Ok(())
}

/// Replaces the tags of a note with `tag_ids`, whatever their order and
/// repeats. Each must be a tag of the workspace or a system one. The note's
/// author only, still a Member.
///
/// The whole set is replaced: of two at once, the last one wins. A set that
/// changes nothing writes nothing. One that does moves `updated_at` and not
/// the revision, or sorting a note would make the text being edited stale. The
/// feed gets no line.
pub async fn set_note_tags(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    note_id: Uuid,
    tag_ids: &[Uuid],
) -> Result<NoteResponse, NoteError> {
    let txn = db.begin().await?;
    let writer = challenge_service::open_write(&txn, workspace_id, actor_id).await?;
    let wanted =
        tag_service::lock_usable_tags(&txn, &writer.workspace, tag_ids, MAX_TAGS_PER_NOTE).await?;
    let (challenge, now) =
        challenge_service::locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;
    let current = note_of(&txn, &challenge, note_id).await?;
    if current.author_id != Some(actor_id) {
        return Err(NoteError::NotAuthor);
    }

    let held: BTreeSet<Uuid> = challenge_note_tags::Entity::find()
        .filter(challenge_note_tags::Column::NoteId.eq(current.id))
        .all(&txn)
        .await?
        .into_iter()
        .map(|link| link.tag_id)
        .collect();
    let note = if held == wanted {
        current
    } else {
        let removed: Vec<Uuid> = held.difference(&wanted).copied().collect();
        if !removed.is_empty() {
            challenge_note_tags::Entity::delete_many()
                .filter(challenge_note_tags::Column::NoteId.eq(current.id))
                .filter(challenge_note_tags::Column::TagId.is_in(removed))
                .exec(&txn)
                .await?;
        }
        let added: Vec<_> = wanted
            .difference(&held)
            .map(|tag_id| challenge_note_tags::ActiveModel {
                note_id: Set(current.id),
                tag_id: Set(*tag_id),
            })
            .collect();
        if !added.is_empty() {
            challenge_note_tags::Entity::insert_many(added)
                .exec_without_returning(&txn)
                .await?;
        }
        challenge_notes::ActiveModel {
            id: Unchanged(current.id),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .update(&txn)
        .await?
    };

    let response = respond(&txn, note, &challenge, &writer.workspace).await?;
    txn.commit().await?;
    Ok(response)
}

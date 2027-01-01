// backend/crates/services/src/challenge_service.rs

//! Challenges: creation, reading, metadata, status, solve, assignment, tags
//! and deletion. Every write records its line in the workspace's feed, in its
//! own transaction.
//!
//! Every function resolves the caller's access itself through
//! `workspace_service`, rather than trusting a role handed in: a read through
//! `get_workspace_for_member_by_id`, a write through `lock_for_member`, on
//! the workspace row read `FOR SHARE` in the write's transaction, so that an
//! archive or a move of `ends_at` cannot land between the checks and the
//! commit. The routes check the same rule first for their 404 and 403; this
//! is the check that holds whoever calls.
//!
//! Refusals come in this order: the workspace (404, the same for a stranger,
//! an excluded member and an unknown id), the role (403), an archived
//! workspace (409), the input (422), the challenge (404), the end-of-event
//! lock on metadata (409), then what depends on the challenge: who created it,
//! then who wrote its notes, who sent its files and who solved it, for a
//! deletion (403); its
//! state (409), and only then who solved it (403), for an unsolve or a flag;
//! the assignee (404, 422) for an assignment. A creation has
//! no challenge to find, so its lock comes right after the archive, before
//! the input.
//!
//! The end-of-event lock freezes what the challenge asks and what it is worth.
//! Setting its tags or correcting its flag changes neither, so both stay open,
//! as progress does. A `challenge.updated` can therefore be dated after
//! `ends_at` on a workspace that locks: its only field is then `tags` or
//! `flag`. Correcting a flag writes neither who solved the challenge nor when,
//! so it cannot win points once the event is over.
//!
//! Every write takes one instant, once it holds its last lock (the
//! challenge's, or the workspace's for a creation): the end-of-event lock is
//! judged on it, and the row and its line in the feed are dated by it. Of two
//! writes on one challenge, the one that waited is thus dated after the other.
//!
//! The locks come in the order `docs/security-invariants.md` gives, "The locks
//! of a challenge are taken in one order".

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, SubsecRound, Utc};
use domain::dto::activity::ChallengeField;
use domain::dto::challenge::{
    CategoryResponse, ChallengeAssignee, ChallengeResponse, ChallengeStatus, CreateChallengeInput,
    OpenStatus, UpdateChallengeInput,
};
use domain::dto::person::Person;
use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{
    categories, challenge_assignments, challenge_tags, challenges, tags, users, workspaces,
};
use domain::flag::{Flag, FlagInput, InvalidFlag};
use domain::text::{holds_unsafe_control, normalize_display_name};
use sea_orm::sea_query::{LockType, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait,
    DatabaseConnection, DatabaseTransaction, DbErr, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Select, TransactionTrait,
};
use uuid::Uuid;

use crate::activity_service::{self, ActivityEvent};
use crate::attachment_service;
use crate::flag_cipher::{CipherError, FlagKeys};
use crate::note_service;
use crate::object_purge_service::{self, ObjectsToPurge};
use crate::page_cursor::InvalidCursor;
use crate::people;
use crate::quotas::{MAX_CHALLENGES_PER_WORKSPACE, MAX_TAGS_PER_CHALLENGE};
use crate::storage_service::ObjectStore;
use crate::tag_service::{self, TagSetError};
use crate::workspace_service::{self, WorkspaceError};
use crate::{permissions_service, slug_service, url};

// The bounds of the `ck_challenges_*` checks, which all count characters.
// Checked here too, so that a caller that skipped the route's validation gets
// a 422 rather than a check violation.
const NAME_MAX_CHARS: usize = 200;
const SLUG_MAX_CHARS: usize = 80;
const DESCRIPTION_MAX_CHARS: usize = 20_000;
const CONNECTION_INFO_MAX_CHARS: usize = 2_000;
const EXTERNAL_URL_MAX_CHARS: usize = 2_048;

/// The HTTP answer each variant is meant for is noted on it; the routes
/// do the mapping.
#[derive(Debug, thiserror::Error)]
pub enum ChallengeError {
    /// 500, as `AppError::Db` answers it: the driver's message is logged,
    /// never returned.
    #[error(transparent)]
    Db(#[from] DbErr),

    /// `WorkspaceNotFound` (404, for a stranger, an excluded member and an
    /// unknown workspace alike) and `Archived` (409), as the workspace routes
    /// answer them.
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),

    /// 500, both variants: a failed query, or a team workspace without its
    /// team, which `ck_workspaces_ownership` rules out.
    #[error(transparent)]
    Permissions(#[from] permissions_service::PermissionsError),

    /// 422 for a name that yields no slug or a reserved one, 500 once the
    /// draws are exhausted.
    #[error(transparent)]
    Slug(#[from] slug_service::SlugError),

    /// 422 for a tag the workspace cannot use, or too many of them; 500 for a
    /// failed query.
    #[error(transparent)]
    Tags(#[from] TagSetError),

    /// 404: no challenge of that slug in this workspace. Also a slug holding
    /// U+0000, which names none and which Postgres would refuse to compare.
    #[error("challenge not found")]
    ChallengeNotFound,

    /// 403: the caller is a member, below the role this needs.
    #[error("caller's role does not permit this action")]
    InsufficientRole,

    /// 403, as `challenge_has_others_notes`: a Member may delete the challenge
    /// they created, not what others wrote on it. Tells them nothing new, since
    /// they read those notes.
    #[error("the challenge holds notes of others")]
    NotesOfOthers,

    /// 403, as `challenge_has_others_attachments`: the same for a file.
    #[error("the challenge holds files of others")]
    AttachmentsOfOthers,

    /// 403, as `challenge_solved_by_other`: a Member may delete the challenge
    /// they created, not a solve of someone else, nor one whose solver's
    /// account is gone. Tells them nothing new either: the solver is shown.
    #[error("the challenge was solved by someone else")]
    SolvedByOther,

    /// 422, as `flag_too_long` or `invalid_flag`. Neither holds the flag.
    #[error(transparent)]
    Flag(#[from] InvalidFlag),

    /// 500: the flag could not be encrypted.
    #[error(transparent)]
    Cipher(#[from] CipherError),

    /// 409: the event has ended and the workspace locks challenge metadata.
    #[error("the event has ended and the workspace locks challenge metadata")]
    Locked,

    /// 422: no visible character, a control or a bidirectional control, or
    /// past 200 characters.
    #[error("name has no visible character, holds a control character, or is too long")]
    InvalidName,

    /// 422.
    #[error("points must be zero or more")]
    InvalidPoints,

    /// 422.
    #[error("description is longer than 20000 characters")]
    DescriptionTooLong,

    /// 422, as `invalid_description`: U+0000, which Postgres text cannot hold.
    #[error("description holds a NUL character")]
    InvalidDescription,

    /// 422.
    #[error("connection_info is longer than 2000 characters")]
    ConnectionInfoTooLong,

    /// 422, as `invalid_connection_info`: a control character other than a
    /// newline or a tab, or a bidirectional control.
    #[error("connection_info holds a control character or a bidirectional control")]
    InvalidConnectionInfo,

    /// 422.
    #[error("external_url is not an absolute http(s) URL of at most 2048 characters")]
    InvalidExternalUrl,

    /// 422.
    #[error("unknown category")]
    UnknownCategory,

    /// 503: the search ran out of time. Holds nothing of what was searched.
    #[error("the search took too long")]
    SearchTimeout,

    /// 422, as `invalid_cursor`.
    #[error(transparent)]
    InvalidCursor(#[from] InvalidCursor),

    /// 422, as `challenge_quota_reached`.
    #[error("the workspace has as many challenges as it may")]
    QuotaReached,

    /// 409.
    #[error("challenge is already solved")]
    AlreadySolved,

    /// 409.
    #[error("challenge is not solved")]
    NotSolved,

    /// 409: a solved challenge leaves `solved` only through unsolve, which
    /// clears who solved it, when, and the flag.
    #[error("a solved challenge changes status only through unsolve")]
    SolvedStatusLocked,

    /// 404, as `member_not_found`: not someone with access to this
    /// workspace, which says nothing on whether the account exists.
    #[error("no such member of this workspace")]
    AssigneeNotFound,

    /// 422: a viewer cannot work on a challenge.
    #[error("a viewer cannot be assigned")]
    AssigneeReadOnly,

    /// 500: a stored status or difficulty this code does not know, or a tag of
    /// another workspace on the challenge.
    #[error("challenge {0} has an unrecognized status or difficulty, or a foreign tag")]
    DataIntegrity(Uuid),

    /// 500: a line of the feed this code did not write.
    #[error("activity {0} does not read as an event of a challenge")]
    UnreadableActivity(Uuid),
}

/// What a write may change: metadata is frozen once the event has ended on a
/// workspace that locks it, progress (status, solve, flag, assignment, tags,
/// notes) is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Metadata,
    Progress,
}

/// What every write reads first, in its own transaction.
pub(crate) struct Writer {
    pub(crate) workspace: workspaces::Model,
    pub(crate) membership: Membership,
}

/// The checks every write makes first, in the documented order, on the
/// workspace row locked `FOR SHARE` for the rest of the transaction.
pub(crate) async fn open_write(
    txn: &DatabaseTransaction,
    workspace_id: Uuid,
    actor_id: Uuid,
) -> Result<Writer, ChallengeError> {
    let (workspace, membership) =
        workspace_service::lock_for_member(txn, workspace_id, actor_id).await?;
    if !membership.satisfies(TeamRole::Member) {
        return Err(ChallengeError::InsufficientRole);
    }
    workspace_service::ensure_writable(&workspace)?;

    Ok(Writer {
        workspace,
        membership,
    })
}

/// The instant of one operation, cut to the microsecond, the precision
/// Postgres stores: the value written is then exactly the value a later read
/// returns, whether a caller keeps it from here or from the row.
///
/// Taken once the operation holds its last lock, never before: by
/// `locked_challenge`, by `create_challenge` once the workspace is locked, and
/// by `tag_service` once it holds the workspace's catalogue.
pub(crate) fn operation_now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

/// Whether the workspace freezes challenge metadata at `now`: its setting is
/// on and its event has ended. The window is half open, so the lock starts at
/// `ends_at` itself, as the upsolve does.
fn is_locked(workspace: &workspaces::Model, now: DateTime<Utc>) -> bool {
    workspace.lock_after_end
        && workspace
            .ends_at
            .is_some_and(|end| now >= end.with_timezone(&Utc))
}

/// Refuses a metadata write at `now` on a workspace that is locked then.
fn ensure_unlocked(
    workspace: &workspaces::Model,
    now: DateTime<Utc>,
) -> Result<(), ChallengeError> {
    if is_locked(workspace, now) {
        return Err(ChallengeError::Locked);
    }
    Ok(())
}

/// The query for the challenge of that slug in that workspace, which every
/// operation but a creation starts from. Filtered by workspace, so a slug
/// from another one is not found here. A slug holding U+0000 is refused
/// before the query: no stored slug holds one, and Postgres would answer an
/// error rather than nothing.
pub(crate) fn challenge_by_slug(
    workspace_id: Uuid,
    slug: &str,
) -> Result<Select<challenges::Entity>, ChallengeError> {
    if slug.contains('\0') {
        return Err(ChallengeError::ChallengeNotFound);
    }
    Ok(challenges::Entity::find()
        .filter(challenges::Column::WorkspaceId.eq(workspace_id))
        .filter(challenges::Column::Slug.eq(slug)))
}

/// The challenge of that slug in `workspace`, its row locked for the rest of
/// the transaction, and the instant of the operation. Every write on an
/// existing challenge goes through it, assignments and notes included: a
/// deletion in flight then makes them wait and find nothing, instead of failing
/// on the foreign key.
///
/// The instant is taken here, after the wait, so that no caller can date an
/// operation before the one it waited for. A metadata write is checked
/// against the end-of-event lock at that same instant.
pub(crate) async fn locked_challenge(
    txn: &DatabaseTransaction,
    workspace: &workspaces::Model,
    slug: &str,
    scope: Scope,
) -> Result<(challenges::Model, DateTime<Utc>), ChallengeError> {
    let challenge = challenge_by_slug(workspace.id, slug)?
        .lock(LockType::NoKeyUpdate)
        .one(txn)
        .await?
        .ok_or(ChallengeError::ChallengeNotFound)?;

    let now = operation_now();
    if scope == Scope::Metadata {
        ensure_unlocked(workspace, now)?;
    }
    Ok((challenge, now))
}

/// The challenge of that slug and its workspace, for any member, archived or
/// not. What every read hanging off a challenge starts from.
pub(crate) async fn readable_challenge(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
) -> Result<(workspaces::Model, challenges::Model), ChallengeError> {
    let (workspace, _) =
        workspace_service::get_workspace_for_member_by_id(db, workspace_id, actor_id).await?;
    let challenge = challenge_by_slug(workspace_id, slug)?
        .one(db)
        .await?
        .ok_or(ChallengeError::ChallengeNotFound)?;
    Ok((workspace, challenge))
}

/// Who is assigned and still has access, in the order they were.
///
/// Losing one's access leaves the row where it is, so that whoever comes back
/// finds their assignments. It is only not shown: a workspace does not name
/// who is no longer there as working in it.
async fn load_assignees<C: ConnectionTrait>(
    conn: &C,
    workspace: &workspaces::Model,
    challenge_id: Uuid,
) -> Result<Vec<ChallengeAssignee>, ChallengeError> {
    let rows = challenge_assignments::Entity::find()
        .filter(challenge_assignments::Column::ChallengeId.eq(challenge_id))
        .find_also_related(users::Entity)
        .order_by_asc(challenge_assignments::Column::AssignedAt)
        .all(conn)
        .await?;
    let assigned = rows.iter().map(|(assignment, _)| assignment.user_id);
    let present = permissions_service::with_access(conn, workspace, assigned).await?;

    Ok(rows
        .into_iter()
        .filter(|(assignment, _)| present.contains(&assignment.user_id))
        .filter_map(|(assignment, user)| {
            user.map(|user| ChallengeAssignee {
                user_id: user.id,
                handle: user.username,
                first_name: user.first_name.unwrap_or_default(),
                last_name: user.last_name.unwrap_or_default(),
                avatar_version: user.avatar_version,
                assigned_at: assignment.assigned_at.into(),
            })
        })
        .collect())
}

/// The tags a challenge carries, by slug. Not filtered by workspace: a tag of
/// another one is refused by `respond`, not left out in silence.
async fn load_tags<C: ConnectionTrait>(
    conn: &C,
    challenge_id: Uuid,
) -> Result<Vec<tags::Model>, DbErr> {
    let mut tags: Vec<tags::Model> = challenge_tags::Entity::find()
        .filter(challenge_tags::Column::ChallengeId.eq(challenge_id))
        .find_also_related(tags::Entity)
        .all(conn)
        .await?
        .into_iter()
        .filter_map(|(_, tag)| tag)
        .collect();
    tag_service::sort_by_slug(&mut tags);
    Ok(tags)
}

/// What a challenge's response needs beside its row.
struct Relations {
    /// The creator and the solver.
    people: HashMap<Uuid, Person>,
    assignees: Vec<ChallengeAssignee>,
    tags: Vec<tags::Model>,
    note_count: u64,
    attachment_count: u64,
}

async fn load_relations<C: ConnectionTrait>(
    conn: &C,
    workspace: &workspaces::Model,
    challenge: &challenges::Model,
) -> Result<Relations, ChallengeError> {
    let one = &[challenge.id];
    let notes = note_service::count_notes(conn, one).await?;
    let attachments = attachment_service::count_attachments(conn, one).await?;
    Ok(Relations {
        people: people::load(conn, [challenge.created_by, challenge.solved_by]).await?,
        assignees: load_assignees(conn, workspace, challenge.id).await?,
        tags: load_tags(conn, challenge.id).await?,
        note_count: notes.get(&challenge.id).copied().unwrap_or_default(),
        attachment_count: attachments.get(&challenge.id).copied().unwrap_or_default(),
    })
}

fn respond(
    model: challenges::Model,
    workspace: &workspaces::Model,
    relations: Relations,
) -> Result<ChallengeResponse, ChallengeError> {
    let id = model.id;
    let Relations {
        people,
        assignees,
        tags,
        note_count,
        attachment_count,
    } = relations;
    ChallengeResponse::try_from_model(
        model,
        workspace,
        &people,
        assignees,
        tags,
        note_count,
        attachment_count,
    )
    .ok_or(ChallengeError::DataIntegrity(id))
}

fn status_of(model: &challenges::Model) -> Result<ChallengeStatus, ChallengeError> {
    ChallengeStatus::parse(&model.status).ok_or(ChallengeError::DataIntegrity(model.id))
}

fn name_of(raw: &str) -> Result<String, ChallengeError> {
    normalize_display_name(raw, NAME_MAX_CHARS).ok_or(ChallengeError::InvalidName)
}

fn points_of(points: i32) -> Result<i32, ChallengeError> {
    if points < 0 {
        return Err(ChallengeError::InvalidPoints);
    }
    Ok(points)
}

/// Markdown, stored as written so that an indented block keeps its
/// indentation; text that is blank reads as none. Only U+0000 is refused in
/// it: Postgres text cannot hold one.
fn description_of(raw: Option<String>) -> Result<Option<String>, ChallengeError> {
    let Some(text) = raw.filter(|text| !text.trim().is_empty()) else {
        return Ok(None);
    };
    if text.chars().count() > DESCRIPTION_MAX_CHARS {
        return Err(ChallengeError::DescriptionTooLong);
    }
    if text.contains('\0') {
        return Err(ChallengeError::InvalidDescription);
    }
    Ok(Some(text))
}

/// A host and port, an `nc` line, a command: trimmed, blank reads as none.
/// Meant to be pasted into a terminal, so refused with anything there that
/// acts without showing (see `holds_unsafe_control`). Text typed on Windows
/// comes with CRLF line ends, turned into LF first.
fn connection_info_of(raw: Option<String>) -> Result<Option<String>, ChallengeError> {
    let Some(text) = raw
        .map(|text| text.replace("\r\n", "\n").trim().to_owned())
        .filter(|text| !text.is_empty())
    else {
        return Ok(None);
    };
    if text.chars().count() > CONNECTION_INFO_MAX_CHARS {
        return Err(ChallengeError::ConnectionInfoTooLong);
    }
    if holds_unsafe_control(&text) {
        return Err(ChallengeError::InvalidConnectionInfo);
    }
    Ok(Some(text))
}

/// The flag typed, if any; blank reads as none.
fn flag_of(input: Option<FlagInput>) -> Result<Option<Flag>, InvalidFlag> {
    input.as_ref().map_or(Ok(None), Flag::parse)
}

/// The normalised form `ck_challenges_external_url` admits; blank reads as
/// none.
fn external_url_of(raw: Option<String>) -> Result<Option<String>, ChallengeError> {
    match raw {
        None => Ok(None),
        Some(raw) => url::normalize_http_url(&raw, EXTERNAL_URL_MAX_CHARS)
            .map_err(|_| ChallengeError::InvalidExternalUrl),
    }
}

/// The category as the table spells it. Categories are instance-wide (the
/// table has no workspace column), so every one of them is open to every
/// workspace. The slug is citext: the lookup ignores case. U+0000 is refused
/// before the query, as in `challenge_by_slug`.
async fn category_of<C: ConnectionTrait>(conn: &C, raw: &str) -> Result<String, ChallengeError> {
    if raw.contains('\0') {
        return Err(ChallengeError::UnknownCategory);
    }
    categories::Entity::find_by_id(raw.trim().to_owned())
        .one(conn)
        .await?
        .map(|category| category.slug)
        .ok_or(ChallengeError::UnknownCategory)
}

/// The categories a challenge may have, in the order they are shown. The same
/// for every workspace, and about none.
pub async fn list_categories(
    db: &DatabaseConnection,
) -> Result<Vec<CategoryResponse>, ChallengeError> {
    let categories = categories::Entity::find()
        .order_by_asc(categories::Column::DisplayOrder)
        .order_by_asc(categories::Column::Slug)
        .all(db)
        .await?;
    Ok(categories.into_iter().map(Into::into).collect())
}

/// Creates a challenge in `todo`, created by `actor_id`, with a slug unique
/// in the workspace. Member and up; refused on an archived workspace and,
/// once the event has ended, on one that locks metadata.
pub async fn create_challenge(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    input: CreateChallengeInput,
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    let now = operation_now();
    ensure_unlocked(&writer.workspace, now)?;

    let name = name_of(&input.name)?;
    let points = points_of(input.points)?;
    let description = description_of(input.description)?;
    let connection_info = connection_info_of(input.connection_info)?;
    let external_url = external_url_of(input.external_url)?;
    let category = category_of(&txn, &input.category).await?;

    tag_service::lock_catalogue(&txn, workspace_id).await?;
    let count = challenges::Entity::find()
        .filter(challenges::Column::WorkspaceId.eq(workspace_id))
        .count(&txn)
        .await?;
    if count >= MAX_CHALLENGES_PER_WORKSPACE {
        return Err(ChallengeError::QuotaReached);
    }

    let conn = &txn;
    let slug = slug_service::generate_unique_slug_within(
        &name,
        SLUG_MAX_CHARS,
        move |candidate| async move {
            Ok(challenges::Entity::find()
                .filter(challenges::Column::WorkspaceId.eq(workspace_id))
                .filter(challenges::Column::Slug.eq(candidate))
                .one(conn)
                .await?
                .is_some())
        },
    )
    .await?;

    let created = challenges::ActiveModel {
        workspace_id: Set(workspace_id),
        slug: Set(slug),
        name: Set(name),
        description: Set(description),
        connection_info: Set(connection_info),
        external_url: Set(external_url),
        category: Set(category),
        difficulty: Set(input.difficulty.map(|d| d.as_str().to_owned())),
        points: Set(points),
        status: Set(ChallengeStatus::Todo.as_str().to_owned()),
        created_by: Set(Some(actor_id)),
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
        &ActivityEvent::ChallengeCreated {
            challenge_id: created.id,
            name: created.name.clone(),
            category: created.category.clone(),
        },
    )
    .await?;

    let people = people::load(&txn, [created.created_by]).await?;
    txn.commit().await?;
    let nothing_yet = Relations {
        people,
        assignees: Vec::new(),
        tags: Vec::new(),
        note_count: 0,
        attachment_count: 0,
    };
    respond(created, &writer.workspace, nothing_yet)
}

/// One challenge, for any member of the workspace, archived or not.
pub async fn get_challenge(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
) -> Result<ChallengeResponse, ChallengeError> {
    let (workspace, challenge) = readable_challenge(db, workspace_id, actor_id, slug).await?;
    let relations = load_relations(db, &workspace, &challenge).await?;
    respond(challenge, &workspace, relations)
}

/// Changes a challenge's metadata: name, category, difficulty, points,
/// description, connection info, external URL. The slug stays, so links to
/// the challenge keep working. Only the fields whose value changes are
/// written, and `challenge.updated` names them; a patch that changes nothing
/// writes nothing and records nothing. Member and up, on any challenge.
pub async fn update_challenge(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    input: UpdateChallengeInput,
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;

    let name = input.name.as_deref().map(name_of).transpose()?;
    let points = input.points.map(points_of).transpose()?;
    let description = input.description.map(description_of).transpose()?;
    let connection_info = input.connection_info.map(connection_info_of).transpose()?;
    let external_url = input.external_url.map(external_url_of).transpose()?;
    let category = match input.category {
        Some(raw) => Some(category_of(&txn, &raw).await?),
        None => None,
    };
    let difficulty = input
        .difficulty
        .map(|difficulty| difficulty.map(|d| d.as_str().to_owned()));

    let (current, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Metadata).await?;

    let mut changed = BTreeSet::new();
    let mut patch = challenges::ActiveModel {
        id: Unchanged(current.id),
        ..Default::default()
    };
    if let Some(name) = name.filter(|name| *name != current.name) {
        patch.name = Set(name);
        changed.insert(ChallengeField::Name);
    }
    if let Some(category) = category.filter(|category| *category != current.category) {
        patch.category = Set(category);
        changed.insert(ChallengeField::Category);
    }
    if let Some(difficulty) = difficulty.filter(|difficulty| *difficulty != current.difficulty) {
        patch.difficulty = Set(difficulty);
        changed.insert(ChallengeField::Difficulty);
    }
    if let Some(points) = points.filter(|points| *points != current.points) {
        patch.points = Set(points);
        changed.insert(ChallengeField::Points);
    }
    if let Some(description) = description.filter(|text| *text != current.description) {
        patch.description = Set(description);
        changed.insert(ChallengeField::Description);
    }
    if let Some(info) = connection_info.filter(|info| *info != current.connection_info) {
        patch.connection_info = Set(info);
        changed.insert(ChallengeField::ConnectionInfo);
    }
    if let Some(url) = external_url.filter(|url| *url != current.external_url) {
        patch.external_url = Set(url);
        changed.insert(ChallengeField::ExternalUrl);
    }

    let challenge = if changed.is_empty() {
        current
    } else {
        patch.updated_at = Set(now.into());
        let updated = patch.update(&txn).await?;
        activity_service::record(
            &txn,
            workspace_id,
            actor_id,
            now,
            &ActivityEvent::ChallengeUpdated {
                challenge_id: updated.id,
                fields: changed,
            },
        )
        .await?;
        updated
    };

    let relations = load_relations(&txn, &writer.workspace, &challenge).await?;
    txn.commit().await?;
    respond(challenge, &writer.workspace, relations)
}

/// Deletes a challenge and everything hanging off it. An Admin and up may
/// delete any; a Member only one they created, so not one whose creator's
/// account is gone, and only while every note and file on it and its solve are
/// their own: one whose author's, sender's or solver's account is gone is
/// someone else's. A solve of someone else counts with or without a flag, and
/// a file being sent does not: it is not there yet, and its upload ends on a
/// 404. Locked with the metadata once the event has ended. The feed says how
/// many notes and files went with it.
///
/// The files go after the commit, whatever the store answers: see
/// `object_purge_service`.
pub async fn delete_challenge(
    db: &DatabaseConnection,
    store: &ObjectStore,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
) -> Result<(), ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    // Not for the tags, which stay: a deletion of one takes the links of the
    // same notes, in another order.
    tag_service::lock_catalogue(&txn, workspace_id).await?;
    let (challenge, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Metadata).await?;

    // Under the challenge's lock, so no note, file or solve comes between this
    // and the deletion.
    let authors = note_service::note_authors(&txn, challenge.id).await?;
    let uploaders = attachment_service::attachment_uploaders(&txn, challenge.id).await?;
    if !writer.membership.satisfies(TeamRole::Admin) {
        if challenge.created_by != Some(actor_id) {
            return Err(ChallengeError::InsufficientRole);
        }
        if authors.iter().any(|author| *author != Some(actor_id)) {
            return Err(ChallengeError::NotesOfOthers);
        }
        if uploaders.iter().any(|uploader| *uploader != Some(actor_id)) {
            return Err(ChallengeError::AttachmentsOfOthers);
        }
        if status_of(&challenge)? == ChallengeStatus::Solved
            && challenge.solved_by != Some(actor_id)
        {
            return Err(ChallengeError::SolvedByOther);
        }
    }

    challenges::Entity::delete_by_id(challenge.id)
        .exec(&txn)
        .await?;
    let objects = ObjectsToPurge::challenge(workspace_id, challenge.id)
        .enqueue(&txn)
        .await?;

    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::ChallengeDeleted {
            challenge_id: challenge.id,
            name: challenge.name,
            category: challenge.category,
            notes: authors.len() as u64,
            attachments: uploaders.len() as u64,
        },
    )
    .await?;

    txn.commit().await?;
    object_purge_service::purge(db, store, objects).await;
    Ok(())
}

/// Moves a challenge between `todo`, `in_progress` and `blocked`. A solved
/// one is refused: it leaves `solved` through unsolve, which clears the
/// solve. Moving to the status it has is a no-op, recorded nowhere. Allowed
/// after the event.
pub async fn set_status(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    status: OpenStatus,
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    let (current, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    let from = status_of(&current)?;
    if from == ChallengeStatus::Solved {
        return Err(ChallengeError::SolvedStatusLocked);
    }
    let to = ChallengeStatus::from(status);

    let challenge = if from == to {
        current
    } else {
        let updated = challenges::ActiveModel {
            id: Unchanged(current.id),
            status: Set(to.as_str().to_owned()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .update(&txn)
        .await?;
        activity_service::record(
            &txn,
            workspace_id,
            actor_id,
            now,
            &ActivityEvent::ChallengeStatusChanged {
                challenge_id: updated.id,
                from,
                to,
            },
        )
        .await?;
        updated
    };

    let relations = load_relations(&txn, &writer.workspace, &challenge).await?;
    txn.commit().await?;
    respond(challenge, &writer.workspace, relations)
}

/// Marks a challenge solved by the caller, now: `solved_by` and `solved_at`
/// are written with the status, as the checks require, and never taken from
/// the input. A second solve is refused, so the first solver keeps it; two
/// at once queue on the row lock. Allowed after the event, as an upsolve.
///
/// The flag found is optional and is not checked against anything: it is kept
/// encrypted, for the members of the workspace to read back.
pub async fn solve_challenge(
    db: &DatabaseConnection,
    keys: &FlagKeys,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    flag: Option<FlagInput>,
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    let flag = flag_of(flag)?;
    let (current, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    if status_of(&current)? == ChallengeStatus::Solved {
        return Err(ChallengeError::AlreadySolved);
    }
    let flag_encrypted = flag
        .map(|flag| keys.seal(&writer.workspace, &current, &flag))
        .transpose()?;
    let solved = challenges::ActiveModel {
        id: Unchanged(current.id),
        status: Set(ChallengeStatus::Solved.as_str().to_owned()),
        solved_by: Set(Some(actor_id)),
        solved_at: Set(Some(now.into())),
        flag_encrypted: Set(flag_encrypted),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .update(&txn)
    .await?;

    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::ChallengeSolved {
            challenge_id: solved.id,
            points: solved.points,
        },
    )
    .await?;

    let relations = load_relations(&txn, &writer.workspace, &solved).await?;
    txn.commit().await?;
    respond(solved, &writer.workspace, relations)
}

/// Replaces the flag of a solved challenge, or erases it with `None` or a
/// blank one. The solver may, and an Admin and up on anyone's: it destroys a
/// value nobody can find again. Allowed after the event, and on nothing but
/// the flag: who solved the challenge, when and for how much stay.
///
/// The same flag again is written and recorded like any other. Everywhere
/// else a change without effect writes nothing; here, answering that the
/// value was the same would let someone test a guess without leaving a trace.
/// Erasing a flag that is not there changes nothing and is recorded nowhere:
/// `has_flag` already says so.
pub async fn set_flag(
    db: &DatabaseConnection,
    keys: &FlagKeys,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    flag: Option<FlagInput>,
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    let flag = flag_of(flag)?;
    let (current, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    // The state first, as for an unsolve.
    if status_of(&current)? != ChallengeStatus::Solved {
        return Err(ChallengeError::NotSolved);
    }
    if !writer.membership.satisfies(TeamRole::Admin) && current.solved_by != Some(actor_id) {
        return Err(ChallengeError::InsufficientRole);
    }

    let challenge = if flag.is_none() && current.flag_encrypted.is_none() {
        current
    } else {
        let flag_encrypted = flag
            .map(|flag| keys.seal(&writer.workspace, &current, &flag))
            .transpose()?;
        let updated = challenges::ActiveModel {
            id: Unchanged(current.id),
            flag_encrypted: Set(flag_encrypted),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .update(&txn)
        .await?;
        activity_service::record(
            &txn,
            workspace_id,
            actor_id,
            now,
            &ActivityEvent::ChallengeUpdated {
                challenge_id: updated.id,
                fields: BTreeSet::from([ChallengeField::Flag]),
            },
        )
        .await?;
        updated
    };

    let relations = load_relations(&txn, &writer.workspace, &challenge).await?;
    txn.commit().await?;
    respond(challenge, &writer.workspace, relations)
}

/// Takes a solve back: the challenge returns to `in_progress`, with
/// `solved_by`, `solved_at` and the flag cleared. The solver may, and an Admin and up
/// on anyone's; with the solver's account gone, only the latter. Allowed
/// after the event.
pub async fn unsolve_challenge(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    let (current, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    // The state first: who solved it means nothing until it is solved.
    if status_of(&current)? != ChallengeStatus::Solved {
        return Err(ChallengeError::NotSolved);
    }
    if !writer.membership.satisfies(TeamRole::Admin) && current.solved_by != Some(actor_id) {
        return Err(ChallengeError::InsufficientRole);
    }

    let unsolved = challenges::ActiveModel {
        id: Unchanged(current.id),
        status: Set(ChallengeStatus::InProgress.as_str().to_owned()),
        solved_by: Set(None),
        solved_at: Set(None),
        flag_encrypted: Set(None),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .update(&txn)
    .await?;

    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::ChallengeUnsolved {
            challenge_id: unsolved.id,
            solved_by: current.solved_by,
        },
    )
    .await?;

    let relations = load_relations(&txn, &writer.workspace, &unsolved).await?;
    txn.commit().await?;
    respond(unsolved, &writer.workspace, relations)
}

/// Assigns `assignee_id` to a challenge. They must hold at least Member on
/// the workspace, as the access rule resolves it now; a viewer cannot be.
/// Assigning someone already assigned is a no-op, recorded nowhere. Member
/// and up may assign anyone eligible, themselves included. Allowed after the
/// event.
pub async fn assign(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    assignee_id: Uuid,
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    let (challenge, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    match permissions_service::effective_role(&txn, assignee_id, &writer.workspace).await? {
        Membership::None | Membership::Excluded => return Err(ChallengeError::AssigneeNotFound),
        access if !access.satisfies(TeamRole::Member) => {
            return Err(ChallengeError::AssigneeReadOnly);
        }
        _ => {}
    }

    let inserted = challenge_assignments::Entity::insert(challenge_assignments::ActiveModel {
        challenge_id: Set(challenge.id),
        user_id: Set(assignee_id),
        assigned_at: Set(now.into()),
    })
    .on_conflict(
        OnConflict::columns([
            challenge_assignments::Column::ChallengeId,
            challenge_assignments::Column::UserId,
        ])
        .do_nothing()
        .to_owned(),
    )
    .exec_without_returning(&txn)
    .await?;

    if inserted > 0 {
        activity_service::record(
            &txn,
            workspace_id,
            actor_id,
            now,
            &ActivityEvent::ChallengeAssigned {
                challenge_id: challenge.id,
                user_id: assignee_id,
            },
        )
        .await?;
    }

    let relations = load_relations(&txn, &writer.workspace, &challenge).await?;
    txn.commit().await?;
    respond(challenge, &writer.workspace, relations)
}

/// Removes `assignee_id` from a challenge. Their access is not checked:
/// someone excluded since must still be removable. Removing someone not
/// assigned is a no-op, recorded nowhere. Allowed after the event.
pub async fn unassign(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    assignee_id: Uuid,
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    let (challenge, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    let removed = challenge_assignments::Entity::delete_by_id((challenge.id, assignee_id))
        .exec(&txn)
        .await?
        .rows_affected;

    if removed > 0 {
        activity_service::record(
            &txn,
            workspace_id,
            actor_id,
            now,
            &ActivityEvent::ChallengeUnassigned {
                challenge_id: challenge.id,
                user_id: assignee_id,
            },
        )
        .await?;
    }

    let relations = load_relations(&txn, &writer.workspace, &challenge).await?;
    txn.commit().await?;
    respond(challenge, &writer.workspace, relations)
}

/// Replaces the tags of a challenge with `tag_ids`, whatever their order and
/// repeats. Each must be a tag of the workspace or a system one. Member and
/// up, on any challenge. Allowed after the event.
///
/// The whole set is replaced: of two at once, the last one wins. A set that
/// changes nothing writes nothing and records nothing; one that does records
/// a single `challenge.updated`, which names the field and not the tags.
pub async fn set_tags(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    tag_ids: &[Uuid],
) -> Result<ChallengeResponse, ChallengeError> {
    let txn = db.begin().await?;
    let writer = open_write(&txn, workspace_id, actor_id).await?;
    let wanted =
        tag_service::lock_usable_tags(&txn, &writer.workspace, tag_ids, MAX_TAGS_PER_CHALLENGE)
            .await?;
    let (current, now) = locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    let held: BTreeSet<Uuid> = challenge_tags::Entity::find()
        .filter(challenge_tags::Column::ChallengeId.eq(current.id))
        .all(&txn)
        .await?
        .into_iter()
        .map(|link| link.tag_id)
        .collect();

    let challenge = if held == wanted {
        current
    } else {
        let removed: Vec<Uuid> = held.difference(&wanted).copied().collect();
        if !removed.is_empty() {
            challenge_tags::Entity::delete_many()
                .filter(challenge_tags::Column::ChallengeId.eq(current.id))
                .filter(challenge_tags::Column::TagId.is_in(removed))
                .exec(&txn)
                .await?;
        }
        let added: Vec<_> = wanted
            .difference(&held)
            .map(|tag_id| challenge_tags::ActiveModel {
                challenge_id: Set(current.id),
                tag_id: Set(*tag_id),
            })
            .collect();
        if !added.is_empty() {
            challenge_tags::Entity::insert_many(added)
                .exec_without_returning(&txn)
                .await?;
        }

        let updated = challenges::ActiveModel {
            id: Unchanged(current.id),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .update(&txn)
        .await?;
        activity_service::record(
            &txn,
            workspace_id,
            actor_id,
            now,
            &ActivityEvent::ChallengeUpdated {
                challenge_id: updated.id,
                fields: BTreeSet::from([ChallengeField::Tags]),
            },
        )
        .await?;
        updated
    };

    let relations = load_relations(&txn, &writer.workspace, &challenge).await?;
    txn.commit().await?;
    respond(challenge, &writer.workspace, relations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    fn workspace(lock_after_end: bool, ends_at: Option<DateTime<Utc>>) -> workspaces::Model {
        let now = Utc::now().into();
        workspaces::Model {
            id: Uuid::now_v7(),
            team_id: None,
            owner_id: Some(Uuid::now_v7()),
            slug: "ws".to_owned(),
            name: "Workspace".to_owned(),
            description: None,
            color: "ember".to_owned(),
            r#type: "event".to_owned(),
            platform: None,
            mode: "solo".to_owned(),
            starts_at: None,
            ends_at: ends_at.map(Into::into),
            lock_after_end,
            default_writeup_visibility: "draft".to_owned(),
            archived: false,
            created_at: now,
            updated_at: now,
            avatar_version: None,
            event_url: None,
            key_salt: vec![0; 32],
        }
    }

    /// The lock starts at `ends_at` itself, needs the setting on and an end.
    #[test]
    fn the_lock_starts_at_ends_at() {
        let end = Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();
        let locked = workspace(true, Some(end));
        assert!(!is_locked(&locked, end - Duration::microseconds(1)));
        assert!(is_locked(&locked, end));
        assert!(is_locked(&locked, end + Duration::days(1)));
        assert!(!is_locked(
            &workspace(false, Some(end)),
            end + Duration::days(1)
        ));
        assert!(!is_locked(&workspace(true, None), end));
    }

    /// No operation instant carries more than microseconds. A hundred draws:
    /// the clock has nanosecond resolution, so an uncut one would not pass.
    #[test]
    fn the_operation_instant_is_cut_to_the_microsecond() {
        for _ in 0..100 {
            assert_eq!(operation_now().timestamp_subsec_nanos() % 1_000, 0);
        }
    }

    /// Blank optional text reads as none; bounds count characters.
    #[test]
    fn optional_text_is_cleared_when_blank_and_bounded() {
        assert_eq!(description_of(Some(String::new())).unwrap(), None);
        assert_eq!(description_of(Some(" \n\t ".to_owned())).unwrap(), None);
        assert_eq!(
            description_of(Some("    indented code".to_owned()))
                .unwrap()
                .as_deref(),
            Some("    indented code"),
            "a description is stored as written"
        );
        assert!(description_of(Some("é".repeat(DESCRIPTION_MAX_CHARS))).is_ok());
        assert!(matches!(
            description_of(Some("é".repeat(DESCRIPTION_MAX_CHARS + 1))),
            Err(ChallengeError::DescriptionTooLong)
        ));
        assert_eq!(connection_info_of(Some("  ".to_owned())).unwrap(), None);
        assert_eq!(
            connection_info_of(Some(" nc chall.example 1337 ".to_owned()))
                .unwrap()
                .as_deref(),
            Some("nc chall.example 1337")
        );
        assert!(matches!(
            connection_info_of(Some("c".repeat(CONNECTION_INFO_MAX_CHARS + 1))),
            Err(ChallengeError::ConnectionInfoTooLong)
        ));
        assert_eq!(
            connection_info_of(Some("nc a 1\r\n\tnc b 2\r\n".to_owned()))
                .unwrap()
                .as_deref(),
            Some("nc a 1\n\tnc b 2"),
            "CRLF line ends are turned into LF"
        );
        assert_eq!(external_url_of(Some(String::new())).unwrap(), None);
        assert!(matches!(points_of(-1), Err(ChallengeError::InvalidPoints)));
        assert_eq!(points_of(0).unwrap(), 0);
    }
}

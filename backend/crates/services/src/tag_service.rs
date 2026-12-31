// backend/crates/services/src/tag_service.rs

//! The tags of a workspace: listing, creating, renaming and deleting them.
//! Setting the tags of a challenge is `challenge_service`'s and those of a note
//! `note_service`'s, both through `lock_usable_tags`, which holds the rule no
//! constraint does: a tag is only ever put on something of its own workspace,
//! unless it is a system one.
//!
//! A tag is its slug: there is no name beside it, so a rename changes the
//! slug, and whatever points at a tag does so by id.
//!
//! A workspace sees its own tags and the system ones, which belong to no
//! workspace and are read-only here. Access is resolved as in
//! `challenge_service`, through `workspace_service`, whoever calls.
//!
//! Refusals come in this order: the workspace (404), the role (403), an
//! archived workspace (409), the name (422), the tag (404), a system tag
//! (409), a slug already taken (409), and only then the quota (422). Nothing
//! here depends on the end of the event: tags change neither what a challenge
//! is worth nor what it asks.
//!
//! Every write here holds the workspace's catalogue lock (`lock_catalogue`),
//! and records its line in the feed in its own transaction. Where that lock
//! stands among the others is in `docs/security-invariants.md`, "The locks of a
//! challenge are taken in one order".

use std::collections::BTreeSet;

use deunicode::deunicode;
use domain::dto::tag::{TagInput, TagResponse};
use domain::dto::team::TeamRole;
use domain::entities::{challenge_tags, tags, workspaces};
use domain::text::normalize_display_name;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, Condition,
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use uuid::Uuid;

use crate::activity_service::{self, ActivityEvent};
use crate::challenge_service::operation_now;
use crate::quotas::MAX_TAGS_PER_WORKSPACE;
use crate::workspace_service::{self, WorkspaceError};

/// Of the name as typed, once trimmed; `TagInput` has the same bound.
const NAME_MAX_CHARS: usize = 64;
/// Mirrors `ck_tags_slug`.
const SLUG_MAX_CHARS: usize = 32;

/// First key of the catalogue lock, the second being the workspace's. Locks
/// of two keys live apart from those of one, so neither `ADMIN_QUORUM_LOCK`
/// nor a migration lock can meet it.
pub const TAG_CATALOGUE_LOCK: i32 = 0x7461_6773;

/// The HTTP answer each variant is meant for is noted on it; the routes do
/// the mapping.
#[derive(Debug, thiserror::Error)]
pub enum TagError {
    /// 500, as `AppError::Db` answers it.
    #[error(transparent)]
    Db(#[from] DbErr),

    /// `WorkspaceNotFound` (404, for a stranger, an excluded member and an
    /// unknown workspace alike) and `Archived` (409).
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),

    /// 403: the caller is a member, below the role this needs.
    #[error("caller's role does not permit this action")]
    InsufficientRole,

    /// 422, as `invalid_tag_name`: see `slug_from_name`.
    #[error("name makes no tag of 1 to 32 characters")]
    InvalidName,

    /// 404: neither a tag of this workspace nor a system one. The same for a
    /// tag of another workspace and for an unknown id.
    #[error("tag not found")]
    TagNotFound,

    /// 409 rather than 403: no role would change it, it is what the tag is
    /// that refuses.
    #[error("a system tag is read-only")]
    SystemTag,

    /// 409: the workspace has a tag of that slug, or the instance a system
    /// one.
    #[error("a tag of that slug exists")]
    TagExists,

    /// 422, as `team_quota_reached`: waiting does not help, deleting does.
    #[error("the workspace has as many tags as it may")]
    TagQuotaReached,
}

/// Why a set of tags cannot be put on something. Apart from `TagError`: who
/// asks has checked the workspace and the role already.
#[derive(Debug, thiserror::Error)]
pub enum TagSetError {
    /// 500, as `AppError::Db` answers it.
    #[error(transparent)]
    Db(#[from] DbErr),

    /// 422, as `unknown_tag`: at least one is neither a tag of the workspace
    /// nor a system one. Does not say which, nor whether it exists elsewhere.
    #[error("a tag is unknown to this workspace")]
    UnknownTag,

    /// 422, as `too_many_tags`.
    #[error("more tags than one item may carry")]
    TooManyTags,
}

/// The slug `raw` makes, or `None` when it makes none that `ck_tags_slug`
/// admits.
///
/// Refuses what `normalize_display_name` refuses, transliterates to ASCII and
/// lowercases, so that case and accents do not make two tags of one. `+`, `#`
/// and `.` are kept (`c++`, `c#`, `glibc-2.35`); any other character than a
/// letter or a digit reads as a hyphen. Then:
/// - a leading `#` goes, with the blanks around it: `#pwn` is a hashtag;
/// - a run of hyphens and dots counts as one separator, a dot if it holds only
///   dots, and goes at the end. At the start a dot stays (`.net`).
///
/// A word starting with `+` or `#` is refused rather than cleaned: `C ++`
/// would otherwise be `c`, and `#heap #rop` one tag out of two. So is a slug
/// past 32 characters, since cutting would make two tags one.
///
/// Not `slug_service::slugify`, which makes `c` of `C`, `C++` and `C#`, nor
/// its reserved words: a tag is no segment of a URL, and `api` is a good one.
pub fn slug_from_name(raw: &str) -> Option<String> {
    let name = normalize_display_name(raw, NAME_MAX_CHARS)?;
    let ascii: String = deunicode(&name)
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '+' | '#' | '.') => c,
            _ => '-',
        })
        .collect();

    let mut slug = String::with_capacity(ascii.len());
    let mut separator = None;
    for c in ascii.trim_start_matches(['-', '#']).chars() {
        match c {
            '-' => separator = Some('-'),
            '.' => separator = separator.or(Some('.')),
            _ => {
                match separator.take() {
                    Some('-') if slug.is_empty() => {}
                    Some(separator) => slug.push(separator),
                    None => {}
                }
                slug.push(c);
            }
        }
    }

    let fits = slug.len() <= SLUG_MAX_CHARS;
    // Refuses an empty slug too, which is one empty word.
    let words_start_well = slug
        .strip_prefix('.')
        .unwrap_or(&slug)
        .split(['-', '.'])
        .all(|word| word.starts_with(|c: char| c.is_ascii_alphanumeric()));
    (fits && words_start_well).then_some(slug)
}

/// The tags `workspace_id` may use: its own, and the system ones. The one
/// place that says it; every query that looks a tag up goes through it.
fn usable_in(workspace_id: Uuid) -> Condition {
    Condition::any()
        .add(tags::Column::WorkspaceId.eq(workspace_id))
        .add(tags::Column::WorkspaceId.is_null())
}

/// The checks every write makes first, in the documented order, on the
/// workspace row locked `FOR SHARE` for the rest of the transaction.
async fn open_write(
    txn: &DatabaseTransaction,
    workspace_id: Uuid,
    actor_id: Uuid,
    min: TeamRole,
) -> Result<(), TagError> {
    let (workspace, membership) =
        workspace_service::lock_for_member(txn, workspace_id, actor_id).await?;
    if !membership.satisfies(min) {
        return Err(TagError::InsufficientRole);
    }
    workspace_service::ensure_writable(&workspace)?;
    Ok(())
}

/// Lets one change of the workspace's tags through at a time, until the end
/// of the transaction. The workspace row alone does not: writers share it, and
/// two creations would count the same tags.
///
/// It is what holds the quota, turns a slug taken a moment ago into
/// `TagExists` rather than a failure of the unique index, and keeps two
/// deletions from waiting on each other through the challenges that carry
/// both tags. `challenge_service::delete_challenge` takes it for that last
/// reason: it goes through the links of the challenge's notes as the deletion
/// of a tag does, in another order.
///
/// `challenge_service::create_challenge` takes it for a quota too, that of the
/// workspace's challenges.
///
/// Not the workspace row in a stronger mode: two writers already sharing it
/// would each wait for the other to let go.
///
/// The second key is the end of the workspace's id, which is random in a
/// UUIDv7. Two workspaces that share it only wait for each other.
pub(crate) async fn lock_catalogue(
    txn: &DatabaseTransaction,
    workspace_id: Uuid,
) -> Result<(), DbErr> {
    let [.., a, b, c, d] = workspace_id.into_bytes();
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock($1, $2)",
        [
            TAG_CATALOGUE_LOCK.into(),
            i32::from_be_bytes([a, b, c, d]).into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Refuses a slug the workspace already sees, a system tag's included: no
/// index compares the two, and nobody could tell them apart. Under the
/// catalogue lock.
async fn ensure_free(
    txn: &DatabaseTransaction,
    workspace_id: Uuid,
    slug: &str,
) -> Result<(), TagError> {
    let taken = tags::Entity::find()
        .filter(usable_in(workspace_id))
        .filter(tags::Column::Slug.eq(slug))
        .one(txn)
        .await?;
    if taken.is_some() {
        return Err(TagError::TagExists);
    }
    Ok(())
}

/// The tag of that id, when the workspace may change it. Under the catalogue
/// lock, so it cannot change before the caller does.
async fn changeable_tag(
    txn: &DatabaseTransaction,
    workspace_id: Uuid,
    tag_id: Uuid,
) -> Result<tags::Model, TagError> {
    let tag = tags::Entity::find_by_id(tag_id)
        .filter(usable_in(workspace_id))
        .one(txn)
        .await?
        .ok_or(TagError::TagNotFound)?;
    if tag.is_system {
        return Err(TagError::SystemTag);
    }
    Ok(tag)
}

/// Every tag the workspace may use, its own and the system ones, by slug. For
/// any member, archived or not.
pub async fn list_tags(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
) -> Result<Vec<TagResponse>, TagError> {
    workspace_service::get_workspace_for_member_by_id(db, workspace_id, actor_id).await?;

    let mut found = tags::Entity::find()
        .filter(usable_in(workspace_id))
        .all(db)
        .await?;
    sort_by_slug(&mut found);
    Ok(found.into_iter().map(Into::into).collect())
}

/// The order tags are shown in. Not left to the database, whose collation
/// decides where a hyphen goes.
pub(crate) fn sort_by_slug(tags: &mut [tags::Model]) {
    tags.sort_by(|a, b| (&a.slug, a.id).cmp(&(&b.slug, b.id)));
}

/// Creates a tag of the workspace. Member and up.
pub async fn create_tag(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    input: TagInput,
) -> Result<TagResponse, TagError> {
    let txn = db.begin().await?;
    open_write(&txn, workspace_id, actor_id, TeamRole::Member).await?;
    let slug = slug_from_name(&input.name).ok_or(TagError::InvalidName)?;

    lock_catalogue(&txn, workspace_id).await?;
    let now = operation_now();
    ensure_free(&txn, workspace_id, &slug).await?;
    let count = tags::Entity::find()
        .filter(tags::Column::WorkspaceId.eq(workspace_id))
        .count(&txn)
        .await?;
    if count >= MAX_TAGS_PER_WORKSPACE {
        return Err(TagError::TagQuotaReached);
    }

    let created = tags::ActiveModel {
        workspace_id: Set(Some(workspace_id)),
        slug: Set(slug),
        is_system: Set(false),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::TagCreated {
            tag_id: created.id,
            slug: created.slug.clone(),
        },
    )
    .await?;

    txn.commit().await?;
    Ok(created.into())
}

/// Renames a tag, on every challenge and note that carries it. Admin and up.
/// The slug it already has is a no-op, recorded nowhere.
pub async fn rename_tag(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    tag_id: Uuid,
    input: TagInput,
) -> Result<TagResponse, TagError> {
    let txn = db.begin().await?;
    open_write(&txn, workspace_id, actor_id, TeamRole::Admin).await?;
    let slug = slug_from_name(&input.name).ok_or(TagError::InvalidName)?;

    lock_catalogue(&txn, workspace_id).await?;
    let now = operation_now();
    let tag = changeable_tag(&txn, workspace_id, tag_id).await?;
    if tag.slug == slug {
        return Ok(tag.into());
    }
    ensure_free(&txn, workspace_id, &slug).await?;

    let renamed = tags::ActiveModel {
        id: Unchanged(tag.id),
        slug: Set(slug),
        ..Default::default()
    }
    .update(&txn)
    .await?;
    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::TagRenamed {
            tag_id: renamed.id,
            from: tag.slug,
            to: renamed.slug.clone(),
        },
    )
    .await?;

    txn.commit().await?;
    Ok(renamed.into())
}

/// Deletes a tag, and takes it off every challenge and note that carries it.
/// Admin and up. The feed gets one line, with the number of challenges, and
/// none for each of them.
pub async fn delete_tag(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    tag_id: Uuid,
) -> Result<(), TagError> {
    let txn = db.begin().await?;
    open_write(&txn, workspace_id, actor_id, TeamRole::Admin).await?;

    lock_catalogue(&txn, workspace_id).await?;
    let tag = changeable_tag(&txn, workspace_id, tag_id).await?;
    // Waits for whoever is putting the tag on something, and holds back the
    // next one. The links are then deleted here rather than by the cascade:
    // the number deleted is the number recorded, where a count beforehand
    // would include a link being removed at that moment.
    tags::Entity::find_by_id(tag.id)
        .lock(LockType::Update)
        .one(&txn)
        .await?;
    let challenges = challenge_tags::Entity::delete_many()
        .filter(challenge_tags::Column::TagId.eq(tag.id))
        .exec(&txn)
        .await?
        .rows_affected;
    // The notes' links go with the row, by the cascade.
    tags::Entity::delete_by_id(tag.id).exec(&txn).await?;
    // After the deletions, the last thing here that can wait.
    let now = operation_now();

    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::TagDeleted {
            tag_id: tag.id,
            slug: tag.slug,
            challenges,
        },
    )
    .await?;

    txn.commit().await?;
    Ok(())
}

/// The tags of `ids`, for whatever `workspace` is about to put them on, held
/// until the end of the transaction. At most `max` ids, repeats included.
///
/// The only way to check a tag before linking it. A tag of another workspace
/// and an unknown one are the same answer, from the same query. The whole
/// workspace is asked for rather than an id, which could be anything's.
///
/// `FOR KEY SHARE`: a deletion waits for the link and takes it along, and one
/// already in flight is waited for, its tag then being unknown, instead of
/// failing the link on its foreign key. A rename goes through. In id order,
/// and called before the challenge is locked (see the module).
pub(crate) async fn lock_usable_tags(
    txn: &DatabaseTransaction,
    workspace: &workspaces::Model,
    ids: &[Uuid],
    max: usize,
) -> Result<BTreeSet<Uuid>, TagSetError> {
    if ids.len() > max {
        return Err(TagSetError::TooManyTags);
    }
    let wanted: BTreeSet<Uuid> = ids.iter().copied().collect();
    if wanted.is_empty() {
        return Ok(wanted);
    }

    let found = tags::Entity::find()
        .filter(tags::Column::Id.is_in(wanted.iter().copied()))
        .filter(usable_in(workspace.id))
        .order_by_asc(tags::Column::Id)
        .lock(LockType::KeyShare)
        .all(txn)
        .await?;
    if found.len() != wanted.len() {
        return Err(TagSetError::UnknownTag);
    }
    Ok(wanted)
}

#[cfg(test)]
mod tests {
    use super::slug_from_name;

    /// What each name makes. The names people type for one tag make one slug,
    /// and languages that differ by a sign stay apart.
    #[test]
    fn a_name_makes_the_expected_slug() {
        for (raw, slug) in [
            ("C", "c"),
            ("C++", "c++"),
            ("C#", "c#"),
            ("C\u{266f}", "c#"),
            ("c++17", "c++17"),
            (".NET", ".net"),
            ("Node.js", "node.js"),
            ("glibc-2.35", "glibc-2.35"),
            ("XSS", "xss"),
            ("\u{ff38}\u{ff33}\u{ff33}", "xss"),
            ("Défi", "defi"),
            ("De\u{301}fi", "defi"),
            ("Stra\u{df}e", "strasse"),
            (" heap  overflow ", "heap-overflow"),
            ("heap_overflow", "heap-overflow"),
            ("heap-overflow", "heap-overflow"),
            ("CTF/2026", "ctf-2026"),
            ("北京", "bei-jing"),
            ("\u{1f525}", "fire"),
            ("p\u{200b}wn", "p-wn"),
            // A hashtag.
            ("#pwn", "pwn"),
            ("# pwn", "pwn"),
            ("##pwn", "pwn"),
            ("\u{ff03}pwn", "pwn"),
            ("#C#", "c#"),
            ("#.net", ".net"),
            // Separators, repeated and at the edges.
            ("--heap--", "heap"),
            ("a - b", "a-b"),
            ("a..b", "a.b"),
            ("a. b", "a-b"),
            ("a .b", "a-b"),
            ("...net", ".net"),
            ("- .net", ".net"),
            (". net", "net"),
            ("etc.", "etc"),
            // Reserved in a URL, which a tag is not part of.
            ("api", "api"),
            ("Admin", "admin"),
            // 32 characters.
            (
                "abcdefghijklmnopqrstuvwxyz012345",
                "abcdefghijklmnopqrstuvwxyz012345",
            ),
        ] {
            assert_eq!(slug_from_name(raw).as_deref(), Some(slug), "{raw:?}");
        }
    }

    #[test]
    fn a_name_that_makes_no_slug_is_refused() {
        for raw in [
            "",
            "   ",
            "...",
            "\u{2026}",
            "-",
            "_",
            "++",
            "+",
            "#",
            "# ",
            "# #",
            // Refused rather than cleaned: two tags, or a sign cut off.
            "C ++",
            "C #",
            "#heap #rop",
            "+1",
            ".#net",
            // What `normalize_display_name` refuses.
            "a\0b",
            "a\tb",
            "a\nb",
            "a\u{1b}[31mb",
            "a\u{202e}b",
            "\u{200b}",
            "\u{3164}",
            // 33 characters, typed or once transliterated.
            "abcdefghijklmnopqrstuvwxyz0123456",
            "北京北京北京北京",
        ] {
            assert_eq!(slug_from_name(raw), None, "{raw:?}");
        }
    }

    /// The bound on the name as typed holds before any transliteration: 64
    /// characters, the edges not counted.
    #[test]
    fn a_name_is_bounded_before_it_is_normalised() {
        let spaced = |blanks: usize| format!("a{}b", " ".repeat(blanks));
        assert_eq!(slug_from_name(&spaced(62)).as_deref(), Some("a-b"));
        assert_eq!(slug_from_name(&spaced(63)), None);
    }
}

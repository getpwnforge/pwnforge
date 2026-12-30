// backend/crates/services/src/object_purge_service.rs
//! The purge of what a deletion leaves in the buckets.
//!
//! A deletion collects its objects (`ObjectsToPurge`) while its rows still
//! say which ids existed, writes them to `object_purge_queue` in its own
//! transaction (`ObjectsToPurge::enqueue`), commits, then calls `purge`. A
//! target the store deletes leaves the queue; one it refuses stays there,
//! and the cleanup task retries it (`retry_due`) after a delay that doubles
//! from an hour up to a day. The queue is written before the commit, so a
//! crash between the commit and the purge loses nothing: the next pass
//! finds the rows.
//!
//! A target is deleted once its next attempt is due, so one that is due must
//! be dead: nothing may write under it, nor name it, ever again. Ids and
//! versions come from `uuidv7()` and are never reused, which is what keeps a
//! deleted one dead for good. An upload is the one target queued alive, and
//! due only later: its object is queued before its first byte is sent, so
//! that a crash at any point leaves a row naming it. `UploadReservation::settle`
//! takes the row back when the attachment is recorded, and refuses to once the
//! row is about to come due: the retry pass takes no lock, and may have read
//! it already.
//!
//! What a deletion queues is a prefix rather than a key: an interrupted upload
//! or an earlier failed cleanup can leave objects under an entity that no row
//! names, and its prefix takes those too. A single attachment is a key, since
//! nothing else is ever stored under its name. Retrying either is idempotent:
//! the listing shows only what is left, and deleting a missing key succeeds.
//! That is also why two passes over the same row, the immediate purge and a
//! retry or two replicas' cleanup tasks, need no lock between them.

use std::collections::HashSet;

use crate::background::Shutdown;
use crate::log_error::brief;
use crate::orphan_service::Attachment;
use crate::storage_service::{
    AvatarKind, Bucket, ObjectStore, StorageError, attachment_challenge_prefix, attachment_key,
    attachment_workspace_prefix, avatar_prefix, avatar_version_prefix,
};
use chrono::Utc;
use domain::entities::object_purge_queue;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbErr, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect,
    sea_query::{Expr, ExprTrait},
};
use uuid::Uuid;

/// The delay after a first failure, in hours. It doubles with each failure
/// after that, up to `MAX_RETRY_DELAY_HOURS`.
const FIRST_RETRY_DELAY_HOURS: i64 = 1;

/// The longest a queued target waits between two attempts.
const MAX_RETRY_DELAY_HOURS: i64 = 24;

/// From this many failed attempts on, a failure is logged as an error
/// rather than a warning: the store has been refusing for most of a day.
const ERROR_FROM_ATTEMPT: i32 = 5;

/// Rows read per batch by `retry_due`.
const BATCH_SIZE: u64 = 100;

/// How long after its upload starts an object is due, unless the upload is
/// settled before. Far beyond the slowest one `transfer::Pace` lets through.
const UPLOAD_DUE_AFTER: chrono::Duration = chrono::Duration::hours(1);

/// A row that comes due within this is left to the retry pass, which may have
/// started on it. Wide enough for a pass in progress and for the clocks of two
/// replicas.
const SETTLE_MARGIN: chrono::Duration = chrono::Duration::minutes(5);

/// The two values of the `target` column.
const TARGET_PREFIX: &str = "prefix";
const TARGET_KEY: &str = "key";

/// One thing to delete. Built only by the constructors of `ObjectsToPurge`,
/// from ids, so no caller can hand the purge a string of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PurgeTarget {
    /// Every object under a prefix that no live row can write to again.
    Prefix { bucket: Bucket, prefix: String },
    /// One object that no row names.
    Key { bucket: Bucket, key: String },
}

impl PurgeTarget {
    fn bucket(&self) -> Bucket {
        match self {
            Self::Prefix { bucket, .. } | Self::Key { bucket, .. } => *bucket,
        }
    }

    /// The `target` and `path` columns.
    fn row(&self) -> (&'static str, &str) {
        match self {
            Self::Prefix { prefix, .. } => (TARGET_PREFIX, prefix),
            Self::Key { key, .. } => (TARGET_KEY, key),
        }
    }
}

/// The objects of deleted entities, collected while their rows still say
/// which ids had any.
#[derive(Debug, Default, PartialEq, Eq)]
#[must_use = "enqueue this in the deleting transaction, then purge it after the commit"]
pub struct ObjectsToPurge {
    targets: Vec<PurgeTarget>,
}

impl ObjectsToPurge {
    /// Every avatar object of one entity, stale versions included.
    pub fn avatar(kind: AvatarKind, id: Uuid) -> Self {
        Self {
            targets: vec![PurgeTarget::Prefix {
                bucket: Bucket::Avatars,
                prefix: avatar_prefix(kind, id),
            }],
        }
    }

    /// Both renditions of one avatar version, once the row names another
    /// one or none.
    pub fn avatar_version(kind: AvatarKind, id: Uuid, version: Uuid) -> Self {
        Self {
            targets: vec![PurgeTarget::Prefix {
                bucket: Bucket::Avatars,
                prefix: avatar_version_prefix(kind, id, version),
            }],
        }
    }

    /// The object of one attachment.
    pub fn attachment(workspace_id: Uuid, challenge_id: Uuid, attachment_id: Uuid) -> Self {
        Self {
            targets: vec![PurgeTarget::Key {
                bucket: Bucket::Attachments,
                key: attachment_key(workspace_id, challenge_id, attachment_id),
            }],
        }
    }

    /// Every attachment of one challenge. One still being sent is queued on its
    /// own, so whatever it writes after this does not stay.
    pub fn challenge(workspace_id: Uuid, challenge_id: Uuid) -> Self {
        Self {
            targets: vec![PurgeTarget::Prefix {
                bucket: Bucket::Attachments,
                prefix: attachment_challenge_prefix(workspace_id, challenge_id),
            }],
        }
    }

    /// Everything one workspace holds: its avatar and its attachments, those
    /// still being sent included.
    pub fn workspace(id: Uuid) -> Self {
        let mut objects = Self::avatar(AvatarKind::Workspace, id);
        objects.targets.push(PurgeTarget::Prefix {
            bucket: Bucket::Attachments,
            prefix: attachment_workspace_prefix(id),
        });
        objects
    }

    pub fn add(&mut self, other: ObjectsToPurge) {
        self.targets.extend(other.targets);
    }

    /// Writes the targets to `object_purge_queue` through `conn`, which is
    /// the deletion's own transaction: they are queued if and only if the
    /// deletion commits. Returns what `purge` takes once it has.
    pub async fn enqueue<C: ConnectionTrait>(self, conn: &C) -> Result<QueuedPurge, DbErr> {
        let rows = self.targets.into_iter().map(|target| {
            let (kind, path) = target.row();
            object_purge_queue::ActiveModel {
                bucket: Set(bucket_label(target.bucket()).to_owned()),
                target: Set(kind.to_owned()),
                path: Set(path.to_owned()),
                ..Default::default()
            }
        });

        // Read back from what was inserted rather than zipped with the
        // input, so nothing depends on the order RETURNING gives the rows.
        let inserted = object_purge_queue::Entity::insert_many(rows)
            .exec_with_returning(conn)
            .await?;

        Ok(QueuedPurge {
            rows: inserted
                .iter()
                .filter_map(|row| queued_target(row).map(|target| (row.id, target)))
                .collect(),
        })
    }
}

/// An upload in progress: its object, queued before its first byte, and the
/// bytes it holds of the quotas. See the head of this module.
#[derive(Debug)]
#[must_use = "settle this with the attachment, or release it"]
pub struct UploadReservation {
    row: Uuid,
    pub attachment_id: Uuid,
    pub key: String,
}

impl UploadReservation {
    /// Queues the object of an attachment to come, `size` bytes of it. In a
    /// transaction of its own, committed before the transfer starts.
    pub async fn open(
        txn: &DatabaseTransaction,
        workspace_id: Uuid,
        challenge_id: Uuid,
        attachment_id: Uuid,
        size: i64,
    ) -> Result<Self, DbErr> {
        let key = attachment_key(workspace_id, challenge_id, attachment_id);
        let row = object_purge_queue::Entity::insert(object_purge_queue::ActiveModel {
            bucket: Set(bucket_label(Bucket::Attachments).to_owned()),
            target: Set(TARGET_KEY.to_owned()),
            path: Set(key.clone()),
            next_attempt_at: Set((Utc::now() + UPLOAD_DUE_AFTER).into()),
            reserved_bytes: Set(Some(size)),
            ..Default::default()
        })
        .exec_with_returning(txn)
        .await?;
        Ok(Self {
            row: row.id,
            attachment_id,
            key,
        })
    }

    /// Takes the object out of the queue, in the transaction that records its
    /// attachment. `false` when the retry pass may already be deleting it:
    /// the transaction must then be given up.
    pub async fn settle(&self, txn: &DatabaseTransaction) -> Result<bool, DbErr> {
        let taken = object_purge_queue::Entity::delete_many()
            .filter(object_purge_queue::Column::Id.eq(self.row))
            .filter(object_purge_queue::Column::NextAttemptAt.gt(Utc::now() + SETTLE_MARGIN))
            .exec(txn)
            .await?;
        Ok(taken.rows_affected == 1)
    }

    /// After an upload that failed: gives its bytes back to the quotas, then
    /// tries to delete its object. Best effort, like `purge`.
    ///
    /// The row stays, whatever the store answers, and the retry pass deletes
    /// the object once more: a store that timed out may write it after this
    /// deletion.
    ///
    /// Starts with the row, because the failure can be a commit whose answer
    /// was lost. If it went through, the row is gone and the object belongs to
    /// an attachment: nothing is deleted. If it is still going through, the
    /// update waits for it.
    pub async fn release(self, db: &DatabaseConnection, store: &ObjectStore) {
        let released = object_purge_queue::Entity::update_many()
            .col_expr(
                object_purge_queue::Column::ReservedBytes,
                Expr::value(Option::<i64>::None),
            )
            .filter(object_purge_queue::Column::Id.eq(self.row))
            .exec(db)
            .await;
        match released {
            Ok(rows) if rows.rows_affected == 1 => {
                if let Err(error) = store.delete(Bucket::Attachments, &self.key).await {
                    tracing::warn!(
                        id = %self.row,
                        error = %brief(&error),
                        "could not delete the object of a failed upload; it stays queued"
                    );
                }
            }
            Ok(_) => tracing::warn!(
                attachment_id = %self.attachment_id,
                "the upload was recorded, though its commit reported a failure"
            ),
            Err(error) => tracing::error!(
                id = %self.row,
                error = %brief(&error),
                "could not give back what a failed upload reserved; the retry pass will"
            ),
        }
    }
}

/// Which of these attachments the queue will delete, by id: on their own, or
/// with their challenge or their workspace.
pub(crate) async fn queued_attachments(
    db: &DatabaseConnection,
    attachments: impl Iterator<Item = &Attachment>,
) -> Result<HashSet<Uuid>, DbErr> {
    let paths: Vec<(Uuid, [String; 3])> = attachments
        .map(|file| {
            let paths = [
                file.key(),
                attachment_challenge_prefix(file.workspace_id, file.challenge_id),
                attachment_workspace_prefix(file.workspace_id),
            ];
            (file.id, paths)
        })
        .collect();
    let queued: HashSet<String> = object_purge_queue::Entity::find()
        .select_only()
        .column(object_purge_queue::Column::Path)
        .filter(object_purge_queue::Column::Bucket.eq(bucket_label(Bucket::Attachments)))
        .filter(object_purge_queue::Column::Path.is_in(paths.iter().flat_map(|(_, paths)| paths)))
        .into_tuple::<String>()
        .all(db)
        .await?
        .into_iter()
        .collect();
    Ok(paths
        .into_iter()
        .filter(|(_, paths)| paths.iter().any(|path| queued.contains(path)))
        .map(|(id, _)| id)
        .collect())
}

/// Targets written to the queue, each with its row, for `purge`.
#[derive(Debug, Default)]
#[must_use = "purge this once the transaction that queued it is committed"]
pub struct QueuedPurge {
    rows: Vec<(Uuid, PurgeTarget)>,
}

/// Deletes each queued target, then its row. Best effort: it returns
/// nothing and never fails the caller, whose deletion is committed already
/// and stands whatever happens here. A target the store refuses keeps its
/// row, with the failure counted and its next attempt pushed back, for
/// `retry_due`.
pub async fn purge(db: &DatabaseConnection, store: &ObjectStore, queued: QueuedPurge) {
    for (id, target) in queued.rows {
        purge_one(db, store, id, &target).await;
    }
}

/// What one pass of `retry_due` did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RetryOutcome {
    /// Targets deleted, their rows with them.
    pub purged: u64,
    /// Targets still in the queue, for a later pass.
    pub failed: u64,
}

/// Retries every queued target whose next attempt is due. Called from the
/// cleanup task, every hour, until `shutdown` is requested.
///
/// Walks by id, past the failures: a target that fails again is pushed
/// back, and one whose failure could not even be recorded is not met again
/// before the pass ends, so no row can hold the pass in a loop.
pub async fn retry_due(
    db: &DatabaseConnection,
    store: &ObjectStore,
    shutdown: &Shutdown,
) -> Result<RetryOutcome, DbErr> {
    let due = Utc::now();
    let mut outcome = RetryOutcome::default();
    let mut after: Option<Uuid> = None;

    loop {
        // A shutdown starts no new batch.
        if shutdown.requested() {
            break;
        }

        let mut batch = object_purge_queue::Entity::find()
            .filter(object_purge_queue::Column::NextAttemptAt.lte(due))
            .order_by_asc(object_purge_queue::Column::Id)
            .limit(BATCH_SIZE);
        if let Some(after) = after {
            batch = batch.filter(object_purge_queue::Column::Id.gt(after));
        }
        let rows = batch.all(db).await?;

        let Some(last) = rows.last().map(|row| row.id) else {
            break;
        };

        for row in rows {
            // Nor a new target: each one stands alone, so the ones done so
            // far stay done.
            if shutdown.requested() {
                return Ok(outcome);
            }

            let deleted = match queued_target(&row) {
                Some(target) => purge_one(db, store, row.id, &target).await,
                None => false,
            };
            if deleted {
                outcome.purged += 1;
            } else {
                outcome.failed += 1;
            }
        }

        after = Some(last);
    }

    Ok(outcome)
}

/// Deletes one target, then its row, or records why it could not. Returns
/// whether the objects are gone.
async fn purge_one(
    db: &DatabaseConnection,
    store: &ObjectStore,
    id: Uuid,
    target: &PurgeTarget,
) -> bool {
    if let Err(error) = delete_target(store, target).await {
        record_failure(db, id, target, &error).await;
        return false;
    }

    if let Err(error) = object_purge_queue::Entity::delete_by_id(id).exec(db).await {
        // The objects are gone. The row stays due, and the next pass finds
        // nothing left under it and removes it then.
        tracing::warn!(%id, error = %brief(&error), "objects purged, but their queue row stays for now");
    }

    true
}

/// The storage half of `purge_one`, apart so the unit tests can run it
/// against the in-memory store, which needs no database.
async fn delete_target(store: &ObjectStore, target: &PurgeTarget) -> Result<(), StorageError> {
    match target {
        PurgeTarget::Prefix { bucket, prefix } => store.delete_prefix(*bucket, prefix).await,
        PurgeTarget::Key { bucket, key } => store.delete(*bucket, key).await,
    }
}

/// Counts the failure on the row, keeps its message and pushes the next
/// attempt back by `retry_delay`.
///
/// Two statements rather than one: the delay depends on the count after
/// this failure, which the first one returns. If the second fails, the row
/// stays due and is simply tried again on the next pass.
async fn record_failure(
    db: &DatabaseConnection,
    id: Uuid,
    target: &PurgeTarget,
    error: &StorageError,
) {
    let bucket = target.bucket();
    let (_, path) = target.row();

    let counted = object_purge_queue::Entity::update_many()
        .col_expr(
            object_purge_queue::Column::Attempts,
            Expr::col(object_purge_queue::Column::Attempts).add(1),
        )
        .col_expr(
            object_purge_queue::Column::LastError,
            Expr::value(error.to_string()),
        )
        .filter(object_purge_queue::Column::Id.eq(id))
        .exec_with_returning(db)
        .await;

    let attempts = match counted {
        Ok(rows) => match rows.first() {
            Some(row) => row.attempts,
            // Removed meanwhile, by a pass over the same row that got
            // through: nothing is left to record.
            None => return,
        },
        Err(db_error) => {
            tracing::error!(
                %id,
                ?bucket,
                path,
                error = %brief(error),
                error = %brief(&db_error),
                "could not purge objects, nor record the failure; the row stays due"
            );
            return;
        }
    };

    let next_attempt_at = Utc::now() + retry_delay(attempts);
    if let Err(db_error) = object_purge_queue::Entity::update_many()
        .col_expr(
            object_purge_queue::Column::NextAttemptAt,
            Expr::value(next_attempt_at.fixed_offset()),
        )
        .filter(object_purge_queue::Column::Id.eq(id))
        .exec(db)
        .await
    {
        tracing::warn!(%id, error = %brief(&db_error), "could not push the next purge attempt back; the row stays due");
    }

    if attempts >= ERROR_FROM_ATTEMPT {
        tracing::error!(
            %id,
            ?bucket,
            path,
            attempts,
            error = %brief(error),
            %next_attempt_at,
            "objects still not purged; they stay queued"
        );
    } else {
        tracing::warn!(
            %id,
            ?bucket,
            path,
            attempts,
            error = %brief(error),
            %next_attempt_at,
            "could not purge objects yet; they stay queued"
        );
    }
}

/// How long a target waits after its `attempts`-th failure: an hour, then
/// twice as long after each failure, capped at a day. The exponent is
/// clamped before the shift, so no count of attempts can overflow it.
fn retry_delay(attempts: i32) -> chrono::Duration {
    let doublings = attempts.saturating_sub(1).clamp(0, 5);
    // `std::cmp::min` by name: `ExprTrait`, imported above, has a `min` too.
    let hours = std::cmp::min(FIRST_RETRY_DELAY_HOURS << doublings, MAX_RETRY_DELAY_HOURS);
    chrono::Duration::hours(hours)
}

/// The `bucket` column for a bucket. A label for the queue, not a bucket
/// name: names stay private to `storage_service`.
fn bucket_label(bucket: Bucket) -> &'static str {
    match bucket {
        Bucket::Avatars => "avatars",
        Bucket::Attachments => "attachments",
    }
}

fn bucket_from_label(label: &str) -> Option<Bucket> {
    match label {
        "avatars" => Some(Bucket::Avatars),
        "attachments" => Some(Bucket::Attachments),
        _ => None,
    }
}

/// The target a queue row names. `None` only for a row the table's checks
/// should have refused, which is logged rather than guessed at.
fn queued_target(row: &object_purge_queue::Model) -> Option<PurgeTarget> {
    let bucket = bucket_from_label(&row.bucket);
    match (bucket, row.target.as_str()) {
        (Some(bucket), TARGET_PREFIX) => Some(PurgeTarget::Prefix {
            bucket,
            prefix: row.path.clone(),
        }),
        (Some(bucket), TARGET_KEY) => Some(PurgeTarget::Key {
            bucket,
            key: row.path.clone(),
        }),
        _ => {
            tracing::error!(
                id = %row.id,
                bucket = row.bucket,
                target = row.target,
                "queue row names nothing this version can purge; it stays queued"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_service::{AvatarSize, MemoryStore, attachment_key, avatar_key};

    fn memory(store: &ObjectStore) -> &MemoryStore {
        let ObjectStore::Memory(memory) = store else {
            unreachable!("constructed as Memory")
        };
        memory
    }

    async fn put(store: &ObjectStore, bucket: Bucket, key: &str) {
        store
            .put(bucket, key, vec![1], "application/octet-stream")
            .await
            .expect("the memory store accepts every write");
    }

    async fn delete_all(store: &ObjectStore, objects: &ObjectsToPurge) {
        for target in &objects.targets {
            delete_target(store, target)
                .await
                .expect("every target a constructor builds is accepted");
        }
    }

    /// A workspace takes its avatar, every version, and every attachment
    /// under its id, in the attachments bucket only. Another workspace's
    /// objects stay, and so does a key in the avatars bucket that happens to
    /// look like one of its attachments.
    #[tokio::test]
    async fn a_workspace_takes_its_avatar_and_its_attachments_only() {
        let store = ObjectStore::Memory(MemoryStore::new());
        let workspace = Uuid::now_v7();
        let other = Uuid::now_v7();

        for _ in 0..2 {
            put(
                &store,
                Bucket::Avatars,
                &avatar_key(
                    AvatarKind::Workspace,
                    workspace,
                    Uuid::now_v7(),
                    AvatarSize::Large,
                ),
            )
            .await;
            put(
                &store,
                Bucket::Attachments,
                &attachment_key(workspace, Uuid::now_v7(), Uuid::now_v7()),
            )
            .await;
        }

        let kept_avatar = avatar_key(
            AvatarKind::Workspace,
            other,
            Uuid::now_v7(),
            AvatarSize::Small,
        );
        let kept_attachment = attachment_key(other, Uuid::now_v7(), Uuid::now_v7());
        let wrong_bucket = attachment_key(workspace, Uuid::now_v7(), Uuid::now_v7());
        put(&store, Bucket::Avatars, &kept_avatar).await;
        put(&store, Bucket::Attachments, &kept_attachment).await;
        put(&store, Bucket::Avatars, &wrong_bucket).await;

        delete_all(&store, &ObjectsToPurge::workspace(workspace)).await;

        let memory = memory(&store);
        assert_eq!(memory.len(), 3, "only the three objects not its own stay");
        assert!(memory.contains(Bucket::Avatars, &kept_avatar));
        assert!(memory.contains(Bucket::Attachments, &kept_attachment));
        assert!(
            memory.contains(Bucket::Avatars, &wrong_bucket),
            "the attachment prefix must not reach into the avatars bucket"
        );
    }

    /// What a team deletion collects: its own avatar and everything of each
    /// of its workspaces, and nothing of a workspace it does not name.
    #[tokio::test]
    async fn collected_entities_take_every_version_and_nothing_else() {
        let store = ObjectStore::Memory(MemoryStore::new());
        let team = Uuid::now_v7();
        let workspace = Uuid::now_v7();
        let kept = Uuid::now_v7();

        for (kind, id) in [
            (AvatarKind::Team, team),
            (AvatarKind::Workspace, workspace),
            (AvatarKind::Workspace, workspace),
            (AvatarKind::Workspace, kept),
        ] {
            put(
                &store,
                Bucket::Avatars,
                &avatar_key(kind, id, Uuid::now_v7(), AvatarSize::Small),
            )
            .await;
        }

        let mut objects = ObjectsToPurge::avatar(AvatarKind::Team, team);
        objects.add(ObjectsToPurge::workspace(workspace));
        delete_all(&store, &objects).await;

        assert_eq!(
            memory(&store).len(),
            1,
            "only the unnamed workspace's avatar stays"
        );
    }

    /// A replaced version goes, both renditions, and the version the row
    /// names now stays.
    #[tokio::test]
    async fn an_avatar_version_takes_that_version_only() {
        let store = ObjectStore::Memory(MemoryStore::new());
        let id = Uuid::now_v7();
        let (replaced, current) = (Uuid::now_v7(), Uuid::now_v7());

        for version in [replaced, current] {
            for size in [AvatarSize::Large, AvatarSize::Small] {
                put(
                    &store,
                    Bucket::Avatars,
                    &avatar_key(AvatarKind::User, id, version, size),
                )
                .await;
            }
        }

        delete_all(
            &store,
            &ObjectsToPurge::avatar_version(AvatarKind::User, id, replaced),
        )
        .await;

        let memory = memory(&store);
        assert_eq!(
            memory.len(),
            2,
            "both renditions of the replaced version go"
        );
        for size in [AvatarSize::Large, AvatarSize::Small] {
            assert!(memory.contains(
                Bucket::Avatars,
                &avatar_key(AvatarKind::User, id, current, size)
            ));
        }
    }

    /// One attachment goes alone: not the others of its challenge, nor what a
    /// key it starts would name.
    #[tokio::test]
    async fn an_attachment_takes_its_own_object_only() {
        let store = ObjectStore::Memory(MemoryStore::new());
        let (workspace, challenge) = (Uuid::now_v7(), Uuid::now_v7());
        let (deleted, kept) = (Uuid::now_v7(), Uuid::now_v7());
        let longer = format!("{}-2", attachment_key(workspace, challenge, deleted));
        for key in [
            attachment_key(workspace, challenge, deleted),
            attachment_key(workspace, challenge, kept),
            longer.clone(),
        ] {
            put(&store, Bucket::Attachments, &key).await;
        }

        let objects = ObjectsToPurge::attachment(workspace, challenge, deleted);
        delete_all(&store, &objects).await;

        let memory = memory(&store);
        assert_eq!(memory.len(), 2);
        assert!(memory.contains(
            Bucket::Attachments,
            &attachment_key(workspace, challenge, kept)
        ));
        assert!(memory.contains(Bucket::Attachments, &longer));
    }

    /// Every prefix a constructor builds passes the guard in
    /// `delete_prefix` and the check on the queue's `path`, which require
    /// the same ending.
    #[test]
    fn every_constructed_prefix_ends_with_a_separator() {
        let id = Uuid::now_v7();
        let mut objects = ObjectsToPurge::workspace(id);
        objects.add(ObjectsToPurge::avatar(AvatarKind::User, id));
        objects.add(ObjectsToPurge::avatar(AvatarKind::Team, id));
        objects.add(ObjectsToPurge::avatar_version(
            AvatarKind::Workspace,
            id,
            Uuid::now_v7(),
        ));

        assert_eq!(objects.targets.len(), 5);
        for target in &objects.targets {
            let (TARGET_PREFIX, prefix) = target.row() else {
                panic!("{target:?} is not a prefix")
            };
            assert!(
                prefix.ends_with('/') || prefix.ends_with('-'),
                "{prefix:?} would be refused"
            );
        }
    }

    /// An hour after the first failure, doubling after each one, capped at
    /// a day from the sixth on, whatever the count.
    #[test]
    fn the_retry_delay_doubles_up_to_a_day() {
        let hours = |attempts| retry_delay(attempts).num_hours();

        assert_eq!(
            (1..=7).map(hours).collect::<Vec<_>>(),
            [1, 2, 4, 8, 16, 24, 24]
        );
        assert_eq!(hours(i32::MAX), 24, "no count overflows the shift");
        assert_eq!(hours(0), 1, "a count of zero waits the first delay");
    }

    /// The labels round-trip, and nothing else reads as a bucket. The
    /// queue's check admits exactly these two.
    #[test]
    fn bucket_labels_round_trip() {
        for bucket in [Bucket::Avatars, Bucket::Attachments] {
            assert_eq!(bucket_from_label(bucket_label(bucket)), Some(bucket));
        }
        assert_eq!(bucket_from_label("pwnforge-avatars"), None);
        assert_eq!(bucket_from_label(""), None);
    }
}

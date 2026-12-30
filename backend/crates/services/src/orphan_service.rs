// backend/crates/services/src/orphan_service.rs

//! What the attachments bucket and the database say of each other: the objects
//! no row names, and the rows whose object is gone. For
//! `pwnforge-admin storage orphans`; nothing runs it on its own.
//!
//! The purge queue leaves neither behind. They come from outside: a row
//! deleted by hand, a backup of one side restored without the other, a bucket
//! an antivirus went through.
//!
//! The listing of the bucket and the rows come in the same order, since
//! `attachment_key` is made of the three ids the rows are sorted by. Both are
//! walked at once, a page of each in memory; only what is found is kept.
//!
//! The database is trusted over the bucket, which is dangerous when it is the
//! wrong one: restored from an old backup, it makes orphans of every file sent
//! since. Hence `Survey::deletable`, and what the command asks before it goes
//! on.

use std::cmp::Ordering;
use std::collections::VecDeque;

use chrono::{DateTime, Duration, Utc};
use domain::entities::challenge_attachments;
use domain::types::AuditAction;
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use uuid::Uuid;

use crate::audit_service::{self, AuditContext, AuditError, AuditTarget};
use crate::object_purge_service;
use crate::storage_service::{
    Bucket, Listed, ObjectStore, StorageError, attachment_key, parse_attachment_key,
};

/// Nothing younger is called an orphan, nor a loss.
pub const GRACE: Duration = Duration::hours(24);

/// Rows read at a time.
const ROWS: u64 = 1_000;

/// Objects without a row looked up in the purge queue at a time.
const SUSPECTS: usize = 500;

#[derive(Debug, thiserror::Error)]
pub enum OrphanError {
    #[error(transparent)]
    Db(#[from] DbErr),

    #[error(transparent)]
    Storage(#[from] StorageError),

    /// Every object after that one would look like an orphan.
    #[error("the object store does not list its objects in order: nothing can be compared")]
    Unordered,

    #[error(
        "no object of the bucket belongs to this database: this is the wrong bucket or the \
         wrong database, and nothing is deleted"
    )]
    NothingMatches,

    /// The objects are gone all the same.
    #[error("the objects were deleted, but the audit log did not take the entry")]
    Unrecorded(#[source] AuditError),
}

/// The three ids of a key, and the size of its object or of its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attachment {
    pub workspace_id: Uuid,
    pub challenge_id: Uuid,
    pub id: Uuid,
    pub bytes: i64,
}

impl Attachment {
    pub fn key(&self) -> String {
        attachment_key(self.workspace_id, self.challenge_id, self.id)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Survey {
    /// Everything in the bucket.
    pub objects: u64,
    pub object_bytes: i64,
    /// Objects that have their row.
    pub matched: u64,
    /// Objects without a row, older than `GRACE`.
    pub orphans: Vec<Attachment>,
    /// Objects without a row, younger.
    pub recent: u64,
    /// Objects without a row, already in the purge queue.
    pub queued: u64,
    /// Keys `attachment_key` does not make. Nobody of ours wrote them.
    pub unknown: Vec<String>,
    /// Rows older than `GRACE` whose object is gone.
    pub lost: Vec<Attachment>,
}

impl Survey {
    pub fn orphan_bytes(&self) -> i64 {
        self.orphans.iter().map(|orphan| orphan.bytes).sum()
    }

    /// What may be deleted. Nothing when no object at all has its row.
    pub fn deletable(&self) -> Result<&[Attachment], OrphanError> {
        if self.matched == 0 && !self.orphans.is_empty() {
            return Err(OrphanError::NothingMatches);
        }
        Ok(&self.orphans)
    }

    /// Whether the orphans are more than a tenth of the bucket: more than what
    /// accidents leave, and what an old database looks like.
    pub fn is_suspicious(&self) -> bool {
        self.orphans.len() as u64 * 10 > self.objects
    }
}

/// Compares the whole bucket with the whole table. Changes nothing.
pub async fn survey(
    db: &DatabaseConnection,
    store: &ObjectStore,
    now: DateTime<Utc>,
) -> Result<Survey, OrphanError> {
    let before = now - GRACE;
    let mut found = Survey::default();
    let mut suspects = Vec::new();
    let mut objects = Objects::new(store);
    let mut rows = Rows::new(db);

    loop {
        let (object, row) = (objects.peek().await?, rows.peek().await?);
        let order = match (object, row) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(object), Some(row)) => object.key.cmp(&row.0.key()),
        };
        if order.is_ge()
            && let Some((row, created_at)) = rows.page.pop_front()
            && order.is_gt()
            && created_at < before
            && is_lost(db, store, &row).await?
        {
            found.lost.push(row);
        }
        if order.is_le()
            && let Some(object) = objects.page.pop_front()
        {
            found.objects += 1;
            found.object_bytes += object.bytes;
            if order.is_eq() {
                found.matched += 1;
            } else if let Some((workspace_id, challenge_id, id)) = parse_attachment_key(&object.key)
            {
                let bytes = object.bytes;
                let suspect = Attachment {
                    workspace_id,
                    challenge_id,
                    id,
                    bytes,
                };
                suspects.push((suspect, object.written_at < before));
            } else {
                found.unknown.push(object.key);
            }
        }
        if suspects.len() >= SUSPECTS {
            settle(db, &mut found, &mut suspects).await?;
        }
    }
    settle(db, &mut found, &mut suspects).await?;
    Ok(found)
}

/// Sorts objects without a row between the queued, the recent and the orphans.
async fn settle(
    db: &DatabaseConnection,
    found: &mut Survey,
    suspects: &mut Vec<(Attachment, bool)>,
) -> Result<(), OrphanError> {
    if suspects.is_empty() {
        return Ok(());
    }
    let queued =
        object_purge_service::queued_attachments(db, suspects.iter().map(|(suspect, _)| suspect))
            .await?;
    for (suspect, old) in suspects.drain(..) {
        if queued.contains(&suspect.id) {
            found.queued += 1;
        } else if old {
            found.orphans.push(suspect);
        } else {
            found.recent += 1;
        }
    }
    Ok(())
}

/// Asked for by name, since a listing may lag; then the row again, which may
/// have gone with its object in the meantime.
async fn is_lost(
    db: &DatabaseConnection,
    store: &ObjectStore,
    row: &Attachment,
) -> Result<bool, OrphanError> {
    Ok(!store.exists(Bucket::Attachments, &row.key()).await? && has_row(db, row.id).await?)
}

async fn has_row(db: &DatabaseConnection, id: Uuid) -> Result<bool, DbErr> {
    let row = challenge_attachments::Entity::find_by_id(id)
        .select_only()
        .column(challenge_attachments::Column::Id)
        .into_tuple::<Uuid>()
        .one(db)
        .await?;
    Ok(row.is_some())
}

/// What `delete` did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Deleted {
    pub deleted: u64,
    pub bytes: i64,
    /// Orphans that had a row by the time their turn came.
    pub kept: u64,
}

/// Deletes the orphans of `survey`, and nothing found since. Each is looked up
/// in the database once more, by its id alone. Stops at the first error, and
/// says what was done until then.
///
/// The audit log keeps how much went, an error halfway included, and nothing
/// when nothing did. The store has no transaction to write it in, so it comes
/// after the deletion: a process killed in the middle leaves no entry.
pub async fn delete(
    db: &DatabaseConnection,
    store: &ObjectStore,
    survey: &Survey,
    ctx: &AuditContext,
) -> (Deleted, Result<(), OrphanError>) {
    let mut done = Deleted::default();
    let deleting = async {
        for orphan in survey.deletable()? {
            if has_row(db, orphan.id).await? {
                done.kept += 1;
                continue;
            }
            store.delete(Bucket::Attachments, &orphan.key()).await?;
            done.deleted += 1;
            done.bytes += orphan.bytes;
        }
        Ok(())
    }
    .await;
    if done.deleted > 0
        && let Err(error) = record(db, survey, done, ctx).await
    {
        // Before an error of the store, which the next run will meet again.
        return (done, Err(OrphanError::Unrecorded(error)));
    }
    (done, deleting)
}

/// Numbers alone: no key, and no name, which nothing here knows anyway.
async fn record(
    db: &DatabaseConnection,
    survey: &Survey,
    done: Deleted,
    ctx: &AuditContext,
) -> Result<(), AuditError> {
    let share = done.deleted as f64 * 100.0 / survey.objects as f64;
    audit_service::record(
        db,
        AuditAction::StorageOrphansDeleted,
        ctx,
        AuditTarget::default(),
        None,
        serde_json::json!({
            "objects": done.deleted,
            "bytes": done.bytes,
            "bucket_objects": survey.objects,
            "percent": (share * 10.0).round() / 10.0,
        }),
    )
    .await
}

/// The bucket, a page at a time.
struct Objects<'a> {
    store: &'a ObjectStore,
    page: VecDeque<Listed>,
    /// Where the next page starts; `None` after the last.
    next: Option<Option<String>>,
    last: String,
}

impl<'a> Objects<'a> {
    fn new(store: &'a ObjectStore) -> Self {
        Self {
            store,
            page: VecDeque::new(),
            next: Some(None),
            last: String::new(),
        }
    }

    async fn peek(&mut self) -> Result<Option<&Listed>, OrphanError> {
        // A page may be empty and not the last.
        while self.page.is_empty()
            && let Some(from) = self.next.take()
        {
            let page = self.store.list(Bucket::Attachments, from).await?;
            for object in &page.objects {
                if object.key <= self.last {
                    return Err(OrphanError::Unordered);
                }
                self.last.clone_from(&object.key);
            }
            self.page = page.objects.into();
            self.next = page.next.map(Some);
        }
        Ok(self.page.front())
    }
}

/// The table, a page at a time, each row with its date.
struct Rows<'a> {
    db: &'a DatabaseConnection,
    page: VecDeque<(Attachment, DateTime<Utc>)>,
    last: Option<Attachment>,
    done: bool,
}

impl<'a> Rows<'a> {
    fn new(db: &'a DatabaseConnection) -> Self {
        Self {
            db,
            page: VecDeque::new(),
            last: None,
            done: false,
        }
    }

    async fn peek(&mut self) -> Result<Option<&(Attachment, DateTime<Utc>)>, DbErr> {
        use challenge_attachments::Column;
        if self.page.is_empty() && !self.done {
            let ids = [Column::WorkspaceId, Column::ChallengeId, Column::Id];
            let mut rows = challenge_attachments::Entity::find()
                .select_only()
                .columns(ids)
                .columns([Column::SizeBytes, Column::CreatedAt]);
            if let Some(last) = &self.last {
                let last = [last.workspace_id, last.challenge_id, last.id];
                rows = rows
                    .filter(Expr::tuple(ids.map(Expr::col)).gt(Expr::tuple(last.map(Expr::value))));
            }
            for id in ids {
                rows = rows.order_by_asc(id);
            }
            type Row = (Uuid, Uuid, Uuid, i64, DateTime<Utc>);
            let page: Vec<Row> = rows.limit(ROWS).into_tuple().all(self.db).await?;
            self.done = (page.len() as u64) < ROWS;
            self.page = page
                .into_iter()
                .map(|(workspace_id, challenge_id, id, bytes, created_at)| {
                    let row = Attachment {
                        workspace_id,
                        challenge_id,
                        id,
                        bytes,
                    };
                    (row, created_at)
                })
                .collect();
            self.last = self.page.back().map(|(row, _)| *row);
        }
        Ok(self.page.front())
    }
}

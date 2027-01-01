// backend/crates/services/src/attachment_service.rs

//! The files attached to a challenge: sending, listing, reading and deleting
//! them.
//!
//! Everyone who sees the workspace lists and downloads its files. A Member
//! sends some; whoever sent one, still a Member, or an Admin deletes it. The
//! end of the event refuses nothing here: files are progress, not metadata.
//! Nothing is refused for what it holds: the samples of a team of analysts are
//! malware. So nothing here opens a file, and the route serves it under
//! headers no browser runs anything from.
//!
//! An upload has three steps, and holds no connection to the database in the
//! middle one, which can last minutes:
//!
//! 1. `begin_upload`, a short transaction: access, quotas, and the object
//!    queued for deletion (`object_purge_service::UploadReservation`), whose
//!    row carries what the upload takes of the quotas;
//! 2. the transfer (`transfer::receive`);
//! 3. a second short transaction, which checks the access and the account
//!    again, takes the row out of the queue and records the attachment.
//!
//! Whatever happens in between, a crash included, the object is either
//! recorded or queued.
//!
//! The quotas are sums over what is there, never counters: nothing has to be
//! given back when a challenge or a workspace goes with its files. Uploads
//! start one at a time across the instance, on an advisory lock taken last;
//! see "The locks of a challenge are taken in one order" in
//! `docs/security-invariants.md`.
//!
//! Refusals come in the order `note_service` gives, the size and the name
//! being the input, and the quotas last.
//!
//! Neither a name nor a byte of a file goes anywhere but the row, the object
//! and the response: not to the feed, not to an error, not to a log line.

use std::collections::HashMap;

use bytes::Bytes;
use domain::dto::attachment::{AttachmentResponse, StorageResponse};
use domain::dto::team::TeamRole;
use domain::entities::{challenge_attachments, challenges, object_purge_queue};
use domain::filename::{Filename, InvalidFilename};
use http_body::Body;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Func, Query, SelectStatement};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    TransactionTrait,
};
use uuid::Uuid;

use crate::activity_service::{self, ActivityEvent};
use crate::auth_service::AuthError;
use crate::challenge_service::{self, ChallengeError, Scope};
use crate::config::AttachmentQuotas;
use crate::log_error::brief;
use crate::object_purge_service::{self, ObjectsToPurge, UploadReservation};
use crate::people;
use crate::storage_service::{Bucket, ObjectStore, StorageError, attachment_key};
use crate::suspension_cache;
use crate::transfer::{self, ChannelBody, Pace, Received, TransferError};
use crate::workspace_service;

/// The largest file, 50 MiB: the `50m` of nginx's `client_max_body_size`.
pub const MAX_BYTES: u64 = 50 * 1024 * 1024;

/// The advisory lock uploads start under. Two keys, as for the tags, and never
/// the first of another lock.
const QUOTA_LOCK: (i32, i32) = (0x7061_7474, 0);

/// The HTTP answer each variant is meant for is noted on it. None holds the
/// name of a file.
#[derive(Debug, thiserror::Error)]
pub enum AttachmentError {
    /// 500, as `AppError::Db` answers it.
    #[error(transparent)]
    Db(#[from] DbErr),

    /// As the challenge routes answer it: the workspace (404, 409), the role
    /// (403) and the challenge (404).
    #[error(transparent)]
    Challenge(#[from] ChallengeError),

    /// 404: no file of that id on this challenge. The same for a file of
    /// another challenge, of another workspace, and for an unknown id.
    #[error("attachment not found")]
    AttachmentNotFound,

    /// 422, as `invalid_filename`.
    #[error(transparent)]
    InvalidFilename(#[from] InvalidFilename),

    /// 413, as `attachment_too_large`.
    #[error("the file is larger than {MAX_BYTES} bytes")]
    TooLarge,

    /// 422, as `attachment_limit_reached`: waiting does not help, deleting
    /// does.
    #[error("the challenge has as many files as it may")]
    LimitReached,

    /// 507, as `workspace_quota_exceeded`.
    #[error("the workspace has no room for this file")]
    WorkspaceFull,

    /// 507, as `instance_quota_exceeded`.
    #[error("the instance has no room for this file")]
    InstanceFull,

    /// 400 when the size is wrong, 408 `upload_stalled` when the client
    /// stopped, 503 or 507 when the store failed.
    #[error(transparent)]
    Transfer(#[from] TransferError),

    /// 401, as the request gate answers it: the account was suspended, or its
    /// deletion scheduled, while the file came.
    #[error(transparent)]
    Account(#[from] AuthError),

    /// 500: the upload outlasted its reservation, which `Pace` rules out.
    #[error("the upload took longer than its reservation")]
    Expired,

    /// 500, and an error in the logs with the id: the file exists, and the
    /// instance lost it. Not a 404, which would say it never was.
    #[error("the object of attachment {0} is missing or of another size")]
    ObjectLost(Uuid),
}

/// How much is taken of each quota, uploads in progress included.
struct Usage {
    files: i64,
    workspace_bytes: i64,
    instance_bytes: i64,
    /// Drawn in the same round trip.
    attachment_id: Uuid,
}

/// The rows of `challenge_attachments` and those of the queue that hold a
/// reservation, narrowed to what a key starts with.
fn stored_and_reserved(
    stored: Option<Expr>,
    reserved_under: Option<String>,
) -> [SelectStatement; 2] {
    use challenge_attachments::Entity as Attachments;
    use object_purge_queue::{Column, Entity as Queue};
    let mut attachments = Query::select();
    attachments.from(Attachments).and_where_option(stored);
    let mut uploads = Query::select();
    uploads
        .from(Queue)
        .and_where(Column::ReservedBytes.is_not_null())
        .and_where_option(reserved_under.map(|prefix| Column::Path.starts_with(prefix)));
    [attachments, uploads]
}

/// The two selects as one sum.
fn total(selects: [SelectStatement; 2], columns: [Expr; 2]) -> Expr {
    let [first, second] = std::array::from_fn(|at| {
        let mut select = selects[at].clone();
        select.expr(Func::coalesce([columns[at].clone(), Expr::val(0)]));
        Expr::SubQuery(None, Box::new(select.into()))
    });
    first.add(second).cast_as(Alias::new("bigint"))
}

/// The sizes stored, and those reserved.
fn bytes() -> [Expr; 2] {
    [
        Expr::col(challenge_attachments::Column::SizeBytes).sum(),
        Expr::col(object_purge_queue::Column::ReservedBytes).sum(),
    ]
}

/// The bytes of a workspace, its uploads in progress included.
fn workspace_bytes(workspace_id: Uuid) -> Expr {
    let stored = challenge_attachments::Column::WorkspaceId.eq(workspace_id);
    let reserved = format!("{workspace_id}/");
    total(stored_and_reserved(Some(stored), Some(reserved)), bytes())
}

/// What the quotas are checked against, in ONE statement. An upload that ends
/// turns its reservation into an attachment without the quota lock: of two
/// statements, the first could miss the attachment and the second the
/// reservation.
async fn usage(txn: &DatabaseTransaction, challenge: &challenges::Model) -> Result<Usage, DbErr> {
    use challenge_attachments::Column;
    let workspace_id = challenge.workspace_id;
    let on_challenge = Column::WorkspaceId
        .eq(workspace_id)
        .and(Column::ChallengeId.eq(challenge.id));
    let count = || Expr::col(sea_orm::sea_query::Asterisk).count();

    let mut select = Query::select();
    select
        .expr_as(
            total(
                stored_and_reserved(
                    Some(on_challenge),
                    Some(format!("{workspace_id}/{}/", challenge.id)),
                ),
                [count(), count()],
            ),
            "files",
        )
        .expr_as(workspace_bytes(workspace_id), "workspace_bytes")
        .expr_as(
            total(stored_and_reserved(None, None), bytes()),
            "instance_bytes",
        )
        .expr_as(Func::cust("uuidv7"), "attachment_id");

    let row = txn
        .query_one(&select)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the sums of the quotas".to_owned()))?;
    Ok(Usage {
        files: row.try_get("", "files")?,
        workspace_bytes: row.try_get("", "workspace_bytes")?,
        instance_bytes: row.try_get("", "instance_bytes")?,
        attachment_id: row.try_get("", "attachment_id")?,
    })
}

/// The space the files of the workspace take, counted as its quota counts it,
/// that quota, and how many files a challenge may have. Any member.
pub async fn storage(
    db: &DatabaseConnection,
    quotas: AttachmentQuotas,
    workspace_id: Uuid,
    actor_id: Uuid,
) -> Result<StorageResponse, AttachmentError> {
    let (workspace, _) =
        workspace_service::get_workspace_for_member_by_id(db, workspace_id, actor_id)
            .await
            .map_err(ChallengeError::from)?;
    let mut select = Query::select();
    select.expr_as(workspace_bytes(workspace.id), "used_bytes");
    let row = db
        .query_one(&select)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the space of a workspace".to_owned()))?;
    Ok(StorageResponse {
        used_bytes: row.try_get("", "used_bytes")?,
        limit_bytes: quotas.workspace_bytes,
        files_per_challenge: quotas.files_per_challenge,
    })
}

/// Has uploads start one at a time, until the end of the transaction: two that
/// each saw the last free place would both take it. On the whole instance,
/// since one of the quotas is. Taken after every other lock, and nothing is
/// locked after it.
async fn lock_quotas(txn: &DatabaseTransaction) -> Result<(), DbErr> {
    let lock = Func::cust("pg_advisory_xact_lock").args([QUOTA_LOCK.0.into(), QUOTA_LOCK.1.into()]);
    txn.execute(Query::select().expr(lock)).await?;
    Ok(())
}

/// What a client announces before its bytes.
pub struct NewAttachment {
    /// Refused after the access, as the rest of the input is.
    pub filename: Result<Filename, InvalidFilename>,
    pub size: u64,
}

/// An upload that has its place: what is left is to receive the bytes.
///
/// Dropped without `receive`, it leaves its reservation to the retry pass, an
/// hour later.
#[must_use = "receive the file, or its reservation stays for an hour"]
pub struct Upload {
    workspace_id: Uuid,
    actor_id: Uuid,
    challenge_slug: String,
    filename: Filename,
    size: u64,
    reservation: UploadReservation,
}

/// Checks everything that can be before the first byte, and reserves the
/// room. Member and up, after the event too.
pub async fn begin_upload(
    db: &DatabaseConnection,
    quotas: AttachmentQuotas,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    new: NewAttachment,
) -> Result<Upload, AttachmentError> {
    let txn = db.begin().await?;
    let writer = challenge_service::open_write(&txn, workspace_id, actor_id).await?;
    let filename = new.filename?;
    if new.size > MAX_BYTES {
        return Err(AttachmentError::TooLarge);
    }
    let size = i64::try_from(new.size).map_err(|_| AttachmentError::TooLarge)?;
    let (challenge, _) =
        challenge_service::locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;

    lock_quotas(&txn).await?;
    let used = usage(&txn, &challenge).await?;
    if used.files >= quotas.files_per_challenge {
        return Err(AttachmentError::LimitReached);
    }
    if used.workspace_bytes > quotas.workspace_bytes - size {
        return Err(AttachmentError::WorkspaceFull);
    }
    if used.instance_bytes > quotas.instance_bytes - size {
        // For the operator: nobody else can do anything about it.
        tracing::warn!(
            used = used.instance_bytes,
            quota = quotas.instance_bytes,
            size,
            "attachment refused: the instance quota is reached"
        );
        return Err(AttachmentError::InstanceFull);
    }

    let reservation =
        UploadReservation::open(&txn, workspace_id, challenge.id, used.attachment_id, size).await?;
    txn.commit().await?;
    Ok(Upload {
        workspace_id,
        actor_id,
        challenge_slug: slug.to_owned(),
        filename,
        size: new.size,
        reservation,
    })
}

impl Upload {
    /// Receives the file and records it. On any failure the room is given
    /// back before this returns, and no object is left for good.
    ///
    /// Has to run to its end whatever becomes of the request: a caller that
    /// drops it halfway leaves the reservation to the retry pass.
    pub async fn receive<B>(
        self,
        db: &DatabaseConnection,
        store: &ObjectStore,
        body: B,
        pace: Pace,
    ) -> Result<AttachmentResponse, AttachmentError>
    where
        B: Body<Data = Bytes> + Send + Unpin,
    {
        let recorded = async {
            let received =
                transfer::receive(store, &self.reservation.key, self.size, body, pace).await?;
            self.record(db, received).await
        }
        .await;
        if recorded.is_err() {
            self.reservation.release(db, store).await;
        }
        recorded
    }

    /// Gives the room back: nobody is there any more to send the file.
    pub async fn give_up(self, db: &DatabaseConnection, store: &ObjectStore) {
        self.reservation.release(db, store).await;
    }

    /// The access is checked anew: the member may have been excluded, the
    /// workspace archived or the challenge deleted while the bytes came. So is
    /// the account, which the request gate looked at minutes ago: on its row,
    /// not in the gate's cache, whose entry may be as old as its TTL.
    async fn record(
        &self,
        db: &DatabaseConnection,
        received: Received,
    ) -> Result<AttachmentResponse, AttachmentError> {
        let txn = db.begin().await?;
        let writer = challenge_service::open_write(&txn, self.workspace_id, self.actor_id).await?;
        let (challenge, now) = challenge_service::locked_challenge(
            &txn,
            &writer.workspace,
            &self.challenge_slug,
            Scope::Progress,
        )
        .await?;
        // The slug may be another challenge's by now, and the object is named
        // after the first one's id.
        let id = self.reservation.attachment_id;
        if self.reservation.key != attachment_key(self.workspace_id, challenge.id, id) {
            return Err(ChallengeError::ChallengeNotFound.into());
        }
        let account = suspension_cache::read(&txn, self.actor_id).await?;
        if let Some(blocked) = account.map_or(Some(AuthError::InvalidCredentials), |state| {
            state.as_error()
        }) {
            return Err(blocked.into());
        }
        if !self.reservation.settle(&txn).await? {
            return Err(AttachmentError::Expired);
        }

        let attachment = challenge_attachments::ActiveModel {
            id: Set(id),
            workspace_id: Set(self.workspace_id),
            challenge_id: Set(challenge.id),
            uploader_id: Set(Some(self.actor_id)),
            filename: Set(self.filename.as_str().to_owned()),
            content_type: Set(received.content_type.to_owned()),
            size_bytes: Set(self.size as i64),
            sha256: Set(received.sha256.to_vec()),
            created_at: Set(now.into()),
        }
        .insert(&txn)
        .await?;
        activity_service::record(
            &txn,
            self.workspace_id,
            self.actor_id,
            now,
            &ActivityEvent::AttachmentAdded {
                attachment_id: id,
                challenge_id: challenge.id,
            },
        )
        .await?;

        let uploader = people::load(&txn, [attachment.uploader_id])
            .await?
            .remove(&self.actor_id);
        txn.commit().await?;
        Ok(AttachmentResponse::new(attachment, uploader))
    }
}

/// How many files each of `challenges` has, in one query however many they
/// are; one that has none is absent, and reads as 0. Uploads in progress are
/// not counted.
///
/// Checks no access: whoever asks has read these challenges through an
/// operation that does.
pub async fn count_attachments<C: ConnectionTrait>(
    conn: &C,
    challenges: &[Uuid],
) -> Result<HashMap<Uuid, u64>, DbErr> {
    use challenge_attachments::Column;
    let counts: Vec<(Uuid, i64)> = challenge_attachments::Entity::find()
        .select_only()
        .column(Column::ChallengeId)
        .column_as(Column::Id.count(), "count")
        .filter(Column::ChallengeId.is_in(challenges.iter().copied()))
        .group_by(Column::ChallengeId)
        .into_tuple()
        .all(conn)
        .await?;
    Ok(counts
        .into_iter()
        .map(|(challenge_id, count)| (challenge_id, count.unsigned_abs()))
        .collect())
}

/// Who sent each file of a challenge, one entry a file, `None` once the
/// account is gone. For its deletion, under the challenge's lock.
pub(crate) async fn attachment_uploaders(
    txn: &DatabaseTransaction,
    challenge_id: Uuid,
) -> Result<Vec<Option<Uuid>>, DbErr> {
    use challenge_attachments::Column;
    challenge_attachments::Entity::find()
        .select_only()
        .column(Column::UploaderId)
        .filter(Column::ChallengeId.eq(challenge_id))
        .into_tuple()
        .all(txn)
        .await
}

/// The file of that id on `challenge`. Asked for in one query with its
/// challenge and its workspace, so that a file of anything else is no
/// different from an unknown one.
async fn attachment_of<C: ConnectionTrait>(
    conn: &C,
    challenge: &challenges::Model,
    attachment_id: Uuid,
) -> Result<challenge_attachments::Model, AttachmentError> {
    challenge_attachments::Entity::find_by_id(attachment_id)
        .filter(challenge_attachments::Column::WorkspaceId.eq(challenge.workspace_id))
        .filter(challenge_attachments::Column::ChallengeId.eq(challenge.id))
        .one(conn)
        .await?
        .ok_or(AttachmentError::AttachmentNotFound)
}

/// Every file of a challenge, newest first. Any member. Not paged: the quota
/// bounds it. An upload in progress is not in it.
pub async fn list_attachments(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
) -> Result<Vec<AttachmentResponse>, AttachmentError> {
    use challenge_attachments::Column;
    let (_, challenge) =
        challenge_service::readable_challenge(db, workspace_id, actor_id, slug).await?;
    let attachments = challenge_attachments::Entity::find()
        .filter(Column::WorkspaceId.eq(challenge.workspace_id))
        .filter(Column::ChallengeId.eq(challenge.id))
        .order_by_desc(Column::CreatedAt)
        .order_by_desc(Column::Id)
        .all(db)
        .await?;
    let uploaders = people::load(db, attachments.iter().map(|file| file.uploader_id)).await?;
    Ok(attachments
        .into_iter()
        .map(|file| {
            let uploader = file.uploader_id.and_then(|id| uploaders.get(&id).cloned());
            AttachmentResponse::new(file, uploader)
        })
        .collect())
}

/// A file a member may read, before its object is opened.
pub struct Readable(challenge_attachments::Model);

/// The file of that id, for any member, on every request: there is no link to
/// a file that outlives the access to it.
pub async fn readable_attachment(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    attachment_id: Uuid,
) -> Result<Readable, AttachmentError> {
    let (_, challenge) =
        challenge_service::readable_challenge(db, workspace_id, actor_id, slug).await?;
    Ok(Readable(
        attachment_of(db, &challenge, attachment_id).await?,
    ))
}

impl Readable {
    /// The header that names the download. A name this code would not have
    /// recorded is left out, and the file still given.
    pub fn content_disposition(&self) -> String {
        Filename::parse(&self.0.filename).map_or_else(
            |_| "attachment".to_owned(),
            |name| name.content_disposition(),
        )
    }

    /// Opens the object. Returns the body of the response, and what feeds it,
    /// to be run apart from the request.
    pub async fn open(
        self,
        store: &ObjectStore,
        pace: Pace,
    ) -> Result<(ChannelBody, impl Future<Output = ()> + Send + 'static), AttachmentError> {
        let Self(file) = self;
        let len =
            u64::try_from(file.size_bytes).map_err(|_| AttachmentError::ObjectLost(file.id))?;
        let key = attachment_key(file.workspace_id, file.challenge_id, file.id);
        let object = match store.get_stream(Bucket::Attachments, &key, len).await {
            Ok(object) => object,
            Err(error @ (StorageError::NotFound | StorageError::UnexpectedSize { .. })) => {
                tracing::error!(
                    attachment_id = %file.id,
                    error = %brief(&error),
                    "the object of an attachment is lost or damaged"
                );
                return Err(AttachmentError::ObjectLost(file.id));
            }
            Err(error) => return Err(TransferError::Store(error).into()),
        };

        let (client, body) = transfer::channel_body(len);
        let feed = async move {
            let sent = transfer::send(object, &file.sha256, len, client, pace).await;
            match sent {
                Ok(()) | Err(TransferError::ClientGone) => {}
                Err(error @ TransferError::ClientStalled) => tracing::info!(
                    attachment_id = %file.id, error = %brief(&error), "download cut"
                ),
                Err(error) => tracing::error!(
                    attachment_id = %file.id,
                    error = %brief(&error),
                    "download cut: the store did not give the file as it was sent"
                ),
            }
        };
        Ok((body, feed))
    }
}

/// Deletes a file, which the feed records whoever does it. Whoever sent it,
/// still a Member, or an Admin and up; with their account gone, only the
/// latter. A download in progress may end or be cut.
pub async fn delete_attachment(
    db: &DatabaseConnection,
    store: &ObjectStore,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    attachment_id: Uuid,
) -> Result<(), AttachmentError> {
    let txn = db.begin().await?;
    let writer = challenge_service::open_write(&txn, workspace_id, actor_id).await?;
    let (challenge, now) =
        challenge_service::locked_challenge(&txn, &writer.workspace, slug, Scope::Progress).await?;
    let file = attachment_of(&txn, &challenge, attachment_id).await?;
    if !writer.membership.satisfies(TeamRole::Admin) && file.uploader_id != Some(actor_id) {
        return Err(ChallengeError::InsufficientRole.into());
    }

    challenge_attachments::Entity::delete_by_id(file.id)
        .exec(&txn)
        .await?;
    let object = ObjectsToPurge::attachment(workspace_id, challenge.id, file.id)
        .enqueue(&txn)
        .await?;
    activity_service::record(
        &txn,
        workspace_id,
        actor_id,
        now,
        &ActivityEvent::AttachmentDeleted {
            attachment_id: file.id,
            challenge_id: challenge.id,
            uploader_id: file.uploader_id,
        },
    )
    .await?;
    txn.commit().await?;

    object_purge_service::purge(db, store, object).await;
    Ok(())
}

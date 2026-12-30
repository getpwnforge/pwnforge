// backend/crates/services/src/flag_service.rs

//! What reads the flags stored in the database: the reveal, which is the only
//! way one comes out, and the startup check of the key they are encrypted with.
//! `flag_cipher` seals and opens one; `challenge_service` writes them.

use chrono::{DateTime, Duration, Utc};
use domain::dto::team::TeamRole;
use domain::entities::{challenges, flag_reveals, workspaces};
use domain::flag::Flag;
use sea_orm::prelude::IpNetwork;
use sea_orm::sea_query::{Expr, ExprTrait, Func};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};
use uuid::Uuid;

use crate::background::Shutdown;
use crate::challenge_service::{ChallengeError, challenge_by_slug};
use crate::flag_cipher::{FlagKeys, KeyId};
use crate::log_error::brief;
use crate::workspace_service;

/// How long the trace of a reveal is kept. The privacy templates of the
/// frontend say so too.
pub const REVEAL_RETENTION_DAYS: i64 = 90;

/// Batched, like the other cleanups: one unbounded statement on a large
/// table holds its locks for too long.
const BATCH_SIZE: u64 = 1000;

/// The HTTP answer each variant is meant for is noted on it; the routes of
/// Phase 4.6 do the mapping.
#[derive(Debug, thiserror::Error)]
pub enum RevealError {
    /// 500, a trace that could not be written included.
    #[error(transparent)]
    Db(#[from] DbErr),

    /// As the other operations on a challenge answer it: 404 for the
    /// workspace and for the challenge, 403 for the role.
    #[error(transparent)]
    Challenge(#[from] ChallengeError),

    /// 404, as `flag_not_set`. Tells nothing new: `has_flag` says so.
    #[error("the challenge has no flag")]
    FlagNotSet,

    /// 500, as `flag_unreadable`. Already logged, with the challenge and the
    /// id of the key.
    #[error("the stored flag does not open")]
    FlagUnreadable,
}

/// The flag of a challenge, for a Member and up, on an archived workspace
/// too. The only function that gives one.
///
/// Every reveal leaves a trace: who, which challenge, from where, when. It is
/// committed before the flag is returned, so a trace that cannot be written
/// keeps the flag in. If the answer is then lost on its way, the trace says a
/// flag came out that did not arrive, which is the right way to be wrong.
///
/// `ip` is the address nginx gives; without one, the trace says so rather than
/// holding the reveal back.
pub async fn reveal(
    db: &DatabaseConnection,
    keys: &FlagKeys,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    ip: Option<IpNetwork>,
) -> Result<Flag, RevealError> {
    let txn = db.begin().await?;
    let (workspace, membership) = workspace_service::lock_for_member(&txn, workspace_id, actor_id)
        .await
        .map_err(ChallengeError::from)?;
    if !membership.satisfies(TeamRole::Member) {
        return Err(ChallengeError::InsufficientRole.into());
    }
    let challenge = challenge_by_slug(workspace.id, slug)?
        .one(&txn)
        .await?
        .ok_or(ChallengeError::ChallengeNotFound)?;
    let blob = challenge
        .flag_encrypted
        .as_deref()
        .ok_or(RevealError::FlagNotSet)?;
    let flag = keys.open(&workspace, &challenge, blob).map_err(|error| {
        tracing::error!(
            challenge = %challenge.id,
            key = %KeyId::of(blob).map_or_else(|| "none".to_owned(), |id| id.to_string()),
            error = %brief(&error),
            "a stored flag does not open"
        );
        RevealError::FlagUnreadable
    })?;

    flag_reveals::Entity::insert(flag_reveals::ActiveModel {
        workspace_id: Set(workspace.id),
        challenge_id: Set(challenge.id),
        user_id: Set(Some(actor_id)),
        ip_address: Set(ip),
        ..Default::default()
    })
    .exec_without_returning(&txn)
    .await?;
    txn.commit().await?;

    Ok(flag)
}

/// Deletes the traces older than `REVEAL_RETENTION_DAYS`. Returns how many.
/// Run by the cleanup task, which stops between two batches once `shutdown` is
/// requested.
pub async fn purge_reveals(
    db: &DatabaseConnection,
    now: DateTime<Utc>,
    shutdown: &Shutdown,
) -> Result<u64, DbErr> {
    let cutoff = now - Duration::days(REVEAL_RETENTION_DAYS);
    let mut total = 0;

    loop {
        // A shutdown starts no new batch; the one before it has finished.
        if shutdown.requested() {
            break;
        }
        let ids: Vec<Uuid> = flag_reveals::Entity::find()
            .select_only()
            .column(flag_reveals::Column::Id)
            .filter(flag_reveals::Column::CreatedAt.lt(cutoff))
            .limit(BATCH_SIZE)
            .into_tuple()
            .all(db)
            .await?;
        if ids.is_empty() {
            break;
        }

        let result = flag_reveals::Entity::delete_many()
            .filter(flag_reveals::Column::Id.is_in(ids))
            .exec(db)
            .await?;
        total += result.rows_affected;
    }

    Ok(total)
}

/// Takes the address out of an account's traces, which outlive it without a
/// name. Before the account's row goes, in the same transaction:
/// `ck_flag_reveals_no_orphan_ip` refuses the deletion otherwise.
pub(crate) async fn forget_addresses<C: ConnectionTrait>(
    conn: &C,
    user_id: Uuid,
) -> Result<(), DbErr> {
    flag_reveals::Entity::update_many()
        .set(flag_reveals::ActiveModel {
            ip_address: Set(None),
            ..Default::default()
        })
        .filter(flag_reveals::Column::UserId.eq(user_id))
        .exec(conn)
        .await?;
    Ok(())
}

/// How many of a key's flags the startup check tries before it says that the
/// key opens none. One is enough to prove a key; trying several keeps a
/// damaged row from stopping the instance.
const SAMPLE: u64 = 20;

/// How much of the database one key encrypts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyUse {
    pub id: KeyId,
    pub flags: u64,
    pub workspaces: u64,
}

/// Why the instance does not start with the keys it was given. The message is
/// for the operator: it says what to do.
#[derive(Debug, thiserror::Error)]
pub enum KeyCheckError {
    #[error(transparent)]
    Db(#[from] DbErr),

    #[error(
        "{} flag(s) in this database are encrypted with the key {}, and PWNFORGE_FLAG_KEY is \
         the key {current}. {HOW_TO_RECOVER}",
        used.flags,
        used.id
    )]
    NotConfigured { used: KeyUse, current: KeyId },

    /// Another key of the same id, one in 256, or a database changed by hand.
    #[error(
        "{} flag(s) in this database are encrypted with a key of the id {}, and the key of that \
         id given here opens none of them: it is not the same one. {HOW_TO_RECOVER}",
        used.flags,
        used.id
    )]
    OpensNothing { used: KeyUse },
}

const HOW_TO_RECOVER: &str = "After restoring a backup, set PWNFORGE_FLAG_KEY to the key in use \
     when it was taken. See \"The flag key\" in README.md.";

/// The first byte of a stored flag, as Postgres reads it. The position is a
/// constant in the statement, not a parameter: the expression is also grouped
/// by, and two parameters are two expressions to Postgres.
fn key_byte() -> Expr {
    Expr::expr(
        Func::cust("get_byte")
            .arg(Expr::col((
                challenges::Entity,
                challenges::Column::FlagEncrypted,
            )))
            .arg(Expr::cust("0")),
    )
}

/// Which keys the stored flags are encrypted with, and how many each has.
pub async fn keys_in_use<C: ConnectionTrait>(conn: &C) -> Result<Vec<KeyUse>, DbErr> {
    let rows: Vec<(i32, i64, i64)> = challenges::Entity::find()
        .select_only()
        .expr(key_byte())
        .expr(Expr::col(challenges::Column::Id).count())
        .expr(Expr::col(challenges::Column::WorkspaceId).count_distinct())
        .filter(challenges::Column::FlagEncrypted.is_not_null())
        .group_by(key_byte())
        .order_by_asc(key_byte())
        .into_tuple()
        .all(conn)
        .await?;

    rows.into_iter()
        .map(|(byte, flags, workspaces)| {
            Ok(KeyUse {
                id: key_id_of(byte)?,
                flags: flags.unsigned_abs(),
                workspaces: workspaces.unsigned_abs(),
            })
        })
        .collect()
}

fn key_id_of(byte: i32) -> Result<KeyId, DbErr> {
    u8::try_from(byte)
        .map(KeyId::from_byte)
        .map_err(|_| DbErr::Type("get_byte gives 0 to 255".to_owned()))
}

/// Refuses keys that are not the ones the database is encrypted with. Run at
/// startup, once the migrations are applied and before anything listens: an
/// instance started with another key would write new flags with it, and leave
/// the database split between two keys.
///
/// Every key works on a database that holds no flag.
pub async fn check_keys<C: ConnectionTrait>(
    conn: &C,
    keys: &FlagKeys,
) -> Result<(), KeyCheckError> {
    for used in keys_in_use(conn).await? {
        if !keys.knows(used.id) {
            return Err(KeyCheckError::NotConfigured {
                used,
                current: keys.current_id(),
            });
        }
        if !opens_one(conn, keys, used.id).await? {
            return Err(KeyCheckError::OpensNothing { used });
        }
    }
    Ok(())
}

/// Whether one of the latest flags under the key `id` opens.
async fn opens_one<C: ConnectionTrait>(
    conn: &C,
    keys: &FlagKeys,
    id: KeyId,
) -> Result<bool, DbErr> {
    let sample = challenges::Entity::find()
        .find_also_related(workspaces::Entity)
        .filter(challenges::Column::FlagEncrypted.is_not_null())
        .filter(key_byte().eq(i32::from(id.byte())))
        .order_by_desc(challenges::Column::Id)
        .limit(SAMPLE)
        .all(conn)
        .await?;

    Ok(sample.iter().any(|(challenge, workspace)| {
        let (Some(workspace), Some(blob)) = (workspace, &challenge.flag_encrypted) else {
            return false;
        };
        keys.open(workspace, challenge, blob).is_ok()
    }))
}

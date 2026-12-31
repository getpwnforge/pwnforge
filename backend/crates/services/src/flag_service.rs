// backend/crates/services/src/flag_service.rs

//! What reads the flags stored in the database: the reveal, which is the only
//! way one comes out, the startup check of the key they are encrypted with,
//! their passage from a former key to the current one, and the erasure of those
//! whose key is lost. `flag_cipher` seals and opens one; `challenge_service`
//! writes them.

use std::collections::{BTreeSet, HashMap};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use domain::dto::flag::{FlagRevealPage, FlagRevealResponse, RevealedChallenge};
use domain::dto::team::TeamRole;
use domain::entities::{challenges, flag_reveals, workspaces};
use domain::flag::Flag;
use domain::types::AuditAction;
use sea_orm::prelude::IpNetwork;
use sea_orm::sea_query::{Expr, ExprTrait, Func, LockType};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait,
    DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
    TransactionTrait,
};
use uuid::Uuid;

use crate::audit_service::{self, AuditContext, AuditError, AuditTarget};
use crate::background::Shutdown;
use crate::challenge_service::{ChallengeError, challenge_by_slug};
use crate::flag_cipher::{CipherError, FlagKeys, KeyId};
use crate::log_error::brief;
use crate::{people, workspace_service};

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

    /// 422, as `invalid_cursor`.
    #[error("the cursor of a page of reveals is not one of ours")]
    InvalidCursor,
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

/// Reveals on one page of `list_reveals`.
pub const REVEALS_PER_PAGE: u64 = 50;

/// Where a page of reveals ended: the next one starts right after it.
///
/// Not signed. The workspace and the caller's role are checked on every page,
/// so a cursor made up only names another place in the same list.
struct RevealCursor {
    at: DateTime<Utc>,
    id: Uuid,
}

impl RevealCursor {
    const VERSION: u8 = 1;
    const BYTES: usize = 1 + 8 + 16;

    fn encode(&self) -> String {
        let mut bytes = Vec::with_capacity(Self::BYTES);
        bytes.push(Self::VERSION);
        // PostgreSQL keeps microseconds, so nothing is lost.
        bytes.extend(self.at.timestamp_micros().to_be_bytes());
        bytes.extend(self.id.as_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn parse(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let bytes: [u8; Self::BYTES] = bytes.try_into().ok()?;
        let (version, rest) = bytes.split_first()?;
        let (micros, id) = rest.split_first_chunk::<8>()?;
        let micros = i64::from_be_bytes(*micros);
        // Before 1970 there is no reveal, and further back no timestamp of
        // PostgreSQL's: comparing with one would be an error of the database.
        if *version != Self::VERSION || micros < 0 {
            return None;
        }
        Some(Self {
            at: DateTime::from_timestamp_micros(micros)?,
            id: Uuid::from_slice(id).ok()?,
        })
    }
}

/// Who read which flag of the workspace, the latest first, a page at a time.
/// Admin and up; an archived workspace still answers.
///
/// The address each came from is not read here, so it cannot be shown: it is
/// kept for whoever runs the instance.
pub async fn list_reveals(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    cursor: Option<&str>,
) -> Result<FlagRevealPage, RevealError> {
    let (workspace, membership) =
        workspace_service::get_workspace_for_member_by_id(db, workspace_id, actor_id)
            .await
            .map_err(ChallengeError::from)?;
    if !membership.satisfies(TeamRole::Admin) {
        return Err(ChallengeError::InsufficientRole.into());
    }
    let after = cursor
        .map(|text| RevealCursor::parse(text).ok_or(RevealError::InvalidCursor))
        .transpose()?;

    let mut query = flag_reveals::Entity::find()
        .select_only()
        .column(flag_reveals::Column::Id)
        .column(flag_reveals::Column::ChallengeId)
        .column(flag_reveals::Column::UserId)
        .column(flag_reveals::Column::CreatedAt)
        .filter(flag_reveals::Column::WorkspaceId.eq(workspace.id))
        .order_by_desc(flag_reveals::Column::CreatedAt)
        .order_by_desc(flag_reveals::Column::Id)
        // One more than shown, to know whether there is another page.
        .limit(REVEALS_PER_PAGE + 1);
    if let Some(RevealCursor { at, id }) = after {
        let place = Expr::tuple([
            Expr::col(flag_reveals::Column::CreatedAt),
            Expr::col(flag_reveals::Column::Id),
        ]);
        query = query.filter(place.lt(Expr::tuple([Expr::val(at), Expr::val(id)])));
    }
    let mut rows: Vec<(Uuid, Uuid, Option<Uuid>, DateTime<Utc>)> =
        query.into_tuple().all(db).await?;

    let more = rows.len() as u64 > REVEALS_PER_PAGE;
    rows.truncate(REVEALS_PER_PAGE as usize);
    let next_cursor = rows
        .last()
        .filter(|_| more)
        .map(|(id, _, _, at)| RevealCursor { at: *at, id: *id }.encode());

    let people = people::load(db, rows.iter().map(|(_, _, user, _)| *user)).await?;
    let ids: BTreeSet<Uuid> = rows.iter().map(|(_, challenge, _, _)| *challenge).collect();
    // The trace has no foreign key to the challenge, which it outlives.
    let challenges: HashMap<Uuid, RevealedChallenge> = challenges::Entity::find()
        .select_only()
        .column(challenges::Column::Id)
        .column(challenges::Column::Slug)
        .column(challenges::Column::Name)
        .filter(challenges::Column::WorkspaceId.eq(workspace.id))
        .filter(challenges::Column::Id.is_in(ids))
        .into_tuple::<(Uuid, String, String)>()
        .all(db)
        .await?
        .into_iter()
        .map(|(id, slug, name)| (id, RevealedChallenge { id, slug, name }))
        .collect();

    Ok(FlagRevealPage {
        reveals: rows
            .into_iter()
            .map(|(id, challenge, user, at)| FlagRevealResponse {
                id,
                revealed_at: at,
                user: user.and_then(|user| people.get(&user).cloned()),
                challenge: challenges.get(&challenge).cloned(),
            })
            .collect(),
        next_cursor,
    })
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

/// How many flags are looked at together, by what goes through all of them.
const PAGE: u64 = 100;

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
         the key {current}{}. {}",
        used.flags,
        used.id,
        match previous {
            Some(previous) => format!(", PWNFORGE_FLAG_KEY_PREVIOUS the key {previous}"),
            None => String::new(),
        },
        how_to_recover(used.id)
    )]
    NotConfigured {
        used: KeyUse,
        current: KeyId,
        previous: Option<KeyId>,
    },

    /// Another key of the same id, one in 256, or a database changed by hand.
    #[error(
        "{} flag(s) in this database are encrypted with a key of the id {}, and the key of that \
         id given here opens none of them: it is not the same one. {}",
        used.flags,
        used.id,
        how_to_recover(used.id)
    )]
    OpensNothing { used: KeyUse },
}

/// What the operator does about flags under a key the instance does not have.
/// `README.md` gives the same command: the CLI runs in a container of its own,
/// since the backend's does not start.
fn how_to_recover(id: KeyId) -> String {
    format!(
        "After restoring a backup, set PWNFORGE_FLAG_KEY to the key in use when it was taken. \
         When changing keys, put the former one in PWNFORGE_FLAG_KEY_PREVIOUS. If that key is \
         lost, so are these flags; to erase them for good and start: docker compose run --rm \
         --entrypoint pwnforge-admin backend flags forget {id}. See \"The flag key\" in \
         README.md."
    )
}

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
                previous: keys.previous_id(),
            });
        }
        if !opens_one(conn, keys, used.id).await? {
            return Err(KeyCheckError::OpensNothing { used });
        }
    }
    Ok(())
}

/// Whether a flag under the key `id` opens, the latest first. The first one
/// that does answers: they are all read only when the key is not the right one,
/// and a run of damaged rows does not pass for a wrong key.
pub async fn opens_one<C: ConnectionTrait>(
    conn: &C,
    keys: &FlagKeys,
    id: KeyId,
) -> Result<bool, DbErr> {
    if !keys.knows(id) {
        return Ok(false);
    }
    let mut before = None;
    loop {
        let page = challenges::Entity::find()
            .find_also_related(workspaces::Entity)
            .filter(challenges::Column::FlagEncrypted.is_not_null())
            .filter(key_byte().eq(i32::from(id.byte())))
            .apply_if(before, |query, before: Uuid| {
                query.filter(challenges::Column::Id.lt(before))
            })
            .order_by_desc(challenges::Column::Id)
            .limit(PAGE)
            .all(conn)
            .await?;
        let Some((last, _)) = page.last() else {
            return Ok(false);
        };
        before = Some(last.id);

        let opens = page.iter().any(|(challenge, workspace)| {
            let (Some(workspace), Some(blob)) = (workspace, &challenge.flag_encrypted) else {
                return false;
            };
            keys.open(workspace, challenge, blob).is_ok()
        });
        if opens {
            return Ok(true);
        }
    }
}

/// What one pass did about the flags the current key did not encrypt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Resealed {
    /// Now under the current key.
    pub resealed: u64,
    /// Left as they are, since they do not open. Each is logged.
    pub unreadable: u64,
    /// Still under another key once the pass ended: the unreadable ones, and
    /// those a shutdown left for the next pass.
    pub remaining: u64,
}

/// Encrypts again, with the current key, the flags the former one encrypted.
/// `None` without a former key: there is nothing to do. Run by the cleanup
/// task, whose first pass follows the startup; a shutdown stops it between two
/// flags, and the next pass goes on with what is left.
///
/// A flag is readable at every moment: both keys open, and each flag passes
/// from one to the other in a transaction of its own. Neither `updated_at` nor
/// the feed says anything, since nothing anyone typed changed.
pub async fn reseal(
    db: &DatabaseConnection,
    keys: &FlagKeys,
    shutdown: &Shutdown,
) -> Result<Option<Resealed>, DbErr> {
    if keys.previous_id().is_none() {
        return Ok(None);
    }
    let not_current = || {
        challenges::Entity::find()
            .select_only()
            .column(challenges::Column::Id)
            .filter(challenges::Column::FlagEncrypted.is_not_null())
            .filter(key_byte().ne(i32::from(keys.current_id().byte())))
    };

    let mut pass = Resealed::default();
    let mut after = None;
    'pass: loop {
        let ids: Vec<Uuid> = not_current()
            .apply_if(after, |query, after: Uuid| {
                query.filter(challenges::Column::Id.gt(after))
            })
            .order_by_asc(challenges::Column::Id)
            .limit(PAGE)
            .into_tuple()
            .all(db)
            .await?;
        let Some(last) = ids.last() else { break };
        after = Some(*last);

        for id in ids {
            if shutdown.requested() {
                break 'pass;
            }
            match reseal_one(db, keys, id).await? {
                Some(Ok(())) => pass.resealed += 1,
                Some(Err(error)) => {
                    tracing::error!(challenge = %id, error = %brief(&error), "a flag stays under its former key");
                    pass.unreadable += 1;
                }
                None => {}
            }
        }
    }

    // Counted rather than deduced: it is what allows the former key to go.
    pass.remaining = keys_in_use(db)
        .await?
        .iter()
        .filter(|used| used.id != keys.current_id())
        .map(|used| used.flags)
        .sum();
    Ok(Some(pass))
}

/// One flag, on its row locked as every write on a challenge locks it, and read
/// again under that lock: a correction, an unsolve or a deletion that came
/// first is not undone, and one that comes next waits. It takes no other lock.
///
/// `None` when there is nothing left to do.
async fn reseal_one(
    db: &DatabaseConnection,
    keys: &FlagKeys,
    id: Uuid,
) -> Result<Option<Result<(), CipherError>>, DbErr> {
    let txn = db.begin().await?;
    let Some(challenge) = challenges::Entity::find_by_id(id)
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    let Some(blob) = &challenge.flag_encrypted else {
        return Ok(None);
    };
    if KeyId::of(blob) == Some(keys.current_id()) {
        return Ok(None);
    }
    // Not locked: its salt never changes, and it cannot go while the
    // challenge is held.
    let Some(workspace) = workspaces::Entity::find_by_id(challenge.workspace_id)
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };

    let sealed = keys
        .open(&workspace, &challenge, blob)
        .and_then(|flag| keys.seal(&workspace, &challenge, &flag));
    let sealed = match sealed {
        Ok(sealed) => sealed,
        Err(error) => return Ok(Some(Err(error))),
    };
    challenges::ActiveModel {
        id: Unchanged(id),
        flag_encrypted: Set(Some(sealed)),
        ..Default::default()
    }
    .update(&txn)
    .await?;
    txn.commit().await?;
    Ok(Some(Ok(())))
}

#[derive(Debug, thiserror::Error)]
pub enum ForgetError {
    #[error(transparent)]
    Db(#[from] DbErr),
    #[error(transparent)]
    Audit(#[from] AuditError),
    #[error("no flag in this database is encrypted with the key {0}")]
    NoFlag(KeyId),
    #[error(
        "the key {0} is configured and opens its flags: nothing is lost, and nothing was erased"
    )]
    StillOpens(KeyId),
}

/// Erases for good every flag encrypted with the key `id`, once that key is
/// lost. Refused while the key is configured and opens one of them. The
/// challenges stay solved, and the audit log keeps how many flags went.
pub async fn forget(
    db: &DatabaseConnection,
    keys: &FlagKeys,
    id: KeyId,
    ctx: &AuditContext,
) -> Result<KeyUse, ForgetError> {
    let txn = db.begin().await?;
    // Locked before anything is decided, and erased by id: a flag written
    // meanwhile is not one of them, whatever its key.
    let rows: Vec<(Uuid, Uuid)> = challenges::Entity::find()
        .select_only()
        .column(challenges::Column::Id)
        .column(challenges::Column::WorkspaceId)
        .filter(challenges::Column::FlagEncrypted.is_not_null())
        .filter(key_byte().eq(i32::from(id.byte())))
        .order_by_asc(challenges::Column::Id)
        .lock(LockType::NoKeyUpdate)
        .into_tuple()
        .all(&txn)
        .await?;
    if rows.is_empty() {
        return Err(ForgetError::NoFlag(id));
    }
    if opens_one(&txn, keys, id).await? {
        return Err(ForgetError::StillOpens(id));
    }

    let now = Utc::now();
    let mut erased = 0;
    for batch in rows.chunks(BATCH_SIZE as usize) {
        let result = challenges::Entity::update_many()
            .set(challenges::ActiveModel {
                flag_encrypted: Set(None),
                updated_at: Set(now.into()),
                ..Default::default()
            })
            .filter(challenges::Column::Id.is_in(batch.iter().map(|(id, _)| *id)))
            .exec(&txn)
            .await?;
        erased += result.rows_affected;
    }
    let workspaces: std::collections::BTreeSet<Uuid> =
        rows.iter().map(|(_, workspace)| *workspace).collect();
    let used = KeyUse {
        id,
        flags: erased,
        workspaces: workspaces.len() as u64,
    };

    audit_service::record(
        &txn,
        AuditAction::FlagsForgotten,
        ctx,
        AuditTarget {
            user_id: None,
            team_id: None,
            workspace_id: None,
        },
        None,
        serde_json::json!({
            "key": id.to_string(),
            "flags": used.flags,
            "workspaces": used.workspaces,
        }),
    )
    .await?;
    txn.commit().await?;
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_comes_back_as_it_went() {
        let at = DateTime::from_timestamp_micros(1_798_000_000_123_456).expect("a date");
        let id = Uuid::now_v7();
        let text = RevealCursor { at, id }.encode();
        let read = RevealCursor::parse(&text).expect("ours");
        assert_eq!((read.at, read.id), (at, id));
    }

    #[test]
    fn a_cursor_that_is_not_ours_is_refused() {
        let raw = |version: u8, micros: i64| {
            let mut bytes = vec![version];
            bytes.extend(micros.to_be_bytes());
            bytes.extend([7; 16]);
            URL_SAFE_NO_PAD.encode(bytes)
        };
        assert!(RevealCursor::parse(&raw(1, 0)).is_some());
        let whole = raw(1, 5);
        for text in [
            "",
            "x",
            "not base64!",
            &whole[..whole.len() - 1],
            &format!("{whole}AAAA"),
            &format!("{whole}=="),
            &raw(0, 5),
            &raw(2, 5),
            // PostgreSQL has no such dates.
            &raw(1, -1),
            &raw(1, i64::MIN),
            &raw(1, i64::MAX),
        ] {
            assert!(RevealCursor::parse(text).is_none(), "{text}");
        }
    }
}

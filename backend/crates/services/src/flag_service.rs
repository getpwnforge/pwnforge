// backend/crates/services/src/flag_service.rs

//! The flags stored in the database, and the key they are encrypted with.
//! `flag_cipher` seals and opens one; this is what looks at all of them.

use domain::entities::{challenges, workspaces};
use sea_orm::sea_query::{Expr, ExprTrait, Func};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};

use crate::flag_cipher::{FlagKeys, KeyId};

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

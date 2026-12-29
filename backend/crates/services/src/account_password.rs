//! The only place that writes the password of an existing account.
//!
//! A password write is more than one UPDATE: it has to be ordered against
//! every other one, and it has to end what the old password opened. Done by
//! each caller on its own, the steps drifted: a change in flight overwrote a
//! reset forced by an administrator, and left the pending reset links alive.

use crate::auth_token_service::{self, AuthTokenError};
use crate::session_service::{self, SessionError};
use domain::entities::users;
use domain::types::{RevokedReason, TokenKind};
use sea_orm::{ColumnTrait, DatabaseTransaction, DbErr, EntityTrait, QueryFilter, sea_query::Expr};
use thiserror::Error;
use uuid::Uuid;

/// What entitles the caller to replace the password. Checked under the
/// account's lock, so it still holds when the new one is written.
#[derive(Debug, Clone, Copy)]
pub(crate) enum PasswordProof<'a> {
    /// The caller verified the current password against this hash.
    CurrentHash(&'a str),
    /// The caller presents this reset link, which is spent here.
    ResetLink(&'a str),
    /// An administrator forces it.
    Operator,
}

#[derive(Debug, Error)]
pub(crate) enum PasswordWriteError {
    /// The account is gone, or its password is no longer the one the caller
    /// verified.
    #[error("the password changed since it was verified")]
    Superseded,

    #[error(transparent)]
    Link(#[from] AuthTokenError),

    #[error(transparent)]
    Session(#[from] SessionError),

    #[error(transparent)]
    Db(#[from] DbErr),
}

/// Writes `new_hash`, spends every pending reset link and revokes every
/// session but the one behind the `spare` refresh token, if it belongs to the
/// account. Answers how many sessions it revoked.
///
/// The account's row is taken first (see `session_service::lock_user`), and
/// the proof is checked after that: a write that waited behind another one
/// finds the password or the link it relied on gone, and changes nothing.
///
/// Takes a transaction, not a connection: the caller adds what goes with the
/// write, an audit entry for instance, and commits.
pub(crate) async fn write(
    txn: &DatabaseTransaction,
    user_id: Uuid,
    proof: PasswordProof<'_>,
    new_hash: String,
    reason: RevokedReason,
    spare: Option<&str>,
) -> Result<u64, PasswordWriteError> {
    let account = session_service::lock_user(txn, user_id)
        .await?
        .ok_or(PasswordWriteError::Superseded)?;

    match proof {
        // Comparing the hashes is enough to see any write in between: the
        // salt is random, so even the same password hashes differently.
        PasswordProof::CurrentHash(verified) if account.password_hash != verified => {
            return Err(PasswordWriteError::Superseded);
        }
        PasswordProof::ResetLink(secret) => {
            auth_token_service::consume(txn, secret, TokenKind::PasswordReset).await?;
        }
        PasswordProof::CurrentHash(_) | PasswordProof::Operator => {}
    }

    users::Entity::update_many()
        .col_expr(users::Column::UpdatedAt, Expr::current_timestamp())
        .col_expr(users::Column::PasswordHash, Expr::value(new_hash))
        .filter(users::Column::Id.eq(user_id))
        .exec(txn)
        .await?;

    // A link mailed before this write would hand the account back to whoever
    // holds it.
    auth_token_service::invalidate_pending(txn, user_id, TokenKind::PasswordReset).await?;

    // Looked up within the account: a cookie of another one spares nothing.
    let except = match spare {
        Some(secret) => session_service::find_session_id(txn, secret, user_id).await?,
        None => None,
    };

    Ok(session_service::revoke_all(txn, user_id, reason, except).await?)
}

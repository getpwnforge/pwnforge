use crate::{
    account_password::{self, PasswordProof, PasswordWriteError},
    audit_service::{self, AuditContext, AuditError},
    auth_service,
    auth_token_service::{self, AuthTokenError},
    background::Shutdown,
    config::Config,
    departure_service,
    email_service::{self, EmailError},
    object_purge_service::{self, ObjectsToPurge},
    password_service::{self, PasswordError},
    session_service::{self, SessionError},
    storage_service::{AvatarKind, ObjectStore},
    suspension_cache,
    team_service::{self, Succession, TeamError},
    workspace_invitation_service,
    workspace_service::{self, WorkspaceError},
};
use chrono::{DateTime, Duration, Utc};
use domain::dto::workspace::WorkspaceMode;
use domain::entities::{legal_acceptances, user_emails, users, workspaces};
use domain::legal::AcceptanceMethod;
use redis::aio::ConnectionManager;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait, ExprTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Select, Statement, TransactionTrait,
    prelude::DateTimeWithTimeZone,
    sea_query::{Expr, Query},
};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum AdminError {
    /// Target row is gone. Callers surface 404, never 403: a non-admin must
    /// not learn that the admin surface exists.
    #[error("user not found")]
    UserNotFound,

    #[error("user is not suspended")]
    UserNotSuspended,

    /// Refused so an instance cannot be left with no administrator.
    #[error("last admin")]
    LastAdmin,

    /// An admin acting on their own account, where it makes no sense.
    #[error("self target")]
    SelfTarget,

    /// An account selected by `purge_unverified_accounts` that no longer
    /// meets its criteria once locked: verified, or promoted, meanwhile.
    #[error("account no longer meets the purge criteria")]
    NoLongerPurgeable,

    /// A deletion request for the Captain of teams that have other members,
    /// named here by slug: each needs its Captain role transferred first.
    #[error("captain of teams with other members, transfer first: {}", .teams.join(", "))]
    CaptainMustTransfer { teams: Vec<String> },

    #[error(transparent)]
    Session(#[from] SessionError),

    #[error(transparent)]
    AuthToken(#[from] AuthTokenError),

    #[error(transparent)]
    Email(#[from] EmailError),

    #[error(transparent)]
    Audit(#[from] AuditError),

    #[error(transparent)]
    Db(#[from] DbErr),

    #[error(transparent)]
    Password(#[from] PasswordError),

    /// Deleting an account's solo workspaces failed.
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),

    /// Handing on or deleting a team the account is Captain of failed.
    #[error(transparent)]
    Team(#[from] TeamError),
}

impl From<PasswordWriteError> for AdminError {
    fn from(err: PasswordWriteError) -> Self {
        match err {
            // Forced, so nothing was verified: the account itself is gone.
            PasswordWriteError::Superseded => AdminError::UserNotFound,
            PasswordWriteError::Link(err) => err.into(),
            PasswordWriteError::Session(err) => err.into(),
            PasswordWriteError::Db(err) => err.into(),
        }
    }
}

/// Suspends an account, optionally until a date.
pub async fn suspend_user(
    db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    config: &Config,
    ctx: &AuditContext,
    user_id: Uuid,
    until: Option<DateTimeWithTimeZone>,
    reason: &str,
) -> Result<(), AdminError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    if Some(user.id) == ctx.actor_id {
        return Err(AdminError::SelfTarget);
    }

    let primary_email = auth_service::primary_email(db, user.id).await?;

    let txn = db.begin().await?;

    users::Entity::update_many()
        .col_expr(users::Column::UpdatedAt, Expr::current_timestamp())
        .col_expr(users::Column::SuspendedAt, Expr::current_timestamp())
        .col_expr(users::Column::SuspendedUntil, Expr::value(until))
        .col_expr(
            users::Column::SuspendedReason,
            Expr::value(reason.to_owned()),
        )
        .col_expr(users::Column::SuspendedBy, Expr::value(ctx.actor_id))
        .filter(users::Column::Id.eq(user.id))
        .exec(&txn)
        .await?;

    let revoked_count = session_service::revoke_all(
        &txn,
        user.id,
        domain::types::RevokedReason::AdminRevoked,
        None,
    )
    .await?;

    // Record the action after the session revocation, so the log entry is not lost if the transaction fails.
    audit_service::record(
        &txn,
        domain::types::AuditAction::UserSuspend,
        ctx,
        audit_service::AuditTarget {
            user_id: Some(user.id),
            team_id: None,
            workspace_id: None,
        },
        Some(reason),
        serde_json::json!({
            "previous": {
                "suspended_at": user.suspended_at,
                "suspended_until": user.suspended_until,
                "suspended_reason": user.suspended_reason,
                "suspended_by": user.suspended_by,
            },
            "applied": {
                "suspended_until": until,
            },
            "sessions_revoked": revoked_count,
        }),
    )
    .await?;

    txn.commit().await?;

    // The suspended state, not a deletion of the entry: a request that read
    // the account before this commit could otherwise cache it as active again.
    suspension_cache::store_blocked(db, redis, user.id).await;

    // Send an email alert to the user, if they have a primary email. This is best-effort: the account is already suspended, and the transaction has committed.
    if let Some(email) = primary_email {
        let until_detail = until
            .map(email_service::SuspensionDuration::Until)
            .or(Some(email_service::SuspensionDuration::Permanent));

        if let Err(err) = email_service::send_account_notice(
            config,
            &email.email,
            &user.locale,
            email_service::AccountEventKind::Suspended,
            email_service::AccountEventDetails {
                username: user.username.clone(),
                until: until_detail,
                purge_date: None,
            },
        )
        .await
        {
            tracing::warn!(error = ?err, %user_id, "failed to send suspension notice mail");
        }
    }

    Ok(())
}

/// Lifts a suspension, whether it had a deadline or not.
pub async fn unsuspend_user(
    db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    config: &Config,
    ctx: &AuditContext,
    user_id: Uuid,
    reason: Option<&str>,
) -> Result<(), AdminError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    if let suspended_at = user.suspended_at
        && suspended_at.is_none()
    {
        // Not suspended, return information to the admin.
        return Err(AdminError::UserNotSuspended);
    }

    let primary_email = auth_service::primary_email(db, user.id).await?;

    let txn = db.begin().await?;

    users::Entity::update_many()
        .col_expr(users::Column::UpdatedAt, Expr::current_timestamp())
        .col_expr(
            users::Column::SuspendedAt,
            Expr::value(None::<DateTimeWithTimeZone>),
        )
        .col_expr(
            users::Column::SuspendedUntil,
            Expr::value(None::<DateTimeWithTimeZone>),
        )
        .col_expr(users::Column::SuspendedReason, Expr::value(None::<String>))
        .col_expr(users::Column::SuspendedBy, Expr::value(None::<Uuid>))
        .filter(users::Column::Id.eq(user.id))
        .exec(&txn)
        .await?;

    // Record the action after the session revocation, so the log entry is not lost if the transaction fails.
    audit_service::record(
        &txn,
        domain::types::AuditAction::UserUnsuspend,
        ctx,
        audit_service::AuditTarget {
            user_id: Some(user.id),
            team_id: None,
            workspace_id: None,
        },
        reason,
        serde_json::json!({
            "previous": {
                "suspended_at": user.suspended_at,
                "suspended_until": user.suspended_until,
                "suspended_reason": user.suspended_reason,
                "suspended_by": user.suspended_by,
            },
        }),
    )
    .await?;

    txn.commit().await?;

    suspension_cache::clear(redis, user.id).await;

    if let Some(primary_email) = primary_email
        && let Err(err) = email_service::send_account_notice(
            config,
            &primary_email.email,
            &user.locale,
            email_service::AccountEventKind::Unsuspended,
            email_service::AccountEventDetails {
                username: user.username.clone(),
                until: None,
                purge_date: None,
            },
        )
        .await
    {
        tracing::warn!(error = ?err, %user_id, "failed to send account suspension mail");
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionKind {
    Standard,
    IllicitContent,
    SecurityThreat,
}

impl DeletionKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::IllicitContent => "illicit_content",
            Self::SecurityThreat => "security_threat",
        }
    }
}

/// What an administrator asks for when deleting an account.
pub struct DeletionRequest<'a> {
    pub kind: DeletionKind,
    pub reason: Option<&'a str>,
}

/// Deletes or schedules the deletion of an account, depending on `kind`.
/// `Standard` opens the 30-day grace period promised in the Terms (§16.5):
/// the row is marked, not removed, and a cron job (`purge_scheduled_deletions`)
/// performs the actual cascade delete once `purge_scheduled_at` is reached.
/// `IllicitContent`/`SecurityThreat` bypass the grace period entirely, same
/// immediate cascade as before.
///
/// A `Standard` request is refused while the account is the Captain of a
/// team that has other members: the role goes to one of them by transfer
/// first. An immediate deletion does not wait for that, and hands each such
/// team to a successor itself (see `delete_account_rows`).
pub async fn delete_user(
    db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    store: &ObjectStore,
    config: &Config,
    ctx: &AuditContext,
    user_id: Uuid,
    request: DeletionRequest<'_>,
) -> Result<(), AdminError> {
    let DeletionRequest { kind, reason } = request;

    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    if Some(user.id) == ctx.actor_id {
        return Err(AdminError::SelfTarget);
    }

    let primary_email = auth_service::primary_email(db, user.id).await?;

    let purge_date: Option<DateTimeWithTimeZone> = match kind {
        DeletionKind::Standard => {
            let txn = db.begin().await?;

            // A scheduled account leaves the administrator count.
            ensure_not_last_admin(&txn, user.id).await?;

            // Locked before the check: a transfer naming this account Captain
            // takes the same row, so it either lands first and is refused
            // here, or waits and then finds the account scheduled.
            users::Entity::find_by_id(user.id)
                .lock_exclusive()
                .one(&txn)
                .await?
                .ok_or(AdminError::UserNotFound)?;

            let captained = team_service::captained_teams_with_others(&txn, user.id).await?;
            if !captained.is_empty() {
                return Err(AdminError::CaptainMustTransfer {
                    teams: captained.into_iter().map(|team| team.slug).collect(),
                });
            }

            let purge_scheduled_at = (Utc::now() + Duration::days(30)).fixed_offset();

            users::Entity::update_many()
                .col_expr(users::Column::UpdatedAt, Expr::current_timestamp())
                .col_expr(
                    users::Column::PurgeScheduledAt,
                    Expr::value(purge_scheduled_at),
                )
                .col_expr(
                    users::Column::DeletionRequestedBy,
                    Expr::value(ctx.actor_id),
                )
                .filter(users::Column::Id.eq(user.id))
                .exec(&txn)
                .await?;

            session_service::revoke_all(
                &txn,
                user.id,
                domain::types::RevokedReason::AdminRevoked,
                None,
            )
            .await?;

            audit_service::record(
                &txn,
                domain::types::AuditAction::UserDeletionScheduled,
                ctx,
                audit_service::AuditTarget { user_id: Some(user.id), team_id: None, workspace_id: None },
                reason,
                serde_json::json!({ "kind": kind.as_str(), "purge_scheduled_at": purge_scheduled_at }),
            )
            .await?;

            txn.commit().await?;
            Some(purge_scheduled_at)
        }
        DeletionKind::IllicitContent | DeletionKind::SecurityThreat => {
            let record = DeletionRecord {
                action: domain::types::AuditAction::UserDeleteByAdmin,
                ctx,
                reason,
                kind: DeletionCause::Requested(kind),
                details: serde_json::json!({
                    "is_instance_admin": user.is_instance_admin,
                    "created_at": user.created_at,
                }),
            };

            delete_account(db, store, user.id, record).await?;
            None
        }
    };

    suspension_cache::store_blocked(db, redis, user.id).await;

    if let Some(primary_email) = primary_email {
        let event_kind = match kind {
            DeletionKind::Standard => email_service::AccountEventKind::DeletionScheduled,
            DeletionKind::IllicitContent | DeletionKind::SecurityThreat => {
                email_service::AccountEventKind::Deleted
            }
        };

        if let Err(err) = email_service::send_account_notice(
            config,
            &primary_email.email,
            &user.locale,
            event_kind,
            email_service::AccountEventDetails {
                username: user.username.clone(),
                until: None,
                purge_date,
            },
        )
        .await
        {
            tracing::warn!(error = ?err, %user_id, "failed to send account deletion mail");
        }
    }

    Ok(())
}

pub async fn cancel_deletion(
    db: &DatabaseConnection,
    config: &Config,
    ctx: &AuditContext,
    user_id: Uuid,
    reason: Option<&str>,
) -> Result<(), AdminError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    if user.purge_scheduled_at.is_none() {
        return Err(AdminError::UserNotSuspended);
    }

    let primary_email = auth_service::primary_email(db, user.id).await?;

    let txn = db.begin().await?;

    users::Entity::update_many()
        .col_expr(users::Column::UpdatedAt, Expr::current_timestamp())
        .col_expr(
            users::Column::PurgeScheduledAt,
            Expr::value(None::<DateTimeWithTimeZone>),
        )
        .col_expr(
            users::Column::DeletionRequestedBy,
            Expr::value(None::<Uuid>),
        )
        .filter(users::Column::Id.eq(user.id))
        .exec(&txn)
        .await?;

    audit_service::record(
        &txn,
        domain::types::AuditAction::UserDeletionCancelled,
        ctx,
        audit_service::AuditTarget {
            user_id: Some(user.id),
            team_id: None,
            workspace_id: None,
        },
        reason,
        serde_json::json!({ "previous": { "purge_scheduled_at": user.purge_scheduled_at } }),
    )
    .await?;

    txn.commit().await?;

    if let Some(primary_email) = primary_email
        && let Err(err) = email_service::send_account_notice(
            config,
            &primary_email.email,
            &user.locale,
            email_service::AccountEventKind::DeletionCancelled,
            email_service::AccountEventDetails {
                username: user.username.clone(),
                until: None,
                purge_date: None,
            },
        )
        .await
    {
        tracing::warn!(error = ?err, %user_id, "failed to send account deletion cancellation mail");
    }

    Ok(())
}

/// Grants instance administrator rights.
pub async fn promote_admin(
    db: &DatabaseConnection,
    config: &Config,
    ctx: &AuditContext,
    user_id: Uuid,
    reason: Option<&str>,
) -> Result<(), AdminError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    if user.is_instance_admin {
        return Ok(());
    }

    let primary_email = auth_service::primary_email(db, user.id).await?;

    let count = admin_count(db).await?;

    let txn = db.begin().await?;

    users::Entity::update_many()
        .col_expr(users::Column::UpdatedAt, Expr::current_timestamp())
        .col_expr(users::Column::IsInstanceAdmin, Expr::value(true))
        .filter(users::Column::Id.eq(user.id))
        .exec(&txn)
        .await?;

    // Record the action after the session revocation, so the log entry is not lost if the transaction fails.
    audit_service::record(
        &txn,
        domain::types::AuditAction::UserPromoteAdmin,
        ctx,
        audit_service::AuditTarget {
            user_id: Some(user.id),
            team_id: None,
            workspace_id: None,
        },
        reason,
        serde_json::json!({
            "previous": { "is_instance_admin": user.is_instance_admin },
            "admin_count_after": count,
        }),
    )
    .await?;

    txn.commit().await?;

    if let Some(primary_email) = primary_email
        && let Err(err) = email_service::send_account_notice(
            config,
            &primary_email.email,
            &user.locale,
            email_service::AccountEventKind::PromotedAdmin,
            email_service::AccountEventDetails {
                username: user.username.clone(),
                until: None,
                purge_date: None,
            },
        )
        .await
    {
        tracing::warn!(error = ?err, %user_id, "failed to send account promotion mail");
    }

    Ok(())
}

/// Revokes instance administrator rights.
pub async fn demote_admin(
    db: &DatabaseConnection,
    config: &Config,
    ctx: &AuditContext,
    user_id: Uuid,
    reason: Option<&str>,
) -> Result<(), AdminError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    if !user.is_instance_admin {
        return Ok(());
    }

    let primary_email = auth_service::primary_email(db, user.id).await?;

    // Transaction: clear is_instance_admin, record UserDemoteAdmin.
    let txn = db.begin().await?;

    let (user, count) = ensure_not_last_admin(&txn, user.id).await?;
    // Demoted by another operation while this one waited on the lock.
    if !user.is_instance_admin {
        return Ok(());
    }
    let counted = is_counted_admin(&user);

    if Some(user.id) == ctx.actor_id {
        return Err(AdminError::SelfTarget);
    }

    users::Entity::update_many()
        .col_expr(users::Column::UpdatedAt, Expr::current_timestamp())
        .col_expr(users::Column::IsInstanceAdmin, Expr::value(false))
        .filter(users::Column::Id.eq(user.id))
        .exec(&txn)
        .await?;

    audit_service::record(
        &txn,
        domain::types::AuditAction::UserDemoteAdmin,
        ctx,
        audit_service::AuditTarget {
            user_id: Some(user.id),
            team_id: None,
            workspace_id: None,
        },
        reason,
        serde_json::json!({
            "previous": { "is_instance_admin": user.is_instance_admin },
            "admin_count_after": if counted { count - 1 } else { count },
        }),
    )
    .await?;

    txn.commit().await?;

    if let Some(primary_email) = primary_email
        && let Err(err) = email_service::send_account_notice(
            config,
            &primary_email.email,
            &user.locale,
            email_service::AccountEventKind::DemotedAdmin,
            email_service::AccountEventDetails {
                username: user.username.clone(),
                until: None,
                purge_date: None,
            },
        )
        .await
    {
        tracing::warn!(error = ?err, %user_id, "failed to send account demotion mail");
    }

    Ok(())
}

/// Forces a password reset on an account believed to be compromised.
pub async fn force_password_reset(
    db: &DatabaseConnection,
    config: &Config,
    ctx: &AuditContext,
    user_id: Uuid,
    reason: Option<&str>,
) -> Result<(), AdminError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    let primary_email = auth_service::primary_email(db, user.id)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    let locked_hash = password_service::unusable_hash().await?;

    let txn = db.begin().await?;

    // A reset by link or a change in progress either finishes before this
    // one, which then overrides it, or waits and finds its link spent or its
    // password replaced. The pending links go in this transaction, not in
    // `issue` after the commit: one that outlived the forced reset, because
    // the replacement could not be issued, would hand the account back to
    // whoever held it.
    let session_count = account_password::write(
        &txn,
        user.id,
        PasswordProof::Operator,
        locked_hash,
        domain::types::RevokedReason::AdminForcePasswordReset,
        None,
    )
    .await?;

    audit_service::record(
        &txn,
        domain::types::AuditAction::UserPasswordResetForce,
        ctx,
        audit_service::AuditTarget {
            user_id: Some(user.id),
            team_id: None,
            workspace_id: None,
        },
        reason,
        serde_json::json!({ "sessions_revoked": session_count }),
    )
    .await?;

    txn.commit().await?;

    let token = auth_token_service::issue(
        db,
        user.id,
        primary_email.id,
        domain::types::TokenKind::PasswordReset,
    )
    .await?;

    if let Err(err) =
        email_service::send_password_reset(config, &primary_email.email, &user.locale, &token).await
    {
        tracing::warn!(error = ?err, %user_id, "failed to send password reset mail");
    }

    Ok(())
}

/// Revokes every session without touching the password.
///
/// Lighter than a forced reset: use it when sessions may have leaked but the
/// password is believed intact.
pub async fn revoke_sessions(
    db: &DatabaseConnection,
    ctx: &AuditContext,
    user_id: Uuid,
    reason: Option<&str>,
) -> Result<u64, AdminError> {
    // Transaction: session_service::revoke_all(AdminRevoked, except: None),
    // then record UserSessionsRevokeAll with the count in meta.
    let txn = db.begin().await?;

    let revoked_count = session_service::revoke_all(
        &txn,
        user_id,
        domain::types::RevokedReason::AdminRevoked,
        None,
    )
    .await?;

    audit_service::record(
        &txn,
        domain::types::AuditAction::UserSessionsRevokeAll,
        ctx,
        audit_service::AuditTarget {
            user_id: Some(user_id),
            team_id: None,
            workspace_id: None,
        },
        reason,
        serde_json::json!({ "sessions_revoked": revoked_count }),
    )
    .await?;

    txn.commit().await?;

    Ok(revoked_count)
}

/// What one pass of `purge_scheduled_deletions` or
/// `purge_unverified_accounts` did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PurgeOutcome {
    pub purged: u64,
    pub failed: u64,
}

/// Deletes every account past its purge deadline. Called from the periodic
/// task in api/src/tasks/cleanup.rs, not from the CLI.
///
/// Cannot be a single bulk DELETE like the token cleanups: each row needs its
/// own UserPurged audit entry, same granularity as every other action here.
///
/// Each account is deleted on its own. One that fails is logged and left for
/// the next pass, and the accounts after it are still purged: the walk goes
/// by id, past the failures, so one account that cannot be deleted can
/// neither stop the pass nor be selected again until it ends.
pub async fn purge_scheduled_deletions(
    db: &DatabaseConnection,
    store: &ObjectStore,
    shutdown: &Shutdown,
) -> Result<PurgeOutcome, AdminError> {
    let due = Utc::now();

    purge_each(
        db,
        store,
        shutdown,
        users::Entity::find().filter(users::Column::PurgeScheduledAt.lte(due)),
        domain::types::AuditAction::UserPurged,
        // The request that scheduled it was a standard one.
        DeletionCause::Requested(DeletionKind::Standard),
    )
    .await
}

/// How many days a new account has to verify an address before
/// `purge_unverified_accounts` deletes it.
pub const UNVERIFIED_ACCOUNT_DAYS: i32 = 7;

/// Deletes every account that never verified an address in time, so that an
/// address registered by someone who does not own it is not held forever:
/// the owner could neither register with it nor sign in with it. Called from
/// the periodic task in api/src/tasks/cleanup.rs.
///
/// The criteria are those of `never_verified`, checked again inside each
/// deletion, under the account's locks: an address verified meanwhile keeps
/// the account. Each deletion goes through `delete_account`, with an audit
/// entry that names the account by id only. Like the scheduled purge, one
/// account that fails does not stop the others.
///
/// It assumes that verifying an address is mandatory. An account signs in
/// only with a verified address (`auth_service::authenticate` refuses any
/// other, whatever the configuration), every session and access token comes
/// from that sign-in, and an address stays verified once it is: an account
/// this deletes has never been usable. Any future setting that relaxes the
/// verification, or another way in such as an OAuth sign-in, must disable
/// this purge as well.
pub async fn purge_unverified_accounts(
    db: &DatabaseConnection,
    store: &ObjectStore,
    shutdown: &Shutdown,
) -> Result<PurgeOutcome, AdminError> {
    purge_each(
        db,
        store,
        shutdown,
        never_verified(),
        domain::types::AuditAction::UserUnverifiedPurged,
        DeletionCause::NeverVerified,
    )
    .await
}

/// The accounts `purge_unverified_accounts` deletes, on the database clock:
/// those of `awaiting_verification` created more than
/// `UNVERIFIED_ACCOUNT_DAYS` days ago.
fn never_verified() -> Select<users::Entity> {
    awaiting_verification().filter(Expr::col((users::Entity, users::Column::CreatedAt)).lt(
        Expr::cust_with_values(
            "now() - make_interval(days => $1)",
            [UNVERIFIED_ACCOUNT_DAYS],
        ),
    ))
}

/// Every criterion of the purge but the age: the accounts it deletes once
/// they are old enough.
/// - with none of their addresses verified, ever: an address is never
///   unverified once verified, so `verified_at` on each of them is the whole
///   history, and an address added but not verified yet counts as none;
/// - not an administrator;
/// - not the account the setup created: it alone holds the operator's
///   acceptance (`AcceptanceMethod::Operator`), which registration never
///   records. The admin CLI creates no account.
fn awaiting_verification() -> Select<users::Entity> {
    users::Entity::find()
        .filter(
            users::Column::Id.not_in_subquery(
                Query::select()
                    .column(user_emails::Column::UserId)
                    .from(user_emails::Entity)
                    .and_where(user_emails::Column::VerifiedAt.is_not_null())
                    .to_owned(),
            ),
        )
        .filter(users::Column::IsInstanceAdmin.eq(false))
        .filter(
            users::Column::Id.not_in_subquery(
                Query::select()
                    .column(legal_acceptances::Column::UserId)
                    .from(legal_acceptances::Entity)
                    .and_where(
                        legal_acceptances::Column::Method.eq(AcceptanceMethod::Operator.as_str()),
                    )
                    .to_owned(),
            ),
        )
}

/// When `purge_unverified_accounts` deletes this account, or `None` if it
/// never will: verified, an administrator, or the setup's account. The pass
/// runs every hour, so the account is gone within the hour that follows.
pub async fn unverified_deletion_date(
    db: &DatabaseConnection,
    user_id: Uuid,
) -> Result<Option<DateTime<Utc>>, DbErr> {
    let created_at: Option<DateTimeWithTimeZone> = awaiting_verification()
        .filter(users::Column::Id.eq(user_id))
        .select_only()
        .column(users::Column::CreatedAt)
        .into_tuple()
        .one(db)
        .await?;

    Ok(
        created_at
            .map(|at| at.with_timezone(&Utc) + Duration::days(UNVERIFIED_ACCOUNT_DAYS.into())),
    )
}

/// Deletes, one by one, every account `selection` finds, walking by id past
/// the failures (see `purge_scheduled_deletions`), until `shutdown` is
/// requested.
async fn purge_each(
    db: &DatabaseConnection,
    store: &ObjectStore,
    shutdown: &Shutdown,
    selection: Select<users::Entity>,
    action: domain::types::AuditAction,
    cause: DeletionCause,
) -> Result<PurgeOutcome, AdminError> {
    const BATCH_SIZE: u64 = 1000;
    let mut outcome = PurgeOutcome::default();
    let mut after: Option<Uuid> = None;

    // System-initiated: no human actor behind a purge.
    let ctx = AuditContext {
        actor_id: None,
        ip_address: None,
        user_agent: None,
    };

    loop {
        // A shutdown starts no new batch.
        if shutdown.requested() {
            break;
        }

        let mut batch = selection
            .clone()
            .select_only()
            .column(users::Column::Id)
            .order_by_asc(users::Column::Id)
            .limit(BATCH_SIZE);
        if let Some(after) = after {
            batch = batch.filter(users::Column::Id.gt(after));
        }
        let ids: Vec<Uuid> = batch.into_tuple().all(db).await?;

        let Some(last) = ids.last().copied() else {
            break;
        };

        for user_id in ids {
            // Nor a new account: each deletion is a transaction of its own,
            // so the ones done so far stay done.
            if shutdown.requested() {
                return Ok(outcome);
            }

            let record = DeletionRecord {
                action,
                ctx: &ctx,
                reason: None,
                kind: cause,
                details: serde_json::json!({}),
            };

            match delete_account(db, store, user_id, record).await {
                Ok(()) => outcome.purged += 1,
                // Selected, then changed before its deletion: nothing failed.
                Err(AdminError::NoLongerPurgeable) => {}
                Err(error) => {
                    tracing::error!(
                        %user_id,
                        ?error,
                        cause = cause.as_str(),
                        "purge of this account failed, moving on to the next"
                    );
                    outcome.failed += 1;
                }
            }
        }

        after = Some(last);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    Ok(outcome)
}

/// Why `delete_account` deletes an account, as its audit entry records it.
#[derive(Debug, Clone, Copy)]
enum DeletionCause {
    /// An administrator's request, carried out now or once its grace period
    /// is over.
    Requested(DeletionKind),
    /// No address verified in time (see `purge_unverified_accounts`).
    NeverVerified,
}

impl DeletionCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::Requested(kind) => kind.as_str(),
            Self::NeverVerified => "unverified",
        }
    }
}

/// The audit entry an account deletion writes, in the same transaction as
/// the deletion itself.
struct DeletionRecord<'a> {
    action: domain::types::AuditAction,
    ctx: &'a AuditContext,
    reason: Option<&'a str>,
    kind: DeletionCause,
    /// More about the account, as a JSON object; `delete_account` adds its
    /// id and `kind`. Never a username or an address: the entry outlives
    /// the account, and must not keep what the deletion removes.
    details: serde_json::Value,
}

/// Deletes one account and what is only its own, queuing their objects, in
/// one transaction, then purges those objects once it is committed. The
/// only path that deletes a user row: the purges and the immediate
/// deletions all come here.
async fn delete_account(
    db: &DatabaseConnection,
    store: &ObjectStore,
    user_id: Uuid,
    record: DeletionRecord<'_>,
) -> Result<(), AdminError> {
    let txn = db.begin().await?;

    ensure_not_last_admin(&txn, user_id).await?;

    if let DeletionCause::NeverVerified = record.kind {
        ensure_still_never_verified(&txn, user_id).await?;
    }

    // The account's id goes in the entry's own data, not only in its target:
    // `target_user_id` is set to NULL with the account, and the entry would
    // no longer say whom it was about.
    let mut meta = record.details;
    meta["user_id"] = serde_json::json!(user_id);
    meta["kind"] = serde_json::json!(record.kind.as_str());

    audit_service::record(
        &txn,
        record.action,
        record.ctx,
        audit_service::AuditTarget {
            user_id: Some(user_id),
            team_id: None,
            workspace_id: None,
        },
        record.reason,
        meta,
    )
    .await?;

    let queued = delete_account_rows(&txn, user_id, record.ctx)
        .await?
        .enqueue(&txn)
        .await?;
    txn.commit().await?;

    object_purge_service::purge(db, store, queued).await;
    Ok(())
}

/// The database half of `delete_account`: the account's solo workspaces, the
/// teams it is still Captain of, then the account. Returns every object the
/// caller queues before it commits.
///
/// A team it is still Captain of goes with it when it was the only member,
/// and otherwise gets a successor (`team_service::succeed_captain`), each
/// promotion audited under `ctx`. For the scheduled purge this is a safety
/// net: the request was refused while the account captained a team with
/// other members, but the team may have changed since. A team the account
/// merely belongs to is not touched; its membership goes with the account
/// through the cascade, and the invitations to it the account issued are
/// deleted.
async fn delete_account_rows<C: ConnectionTrait>(
    conn: &C,
    user_id: Uuid,
    ctx: &AuditContext,
) -> Result<ObjectsToPurge, AdminError> {
    // Locked first: a solo workspace or a team created for this account
    // meanwhile waits on this row, then fails on its foreign key, rather than
    // landing between the lookups below and the delete.
    users::Entity::find_by_id(user_id)
        .lock_exclusive()
        .one(conn)
        .await?
        .ok_or(AdminError::UserNotFound)?;

    let mut objects = ObjectsToPurge::default();

    let solo_workspaces: Vec<Uuid> = workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Id)
        .filter(workspaces::Column::Mode.eq(WorkspaceMode::Solo.as_str()))
        .filter(workspaces::Column::OwnerId.eq(user_id))
        .into_tuple()
        .all(conn)
        .await?;
    for workspace_id in solo_workspaces {
        objects.add(workspace_service::delete_workspace_rows(conn, workspace_id).await?);
    }

    for team_id in team_service::captained_teams(conn, user_id).await? {
        match team_service::succeed_captain(conn, team_id, user_id).await? {
            Succession::TeamDeleted(team_objects) => objects.add(team_objects),
            Succession::NoLongerCaptain => {}
            Succession::Promoted(successor) => {
                audit_service::record(
                    conn,
                    domain::types::AuditAction::TeamCaptainPromoted,
                    ctx,
                    audit_service::AuditTarget {
                        user_id: Some(successor),
                        team_id: Some(team_id),
                        workspace_id: None,
                    },
                    None,
                    // The departing Captain is named here only, by id: the
                    // account is gone once this commits.
                    serde_json::json!({ "previous_captain": user_id }),
                )
                .await?;
            }
        }
    }

    // On every team, as leaving one revokes them (`team_service::remove_member`).
    // The foreign key alone would keep them, without an author.
    departure_service::revoke_issued_by(conn, user_id, None).await?;
    workspace_invitation_service::close_on_account_deletion(conn, user_id).await?;

    objects.add(ObjectsToPurge::avatar(AvatarKind::User, user_id));
    users::Entity::delete_by_id(user_id).exec(conn).await?;

    Ok(objects)
}

/// Refuses, with `NoLongerPurgeable`, to purge an account that no longer
/// meets the criteria of `never_verified`, read again in the deletion's own
/// transaction. The account's row and its addresses are locked first: a
/// promotion or a verification landing now either commits before, and is
/// seen here, or waits and finds the account gone.
async fn ensure_still_never_verified<C: ConnectionTrait>(
    conn: &C,
    user_id: Uuid,
) -> Result<(), AdminError> {
    users::Entity::find_by_id(user_id)
        .select_only()
        .column(users::Column::Id)
        .lock_exclusive()
        .into_tuple::<Uuid>()
        .one(conn)
        .await?;
    user_emails::Entity::find()
        .select_only()
        .column(user_emails::Column::Id)
        .filter(user_emails::Column::UserId.eq(user_id))
        .lock_exclusive()
        .into_tuple::<Uuid>()
        .all(conn)
        .await?;

    let still = never_verified()
        .filter(users::Column::Id.eq(user_id))
        .select_only()
        .column(users::Column::Id)
        .into_tuple::<Uuid>()
        .one(conn)
        .await?;

    still.map(|_| ()).ok_or(AdminError::NoLongerPurgeable)
}

/// Key of the advisory lock that every operation taking an administrator out
/// of the count holds for its transaction (see `ensure_not_last_admin`).
/// Arbitrary but fixed: nothing else in the instance takes this key.
pub const ADMIN_QUORUM_LOCK: i64 = 0x7077_6e66_6164_6d6e;

/// Refuses to take `user_id` out of the administrator count when it is the
/// last one in it, and returns the account as read under the lock, with the
/// count. Called by every such operation (a demotion, a deletion request, an
/// account deletion) in its own transaction, before it writes anything.
///
/// The quorum lock comes first: two removals in flight would otherwise each
/// count the other administrator, and both go through. It holds until the
/// transaction ends, so the next removal counts once this one is committed.
async fn ensure_not_last_admin<C: ConnectionTrait>(
    conn: &C,
    user_id: Uuid,
) -> Result<(users::Model, u64), AdminError> {
    conn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock($1)",
        [ADMIN_QUORUM_LOCK.into()],
    ))
    .await?;

    let user = users::Entity::find_by_id(user_id)
        .one(conn)
        .await?
        .ok_or(AdminError::UserNotFound)?;
    let count = admin_count(conn).await?;

    if is_counted_admin(&user) && count == 1 {
        return Err(AdminError::LastAdmin);
    }

    Ok((user, count))
}

/// Whether `user` is one of the administrators `admin_count` counts. The
/// last-admin guards apply to those only: an admin scheduled for deletion is
/// already out of the count, so removing them leaves it where it is.
fn is_counted_admin(user: &users::Model) -> bool {
    user.is_instance_admin && user.purge_scheduled_at.is_none()
}

/// Counts remaining administrators, used by `ensure_not_last_admin` and
/// `promote_admin`.
async fn admin_count<C: ConnectionTrait>(db: &C) -> Result<u64, DbErr> {
    // Counts users where is_instance_admin is true and purge_scheduled_at is null, to avoid counting admins that are scheduled for deletion.
    users::Entity::find()
        .filter(users::Column::IsInstanceAdmin.eq(true))
        .filter(users::Column::PurgeScheduledAt.is_null())
        .count(db)
        .await
}

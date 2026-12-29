//! `pwnforge-admin user ...` - account lifecycle and access management.
//!
//! Every command that changes an account shows it and asks for confirmation
//! first (`crate::target`). The guards are in `admin_service`, not here: with
//! an `--actor`, an admin cannot suspend, delete or demote
//! their own account, and the last instance admin cannot be deleted or
//! demoted.

use crate::CliContext;
use crate::datetime::parse_datetime;
use crate::target::{TargetArgs, status};

use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};
use domain::dto::auth::reads_as_an_id;
use domain::entities::users;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use services::admin_service::{self, AdminError, DeletionRequest};
use services::audit_service::AuditContext;
use services::storage_service::{ObjectStore, S3Store};
use tabled::{Table, Tabled};
use uuid::Uuid;

#[derive(Args)]
pub struct UserArgs {
    #[command(subcommand)]
    command: UserCommand,
}

#[derive(Tabled)]
struct UserRow {
    id: Uuid,
    username: String,
    #[tabled(rename = "admin")]
    is_instance_admin: bool,
    status: &'static str,
    /// The last sign-in or token refresh, or `never`: an empty cell would read
    /// like a missing value rather than an account nobody has used.
    #[tabled(rename = "last activity")]
    last_activity: String,
}

#[derive(Subcommand)]
enum UserCommand {
    Suspend {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        reason: String,
        /// Suspend until this date instead of permanently. Accepts an RFC 3339
        /// timestamp, e.g. `2026-09-01T00:00:00Z`.
        /// Accepts a bare date (midnight UTC) for convenience, e.g. `2026-09-01`.
        #[arg(long, value_parser = parse_datetime)]
        until: Option<DateTime<Utc>>,
    },
    Unsuspend {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        reason: Option<String>,
    },
    List {
        /// Only the accounts whose username reads as an account id. None can
        /// be registered any more; those that were are still valid.
        #[arg(long)]
        uuid_like: bool,
    },
    ListSuspended,
    Delete {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long, value_enum, default_value = "standard")]
        kind: DeletionKindArg,
        #[arg(long)]
        reason: Option<String>,
    },
    CancelDeletion {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        reason: Option<String>,
    },
    PromoteInstanceAdmin {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        reason: Option<String>,
    },
    DemoteInstanceAdmin {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        reason: Option<String>,
    },
    RevokeSessions {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        reason: Option<String>,
    },
    ForcePasswordReset {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum DeletionKindArg {
    Standard,
    IllicitContent,
    SecurityThreat,
}

impl From<DeletionKindArg> for admin_service::DeletionKind {
    fn from(value: DeletionKindArg) -> Self {
        match value {
            DeletionKindArg::Standard => admin_service::DeletionKind::Standard,
            DeletionKindArg::IllicitContent => admin_service::DeletionKind::IllicitContent,
            DeletionKindArg::SecurityThreat => admin_service::DeletionKind::SecurityThreat,
        }
    }
}

/// Every field `None` marks the action as coming from the CLI rather than an
/// HTTP request, per `AuditContext`'s own doc comment.
fn cli_ctx(ctx: &CliContext) -> AuditContext {
    AuditContext {
        actor_id: ctx.actor_id,
        ip_address: None,
        user_agent: None,
    }
}

/// Clean message + non-zero exit for the errors an operator can act on;
/// anything else (Db, Session, ...) bubbles up through `?` as-is.
fn report(err: AdminError) -> anyhow::Error {
    match err {
        AdminError::UserNotFound => {
            eprintln!("Error: no such user.");
            std::process::exit(1);
        }
        AdminError::LastAdmin => {
            eprintln!("Error: refusing to leave the instance with no administrator.");
            std::process::exit(1);
        }
        AdminError::SelfTarget => {
            eprintln!("Error: refusing to target the account you are running as.");
            std::process::exit(1);
        }
        AdminError::CaptainMustTransfer { teams } => {
            eprintln!(
                "Error: this account is the Captain of teams that have other members: {}.\n\
                 Transfer each one first (pwnforge-admin team transfer <slug> <user>).",
                teams.join(", ")
            );
            std::process::exit(1);
        }
        other => other.into(),
    }
}

pub async fn handle(ctx: &CliContext, args: UserArgs) -> anyhow::Result<()> {
    match args.command {
        UserCommand::Suspend {
            target,
            reason,
            until,
        } => suspend(ctx, target, reason, until).await,
        UserCommand::Unsuspend { target, reason } => unsuspend(ctx, target, reason).await,
        UserCommand::List { uuid_like } => {
            list(
                ctx,
                Listed {
                    uuid_like,
                    ..Listed::default()
                },
            )
            .await
        }
        UserCommand::ListSuspended => {
            list(
                ctx,
                Listed {
                    suspended: true,
                    ..Listed::default()
                },
            )
            .await
        }
        UserCommand::Delete {
            target,
            kind,
            reason,
        } => delete(ctx, target, kind, reason).await,
        UserCommand::CancelDeletion { target, reason } => {
            cancel_deletion(ctx, target, reason).await
        }
        UserCommand::PromoteInstanceAdmin { target, reason } => {
            set_instance_admin(ctx, target, true, reason).await
        }
        UserCommand::DemoteInstanceAdmin { target, reason } => {
            set_instance_admin(ctx, target, false, reason).await
        }
        UserCommand::RevokeSessions { target, reason } => {
            revoke_sessions(ctx, target, reason).await
        }
        UserCommand::ForcePasswordReset { target, reason } => {
            force_password_reset(ctx, target, reason).await
        }
    }
}

/// Suspends a user (soft suspension: data preserved, login refused).
async fn suspend(
    ctx: &CliContext,
    target: TargetArgs,
    reason: String,
    until: Option<DateTime<Utc>>,
) -> anyhow::Result<()> {
    if let Some(until) = until
        && until <= Utc::now()
    {
        anyhow::bail!("--until must be in the future");
    }

    let Some(user) = target
        .confirm(&ctx.db, |user| match until {
            Some(until) => format!(
                "This suspends {} until {}.",
                user.username,
                until.to_rfc3339()
            ),
            None => format!("This suspends {} permanently.", user.username),
        })
        .await?
    else {
        return Ok(());
    };
    let id = user.id;

    let mut redis = ctx.redis.clone();
    let until = until.map(|dt| dt.fixed_offset());

    admin_service::suspend_user(
        &ctx.db,
        &mut redis,
        &ctx.config,
        &cli_ctx(ctx),
        id,
        until,
        &reason,
    )
    .await
    .map_err(report)?;

    match until {
        Some(until) => println!(
            "User {id} suspended until {}. Reason: {reason}",
            until.to_rfc3339()
        ),
        None => println!("User {id} suspended (permanent). Reason: {reason}"),
    }

    Ok(())
}

/// Reactivates a previously suspended user.
async fn unsuspend(
    ctx: &CliContext,
    target: TargetArgs,
    reason: Option<String>,
) -> anyhow::Result<()> {
    let Some(user) = target
        .confirm(&ctx.db, |user| {
            format!("This lifts the suspension of {}.", user.username)
        })
        .await?
    else {
        return Ok(());
    };
    let id = user.id;
    let mut redis = ctx.redis.clone();

    admin_service::unsuspend_user(
        &ctx.db,
        &mut redis,
        &ctx.config,
        &cli_ctx(ctx),
        id,
        reason.as_deref(),
    )
    .await
    .map_err(report)?;

    println!(
        "User {id} unsuspended. Reason: {}",
        reason.unwrap_or_else(|| "none".to_string())
    );

    Ok(())
}

/// Which accounts to list: all of them by default.
#[derive(Default)]
struct Listed {
    suspended: bool,
    uuid_like: bool,
}

/// Lists the accounts, or those `only` keeps.
async fn list(ctx: &CliContext, only: Listed) -> anyhow::Result<()> {
    let mut query = users::Entity::find();

    if only.suspended {
        query = query.filter(users::Column::SuspendedAt.is_not_null());
    }

    let rows: Vec<UserRow> = query
        .all(&ctx.db)
        .await?
        .into_iter()
        .filter(|user| !only.uuid_like || reads_as_an_id(&user.username))
        .map(|user| UserRow {
            id: user.id,
            status: status(&user),
            username: user.username,
            is_instance_admin: user.is_instance_admin,
            last_activity: user
                .last_activity_at
                .map(|at| at.to_rfc3339())
                .unwrap_or_else(|| "never".into()),
        })
        .collect();

    println!("{}", Table::new(rows));

    Ok(())
}

/// Schedules or immediately deletes a user, depending on the `kind` argument.
/// The `reason` argument is optional but recommended for audit purposes.
async fn delete(
    ctx: &CliContext,
    target: TargetArgs,
    kind: DeletionKindArg,
    reason: Option<String>,
) -> anyhow::Result<()> {
    let Some(user) = target
        .confirm(&ctx.db, |user| match kind {
            DeletionKindArg::Standard => format!(
                "This schedules {} for deletion in 30 days (data stays exportable until then).",
                user.username
            ),
            DeletionKindArg::IllicitContent | DeletionKindArg::SecurityThreat => format!(
                "This permanently deletes {} immediately and cannot be undone.",
                user.username
            ),
        })
        .await?
    else {
        return Ok(());
    };
    let id = user.id;

    let mut redis = ctx.redis.clone();
    // An immediate deletion purges the account's objects, so this command
    // needs the store the instance writes to. Built here rather than in the
    // context: no other command touches the bucket.
    let store = ObjectStore::S3(S3Store::new(&ctx.config.storage));

    admin_service::delete_user(
        &ctx.db,
        &mut redis,
        &store,
        &ctx.config,
        &cli_ctx(ctx),
        id,
        DeletionRequest {
            kind: kind.into(),
            reason: reason.as_deref(),
        },
    )
    .await
    .map_err(report)?;

    let outcome = match kind {
        DeletionKindArg::Standard => "scheduled for deletion in 30 days",
        DeletionKindArg::IllicitContent | DeletionKindArg::SecurityThreat => "deleted immediately",
    };

    println!(
        "User {id} {outcome}. Reason: {}",
        reason.unwrap_or_else(|| "none".to_string())
    );

    Ok(())
}

async fn cancel_deletion(
    ctx: &CliContext,
    target: TargetArgs,
    reason: Option<String>,
) -> anyhow::Result<()> {
    let Some(user) = target
        .confirm(&ctx.db, |user| {
            format!("This cancels the scheduled deletion of {}.", user.username)
        })
        .await?
    else {
        return Ok(());
    };
    let id = user.id;

    admin_service::cancel_deletion(&ctx.db, &ctx.config, &cli_ctx(ctx), id, reason.as_deref())
        .await?;

    println!(
        "User {id} deletion cancelled. Reason: {}",
        reason.unwrap_or_else(|| "none".to_string())
    );

    Ok(())
}

/// Grants or revokes instance-admin rights.
async fn set_instance_admin(
    ctx: &CliContext,
    target: TargetArgs,
    promote: bool,
    reason: Option<String>,
) -> anyhow::Result<()> {
    let Some(user) = target
        .confirm(&ctx.db, |user| {
            if promote {
                format!(
                    "This makes {} an administrator of the instance.",
                    user.username
                )
            } else {
                format!(
                    "This removes {} from the administrators of the instance.",
                    user.username
                )
            }
        })
        .await?
    else {
        return Ok(());
    };
    let id = user.id;
    let result = if promote {
        admin_service::promote_admin(&ctx.db, &ctx.config, &cli_ctx(ctx), id, reason.as_deref())
            .await
    } else {
        admin_service::demote_admin(&ctx.db, &ctx.config, &cli_ctx(ctx), id, reason.as_deref())
            .await
    };

    result.map_err(report)?;

    println!(
        "User {id} {} instance admin. Reason: {}",
        if promote {
            "promoted to"
        } else {
            "demoted from"
        },
        reason.unwrap_or_else(|| "none".to_string())
    );

    Ok(())
}

/// Revokes every active refresh token for a user (forces logout everywhere).
async fn revoke_sessions(
    ctx: &CliContext,
    target: TargetArgs,
    reason: Option<String>,
) -> anyhow::Result<()> {
    let Some(user) = target
        .confirm(&ctx.db, |user| {
            format!("This signs {} out everywhere.", user.username)
        })
        .await?
    else {
        return Ok(());
    };
    let id = user.id;
    let count = admin_service::revoke_sessions(&ctx.db, &cli_ctx(ctx), id, reason.as_deref())
        .await
        .map_err(report)?;

    println!(
        "Revoked {} active sessions for user {id}. Reason: {}",
        count,
        reason.unwrap_or_else(|| "none".to_string())
    );

    Ok(())
}

/// Forces a password reset on next login (invalidates the current password).
async fn force_password_reset(
    ctx: &CliContext,
    target: TargetArgs,
    reason: Option<String>,
) -> anyhow::Result<()> {
    let Some(user) = target.confirm(&ctx.db, |user| {
        format!(
            "This cancels the password of {}, signs them out everywhere and mails them a reset link.",
            user.username
        )
    }).await? else { return Ok(()); };
    let id = user.id;
    admin_service::force_password_reset(&ctx.db, &ctx.config, &cli_ctx(ctx), id, reason.as_deref())
        .await
        .map_err(report)?;

    println!(
        "Forced password reset for user {id}. Reason: {}. A reset link has been sent to the user's email address.",
        reason.unwrap_or_else(|| "none".to_string())
    );

    Ok(())
}

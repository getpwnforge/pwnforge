//! `pwnforge-admin flags ...` - the flags stored: which keys they are encrypted
//! with, the erasure of those whose key is lost, and who revealed them.
//!
//! `status` and `forget` are for an instance that refuses to start because of
//! its key. Neither checks it as the backend does, so both run then, in a
//! container of their own.

use std::collections::HashMap;

use clap::{Args, Subcommand};
use dialoguer::Confirm;
use domain::entities::{challenges, flag_reveals, users, workspaces};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use services::audit_service::AuditContext;
use services::flag_cipher::KeyId;
use services::flag_service::{self, KeyUse};
use tabled::{Table, Tabled};
use uuid::Uuid;

use crate::CliContext;
use crate::target::on_terminal;

#[derive(Args)]
pub struct FlagsArgs {
    #[command(subcommand)]
    command: FlagsCommand,
}

#[derive(Subcommand)]
enum FlagsCommand {
    /// Show which keys the flags are encrypted with. No flag is shown
    Status,
    /// Erase for good every flag encrypted with a key that is lost
    Forget {
        /// The id of the key, as `flags status` shows it
        key: KeyId,
        /// Skip the confirmation, for scripts
        #[arg(long)]
        yes: bool,
    },
    /// Show who revealed the flags of a workspace, the latest first. Kept 90
    /// days
    Reveals {
        #[arg(long)]
        workspace: Uuid,
        #[arg(long, default_value_t = 50)]
        limit: u64,
    },
}

pub async fn handle(ctx: &CliContext, args: FlagsArgs) -> anyhow::Result<()> {
    match args.command {
        FlagsCommand::Status => status(ctx).await,
        FlagsCommand::Forget { key, yes } => forget(ctx, key, yes).await,
        FlagsCommand::Reveals { workspace, limit } => reveals(ctx, workspace, limit).await,
    }
}

#[derive(Tabled)]
struct KeyRow {
    key: KeyId,
    configured: &'static str,
    flags: u64,
    workspaces: u64,
    /// Whether the key given opens one, which its id alone does not prove.
    opens: &'static str,
}

async fn status(ctx: &CliContext) -> anyhow::Result<()> {
    let keys = &ctx.config.flag_keys;
    let mut used = flag_service::keys_in_use(&ctx.db).await?;
    // A key configured is shown even when no flag uses it.
    for id in [Some(keys.current_id()), keys.previous_id()]
        .into_iter()
        .flatten()
    {
        if !used.iter().any(|row| row.id == id) {
            used.push(KeyUse {
                id,
                flags: 0,
                workspaces: 0,
            });
        }
    }

    let mut rows = Vec::with_capacity(used.len());
    for KeyUse {
        id,
        flags,
        workspaces,
    } in used
    {
        let configured = if id == keys.current_id() {
            "PWNFORGE_FLAG_KEY"
        } else if Some(id) == keys.previous_id() {
            "PWNFORGE_FLAG_KEY_PREVIOUS"
        } else {
            "no"
        };
        let opens = match flags {
            0 => "-",
            _ if flag_service::opens_one(&ctx.db, keys, id).await? => "yes",
            _ => "no",
        };
        rows.push(KeyRow {
            key: id,
            configured,
            flags,
            workspaces,
            opens,
        });
    }
    println!("{}", Table::new(rows));
    Ok(())
}

async fn forget(ctx: &CliContext, key: KeyId, yes: bool) -> anyhow::Result<()> {
    let used = flag_service::keys_in_use(&ctx.db)
        .await?
        .into_iter()
        .find(|used| used.id == key)
        .ok_or(flag_service::ForgetError::NoFlag(key))?;
    // Said before the question, not after the answer. `forget` decides.
    if flag_service::opens_one(&ctx.db, &ctx.config.flag_keys, key).await? {
        return Err(flag_service::ForgetError::StillOpens(key).into());
    }
    println!(
        "{} flag(s) of {} workspace(s) are encrypted with the key {key}. Erasing them is \
         permanent: finding the key again will not bring them back. The challenges stay solved.",
        used.flags, used.workspaces
    );

    // The rule of `target::TargetArgs`: without `--yes` a person answers.
    if !yes {
        if !on_terminal() {
            anyhow::bail!(
                "this needs a confirmation and there is no terminal to ask on. If the flags \
                 above are the right ones, run the command again with: flags forget {key} --yes"
            );
        }
        if !Confirm::new()
            .with_prompt("Erase these flags for good. Continue?")
            .default(false)
            .interact()?
        {
            println!("Aborted.");
            return Ok(());
        }
    }

    let audit = AuditContext {
        actor_id: ctx.actor_id,
        ip_address: None,
        user_agent: None,
    };
    let erased = flag_service::forget(&ctx.db, &ctx.config.flag_keys, key, &audit).await?;
    println!(
        "{} flag(s) of {} workspace(s) erased.",
        erased.flags, erased.workspaces
    );
    Ok(())
}

#[derive(Tabled)]
struct RevealRow {
    #[tabled(rename = "revealed at")]
    at: String,
    account: String,
    challenge: String,
    #[tabled(rename = "ip address")]
    ip_address: String,
}

async fn reveals(ctx: &CliContext, workspace: Uuid, limit: u64) -> anyhow::Result<()> {
    if workspaces::Entity::find_by_id(workspace)
        .one(&ctx.db)
        .await?
        .is_none()
    {
        anyhow::bail!("No workspace with that id.");
    }
    let traces = flag_reveals::Entity::find()
        .filter(flag_reveals::Column::WorkspaceId.eq(workspace))
        .order_by_desc(flag_reveals::Column::CreatedAt)
        .order_by_desc(flag_reveals::Column::Id)
        .limit(limit)
        .find_also_related(users::Entity)
        .all(&ctx.db)
        .await?;
    // Looked up apart: a trace outlives its challenge.
    let slugs: HashMap<Uuid, String> = challenges::Entity::find()
        .select_only()
        .column(challenges::Column::Id)
        .column(challenges::Column::Slug)
        .filter(challenges::Column::WorkspaceId.eq(workspace))
        .into_tuple::<(Uuid, String)>()
        .all(&ctx.db)
        .await?
        .into_iter()
        .collect();

    let rows = traces.into_iter().map(|(trace, user)| RevealRow {
        at: trace.created_at.to_rfc3339(),
        account: user.map_or_else(|| "(deleted)".to_owned(), |user| user.username),
        challenge: slugs
            .get(&trace.challenge_id)
            .cloned()
            .unwrap_or_else(|| format!("{} (deleted)", trace.challenge_id)),
        ip_address: trace
            .ip_address
            .map_or_else(|| "-".to_owned(), |ip| ip.ip().to_string()),
    });
    println!("{}", Table::new(rows));
    Ok(())
}

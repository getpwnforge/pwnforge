//! The account a command is about to change: designated, shown, then
//! confirmed. Every command that changes an account goes through
//! [`TargetArgs::confirm`], so none acts on an account the operator has not
//! seen.

use std::io::IsTerminal;

use clap::Args;
use dialoguer::Confirm;
use domain::entities::users;
use sea_orm::DatabaseConnection;
use services::auth_service;
use tabled::{Table, Tabled};
use uuid::Uuid;

use crate::lookup::{Found, find_user};

#[derive(Args)]
pub struct TargetArgs {
    /// The account: `id:<id>`, `username:<name>` or `email:<address>`. The
    /// bare value works too, as long as it matches one account only.
    user: String,

    /// Skip the confirmation, for scripts. Needs `id:`, `username:` or
    /// `email:` in front of the account.
    #[arg(long)]
    yes: bool,
}

#[derive(Tabled)]
struct TargetRow {
    id: Uuid,
    username: String,
    email: String,
    #[tabled(rename = "admin")]
    is_instance_admin: bool,
    status: &'static str,
    #[tabled(rename = "deletion due")]
    deletion_due: String,
}

/// `suspended` or `active`, as every listing of accounts shows it.
pub fn status(user: &users::Model) -> &'static str {
    if user.suspended_at.is_some() {
        "suspended"
    } else {
        "active"
    }
}

/// Whether the command may go on.
#[derive(Debug, PartialEq, Eq)]
enum Consent {
    /// Given on the command line.
    Given,
    /// To be asked for.
    Ask,
}

/// `--yes` removes the one step where a person reads which account was
/// matched, so it is only taken with a value whose meaning was stated.
fn consent(yes: bool, found: &Found, terminal: bool) -> anyhow::Result<Consent> {
    let id = found.user.id;
    match (yes, found.explicit, terminal) {
        (true, true, _) => Ok(Consent::Given),
        (true, false, _) => anyhow::bail!(
            "--yes needs to know what the value is: put id:, username: or email: in front of it. \
             The account above is id:{id}"
        ),
        (false, _, true) => Ok(Consent::Ask),
        (false, _, false) => anyhow::bail!(
            "this needs a confirmation and there is no terminal to ask on. If the account above \
             is the right one, run the command again with: id:{id} --yes"
        ),
    }
}

/// Whether the operator can be asked: the prompt is written to stderr and
/// answered on stdin.
pub fn on_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

impl TargetArgs {
    /// Shows the account and asks whether to go on, `question` being what is
    /// about to happen to it. `None` when the operator declines.
    pub async fn confirm(
        &self,
        db: &DatabaseConnection,
        question: impl FnOnce(&users::Model) -> String,
    ) -> anyhow::Result<Option<users::Model>> {
        let found = find_user(db, &self.user).await?;
        let user = &found.user;

        let email = match auth_service::primary_email(db, user.id).await? {
            Some(email) if email.verified_at.is_some() => email.email,
            Some(email) => format!("{} (not confirmed)", email.email),
            None => "-".to_owned(),
        };
        println!(
            "{}",
            Table::new([TargetRow {
                id: user.id,
                username: user.username.clone(),
                email,
                is_instance_admin: user.is_instance_admin,
                status: status(user),
                deletion_due: user
                    .purge_scheduled_at
                    .map_or_else(|| "-".to_owned(), |at| at.to_rfc3339()),
            }])
        );

        if consent(self.yes, &found, on_terminal())? == Consent::Ask
            && !Confirm::new()
                .with_prompt(format!("{} Continue?", question(user)))
                .default(false)
                .interact()?
        {
            println!("Aborted.");
            return Ok(None);
        }

        Ok(Some(found.user))
    }
}

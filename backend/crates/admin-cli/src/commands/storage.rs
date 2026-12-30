//! `pwnforge-admin storage ...` - what the attachments bucket holds that the
//! database does not know, and the other way round.

use anyhow::bail;
use chrono::Utc;
use clap::{Args, Subcommand};
use dialoguer::{Confirm, Input};
use services::audit_service::AuditContext;
use services::orphan_service::{self, Attachment, Survey};
use services::storage_service::{ObjectStore, S3Store};
use tabled::{Table, Tabled};

use crate::CliContext;
use crate::target::on_terminal;

#[derive(Args)]
pub struct StorageArgs {
    #[command(subcommand)]
    command: StorageCommand,
}

#[derive(Subcommand)]
enum StorageCommand {
    /// Compare the attachments bucket with the database: objects no attachment
    /// names, and attachments whose object is gone. Changes nothing by itself
    Orphans {
        /// Delete the objects no attachment names, for good. Attachments whose
        /// object is gone are never deleted
        #[arg(long)]
        delete: bool,
        /// Skip the confirmation, for scripts. Refused when more than 10% of
        /// the bucket would go
        #[arg(long, requires = "delete")]
        yes: bool,
        /// How many of each kind to show. All are counted, and all the orphans
        /// are deleted
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

pub async fn handle(ctx: &CliContext, args: StorageArgs) -> anyhow::Result<()> {
    match args.command {
        StorageCommand::Orphans { delete, yes, limit } => orphans(ctx, delete, yes, limit).await,
    }
}

async fn orphans(ctx: &CliContext, delete: bool, yes: bool, limit: usize) -> anyhow::Result<()> {
    let store = ObjectStore::S3(S3Store::new(&ctx.config.storage));
    let survey = orphan_service::survey(&ctx.db, &store, Utc::now()).await?;
    show(&survey, limit);

    if !delete || survey.orphans.is_empty() {
        return Ok(());
    }
    // Said before the question, not after the answer. `delete` decides.
    survey.deletable()?;
    println!("\n{}", warning(&survey));
    let confirmed = match consent(&survey, yes, on_terminal())? {
        Consent::Given => true,
        Consent::Ask => Confirm::new()
            .with_prompt("Delete these objects for good. Continue?")
            .default(false)
            .interact()?,
        Consent::TypeTheCount => {
            let count = survey.orphans.len();
            let typed: String = Input::new()
                .with_prompt(format!("Type {count} to delete these objects for good"))
                .allow_empty(true)
                .interact_text()?;
            is_count(&typed, count)
        }
    };
    if !confirmed {
        println!("Aborted. Nothing was deleted.");
        return Ok(());
    }

    let audit = AuditContext {
        actor_id: ctx.actor_id,
        ip_address: None,
        user_agent: None,
    };
    let (done, ended) = orphan_service::delete(&ctx.db, &store, &survey, &audit).await;
    println!("{} object(s) deleted.", done.deleted);
    if done.kept > 0 {
        println!("{} kept: they have an attachment by now.", done.kept);
    }
    Ok(ended?)
}

#[derive(Tabled)]
struct Row {
    workspace: String,
    challenge: String,
    attachment: String,
    size: String,
}

impl From<&Attachment> for Row {
    fn from(file: &Attachment) -> Self {
        Self {
            workspace: file.workspace_id.to_string(),
            challenge: file.challenge_id.to_string(),
            attachment: file.id.to_string(),
            size: size(file.bytes),
        }
    }
}

fn show(survey: &Survey, limit: usize) {
    println!(
        "{} object(s) in the bucket, {}. {} have their attachment.",
        survey.objects,
        size(survey.object_bytes),
        survey.matched
    );
    println!(
        "Left alone: {} object(s) already queued for deletion, {} without an attachment but \
         less than 24 hours old.",
        survey.queued, survey.recent
    );

    println!(
        "\nObjects no attachment names: {}, {}",
        survey.orphans.len(),
        size(survey.orphan_bytes())
    );
    table(&survey.orphans, limit);

    println!(
        "\nAttachments whose object is gone: {}. Never deleted: each is a file someone sent \
         and nobody can download any more. Restore it, or delete it from its challenge",
        survey.lost.len()
    );
    table(&survey.lost, limit);

    if !survey.unknown.is_empty() {
        println!(
            "\nObjects PwnForge did not write: {}. Never deleted",
            survey.unknown.len()
        );
        // Escaped: whoever wrote them chose the name.
        for key in survey.unknown.iter().take(limit) {
            println!("  {key:?}");
        }
        more(survey.unknown.len(), limit);
    }
}

fn table(files: &[Attachment], limit: usize) {
    if !files.is_empty() && limit > 0 {
        println!("{}", Table::new(files.iter().take(limit).map(Row::from)));
    }
    more(files.len(), limit);
}

fn more(count: usize, limit: usize) {
    if count > limit {
        println!("... and {} more (see --limit)", count - limit);
    }
}

/// What a yes would do, and why it may be a mistake.
fn warning(survey: &Survey) -> String {
    let share = survey.orphans.len() as f64 * 100.0 / survey.objects.max(1) as f64;
    let mut text = format!(
        "This deletes {} object(s), {}, {share:.1}% of the objects in the bucket. Nothing brings \
         them back.",
        survey.orphans.len(),
        size(survey.orphan_bytes()),
    );
    text.push_str(if survey.is_suspicious() {
        "\nThat is more than 10%. The likely cause is a database restored from an old backup: \
         every file sent since then looks like this, and none is an orphan. If a more recent \
         backup exists, restore it instead."
    } else {
        "\nAfter the restoration of an old database, the files sent since look like this too: \
         do not go on if that is the case."
    });
    text
}

#[derive(Debug, PartialEq, Eq)]
enum Consent {
    Given,
    Ask,
    TypeTheCount,
}

/// The rule of `target::TargetArgs`, without `--yes` a person answers, and one
/// more: past a tenth of the bucket only a person does, with the number.
fn consent(survey: &Survey, yes: bool, terminal: bool) -> anyhow::Result<Consent> {
    match (survey.is_suspicious(), yes, terminal) {
        (true, true, _) => bail!(
            "--yes is refused for more than 10% of the objects. Run the command again on a \
             terminal, without it"
        ),
        (true, false, true) => Ok(Consent::TypeTheCount),
        (true, false, false) => bail!(
            "for more than 10% of the objects the number has to be typed, and there is no \
             terminal to ask on. Nothing was deleted"
        ),
        (false, true, _) => Ok(Consent::Given),
        (false, false, true) => Ok(Consent::Ask),
        (false, false, false) => bail!(
            "this needs a confirmation and there is no terminal to ask on. If the objects above \
             are the right ones, run the command again with: storage orphans --delete --yes"
        ),
    }
}

fn is_count(typed: &str, count: usize) -> bool {
    typed.trim() == count.to_string()
}

fn size(bytes: i64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    /// A bucket of `objects`, `orphans` of them without a row.
    fn survey(objects: u64, orphans: usize) -> Survey {
        let orphan = Attachment {
            workspace_id: Uuid::nil(),
            challenge_id: Uuid::nil(),
            id: Uuid::nil(),
            bytes: 1 << 20,
        };
        Survey {
            objects,
            matched: objects - orphans as u64,
            orphans: vec![orphan; orphans],
            ..Survey::default()
        }
    }

    /// A tenth goes by the usual rule, and one object more needs a person who
    /// types the number: neither `--yes` nor a pipe will do.
    #[test]
    fn past_a_tenth_only_a_person_answers() {
        let (tenth, more) = (survey(100, 10), survey(100, 11));
        for (yes, terminal, usual) in [
            (true, true, Some(Consent::Given)),
            (true, false, Some(Consent::Given)),
            (false, true, Some(Consent::Ask)),
            (false, false, None),
        ] {
            assert_eq!(consent(&tenth, yes, terminal).ok(), usual);
            let expected = (!yes && terminal).then_some(Consent::TypeTheCount);
            assert_eq!(consent(&more, yes, terminal).ok(), expected);
        }
    }

    #[test]
    fn only_the_number_is_a_yes() {
        assert!(is_count("11", 11) && is_count(" 11\n", 11));
        for typed in ["", "y", "yes", "1", "111", "011", "+11", "11.0"] {
            assert!(!is_count(typed, 11), "{typed:?}");
        }
    }

    /// Whoever answers has read how many, how large and how much of the whole,
    /// and what it may really be.
    #[test]
    fn the_warning_says_what_goes_and_why_it_may_be_wrong() {
        let usual = warning(&survey(1000, 10));
        assert!(usual.contains("10 object(s), 10.0 MiB, 1.0%"), "{usual}");
        assert!(usual.contains("restoration of an old database"), "{usual}");
        let many = warning(&survey(1000, 101));
        assert!(many.contains("101 object(s), 101.0 MiB, 10.1%"), "{many}");
        assert!(many.contains("restored from an old backup"), "{many}");
    }

    #[test]
    fn a_size_is_readable() {
        let shown = [0, 1023, 1024, 1536, 5 << 30, 3 << 50].map(size);
        assert_eq!(
            shown,
            [
                "0 B",
                "1023 B",
                "1.0 KiB",
                "1.5 KiB",
                "5.0 GiB",
                "3072.0 TiB"
            ]
        );
    }
}

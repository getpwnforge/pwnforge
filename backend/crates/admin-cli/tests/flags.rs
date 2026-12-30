//! `pwnforge-admin flags`: what an operator reads and erases, on an instance
//! whose backend refuses to start included. Runs the built binary, with no
//! terminal, as a script would.
//!
//! In this crate because cargo only gives a test the path of the binaries of
//! its own package. The services come from `test_env`.

use domain::entities::{challenges, flag_reveals, users};
use sea_orm::{ActiveModelTrait, ActiveValue::Unchanged, DatabaseConnection, EntityTrait, Set};
use services::flag_service::{self, KeyCheckError};
use uuid::Uuid;

#[path = "common/cli.rs"]
mod cli;
#[path = "../../services/tests/common/fixtures.rs"]
mod fixtures;
#[path = "../../services/tests/common/flags.rs"]
mod flags;
#[path = "../../services/tests/common/scratch.rs"]
mod scratch;

use cli::{Cli, Outcome};
use fixtures::{insert_user, insert_workspace};
use flags::{FIRST, SECOND, insert_flag, keys};
use scratch::in_scratch_database;

async fn workspace(db: &DatabaseConnection) -> Uuid {
    let owner = insert_user(db).await;
    insert_workspace(db, owner).await
}

async fn flags_left(db: &DatabaseConnection) -> usize {
    challenges::Entity::find()
        .all(db)
        .await
        .expect("the challenges read")
        .iter()
        .filter(|challenge| challenge.flag_encrypted.is_some())
        .count()
}

/// The cells of the table row that starts with `key`.
fn cells(outcome: &Outcome, key: &str) -> Vec<String> {
    let start = format!("| {key} ");
    let line = outcome
        .said
        .lines()
        .find(|line| line.starts_with(&start))
        .unwrap_or_else(|| panic!("no row {key} in {}", outcome.said));
    line.trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_owned())
        .collect()
}

/// The key the flags were encrypted with is lost: the backend would not start,
/// `status` says why, and `forget` erases them once confirmed, after saying
/// how many and that it is for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_key_is_seen_then_forgotten() {
    in_scratch_database(|db| async move {
        let mut cli = Cli::on(&db).await;
        cli.flag_key = SECOND;
        for ws in [workspace(&db).await, workspace(&db).await] {
            insert_flag(&db, &keys(FIRST, None), ws, "CTF{canary}").await;
        }
        let refused = flag_service::check_keys(&db, &keys(SECOND, None)).await;
        assert!(matches!(refused, Err(KeyCheckError::NotConfigured { .. })));

        let status = cli.run(&["flags", "status"]);
        assert!(status.done, "{}", status.said);
        assert_eq!(cells(&status, "b8"), ["b8", "no", "2", "2", "no"]);
        assert_eq!(
            cells(&status, "18"),
            ["18", "PWNFORGE_FLAG_KEY", "0", "0", "-"]
        );

        let unconfirmed = cli.run(&["flags", "forget", "b8"]);
        assert!(!unconfirmed.done, "{}", unconfirmed.said);
        assert_eq!(flags_left(&db).await, 2, "nothing goes without a yes");
        let confirmed = cli.run(&["flags", "forget", "b8", "--yes"]);
        assert!(confirmed.done, "{}", confirmed.said);
        for said in [&unconfirmed.said, &confirmed.said] {
            assert!(
                said.contains("2 flag(s) of 2 workspace(s)") && said.contains("permanent"),
                "{said}"
            );
        }
        assert!(
            unconfirmed.said.contains("flags forget b8 --yes"),
            "{}",
            unconfirmed.said
        );
        assert_eq!(flags_left(&db).await, 0);
        flag_service::check_keys(&db, &keys(SECOND, None))
            .await
            .expect("the backend starts");

        for outcome in [status, unconfirmed, confirmed] {
            for secret in ["canary", FIRST, SECOND] {
                assert!(!outcome.said.contains(secret), "{}", outcome.said);
            }
        }
        db.close().await.ok();
    })
    .await;
}

/// A key the instance has is not lost, the former one included; nor is one no
/// flag uses, or something that is no key id. `--yes` changes nothing to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_in_use_is_not_forgotten() {
    in_scratch_database(|db| async move {
        let mut cli = Cli::on(&db).await;
        cli.flag_key = SECOND;
        cli.former_key = FIRST;
        let ws = workspace(&db).await;
        for key in [FIRST, SECOND] {
            insert_flag(&db, &keys(key, None), ws, "CTF{x}").await;
        }

        let status = cli.run(&["flags", "status"]);
        assert_eq!(
            cells(&status, "b8"),
            ["b8", "PWNFORGE_FLAG_KEY_PREVIOUS", "1", "1", "yes"]
        );
        assert_eq!(
            cells(&status, "18"),
            ["18", "PWNFORGE_FLAG_KEY", "1", "1", "yes"]
        );
        for (key, why) in [
            ("b8", "is configured and opens its flags"),
            ("18", "is configured and opens its flags"),
            ("ff", "no flag in this database"),
            ("b", "two hexadecimal digits"),
            ("b8b8", "two hexadecimal digits"),
        ] {
            let refused = cli.run(&["flags", "forget", key, "--yes"]);
            assert!(
                !refused.done && refused.said.contains(why),
                "{}",
                refused.said
            );
        }
        assert_eq!(flags_left(&db).await, 2);
        db.close().await.ok();
    })
    .await;
}

/// Another key of the same id is not the lost one: the id alone would show it
/// as configured and working. `status` tries it, and `forget` still erases.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_of_the_same_id_that_opens_nothing_is_lost() {
    in_scratch_database(|db| async move {
        let mut cli = Cli::on(&db).await;
        cli.flag_key = FIRST;
        let ws = workspace(&db).await;
        let id = insert_flag(&db, &keys(SECOND, None), ws, "CTF{x}").await;
        let mut blob = challenges::Entity::find_by_id(id)
            .one(&db)
            .await
            .expect("reads")
            .expect("exists")
            .flag_encrypted
            .expect("a flag");
        blob[0] = 0xb8;
        challenges::ActiveModel {
            id: Unchanged(id),
            flag_encrypted: Set(Some(blob)),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the id is changed");

        let status = cli.run(&["flags", "status"]);
        assert_eq!(
            cells(&status, "b8"),
            ["b8", "PWNFORGE_FLAG_KEY", "1", "1", "no"]
        );
        let erased = cli.run(&["flags", "forget", "b8", "--yes"]);
        assert!(erased.done, "{}", erased.said);
        assert_eq!(flags_left(&db).await, 0);
        db.close().await.ok();
    })
    .await;
}

/// The operator reads who revealed what, address included, once the challenge
/// or the account is gone too, and in one workspace at a time.
#[tokio::test(flavor = "multi_thread")]
async fn reveals_are_listed_with_their_address() {
    in_scratch_database(|db| async move {
        let cli = Cli::on(&db).await;
        let (ws, other) = (workspace(&db).await, workspace(&db).await);
        let made = insert_flag(&db, &keys(FIRST, None), ws, "CTF{canary}").await;
        let slug = challenges::Entity::find_by_id(made)
            .one(&db)
            .await
            .expect("reads")
            .expect("exists")
            .slug;
        let reader = insert_user(&db).await;
        let name = users::Entity::find_by_id(reader)
            .one(&db)
            .await
            .expect("reads")
            .expect("exists")
            .username;
        let deleted = Uuid::now_v7();
        let trace = |ws, challenge, user, ip: Option<&str>| flag_reveals::ActiveModel {
            workspace_id: Set(ws),
            challenge_id: Set(challenge),
            user_id: Set(user),
            ip_address: Set(ip.map(|ip| ip.parse().expect("an address"))),
            ..Default::default()
        };
        flag_reveals::Entity::insert_many([
            trace(ws, made, Some(reader), Some("203.0.113.7/32")),
            trace(ws, deleted, None, None),
            trace(other, made, Some(reader), Some("198.51.100.9/32")),
        ])
        .exec(&db)
        .await
        .expect("the traces insert");

        let listed = cli.run(&["flags", "reveals", "--workspace", &ws.to_string()]);
        assert!(listed.done, "{}", listed.said);
        let line = |what: &str| {
            listed
                .said
                .lines()
                .find(|line| line.contains(what))
                .unwrap_or_else(|| panic!("no {what} in {}", listed.said))
        };
        assert!(line(&slug).contains(&name) && line(&slug).contains(" 203.0.113.7 "));
        assert!(line(&format!("{deleted} (deleted)")).contains("| (deleted) "));
        for absent in ["198.51.100.9", "canary"] {
            assert!(!listed.said.contains(absent), "{}", listed.said);
        }

        let unknown = cli.run(&["flags", "reveals", "--workspace", &deleted.to_string()]);
        assert!(!unknown.done && unknown.said.contains("No workspace with that id"));
        db.close().await.ok();
    })
    .await;
}

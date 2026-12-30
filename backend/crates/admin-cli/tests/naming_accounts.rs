//! Which account a command acts on, and that none acts before the operator
//! has seen it. Runs the built binary, with no terminal, as a script would.
//!
//! In this crate because cargo only gives a test the path of the binaries of
//! its own package. The services come from `test_env`.

use std::process::{Command, Stdio};

use domain::entities::{user_emails, users};
use migration::MigratorTrait;
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, EntityTrait, Set, Statement};
use uuid::Uuid;

#[path = "../../services/tests/common/scratch.rs"]
mod scratch;

use scratch::{base_url, in_scratch_database};

/// Drawn for the tests.
const FLAG_KEY: &str = "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588";

/// What a command answered: whether it succeeded, and all it printed.
struct Outcome {
    done: bool,
    said: String,
}

struct Cli {
    database_url: String,
}

impl Cli {
    async fn on(db: &DatabaseConnection) -> Self {
        migration::Migrator::up(db, None)
            .await
            .expect("migrations must apply");
        let name: String = db
            .query_one_raw(Statement::from_string(
                db.get_database_backend(),
                "SELECT current_database()::text AS name",
            ))
            .await
            .expect("the name reads")
            .expect("one row")
            .try_get("", "name")
            .expect("a text");
        let url = base_url();
        let (server, _) = url.rsplit_once('/').expect("a database name in the URL");
        Self {
            database_url: format!("{server}/{name}"),
        }
    }

    /// Runs the command, its mails going to the log.
    ///
    /// With this environment and no other, and from a directory `.env` is not
    /// found from: the binary looks for one from where it runs upwards, and
    /// would complete its configuration with the development services.
    fn run(&self, args: &[&str]) -> Outcome {
        let redis = test_env::redis_url();
        let output = Command::new(env!("CARGO_BIN_EXE_pwnforge-admin"))
            .args(args)
            .env_clear()
            .current_dir(std::env::temp_dir())
            .env("DATABASE_URL", &self.database_url)
            .env("REDIS_URL", redis)
            .env("PUBLIC_URL", "http://localhost")
            .env("CORS_ORIGIN", "http://localhost")
            .env("JWT_SECRET", "x".repeat(64))
            .env("PWNFORGE_FLAG_KEY", FLAG_KEY)
            .env("EMAIL_BACKEND", "console")
            .env("PWNFORGE_S3_ACCESS_KEY_ID", "unused")
            .env("PWNFORGE_S3_SECRET_ACCESS_KEY", "unused")
            .env("PWNFORGE_S3_BUCKET_ATTACHMENTS", "unused-attachments")
            .env("PWNFORGE_S3_BUCKET_AVATARS", "unused-avatars")
            .stdin(Stdio::null())
            .output()
            .expect("the CLI must run");
        Outcome {
            done: output.status.success(),
            said: [output.stdout, output.stderr]
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .concat(),
        }
    }
}

/// An account under this username, holding this address.
async fn account(db: &DatabaseConnection, username: &str, address: &str, verified: bool) -> Uuid {
    let id = Uuid::now_v7();
    users::ActiveModel {
        id: Set(id),
        username: Set(username.to_owned()),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the account inserts");
    user_emails::ActiveModel {
        id: Set(Uuid::now_v7()),
        user_id: Set(id),
        email: Set(address.to_owned()),
        is_primary: Set(true),
        verified_at: Set(verified.then(|| chrono::Utc::now().into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the address inserts");
    id
}

async fn suspended(db: &DatabaseConnection, id: Uuid) -> bool {
    users::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("the account reads")
        .expect("the account exists")
        .suspended_at
        .is_some()
}

/// An account named like the id of another, from before such names were
/// refused: the bare value designates neither, and each has a selector.
#[tokio::test(flavor = "multi_thread")]
async fn a_username_that_reads_as_an_id_never_stands_for_the_other_account() {
    in_scratch_database(|db| async move {
        let cli = Cli::on(&db).await;
        let victim = account(&db, "victim", "victim@example.test", true).await;
        let lookalike = victim.simple().to_string();
        let attacker = account(&db, &lookalike, "attacker@example.test", true).await;

        for yes in [&[][..], &["--yes"]] {
            let args = [
                &["user", "suspend", &lookalike, "--reason", "spam"][..],
                yes,
            ]
            .concat();
            let refused = cli.run(&args);
            assert!(!refused.done, "{}", refused.said);
            for id in [victim, attacker] {
                assert!(
                    refused.said.contains(&format!("id:{id}")),
                    "{}",
                    refused.said
                );
                assert!(!suspended(&db, id).await);
            }
        }
        // The operator who acts is named under the same rule.
        let refused = cli.run(&["--actor", &lookalike, "audit", "recent"]);
        assert!(!refused.done && refused.said.contains("matches 2 accounts"));
        let refused = cli.run(&["audit", "search", "--actor", &lookalike]);
        assert!(!refused.done && refused.said.contains("matches 2 accounts"));

        let listed = cli.run(&["user", "list", "--uuid-like"]);
        assert!(listed.said.contains(&lookalike), "{}", listed.said);
        assert!(!listed.said.contains("victim"), "{}", listed.said);

        let by_name = format!("username:{lookalike}");
        let done = cli.run(&["user", "suspend", &by_name, "--reason", "spam", "--yes"]);
        assert!(done.done, "{}", done.said);
        assert!(suspended(&db, attacker).await);
        assert!(!suspended(&db, victim).await);

        let by_id = format!("id:{lookalike}");
        let done = cli.run(&["user", "suspend", &by_id, "--reason", "spam", "--yes"]);
        assert!(done.done, "{}", done.said);
        assert!(suspended(&db, victim).await);
        db.close().await.ok();
    })
    .await;
}

/// Without a terminal, no command that changes an account runs on a bare
/// value, nor without `--yes`: each shows the account and says what to type.
#[tokio::test(flavor = "multi_thread")]
async fn every_change_needs_a_stated_account_and_a_confirmation() {
    in_scratch_database(|db| async move {
        let cli = Cli::on(&db).await;
        let ada = account(&db, "ada", "ada@example.test", true).await;
        domain::entities::teams::ActiveModel {
            id: Set(Uuid::now_v7()),
            slug: Set("crew".to_owned()),
            name: Set("Crew".to_owned()),
            color: Set("ember".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("the team inserts");
        let before = users::Entity::find_by_id(ada)
            .one(&db)
            .await
            .expect("reads");

        let commands: [&[&str]; 9] = [
            &["user", "suspend", "--reason", "spam"],
            &["user", "unsuspend"],
            &["user", "delete"],
            &["user", "cancel-deletion"],
            &["user", "promote-instance-admin"],
            &["user", "demote-instance-admin"],
            &["user", "revoke-sessions"],
            &["user", "force-password-reset"],
            &["team", "transfer", "crew"],
        ];
        for command in commands {
            let unconfirmed = cli.run(&[command, &["username:ada"]].concat());
            assert!(!unconfirmed.done, "{command:?}");
            assert!(
                unconfirmed.said.contains("ada@example.test")
                    && unconfirmed.said.contains(&format!("id:{ada} --yes")),
                "{command:?}: {}",
                unconfirmed.said
            );

            let unstated = cli.run(&[command, &["ada", "--yes"]].concat());
            assert!(!unstated.done, "{command:?}");
            assert!(
                unstated.said.contains("--yes needs to know"),
                "{command:?}: {}",
                unstated.said
            );
        }
        let after = users::Entity::find_by_id(ada)
            .one(&db)
            .await
            .expect("reads");
        assert_eq!(before, after, "nothing was changed");
        db.close().await.ok();
    })
    .await;
}

/// An address names the account that confirmed it, whoever else registered
/// with it. When nobody did, one account waiting on it can be named by it,
/// several cannot.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_names_the_account_that_confirmed_it() {
    in_scratch_database(|db| async move {
        let cli = Cli::on(&db).await;
        let owner = account(&db, "owner", "shared@example.test", true).await;
        let squatter = account(&db, "squatter", "shared@example.test", false).await;
        let first = account(&db, "first", "waiting@example.test", false).await;

        let done = |address: &str| {
            cli.run(&[
                "user",
                "suspend",
                &format!("email:{address}"),
                "--reason",
                "spam",
                "--yes",
            ])
        };
        assert!(done("shared@example.test").done);
        assert!(suspended(&db, owner).await && !suspended(&db, squatter).await);

        let shown = done("waiting@example.test");
        assert!(shown.done && shown.said.contains("(not confirmed)"));
        assert!(suspended(&db, first).await);

        let second = account(&db, "second", "waiting@example.test", false).await;
        let refused = done("waiting@example.test");
        assert!(!refused.done && refused.said.contains("matches 2 accounts"));
        assert!(!suspended(&db, second).await);
        assert!(!done("nobody@example.test").done);
        db.close().await.ok();
    })
    .await;
}

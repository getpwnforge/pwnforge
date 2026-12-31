//! The real binary, started on a database that holds a flag: it refuses
//! another key than the one the flag is encrypted with, before it listens,
//! and starts with the right one. Then a change of key as an operator does it,
//! one start after the other.
//!
//! In this crate because cargo only gives a test the path of the binaries of
//! its own package. The services come from `test_env`.

use migration::MigratorTrait;
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};

#[path = "../../services/tests/common/fixtures.rs"]
mod fixtures;
#[path = "../../services/tests/common/flags.rs"]
mod flags;
#[path = "../../services/tests/common/scratch.rs"]
mod scratch;
#[path = "common/server.rs"]
mod server;

use fixtures::{insert_user, insert_workspace};
use flags::{FIRST, SECOND, insert_flag, keys};
use scratch::{base_url, in_scratch_database};
use server::{LISTENING, Server, until};

async fn url_of(db: &DatabaseConnection) -> String {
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
    format!("{server}/{name}")
}

fn start(database_url: &str, flag_key: &str, former_key: &str) -> Server {
    server::start(&[
        ("DATABASE_URL", database_url),
        ("REDIS_URL", &test_env::redis_url()),
        ("PWNFORGE_FLAG_KEY", flag_key),
        ("PWNFORGE_FLAG_KEY_PREVIOUS", former_key),
    ])
}

/// The URL of a database that holds a flag encrypted with the first key.
async fn with_one_flag(db: &DatabaseConnection) -> String {
    migration::Migrator::up(db, None)
        .await
        .expect("migrations must apply");
    let owner = insert_user(db).await;
    let workspace = insert_workspace(db, owner).await;
    insert_flag(db, &keys(FIRST, None), workspace, "CTF{canary}").await;
    url_of(db).await
}

#[tokio::test(flavor = "multi_thread")]
async fn another_flag_key_does_not_start() {
    in_scratch_database(|db| async move {
        let url = with_one_flag(&db).await;

        let mut wrong = start(&url, SECOND, "");
        let (listening, said) = until(&mut wrong, LISTENING);
        assert!(!listening, "it listens with another key: {said}");
        assert!(!wrong.wait().expect("it stopped").success());
        assert!(
            said.contains("1 flag(s) in this database are encrypted with the key b8"),
            "{said}"
        );
        for secret in [FIRST, SECOND, "CTF{canary}"] {
            assert!(!said.contains(secret), "a secret is in: {said}");
        }

        let (listening, said) = until(&mut start(&url, FIRST, ""), LISTENING);
        assert!(listening, "the right key does not start: {said}");
        assert!(!said.contains(FIRST), "the key is in: {said}");
    })
    .await;
}

/// The steps of `README.md`: started with both keys, the backend says when the
/// former one can go, and then starts without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_key_ends_with_the_new_one_alone() {
    in_scratch_database(|db| async move {
        let url = with_one_flag(&db).await;

        let moved: &[&str] = &[
            "listening on",
            "every flag now uses the key 18: PWNFORGE_FLAG_KEY_PREVIOUS can be removed",
        ];
        let (done, said) = until(&mut start(&url, SECOND, FIRST), moved);
        assert!(done, "it stopped: {said}");
        for secret in [FIRST, SECOND, "canary"] {
            assert!(!said.contains(secret), "a secret is in: {said}");
        }

        let (listening, said) = until(&mut start(&url, SECOND, ""), LISTENING);
        assert!(listening, "the new key alone does not start: {said}");
        let (listening, _) = until(&mut start(&url, FIRST, ""), LISTENING);
        assert!(!listening, "the former key still starts");
    })
    .await;
}

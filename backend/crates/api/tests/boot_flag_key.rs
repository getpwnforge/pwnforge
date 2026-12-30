//! The real binary, started on a database that holds a flag: it refuses
//! another key than the one the flag is encrypted with, before it listens,
//! and starts with the right one.
//!
//! In this crate because cargo only gives a test the path of the binaries of
//! its own package. The services come from `test_env`.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use migration::MigratorTrait;
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};

#[path = "../../services/tests/common/fixtures.rs"]
mod fixtures;
#[path = "../../services/tests/common/flags.rs"]
mod flags;
#[path = "../../services/tests/common/scratch.rs"]
mod scratch;

use fixtures::{insert_user, insert_workspace};
use flags::{FIRST, SECOND, insert_flag, keys};
use scratch::{base_url, in_scratch_database};

/// Long enough for a slow machine: the binary answers in about a second.
const PATIENCE: Duration = Duration::from_secs(60);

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

/// Killed when the test ends, a failed assertion included.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts the binary with this environment and no other, from a directory
/// `.env` is not found from, on a port the system picks.
fn start(database_url: &str, flag_key: &str) -> Server {
    let storage = test_env::object_storage();
    Server(
        Command::new(env!("CARGO_BIN_EXE_api"))
            .env_clear()
            .current_dir(std::env::temp_dir())
            .env("BACKEND_ENV", "production")
            .env("PORT", "0")
            .env("DATABASE_URL", database_url)
            .env("REDIS_URL", test_env::redis_url())
            .env("PUBLIC_URL", "http://localhost")
            .env("CORS_ORIGIN", "http://localhost")
            .env("JWT_SECRET", "x".repeat(64))
            .env("PWNFORGE_FLAG_KEY", flag_key)
            .env("EMAIL_BACKEND", "console")
            .env("PWNFORGE_S3_ENDPOINT", storage.endpoint)
            .env("PWNFORGE_S3_REGION", storage.region)
            .env("PWNFORGE_S3_FORCE_PATH_STYLE", "true")
            .env("PWNFORGE_S3_ACCESS_KEY_ID", storage.access_key_id)
            .env("PWNFORGE_S3_SECRET_ACCESS_KEY", storage.secret_access_key)
            .env("PWNFORGE_S3_BUCKET_ATTACHMENTS", storage.bucket_attachments)
            .env("PWNFORGE_S3_BUCKET_AVATARS", storage.bucket_avatars)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the server must run"),
    )
}

/// What the server says until it listens (`true`) or stops (`false`).
fn until_listening(server: &mut Server) -> (bool, String) {
    let stdout = server.0.stdout.take().expect("piped");
    let mut stderr = server.0.stderr.take().expect("piped");
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut said = String::new();
        for line in BufReader::new(stdout).lines() {
            let line = line.expect("the log is text");
            said.push_str(&line);
            said.push('\n');
            if line.contains("listening on") {
                let _ = send.send((true, said));
                return;
            }
        }
        // Its output is closed: it stopped, and stderr says why.
        stderr.read_to_string(&mut said).expect("the error is text");
        let _ = send.send((false, said));
    });
    receive
        .recv_timeout(PATIENCE)
        .expect("the server must listen or stop")
}

#[tokio::test(flavor = "multi_thread")]
async fn another_flag_key_does_not_start() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        insert_flag(&db, &keys(FIRST, None), workspace, "CTF{canary}").await;
        let url = url_of(&db).await;

        let mut wrong = start(&url, SECOND);
        let (listening, said) = until_listening(&mut wrong);
        assert!(!listening, "it listens with another key: {said}");
        assert!(!wrong.0.wait().expect("it stopped").success());
        assert!(
            said.contains("1 flag(s) in this database are encrypted with the key b8"),
            "{said}"
        );
        for secret in [FIRST, SECOND, "CTF{canary}"] {
            assert!(!said.contains(secret), "a secret is in: {said}");
        }

        let (listening, said) = until_listening(&mut start(&url, FIRST));
        assert!(listening, "the right key does not start: {said}");
        assert!(!said.contains(FIRST), "the key is in: {said}");
    })
    .await;
}

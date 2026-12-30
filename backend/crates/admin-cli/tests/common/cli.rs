//! The built binary, run on a throwaway database with no terminal, as a script
//! would.
//!
//! Included with `#[path]` by the tests of this crate, beside `scratch.rs`.

use std::process::{Command, Stdio};

use migration::MigratorTrait;
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};

use crate::scratch::base_url;

/// What a command answered: whether it succeeded, and all it printed.
pub struct Outcome {
    pub done: bool,
    pub said: String,
}

pub struct Cli {
    database_url: String,
    /// `PWNFORGE_FLAG_KEY`, drawn for the tests.
    pub flag_key: &'static str,
    /// `PWNFORGE_FLAG_KEY_PREVIOUS`, blank by default as Compose leaves it.
    pub former_key: &'static str,
    /// The object store, for the commands that open it. An address nothing
    /// answers on by default.
    pub store: String,
}

impl Cli {
    pub async fn on(db: &DatabaseConnection) -> Self {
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
            flag_key: "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588",
            former_key: "",
            store: "http://127.0.0.1:1".to_owned(),
        }
    }

    /// Runs the command, its mails going to the log.
    ///
    /// With this environment and no other, and from a directory `.env` is not
    /// found from: the binary looks for one from where it runs upwards, and
    /// would complete its configuration with the development services.
    pub fn run(&self, args: &[&str]) -> Outcome {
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
            .env("PWNFORGE_FLAG_KEY", self.flag_key)
            .env("PWNFORGE_FLAG_KEY_PREVIOUS", self.former_key)
            .env("EMAIL_BACKEND", "console")
            .env("PWNFORGE_S3_ENDPOINT", &self.store)
            .env("PWNFORGE_S3_FORCE_PATH_STYLE", "true")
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

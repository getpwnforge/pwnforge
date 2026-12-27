//! Ordering a statement behind a lock without sleeping a guessed amount: the
//! statement runs on a pool of exactly one connection, so its server process
//! is known in advance, and the test polls `pg_stat_activity` until that
//! process waits on a lock.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use std::time::Duration;

use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement,
};

/// The longest a test waits for a statement to reach its lock.
const MAX_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);

/// A pool of one connection to `url`: whatever runs on it runs on that
/// connection, whose server process `backend_pid` names.
pub async fn single_connection(url: &str) -> DatabaseConnection {
    let mut options = ConnectOptions::new(url);
    options
        .max_connections(1)
        .min_connections(1)
        .sqlx_logging(false);
    Database::connect(options)
        .await
        .expect("a Postgres instance must be reachable")
}

/// The server process behind `conn`.
pub async fn backend_pid<C: ConnectionTrait>(conn: &C) -> i32 {
    conn.query_one_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT pg_backend_pid() AS pid",
    ))
    .await
    .expect("the pid query must succeed")
    .and_then(|row| row.try_get::<i32>("", "pid").ok())
    .expect("the server answers with its pid")
}

/// Whether process `pid` waits on a lock right now.
async fn waits_on_lock(observer: &DatabaseConnection, pid: i32) -> bool {
    observer
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT wait_event_type = 'Lock' AS waiting FROM pg_stat_activity WHERE pid = $1",
            [pid.into()],
        ))
        .await
        .expect("the activity query must succeed")
        .and_then(|row| row.try_get::<Option<bool>>("", "waiting").ok().flatten())
        .unwrap_or(false)
}

/// Polls until process `pid` waits on a lock, and answers `true`; answers
/// `false` as soon as `finished` says the statement ended without ever
/// waiting, which is what a missing lock looks like. Panics past `MAX_WAIT`.
pub async fn reaches_lock(
    observer: &DatabaseConnection,
    pid: i32,
    finished: impl Fn() -> bool,
) -> bool {
    let deadline = tokio::time::Instant::now() + MAX_WAIT;
    loop {
        if waits_on_lock(observer, pid).await {
            return true;
        }
        if finished() {
            return false;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "process {pid} neither waited on a lock nor finished within {MAX_WAIT:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

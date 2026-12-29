//! The database the tests share, with its schema up. Each test works on rows
//! of its own; one that needs a state of its own takes a throwaway database,
//! see `scratch.rs`.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use migration::MigratorTrait;
use sea_orm::sqlx::{self, Connection, PgConnection};
use sea_orm::{Database, DatabaseConnection};

/// The key of `MIGRATION_LOCK_KEY` in the API's `test_support.rs`, so that
/// both suites wait for each other.
const MIGRATION_LOCK_KEY: i64 = 0x7077_6e66_6f72_6761;

/// A connection of this test's own.
///
/// `Migrator::up` takes no lock: on a new database, tests starting together
/// would each run the first migration, and all but one fail. They take turns
/// on an advisory lock, held by a connection apart from the pool, since it
/// belongs to the connection that took it.
pub async fn connect() -> DatabaseConnection {
    let url = test_env::database_url();
    let db = Database::connect(&url)
        .await
        .expect("the test Postgres must be reachable");

    let mut lock = PgConnection::connect(&url)
        .await
        .expect("the test Postgres must be reachable");
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_LOCK_KEY)
        .execute(&mut lock)
        .await
        .expect("the migration lock must be acquired");
    let migrated = migration::Migrator::up(&db, None).await;
    // Closing it releases the lock.
    lock.close().await.expect("the lock connection must close");
    migrated.expect("migrations must apply");

    db
}

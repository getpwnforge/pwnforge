//! CHECK constraints under test: which ones a table has, a refusal that has
//! to name the constraint, and the ablation that drops one in a throwaway
//! database to show that it, and no other, was doing the refusing.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use sea_orm::sea_query::{Alias, Table};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};

/// The CHECK constraints of `table`, in name order. NOT NULL constraints,
/// which Postgres 18 also lists in `pg_constraint`, have a type of their own
/// and are left out.
pub async fn check_names(db: &DatabaseConnection, table: &str) -> Vec<String> {
    db.query_all_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT conname FROM pg_constraint \
         WHERE conrelid = $1::regclass AND contype = 'c' \
         ORDER BY conname",
        [table.into()],
    ))
    .await
    .expect("the catalog query must succeed")
    .into_iter()
    .map(|row| {
        row.try_get::<String>("", "conname")
            .expect("conname is text")
    })
    .collect()
}

/// Asserts that a write failed, and that the error names `check`: a refusal
/// by any other constraint would leave `check` untested.
pub fn assert_refused_by<T: std::fmt::Debug>(result: Result<T, DbErr>, check: &str, what: &str) {
    let error = result.expect_err(&format!("{what} must be refused by {check}"));
    assert!(
        error.to_string().contains(check),
        "{what} must be refused by {check}, got {error}"
    );
}

/// Drops one constraint, for the ablation half of a test.
pub async fn drop_check(db: &DatabaseConnection, table: &str, check: &str) {
    db.execute(
        &Table::alter()
            .table(Alias::new(table))
            .drop_constraint(check.to_owned())
            .to_owned(),
    )
    .await
    .unwrap_or_else(|error| panic!("dropping {check} must succeed: {error}"));
}

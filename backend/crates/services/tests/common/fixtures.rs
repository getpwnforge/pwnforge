//! The users and workspaces the Phase 4 migration tests hang their rows on.
//!
//! Written with `Query::insert` rather than through the entities: the
//! entities follow the latest schema, and these tests run on the schema just
//! before the migration under test. The columns listed exist at every step
//! from the workspaces migration on.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use sea_orm::sea_query::{Alias, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection};
use uuid::Uuid;

pub async fn insert_user(db: &DatabaseConnection) -> Uuid {
    let id = Uuid::now_v7();
    db.execute(
        Query::insert()
            .into_table(Alias::new("users"))
            .columns([
                Alias::new("id"),
                Alias::new("username"),
                Alias::new("password_hash"),
            ])
            .values_panic([
                id.into(),
                format!("u{}", id.simple()).into(),
                "not-a-real-hash".into(),
            ]),
    )
    .await
    .expect("the fixture user must insert");
    id
}

/// A solo workspace owned by `owner`.
pub async fn insert_workspace(db: &DatabaseConnection, owner: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    db.execute(
        Query::insert()
            .into_table(Alias::new("workspaces"))
            .columns([
                Alias::new("id"),
                Alias::new("owner_id"),
                Alias::new("slug"),
                Alias::new("name"),
                Alias::new("color"),
                Alias::new("type"),
                Alias::new("mode"),
            ])
            .values_panic([
                id.into(),
                owner.into(),
                format!("w{}", id.simple()).into(),
                "Fixture".into(),
                "ember".into(),
                "event".into(),
                "solo".into(),
            ]),
    )
    .await
    .expect("the fixture workspace must insert");
    id
}

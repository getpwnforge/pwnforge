//! The migration that creates `object_purge_queue`: its defaults, its
//! checks, and a `down()` that refuses while the queue holds rows.
//!
//! Works in a throwaway database migrated up to the migration before this one.
//! The services come from `test_env`.

use migration::{MigratorTrait, SchemaManager};
use sea_orm::sea_query::{Alias, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr};

#[path = "common/migrations.rs"]
mod migrations;
#[path = "common/scratch.rs"]
mod scratch;

use migrations::position_of;
use scratch::in_scratch_database;

const MIGRATION: &str = "m20261114_090000_object_purge_queue";

async fn has_queue(db: &DatabaseConnection) -> bool {
    SchemaManager::new(db)
        .has_table("object_purge_queue")
        .await
        .expect("the catalog must be readable")
}

/// Written with `Query::insert` rather than through the entity, which follows
/// the latest schema.
async fn insert(
    db: &DatabaseConnection,
    bucket: &str,
    target: &str,
    path: &str,
) -> Result<(), DbErr> {
    db.execute(
        Query::insert()
            .into_table(Alias::new("object_purge_queue"))
            .columns(["bucket", "target", "path"].map(Alias::new))
            .values_panic([bucket.into(), target.into(), path.into()]),
    )
    .await
    .map(drop)
}

/// Whether the one row of the queue has an id, no attempt and no error, and is
/// due as soon as it is written.
async fn first_row_has_its_defaults(db: &DatabaseConnection) -> bool {
    use sea_orm::sea_query::{Expr, ExprTrait};
    db.query_one(
        Query::select()
            .expr(
                Expr::col(Alias::new("id"))
                    .is_not_null()
                    .and(Expr::col(Alias::new("attempts")).eq(0))
                    .and(Expr::col(Alias::new("last_error")).is_null())
                    .and(
                        Expr::col(Alias::new("next_attempt_at"))
                            .lte(Expr::col(Alias::new("created_at"))),
                    ),
            )
            .from(Alias::new("object_purge_queue")),
    )
    .await
    .expect("the queue must be readable")
    .expect("the row is there")
    .try_get_by_index(0)
    .expect("a boolean")
}

/// The table appears with its defaults; the checks admit the two buckets,
/// the two kinds of target, and a prefix only when it ends with `/` or `-`;
/// `down()` refuses while a row is queued, drops the table once none is,
/// and `up()` applies again after it.
#[tokio::test]
async fn the_migration_creates_the_queue_and_rolls_back() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, Some(position_of(MIGRATION)))
            .await
            .expect("the earlier migrations must apply");
        assert!(!has_queue(&db).await, "no queue yet");

        // Exactly one step: the migration under test.
        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply");
        assert!(has_queue(&db).await);

        insert(&db, "avatars", "prefix", "avatars/users/a/")
            .await
            .expect("a prefix ending with '/' is admitted");
        assert!(first_row_has_its_defaults(&db).await);

        insert(&db, "avatars", "prefix", "avatars/users/a/b-")
            .await
            .expect("a prefix ending with '-' is admitted");
        insert(&db, "attachments", "key", "w/c/a")
            .await
            .expect("a key needs no trailing separator");

        for (bucket, target, path, check) in [
            ("avatars", "prefix", "", "ck_object_purge_queue_path"),
            (
                "attachments",
                "prefix",
                "0190f1c2-0000-7000-8000-000000000000",
                "ck_object_purge_queue_path",
            ),
            (
                "avatars",
                "prefix",
                "avatars/users/a",
                "ck_object_purge_queue_path",
            ),
            ("attachments", "key", "", "ck_object_purge_queue_path"),
            (
                "pwnforge-avatars",
                "prefix",
                "a/",
                "ck_object_purge_queue_bucket",
            ),
            ("avatars", "file", "a/", "ck_object_purge_queue_target"),
        ] {
            let refused = insert(&db, bucket, target, path)
                .await
                .expect_err("the row must be refused");
            assert!(
                refused.to_string().contains(check),
                "({bucket}, {target}, {path:?}) must be refused by {check}, got {refused}"
            );
        }

        let kept = migration::Migrator::down(&db, Some(1))
            .await
            .expect_err("down() must refuse while rows are queued");
        assert!(
            kept.to_string().contains("3 pending purge(s)"),
            "the refusal must say why, got {kept}"
        );
        assert!(has_queue(&db).await, "the refused rollback keeps the table");

        db.execute(Query::delete().from_table(Alias::new("object_purge_queue")))
            .await
            .expect("the queue must empty");
        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll an empty queue back");
        assert!(!has_queue(&db).await, "down() drops the table");

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        assert!(has_queue(&db).await);

        db.close().await.ok();
    })
    .await;
}

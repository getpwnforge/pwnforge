//! The migration that creates `object_purge_queue`: its defaults, its
//! checks, and a `down()` that refuses while the queue holds rows.
//!
//! Works in a throwaway database migrated up to the migration before this
//! one. CI provisions the instance and sets `DATABASE_URL`; locally the dev
//! compose exposes one.

use domain::entities::object_purge_queue;
use migration::{MigratorTrait, SchemaManager};
use sea_orm::{ActiveModelTrait, DatabaseConnection, DbErr, EntityTrait, Set};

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

async fn insert(
    db: &DatabaseConnection,
    bucket: &str,
    target: &str,
    path: &str,
) -> Result<object_purge_queue::Model, DbErr> {
    object_purge_queue::ActiveModel {
        bucket: Set(bucket.to_owned()),
        target: Set(target.to_owned()),
        path: Set(path.to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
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

        let row = insert(&db, "avatars", "prefix", "avatars/users/a/")
            .await
            .expect("a prefix ending with '/' is admitted");
        assert!(!row.id.is_nil(), "the id comes from uuidv7()");
        assert_eq!(row.attempts, 0);
        assert_eq!(row.last_error, None);
        assert!(row.next_attempt_at <= row.created_at + chrono::Duration::seconds(1));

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

        object_purge_queue::Entity::delete_many()
            .exec(&db)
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

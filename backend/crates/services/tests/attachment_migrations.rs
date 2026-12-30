//! The two migrations attachments came with: what an upload in progress
//! reserves, on its row of the purge queue, and the deletion of a file in the
//! feed. What each adds, what `down()` takes back or refuses to, and the
//! ablation of the checks.
//!
//! Each works in a throwaway database migrated up to the migration before it.
//! The services come from `test_env`.

use migration::MigratorTrait;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use uuid::Uuid;

#[path = "common/checks.rs"]
mod checks;
#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/migrations.rs"]
mod migrations;
#[path = "common/scratch.rs"]
mod scratch;

use checks::{assert_refused_by, check_names, drop_check};
use fixtures::{insert_user, insert_workspace};
use migrations::position_of;
use scratch::in_scratch_database;

const RESERVATION: &str = "m20270103_090000_purge_queue_reservation";
const ATTACHMENT_DELETED: &str = "m20270103_091000_attachment_deleted_event";
const CK_RESERVED: &str = "ck_object_purge_queue_reserved_bytes";

/// Migrates up to the one before `name`.
async fn stop_before(db: &DatabaseConnection, name: &str) {
    migration::Migrator::up(db, Some(position_of(name)))
        .await
        .expect("the earlier migrations must apply");
}

/// Queues a target as every deletion does, without a word on a reservation.
async fn queue(db: &DatabaseConnection, bucket: &str, target: &str, path: &str) {
    db.execute(
        Query::insert()
            .into_table(Alias::new("object_purge_queue"))
            .columns(["bucket", "target", "path"].map(Alias::new))
            .values_panic([bucket.into(), target.into(), path.into()]),
    )
    .await
    .expect("the target queues");
}

/// Sets the reservation of the row of `path`.
async fn reserve(db: &DatabaseConnection, path: &str, bytes: Option<i64>) -> Result<(), DbErr> {
    db.execute(
        Query::update()
            .table(Alias::new("object_purge_queue"))
            .value(Alias::new("reserved_bytes"), bytes)
            .and_where(Expr::col(Alias::new("path")).eq(path)),
    )
    .await
    .map(drop)
}

/// The path and the reservation of every row, by path.
async fn reservations(db: &DatabaseConnection) -> Vec<(String, Option<i64>)> {
    db.query_all(
        Query::select()
            .columns(["path", "reserved_bytes"].map(Alias::new))
            .from(Alias::new("object_purge_queue"))
            .order_by(Alias::new("path"), sea_orm::Order::Asc),
    )
    .await
    .expect("the queue must be readable")
    .into_iter()
    .map(|row| {
        (
            row.try_get_by_index(0).expect("path is text"),
            row.try_get_by_index(1).expect("reserved_bytes is a bigint"),
        )
    })
    .collect()
}

/// Rows queued before hold nothing, and neither do new ones; only a single
/// attachment may; `down()` refuses while one does and leaves the queue whole;
/// applied again, nothing is reserved.
#[tokio::test]
async fn a_queue_row_may_hold_a_reservation() {
    in_scratch_database(|db| async move {
        stop_before(&db, RESERVATION).await;
        let former = check_names(&db, "object_purge_queue").await;
        queue(&db, "attachments", "key", "a").await;
        queue(&db, "attachments", "prefix", "b/").await;
        queue(&db, "avatars", "key", "c").await;

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply over a queue that is not empty");
        queue(&db, "attachments", "key", "d").await;
        let nothing_held: Vec<_> = ["a", "b/", "c", "d"]
            .map(|path| (path.to_owned(), None))
            .into();
        assert_eq!(reservations(&db).await, nothing_held);

        for (path, bytes, what) in [
            ("b/", 5, "a reservation on a prefix"),
            ("c", 5, "a reservation on an avatar"),
            ("a", -1, "a negative reservation"),
        ] {
            assert_refused_by(reserve(&db, path, Some(bytes)).await, CK_RESERVED, what);
        }
        reserve(&db, "a", Some(0))
            .await
            .expect("an empty file reserves zero");
        reserve(&db, "d", Some(52_428_800))
            .await
            .expect("an attachment reserves its size");

        let held = reservations(&db).await;
        let error = migration::Migrator::down(&db, Some(1))
            .await
            .expect_err("down() must refuse while an upload holds a reservation")
            .to_string();
        assert!(error.contains("2 row(s)"), "got: {error}");
        assert_eq!(reservations(&db).await, held, "nothing is lost");
        assert!(
            check_names(&db, "object_purge_queue")
                .await
                .contains(&CK_RESERVED.to_owned()),
            "a refused rollback leaves the check"
        );

        for path in ["a", "d"] {
            reserve(&db, path, None).await.expect("it is given back");
        }
        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll back once nothing is reserved");
        assert_eq!(check_names(&db, "object_purge_queue").await, former);

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        assert_eq!(
            reservations(&db).await,
            nothing_held,
            "the queued targets outlive the rollback"
        );

        // Ablation: without the check, what it alone refused goes in.
        drop_check(&db, "object_purge_queue", CK_RESERVED).await;
        reserve(&db, "b/", Some(5))
            .await
            .expect("without the check, a prefix may hold a reservation");
        db.close().await.ok();
    })
    .await;
}

/// The events the feed had before.
const FORMER_EVENTS: [&str; 15] = [
    "challenge.created",
    "challenge.updated",
    "challenge.status_changed",
    "challenge.solved",
    "challenge.unsolved",
    "challenge.assigned",
    "challenge.unassigned",
    "challenge.deleted",
    "note.added",
    "note.deleted",
    "attachment.added",
    "member.joined",
    "tag.created",
    "tag.renamed",
    "tag.deleted",
];

async fn insert_line(
    db: &DatabaseConnection,
    workspace: Uuid,
    r#type: &str,
    target_type: &str,
) -> Result<(), DbErr> {
    db.execute(
        Query::insert()
            .into_table(Alias::new("activity_log"))
            .columns(["workspace_id", "type", "target_type"].map(Alias::new))
            .values_panic([workspace.into(), r#type.into(), target_type.into()]),
    )
    .await
    .map(drop)
}

/// Every check of the feed with its definition as Postgres renders it, so that
/// a rollback is compared on what the checks say and not on their names.
async fn definitions(db: &DatabaseConnection) -> Vec<String> {
    db.query_all_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT conname || ' ' || pg_get_constraintdef(oid) AS def FROM pg_constraint \
         WHERE conrelid = 'activity_log'::regclass AND contype = 'c' ORDER BY conname",
    ))
    .await
    .expect("the catalog query must succeed")
    .into_iter()
    .map(|row| row.try_get::<String>("", "def").expect("def is text"))
    .collect()
}

/// The feed takes `attachment.deleted` and nothing else new; `down()` refuses
/// while a line needs it, then puts the former check back to the letter;
/// `up()` applies again.
#[tokio::test]
async fn the_feed_takes_the_deletion_of_a_file_and_rolls_back() {
    in_scratch_database(|db| async move {
        stop_before(&db, ATTACHMENT_DELETED).await;
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        let former = definitions(&db).await;
        assert_refused_by(
            insert_line(&db, workspace, "attachment.deleted", "attachment").await,
            "ck_activity_log_type",
            "attachment.deleted on the former schema",
        );

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply");
        let opened = definitions(&db).await;
        for event in FORMER_EVENTS.into_iter().chain(["attachment.deleted"]) {
            let target = event.split('.').next().expect("a type has a prefix");
            insert_line(&db, workspace, event, target)
                .await
                .unwrap_or_else(|error| panic!("{event} must be admitted: {error}"));
        }
        for (event, target, check) in [
            // Left out on purpose: a file is never changed, only replaced.
            ("attachment.updated", "attachment", "ck_activity_log_type"),
            (
                "attachment.deleted",
                "challenge",
                "ck_activity_log_type_matches_target",
            ),
        ] {
            assert_refused_by(
                insert_line(&db, workspace, event, target).await,
                check,
                &format!("{event} on {target}"),
            );
        }

        let error = migration::Migrator::down(&db, Some(1))
            .await
            .expect_err("down() must refuse a line the former schema has no place for")
            .to_string();
        assert!(error.contains("1 line(s)"), "got: {error}");
        assert_eq!(
            definitions(&db).await,
            opened,
            "a refused rollback leaves the check as it was"
        );
        db.execute(
            Query::delete()
                .from_table(Alias::new("activity_log"))
                .and_where(Expr::col(Alias::new("type")).eq("attachment.deleted")),
        )
        .await
        .expect("the line deletes");
        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll back once nothing is in the way");
        assert_eq!(definitions(&db).await, former, "the former check is back");

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        assert_eq!(definitions(&db).await, opened);

        // Ablation: without the check, what it alone refused goes in.
        drop_check(&db, "activity_log", "ck_activity_log_type").await;
        insert_line(&db, workspace, "attachment.updated", "attachment")
            .await
            .expect("without the check on types, an unlisted one goes in");
        db.close().await.ok();
    })
    .await;
}

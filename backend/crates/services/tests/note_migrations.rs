//! The two migrations notes came with: the number of a note's version, and the
//! deletion of a note in the feed. What each adds, what `down()` takes back or
//! refuses to, and the ablation of the check.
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

const REVISION: &str = "m20261231_090000_note_revision";
const NOTE_DELETED: &str = "m20261231_091000_note_deleted_event";

/// The events the feed had before.
const FORMER_EVENTS: [&str; 14] = [
    "challenge.created",
    "challenge.updated",
    "challenge.status_changed",
    "challenge.solved",
    "challenge.unsolved",
    "challenge.assigned",
    "challenge.unassigned",
    "challenge.deleted",
    "note.added",
    "attachment.added",
    "member.joined",
    "tag.created",
    "tag.renamed",
    "tag.deleted",
];

/// Migrates up to the one before `name`.
async fn stop_before(db: &DatabaseConnection, name: &str) {
    migration::Migrator::up(db, Some(position_of(name)))
        .await
        .expect("the earlier migrations must apply");
}

async fn insert_challenge(db: &DatabaseConnection, workspace: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    db.execute(
        Query::insert()
            .into_table(Alias::new("categories"))
            .columns(["slug", "color", "display_order"].map(Alias::new))
            .values_panic([
                Expr::val("pwn").cast_as(Alias::new("citext")),
                "rose".into(),
                1.into(),
            ]),
    )
    .await
    .expect("the category inserts");
    db.execute(
        Query::insert()
            .into_table(Alias::new("challenges"))
            .columns(["id", "workspace_id", "slug", "name", "category"].map(Alias::new))
            .values_panic([
                id.into(),
                workspace.into(),
                Expr::val("baby-rop").cast_as(Alias::new("citext")),
                "Baby ROP".into(),
                Expr::val("pwn").cast_as(Alias::new("citext")),
            ]),
    )
    .await
    .expect("the challenge inserts");
    id
}

/// A note written without naming its revision, as every insert does.
async fn insert_note(db: &DatabaseConnection, challenge: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    db.execute(
        Query::insert()
            .into_table(Alias::new("challenge_notes"))
            .columns(["id", "challenge_id", "title", "body"].map(Alias::new))
            .values_panic([
                id.into(),
                challenge.into(),
                "Plan".into(),
                "leak, then rop".into(),
            ]),
    )
    .await
    .expect("the note inserts");
    id
}

/// The text and the revision of a note.
async fn read_note(db: &DatabaseConnection, note: Uuid) -> (String, i32) {
    let row = db
        .query_one(
            Query::select()
                .columns(["body", "revision"].map(Alias::new))
                .from(Alias::new("challenge_notes"))
                .and_where(Expr::col(Alias::new("id")).eq(note)),
        )
        .await
        .expect("the lookup must succeed")
        .expect("the note is there");
    (
        row.try_get_by_index(0).expect("body is text"),
        row.try_get_by_index(1).expect("revision is an integer"),
    )
}

/// `revision` as the catalog describes it: its type, whether it takes NULL,
/// its default. Empty when the column is not there.
async fn revision_column(db: &DatabaseConnection) -> Vec<(String, String, String)> {
    db.query_all_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT data_type::text, is_nullable::text, column_default::text \
         FROM information_schema.columns \
         WHERE table_name = 'challenge_notes' AND column_name = 'revision'",
    ))
    .await
    .expect("the catalog query must succeed")
    .into_iter()
    .map(|row| {
        (
            row.try_get_by_index(0).expect("text"),
            row.try_get_by_index(1).expect("text"),
            row.try_get_by_index(2).expect("a default"),
        )
    })
    .collect()
}

/// Notes written before start at 1, like new ones; rolling back takes the
/// number and leaves the text; applied again, the count starts over.
#[tokio::test]
async fn a_note_gets_a_revision_and_keeps_its_text() {
    in_scratch_database(|db| async move {
        stop_before(&db, REVISION).await;
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        let challenge = insert_challenge(&db, workspace).await;
        let before = insert_note(&db, challenge).await;
        assert!(revision_column(&db).await.is_empty());
        let checks = check_names(&db, "challenge_notes").await;

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply over existing notes");
        let column = [("integer".to_owned(), "NO".to_owned(), "1".to_owned())];
        assert_eq!(revision_column(&db).await, column);
        let after = insert_note(&db, challenge).await;
        for note in [before, after] {
            assert_eq!(
                read_note(&db, note).await,
                ("leak, then rop".to_owned(), 1),
                "a note starts at 1"
            );
        }

        db.execute(
            Query::update()
                .table(Alias::new("challenge_notes"))
                .value(Alias::new("revision"), 7)
                .and_where(Expr::col(Alias::new("id")).eq(before)),
        )
        .await
        .expect("the revision moves");
        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll back, whatever the notes are at");
        assert!(revision_column(&db).await.is_empty());

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        assert_eq!(revision_column(&db).await, column);
        assert_eq!(
            read_note(&db, before).await,
            ("leak, then rop".to_owned(), 1)
        );
        assert_eq!(
            check_names(&db, "challenge_notes").await,
            checks,
            "the checks on a note are untouched"
        );
        db.close().await.ok();
    })
    .await;
}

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

/// The feed takes `note.deleted` and nothing else new; `down()` refuses while
/// a line needs it, then puts the former check back to the letter; `up()`
/// applies again.
#[tokio::test]
async fn the_feed_takes_the_deletion_of_a_note_and_rolls_back() {
    in_scratch_database(|db| async move {
        stop_before(&db, NOTE_DELETED).await;
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        let former = definitions(&db).await;
        assert_refused_by(
            insert_line(&db, workspace, "note.deleted", "note").await,
            "ck_activity_log_type",
            "note.deleted on the former schema",
        );
        for event in FORMER_EVENTS {
            let target = event.split('.').next().expect("a type has a prefix");
            insert_line(&db, workspace, event, target)
                .await
                .expect("a former event inserts on the former schema");
        }

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply over existing lines");
        let opened = definitions(&db).await;
        for event in FORMER_EVENTS.into_iter().chain(["note.deleted"]) {
            let target = event.split('.').next().expect("a type has a prefix");
            insert_line(&db, workspace, event, target)
                .await
                .unwrap_or_else(|error| panic!("{event} must be admitted: {error}"));
        }
        for (event, target, check) in [
            // Left out on purpose: only its author changes a note.
            ("note.updated", "note", "ck_activity_log_type"),
            (
                "note.deleted",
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
                .and_where(Expr::col(Alias::new("type")).eq("note.deleted")),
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
        insert_line(&db, workspace, "note.updated", "note")
            .await
            .expect("without the check on types, an unlisted one goes in");
        db.close().await.ok();
    })
    .await;
}

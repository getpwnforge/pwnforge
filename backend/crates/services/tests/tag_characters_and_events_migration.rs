//! The migration that opens tag slugs to `+`, `#` and `.`, and the feed to
//! the events of tags: what each check admits and refuses before and after,
//! what `down()` refuses to roll back, and the ablation of each check.
//!
//! Works in a throwaway database migrated up to the migration before this one.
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

const MIGRATION: &str = "m20261229_180000_tag_characters_and_events";

/// Slugs the former check takes, and so does the new one.
const PLAIN: [&str; 5] = [
    "heap",
    "heap-2",
    "0day",
    "tcache-poisoning",
    "abcdefghijklmnopqrstuvwxyz012345",
];

/// Slugs only the new check takes.
const OPENED: [&str; 9] = [
    "c++",
    "c#",
    "c++17",
    ".net",
    "node.js",
    "glibc-2.35",
    "a.b-c.d",
    "c#.net",
    // 32 characters: the ceiling, not past it.
    "abcdefghijklmnopqrstuvwxyz01.345",
];

/// Slugs neither check takes.
const REFUSED: [&str; 22] = [
    "",
    ".",
    "...",
    "+",
    "++",
    "#",
    "#pwn",
    "+1",
    "-lead",
    "trail-",
    "trail.",
    "a..b",
    "a--b",
    "a.-b",
    "a-#b",
    "..net",
    ".-net",
    // Uppercase: proves that the regex runs on `slug::text`. On the citext
    // value itself it would match.
    "C++",
    "two words",
    "snake_case",
    "a/b",
    // 33 characters.
    "abcdefghijklmnopqrstuvwxyz01.3456",
];

const TAG_EVENTS: [&str; 3] = ["tag.created", "tag.renamed", "tag.deleted"];

/// The events the feed had before.
const FORMER_EVENTS: [&str; 11] = [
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
];

async fn insert_tag(db: &DatabaseConnection, workspace: Uuid, slug: &str) -> Result<(), DbErr> {
    db.execute(
        Query::insert()
            .into_table(Alias::new("tags"))
            .columns([Alias::new("workspace_id"), Alias::new("slug")])
            .values_panic([
                workspace.into(),
                Expr::val(slug).cast_as(Alias::new("citext")),
            ]),
    )
    .await
    .map(drop)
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

/// Every check of both tables with its definition as Postgres renders it, so
/// that a rollback is compared on what the checks say and not on their names.
async fn definitions(db: &DatabaseConnection) -> Vec<String> {
    db.query_all_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT conname || ' ' || pg_get_constraintdef(oid) AS def FROM pg_constraint \
         WHERE conrelid IN ('tags'::regclass, 'activity_log'::regclass) AND contype = 'c' \
         ORDER BY conname",
    ))
    .await
    .expect("the catalog query must succeed")
    .into_iter()
    .map(|row| row.try_get::<String>("", "def").expect("def is text"))
    .collect()
}

async fn delete_where(db: &DatabaseConnection, table: &str, column: &str, values: &[&str]) {
    db.execute(
        Query::delete().from_table(Alias::new(table)).and_where(
            Expr::col(Alias::new(column))
                .cast_as(Alias::new("text"))
                .is_in(values.iter().copied()),
        ),
    )
    .await
    .expect("the rows delete");
}

/// `down()` refused, naming both counts, and nothing rolled back.
async fn assert_down_refuses(db: &DatabaseConnection, tags: usize, lines: usize) {
    let before = definitions(db).await;
    let error = migration::Migrator::down(db, Some(1))
        .await
        .expect_err("down() must refuse rows the former schema has no place for")
        .to_string();
    assert!(
        error.contains(&format!("{tags} tag(s)")) && error.contains(&format!("{lines} line(s)")),
        "the refusal must count what is in the way, got: {error}"
    );
    assert_eq!(
        definitions(db).await,
        before,
        "a refused rollback leaves every check as it was"
    );
}

/// Existing rows stay; each check opens to what it should and no further;
/// `down()` refuses while a tag or a line needs the new checks, and puts the
/// former ones back to the letter once none does; `up()` applies again.
#[tokio::test]
async fn the_migration_opens_the_checks_and_rolls_back() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, Some(position_of(MIGRATION)))
            .await
            .expect("the earlier migrations must apply");
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        let former = definitions(&db).await;
        for slug in PLAIN {
            insert_tag(&db, workspace, slug)
                .await
                .expect("a plain slug inserts on the former schema");
        }
        for slug in OPENED {
            assert_refused_by(insert_tag(&db, workspace, slug).await, "ck_tags_slug", slug);
        }
        for event in FORMER_EVENTS {
            let target = event.split('.').next().expect("a type has a prefix");
            insert_line(&db, workspace, event, target)
                .await
                .expect("a former event inserts on the former schema");
        }
        assert!(
            insert_line(&db, workspace, "tag.created", "tag")
                .await
                .is_err(),
            "the former feed has no tag event"
        );

        // Exactly one step: the migration under test.
        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply over existing rows");
        let opened = definitions(&db).await;
        assert_eq!(
            check_names(&db, "tags").await,
            ["ck_tags_slug", "ck_tags_system_scope"]
        );
        assert_eq!(
            check_names(&db, "activity_log").await,
            [
                "ck_activity_log_no_flag",
                "ck_activity_log_payload_object",
                "ck_activity_log_target_type",
                "ck_activity_log_type",
                "ck_activity_log_type_matches_target",
            ]
        );

        for slug in OPENED {
            insert_tag(&db, workspace, slug)
                .await
                .unwrap_or_else(|error| panic!("{slug:?} must be admitted: {error}"));
        }
        for slug in REFUSED {
            assert_refused_by(
                insert_tag(&db, workspace, slug).await,
                "ck_tags_slug",
                &format!("{slug:?}"),
            );
        }

        for event in TAG_EVENTS.into_iter().chain(FORMER_EVENTS) {
            let target = event.split('.').next().expect("a type has a prefix");
            insert_line(&db, workspace, event, target)
                .await
                .unwrap_or_else(|error| panic!("{event} must be admitted: {error}"));
        }
        for (event, target, check) in [
            ("tag.set", "tag", "ck_activity_log_type"),
            (
                "tag.created",
                "challenge",
                "ck_activity_log_type_matches_target",
            ),
            (
                "challenge.created",
                "tag",
                "ck_activity_log_type_matches_target",
            ),
            ("tag.created", "tags", "ck_activity_log_target_type"),
        ] {
            assert_refused_by(
                insert_line(&db, workspace, event, target).await,
                check,
                &format!("{event} on {target}"),
            );
        }

        // Either kind of row is enough to refuse, whatever the other is.
        assert_down_refuses(&db, OPENED.len(), TAG_EVENTS.len()).await;
        delete_where(&db, "activity_log", "type", &TAG_EVENTS).await;
        assert_down_refuses(&db, OPENED.len(), 0).await;
        delete_where(&db, "tags", "slug", &OPENED).await;
        insert_line(&db, workspace, "tag.deleted", "tag")
            .await
            .expect("a tag event inserts");
        assert_down_refuses(&db, 0, 1).await;
        delete_where(&db, "activity_log", "type", &TAG_EVENTS).await;

        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll back once nothing is in the way");
        assert_eq!(definitions(&db).await, former, "the former checks are back");
        assert_refused_by(
            insert_tag(&db, workspace, "c++").await,
            "ck_tags_slug",
            "c++ after down()",
        );

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        assert_eq!(definitions(&db).await, opened);

        // Ablation: without its check, what it alone refused goes in.
        drop_check(&db, "tags", "ck_tags_slug").await;
        for slug in REFUSED {
            insert_tag(&db, workspace, slug)
                .await
                .unwrap_or_else(|error| panic!("without its check, {slug:?}: {error}"));
        }
        drop_check(&db, "activity_log", "ck_activity_log_type").await;
        insert_line(&db, workspace, "tag.set", "tag")
            .await
            .expect("without the check on types, an unlisted one goes in");
        drop_check(&db, "activity_log", "ck_activity_log_type_matches_target").await;
        insert_line(&db, workspace, "tag.created", "challenge")
            .await
            .expect("without the match, a wrong target goes in");
        assert_refused_by(
            insert_line(&db, workspace, "tag.created", "tags").await,
            "ck_activity_log_target_type",
            "a target outside the list",
        );

        db.close().await.ok();
    })
    .await;
}

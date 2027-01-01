//! The migration that creates `activity_log`: its defaults, what each check
//! admits and refuses, the keys, `down()`, and the ablation of each check. Then
//! the migration that drops the index nothing reads through any more.
//!
//! Each works in a throwaway database migrated up to the migration before its
//! own.
//! The services come from `test_env`.

use migration::{MigratorTrait, SchemaManager};
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use serde_json::{Value as Json, json};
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

const MIGRATION: &str = "m20261124_092000_activity_log";
const DROP_TARGET_INDEX: &str = "m20270105_090000_drop_activity_log_target_index";

const CHECKS: [&str; 5] = [
    "ck_activity_log_no_flag",
    "ck_activity_log_payload_object",
    "ck_activity_log_target_type",
    "ck_activity_log_type",
    "ck_activity_log_type_matches_target",
];

const TYPES: [&str; 11] = [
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

#[derive(Clone, Debug)]
struct Entry {
    actor: Option<Uuid>,
    r#type: &'static str,
    target_type: &'static str,
    payload: Json,
}

fn entry(r#type: &'static str, target_type: &'static str, payload: Json) -> Entry {
    Entry {
        actor: None,
        r#type,
        target_type,
        payload,
    }
}

async fn insert(db: &DatabaseConnection, workspace: Uuid, entry: &Entry) -> Result<Uuid, DbErr> {
    let id = Uuid::now_v7();
    db.execute(
        Query::insert()
            .into_table(Alias::new("activity_log"))
            .columns(
                [
                    "id",
                    "workspace_id",
                    "actor_id",
                    "type",
                    "target_type",
                    "target_id",
                    "payload",
                ]
                .map(Alias::new),
            )
            .values_panic([
                id.into(),
                workspace.into(),
                entry.actor.into(),
                entry.r#type.into(),
                entry.target_type.into(),
                Uuid::now_v7().into(),
                entry.payload.clone().into(),
            ]),
    )
    .await?;
    Ok(id)
}

async fn has_log(db: &DatabaseConnection) -> bool {
    SchemaManager::new(db)
        .has_table("activity_log")
        .await
        .expect("the catalog must be readable")
}

/// The actor and payload of one line, read back.
async fn stored(db: &DatabaseConnection, id: Uuid) -> Option<(Option<Uuid>, Json)> {
    db.query_one(
        Query::select()
            .columns([Alias::new("actor_id"), Alias::new("payload")])
            .from(Alias::new("activity_log"))
            .and_where(Expr::col(Alias::new("id")).eq(id)),
    )
    .await
    .expect("the lookup must succeed")
    .map(|row| {
        (
            row.try_get_by_index(0)
                .expect("actor_id is a nullable uuid"),
            row.try_get_by_index(1).expect("payload is jsonb"),
        )
    })
}

/// Lines each refused by one check, the first in name order that they
/// break. All but one break that check alone; see the target type below.
fn refused() -> Vec<(&'static str, Entry)> {
    vec![
        // Not a Phase 4 event, though its prefix and target agree.
        (
            "ck_activity_log_type",
            entry("challenge.revealed", "challenge", json!({})),
        ),
        (
            "ck_activity_log_type",
            entry("note.deleted", "note", json!({})),
        ),
        (
            "ck_activity_log_type_matches_target",
            entry("note.added", "challenge", json!({})),
        ),
        (
            "ck_activity_log_type_matches_target",
            entry("member.joined", "note", json!({})),
        ),
        // Implied by the two checks on `type`: a listed type starts with a
        // listed target, and the target has to equal that start. No line can
        // break this check alone; it only names the error first.
        (
            "ck_activity_log_target_type",
            entry("challenge.created", "workspace", json!({})),
        ),
        (
            "ck_activity_log_payload_object",
            entry("challenge.created", "challenge", json!([])),
        ),
        (
            "ck_activity_log_payload_object",
            entry("challenge.created", "challenge", json!(42)),
        ),
        (
            "ck_activity_log_payload_object",
            entry("challenge.created", "challenge", Json::Null),
        ),
        (
            "ck_activity_log_no_flag",
            entry("challenge.updated", "challenge", json!({"flag": "CTF{x}"})),
        ),
        (
            "ck_activity_log_no_flag",
            entry(
                "challenge.updated",
                "challenge",
                json!({"flag_encrypted": "AAAA"}),
            ),
        ),
        (
            "ck_activity_log_no_flag",
            entry(
                "challenge.solved",
                "challenge",
                json!({"flag_plaintext": null}),
            ),
        ),
    ]
}

/// The table appears with its defaults; each check admits what it should and
/// refuses what it should, by name; the actor is forgotten with their account
/// and the lines go with their workspace; `down()` drops the table and `up()`
/// applies again; and with each check dropped in turn, the lines it refused
/// go in.
#[tokio::test]
async fn the_migration_creates_the_feed_and_rolls_back() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, Some(position_of(MIGRATION)))
            .await
            .expect("the earlier migrations must apply");
        let owner = insert_user(&db).await;
        let actor = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        assert!(!has_log(&db).await, "no table yet");

        // Exactly one step: the migration under test.
        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply");
        assert!(has_log(&db).await);
        assert_eq!(check_names(&db, "activity_log").await, CHECKS);

        // The defaults, on a line given only what has none.
        let minimal = Uuid::now_v7();
        db.execute(
            Query::insert()
                .into_table(Alias::new("activity_log"))
                .columns(["id", "workspace_id", "type", "target_type"].map(Alias::new))
                .values_panic([
                    minimal.into(),
                    workspace.into(),
                    "member.joined".into(),
                    "member".into(),
                ]),
        )
        .await
        .expect("a line with only its required columns inserts");
        assert_eq!(stored(&db, minimal).await, Some((None, json!({}))));

        // Every Phase 4 type, on its own target.
        for r#type in TYPES {
            let target = r#type.split('.').next().expect("a type has a prefix");
            insert(&db, workspace, &entry(r#type, target, json!({})))
                .await
                .unwrap_or_else(|error| panic!("{type} must be admitted: {error}"));
        }
        // The rules on content: a field may be named "flag", never carry one.
        for payload in [
            json!({"points": 100}),
            json!({"fields": ["name", "flag"]}),
            json!({"name": "Baby ROP"}),
            json!({"via": "invitation", "role": "member"}),
            json!({"nested": {"flag": "not a top-level key"}}),
        ] {
            insert(
                &db,
                workspace,
                &entry("challenge.updated", "challenge", payload.clone()),
            )
            .await
            .unwrap_or_else(|error| panic!("{payload} must be admitted: {error}"));
        }

        for (check, line) in refused() {
            assert_refused_by(
                insert(&db, workspace, &line).await,
                check,
                &format!("{line:?}"),
            );
        }

        // The actor goes with their account, the line stays.
        let by_actor = insert(
            &db,
            workspace,
            &Entry {
                actor: Some(actor),
                ..entry("challenge.solved", "challenge", json!({"points": 100}))
            },
        )
        .await
        .expect("a line with an actor inserts");
        db.execute(
            Query::delete()
                .from_table(Alias::new("users"))
                .and_where(Expr::col(Alias::new("id")).eq(actor)),
        )
        .await
        .expect("an account that owns no workspace can be deleted");
        assert_eq!(
            stored(&db, by_actor).await,
            Some((None, json!({"points": 100}))),
            "the line stays without its actor"
        );

        // The lines go with their workspace.
        let other = insert_workspace(&db, owner).await;
        let doomed = insert(&db, other, &entry("note.added", "note", json!({})))
            .await
            .expect("a line inserts");
        db.execute(
            Query::delete()
                .from_table(Alias::new("workspaces"))
                .and_where(Expr::col(Alias::new("id")).eq(other)),
        )
        .await
        .expect("the workspace deletes");
        assert_eq!(stored(&db, doomed).await, None, "the feed cascades");

        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll the migration back");
        assert!(!has_log(&db).await, "down() drops the table");

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        assert!(has_log(&db).await);

        // Ablation: each check dropped alone lets in the lines it refused,
        // except the target type, whose line the match on `type` still
        // refuses until that check goes too. Name order puts the target type
        // first.
        let lines = refused();
        for check in CHECKS {
            drop_check(&db, "activity_log", check).await;
            for (_, line) in lines.iter().filter(|(by, _)| *by == check) {
                let result = insert(&db, workspace, line).await;
                if check == "ck_activity_log_target_type" {
                    assert_refused_by(
                        result,
                        "ck_activity_log_type_matches_target",
                        "without the target type check, a target outside the list",
                    );
                } else {
                    result.unwrap_or_else(|error| {
                        panic!("without {check}, {line:?} must be admitted: {error}")
                    });
                }
            }
        }
        let (_, implied) = lines
            .iter()
            .find(|(by, _)| *by == "ck_activity_log_target_type")
            .expect("the target type has a line");
        insert(&db, workspace, implied)
            .await
            .expect("without both checks, a target outside the list is admitted");

        db.close().await.ok();
    })
    .await;
}

/// The indexes of the feed, each as PostgreSQL writes it, in name order.
async fn indexes(db: &DatabaseConnection) -> Vec<(String, String)> {
    db.query_all_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT indexname::text, indexdef FROM pg_indexes \
         WHERE tablename = 'activity_log' ORDER BY indexname",
    ))
    .await
    .expect("the catalog query must succeed")
    .into_iter()
    .map(|row| {
        (
            row.try_get_by_index(0).expect("indexname is text"),
            row.try_get_by_index(1).expect("indexdef is text"),
        )
    })
    .collect()
}

/// `up()` takes that index and no other; `down()` puts back the same one.
#[tokio::test]
async fn the_index_by_target_goes_alone_and_comes_back_as_it_was() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, Some(position_of(DROP_TARGET_INDEX)))
            .await
            .expect("the earlier migrations must apply");
        let former = indexes(&db).await;
        let names = |indexes: &[(String, String)]| -> Vec<String> {
            indexes.iter().map(|(name, _)| name.clone()).collect()
        };
        assert_eq!(
            names(&former),
            [
                "activity_log_pkey",
                "idx_activity_log_actor_id",
                "idx_activity_log_challenge",
                "idx_activity_log_feed",
                "idx_activity_log_target",
            ]
        );

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply");
        assert_eq!(
            names(&indexes(&db).await),
            [
                "activity_log_pkey",
                "idx_activity_log_actor_id",
                "idx_activity_log_challenge",
                "idx_activity_log_feed",
            ]
        );

        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll the migration back");
        assert_eq!(indexes(&db).await, former);

        db.close().await.ok();
    })
    .await;
}

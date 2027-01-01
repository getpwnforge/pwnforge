//! The two generated columns the list of challenges came with: the text a
//! search compares, and the challenge a line of the feed is about. What each
//! holds on the rows already there and on new ones, that it follows its
//! sources, and that `down()` takes it back without touching them.
//!
//! Each works in a throwaway database migrated up to the migration before it.
//! The services come from `test_env`.

use migration::MigratorTrait;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Order, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/migrations.rs"]
mod migrations;
#[path = "common/scratch.rs"]
mod scratch;

use fixtures::{insert_user, insert_workspace};
use migrations::position_of;
use scratch::in_scratch_database;

const SEARCH_TEXT: &str = "m20270104_090000_challenge_search_text";
const CHALLENGE_ID: &str = "m20270104_091000_activity_log_challenge_id";
const INDEX: &str = "idx_activity_log_challenge";

/// Migrates up to the one before `name`.
async fn stop_before(db: &DatabaseConnection, name: &str) {
    migration::Migrator::up(db, Some(position_of(name)))
        .await
        .expect("the earlier migrations must apply");
}

async fn up(db: &DatabaseConnection) {
    migration::Migrator::up(db, Some(1))
        .await
        .expect("the migration must apply");
}

async fn down(db: &DatabaseConnection) {
    migration::Migrator::down(db, Some(1))
        .await
        .expect("the migration must roll back");
}

/// The columns of `table`, in name order.
async fn columns(db: &DatabaseConnection, table: &str) -> Vec<String> {
    db.query_all_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT attname::text FROM pg_attribute \
         WHERE attrelid = $1::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attname",
        [table.into()],
    ))
    .await
    .expect("the catalog query must succeed")
    .into_iter()
    .map(|row| row.try_get_by_index(0).expect("attname is text"))
    .collect()
}

/// The definition of the index, as Postgres renders it.
async fn index_definition(db: &DatabaseConnection) -> Option<String> {
    db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT indexdef FROM pg_indexes WHERE indexname = $1",
        [INDEX.into()],
    ))
    .await
    .expect("the catalog query must succeed")
    .map(|row| row.try_get_by_index(0).expect("indexdef is text"))
}

async fn insert_challenge(
    db: &DatabaseConnection,
    workspace: Uuid,
    slug: &str,
    name: &str,
    description: Option<&str>,
) {
    db.execute(
        Query::insert()
            .into_table(Alias::new("challenges"))
            .columns(["workspace_id", "slug", "name", "description", "category"].map(Alias::new))
            .values_panic([
                workspace.into(),
                slug.into(),
                name.into(),
                description.into(),
                "pwn".into(),
            ]),
    )
    .await
    .expect("the challenge must insert");
}

async fn search_text(db: &DatabaseConnection, slug: &str) -> String {
    db.query_one(
        Query::select()
            .column(Alias::new("search_text"))
            .from(Alias::new("challenges"))
            .and_where(Expr::col(Alias::new("slug")).eq(slug)),
    )
    .await
    .expect("the query must succeed")
    .expect("the challenge is there")
    .try_get_by_index(0)
    .expect("search_text is text")
}

/// The normalised text is there for the challenges of before and for new ones,
/// follows the name and the description, and cannot be written.
#[tokio::test]
async fn a_challenge_has_the_text_a_search_compares() {
    in_scratch_database(|db| async move {
        stop_before(&db, SEARCH_TEXT).await;
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        db.execute(
            Query::insert()
                .into_table(Alias::new("categories"))
                .columns(["slug", "color", "display_order"].map(Alias::new))
                .values_panic(["pwn".into(), "ember".into(), 1.into()]),
        )
        .await
        .expect("the category must insert");
        let former = columns(&db, "challenges").await;
        insert_challenge(&db, workspace, "old", "Déchiffrer", Some("ŒUVRE Æther")).await;

        up(&db).await;
        assert_eq!(search_text(&db, "old").await, "dechiffrer\noeuvre aether");
        for (slug, name, description, expected) in [
            ("bare", "Baby ROP", None, "baby rop\n"),
            // The accent as a character of its own, and marks in a row.
            ("apart", "E\u{301}te\u{301}\u{302}", Some(""), "ete\n"),
            ("case", "ΑΣ Ż İ", Some("50% _x_ \\"), "ας z i\n50% _x_ \\"),
            ("kept", "漢字 ß", Some("a\tb\r\nc"), "漢字 ß\na\tb\r\nc"),
        ] {
            insert_challenge(&db, workspace, slug, name, description).await;
            let text = search_text(&db, slug).await;
            // A final sigma has two lowercase forms, and either would do.
            assert_eq!(text.replace('ς', "σ"), expected.replace('ς', "σ"), "{slug}");
        }

        let update = |column: &str, value: &str| {
            Query::update()
                .table(Alias::new("challenges"))
                .value(Alias::new(column), value)
                .and_where(Expr::col(Alias::new("slug")).eq("old"))
                .to_owned()
        };
        for (column, value) in [("name", "Forgé"), ("description", "À NEUF")] {
            db.execute(&update(column, value)).await.expect("updated");
        }
        assert_eq!(search_text(&db, "old").await, "forge\na neuf");
        db.execute(&update("search_text", "x"))
            .await
            .expect_err("a generated column is not written");

        // The longest text the table admits, in characters that come apart the
        // most.
        insert_challenge(
            &db,
            workspace,
            "long",
            &"ế".repeat(200),
            Some(&"각".repeat(20_000)),
        )
        .await;

        down(&db).await;
        assert_eq!(columns(&db, "challenges").await, former);
        up(&db).await;
        assert_eq!(
            search_text(&db, "old").await,
            "forge\na neuf",
            "nothing was lost"
        );
        db.close().await.ok();
    })
    .await;
}

async fn insert_line(
    db: &DatabaseConnection,
    workspace: Uuid,
    r#type: &str,
    target: Uuid,
    payload: Value,
) -> Result<(), DbErr> {
    let target_type = r#type.split('.').next().expect("a type has a prefix");
    db.execute(
        Query::insert()
            .into_table(Alias::new("activity_log"))
            .columns(
                [
                    "workspace_id",
                    "type",
                    "target_type",
                    "target_id",
                    "payload",
                ]
                .map(Alias::new),
            )
            .values_panic([
                workspace.into(),
                r#type.into(),
                target_type.into(),
                target.into(),
                payload.into(),
            ]),
    )
    .await
    .map(drop)
}

/// The type and the challenge of every line, by type.
async fn lines(db: &DatabaseConnection) -> Vec<(String, Option<Uuid>)> {
    db.query_all(
        Query::select()
            .columns(["type", "challenge_id"].map(Alias::new))
            .from(Alias::new("activity_log"))
            .order_by(Alias::new("type"), Order::Asc),
    )
    .await
    .expect("the feed must be readable")
    .into_iter()
    .map(|row| {
        (
            row.try_get_by_index(0).expect("type is text"),
            row.try_get_by_index(1).expect("challenge_id is a uuid"),
        )
    })
    .collect()
}

/// A line says which challenge it is about, whether that is its target or in
/// its payload, and nothing for a tag or a member, whatever their payload says.
/// An id that does not read as one is refused.
#[tokio::test]
async fn a_line_of_the_feed_names_its_challenge() {
    in_scratch_database(|db| async move {
        stop_before(&db, CHALLENGE_ID).await;
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        let former = columns(&db, "activity_log").await;
        let challenge = Uuid::now_v7();
        let other = Uuid::now_v7();
        let named = json!({ "challenge_id": challenge });
        for (r#type, target, payload) in [
            ("attachment.added", other, named.clone()),
            ("challenge.solved", challenge, json!({ "points": 100 })),
            ("note.added", other, named.clone()),
            ("tag.created", other, named.clone()),
        ] {
            insert_line(&db, workspace, r#type, target, payload)
                .await
                .expect(r#type);
        }

        up(&db).await;
        insert_line(&db, workspace, "attachment.deleted", other, named.clone())
            .await
            .expect("a new line");
        insert_line(&db, workspace, "member.joined", other, named)
            .await
            .expect("a new line");
        insert_line(&db, workspace, "note.deleted", other, json!({}))
            .await
            .expect("a line that names none");
        let expected = [
            ("attachment.added", Some(challenge)),
            ("attachment.deleted", Some(challenge)),
            ("challenge.solved", Some(challenge)),
            ("member.joined", None),
            ("note.added", Some(challenge)),
            ("note.deleted", None),
            ("tag.created", None),
        ]
        .map(|(r#type, challenge)| (r#type.to_owned(), challenge));
        assert_eq!(lines(&db).await, expected);

        let unreadable = json!({ "challenge_id": "not-an-id" });
        let error = insert_line(&db, workspace, "note.added", other, unreadable)
            .await
            .expect_err("an id that is not one");
        assert!(error.to_string().contains("uuid"), "got: {error}");

        let index = index_definition(&db).await.expect("the index is there");
        assert!(
            index.contains("(challenge_id, created_at DESC, id DESC)")
                && index.contains("WHERE (challenge_id IS NOT NULL)"),
            "got: {index}"
        );

        down(&db).await;
        assert_eq!(columns(&db, "activity_log").await, former);
        assert_eq!(index_definition(&db).await, None);
        up(&db).await;
        assert_eq!(lines(&db).await, expected, "nothing was lost");
        db.close().await.ok();
    })
    .await;
}

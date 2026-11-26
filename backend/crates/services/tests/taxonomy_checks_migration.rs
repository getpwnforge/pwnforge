//! The migration that drops `categories.label` and adds the checks of
//! `categories` and `tags`: what an existing row reads once it applies, what
//! each check admits and refuses, `down()`, and the ablation of each check.
//!
//! Works in a throwaway database migrated up to the migration before this
//! one. CI provisions the instance and sets `DATABASE_URL`; locally the dev
//! compose exposes one.

use migration::{MigratorTrait, SchemaManager};
use sea_orm::sea_query::{Alias, Expr, Query};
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

const MIGRATION: &str = "m20261124_090000_taxonomy_checks";

#[derive(Clone, Copy, Debug)]
enum Row {
    Category {
        slug: &'static str,
        color: &'static str,
        order: i32,
    },
    /// `workspace` true hangs the tag on the fixture workspace.
    Tag {
        workspace: bool,
        slug: &'static str,
        is_system: bool,
    },
}

impl Row {
    fn table(self) -> &'static str {
        match self {
            Row::Category { .. } => "categories",
            Row::Tag { .. } => "tags",
        }
    }
}

async fn insert(db: &DatabaseConnection, workspace: Uuid, row: Row) -> Result<(), DbErr> {
    let (columns, values): (Vec<&str>, Vec<Expr>) = match row {
        Row::Category { slug, color, order } => (
            vec!["slug", "color", "display_order"],
            vec![slug.into(), color.into(), order.into()],
        ),
        Row::Tag {
            workspace: scoped,
            slug,
            is_system,
        } => (
            vec!["workspace_id", "slug", "is_system"],
            vec![
                scoped.then_some(workspace).into(),
                slug.into(),
                is_system.into(),
            ],
        ),
    };
    db.execute(
        Query::insert()
            .into_table(Alias::new(row.table()))
            .columns(columns.into_iter().map(Alias::new))
            .values_panic(values),
    )
    .await
    .map(|_| ())
}

/// Before the migration a category needs its label.
async fn insert_labelled_category(db: &DatabaseConnection, slug: &str, color: &str) {
    db.execute(
        Query::insert()
            .into_table(Alias::new("categories"))
            .columns([
                Alias::new("slug"),
                Alias::new("label"),
                Alias::new("color"),
                Alias::new("display_order"),
            ])
            .values_panic([slug.into(), "Web".into(), color.into(), 10.into()]),
    )
    .await
    .expect("a category inserts on the old schema");
}

async fn has_label(db: &DatabaseConnection) -> bool {
    SchemaManager::new(db)
        .has_column("categories", "label")
        .await
        .expect("the catalog must be readable")
}

async fn label_of(db: &DatabaseConnection, slug: &str) -> Option<String> {
    db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT label FROM categories WHERE slug = $1",
        [slug.into()],
    ))
    .await
    .expect("the lookup must succeed")
    .map(|row| row.try_get("", "label").expect("label is text"))
}

async fn color_of(db: &DatabaseConnection, slug: &str) -> Option<String> {
    db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT color FROM categories WHERE slug = $1",
        [slug.into()],
    ))
    .await
    .expect("the lookup must succeed")
    .map(|row| row.try_get("", "color").expect("color is text"))
}

/// Every check of both tables, in name order.
async fn present_checks(db: &DatabaseConnection) -> Vec<String> {
    let mut names = check_names(db, "categories").await;
    names.extend(check_names(db, "tags").await);
    names
}

const CHECKS: [&str; 5] = [
    "ck_categories_color",
    "ck_categories_display_order",
    "ck_categories_slug",
    "ck_tags_slug",
    "ck_tags_system_scope",
];

const ACCEPTED: [Row; 7] = [
    Row::Category {
        slug: "reverse-eng",
        color: "ember",
        order: 0,
    },
    Row::Category {
        // 32 characters: the ceiling, not past it.
        slug: "abcdefghijklmnopqrstuvwxyz012345",
        color: "amber",
        order: 60,
    },
    Row::Category {
        slug: "x9",
        color: "teal",
        order: 1,
    },
    Row::Tag {
        workspace: true,
        slug: "heap-2",
        is_system: false,
    },
    Row::Tag {
        workspace: true,
        // A tag may start with a digit, a category may not.
        slug: "0day",
        is_system: false,
    },
    Row::Tag {
        workspace: false,
        slug: "osint",
        is_system: true,
    },
    Row::Tag {
        workspace: true,
        slug: "abcdefghijklmnopqrstuvwxyz012345",
        is_system: false,
    },
];

/// Each row breaks exactly one check, so that dropping that check alone
/// lets it in.
const REFUSED: [(&str, Row); 13] = [
    (
        // Uppercase: proves the regex runs on `slug::text`. On the citext
        // value itself it would match.
        "ck_categories_slug",
        Row::Category {
            slug: "Crypto",
            color: "violet",
            order: 1,
        },
    ),
    (
        "ck_categories_slug",
        Row::Category {
            slug: "9web",
            color: "violet",
            order: 1,
        },
    ),
    (
        "ck_categories_slug",
        Row::Category {
            slug: "bad--slug",
            color: "violet",
            order: 1,
        },
    ),
    (
        "ck_categories_slug",
        Row::Category {
            slug: "abcdefghijklmnopqrstuvwxyz0123456",
            color: "violet",
            order: 1,
        },
    ),
    (
        "ck_categories_color",
        Row::Category {
            slug: "pwnx",
            color: "red",
            order: 1,
        },
    ),
    (
        "ck_categories_display_order",
        Row::Category {
            slug: "miscx",
            color: "ember",
            order: -1,
        },
    ),
    (
        "ck_tags_system_scope",
        Row::Tag {
            workspace: true,
            slug: "heapx",
            is_system: true,
        },
    ),
    (
        "ck_tags_system_scope",
        Row::Tag {
            workspace: false,
            slug: "ropx",
            is_system: false,
        },
    ),
    (
        "ck_tags_slug",
        Row::Tag {
            workspace: true,
            slug: "Heap",
            is_system: false,
        },
    ),
    (
        "ck_tags_slug",
        Row::Tag {
            workspace: true,
            slug: "-lead",
            is_system: false,
        },
    ),
    (
        "ck_tags_slug",
        Row::Tag {
            workspace: true,
            slug: "trail-",
            is_system: false,
        },
    ),
    (
        "ck_tags_slug",
        Row::Tag {
            workspace: true,
            slug: "two words",
            is_system: false,
        },
    ),
    (
        "ck_tags_slug",
        Row::Tag {
            workspace: true,
            slug: "abcdefghijklmnopqrstuvwxyz0123456",
            is_system: false,
        },
    ),
];

/// An existing category keeps its slug and colour and loses its label; each
/// check admits what it should and refuses what it should, by name; `down()`
/// drops the checks and puts the label back from the slug; `up()` applies
/// again; and with each check dropped in turn, the rows it refused go in.
#[tokio::test]
async fn the_migration_constrains_the_taxonomy_and_rolls_back() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, Some(position_of(MIGRATION)))
            .await
            .expect("the earlier migrations must apply");
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        insert_labelled_category(&db, "web", "blue").await;
        assert!(has_label(&db).await);
        assert!(present_checks(&db).await.is_empty(), "no check yet");

        // Exactly one step: the migration under test.
        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply");

        assert!(!has_label(&db).await, "up() drops the label");
        assert_eq!(present_checks(&db).await, CHECKS);
        assert_eq!(
            color_of(&db, "web").await.as_deref(),
            Some("blue"),
            "an existing category keeps its colour"
        );

        for row in ACCEPTED {
            insert(&db, workspace, row)
                .await
                .unwrap_or_else(|error| panic!("{row:?} must be admitted: {error}"));
        }
        for (check, row) in REFUSED {
            assert_refused_by(
                insert(&db, workspace, row).await,
                check,
                &format!("{row:?}"),
            );
        }

        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll the migration back");
        assert!(
            present_checks(&db).await.is_empty(),
            "down() drops the checks"
        );
        assert_eq!(
            label_of(&db, "web").await.as_deref(),
            Some("web"),
            "down() fills the label back from the slug"
        );
        assert_eq!(
            label_of(&db, "reverse-eng").await.as_deref(),
            Some("reverse-eng")
        );
        let unlabelled = insert(
            &db,
            workspace,
            Row::Category {
                slug: "nolabel",
                color: "ember",
                order: 1,
            },
        )
        .await;
        assert!(unlabelled.is_err(), "down() makes the label NOT NULL again");

        // Every row left by down() is valid, so up() applies again.
        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        assert_eq!(present_checks(&db).await, CHECKS);

        // Ablation: each check dropped alone lets in the rows it refused.
        for check in CHECKS {
            let table = if check.starts_with("ck_categories") {
                "categories"
            } else {
                "tags"
            };
            drop_check(&db, table, check).await;
            for (_, row) in REFUSED.iter().filter(|(by, _)| *by == check) {
                insert(&db, workspace, *row).await.unwrap_or_else(|error| {
                    panic!("without {check}, {row:?} must be admitted: {error}")
                });
            }
        }

        db.close().await.ok();
    })
    .await;
}

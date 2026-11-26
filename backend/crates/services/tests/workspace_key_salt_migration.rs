//! The migration that adds `workspaces.key_salt`: a salt of its own for
//! every existing workspace and every new one, the length check, a `down()`
//! that refuses while a flag is encrypted, and the ablation of the check.
//!
//! Works in a throwaway database migrated up to the migration before this
//! one, so workspaces can exist before the column does. CI provisions the
//! instance and sets `DATABASE_URL`; locally the dev compose exposes one.

use migration::{MigratorTrait, SchemaManager};
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr};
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

const MIGRATION: &str = "m20261124_093000_workspace_key_salt";
const CHECK: &str = "ck_workspaces_key_salt";

async fn has_salt(db: &DatabaseConnection) -> bool {
    SchemaManager::new(db)
        .has_column("workspaces", "key_salt")
        .await
        .expect("the catalog must be readable")
}

async fn salt_of(db: &DatabaseConnection, workspace: Uuid) -> Vec<u8> {
    db.query_one(
        Query::select()
            .column(Alias::new("key_salt"))
            .from(Alias::new("workspaces"))
            .and_where(Expr::col(Alias::new("id")).eq(workspace)),
    )
    .await
    .expect("the lookup must succeed")
    .expect("the workspace must exist")
    .try_get_by_index(0)
    .expect("key_salt is bytea")
}

async fn set_salt(db: &DatabaseConnection, workspace: Uuid, salt: Vec<u8>) -> Result<(), DbErr> {
    db.execute(
        Query::update()
            .table(Alias::new("workspaces"))
            .value(Alias::new("key_salt"), salt)
            .and_where(Expr::col(Alias::new("id")).eq(workspace)),
    )
    .await
    .map(|_| ())
}

async fn set_flag(db: &DatabaseConnection, challenge: Uuid, flag: Option<Vec<u8>>) {
    db.execute(
        Query::update()
            .table(Alias::new("challenges"))
            .value(Alias::new("flag_encrypted"), flag)
            .and_where(Expr::col(Alias::new("id")).eq(challenge)),
    )
    .await
    .expect("the flag must be writable");
}

/// Existing workspaces each get a distinct 32-byte salt, a new one gets its
/// own, the check refuses any other length by name; `down()` refuses while a
/// flag is encrypted and drops the column once none is; `up()` applies again
/// and draws new salts, which is why `down()` refuses; and without the check
/// a short salt goes in.
#[tokio::test]
async fn the_migration_salts_every_workspace_and_rolls_back() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, Some(position_of(MIGRATION)))
            .await
            .expect("the earlier migrations must apply");
        let owner = insert_user(&db).await;
        let first = insert_workspace(&db, owner).await;
        let second = insert_workspace(&db, owner).await;
        assert!(!has_salt(&db).await, "no salt yet");

        // Exactly one step: the migration under test.
        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply");
        assert!(has_salt(&db).await);
        assert!(
            check_names(&db, "workspaces")
                .await
                .contains(&CHECK.to_owned())
        );

        let (a, b) = (salt_of(&db, first).await, salt_of(&db, second).await);
        assert_eq!(
            (a.len(), b.len()),
            (32, 32),
            "existing workspaces get 32 bytes"
        );
        assert_ne!(a, b, "each existing workspace gets a salt of its own");
        let third = insert_workspace(&db, owner).await;
        let c = salt_of(&db, third).await;
        assert_eq!(
            c.len(),
            32,
            "a new workspace gets its salt from the default"
        );
        assert!(c != a && c != b, "and a salt of its own");

        for length in [0, 16, 31, 33, 64] {
            assert_refused_by(
                set_salt(&db, third, vec![7; length]).await,
                CHECK,
                &format!("a salt of {length} bytes"),
            );
        }
        set_salt(&db, third, vec![7; 32])
            .await
            .expect("the check bounds the length, not who writes");

        // An encrypted flag blocks the rollback.
        db.execute(
            Query::insert()
                .into_table(Alias::new("categories"))
                .columns(["slug", "color", "display_order"].map(Alias::new))
                .values_panic(["pwn".into(), "ember".into(), 10.into()]),
        )
        .await
        .expect("the fixture category must insert");
        let challenge = Uuid::now_v7();
        db.execute(
            Query::insert()
                .into_table(Alias::new("challenges"))
                .columns(["id", "workspace_id", "slug", "name", "category"].map(Alias::new))
                .values_panic([
                    challenge.into(),
                    first.into(),
                    "baby-rop".into(),
                    "Baby ROP".into(),
                    "pwn".into(),
                ]),
        )
        .await
        .expect("the fixture challenge must insert");
        set_flag(&db, challenge, Some(vec![1, 2, 3])).await;

        let kept = migration::Migrator::down(&db, Some(1))
            .await
            .expect_err("down() must refuse while a flag is encrypted");
        assert!(
            kept.to_string()
                .contains("1 challenge(s) hold an encrypted flag"),
            "the refusal must say why, got {kept}"
        );
        assert!(has_salt(&db).await, "the refused rollback keeps the salts");
        assert_eq!(salt_of(&db, first).await, a, "and leaves them as they were");

        set_flag(&db, challenge, None).await;
        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll back once no flag is encrypted");
        assert!(!has_salt(&db).await, "down() drops the column");
        assert!(
            !check_names(&db, "workspaces")
                .await
                .contains(&CHECK.to_owned()),
            "and its check"
        );

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        let redrawn = salt_of(&db, first).await;
        assert_eq!(redrawn.len(), 32);
        assert_ne!(
            redrawn, a,
            "up() after down() draws a new salt: what down() refuses to throw away"
        );

        // Ablation: without the check, a short salt goes in.
        drop_check(&db, "workspaces", CHECK).await;
        set_salt(&db, first, vec![7; 16])
            .await
            .expect("without the check, a 16-byte salt is admitted");

        db.close().await.ok();
    })
    .await;
}

//! The migration that makes an address unique once verified, and its
//! `down()`, which has to choose between the accounts that share one.
//!
//! Works in a throwaway database. CI provisions the instance and sets
//! `DATABASE_URL`; locally the dev compose exposes one.

use domain::entities::{user_emails, users};
use migration::MigratorTrait;
use sea_orm::sea_query::{Alias, Expr, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, ExprTrait};
use uuid::Uuid;

#[path = "common/fixtures.rs"]
#[allow(dead_code)]
mod fixtures;
#[path = "common/migrations.rs"]
mod migrations;
#[path = "common/scratch.rs"]
mod scratch;

use fixtures::insert_user;
use migrations::position_of;
use scratch::in_scratch_database;

const MIGRATION: &str = "m20261229_090000_verified_address_unique";

async fn add_address(
    db: &DatabaseConnection,
    user: Uuid,
    address: &str,
    verified: bool,
) -> Result<(), DbErr> {
    let verified_at = if verified {
        Expr::current_timestamp()
    } else {
        Expr::cust("NULL")
    };
    db.execute(
        Query::insert()
            .into_table(Alias::new("user_emails"))
            .columns(["id", "user_id", "email", "is_primary", "verified_at"].map(Alias::new))
            .values_panic([
                Uuid::now_v7().into(),
                user.into(),
                Expr::cust_with_values("$1::citext", [address]),
                true.into(),
                verified_at,
            ]),
    )
    .await
    .map(|_| ())
}

/// An account holding `address`.
async fn holder(db: &DatabaseConnection, address: &str, verified: bool) -> Uuid {
    let user = insert_user(db).await;
    add_address(db, user, address, verified)
        .await
        .expect("the address must insert");
    user
}

async fn make_admin(db: &DatabaseConnection, user: Uuid) {
    db.execute(
        Query::update()
            .table(Alias::new("users"))
            .value(Alias::new("is_instance_admin"), true)
            .and_where(Expr::col(Alias::new("id")).eq(user)),
    )
    .await
    .expect("the account must update");
}

/// The operator's acceptance, which only the setup records.
async fn make_setup_account(db: &DatabaseConnection, user: Uuid) {
    db.execute(
        Query::insert()
            .into_table(Alias::new("legal_acceptances"))
            .columns(["user_id", "document", "version", "method"].map(Alias::new))
            .values_panic([user.into(), "terms".into(), "1.0".into(), "operator".into()]),
    )
    .await
    .expect("the acceptance must insert");
}

async fn exists(db: &DatabaseConnection, user: Uuid) -> bool {
    users::Entity::find_by_id(user)
        .one(db)
        .await
        .expect("the lookup must succeed")
        .is_some()
}

fn refused_by(outcome: Result<(), DbErr>, constraint: &str) {
    let error = outcome.expect_err("the row must be refused").to_string();
    assert!(
        error.contains(constraint),
        "must be refused by {constraint}, got {error}"
    );
}

async fn migrated(db: &DatabaseConnection) {
    migration::Migrator::up(db, Some(position_of(MIGRATION) + 1))
        .await
        .expect("the migrations must apply");
}

#[tokio::test]
async fn an_address_is_unique_once_verified() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, Some(position_of(MIGRATION)))
            .await
            .expect("the migrations before this one must apply");
        holder(&db, "one@example.test", false).await;
        let second = insert_user(&db).await;
        refused_by(
            add_address(&db, second, "one@example.test", false).await,
            "user_emails_email_key",
        );

        migration::Migrator::up(&db, Some(1)).await.expect("up");
        add_address(&db, second, "one@example.test", false)
            .await
            .expect("two accounts can wait on an address");
        holder(&db, "one@example.test", true).await;
        let third = insert_user(&db).await;
        // CITEXT: another case is the same address.
        refused_by(
            add_address(&db, third, "ONE@example.test", true).await,
            "idx_unique_verified_email",
        );
    })
    .await;
}

/// `down()` deletes only accounts the cleanup of unverified accounts would
/// delete, and only those whose address someone else keeps.
#[tokio::test]
async fn rolling_back_keeps_the_best_claim_to_each_address() {
    in_scratch_database(|db| async move {
        migrated(&db).await;
        let rival_of_verified = holder(&db, "verified@example.test", false).await;
        let verified = holder(&db, "Verified@example.test", true).await;
        let older = holder(&db, "pending@example.test", false).await;
        let newer = holder(&db, "pending@example.test", false).await;
        let rival_of_admin = holder(&db, "admin@example.test", false).await;
        let admin = holder(&db, "admin@example.test", false).await;
        make_admin(&db, admin).await;
        let rival_of_setup = holder(&db, "setup@example.test", false).await;
        let setup = holder(&db, "setup@example.test", false).await;
        make_setup_account(&db, setup).await;
        let alone = holder(&db, "alone@example.test", false).await;

        migration::Migrator::down(&db, Some(1)).await.expect("down");

        for (kept, who) in [
            (verified, "the verified holder"),
            (older, "the first of two pending"),
            (admin, "an administrator"),
            (setup, "the account of the setup"),
            (alone, "a pending account that shares nothing"),
        ] {
            assert!(exists(&db, kept).await, "{who} is kept");
        }
        for gone in [rival_of_verified, newer, rival_of_admin, rival_of_setup] {
            assert!(!exists(&db, gone).await, "the rivals are gone");
        }
        let late = insert_user(&db).await;
        refused_by(
            add_address(&db, late, "alone@example.test", false).await,
            "user_emails_email_key",
        );

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("up again");
        add_address(&db, late, "alone@example.test", false)
            .await
            .expect("an address can be shared again");
    })
    .await;
}

/// Two accounts it may not delete on one address: it says so without naming
/// the address, and nothing has changed.
#[tokio::test]
async fn rolling_back_refuses_rather_than_delete_an_account_that_counts() {
    in_scratch_database(|db| async move {
        migrated(&db).await;
        holder(&db, "shared@example.test", true).await;
        let admin = holder(&db, "shared@example.test", false).await;
        make_admin(&db, admin).await;
        let pending = holder(&db, "shared@example.test", false).await;

        let error = migration::Migrator::down(&db, Some(1))
            .await
            .expect_err("the rollback must refuse")
            .to_string();

        assert!(
            error.contains("1 address(es) are held by several accounts"),
            "{error}"
        );
        assert!(!error.contains("shared@example.test"), "{error}");
        assert!(exists(&db, pending).await, "nothing was deleted");
        assert_eq!(
            user_emails::Entity::find()
                .all(&db)
                .await
                .expect("the lookup must succeed")
                .len(),
            3
        );
        let applied = migration::Migrator::get_applied_migrations(&db)
            .await
            .expect("the history reads");
        assert!(applied.iter().any(|m| m.name() == MIGRATION));
    })
    .await;
}

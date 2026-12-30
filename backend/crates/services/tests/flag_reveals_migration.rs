//! The migration that creates `flag_reveals` and bounds
//! `challenges.flag_encrypted`: what each check admits and refuses, what a
//! trace keeps when the challenge, the account or the workspace goes, `down()`
//! and back up, and the ablation of each check.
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

const MIGRATION: &str = "m20270102_090000_flag_reveals";
const LENGTH: &str = "ck_challenges_flag_length";
const SOLVED: &str = "ck_challenges_flag_solved";
const ORPHAN: &str = "ck_flag_reveals_no_orphan_ip";

async fn migrate_to_the_one_before(db: &DatabaseConnection) {
    migration::Migrator::up(db, Some(position_of(MIGRATION)))
        .await
        .expect("the earlier migrations must apply");
}

/// Exactly one step: the migration under test.
async fn apply(db: &DatabaseConnection) {
    migration::Migrator::up(db, Some(1))
        .await
        .expect("the migration must apply");
}

/// A challenge of `workspace`, solved or not.
async fn insert_challenge(db: &DatabaseConnection, workspace: Uuid, solved: bool) -> Uuid {
    let id = Uuid::now_v7();
    db.execute_unprepared(
        "INSERT INTO categories (slug, color, display_order) VALUES ('pwn', 'rose', 20) \
         ON CONFLICT DO NOTHING",
    )
    .await
    .expect("the category inserts");
    let solved_at = solved.then(chrono::Utc::now);
    db.execute(
        Query::insert()
            .into_table(Alias::new("challenges"))
            .columns(
                [
                    "id",
                    "workspace_id",
                    "slug",
                    "name",
                    "category",
                    "status",
                    "solved_at",
                ]
                .map(Alias::new),
            )
            .values_panic([
                id.into(),
                workspace.into(),
                format!("c{}", id.simple()).into(),
                "Baby ROP".into(),
                "pwn".into(),
                if solved { "solved" } else { "todo" }.into(),
                solved_at.into(),
            ]),
    )
    .await
    .expect("the challenge inserts");
    id
}

async fn set_flag(
    db: &DatabaseConnection,
    challenge: Uuid,
    blob: Option<Vec<u8>>,
) -> Result<(), DbErr> {
    db.execute(
        Query::update()
            .table(Alias::new("challenges"))
            .value(Alias::new("flag_encrypted"), blob)
            .and_where(Expr::col(Alias::new("id")).eq(challenge)),
    )
    .await
    .map(drop)
}

/// The solve taken back without a word on the flag, as code that forgot it
/// would.
async fn unsolve(db: &DatabaseConnection, challenge: Uuid) -> Result<(), DbErr> {
    db.execute(
        Query::update()
            .table(Alias::new("challenges"))
            .value(Alias::new("status"), "in_progress")
            .value(
                Alias::new("solved_at"),
                Option::<chrono::DateTime<chrono::Utc>>::None,
            )
            .and_where(Expr::col(Alias::new("id")).eq(challenge)),
    )
    .await
    .map(drop)
}

async fn insert_reveal(
    db: &DatabaseConnection,
    workspace: Uuid,
    challenge: Uuid,
    user: Option<Uuid>,
    ip: Option<&str>,
) -> Result<(), DbErr> {
    db.execute(
        Query::insert()
            .into_table(Alias::new("flag_reveals"))
            .columns(["workspace_id", "challenge_id", "user_id", "ip_address"].map(Alias::new))
            .values_panic([
                workspace.into(),
                challenge.into(),
                user.into(),
                Expr::val(ip).cast_as(Alias::new("inet")),
            ]),
    )
    .await
    .map(drop)
}

/// Every trace left: whose, and from where.
async fn reveals(db: &DatabaseConnection) -> Vec<(Option<Uuid>, Option<String>)> {
    db.query_all_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT user_id, host(ip_address) FROM flag_reveals ORDER BY id",
    ))
    .await
    .expect("the traces read")
    .into_iter()
    .map(|row| {
        (
            row.try_get_by_index(0).expect("a nullable id"),
            row.try_get_by_index(1).expect("a nullable address"),
        )
    })
    .collect()
}

async fn delete(db: &DatabaseConnection, table: &str, id: Uuid) -> Result<(), DbErr> {
    db.execute(
        Query::delete()
            .from_table(Alias::new(table))
            .and_where(Expr::col(Alias::new("id")).eq(id)),
    )
    .await
    .map(drop)
}

async fn has_table(db: &DatabaseConnection) -> bool {
    migration::SchemaManager::new(db)
        .has_table("flag_reveals")
        .await
        .expect("the catalog reads")
}

async fn index_names(db: &DatabaseConnection) -> Vec<String> {
    db.query_all_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'flag_reveals' \
         ORDER BY indexname",
    ))
    .await
    .expect("the catalog reads")
    .into_iter()
    .map(|row| row.try_get_by_index(0).expect("a name"))
    .collect()
}

/// A flag is 30 to 2077 bytes and belongs to a solved challenge; each check
/// refuses by its own name, and without it the value goes in.
#[tokio::test]
async fn a_stored_flag_is_bounded_and_needs_a_solve() {
    in_scratch_database(|db| async move {
        migrate_to_the_one_before(&db).await;
        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        let solved = insert_challenge(&db, workspace, true).await;
        let open = insert_challenge(&db, workspace, false).await;
        // What was already there passes the new checks.
        apply(&db).await;
        let checks = check_names(&db, "challenges").await;
        for check in [LENGTH, SOLVED] {
            assert!(checks.contains(&check.to_owned()), "{check}: {checks:?}");
        }

        for length in [0, 1, 29, 2078] {
            assert_refused_by(
                set_flag(&db, solved, Some(vec![7; length])).await,
                LENGTH,
                &format!("a flag of {length} bytes"),
            );
        }
        for length in [30, 2077] {
            set_flag(&db, solved, Some(vec![7; length]))
                .await
                .unwrap_or_else(|error| panic!("{length} bytes are admitted: {error}"));
        }

        assert_refused_by(
            set_flag(&db, open, Some(vec![7; 30])).await,
            SOLVED,
            "a flag on a challenge nobody solved",
        );
        assert_refused_by(
            unsolve(&db, solved).await,
            SOLVED,
            "a solve taken back that leaves the flag",
        );
        set_flag(&db, solved, None).await.expect("a flag clears");
        unsolve(&db, solved)
            .await
            .expect("without a flag, the solve is taken back");

        drop_check(&db, "challenges", SOLVED).await;
        set_flag(&db, open, Some(vec![7; 30]))
            .await
            .expect("without its check, a flag needs no solve");
        drop_check(&db, "challenges", LENGTH).await;
        set_flag(&db, open, Some(vec![7; 1]))
            .await
            .expect("without its check, a flag has any length");
        db.close().await.ok();
    })
    .await;
}

/// The trace outlives the challenge and the account, without its name or its
/// address for the latter, and goes with the workspace.
#[tokio::test]
async fn a_trace_outlives_the_challenge_and_the_account() {
    in_scratch_database(|db| async move {
        migrate_to_the_one_before(&db).await;
        apply(&db).await;
        let (owner, reader) = (insert_user(&db).await, insert_user(&db).await);
        let workspace = insert_workspace(&db, owner).await;
        let challenge = insert_challenge(&db, workspace, true).await;
        insert_reveal(&db, workspace, challenge, Some(reader), Some("203.0.113.7"))
            .await
            .expect("a trace with an address inserts");
        insert_reveal(&db, workspace, challenge, Some(reader), None)
            .await
            .expect("a trace without one inserts too");
        assert_refused_by(
            insert_reveal(&db, workspace, challenge, None, Some("203.0.113.7")).await,
            ORPHAN,
            "an address without an account",
        );

        delete(&db, "challenges", challenge)
            .await
            .expect("the challenge goes");
        assert_eq!(
            reveals(&db).await,
            [
                (Some(reader), Some("203.0.113.7".to_owned())),
                (Some(reader), None)
            ],
            "the traces stay"
        );

        assert_refused_by(
            delete(&db, "users", reader).await,
            ORPHAN,
            "a deletion that forgets the address",
        );
        db.execute(
            Query::update()
                .table(Alias::new("flag_reveals"))
                .value(
                    Alias::new("ip_address"),
                    Expr::val(Option::<String>::None).cast_as(Alias::new("inet")),
                )
                .and_where(Expr::col(Alias::new("user_id")).eq(reader)),
        )
        .await
        .expect("the address is erased");
        delete(&db, "users", reader)
            .await
            .expect("then the account goes");
        assert_eq!(reveals(&db).await, [(None, None), (None, None)]);

        delete(&db, "workspaces", workspace)
            .await
            .expect("the workspace goes");
        assert!(reveals(&db).await.is_empty(), "and its traces with it");

        // Ablation: without the check, the address is left on its own.
        let reader = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        insert_reveal(
            &db,
            workspace,
            Uuid::now_v7(),
            Some(reader),
            Some("203.0.113.7"),
        )
        .await
        .expect("a trace inserts");
        drop_check(&db, "flag_reveals", ORPHAN).await;
        delete(&db, "users", reader)
            .await
            .expect("nothing stops it any more");
        assert_eq!(
            reveals(&db).await,
            [(None, Some("203.0.113.7".to_owned()))],
            "what the check prevents"
        );
        db.close().await.ok();
    })
    .await;
}

/// `down()` drops the table and the two checks, keeps the flags, and the
/// migration applies again over them.
#[tokio::test]
async fn the_migration_rolls_back_and_applies_again() {
    in_scratch_database(|db| async move {
        migrate_to_the_one_before(&db).await;
        assert!(!has_table(&db).await);
        let before = check_names(&db, "challenges").await;
        apply(&db).await;
        let after = check_names(&db, "challenges").await;
        let indexes = index_names(&db).await;
        assert_eq!(
            indexes,
            [
                "flag_reveals_pkey",
                "idx_flag_reveals_challenge_created_at",
                "idx_flag_reveals_created_at",
                "idx_flag_reveals_user_id",
                "idx_flag_reveals_workspace_created_at",
            ]
        );

        let owner = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        let challenge = insert_challenge(&db, workspace, true).await;
        set_flag(&db, challenge, Some(vec![7; 40]))
            .await
            .expect("a flag is stored");

        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll back");
        assert!(!has_table(&db).await);
        assert_eq!(check_names(&db, "challenges").await, before);

        apply(&db).await;
        assert!(has_table(&db).await);
        assert_eq!(check_names(&db, "challenges").await, after);
        assert_eq!(index_names(&db).await, indexes);
        let kept = db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT octet_length(flag_encrypted) FROM challenges",
            ))
            .await
            .expect("the flag reads")
            .expect("one challenge")
            .try_get_by_index::<Option<i32>>(0)
            .expect("a length");
        assert_eq!(kept, Some(40), "the flag went through both");
        db.close().await.ok();
    })
    .await;
}

//! The migration that adds `team_departures` and
//! `departed_workspace_restrictions`: what the two tables refuse, the indexes
//! the cascades read, and `down()`.
//!
//! Works in a throwaway database. CI provisions the instance and sets
//! `DATABASE_URL`; locally the dev compose exposes one.

use domain::entities::{departed_workspace_restrictions, team_departures, teams, workspaces};
use migration::MigratorTrait;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait, Set,
    Statement,
};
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

const MIGRATION: &str = "m20261228_090000_team_departures";

async fn tables(db: &DatabaseConnection) -> i64 {
    db.query_one_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT count(*) AS n FROM information_schema.tables \
         WHERE table_name IN ('team_departures', 'departed_workspace_restrictions')",
    ))
    .await
    .expect("the catalog query must succeed")
    .expect("a count is one row")
    .try_get("", "n")
    .expect("n is a bigint")
}

/// The columns of an index, in order.
async fn index_columns(db: &DatabaseConnection, index: &str) -> String {
    db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_get_indexdef($1::regclass) AS def",
        [index.into()],
    ))
    .await
    .expect("the index must exist")
    .expect("one row")
    .try_get("", "def")
    .expect("def is text")
}

async fn insert_team(db: &DatabaseConnection) -> Uuid {
    let id = Uuid::now_v7();
    teams::ActiveModel {
        id: Set(id),
        slug: Set(format!("dep-{}", id.simple())),
        name: Set("Departures".to_owned()),
        color: Set("ember".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert")
    .id
}

async fn depart(db: &DatabaseConnection, team: Uuid, user: Uuid) -> Result<(), DbErr> {
    team_departures::Entity::insert(team_departures::ActiveModel {
        team_id: Set(team),
        user_id: Set(user),
        ..Default::default()
    })
    .exec_without_returning(db)
    .await
    .map(|_| ())
}

async fn restrict(
    db: &DatabaseConnection,
    workspace: Uuid,
    user: Uuid,
    team: Option<Uuid>,
    role: &str,
) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO departed_workspace_restrictions (workspace_id, user_id, team_id, role) \
         VALUES ($1, $2, $3, $4)",
        [workspace.into(), user.into(), team.into(), role.into()],
    ))
    .await
    .map(|_| ())
}

fn assert_refused(outcome: Result<(), DbErr>, by: &str) {
    let error = outcome.expect_err("the row must be refused").to_string();
    assert!(error.contains(by), "must be refused by {by}, got {error}");
}

#[tokio::test]
async fn the_tables_come_go_and_come_back() {
    in_scratch_database(|db| async move {
        let before = position_of(MIGRATION);
        migration::Migrator::up(&db, Some(before))
            .await
            .expect("the migrations before this one must apply");
        assert_eq!(tables(&db).await, 0);

        for _ in 0..2 {
            migration::Migrator::up(&db, Some(1)).await.expect("up");
            assert_eq!(tables(&db).await, 2);
            migration::Migrator::down(&db, Some(1)).await.expect("down");
            assert_eq!(tables(&db).await, 0);
        }
    })
    .await;
}

/// A restriction belongs to a departure of the same person from the same
/// team, holds a known role, and goes with the departure or the workspace.
#[tokio::test]
async fn a_restriction_belongs_to_a_departure() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        let (team, other_team) = (insert_team(&db).await, insert_team(&db).await);
        let user = insert_user(&db).await;
        let workspace = insert_workspace(&db, user).await;
        let count = async || {
            departed_workspace_restrictions::Entity::find()
                .all(&db)
                .await
                .expect("the lookup must succeed")
                .len()
        };

        let departure = "fk_departed_workspace_restrictions_departure";
        assert_refused(
            restrict(&db, workspace, user, Some(team), "viewer").await,
            departure,
        );
        depart(&db, team, user).await.expect("a departure");
        assert_refused(
            restrict(&db, workspace, user, Some(other_team), "viewer").await,
            departure,
        );
        // A NULL team would switch the composite key off.
        assert_refused(
            restrict(&db, workspace, user, None, "viewer").await,
            "team_id",
        );
        for role in ["captain", "owner", ""] {
            assert_refused(
                restrict(&db, workspace, user, Some(team), role).await,
                "ck_departed_workspace_restrictions_role",
            );
        }

        restrict(&db, workspace, user, Some(team), "excluded")
            .await
            .expect("a restriction of that departure");
        team_departures::Entity::delete_by_id((team, user))
            .exec(&db)
            .await
            .expect("the departure must go");
        assert_eq!(count().await, 0);

        depart(&db, team, user).await.expect("a departure");
        restrict(&db, workspace, user, Some(team), "member")
            .await
            .expect("a restriction of that departure");
        workspaces::Entity::delete_by_id(workspace)
            .exec(&db)
            .await
            .expect("the workspace must go");
        assert_eq!(count().await, 0);
    })
    .await;
}

#[tokio::test]
async fn the_cascades_have_their_indexes() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");

        assert!(
            index_columns(&db, "idx_team_departures_user_id")
                .await
                .ends_with("(user_id)")
        );
        assert!(
            index_columns(&db, "idx_departed_workspace_restrictions_departure")
                .await
                .ends_with("(team_id, user_id)")
        );
    })
    .await;
}

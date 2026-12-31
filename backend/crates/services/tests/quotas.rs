//! The quotas of `services::quotas`, counted under a lock: creations sent
//! together never share the last place.
//!
//! Runs against the shared test database; every row is the test's own. The
//! services come from `test_env`.

use domain::dto::team::CreateTeamRequest;
use domain::entities::{teams, users};
use domain::types::AccentColor;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    Set, TransactionTrait,
};
use services::quotas::MAX_TEAMS_PER_USER;
use services::team_service::{self, TeamError};
use tokio::task::JoinSet;
use uuid::Uuid;

#[path = "common/shared.rs"]
mod shared;

use shared::connect;

/// Requests sent at once in each race, for `LEFT` places. Fewer than the 10
/// connections of a pool.
const TOGETHER: usize = 8;
const LEFT: u64 = 2;

async fn insert_user(db: &DatabaseConnection) -> Uuid {
    let id = Uuid::now_v7();
    users::ActiveModel {
        id: Set(id),
        username: Set(format!("quota-{}", id.simple())),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert");
    id
}

/// `create` run `TOGETHER` times at once.
///
/// The connections are opened first, all of them: opening one takes longer
/// than a creation, which would then run alone, lock or no lock.
async fn together<T, F>(db: &DatabaseConnection, create: impl Fn() -> F) -> Vec<T>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let mut open = Vec::new();
    for _ in 0..TOGETHER {
        open.push(db.begin().await.expect("a connection for each"));
    }
    drop(open);

    let mut running = JoinSet::new();
    for _ in 0..TOGETHER {
        running.spawn(create());
    }
    running.join_all().await
}

fn team() -> CreateTeamRequest {
    CreateTeamRequest {
        name: "Race".to_owned(),
        color: AccentColor::Ember,
    }
}

async fn insert_teams(db: &DatabaseConnection, creator: Uuid, count: u64) {
    teams::Entity::insert_many((0..count).map(|_| {
        let id = Uuid::now_v7();
        teams::ActiveModel {
            id: Set(id),
            slug: Set(format!("t{}", id.simple())),
            name: Set("Fixture".to_owned()),
            color: Set("ember".to_owned()),
            created_by: Set(Some(creator)),
            ..Default::default()
        }
    }))
    .exec(db)
    .await
    .expect("the fixture teams must insert");
}

#[tokio::test]
async fn teams_created_together_stop_at_the_quota() {
    let db = connect().await;
    let creator = insert_user(&db).await;
    insert_teams(&db, creator, MAX_TEAMS_PER_USER - LEFT).await;

    let results = together(&db, || {
        let db = db.clone();
        async move { team_service::create_team(&db, creator, team()).await }
    })
    .await;

    let refused = results
        .iter()
        .filter(|r| matches!(r, Err(TeamError::TeamQuotaReached)))
        .count();
    assert_eq!(refused, TOGETHER - LEFT as usize, "{results:?}");
    let count = teams::Entity::find()
        .filter(teams::Column::CreatedBy.eq(creator))
        .count(&db)
        .await
        .expect("countable");
    assert_eq!(count, MAX_TEAMS_PER_USER);

    // One account's quota is no one else's.
    let other = insert_user(&db).await;
    team_service::create_team(&db, other, team())
        .await
        .expect("a quota of their own");
}

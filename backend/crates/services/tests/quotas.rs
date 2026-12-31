//! The quotas of `services::quotas`, counted under a lock: creations sent
//! together never share the last place.
//!
//! Runs against the shared test database; every row is the test's own. The
//! services come from `test_env`.

use domain::dto::challenge::CreateChallengeInput;
use domain::dto::team::CreateTeamRequest;
use domain::dto::workspace::{CreateWorkspaceInput, WorkspaceMode, WorkspaceType};
use domain::entities::{categories, challenges, team_members, teams, users, workspaces};
use domain::types::AccentColor;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    Set, TransactionTrait,
};
use services::challenge_service::{self, ChallengeError};
use services::quotas::{
    MAX_CHALLENGES_PER_WORKSPACE, MAX_SOLO_WORKSPACES_PER_USER, MAX_TEAMS_PER_USER,
    MAX_WORKSPACES_PER_TEAM,
};
use services::team_service::{self, TeamError};
use services::workspace_service::{self, WorkspaceError};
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

fn workspace(team: Option<Uuid>) -> CreateWorkspaceInput {
    CreateWorkspaceInput {
        name: "Race".to_owned(),
        description: None,
        color: AccentColor::Ember,
        r#type: WorkspaceType::Event,
        platform: None,
        mode: match team {
            Some(_) => WorkspaceMode::Team,
            None => WorkspaceMode::Solo,
        },
        team_id: team,
        starts_at: None,
        ends_at: None,
        lock_after_end: None,
        default_writeup_visibility: None,
    }
}

/// `count` workspaces, every other one archived: those count too.
async fn insert_workspaces(
    db: &DatabaseConnection,
    team: Option<Uuid>,
    owner: Option<Uuid>,
    count: u64,
) {
    workspaces::Entity::insert_many((0..count).map(|n| {
        let id = Uuid::now_v7();
        workspaces::ActiveModel {
            id: Set(id),
            team_id: Set(team),
            owner_id: Set(owner),
            slug: Set(format!("w{}", id.simple())),
            name: Set("Fixture".to_owned()),
            color: Set("ember".to_owned()),
            r#type: Set("event".to_owned()),
            mode: Set(if team.is_some() { "team" } else { "solo" }.to_owned()),
            default_writeup_visibility: Set("draft".to_owned()),
            archived: Set(n.is_multiple_of(2)),
            ..Default::default()
        }
    }))
    .exec(db)
    .await
    .expect("the fixture workspaces must insert");
}

/// Solo, the quota is the account's; in a team, the team's, whoever creates.
#[tokio::test]
async fn workspaces_created_together_stop_at_the_quota() {
    let db = connect().await;
    let [captain, second] = [insert_user(&db).await, insert_user(&db).await];
    let team = team_service::create_team(&db, captain, team())
        .await
        .expect("the fixture team")
        .id;
    team_members::ActiveModel {
        team_id: Set(team),
        user_id: Set(second),
        role: Set("admin".to_owned()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("the fixture member must insert");

    for (team, limit) in [
        (None, MAX_SOLO_WORKSPACES_PER_USER),
        (Some(team), MAX_WORKSPACES_PER_TEAM),
    ] {
        let owner = team.is_none().then_some(captain);
        insert_workspaces(&db, team, owner, limit - LEFT).await;
        let turn = std::sync::atomic::AtomicUsize::new(0);
        let results = together(&db, || {
            let db = db.clone();
            let turn = turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let actor = if team.is_some() && turn.is_multiple_of(2) {
                second
            } else {
                captain
            };
            async move { workspace_service::create_workspace(&db, actor, workspace(team)).await }
        })
        .await;

        let refused = results
            .iter()
            .filter(|r| matches!(r, Err(WorkspaceError::LimitReached)))
            .count();
        assert_eq!(refused, TOGETHER - LEFT as usize, "{results:?}");
        let theirs = match team {
            Some(team) => workspaces::Column::TeamId.eq(team),
            None => workspaces::Column::OwnerId.eq(captain),
        };
        let count = workspaces::Entity::find()
            .filter(theirs)
            .count(&db)
            .await
            .expect("countable");
        assert_eq!(count, limit);
    }

    // Someone else's quota, and the other kind's, are not touched.
    workspace_service::create_workspace(&db, second, workspace(None))
        .await
        .expect("a quota of their own");
}

async fn insert_challenges(db: &DatabaseConnection, workspace: Uuid, count: u64) {
    categories::Entity::insert(categories::ActiveModel {
        slug: Set("pwn".to_owned()),
        color: Set("rose".to_owned()),
        display_order: Set(20),
    })
    .on_conflict_do_nothing_on([categories::Column::Slug])
    .exec_without_returning(db)
    .await
    .expect("the category must insert");
    challenges::Entity::insert_many((0..count).map(|n| challenges::ActiveModel {
        workspace_id: Set(workspace),
        slug: Set(format!("c-{n}")),
        name: Set("Fixture".to_owned()),
        category: Set("pwn".to_owned()),
        status: Set("todo".to_owned()),
        ..Default::default()
    }))
    .exec(db)
    .await
    .expect("the fixture challenges must insert");
}

#[tokio::test]
async fn challenges_created_together_stop_at_the_quota() {
    let db = connect().await;
    let owner = insert_user(&db).await;
    let [full, other] = [
        workspace_service::create_workspace(&db, owner, workspace(None)).await,
        workspace_service::create_workspace(&db, owner, workspace(None)).await,
    ]
    .map(|created| created.expect("the fixture workspace").0.id);
    insert_challenges(&db, full, MAX_CHALLENGES_PER_WORKSPACE - LEFT).await;

    let create = |workspace: Uuid| {
        let db = db.clone();
        async move {
            let input = CreateChallengeInput {
                name: format!("Race {}", Uuid::now_v7().simple()),
                category: "pwn".to_owned(),
                difficulty: None,
                points: 0,
                description: None,
                connection_info: None,
                external_url: None,
            };
            challenge_service::create_challenge(&db, workspace, owner, input).await
        }
    };
    let results = together(&db, || create(full)).await;
    let refused = results
        .iter()
        .filter(|r| matches!(r, Err(ChallengeError::QuotaReached)))
        .count();
    assert_eq!(refused, TOGETHER - LEFT as usize, "{results:?}");
    let count = challenges::Entity::find()
        .filter(challenges::Column::WorkspaceId.eq(full))
        .count(&db)
        .await
        .expect("countable");
    assert_eq!(count, MAX_CHALLENGES_PER_WORKSPACE);

    create(other).await.expect("a quota of its own");
}

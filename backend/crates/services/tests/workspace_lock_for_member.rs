//! `workspace_service::lock_for_member`: the access decision of every
//! workspace route, made inside a write's own transaction, on the workspace
//! row read `FOR SHARE`.
//!
//! Runs against the shared dev database; every row is the test's own. CI
//! provisions the instance and sets `DATABASE_URL`; locally the dev compose
//! exposes one.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{team_members, teams, users, workspace_members, workspaces};
use migration::MigratorTrait;
use sea_orm::{ActiveModelTrait, Database, DatabaseConnection, Set, TransactionTrait};
use services::workspace_service::{self, WorkspaceError};
use uuid::Uuid;

#[path = "common/lock_waits.rs"]
mod lock_waits;

use lock_waits::{backend_pid, reaches_lock, single_connection};

fn url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgresql://pwnforge:changeme@127.0.0.1:5432/pwnforge".to_owned())
}

async fn connect() -> DatabaseConnection {
    let db = Database::connect(url())
        .await
        .expect("a Postgres instance must be reachable (see the module docs)");
    migration::Migrator::up(&db, None)
        .await
        .expect("migrations must apply");
    db
}

fn unique_suffix() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!(
        "{}-{}",
        Uuid::now_v7().simple(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

async fn create_user(db: &DatabaseConnection) -> Uuid {
    users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("lock-member-{}", unique_suffix())),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

struct Fixture {
    workspace_id: Uuid,
    solo_id: Uuid,
    owner: Uuid,
    member: Uuid,
    excluded: Uuid,
    stranger: Uuid,
}

async fn fixture(db: &DatabaseConnection) -> Fixture {
    let (captain, member, excluded, stranger, owner) = (
        create_user(db).await,
        create_user(db).await,
        create_user(db).await,
        create_user(db).await,
        create_user(db).await,
    );
    let suffix = unique_suffix();
    let team = teams::ActiveModel {
        id: Set(Uuid::now_v7()),
        slug: Set(format!("lock-member-{suffix}")),
        name: Set("Lock member".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert");
    for (user, role) in [
        (captain, TeamRole::Captain),
        (member, TeamRole::Member),
        (excluded, TeamRole::Member),
    ] {
        team_members::ActiveModel {
            team_id: Set(team.id),
            user_id: Set(user),
            role: Set(role.as_str().to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the fixture team member must insert");
    }

    let workspace = |team_id: Option<Uuid>, owner_id: Option<Uuid>| {
        let suffix = unique_suffix();
        workspaces::ActiveModel {
            id: Set(Uuid::now_v7()),
            team_id: Set(team_id),
            owner_id: Set(owner_id),
            slug: Set(format!("lock-member-{suffix}")),
            name: Set("Lock member".to_owned()),
            color: Set("ember".to_owned()),
            r#type: Set("event".to_owned()),
            mode: Set(if team_id.is_some() { "team" } else { "solo" }.to_owned()),
            default_writeup_visibility: Set("draft".to_owned()),
            ..Default::default()
        }
    };
    let team_workspace = workspace(Some(team.id), None)
        .insert(db)
        .await
        .expect("the fixture workspace must insert");
    let solo = workspace(None, Some(owner))
        .insert(db)
        .await
        .expect("the fixture solo workspace must insert");

    workspace_members::ActiveModel {
        workspace_id: Set(team_workspace.id),
        user_id: Set(excluded),
        role: Set(Some(Membership::Excluded.as_str().to_owned())),
        is_guest: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the exclusion must insert");

    Fixture {
        workspace_id: team_workspace.id,
        solo_id: solo.id,
        owner,
        member,
        excluded,
        stranger,
    }
}

/// A member and a solo owner are admitted with their role; a stranger, an
/// excluded team member and an unknown id all read as a missing workspace.
#[tokio::test]
async fn the_decision_inside_a_transaction_is_the_routes_decision() {
    let db = connect().await;
    let f = fixture(&db).await;
    let txn = db.begin().await.expect("a transaction must open");

    let (workspace, membership) =
        workspace_service::lock_for_member(&txn, f.workspace_id, f.member)
            .await
            .expect("a team member is admitted");
    assert_eq!(workspace.id, f.workspace_id);
    assert_eq!(membership, Membership::Active(TeamRole::Member));

    let (_, owner) = workspace_service::lock_for_member(&txn, f.solo_id, f.owner)
        .await
        .expect("the owner of a solo workspace is admitted");
    assert_eq!(owner, Membership::Owner);

    for (who, user, workspace_id) in [
        ("a stranger", f.stranger, f.workspace_id),
        ("an excluded team member", f.excluded, f.workspace_id),
        ("a member of another workspace", f.member, f.solo_id),
        ("anyone, on an unknown id", f.member, Uuid::now_v7()),
    ] {
        let refused = workspace_service::lock_for_member(&txn, workspace_id, user).await;
        assert!(
            matches!(refused, Err(WorkspaceError::WorkspaceNotFound)),
            "{who} must get WorkspaceNotFound, got {refused:?}"
        );
    }

    txn.rollback().await.ok();
}

/// Two writes holding the row do not wait on each other, and an archive
/// waits for both: `FOR SHARE`, neither weaker (`KEY SHARE` would let the
/// archive through) nor stronger (`UPDATE` would serialise the writes).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writers_share_the_row_and_an_archive_waits_for_them() {
    let db = connect().await;
    let f = fixture(&db).await;

    let first = db.begin().await.expect("a transaction must open");
    workspace_service::lock_for_member(&first, f.workspace_id, f.member)
        .await
        .expect("the first writer is admitted");

    let second = db.begin().await.expect("a transaction must open");
    tokio::time::timeout(
        Duration::from_secs(5),
        workspace_service::lock_for_member(&second, f.workspace_id, f.member),
    )
    .await
    .expect("a second writer must not wait on the first")
    .expect("the second writer is admitted");

    let archiver = single_connection(&url()).await;
    let archiver_pid = backend_pid(&archiver).await;
    let workspace_id = f.workspace_id;
    let archive =
        tokio::spawn(
            async move { workspace_service::archive_workspace(&archiver, workspace_id).await },
        );

    assert!(
        reaches_lock(&db, archiver_pid, || archive.is_finished()).await,
        "the archive must wait on the writers' lock"
    );

    first.commit().await.expect("the first writer commits");
    second.commit().await.expect("the second writer commits");
    let archived = archive
        .await
        .expect("the archive task must not panic")
        .expect("the archive goes through once the writers are done");
    assert!(archived.archived);
}

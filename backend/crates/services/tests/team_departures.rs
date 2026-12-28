//! Leaving a team and coming back to it: what a departure keeps, what it
//! revokes, and which invitation ends it.
//!
//! The rule, one test per part of it: someone who leaves a team, or is
//! removed from it, has no access left, and finds the restrictions they left
//! with when they return. Returning takes an invitation that names them,
//! issued after they left by an Admin of the team or its Captain. An
//! invitation to the team goes when its author may issue none any more, and
//! so does a guest invitation to one of its workspaces. The ones addressed to
//! whoever leaves go too, and one the departure could not know was theirs
//! admits them no more than those. An author barred from the instance keeps
//! theirs, but nobody may accept them meanwhile, nor sees them listed.
//!
//! The races at the end hold a row another connection needs, and wait until
//! Postgres reports the other side waiting on it: no fixed delay.
//!
//! Every test works in a throwaway database. CI provisions the instance and
//! sets `DATABASE_URL`; locally the dev compose exposes one.

use std::sync::Arc;

use chrono::{Duration, Utc};
use domain::dto::team::{CreateInvitationRequest, CreatedTeamInvitation, TeamResponse, TeamRole};
use domain::dto::workspace::{
    CancelReason, CreateWorkspaceInvitationRequest, GuestRole, InvitationStatus, Membership,
};
use domain::entities::{
    departed_workspace_restrictions, team_departures, team_invitations, team_members, teams,
    user_emails, users, workspace_invitations, workspace_members, workspaces,
};
use migration::MigratorTrait;
use redis::aio::ConnectionManager;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    PaginatorTrait, QueryFilter, QuerySelect, Set, TransactionTrait,
};
use services::admin_service;
use services::background::Shutdown;
use services::permissions_service;
use services::storage_service::{ObjectStore, S3Store};
use services::team_service::{self, TeamError, TransferBy};
use services::token_service::generate_opaque_token;
use services::workspace_invitation_service::{
    self as guest_invitations, InvitationRef, WorkspaceInvitationError,
};
use services::workspace_service::{self, MemberWrite, WorkspaceError};
use uuid::Uuid;

#[path = "common/config.rs"]
mod config;
#[path = "common/locks.rs"]
mod locks;
#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/storage.rs"]
mod storage;

use locks::{backend_pid, wait_for_blocked};
use scratch::in_scratch_database;

/// A team with its Captain, an Admin, a Member, the person who leaves, and
/// one workspace.
struct Fixture {
    team: Uuid,
    workspace: workspaces::Model,
    captain: Uuid,
    admin: Uuid,
    member: Uuid,
    person: Uuid,
}

async fn create_user(db: &DatabaseConnection) -> Uuid {
    let id = Uuid::now_v7();
    users::ActiveModel {
        id: Set(id),
        username: Set(username(id)),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

fn username(id: Uuid) -> String {
    format!("u{}", &id.simple().to_string()[1..])
}

async fn add(db: &DatabaseConnection, team: Uuid, user: Uuid, role: TeamRole) {
    team_members::ActiveModel {
        team_id: Set(team),
        user_id: Set(user),
        role: Set(role.as_str().to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture member must insert");
}

async fn create_workspace(db: &DatabaseConnection, team: Uuid) -> workspaces::Model {
    let id = Uuid::now_v7();
    workspaces::ActiveModel {
        id: Set(id),
        team_id: Set(Some(team)),
        slug: Set(format!("departures-{}", id.simple())),
        name: Set("Departures".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set("team".to_owned()),
        default_writeup_visibility: Set("draft".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture workspace must insert")
}

async fn fixture(db: &DatabaseConnection, role: TeamRole) -> Fixture {
    migration::Migrator::up(db, None)
        .await
        .expect("migrations must apply");

    let captain = create_user(db).await;
    let id = Uuid::now_v7();
    let team = teams::ActiveModel {
        id: Set(id),
        slug: Set(format!("departures-{}", id.simple())),
        name: Set("Departures".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert")
    .id;
    let (admin, member, person) = (
        create_user(db).await,
        create_user(db).await,
        create_user(db).await,
    );
    add(db, team, captain, TeamRole::Captain).await;
    add(db, team, admin, TeamRole::Admin).await;
    add(db, team, member, TeamRole::Member).await;
    add(db, team, person, role).await;

    Fixture {
        team,
        workspace: create_workspace(db, team).await,
        captain,
        admin,
        member,
        person,
    }
}

async fn redis() -> ConnectionManager {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_owned());
    ConnectionManager::new(redis::Client::open(url).expect("a valid Redis URL"))
        .await
        .expect("a Redis instance must be reachable")
}

async fn write(db: &DatabaseConnection, f: &Fixture, write: MemberWrite) {
    workspace_service::write_member(db, f.workspace.id, f.captain, f.person, write)
        .await
        .expect("the Captain may write to anyone's access");
}

async fn leave(db: &DatabaseConnection, f: &Fixture) {
    team_service::remove_member(db, f.team, f.person)
        .await
        .expect("the departure must succeed");
}

async fn issue(
    db: &DatabaseConnection,
    f: &Fixture,
    author: Uuid,
    role: TeamRole,
    username: Option<String>,
) -> Result<CreatedTeamInvitation, TeamError> {
    team_service::create_invitation(
        db,
        &mut redis().await,
        &config::config(),
        f.team,
        author,
        CreateInvitationRequest {
            default_role: role,
            expires_at: None,
            max_uses: None,
            username,
            invited_email: None,
        },
    )
    .await
    .map(|created| created.invitation)
}

/// A generic link of `author`'s, by its token.
async fn link(db: &DatabaseConnection, f: &Fixture, author: Uuid, role: TeamRole) -> String {
    match issue(db, f, author, role, None).await {
        Ok(CreatedTeamInvitation::Link(link)) => link.token,
        other => panic!("a generic link must be issued, got {other:?}"),
    }
}

/// An invitation naming the person who left, by its id.
async fn named(db: &DatabaseConnection, f: &Fixture, author: Uuid, role: TeamRole) -> Uuid {
    match issue(db, f, author, role, Some(username(f.person))).await {
        Ok(CreatedTeamInvitation::Targeted(invitation)) => invitation.id,
        other => panic!("a targeted invitation must be issued, got {other:?}"),
    }
}

/// An invitation written as a row: for an author the service would refuse,
/// or an address, whose mail this suite has no use for.
async fn invitation_row(
    db: &DatabaseConnection,
    f: &Fixture,
    author: Option<Uuid>,
    user: Option<Uuid>,
    email: Option<&str>,
) -> Uuid {
    team_invitations::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(f.team),
        created_by: Set(author),
        default_role: Set("member".to_owned()),
        invited_user_id: Set(user),
        invited_email: Set(email.map(str::to_owned)),
        max_uses: Set(Some(1)),
        expires_at: Set((Utc::now() + Duration::days(7)).into()),
        token: Set(generate_opaque_token().hash),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture invitation must insert")
    .id
}

/// A guest invitation written as a row, to an account or to an address.
async fn guest_invitation_row(
    db: &DatabaseConnection,
    workspace: &workspaces::Model,
    author: Uuid,
    user: Option<Uuid>,
    email: Option<&str>,
) -> Uuid {
    workspace_invitations::ActiveModel {
        id: Set(Uuid::now_v7()),
        workspace_id: Set(workspace.id),
        invited_user_id: Set(user),
        invited_email: Set(email.map(str::to_owned)),
        role: Set("member".to_owned()),
        token: Set(generate_opaque_token().hash),
        invited_by: Set(Some(author)),
        expires_at: Set((Utc::now() + Duration::days(7)).into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture invitation must insert")
    .id
}

async fn invite_guest(
    db: &DatabaseConnection,
    f: &Fixture,
    author: Uuid,
) -> Result<Uuid, WorkspaceInvitationError> {
    guest_invitations::create_invitation(
        db,
        &mut redis().await,
        &config::config(),
        f.workspace.id,
        author,
        CreateWorkspaceInvitationRequest {
            role: GuestRole::Member,
            username: Some(username(f.person)),
            invited_email: None,
        },
    )
    .await
    .map(|created| created.invitation.id)
}

async fn verify(db: &DatabaseConnection, user: Uuid, email: &str) {
    user_emails::ActiveModel {
        id: Set(Uuid::now_v7()),
        user_id: Set(user),
        email: Set(email.to_owned()),
        is_primary: Set(true),
        verified_at: Set(Some(Utc::now().into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture address must insert");
}

/// The way back the rule leaves open: named by the Captain, after leaving.
async fn come_back(db: &DatabaseConnection, f: &Fixture, role: TeamRole) {
    let invitation = named(db, f, f.captain, role).await;
    let team = team_service::accept_invitation_by_id(db, invitation, f.person)
        .await
        .expect("a targeted invitation issued since the departure must bring them back");
    assert_eq!(team.my_role, role);
}

async fn access(db: &DatabaseConnection, f: &Fixture) -> Membership {
    permissions_service::effective_role(db, f.person, &f.workspace)
        .await
        .expect("resolving the role must succeed")
}

async fn on_team(db: &DatabaseConnection, f: &Fixture) -> bool {
    team_members::Entity::find_by_id((f.team, f.person))
        .one(db)
        .await
        .expect("the lookup must succeed")
        .is_some()
}

async fn own_row(db: &DatabaseConnection, f: &Fixture) -> Option<workspace_members::Model> {
    workspace_members::Entity::find_by_id((f.workspace.id, f.person))
        .one(db)
        .await
        .expect("the lookup must succeed")
}

/// What the departure keeps for the fixture's workspace.
async fn kept(db: &DatabaseConnection, f: &Fixture) -> Option<String> {
    departed_workspace_restrictions::Entity::find_by_id((f.workspace.id, f.person))
        .one(db)
        .await
        .expect("the lookup must succeed")
        .map(|row| row.role)
}

async fn departed(db: &DatabaseConnection, f: &Fixture) -> bool {
    team_departures::Entity::find_by_id((f.team, f.person))
        .one(db)
        .await
        .expect("the lookup must succeed")
        .is_some()
}

async fn invitations_by(db: &DatabaseConnection, f: &Fixture, author: Uuid) -> u64 {
    team_invitations::Entity::find()
        .filter(team_invitations::Column::TeamId.eq(f.team))
        .filter(team_invitations::Column::CreatedBy.eq(author))
        .count(db)
        .await
        .expect("the count must succeed")
}

fn assert_unknown(outcome: Result<TeamResponse, TeamError>, what: &str) {
    assert!(
        matches!(outcome, Err(TeamError::InvitationNotFound)),
        "{what} must read as unknown, got {outcome:?}"
    );
}

// ---- What a departure keeps -----------------------------------------------

#[tokio::test]
async fn an_exclusion_survives_leaving_and_returning() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::Exclude).await;

        leave(&db, &f).await;
        assert_eq!(own_row(&db, &f).await, None);
        assert_eq!(kept(&db, &f).await.as_deref(), Some("excluded"));
        assert_eq!(access(&db, &f).await, Membership::None);

        // Whatever role they return with.
        come_back(&db, &f, TeamRole::Admin).await;
        assert_eq!(access(&db, &f).await, Membership::Excluded);
        assert!(!departed(&db, &f).await);
        assert_eq!(kept(&db, &f).await, None);
    })
    .await;
}

/// Off the team they are on no list, the exclusions' included; back on it,
/// their exclusion is listed again, where an Admin can lift it.
#[tokio::test]
async fn a_departed_person_is_on_no_list() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::Exclude).await;
        let excluded = async |db: &DatabaseConnection| {
            workspace_service::list_exclusions(db, &f.workspace)
                .await
                .expect("the exclusions must list")
                .iter()
                .any(|member| member.user_id == f.person)
        };
        assert!(excluded(&db).await);

        leave(&db, &f).await;
        assert!(!excluded(&db).await);
        let members = workspace_service::list_effective_members(&db, &f.workspace)
            .await
            .expect("the members must list");
        assert!(members.iter().all(|member| member.user_id != f.person));
        let team_count = team_service::member_count(&db, f.team).await;
        assert_eq!(team_count.expect("the count must succeed"), 3);

        come_back(&db, &f, TeamRole::Member).await;
        assert!(excluded(&db).await);
        write(&db, &f, MemberWrite::LiftExclusion).await;
        assert_eq!(access(&db, &f).await, Membership::Active(TeamRole::Member));
    })
    .await;
}

/// Leaving ends what raised them: a Viewer given Member on one workspace,
/// back as an Admin, is an Admin there.
#[tokio::test]
async fn an_elevating_override_is_dropped() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Viewer).await;
        write(&db, &f, MemberWrite::SetRole(TeamRole::Member)).await;

        leave(&db, &f).await;
        assert_eq!(kept(&db, &f).await, None);

        come_back(&db, &f, TeamRole::Admin).await;
        assert_eq!(access(&db, &f).await, Membership::Active(TeamRole::Admin));
    })
    .await;
}

/// An override equal to the team role holds nobody back yet, and does as
/// soon as the team role goes up: it is a restriction too.
#[tokio::test]
async fn an_override_equal_to_the_team_role_is_kept() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::SetRole(TeamRole::Member)).await;

        leave(&db, &f).await;
        come_back(&db, &f, TeamRole::Admin).await;

        assert_eq!(access(&db, &f).await, Membership::Active(TeamRole::Member));
    })
    .await;
}

/// Kept from an Admin, a Member override would raise a Viewer.
#[tokio::test]
async fn a_kept_override_never_raises_a_lower_return() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Admin).await;
        write(&db, &f, MemberWrite::SetRole(TeamRole::Member)).await;
        leave(&db, &f).await;
        assert_eq!(kept(&db, &f).await.as_deref(), Some("member"));

        come_back(&db, &f, TeamRole::Viewer).await;

        assert_eq!(access(&db, &f).await, Membership::Active(TeamRole::Viewer));
        assert_eq!(own_row(&db, &f).await, None);
    })
    .await;
}

/// The departure ends with the return: an exclusion lifted since is not
/// brought back by leaving a second time.
#[tokio::test]
async fn a_lifted_exclusion_stays_lifted_after_another_departure() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::Exclude).await;
        leave(&db, &f).await;
        come_back(&db, &f, TeamRole::Member).await;
        write(&db, &f, MemberWrite::LiftExclusion).await;

        leave(&db, &f).await;
        assert_eq!(kept(&db, &f).await, None);
        come_back(&db, &f, TeamRole::Member).await;

        assert_eq!(access(&db, &f).await, Membership::Active(TeamRole::Member));
    })
    .await;
}

/// A member whose departure is still recorded, having come back through an
/// instance that did not know of it, can leave, and leaves with the rows
/// they have now.
#[tokio::test]
async fn a_departure_still_on_record_is_replaced() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::Exclude).await;
        leave(&db, &f).await;
        add(&db, f.team, f.person, TeamRole::Member).await;
        write(&db, &f, MemberWrite::SetRole(TeamRole::Viewer)).await;

        leave(&db, &f).await;

        assert_eq!(kept(&db, &f).await.as_deref(), Some("viewer"));
    })
    .await;
}

#[tokio::test]
async fn deleting_an_account_removes_its_departures() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::Exclude).await;
        leave(&db, &f).await;

        users::Entity::delete_by_id(f.person)
            .exec(&db)
            .await
            .expect("a departure must not hold the account back");

        assert!(!departed(&db, &f).await);
        assert_eq!(kept(&db, &f).await, None);
    })
    .await;
}

// ---- Which invitation brings someone back ---------------------------------

/// A generic link names nobody, so it says nothing about someone who left:
/// not one from before, not one from after. It still takes anyone else.
#[tokio::test]
async fn a_generic_link_never_brings_a_departed_member_back() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let before = link(&db, &f, f.captain, TeamRole::Member).await;
        leave(&db, &f).await;
        let after = link(&db, &f, f.captain, TeamRole::Member).await;

        for token in [&before, &after] {
            assert_unknown(
                team_service::accept_invitation_by_token(&db, token, f.person).await,
                "a generic link, to someone who left",
            );
            let preview = team_service::preview_invitation(&db, token, f.person).await;
            assert!(matches!(preview, Err(TeamError::InvitationNotFound)));
        }
        assert!(!on_team(&db, &f).await);

        let newcomer = create_user(&db).await;
        team_service::accept_invitation_by_token(&db, &before, newcomer)
            .await
            .expect("the link must still take someone who never left");
    })
    .await;
}

/// Sent before they left to an address they verify afterwards, so the
/// departure could not tell it was theirs: only its date refuses it.
#[tokio::test]
async fn a_targeted_invitation_older_than_the_departure_is_refused() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let old = invitation_row(&db, &f, Some(f.captain), None, Some("p@example.test")).await;
        leave(&db, &f).await;
        verify(&db, f.person, "p@example.test").await;

        assert_unknown(
            team_service::accept_invitation_by_id(&db, old, f.person).await,
            "an invitation older than the departure",
        );
        let pending = team_service::list_pending_invitations_for_user(&db, f.person)
            .await
            .expect("the pending list must load");
        assert!(pending.is_empty(), "and must not be offered either");
        let refused = team_service::reject_invitation_by_id(&db, old, f.person).await;
        assert!(matches!(refused, Err(TeamError::InvitationNotFound)));
    })
    .await;
}

/// The invitations addressed to them go with the departure, so the next one
/// is not refused as already pending.
#[tokio::test]
async fn a_departure_frees_the_place_of_the_next_invitation() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let old = invitation_row(&db, &f, Some(f.captain), Some(f.person), None).await;
        leave(&db, &f).await;

        let row = team_invitations::Entity::find_by_id(old).one(&db).await;
        assert_eq!(row.expect("the lookup must succeed"), None);
        come_back(&db, &f, TeamRole::Member).await;
    })
    .await;
}

/// Newer than the departure and naming them, an invitation still has to come
/// from someone who may invite now.
#[tokio::test]
async fn only_an_admins_invitation_brings_someone_back() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        leave(&db, &f).await;
        let outsider = create_user(&db).await;

        for (author, who) in [
            (None, "nobody"),
            (Some(f.member), "a Member"),
            (Some(outsider), "someone off the team"),
        ] {
            let id = invitation_row(&db, &f, author, Some(f.person), None).await;
            assert_unknown(
                team_service::accept_invitation_by_id(&db, id, f.person).await,
                who,
            );
            team_invitations::Entity::delete_by_id(id)
                .exec(&db)
                .await
                .expect("the fixture invitation must go");
        }

        let id = invitation_row(&db, &f, Some(f.admin), Some(f.person), None).await;
        team_service::accept_invitation_by_id(&db, id, f.person)
            .await
            .expect("an Admin's invitation must bring them back");
        assert!(on_team(&db, &f).await);
    })
    .await;
}

// ---- Invitations go when their author may issue none ----------------------

/// One generic link and one targeted invitation of the Admin's, and a link
/// of the Captain's that nothing here may touch.
async fn invitations_of_the_admin(db: &DatabaseConnection, f: &Fixture) -> String {
    let theirs = link(db, f, f.admin, TeamRole::Admin).await;
    let invitee = create_user(db).await;
    invitation_row(db, f, Some(f.admin), Some(invitee), None).await;
    link(db, f, f.captain, TeamRole::Member).await;
    assert_eq!(invitations_by(db, f, f.admin).await, 2);
    theirs
}

#[tokio::test]
async fn removing_a_member_revokes_the_links_they_made() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let token = invitations_of_the_admin(&db, &f).await;

        team_service::remove_member(&db, f.team, f.admin)
            .await
            .expect("the removal must succeed");

        assert_eq!(invitations_by(&db, &f, f.admin).await, 0);
        assert_eq!(invitations_by(&db, &f, f.captain).await, 1);
        let newcomer = create_user(&db).await;
        assert_unknown(
            team_service::accept_invitation_by_token(&db, &token, newcomer).await,
            "the link of someone removed",
        );
    })
    .await;
}

/// Below Admin only: an Admin is still one after a change that leaves them
/// the role, and so is the Captain who hands theirs over.
#[tokio::test]
async fn a_demotion_revokes_the_links_they_made() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        invitations_of_the_admin(&db, &f).await;
        let set = async |role| {
            team_service::change_member_role(&db, f.team, f.admin, role)
                .await
                .expect("the role change must succeed");
        };

        set(TeamRole::Admin).await;
        assert_eq!(invitations_by(&db, &f, f.admin).await, 2);
        team_service::transfer_captaincy(&db, f.team, f.admin, TransferBy::Captain(f.captain))
            .await
            .expect("the transfer must succeed");
        assert_eq!(invitations_by(&db, &f, f.captain).await, 1);

        team_service::change_member_role(&db, f.team, f.captain, TeamRole::Member)
            .await
            .expect("the role change must succeed");
        assert_eq!(invitations_by(&db, &f, f.captain).await, 0);
        assert_eq!(invitations_by(&db, &f, f.admin).await, 2);
    })
    .await;
}

/// Only on the team where the role is lost: an Admin of two teams demoted on
/// one, then removed from it, keeps what they issued on the other.
#[tokio::test]
async fn a_revocation_stays_on_its_team() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let other = fixture(&db, TeamRole::Member).await;
        add(&db, other.team, f.admin, TeamRole::Admin).await;
        link(&db, &other, f.admin, TeamRole::Member).await;
        link(&db, &f, f.admin, TeamRole::Member).await;

        team_service::change_member_role(&db, f.team, f.admin, TeamRole::Member)
            .await
            .expect("the role change must succeed");
        assert_eq!(invitations_by(&db, &f, f.admin).await, 0);
        assert_eq!(invitations_by(&db, &other, f.admin).await, 1);

        team_service::remove_member(&db, f.team, f.admin)
            .await
            .expect("the removal must succeed");
        assert_eq!(invitations_by(&db, &other, f.admin).await, 1);
    })
    .await;
}

/// Deletes `account` as the purge does once its deadline has passed.
async fn purge(db: &DatabaseConnection, account: Uuid) {
    users::Entity::update_many()
        .col_expr(
            users::Column::PurgeScheduledAt,
            Expr::value(Utc::now() - Duration::hours(1)),
        )
        .filter(users::Column::Id.eq(account))
        .exec(db)
        .await
        .expect("the deadline must be written");

    let outcome = admin_service::purge_scheduled_deletions(
        db,
        &ObjectStore::S3(S3Store::new(&storage::storage_config())),
        &Shutdown::never(),
    )
    .await
    .expect("the purge must run");
    assert_eq!((outcome.purged, outcome.failed), (1, 0));
}

#[tokio::test]
async fn deleting_an_account_revokes_the_links_it_made() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let token = invitations_of_the_admin(&db, &f).await;
        purge(&db, f.admin).await;

        let left = team_invitations::Entity::find()
            .filter(team_invitations::Column::TeamId.eq(f.team))
            .all(&db)
            .await
            .expect("the lookup must succeed");
        assert_eq!(left.len(), 1, "only the Captain's link is left: {left:?}");
        assert_eq!(left[0].created_by, Some(f.captain));
        let newcomer = create_user(&db).await;
        assert_unknown(
            team_service::accept_invitation_by_token(&db, &token, newcomer).await,
            "the link of a deleted account",
        );
    })
    .await;
}

// ---- Coming back as a guest -----------------------------------------------

/// An Admin is told, since they are the ones who lift exclusions. A Member
/// is not, and their invitation leads nowhere: neither offered, nor shown,
/// nor accepted.
#[tokio::test]
async fn an_excluded_person_who_left_is_refused_as_a_guest() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::Exclude).await;
        leave(&db, &f).await;

        for author in [f.captain, f.admin] {
            let refused = invite_guest(&db, &f, author).await;
            assert!(
                matches!(refused, Err(WorkspaceInvitationError::InviteeExcluded)),
                "got {refused:?}"
            );
        }

        let id = invite_guest(&db, &f, f.member)
            .await
            .expect("a Member's invitation must be created as any other");
        let pending = guest_invitations::list_pending_for_user(&db, f.person)
            .await
            .expect("the pending list must load");
        assert!(pending.is_empty());
        let refused = guest_invitations::accept(&db, InvitationRef::Id(id), f.person).await;
        assert!(
            matches!(refused, Err(WorkspaceInvitationError::InvitationNotFound)),
            "got {refused:?}"
        );
        let refused = guest_invitations::decline(&db, id, f.person).await;
        assert!(
            matches!(refused, Err(WorkspaceInvitationError::InvitationNotFound)),
            "got {refused:?}"
        );
        assert_eq!(access(&db, &f).await, Membership::None);
    })
    .await;
}

#[tokio::test]
async fn a_guest_admission_is_capped_by_a_kept_override() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::SetRole(TeamRole::Viewer)).await;
        leave(&db, &f).await;

        let id = invite_guest(&db, &f, f.captain)
            .await
            .expect("a kept role does not refuse the invitation");
        let (_, membership) = guest_invitations::accept(&db, InvitationRef::Id(id), f.person)
            .await
            .expect("nor its acceptance");

        assert_eq!(membership, Membership::Active(TeamRole::Viewer));
        assert_eq!(access(&db, &f).await, Membership::Active(TeamRole::Viewer));
    })
    .await;
}

/// Raised as a guest since, they return to the team held to what they left
/// with, not to what their guest row says.
#[tokio::test]
async fn a_guest_row_does_not_shadow_a_kept_override() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        write(&db, &f, MemberWrite::SetRole(TeamRole::Viewer)).await;
        leave(&db, &f).await;
        let id = invite_guest(&db, &f, f.captain)
            .await
            .expect("the invitation must be created");
        guest_invitations::accept(&db, InvitationRef::Id(id), f.person)
            .await
            .expect("the guest must be admitted");
        write(&db, &f, MemberWrite::SetRole(TeamRole::Member)).await;

        come_back(&db, &f, TeamRole::Member).await;

        assert_eq!(access(&db, &f).await, Membership::Active(TeamRole::Viewer));
        let row = own_row(&db, &f).await.expect("their row must be there");
        assert!(!row.is_guest);
    })
    .await;
}

// ---- Guest invitations and their author's right ---------------------------

/// Two guest invitations of one author's, pending on one workspace: one
/// names an account, the other an address its account has verified.
struct Sent {
    by_name: (Uuid, Uuid),
    by_address: (Uuid, Uuid),
}

async fn send(db: &DatabaseConnection, workspace: &workspaces::Model, author: Uuid) -> Sent {
    let (named, addressed) = (create_user(db).await, create_user(db).await);
    let address = format!("{}@example.test", username(addressed));
    verify(db, addressed, &address).await;

    let by_name = guest_invitation_row(db, workspace, author, Some(named), None).await;
    let by_address = guest_invitation_row(db, workspace, author, None, Some(&address)).await;
    Sent {
        by_name: (by_name, named),
        by_address: (by_address, addressed),
    }
}

async fn sent_row(db: &DatabaseConnection, id: Uuid) -> workspace_invitations::Model {
    workspace_invitations::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("the lookup must succeed")
        .expect("the invitation stays as history")
}

async fn accept_guest(
    db: &DatabaseConnection,
    (invitation, invitee): (Uuid, Uuid),
) -> Result<Membership, WorkspaceInvitationError> {
    guest_invitations::accept(db, InvitationRef::Id(invitation), invitee)
        .await
        .map(|(_, membership)| membership)
}

fn assert_no_such_invitation(outcome: &Result<Membership, WorkspaceInvitationError>) {
    assert!(
        matches!(outcome, Err(WorkspaceInvitationError::InvitationNotFound)),
        "got {outcome:?}"
    );
}

/// Cancelled as any other, the address erased.
async fn assert_cancelled(db: &DatabaseConnection, id: Uuid) {
    let row = sent_row(db, id).await;
    assert_eq!(row.status, InvitationStatus::Cancelled.as_str());
    assert_eq!(
        row.cancel_reason.as_deref(),
        Some(CancelReason::Revoked.as_str())
    );
    assert_eq!(row.invited_email, None);
    assert!(row.resolved_at.is_some());
}

/// Cancelled, and unknown to the invitee.
async fn assert_ended(db: &DatabaseConnection, sent: &Sent) {
    for invitation in [sent.by_name, sent.by_address] {
        assert_cancelled(db, invitation.0).await;
        assert_no_such_invitation(&accept_guest(db, invitation).await);
    }
}

/// Untouched: still pending, and each of them still admits its invitee.
async fn assert_still_good(db: &DatabaseConnection, sent: &Sent) {
    for invitation in [sent.by_name, sent.by_address] {
        let row = sent_row(db, invitation.0).await;
        assert_eq!(row.status, InvitationStatus::Pending.as_str());
        let accepted = accept_guest(db, invitation).await;
        assert!(
            matches!(accepted, Ok(Membership::Active(TeamRole::Member))),
            "got {accepted:?}"
        );
    }
}

/// On every workspace of the team, and on no other team's.
#[tokio::test]
async fn leaving_the_team_ends_the_guest_invitations_they_sent() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let elsewhere = fixture(&db, TeamRole::Member).await;
        add(&db, elsewhere.team, f.person, TeamRole::Member).await;
        let second = create_workspace(&db, f.team).await;
        let here = send(&db, &f.workspace, f.person).await;
        let there = send(&db, &second, f.person).await;
        let other_team = send(&db, &elsewhere.workspace, f.person).await;
        let other_author = send(&db, &f.workspace, f.member).await;

        leave(&db, &f).await;

        assert_ended(&db, &here).await;
        assert_ended(&db, &there).await;
        assert_still_good(&db, &other_team).await;
        assert_still_good(&db, &other_author).await;
    })
    .await;
}

/// Admitted as a guest before joining the team, they are a guest again once
/// they leave it: still Member on the workspace, and no longer one to invite.
#[tokio::test]
async fn a_member_who_is_a_guest_again_no_longer_invites() {
    in_scratch_database(|db| async move {
        let mut f = fixture(&db, TeamRole::Member).await;
        f.person = create_user(&db).await;
        workspace_service::set_member_override(
            &db,
            f.workspace.id,
            f.person,
            TeamRole::Member,
            true,
        )
        .await
        .expect("the guest must be admitted");
        add(&db, f.team, f.person, TeamRole::Member).await;
        let sent = send(&db, &f.workspace, f.person).await;

        leave(&db, &f).await;

        assert_eq!(access(&db, &f).await, Membership::Active(TeamRole::Member));
        assert_ended(&db, &sent).await;
    })
    .await;
}

#[tokio::test]
async fn a_lower_team_role_ends_the_guest_invitations_they_sent() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let sent = send(&db, &f.workspace, f.person).await;

        team_service::change_member_role(&db, f.team, f.person, TeamRole::Viewer)
            .await
            .expect("the role change must succeed");

        assert_ended(&db, &sent).await;
    })
    .await;
}

/// The rule is the one that lets them invite, workspace by workspace: a
/// Viewer given Member on one of them may still invite there.
#[tokio::test]
async fn an_override_keeps_the_guest_invitations_a_lower_team_role_would_end() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Admin).await;
        write(&db, &f, MemberWrite::SetRole(TeamRole::Member)).await;
        let second = create_workspace(&db, f.team).await;
        let kept = send(&db, &f.workspace, f.person).await;
        let ended = send(&db, &second, f.person).await;

        team_service::change_member_role(&db, f.team, f.person, TeamRole::Viewer)
            .await
            .expect("the role change must succeed");

        assert_ended(&db, &ended).await;
        assert_still_good(&db, &kept).await;
    })
    .await;
}

#[tokio::test]
async fn an_exclusion_ends_the_guest_invitations_they_sent() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let second = create_workspace(&db, f.team).await;
        let sent = send(&db, &f.workspace, f.person).await;
        let elsewhere = send(&db, &second, f.person).await;

        write(&db, &f, MemberWrite::Exclude).await;

        assert_ended(&db, &sent).await;
        assert_still_good(&db, &elsewhere).await;
    })
    .await;
}

#[tokio::test]
async fn leaving_the_workspace_ends_the_guest_invitations_they_sent() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let sent = send(&db, &f.workspace, f.person).await;

        workspace_service::leave_workspace(&db, f.workspace.id, f.person)
            .await
            .expect("a Member may leave");

        assert_ended(&db, &sent).await;
    })
    .await;
}

#[tokio::test]
async fn a_lowering_override_ends_the_guest_invitations_they_sent() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let sent = send(&db, &f.workspace, f.person).await;

        write(&db, &f, MemberWrite::SetRole(TeamRole::Viewer)).await;

        assert_ended(&db, &sent).await;
    })
    .await;
}

#[tokio::test]
async fn clearing_the_override_that_let_them_invite_ends_what_they_sent() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Viewer).await;
        write(&db, &f, MemberWrite::SetRole(TeamRole::Member)).await;
        let sent = send(&db, &f.workspace, f.person).await;

        write(&db, &f, MemberWrite::ClearRoleOverride).await;

        assert_ended(&db, &sent).await;
    })
    .await;
}

#[tokio::test]
async fn deleting_an_account_ends_the_guest_invitations_it_sent() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let sent = send(&db, &f.workspace, f.person).await;
        let other_author = send(&db, &f.workspace, f.member).await;

        purge(&db, f.person).await;

        assert_ended(&db, &sent).await;
        assert_still_good(&db, &other_author).await;
    })
    .await;
}

/// Every change that leaves them at least Member leaves their invitations.
#[tokio::test]
async fn an_author_who_may_still_invite_keeps_their_guest_invitations() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Admin).await;
        let sent = send(&db, &f.workspace, f.person).await;
        let of_the_captain = send(&db, &f.workspace, f.captain).await;

        team_service::change_member_role(&db, f.team, f.person, TeamRole::Member)
            .await
            .expect("the role change must succeed");
        write(&db, &f, MemberWrite::SetRole(TeamRole::Admin)).await;
        write(&db, &f, MemberWrite::ClearRoleOverride).await;
        team_service::transfer_captaincy(&db, f.team, f.admin, TransferBy::Captain(f.captain))
            .await
            .expect("the transfer must succeed");

        assert_still_good(&db, &sent).await;
        assert_still_good(&db, &of_the_captain).await;
    })
    .await;
}

/// Neither do the guests they brought in: the invitation is answered, and
/// whoever sent it leaving changes nothing for its guest.
#[tokio::test]
async fn guests_already_admitted_stay_when_their_author_goes() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let sent = send(&db, &f.workspace, f.person).await;
        accept_guest(&db, sent.by_name)
            .await
            .expect("the guest must be admitted");
        let guest = async || {
            workspace_members::Entity::find_by_id((f.workspace.id, sent.by_name.1))
                .one(&db)
                .await
                .expect("the lookup must succeed")
        };
        let before = guest().await.expect("the guest's row must be there");
        let answered = sent_row(&db, sent.by_name.0).await;

        write(&db, &f, MemberWrite::Exclude).await;
        leave(&db, &f).await;

        assert_eq!(guest().await, Some(before));
        assert_eq!(sent_row(&db, sent.by_name.0).await, answered);
        let again = accept_guest(&db, sent.by_name).await;
        assert!(
            matches!(again, Err(WorkspaceInvitationError::NotPending)),
            "got {again:?}"
        );
        assert_eq!(
            sent_row(&db, sent.by_address.0).await.status,
            InvitationStatus::Cancelled.as_str()
        );
    })
    .await;
}

/// One pending all the same, its author's right lost before this rule, or
/// their account gone: the acceptance reads the rule for itself.
#[tokio::test]
async fn a_guest_invitation_whose_author_may_not_invite_admits_nobody() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Viewer).await;
        let of_a_viewer = send(&db, &f.workspace, f.person).await;
        let of_nobody = send(&db, &f.workspace, f.member).await;
        workspace_invitations::Entity::update_many()
            .col_expr(
                workspace_invitations::Column::InvitedBy,
                Expr::value(Option::<Uuid>::None),
            )
            .filter(workspace_invitations::Column::InvitedBy.eq(f.member))
            .exec(&db)
            .await
            .expect("the author must be erased");

        for sent in [of_a_viewer, of_nobody] {
            for invitation in [sent.by_name, sent.by_address] {
                assert_no_such_invitation(&accept_guest(&db, invitation).await);
                assert_eq!(
                    sent_row(&db, invitation.0).await.status,
                    InvitationStatus::Pending.as_str()
                );
            }
        }
    })
    .await;
}

// ---- Guest invitations addressed to whoever leaves ------------------------

/// On every workspace of the team, by account as by a verified address. Not
/// on another team's, not someone else's, and not one to an address they only
/// claim, which their account does not answer for.
#[tokio::test]
async fn leaving_the_team_ends_the_guest_invitations_addressed_to_them() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let elsewhere = fixture(&db, TeamRole::Member).await;
        let second = create_workspace(&db, f.team).await;
        let (theirs, claimed) = ("person@example.test", "claimed@example.test");
        verify(&db, f.person, theirs).await;
        user_emails::ActiveModel {
            id: Set(Uuid::now_v7()),
            user_id: Set(f.person),
            email: Set(claimed.to_owned()),
            is_primary: Set(false),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("the unverified address must insert");

        let mut ended = Vec::new();
        for workspace in [&f.workspace, &second] {
            for (user, email) in [(Some(f.person), None), (None, Some(theirs))] {
                ended.push(guest_invitation_row(&db, workspace, f.captain, user, email).await);
            }
        }
        let unverified = guest_invitation_row(&db, &second, f.captain, None, Some(claimed)).await;
        let other_team = guest_invitation_row(
            &db,
            &elsewhere.workspace,
            elsewhere.captain,
            Some(f.person),
            None,
        )
        .await;
        let someone_elses = send(&db, &f.workspace, f.captain).await;

        leave(&db, &f).await;

        for id in ended {
            assert_cancelled(&db, id).await;
            assert!(accept_guest(&db, (id, f.person)).await.is_err());
        }
        assert_eq!(access(&db, &f).await, Membership::None);
        assert_eq!(
            sent_row(&db, unverified).await.status,
            InvitationStatus::Pending.as_str()
        );
        let accepted = accept_guest(&db, (other_team, f.person)).await;
        assert!(accepted.is_ok(), "got {accepted:?}");
        assert_still_good(&db, &someone_elses).await;
    })
    .await;
}

/// The new decision that brings access back: sent since, to the account and
/// on the very workspace where the departure cancelled one.
#[tokio::test]
async fn a_guest_invitation_sent_after_the_departure_admits_them() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let before = guest_invitation_row(&db, &f.workspace, f.captain, Some(f.person), None).await;
        leave(&db, &f).await;

        let since = invite_guest(&db, &f, f.captain)
            .await
            .expect("the place must be free for a new invitation");
        assert!(accept_guest(&db, (before, f.person)).await.is_err());
        assert_eq!(access(&db, &f).await, Membership::None);
        let accepted = accept_guest(&db, (since, f.person)).await;
        assert!(
            matches!(accepted, Ok(Membership::Active(TeamRole::Member))),
            "got {accepted:?}"
        );
    })
    .await;
}

/// The guest invitations on `user`'s own list, as ids.
async fn listed(db: &DatabaseConnection, user: Uuid) -> Vec<Uuid> {
    guest_invitations::list_pending_for_user(db, user)
        .await
        .expect("the list must be readable")
        .into_iter()
        .map(|invitation| invitation.id)
        .collect()
}

/// Refused to `f.person` in every way there is to answer it, and off their
/// list, but not cancelled.
async fn assert_unknown_to_them(db: &DatabaseConnection, f: &Fixture, id: Uuid) {
    let token = generate_opaque_token();
    workspace_invitations::ActiveModel {
        id: Set(id),
        token: Set(token.hash),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the token must be written");
    let before = sent_row(db, id).await;

    assert!(!listed(db, f.person).await.contains(&id));
    assert_no_such_invitation(&accept_guest(db, (id, f.person)).await);
    let by_token = InvitationRef::Token(&token.secret);
    let accepted = guest_invitations::accept(db, by_token, f.person).await;
    assert_no_such_invitation(&accepted.map(|(_, membership)| membership));
    let shown = guest_invitations::preview(db, &token.secret, f.person).await;
    assert!(
        matches!(shown, Err(WorkspaceInvitationError::InvitationNotFound)),
        "got {shown:?}"
    );
    let declined = guest_invitations::decline(db, id, f.person).await;
    assert!(
        matches!(declined, Err(WorkspaceInvitationError::InvitationNotFound)),
        "got {declined:?}"
    );

    assert_eq!(sent_row(db, id).await, before);
    assert_eq!(before.status, InvitationStatus::Pending.as_str());
}

/// The departure cancels what it knows is theirs. An address they verify only
/// afterwards, or a row that comes by another way, is refused on its date, on
/// every workspace of the team. A new invitation is good, and so is one of
/// another team's.
#[tokio::test]
async fn a_guest_invitation_older_than_the_departure_admits_nobody() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let elsewhere = fixture(&db, TeamRole::Member).await;
        let second = create_workspace(&db, f.team).await;
        let address = "later@example.test";
        let older = guest_invitation_row(&db, &f.workspace, f.captain, None, Some(address)).await;
        let older_there = guest_invitation_row(&db, &second, f.captain, None, Some(address)).await;
        let other_team = guest_invitation_row(
            &db,
            &elsewhere.workspace,
            elsewhere.captain,
            None,
            Some(address),
        )
        .await;

        leave(&db, &f).await;
        verify(&db, f.person, address).await;
        // By name too, where the departure would have found it.
        let named = guest_invitation_row(&db, &second, f.captain, Some(f.person), None).await;
        workspace_invitations::ActiveModel {
            id: Set(named),
            created_at: Set((Utc::now() - Duration::hours(1)).into()),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the date must be written");

        for id in [older, older_there, named] {
            assert_unknown_to_them(&db, &f, id).await;
        }
        assert_eq!(access(&db, &f).await, Membership::None);

        assert_eq!(listed(&db, f.person).await, [other_team]);
        let accepted = accept_guest(&db, (other_team, f.person)).await;
        assert!(accepted.is_ok(), "got {accepted:?}");

        let since = guest_invitation_row(&db, &f.workspace, f.captain, Some(f.person), None).await;
        assert_eq!(listed(&db, f.person).await, [since]);
        let accepted = accept_guest(&db, (since, f.person)).await;
        assert!(accepted.is_ok(), "got {accepted:?}");
    })
    .await;
}

// ---- An author barred from the instance -----------------------------------

/// What keeps an account out of the instance, or no longer does.
#[derive(Debug, Clone, Copy, Default)]
struct Bar {
    suspended_since: Option<Duration>,
    suspended_for: Option<Duration>,
    deleted_in: Option<Duration>,
}

/// Every way an account is barred.
fn bars() -> [Bar; 3] {
    let hour = Some(Duration::hours(1));
    [
        Bar {
            suspended_since: hour,
            ..Default::default()
        },
        Bar {
            suspended_since: hour,
            suspended_for: hour,
            ..Default::default()
        },
        Bar {
            deleted_in: Some(Duration::days(30)),
            ..Default::default()
        },
    ]
}

async fn bar(db: &DatabaseConnection, user: Uuid, bar: Bar) {
    let now = Utc::now();
    users::ActiveModel {
        id: Set(user),
        suspended_at: Set(bar.suspended_since.map(|since| (now - since).into())),
        suspended_until: Set(bar.suspended_for.map(|left| (now + left).into())),
        purge_scheduled_at: Set(bar.deleted_in.map(|left| (now + left).into())),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the account must be written");
}

/// Refused without being cancelled, so that it is good again once the author
/// is let back in.
#[tokio::test]
async fn a_guest_invitation_waits_while_its_author_is_barred() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        for state in bars() {
            let sent = send(&db, &f.workspace, f.person).await;
            let other_author = send(&db, &f.workspace, f.member).await;
            bar(&db, f.person, state).await;

            for invitation in [sent.by_name, sent.by_address] {
                let before = sent_row(&db, invitation.0).await;
                assert_no_such_invitation(&accept_guest(&db, invitation).await);
                assert_eq!(sent_row(&db, invitation.0).await, before, "{state:?}");
                assert_eq!(before.status, InvitationStatus::Pending.as_str());
            }
            assert_still_good(&db, &other_author).await;

            bar(&db, f.person, Bar::default()).await;
            assert_still_good(&db, &sent).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_team_invitation_waits_while_its_author_is_barred() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        for state in bars() {
            let (invitee, newcomer) = (create_user(&db).await, create_user(&db).await);
            let named = invitation_row(&db, &f, Some(f.admin), Some(invitee), None).await;
            let link = link(&db, &f, f.admin, TeamRole::Member).await;
            bar(&db, f.admin, state).await;

            let what = format!("{state:?}");
            assert_unknown(
                team_service::accept_invitation_by_id(&db, named, invitee).await,
                &what,
            );
            assert_unknown(
                team_service::accept_invitation_by_token(&db, &link, newcomer).await,
                &what,
            );
            let preview = team_service::preview_invitation(&db, &link, newcomer).await;
            assert!(
                matches!(preview, Err(TeamError::InvitationNotFound)),
                "{what}"
            );

            bar(&db, f.admin, Bar::default()).await;
            team_service::preview_invitation(&db, &link, newcomer)
                .await
                .expect("the link is shown again");
            team_service::accept_invitation_by_id(&db, named, invitee)
                .await
                .expect("the named invitation is good again");
            team_service::accept_invitation_by_token(&db, &link, newcomer)
                .await
                .expect("and so is the link");
        }
    })
    .await;
}

/// Off the invitee's lists, which the counts and the badges are made from,
/// and back on them once the author is let back in. The lists the team
/// manages its invitations from show them all along.
#[tokio::test]
async fn an_invitee_does_not_see_the_invitations_of_a_barred_author() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Admin).await;
        let address = "invitee@example.test";
        let invitee = create_user(&db).await;
        verify(&db, invitee, address).await;
        let second = create_workspace(&db, f.team).await;
        let third = create_workspace(&db, f.team).await;

        let guest = [
            guest_invitation_row(&db, &f.workspace, f.person, Some(invitee), None).await,
            guest_invitation_row(&db, &second, f.person, None, Some(address)).await,
        ];
        let guest_by_another =
            guest_invitation_row(&db, &third, f.captain, Some(invitee), None).await;
        let team = [
            invitation_row(&db, &f, Some(f.person), Some(invitee), None).await,
            invitation_row(&db, &f, Some(f.person), None, Some(address)).await,
        ];
        let elsewhere = fixture(&db, TeamRole::Member).await;
        let team_by_another = invitation_row(
            &db,
            &elsewhere,
            Some(elsewhere.captain),
            Some(invitee),
            None,
        )
        .await;

        let guest_list = async || listed(&db, invitee).await;
        let team_list = async || -> Vec<Uuid> {
            team_service::list_pending_invitations_for_user(&db, invitee)
                .await
                .expect("the list must be readable")
                .into_iter()
                .map(|invitation| invitation.id)
                .collect()
        };
        let managed = async || {
            let mut guest = Vec::new();
            for workspace in [&f.workspace, &second, &third] {
                guest.extend(
                    guest_invitations::list_invitations(&db, workspace, f.captain)
                        .await
                        .expect("the list must be readable")
                        .into_iter()
                        .map(|row| (row.id, row.status)),
                );
            }
            let team: Vec<Uuid> = team_service::list_active_invitations(&db, f.team)
                .await
                .expect("the list must be readable")
                .into_iter()
                .map(|row| row.id)
                .collect();
            (guest, team)
        };

        let (all_guest, all_team, all_managed) =
            (guest_list().await, team_list().await, managed().await);
        assert_eq!(all_guest, [guest[0], guest[1], guest_by_another]);
        assert_eq!(all_team, [team[0], team[1], team_by_another]);
        assert_eq!((all_managed.0.len(), all_managed.1.len()), (3, 2));

        for state in bars() {
            bar(&db, f.person, state).await;
            assert_eq!(guest_list().await, [guest_by_another], "{state:?}");
            assert_eq!(team_list().await, [team_by_another], "{state:?}");
            assert_eq!(managed().await, all_managed, "{state:?}");

            bar(&db, f.person, Bar::default()).await;
            assert_eq!(guest_list().await, all_guest, "{state:?}");
            assert_eq!(team_list().await, all_team, "{state:?}");
        }
    })
    .await;
}

/// A suspension with an end is over by itself: nothing clears the account.
#[tokio::test]
async fn a_suspension_past_its_end_bars_no_invitation() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Admin).await;
        let sent = send(&db, &f.workspace, f.person).await;
        let link = link(&db, &f, f.person, TeamRole::Member).await;
        bar(
            &db,
            f.person,
            Bar {
                suspended_since: Some(Duration::hours(2)),
                suspended_for: Some(Duration::hours(-1)),
                deleted_in: None,
            },
        )
        .await;

        assert_still_good(&db, &sent).await;
        let newcomer = create_user(&db).await;
        team_service::accept_invitation_by_token(&db, &link, newcomer)
            .await
            .expect("the link must be good");
    })
    .await;
}

// ---- Races ----------------------------------------------------------------

/// Holds the person's membership row, as any write to their access does
/// first.
async fn hold_member(gate: &DatabaseTransaction, f: &Fixture, user: Uuid) {
    team_members::Entity::find_by_id((f.team, user))
        .lock_exclusive()
        .one(gate)
        .await
        .expect("the lock must be granted")
        .expect("the member must be there");
}

type Task<T> = tokio::task::JoinHandle<T>;

fn spawn_departure(
    db: &DatabaseConnection,
    f: &Arc<Fixture>,
    user: Uuid,
) -> Task<Result<(), TeamError>> {
    let (db, team) = (db.clone(), f.team);
    tokio::spawn(async move { team_service::remove_member(&db, team, user).await })
}

fn spawn_exclusion(db: &DatabaseConnection, f: &Arc<Fixture>) -> Task<Result<(), WorkspaceError>> {
    let (db, f) = (db.clone(), Arc::clone(f));
    tokio::spawn(async move {
        workspace_service::write_member(
            &db,
            f.workspace.id,
            f.captain,
            f.person,
            MemberWrite::Exclude,
        )
        .await
    })
}

fn spawn_accept(
    db: &DatabaseConnection,
    invitation: Uuid,
    user: Uuid,
) -> Task<Result<TeamResponse, TeamError>> {
    let db = db.clone();
    tokio::spawn(async move { team_service::accept_invitation_by_id(&db, invitation, user).await })
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exclusion_landing_before_the_departure_is_kept() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        let gate = db.begin().await.expect("begin");
        let holder = backend_pid(&gate).await;
        hold_member(&gate, &f, f.person).await;

        let exclusion = spawn_exclusion(&db, &f);
        wait_for_blocked(&db, holder, 1).await;
        let departure = spawn_departure(&db, &f, f.person);
        wait_for_blocked(&db, holder, 2).await;
        gate.commit().await.expect("commit");

        exclusion
            .await
            .expect("no panic")
            .expect("the exclusion came first");
        departure
            .await
            .expect("no panic")
            .expect("the departure follows it");
        assert_eq!(own_row(&db, &f).await, None);
        assert_eq!(kept(&db, &f).await.as_deref(), Some("excluded"));
        assert_eq!(access(&db, &f).await, Membership::None);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exclusion_landing_after_the_departure_finds_no_member() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        let gate = db.begin().await.expect("begin");
        let holder = backend_pid(&gate).await;
        hold_member(&gate, &f, f.person).await;

        let departure = spawn_departure(&db, &f, f.person);
        wait_for_blocked(&db, holder, 1).await;
        let exclusion = spawn_exclusion(&db, &f);
        wait_for_blocked(&db, holder, 2).await;
        gate.commit().await.expect("commit");

        departure
            .await
            .expect("no panic")
            .expect("the departure came first");
        let refused = exclusion.await.expect("no panic");
        assert!(
            matches!(refused, Err(WorkspaceError::MemberNotFound)),
            "got {refused:?}"
        );
        assert_eq!(own_row(&db, &f).await, None, "no row may be left behind");
        assert_eq!(kept(&db, &f).await, None);
        assert_eq!(access(&db, &f).await, Membership::None);
    })
    .await;
}

/// The join reads its invitation as a member who may use it, then waits on
/// its author's account while the departure goes through.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_started_before_the_departure_is_refused() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        write(&db, &f, MemberWrite::Exclude).await;
        let token = link(&db, &f, f.captain, TeamRole::Member).await;
        let gate = db.begin().await.expect("begin");
        let holder = backend_pid(&gate).await;
        users::Entity::find_by_id(f.captain)
            .lock_exclusive()
            .one(&gate)
            .await
            .expect("the lock must be granted");

        let (other, person) = (db.clone(), f.person);
        let join = tokio::spawn(async move {
            team_service::accept_invitation_by_token(&other, &token, person).await
        });
        wait_for_blocked(&db, holder, 1).await;
        leave(&db, &f).await;
        gate.commit().await.expect("commit");

        assert_unknown(join.await.expect("no panic"), "a link read before leaving");
        assert!(!on_team(&db, &f).await);
        assert_eq!(kept(&db, &f).await.as_deref(), Some("excluded"));
    })
    .await;
}

/// Dated when it happens, not when its transaction began: an invitation sent
/// while it waited is older than it, to the team as to one of its workspaces.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_sent_while_the_departure_waited_is_older() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        let gate = db.begin().await.expect("begin");
        let holder = backend_pid(&gate).await;
        hold_member(&gate, &f, f.person).await;
        let departure = spawn_departure(&db, &f, f.person);
        wait_for_blocked(&db, holder, 1).await;

        let address = Some("p@example.test");
        let sent = invitation_row(&db, &f, Some(f.captain), None, address).await;
        let as_guest = guest_invitation_row(&db, &f.workspace, f.captain, None, address).await;
        gate.commit().await.expect("commit");
        departure
            .await
            .expect("no panic")
            .expect("the departure must succeed");
        verify(&db, f.person, "p@example.test").await;

        assert_unknown(
            team_service::accept_invitation_by_id(&db, sent, f.person).await,
            "an invitation sent before the departure landed",
        );
        assert_no_such_invitation(&accept_guest(&db, (as_guest, f.person)).await);
    })
    .await;
}

/// Departures and returns run one at a time on a team. The lock held here is
/// one a mere reference to the team does not wait on.
async fn hold_team(db: &DatabaseConnection, f: &Fixture) -> (DatabaseTransaction, i32) {
    let gate = db.begin().await.expect("begin");
    let holder = backend_pid(&gate).await;
    teams::Entity::find_by_id(f.team)
        .lock_shared()
        .one(&gate)
        .await
        .expect("the lock must be granted");
    (gate, holder)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_departure_waits_for_the_team_row() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        let (gate, holder) = hold_team(&db, &f).await;

        let departure = spawn_departure(&db, &f, f.person);
        wait_for_blocked(&db, holder, 1).await;
        gate.commit().await.expect("commit");

        departure
            .await
            .expect("no panic")
            .expect("the departure must go through afterwards");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_join_waits_for_the_team_row() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        leave(&db, &f).await;
        let invitation = named(&db, &f, f.captain, TeamRole::Member).await;
        let (gate, holder) = hold_team(&db, &f).await;

        let join = spawn_accept(&db, invitation, f.person);
        wait_for_blocked(&db, holder, 1).await;
        gate.commit().await.expect("commit");

        join.await
            .expect("no panic")
            .expect("the return must go through afterwards");
    })
    .await;
}

/// An account deletion holds the account, then deletes its memberships by
/// cascade. A change to a membership waiting on that account must not hold
/// it, or the two wait on each other.
async fn finds_the_account_gone(
    db: &DatabaseConnection,
    f: &Fixture,
    change: impl Future<Output = Result<(), TeamError>> + Send + 'static,
) {
    let deletion = db.begin().await.expect("begin");
    let holder = backend_pid(&deletion).await;
    users::Entity::find_by_id(f.person)
        .lock_exclusive()
        .one(&deletion)
        .await
        .expect("the lock must be granted");

    let change = tokio::spawn(change);
    wait_for_blocked(db, holder, 1).await;
    users::Entity::delete_by_id(f.person)
        .exec(&deletion)
        .await
        .expect("the deletion must not wait on what waits on it");
    deletion.commit().await.expect("commit");

    let gone = change.await.expect("no panic");
    assert!(
        matches!(gone, Err(TeamError::MemberNotFound)),
        "got {gone:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_departure_waiting_on_the_account_holds_no_member_row() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Admin).await;
        let (other, team, person) = (db.clone(), f.team, f.person);
        finds_the_account_gone(&db, &f, async move {
            team_service::remove_member(&other, team, person).await
        })
        .await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_demotion_waiting_on_the_account_holds_no_member_row() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Admin).await;
        link(&db, &f, f.person, TeamRole::Member).await;
        let (other, team, person) = (db.clone(), f.team, f.person);
        finds_the_account_gone(&db, &f, async move {
            team_service::change_member_role(&other, team, person, TeamRole::Viewer)
                .await
                .map(|_| ())
        })
        .await;
    })
    .await;
}

/// Holds the workspace as its deletion does before the cascade reaches the
/// rows that refer to it.
async fn deleting_the_workspace(
    db: &DatabaseConnection,
    f: &Fixture,
) -> (DatabaseTransaction, i32) {
    let deletion = db.begin().await.expect("begin");
    let holder = backend_pid(&deletion).await;
    workspaces::Entity::find_by_id(f.workspace.id)
        .lock_exclusive()
        .one(&deletion)
        .await
        .expect("the lock must be granted");
    (deletion, holder)
}

async fn finish_deleting(deletion: DatabaseTransaction, f: &Fixture) {
    workspaces::Entity::delete_by_id(f.workspace.id)
        .exec(&deletion)
        .await
        .expect("the deletion must not wait on what waits on it");
    deletion.commit().await.expect("commit");
}

/// Neither a deadlock nor a reference to a workspace that is gone: the
/// departure waits before it touches a row of that workspace, then goes on
/// without it, and keeps what concerns the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_departure_beside_a_workspace_deletion_goes_through() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        let other = create_workspace(&db, f.team).await;
        write(&db, &f, MemberWrite::Exclude).await;
        workspace_service::exclude_member(&db, other.id, f.person)
            .await
            .expect("the exclusion must be written");
        let (deletion, holder) = deleting_the_workspace(&db, &f).await;

        let departure = spawn_departure(&db, &f, f.person);
        wait_for_blocked(&db, holder, 1).await;
        finish_deleting(deletion, &f).await;

        departure
            .await
            .expect("no panic")
            .expect("the departure must go through");
        let kept = departed_workspace_restrictions::Entity::find()
            .all(&db)
            .await
            .expect("the lookup must succeed");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].workspace_id, other.id);
    })
    .await;
}

/// The same for a return, off the workspace or a guest of it. The deletion
/// has already reached what the departure kept, the first thing its cascade
/// finds, when the return begins.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_beside_a_workspace_deletion_goes_through() {
    in_scratch_database(|db| async move {
        for guest in [false, true] {
            let f = Arc::new(fixture(&db, TeamRole::Member).await);
            write(&db, &f, MemberWrite::SetRole(TeamRole::Viewer)).await;
            leave(&db, &f).await;
            if guest {
                workspace_service::set_member_override(
                    &db,
                    f.workspace.id,
                    f.person,
                    TeamRole::Viewer,
                    true,
                )
                .await
                .expect("the guest must be admitted");
            }
            let invitation = named(&db, &f, f.captain, TeamRole::Member).await;
            let (deletion, holder) = deleting_the_workspace(&db, &f).await;
            departed_workspace_restrictions::Entity::find_by_id((f.workspace.id, f.person))
                .lock_exclusive()
                .one(&deletion)
                .await
                .expect("the lock must be granted");

            let join = spawn_accept(&db, invitation, f.person);
            wait_for_blocked(&db, holder, 1).await;
            finish_deleting(deletion, &f).await;

            join.await
                .expect("no panic")
                .expect("the return must go through");
            assert!(on_team(&db, &f).await);
            assert!(!departed(&db, &f).await);
        }
    })
    .await;
}

/// A team's deletion takes the team first, as a departure and a return do.
#[tokio::test(flavor = "multi_thread")]
async fn a_departure_and_a_return_beside_the_teams_deletion_find_nothing() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        write(&db, &f, MemberWrite::Exclude).await;
        leave(&db, &f).await;
        let invitation = named(&db, &f, f.captain, TeamRole::Member).await;
        let deletion = db.begin().await.expect("begin");
        let holder = backend_pid(&deletion).await;
        teams::Entity::find_by_id(f.team)
            .lock_exclusive()
            .one(&deletion)
            .await
            .expect("the lock must be granted");

        let departure = spawn_departure(&db, &f, f.member);
        wait_for_blocked(&db, holder, 1).await;
        let join = spawn_accept(&db, invitation, f.person);
        wait_for_blocked(&db, holder, 2).await;
        teams::Entity::delete_by_id(f.team)
            .exec(&deletion)
            .await
            .expect("the deletion must not wait on what waits on it");
        deletion.commit().await.expect("commit");

        let departure = departure.await.expect("no panic");
        assert!(
            matches!(departure, Err(TeamError::MemberNotFound)),
            "got {departure:?}"
        );
        assert_unknown(
            join.await.expect("no panic"),
            "an invitation to a team gone",
        );
    })
    .await;
}

/// An Admin inviting while being demoted: either the invitation is written
/// first and goes with the role, or the role is gone and it is refused.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_does_not_outlive_a_demotion_beside_it() {
    in_scratch_database(|db| async move {
        for invitation_first in [false, true] {
            let f = Arc::new(fixture(&db, TeamRole::Member).await);
            let gate = db.begin().await.expect("begin");
            let holder = backend_pid(&gate).await;
            hold_member(&gate, &f, f.admin).await;

            let spawn_issue = || {
                let (db, f) = (db.clone(), Arc::clone(&f));
                tokio::spawn(async move { issue(&db, &f, f.admin, TeamRole::Admin, None).await })
            };
            let spawn_demotion = || {
                let (db, f) = (db.clone(), Arc::clone(&f));
                tokio::spawn(async move {
                    team_service::change_member_role(&db, f.team, f.admin, TeamRole::Member).await
                })
            };
            let (issued, demoted) = if invitation_first {
                let issued = spawn_issue();
                wait_for_blocked(&db, holder, 1).await;
                (issued, spawn_demotion())
            } else {
                let demoted = spawn_demotion();
                wait_for_blocked(&db, holder, 1).await;
                (spawn_issue(), demoted)
            };
            wait_for_blocked(&db, holder, 2).await;
            gate.commit().await.expect("commit");

            demoted
                .await
                .expect("no panic")
                .expect("the demotion must succeed");
            let issued = issued.await.expect("no panic");
            if !invitation_first {
                assert!(
                    matches!(issued, Err(TeamError::InsufficientRole)),
                    "got {issued:?}"
                );
            }
            assert_eq!(invitations_by(&db, &f, f.admin).await, 0);
        }
    })
    .await;
}

/// Accepting a guest invitation while leaving the team, both waiting for the
/// invitation. Whichever has it first, it admits nobody: they are on the team
/// until the departure lands, and the departure cancels it.
#[tokio::test(flavor = "multi_thread")]
async fn a_guest_acceptance_beside_their_own_departure_admits_nobody() {
    in_scratch_database(|db| async move {
        for departure_first in [true, false] {
            let f = Arc::new(fixture(&db, TeamRole::Member).await);
            let id = guest_invitation_row(&db, &f.workspace, f.captain, Some(f.person), None).await;
            let gate = db.begin().await.expect("begin");
            let holder = backend_pid(&gate).await;
            workspace_invitations::Entity::find_by_id(id)
                .lock_exclusive()
                .one(&gate)
                .await
                .expect("the lock must be granted");

            let (departure, accept) = if departure_first {
                let departure = spawn_departure(&db, &f, f.person);
                wait_for_blocked(&db, holder, 1).await;
                (departure, spawn_guest_accept(&db, (id, f.person)))
            } else {
                let accept = spawn_guest_accept(&db, (id, f.person));
                wait_for_blocked(&db, holder, 1).await;
                (spawn_departure(&db, &f, f.person), accept)
            };
            wait_for_blocked(&db, holder, 2).await;
            gate.commit().await.expect("commit");

            departure
                .await
                .expect("no panic")
                .expect("the departure must succeed");
            let refused = accept.await.expect("no panic");
            if departure_first {
                assert!(
                    matches!(refused, Err(WorkspaceInvitationError::NotPending)),
                    "got {refused:?}"
                );
            } else {
                assert!(
                    matches!(refused, Err(WorkspaceInvitationError::AlreadyMember)),
                    "got {refused:?}"
                );
            }
            assert_cancelled(&db, id).await;
            assert_eq!(access(&db, &f).await, Membership::None);
        }
    })
    .await;
}

/// An address verified while they leave: too late for the departure to cancel
/// what was sent there, and early enough for the acceptance to find it theirs.
/// The departure lands between the acceptance's reading of the invitation and
/// its look at the team.
#[tokio::test(flavor = "multi_thread")]
async fn a_guest_acceptance_reading_an_older_invitation_sees_the_departure() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let address = "meanwhile@example.test";
        let id = guest_invitation_row(&db, &f.workspace, f.captain, None, Some(address)).await;
        verify(&db, f.person, address).await;

        // The departure as it stands once it has cancelled what it found.
        let departure = db.begin().await.expect("begin");
        let holder = backend_pid(&departure).await;
        team_members::Entity::delete_by_id((f.team, f.person))
            .exec(&departure)
            .await
            .expect("the member must go");
        team_departures::ActiveModel {
            team_id: Set(f.team),
            user_id: Set(f.person),
            ..Default::default()
        }
        .insert(&departure)
        .await
        .expect("the departure must insert");
        workspace_invitations::Entity::find_by_id(id)
            .lock_exclusive()
            .one(&departure)
            .await
            .expect("the lock must be granted");

        let accept = spawn_guest_accept(&db, (id, f.person));
        wait_for_blocked(&db, holder, 1).await;
        departure.commit().await.expect("commit");

        assert_no_such_invitation(&accept.await.expect("no panic"));
        assert_eq!(access(&db, &f).await, Membership::None);
    })
    .await;
}

/// The other way round: they return to the team between the acceptance's
/// checks and its write, and their own row is there first.
#[tokio::test(flavor = "multi_thread")]
async fn a_guest_acceptance_beside_the_return_finds_a_member() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        leave(&db, &f).await;
        let invitation =
            guest_invitation_row(&db, &f.workspace, f.captain, Some(f.person), None).await;
        let returning = db.begin().await.expect("begin");
        let holder = backend_pid(&returning).await;
        workspace_members::ActiveModel {
            workspace_id: Set(f.workspace.id),
            user_id: Set(f.person),
            role: Set(Some("viewer".to_owned())),
            is_guest: Set(false),
            ..Default::default()
        }
        .insert(&returning)
        .await
        .expect("the returning member's row must insert");

        let (other, person) = (db.clone(), f.person);
        let accept = tokio::spawn(async move {
            guest_invitations::accept(&other, InvitationRef::Id(invitation), person)
                .await
                .map(|(_, membership)| membership)
        });
        wait_for_blocked(&db, holder, 1).await;
        returning.commit().await.expect("commit");

        let refused = accept.await.expect("no panic");
        assert!(
            matches!(refused, Err(WorkspaceInvitationError::AlreadyMember)),
            "got {refused:?}"
        );
    })
    .await;
}

fn spawn_guest_accept(
    db: &DatabaseConnection,
    invitation: (Uuid, Uuid),
) -> Task<Result<Membership, WorkspaceInvitationError>> {
    let db = db.clone();
    tokio::spawn(async move { accept_guest(&db, invitation).await })
}

/// A guest accepting while the author leaves the team, both waiting for the
/// invitation: whichever has it first decides. The acceptance that comes
/// second finds no invitation, the one that comes first admits the guest.
#[tokio::test(flavor = "multi_thread")]
async fn a_guest_acceptance_beside_the_authors_departure() {
    in_scratch_database(|db| async move {
        for departure_first in [true, false] {
            let f = Arc::new(fixture(&db, TeamRole::Member).await);
            let sent = send(&db, &f.workspace, f.person).await;
            let gate = db.begin().await.expect("begin");
            let holder = backend_pid(&gate).await;
            workspace_invitations::Entity::find_by_id(sent.by_name.0)
                .lock_exclusive()
                .one(&gate)
                .await
                .expect("the lock must be granted");

            let (departure, accept) = if departure_first {
                let departure = spawn_departure(&db, &f, f.person);
                wait_for_blocked(&db, holder, 1).await;
                (departure, spawn_guest_accept(&db, sent.by_name))
            } else {
                let accept = spawn_guest_accept(&db, sent.by_name);
                wait_for_blocked(&db, holder, 1).await;
                (spawn_departure(&db, &f, f.person), accept)
            };
            wait_for_blocked(&db, holder, 2).await;
            gate.commit().await.expect("commit");

            departure
                .await
                .expect("no panic")
                .expect("the departure must succeed");
            let accepted = accept.await.expect("no panic");
            let row = sent_row(&db, sent.by_name.0).await;
            if departure_first {
                assert_no_such_invitation(&accepted);
                assert_eq!(row.status, InvitationStatus::Cancelled.as_str());
            } else {
                assert!(
                    matches!(accepted, Ok(Membership::Active(TeamRole::Member))),
                    "got {accepted:?}"
                );
                assert_eq!(row.status, InvitationStatus::Accepted.as_str());
            }
        }
    })
    .await;
}

/// The same beside an exclusion, which holds the workspace: the acceptance
/// waits there, and reads the invitation once the exclusion is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_guest_acceptance_behind_the_authors_exclusion_finds_nothing() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        let sent = send(&db, &f.workspace, f.person).await;
        let gate = db.begin().await.expect("begin");
        let holder = backend_pid(&gate).await;
        hold_member(&gate, &f, f.person).await;

        let exclusion = spawn_exclusion(&db, &f);
        wait_for_blocked(&db, holder, 1).await;
        let accept = spawn_guest_accept(&db, sent.by_name);
        wait_for_blocked(&db, holder, 2).await;
        gate.commit().await.expect("commit");

        exclusion
            .await
            .expect("no panic")
            .expect("the exclusion must succeed");
        assert_no_such_invitation(&accept.await.expect("no panic"));
    })
    .await;
}

/// A Member inviting while losing the role: either the invitation is written
/// first and ends with the role, or the role is gone and it is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_guest_invitation_does_not_outlive_a_demotion_beside_it() {
    in_scratch_database(|db| async move {
        for invitation_first in [false, true] {
            let mut f = fixture(&db, TeamRole::Member).await;
            f.person = create_user(&db).await;
            let f = Arc::new(f);
            let gate = db.begin().await.expect("begin");
            let holder = backend_pid(&gate).await;
            hold_member(&gate, &f, f.member).await;

            let spawn_invite = || {
                let (db, f) = (db.clone(), Arc::clone(&f));
                tokio::spawn(async move { invite_guest(&db, &f, f.member).await })
            };
            let spawn_demotion = || {
                let (db, f) = (db.clone(), Arc::clone(&f));
                tokio::spawn(async move {
                    team_service::change_member_role(&db, f.team, f.member, TeamRole::Viewer).await
                })
            };
            let (invited, demoted) = if invitation_first {
                let invited = spawn_invite();
                wait_for_blocked(&db, holder, 1).await;
                (invited, spawn_demotion())
            } else {
                let demoted = spawn_demotion();
                wait_for_blocked(&db, holder, 1).await;
                (spawn_invite(), demoted)
            };
            wait_for_blocked(&db, holder, 2).await;
            gate.commit().await.expect("commit");

            demoted
                .await
                .expect("no panic")
                .expect("the demotion must succeed");
            match invited.await.expect("no panic") {
                Ok(id) => {
                    assert!(invitation_first, "the role was gone");
                    let row = sent_row(&db, id).await;
                    assert_eq!(row.status, InvitationStatus::Cancelled.as_str());
                }
                Err(refused) => {
                    assert!(!invitation_first, "the role was still there");
                    assert!(
                        matches!(
                            refused,
                            WorkspaceInvitationError::Workspace(WorkspaceError::InsufficientRole)
                        ),
                        "got {refused:?}"
                    );
                }
            }
        }
    })
    .await;
}

/// A demotion waits for a workspace being deleted before it touches the
/// invitations to it, which go by cascade, and goes on with the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_demotion_beside_a_workspace_deletion_ends_what_is_left() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        let second = create_workspace(&db, f.team).await;
        send(&db, &f.workspace, f.person).await;
        let left = send(&db, &second, f.person).await;
        let (deletion, holder) = deleting_the_workspace(&db, &f).await;

        let (other, team, person) = (db.clone(), f.team, f.person);
        let demotion = tokio::spawn(async move {
            team_service::change_member_role(&other, team, person, TeamRole::Viewer).await
        });
        wait_for_blocked(&db, holder, 1).await;
        finish_deleting(deletion, &f).await;

        demotion
            .await
            .expect("no panic")
            .expect("the demotion must go through");
        assert_ended(&db, &left).await;
    })
    .await;
}

/// An account being deleted, with what refers to it, while `change` runs: the
/// change waits on the account before it holds anything the deletion needs,
/// or the two wait on each other.
async fn beside_the_deletion_of<T: Send + 'static>(
    db: &DatabaseConnection,
    account: Uuid,
    change: impl Future<Output = T> + Send + 'static,
) -> T {
    let deletion = db.begin().await.expect("begin");
    let holder = backend_pid(&deletion).await;
    users::Entity::find_by_id(account)
        .lock_exclusive()
        .one(&deletion)
        .await
        .expect("the lock must be granted");

    let change = tokio::spawn(change);
    wait_for_blocked(db, holder, 1).await;
    users::Entity::delete_by_id(account)
        .exec(&deletion)
        .await
        .expect("the deletion must not wait on what waits on it");
    deletion.commit().await.expect("commit");
    change.await.expect("no panic")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guest_acceptance_beside_the_deletion_of_its_author_finds_nothing() {
    in_scratch_database(|db| async move {
        let f = fixture(&db, TeamRole::Member).await;
        let sent = send(&db, &f.workspace, f.person).await;
        let other = db.clone();
        let accepted = beside_the_deletion_of(&db, f.person, async move {
            accept_guest(&other, sent.by_name).await
        })
        .await;
        assert_no_such_invitation(&accepted);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guest_invitation_beside_the_deletion_of_its_author_is_refused() {
    in_scratch_database(|db| async move {
        let mut f = fixture(&db, TeamRole::Member).await;
        let author = f.person;
        f.person = create_user(&db).await;
        let other = db.clone();
        let refused = beside_the_deletion_of(&db, author, async move {
            invite_guest(&other, &f, author).await
        })
        .await;
        assert!(
            matches!(
                refused,
                Err(WorkspaceInvitationError::Workspace(
                    WorkspaceError::InsufficientRole
                ))
            ),
            "got {refused:?}"
        );
    })
    .await;
}

/// Someone leaving while the account of a person they invited is deleted. The
/// two rows are written in the reverse order of their workspaces, the order a
/// cascade alone would take them in: the deletion takes them workspace by
/// workspace first, as the departure does, or each would hold what the other
/// waits for.
#[tokio::test(flavor = "multi_thread")]
async fn a_departure_beside_the_deletion_of_their_invitee_goes_through() {
    in_scratch_database(|db| async move {
        let f = Arc::new(fixture(&db, TeamRole::Member).await);
        let second = create_workspace(&db, f.team).await;
        let invitee = create_user(&db).await;
        guest_invitation_row(&db, &second, f.person, Some(invitee), None).await;
        let first = guest_invitation_row(&db, &f.workspace, f.person, Some(invitee), None).await;
        let gate = db.begin().await.expect("begin");
        let holder = backend_pid(&gate).await;
        workspace_invitations::Entity::find_by_id(first)
            .lock_exclusive()
            .one(&gate)
            .await
            .expect("the lock must be granted");

        let departure = spawn_departure(&db, &f, f.person);
        wait_for_blocked(&db, holder, 1).await;
        let other = db.clone();
        let deletion = tokio::spawn(async move { purge(&other, invitee).await });
        wait_for_blocked(&db, holder, 2).await;
        gate.commit().await.expect("commit");

        departure
            .await
            .expect("no panic")
            .expect("the departure must succeed");
        deletion.await.expect("the deletion must succeed");
    })
    .await;
}

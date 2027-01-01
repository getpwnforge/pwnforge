//! The arrival of a guest in the feed of the workspace: one `member.joined`,
//! written with the acceptance or not at all, naming by id alone who came, with
//! which role, and who invited them. Then what the deletion of either account
//! takes out of it.
//!
//! Each works in a throwaway database: a purge deletes every account past its
//! deadline, and one test forbids the feed a line. The services come from
//! `test_env`.

use chrono::{DateTime, Duration, Utc};
use domain::dto::team::TeamRole;
use domain::dto::workspace::{GuestRole, InvitationStatus, Membership};
use domain::entities::{
    activity_log, categories, challenges, team_invitations, team_members, teams, user_emails,
    users, workspace_invitations, workspace_members, workspaces,
};
use migration::MigratorTrait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionTrait,
};
use serde_json::{Value, json};
use services::activity_service::{self, ActivityEvent};
use services::admin_service::{self, PurgeOutcome};
use services::background::Shutdown;
use services::storage_service::{ObjectStore, S3Store};
use services::team_service;
use services::token_service::generate_opaque_token;
use services::workspace_invitation_service::{self as invitations, InvitationRef};
use services::workspace_service::{self, MemberWrite};
use uuid::Uuid;

#[path = "common/locks.rs"]
mod locks;
#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/storage.rs"]
mod storage;

use locks::{backend_pid, wait_for_blocked};
use scratch::in_scratch_database;

/// A team, its Captain, the Admin who invites, and a workspace.
struct Fixture {
    team: Uuid,
    captain: Uuid,
    author: Uuid,
    workspace: Uuid,
}

fn store() -> ObjectStore {
    ObjectStore::S3(S3Store::new(&storage::storage_config()))
}

async fn create_user(db: &DatabaseConnection) -> Uuid {
    let id = Uuid::now_v7();
    users::ActiveModel {
        id: Set(id),
        username: Set(format!("u{}", &id.simple().to_string()[1..])),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

/// An account that holds `address` verified.
async fn create_user_with_address(db: &DatabaseConnection, address: &str) -> Uuid {
    let user = create_user(db).await;
    user_emails::ActiveModel {
        id: Set(Uuid::now_v7()),
        user_id: Set(user),
        email: Set(address.to_owned()),
        is_primary: Set(true),
        verified_at: Set(Some(Utc::now().into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture address must insert");
    user
}

async fn add_to_team(db: &DatabaseConnection, team: Uuid, user: Uuid, role: TeamRole) {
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

async fn fixture(db: &DatabaseConnection) -> Fixture {
    migration::Migrator::up(db, None)
        .await
        .expect("migrations must apply");

    let (captain, author) = (create_user(db).await, create_user(db).await);
    let id = Uuid::now_v7();
    let team = teams::ActiveModel {
        id: Set(id),
        slug: Set(format!("arrivals-{}", id.simple())),
        name: Set("Arrivals".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert")
    .id;
    add_to_team(db, team, captain, TeamRole::Captain).await;
    add_to_team(db, team, author, TeamRole::Admin).await;
    let workspace = workspaces::ActiveModel {
        id: Set(id),
        team_id: Set(Some(team)),
        slug: Set(format!("arrivals-{}", id.simple())),
        name: Set("Arrivals".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set("team".to_owned()),
        default_writeup_visibility: Set("draft".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture workspace must insert")
    .id;

    Fixture {
        team,
        captain,
        author,
        workspace,
    }
}

enum Invitee<'a> {
    Account(Uuid),
    Address(&'a str),
}

/// A pending invitation as a Member, written as a row since a mail is of no use
/// here: its id, and the secret its link carries.
async fn invite(
    db: &DatabaseConnection,
    workspace: Uuid,
    author: Uuid,
    invitee: Invitee<'_>,
) -> (Uuid, String) {
    let token = generate_opaque_token();
    let (user, address) = match invitee {
        Invitee::Account(user) => (Some(user), None),
        Invitee::Address(address) => (None, Some(address.to_owned())),
    };
    let id = workspace_invitations::ActiveModel {
        id: Set(Uuid::now_v7()),
        workspace_id: Set(workspace),
        invited_user_id: Set(user),
        invited_email: Set(address),
        role: Set(GuestRole::Member.as_str().to_owned()),
        token: Set(token.hash),
        invited_by: Set(Some(author)),
        expires_at: Set((Utc::now() + Duration::days(7)).into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture invitation must insert")
    .id;
    (id, token.secret)
}

/// Someone new, in `workspace` as a guest of `author`'s.
async fn guest_of(db: &DatabaseConnection, workspace: Uuid, author: Uuid) -> Uuid {
    let guest = create_user(db).await;
    let (id, _) = invite(db, workspace, author, Invitee::Account(guest)).await;
    invitations::accept(db, InvitationRef::Id(id), guest)
        .await
        .expect("the guest must be admitted");
    guest
}

async fn feed(db: &DatabaseConnection, workspace: Uuid) -> Vec<activity_log::Model> {
    activity_log::Entity::find()
        .filter(activity_log::Column::WorkspaceId.eq(workspace))
        .order_by_asc(activity_log::Column::Id)
        .all(db)
        .await
        .expect("the feed must be readable")
}

/// What a deletion can change of a line: its actor, its target, its payload.
type Named = (Option<Uuid>, Option<Uuid>, Value);

async fn named(db: &DatabaseConnection, workspace: Uuid) -> Vec<Named> {
    feed(db, workspace)
        .await
        .into_iter()
        .map(|line| (line.actor_id, line.target_id, line.payload))
        .collect()
}

fn joined(guest: Option<Uuid>, author: Option<Uuid>) -> Named {
    (
        guest,
        guest,
        json!({"role": "member", "invited_by": author}),
    )
}

/// Deletes an account the way its grace period ends.
async fn delete_account(db: &DatabaseConnection, user: Uuid) -> PurgeOutcome {
    users::ActiveModel {
        id: Set(user),
        purge_scheduled_at: Set(Some((Utc::now() - Duration::days(1)).into())),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the deletion must be scheduled");
    admin_service::purge_scheduled_deletions(db, &store(), &Shutdown::never())
        .await
        .expect("the purge pass must run")
}

const DELETED: PurgeOutcome = PurgeOutcome {
    purged: 1,
    failed: 0,
};

/// The one line of the feed, checked against all it must say.
async fn assert_one_arrival(
    db: &DatabaseConnection,
    f: &Fixture,
    guest: Uuid,
    role: GuestRole,
) -> activity_log::Model {
    let mut lines = feed(db, f.workspace).await;
    assert_eq!(lines.len(), 1, "one line for one arrival: {lines:?}");
    let line = lines.remove(0);
    assert_eq!(line.r#type, "member.joined");
    assert_eq!(
        (line.target_type.as_str(), line.target_id),
        ("member", Some(guest))
    );
    assert_eq!(line.actor_id, Some(guest), "the guest is who acted");
    assert_eq!(
        line.payload,
        json!({"role": role.as_str(), "invited_by": f.author})
    );
    line
}

#[tokio::test]
async fn accepting_from_the_list_writes_the_arrival_once() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let guest = create_user(&db).await;
        let (id, _) = invite(&db, f.workspace, f.author, Invitee::Account(guest)).await;

        invitations::accept(&db, InvitationRef::Id(id), guest)
            .await
            .expect("the invitee may accept");
        assert_one_arrival(&db, &f, guest, GuestRole::Member).await;

        invitations::accept(&db, InvitationRef::Id(id), guest)
            .await
            .expect_err("it is answered already");
        assert_one_arrival(&db, &f, guest, GuestRole::Member).await;
    })
    .await;
}

/// Every guest and viewer reads the feed, and an address is for its owner and
/// whoever typed it.
#[tokio::test]
async fn accepting_by_the_link_of_a_mail_writes_the_arrival_without_the_address() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let address = "someone.private@example.test";
        let guest = create_user_with_address(&db, address).await;
        let (id, secret) = invite(&db, f.workspace, f.author, Invitee::Address(address)).await;

        invitations::accept(&db, InvitationRef::Token(&secret), guest)
            .await
            .expect("the invitee may accept");

        let line = assert_one_arrival(&db, &f, guest, GuestRole::Member).await;
        let whole = format!("{line:?}");
        for absent in ["@", "someone.private", &id.to_string(), &secret] {
            assert!(!whole.contains(absent), "{absent} in {whole}");
        }
    })
    .await;
}

/// Invited as a Member, held to Viewer by what they left the team with.
#[tokio::test]
async fn the_arrival_has_the_role_obtained_and_not_the_one_offered() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let person = create_user(&db).await;
        add_to_team(&db, f.team, person, TeamRole::Member).await;
        let held = MemberWrite::SetRole(TeamRole::Viewer);
        workspace_service::write_member(&db, f.workspace, f.captain, person, held)
            .await
            .expect("the Captain may lower a role");
        team_service::remove_member(&db, f.team, person)
            .await
            .expect("the departure must succeed");
        let (id, _) = invite(&db, f.workspace, f.author, Invitee::Account(person)).await;

        let (_, membership) = invitations::accept(&db, InvitationRef::Id(id), person)
            .await
            .expect("a kept role does not refuse the acceptance");

        assert_eq!(membership, Membership::Active(TeamRole::Viewer));
        assert_one_arrival(&db, &f, person, GuestRole::Viewer).await;
    })
    .await;
}

/// It is about every workspace of the team, and about none in particular.
#[tokio::test]
async fn joining_the_team_writes_nothing_in_the_feed() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let person = create_user(&db).await;
        let invitation = team_invitations::ActiveModel {
            id: Set(Uuid::now_v7()),
            team_id: Set(f.team),
            created_by: Set(Some(f.captain)),
            default_role: Set(TeamRole::Member.as_str().to_owned()),
            invited_user_id: Set(Some(person)),
            max_uses: Set(Some(1)),
            expires_at: Set((Utc::now() + Duration::days(7)).into()),
            token: Set(generate_opaque_token().hash),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("the fixture invitation must insert")
        .id;

        team_service::accept_invitation_by_id(&db, invitation, person)
            .await
            .expect("the invitee may accept");

        assert_eq!(feed(&db, f.workspace).await, []);
    })
    .await;
}

/// No guest without their line: the feed refusing it takes back the admission
/// and the answer, the address of the invitation included.
#[tokio::test]
async fn a_feed_that_refuses_the_line_undoes_the_arrival() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let address = "undone@example.test";
        let guest = create_user_with_address(&db, address).await;
        let (id, _) = invite(&db, f.workspace, f.author, Invitee::Address(address)).await;
        db.execute_unprepared(
            "ALTER TABLE activity_log \
             ADD CONSTRAINT refused_by_the_test CHECK (type <> 'member.joined')",
        )
        .await
        .expect("the constraint must be added");

        let error = invitations::accept(&db, InvitationRef::Id(id), guest)
            .await
            .expect_err("the line is refused");

        assert!(
            format!("{error:?}").contains("refused_by_the_test"),
            "got {error:?}"
        );
        let admitted = workspace_members::Entity::find_by_id((f.workspace, guest))
            .one(&db)
            .await
            .expect("the lookup must succeed");
        assert_eq!(admitted, None, "nobody came in");
        let invitation = workspace_invitations::Entity::find_by_id(id)
            .one(&db)
            .await
            .expect("the lookup must succeed")
            .expect("the invitation is still there");
        assert_eq!(invitation.status, InvitationStatus::Pending.as_str());
        assert_eq!(invitation.invited_email.as_deref(), Some(address));
        assert_eq!(feed(&db, f.workspace).await, []);

        db.execute_unprepared("ALTER TABLE activity_log DROP CONSTRAINT refused_by_the_test")
            .await
            .expect("the constraint must be dropped");
        invitations::accept(&db, InvitationRef::Id(id), guest)
            .await
            .expect("control: nothing else refused it");
    })
    .await;
}

/// The line is dated by the arrival, not by the start of an acceptance that
/// waited: the feed is read in that order.
#[tokio::test]
async fn an_arrival_that_waited_is_dated_after_its_wait() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let guest = create_user(&db).await;
        let (id, _) = invite(&db, f.workspace, f.author, Invitee::Account(guest)).await;

        let txn = db.begin().await.expect("a transaction must open");
        workspaces::Entity::find_by_id(f.workspace)
            .lock_exclusive()
            .one(&txn)
            .await
            .expect("the workspace must lock");
        let accepting = tokio::spawn({
            let db = db.clone();
            async move { invitations::accept(&db, InvitationRef::Id(id), guest).await }
        });
        wait_for_blocked(&db, backend_pid(&txn).await, 1).await;
        let released_at = Utc::now();
        txn.commit().await.expect("the lock must be released");
        accepting
            .await
            .expect("the task must not panic")
            .expect("the invitee may accept");

        let lines = feed(&db, f.workspace).await;
        let at: DateTime<Utc> = lines[0].created_at.into();
        assert!(at >= released_at, "{at} is before {released_at}");
    })
    .await;
}

/// The guest goes, then their author. Each takes out their own id and nothing
/// else: the line stays, with the role, and so do the lines of other people and
/// the other events.
#[tokio::test]
async fn deleting_the_guest_then_the_author_leaves_a_line_that_names_nobody() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let guest = guest_of(&db, f.workspace, f.author).await;
        let same_author = guest_of(&db, f.workspace, f.author).await;
        let other = guest_of(&db, f.workspace, f.captain).await;
        // Another event whose target has the id of the guest, and which names
        // the author under the same key as an arrival: only the type tells it
        // from one.
        let assigned = ActivityEvent::ChallengeAssigned {
            challenge_id: guest,
            user_id: other,
        };
        let txn = db.begin().await.expect("a transaction must open");
        activity_service::record(&txn, f.workspace, other, Utc::now(), &assigned)
            .await
            .expect("the line must insert");
        txn.commit().await.expect("the line must commit");
        let other_event = json!({"user_id": other, "invited_by": f.author});
        activity_log::Entity::update_many()
            .col_expr(
                activity_log::Column::Payload,
                sea_orm::sea_query::Expr::value(other_event.clone()),
            )
            .filter(activity_log::Column::Type.eq("challenge.assigned"))
            .exec(&db)
            .await
            .expect("the payload must change");
        let untouched = (Some(other), Some(guest), other_event);

        assert_eq!(delete_account(&db, guest).await, DELETED);
        assert_eq!(
            named(&db, f.workspace).await,
            [
                joined(None, Some(f.author)),
                joined(Some(same_author), Some(f.author)),
                joined(Some(other), Some(f.captain)),
                untouched.clone(),
            ]
        );

        assert_eq!(delete_account(&db, f.author).await, DELETED);
        assert_eq!(
            named(&db, f.workspace).await,
            [
                joined(None, None),
                joined(Some(same_author), None),
                joined(Some(other), Some(f.captain)),
                untouched,
            ]
        );
    })
    .await;
}

/// The other way round, and on a workspace the author has nothing to do with
/// any more: they left the team, and their guest left the workspace.
#[tokio::test]
async fn deleting_an_author_who_left_still_takes_them_out() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let guest = guest_of(&db, f.workspace, f.author).await;
        workspace_service::write_member(
            &db,
            f.workspace,
            f.captain,
            guest,
            MemberWrite::RemoveGuest,
        )
        .await
        .expect("the guest must be removed");
        team_service::remove_member(&db, f.team, f.author)
            .await
            .expect("the author must leave");
        assert_eq!(
            named(&db, f.workspace).await,
            [joined(Some(guest), Some(f.author))],
            "a departure changes nothing of the line"
        );

        assert_eq!(delete_account(&db, f.author).await, DELETED);
        assert_eq!(named(&db, f.workspace).await, [joined(Some(guest), None)]);
        assert_eq!(delete_account(&db, guest).await, DELETED);
        assert_eq!(named(&db, f.workspace).await, [joined(None, None)]);
    })
    .await;
}

/// An arrival not committed yet when its author's deletion starts. It holds
/// their account, so the deletion waits, and looks for lines only afterwards.
#[tokio::test]
async fn an_arrival_under_way_does_not_escape_the_deletion_of_its_author() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let guest = create_user(&db).await;
        let (id, _) = invite(&db, f.workspace, f.author, Invitee::Account(guest)).await;

        // Stops the acceptance once its line is written and not committed, and
        // nothing else: a deletion that looked too early would go through.
        db.execute_unprepared(
            "CREATE FUNCTION stop_here() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN PERFORM pg_advisory_xact_lock(49); RETURN NULL; END $$; \
             CREATE TRIGGER stop_here AFTER INSERT ON activity_log \
             FOR EACH ROW EXECUTE FUNCTION stop_here()",
        )
        .await
        .expect("the trigger must be created");
        let gate = db.begin().await.expect("a transaction must open");
        gate.execute_unprepared("SELECT pg_advisory_xact_lock(49)")
            .await
            .expect("the gate must close");
        let gate_pid = backend_pid(&gate).await;
        let accepting = tokio::spawn({
            let db = db.clone();
            async move { invitations::accept(&db, InvitationRef::Id(id), guest).await }
        });
        wait_for_blocked(&db, gate_pid, 1).await;
        let deleting = tokio::spawn({
            let db = db.clone();
            async move { delete_account(&db, f.author).await }
        });
        wait_for_blocked(&db, gate_pid, 2).await;
        gate.commit().await.expect("the gate must open");

        accepting
            .await
            .expect("the task must not panic")
            .expect("the acceptance came first");
        assert_eq!(deleting.await.expect("the task must not panic"), DELETED);
        assert_eq!(named(&db, f.workspace).await, [joined(Some(guest), None)]);
    })
    .await;
}

/// The workspace goes while the account of its guest does. Both take the
/// guest's membership before the line of the feed, so one waits for the other;
/// in opposite orders, PostgreSQL would have to kill one.
#[tokio::test]
async fn deleting_a_workspace_and_its_guest_at_once_does_not_deadlock() {
    in_scratch_database(|db| async move {
        let f = fixture(&db).await;
        let guest = guest_of(&db, f.workspace, f.author).await;
        // What the deletion of the workspace reaches between the two.
        categories::Entity::insert(categories::ActiveModel {
            slug: Set("pwn".to_owned()),
            color: Set("rose".to_owned()),
            display_order: Set(20),
        })
        .exec_without_returning(&db)
        .await
        .expect("the fixture category must insert");
        let between = challenges::ActiveModel {
            id: Set(Uuid::now_v7()),
            workspace_id: Set(f.workspace),
            slug: Set("between".to_owned()),
            name: Set("Between".to_owned()),
            category: Set("pwn".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("the fixture challenge must insert")
        .id;

        let gate = db.begin().await.expect("a transaction must open");
        challenges::Entity::find_by_id(between)
            .lock_exclusive()
            .one(&gate)
            .await
            .expect("the challenge must lock");
        let gate_pid = backend_pid(&gate).await;
        let workspace = tokio::spawn({
            let db = db.clone();
            async move { workspace_service::delete_workspace(&db, &store(), f.workspace).await }
        });
        wait_for_blocked(&db, gate_pid, 1).await;
        let account = tokio::spawn({
            let db = db.clone();
            async move { delete_account(&db, guest).await }
        });
        wait_for_blocked(&db, gate_pid, 2).await;
        gate.commit().await.expect("the challenge must be released");

        workspace
            .await
            .expect("the task must not panic")
            .expect("the workspace must go");
        assert_eq!(account.await.expect("the task must not panic"), DELETED);
        assert_eq!(feed(&db, f.workspace).await, []);
    })
    .await;
}

//! `challenge_service` against Postgres: who may do what, the archived and
//! end-of-event rules, the solve state machine, the flag kept with a solve,
//! input checks, assignments, the notes and files a deletion takes along, the feed,
//! atomicity, and the races the row locks settle.
//!
//! Runs against the shared test database, except the tests that need a trigger
//! no other may see, which get a throwaway database. Every row is
//! the test's own. The services come from `test_env`.

use std::sync::atomic::{AtomicU32, Ordering};

use chrono::{DateTime, Duration, SubsecRound, Utc};
use domain::dto::challenge::{
    ChallengeResponse, ChallengeStatus, CreateChallengeInput, OpenStatus, UpdateChallengeInput,
};
use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{
    activity_log, categories, challenge_assignments, challenge_attachments, challenge_note_tags,
    challenge_notes, challenge_tags, challenges, tags, team_members, teams, users,
    workspace_members, workspaces,
};
use domain::flag::{FlagInput, InvalidFlag};
use migration::MigratorTrait;
use sea_orm::sea_query::{LockBehavior, LockType, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbBackend, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set, Statement, TransactionTrait,
};
use serde_json::{Value, json};
use services::activity_service::{self, ActivityEvent};
use services::attachment_service;
use services::challenge_service::{self as challenge, ChallengeError};
use services::flag_cipher::{FlagKeys, MasterKey};
use services::log_error::brief;
use services::note_service;
use services::quotas::MAX_TAGS_PER_CHALLENGE;
use services::storage_service::{ObjectStore, S3Store};
use services::tag_service::{self, TagSetError};
use services::workspace_service::WorkspaceError;
use uuid::Uuid;

#[path = "common/lock_waits.rs"]
mod lock_waits;
#[path = "common/logs.rs"]
mod logs;
#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/shared.rs"]
mod shared;
#[path = "common/storage.rs"]
mod storage;

use lock_waits::{backend_pid, reaches_lock, single_connection};
use logs::Logs;
use scratch::in_scratch_database;
use storage::storage_config;

fn url() -> String {
    test_env::database_url()
}

fn store() -> ObjectStore {
    ObjectStore::S3(S3Store::new(&storage_config()))
}

async fn connect() -> DatabaseConnection {
    let db = shared::connect().await;
    ensure_categories(&db).await;
    db
}

/// The categories the tests use, as the seed writes them: the suite does not
/// run the seed, and a fresh database has none.
async fn ensure_categories<C: ConnectionTrait>(db: &C) {
    for (slug, color, order) in [
        ("web", "blue", 10),
        ("pwn", "rose", 20),
        ("rev", "teal", 40),
    ] {
        categories::Entity::insert(categories::ActiveModel {
            slug: Set(slug.to_owned()),
            color: Set(color.to_owned()),
            display_order: Set(order),
        })
        .on_conflict(
            OnConflict::column(categories::Column::Slug)
                .do_nothing()
                .to_owned(),
        )
        .exec_without_returning(db)
        .await
        .expect("the categories must be writable");
    }
}

fn unique_suffix() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!(
        "{}-{}",
        Uuid::now_v7().simple(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

async fn create_user<C: ConnectionTrait>(db: &C) -> Uuid {
    users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("chal-{}", unique_suffix())),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

/// How a test workspace is set: its archive flag and its end-of-event lock.
#[derive(Clone, Copy, Default)]
struct Settings {
    archived: bool,
    lock_after_end: bool,
    ends_at: Option<DateTime<Utc>>,
}

async fn create_workspace<C: ConnectionTrait>(
    db: &C,
    team_id: Option<Uuid>,
    owner_id: Option<Uuid>,
    settings: Settings,
) -> Uuid {
    workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(team_id),
        owner_id: Set(owner_id),
        slug: Set(format!("chal-{}", unique_suffix())),
        name: Set("Challenges".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set(if team_id.is_some() { "team" } else { "solo" }.to_owned()),
        default_writeup_visibility: Set("draft".to_owned()),
        archived: Set(settings.archived),
        lock_after_end: Set(settings.lock_after_end),
        ends_at: Set(settings.ends_at.map(Into::into)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture workspace must insert")
    .id
}

/// Everyone a rule distinguishes, around one team workspace, a second one of
/// the same team, and a solo workspace.
struct World {
    workspace: Uuid,
    other_workspace: Uuid,
    solo: Uuid,
    owner: Uuid,
    captain: Uuid,
    admin: Uuid,
    member: Uuid,
    member2: Uuid,
    viewer: Uuid,
    guest_member: Uuid,
    guest_viewer: Uuid,
    excluded: Uuid,
    stranger: Uuid,
}

async fn world(db: &DatabaseConnection, settings: Settings) -> World {
    let owner = create_user(db).await;
    let captain = create_user(db).await;
    let admin = create_user(db).await;
    let member = create_user(db).await;
    let member2 = create_user(db).await;
    let viewer = create_user(db).await;
    let guest_member = create_user(db).await;
    let guest_viewer = create_user(db).await;
    let excluded = create_user(db).await;
    let stranger = create_user(db).await;

    let team = teams::ActiveModel {
        id: Set(Uuid::now_v7()),
        slug: Set(format!("chal-{}", unique_suffix())),
        name: Set("Challenges".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert");
    for (user, role) in [
        (captain, TeamRole::Captain),
        (admin, TeamRole::Admin),
        (member, TeamRole::Member),
        (member2, TeamRole::Member),
        (viewer, TeamRole::Viewer),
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

    let workspace = create_workspace(db, Some(team.id), None, settings).await;
    let other_workspace = create_workspace(db, Some(team.id), None, Settings::default()).await;
    let solo = create_workspace(db, None, Some(owner), settings).await;

    for (user, role, is_guest) in [
        (guest_member, "member", true),
        (guest_viewer, "viewer", true),
        (excluded, Membership::Excluded.as_str(), false),
    ] {
        member_row(db, workspace, user, role, is_guest).await;
    }

    World {
        workspace,
        other_workspace,
        solo,
        owner,
        captain,
        admin,
        member,
        member2,
        viewer,
        guest_member,
        guest_viewer,
        excluded,
        stranger,
    }
}

async fn member_row(
    db: &DatabaseConnection,
    workspace: Uuid,
    user: Uuid,
    role: &str,
    is_guest: bool,
) {
    workspace_members::ActiveModel {
        workspace_id: Set(workspace),
        user_id: Set(user),
        role: Set(Some(role.to_owned())),
        is_guest: Set(is_guest),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture membership row must insert");
}

fn input(name: &str) -> CreateChallengeInput {
    serde_json::from_value(json!({"name": name, "category": "pwn", "points": 100}))
        .expect("a valid creation")
}

fn patch(value: Value) -> UpdateChallengeInput {
    serde_json::from_value(value).expect("a valid patch")
}

async fn create(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
    name: &str,
) -> ChallengeResponse {
    challenge::create_challenge(db, workspace, actor, input(name))
        .await
        .expect("the fixture challenge must be created")
}

/// A key drawn for the tests.
fn flag_keys() -> FlagKeys {
    let key = "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588";
    FlagKeys::new(MasterKey::parse(key).expect("a valid key"), None).expect("one key")
}

fn typed(text: &str) -> Option<FlagInput> {
    Some(FlagInput::new(text.to_owned()))
}

/// Solves without giving a flag.
async fn solve(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
    slug: &str,
) -> Result<ChallengeResponse, ChallengeError> {
    challenge::solve_challenge(db, &flag_keys(), workspace, actor, slug, None).await
}

async fn solve_with(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
    slug: &str,
    flag: &str,
) -> Result<ChallengeResponse, ChallengeError> {
    challenge::solve_challenge(db, &flag_keys(), workspace, actor, slug, typed(flag)).await
}

/// `None` erases the flag.
async fn set_flag(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
    slug: &str,
    flag: Option<&str>,
) -> Result<ChallengeResponse, ChallengeError> {
    let flag = flag.and_then(typed);
    challenge::set_flag(db, &flag_keys(), workspace, actor, slug, flag).await
}

fn solver(challenge: &ChallengeResponse) -> Option<Uuid> {
    challenge.solved_by.as_ref().map(|person| person.user_id)
}

fn assigned(challenge: &ChallengeResponse) -> Vec<Uuid> {
    challenge.assignees.iter().map(|a| a.user_id).collect()
}

async fn row(db: &DatabaseConnection, challenge: Uuid) -> challenges::Model {
    challenges::Entity::find_by_id(challenge)
        .one(db)
        .await
        .expect("the challenge reads")
        .expect("the challenge exists")
}

/// A workspace setting changed behind the service's back, as an Admin's
/// update would.
async fn set_ends_at(db: &DatabaseConnection, workspace: Uuid, ends_at: DateTime<Utc>) {
    workspaces::ActiveModel {
        id: Unchanged(workspace),
        ends_at: Set(Some(ends_at.into())),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the workspace must update");
}

async fn archive(db: &DatabaseConnection, workspace: Uuid) {
    workspaces::ActiveModel {
        id: Unchanged(workspace),
        archived: Set(true),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the workspace must archive");
}

/// A tag of `workspace`, or a system one for `None`.
async fn insert_tag<C: ConnectionTrait>(db: &C, workspace: Option<Uuid>, slug: &str) -> Uuid {
    tags::ActiveModel {
        workspace_id: Set(workspace),
        slug: Set(slug.to_owned()),
        is_system: Set(workspace.is_none()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture tag must insert")
    .id
}

/// A slug no other tag has. The system ones are shared by the whole database.
fn unique_tag() -> String {
    format!("t{}", &Uuid::new_v4().simple().to_string()[..20])
}

/// A tag put on a challenge behind the service's back.
async fn link<C: ConnectionTrait>(db: &C, challenge: Uuid, tag: Uuid) {
    challenge_tags::ActiveModel {
        challenge_id: Set(challenge),
        tag_id: Set(tag),
    }
    .insert(db)
    .await
    .expect("the database takes the link");
}

/// A note on a challenge, written behind the service's back; `None` is an
/// author whose account is gone.
async fn insert_note<C: ConnectionTrait>(db: &C, challenge: Uuid, author: Option<Uuid>) -> Uuid {
    challenge_notes::ActiveModel {
        challenge_id: Set(challenge),
        author_id: Set(author),
        title: Set("Plan".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture note must insert")
    .id
}

/// The row of a file, without its object.
async fn insert_file<C: ConnectionTrait>(
    db: &C,
    workspace: Uuid,
    challenge: Uuid,
    uploader: Option<Uuid>,
) -> Uuid {
    challenge_attachments::ActiveModel {
        workspace_id: Set(workspace),
        challenge_id: Set(challenge),
        uploader_id: Set(uploader),
        filename: Set("chall.zip".to_owned()),
        content_type: Set("application/zip".to_owned()),
        size_bytes: Set(4),
        sha256: Set(vec![0; 32]),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture file must insert")
    .id
}

/// The slugs a response shows, in its order.
fn slugs(response: &ChallengeResponse) -> Vec<&str> {
    response.tags.iter().map(|tag| tag.slug.as_str()).collect()
}

/// The feed lines of one challenge, oldest first: type and payload.
async fn events(db: &DatabaseConnection, challenge_id: Uuid) -> Vec<(String, Value)> {
    activity_log::Entity::find()
        .filter(activity_log::Column::TargetId.eq(challenge_id))
        .order_by_asc(activity_log::Column::CreatedAt)
        .order_by_asc(activity_log::Column::Id)
        .all(db)
        .await
        .expect("the feed must be readable")
        .into_iter()
        .map(|row| (row.r#type, row.payload))
        .collect()
}

fn kinds(events: &[(String, Value)]) -> Vec<&str> {
    events.iter().map(|(kind, _)| kind.as_str()).collect()
}

/// How a refusal reads to the route: hidden (404), forbidden (403), or done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Done,
    Forbidden,
    Hidden,
}

fn outcome<T: std::fmt::Debug>(result: Result<T, ChallengeError>) -> Outcome {
    match result {
        Ok(_) => Outcome::Done,
        Err(ChallengeError::InsufficientRole) => Outcome::Forbidden,
        Err(ChallengeError::Workspace(WorkspaceError::WorkspaceNotFound)) => Outcome::Hidden,
        Err(other) => panic!("expected done, 403 or 404, got {other:?}"),
    }
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Get,
    Create,
    Update,
    SetStatus,
    Solve,
    SetFlag,
    Unsolve,
    Assign,
    Unassign,
    SetTags,
    Delete,
}

const OPS: [Op; 11] = [
    Op::Get,
    Op::Create,
    Op::Update,
    Op::SetStatus,
    Op::Solve,
    Op::SetFlag,
    Op::Unsolve,
    Op::Assign,
    Op::Unassign,
    Op::SetTags,
    Op::Delete,
];

/// Runs `op` as `actor` on a fresh challenge, every precondition set up by
/// `boss`, so that only the operation under test runs as the actor. Where a
/// rule depends on whose challenge or solve it is, the precondition is the
/// actor's own when the actor can make it.
async fn attempt(
    db: &DatabaseConnection,
    workspace: Uuid,
    boss: Uuid,
    assignee: Uuid,
    actor: Uuid,
    op: Op,
) -> Outcome {
    let slug = create(db, workspace, boss, "Matrix").await.slug;
    let result = match op {
        Op::Get => challenge::get_challenge(db, workspace, actor, &slug)
            .await
            .map(drop),
        Op::Create => challenge::create_challenge(db, workspace, actor, input("Mine"))
            .await
            .map(drop),
        Op::Update => {
            challenge::update_challenge(db, workspace, actor, &slug, patch(json!({"points": 5})))
                .await
                .map(drop)
        }
        Op::SetStatus => challenge::set_status(db, workspace, actor, &slug, OpenStatus::Blocked)
            .await
            .map(drop),
        Op::Solve => solve(db, workspace, actor, &slug).await.map(drop),
        Op::SetFlag | Op::Unsolve => {
            if solve(db, workspace, actor, &slug).await.is_err() {
                solve(db, workspace, boss, &slug)
                    .await
                    .expect("the boss solves");
            }
            if matches!(op, Op::SetFlag) {
                set_flag(db, workspace, actor, &slug, Some("CTF{x}")).await
            } else {
                challenge::unsolve_challenge(db, workspace, actor, &slug).await
            }
            .map(drop)
        }
        Op::Assign => challenge::assign(db, workspace, actor, &slug, assignee)
            .await
            .map(drop),
        Op::Unassign => {
            challenge::assign(db, workspace, boss, &slug, assignee)
                .await
                .expect("the boss assigns");
            challenge::unassign(db, workspace, actor, &slug, assignee)
                .await
                .map(drop)
        }
        Op::SetTags => {
            let tag = insert_tag(db, Some(workspace), &unique_tag()).await;
            challenge::set_tags(db, workspace, actor, &slug, &[tag])
                .await
                .map(drop)
        }
        Op::Delete => {
            let own = match challenge::create_challenge(db, workspace, actor, input("Own")).await {
                Ok(created) => created.slug,
                Err(_) => slug,
            };
            challenge::delete_challenge(db, &store(), workspace, actor, &own)
                .await
                .map(drop)
        }
    };
    outcome(result)
}

/// What an operation must answer for one kind of access.
type Expected = fn(Op) -> Outcome;

fn writes(_: Op) -> Outcome {
    Outcome::Done
}

fn reads(op: Op) -> Outcome {
    if matches!(op, Op::Get) {
        Outcome::Done
    } else {
        Outcome::Forbidden
    }
}

fn hidden(_: Op) -> Outcome {
    Outcome::Hidden
}

/// Every operation for every kind of access: the members who may write do,
/// viewers read and nothing else (403), and a stranger or an excluded member
/// gets 404 on everything, reads included. The solo owner may do it all on
/// their workspace, and a team member nothing on it.
#[tokio::test]
async fn the_permission_matrix_holds() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;

    let team: [(&str, Uuid, Expected); 8] = [
        ("captain", w.captain, writes),
        ("admin", w.admin, writes),
        ("member", w.member, writes),
        ("guest member", w.guest_member, writes),
        ("viewer", w.viewer, reads),
        ("guest viewer", w.guest_viewer, reads),
        ("excluded member", w.excluded, hidden),
        ("stranger", w.stranger, hidden),
    ];
    for (who, actor, expected) in team {
        for op in OPS {
            let got = attempt(&db, w.workspace, w.captain, w.member, actor, op).await;
            assert_eq!(got, expected(op), "{who} on {op:?}");
        }
    }
    for op in OPS {
        let got = attempt(&db, w.solo, w.owner, w.owner, w.owner, op).await;
        assert_eq!(got, Outcome::Done, "the solo owner on {op:?}");
        let got = attempt(&db, w.solo, w.owner, w.owner, w.captain, op).await;
        assert_eq!(
            got,
            Outcome::Hidden,
            "a team captain on someone's solo workspace, {op:?}"
        );
    }
}

/// A Member deletes only what they created; an Admin and the Captain delete
/// anything, a challenge whose creator's account is gone included, which no
/// Member can.
#[tokio::test]
async fn a_member_deletes_only_their_own_challenges() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;

    let theirs = create(&db, w.workspace, w.member2, "Theirs").await;
    assert_eq!(
        outcome(
            challenge::delete_challenge(&db, &store(), w.workspace, w.member, &theirs.slug).await
        ),
        Outcome::Forbidden,
        "a member cannot delete another member's challenge"
    );
    challenge::delete_challenge(&db, &store(), w.workspace, w.admin, &theirs.slug)
        .await
        .expect("an admin deletes any challenge");

    let orphan = create(&db, w.workspace, w.member2, "Orphan").await;
    challenges::ActiveModel {
        id: Unchanged(orphan.id),
        created_by: Set(None),
        ..Default::default()
    }
    .update(&db)
    .await
    .expect("the creator's account goes");
    assert_eq!(
        outcome(
            challenge::delete_challenge(&db, &store(), w.workspace, w.member2, &orphan.slug).await
        ),
        Outcome::Forbidden,
        "with the creator gone, no member owns it"
    );
    challenge::delete_challenge(&db, &store(), w.workspace, w.captain, &orphan.slug)
        .await
        .expect("the captain deletes it");
}

/// A Member deletes the challenge they created while every note on it is
/// theirs. One of someone else stops them, one whose author's account is gone
/// too, and nothing is written; an Admin is not concerned. The feed says how
/// many notes went.
#[tokio::test]
async fn a_member_does_not_delete_the_notes_of_others() {
    let db = connect().await;
    let ends_later = Settings {
        lock_after_end: true,
        ends_at: Some(Utc::now() + Duration::hours(1)),
        ..Default::default()
    };
    let w = world(&db, ends_later).await;
    let delete = async |actor, slug: &str| {
        challenge::delete_challenge(&db, &store(), w.workspace, actor, slug).await
    };
    let last_payload = async |id| events(&db, id).await.pop().expect("a line").1;

    let own = create(&db, w.workspace, w.member, "Own").await;
    for _ in 0..2 {
        insert_note(&db, own.id, Some(w.member)).await;
    }
    delete(w.member, &own.slug)
        .await
        .expect("their own notes do not stop them");
    assert_eq!(last_payload(own.id).await["notes"], 2);

    for author in [Some(w.member2), Some(w.admin), None] {
        let made = create(&db, w.workspace, w.member, "Shared").await;
        insert_note(&db, made.id, Some(w.member)).await;
        let theirs = insert_note(&db, made.id, author).await;
        let before = events(&db, made.id).await;

        let refused = delete(w.member, &made.slug).await;
        assert!(
            matches!(refused, Err(ChallengeError::NotesOfOthers)),
            "a note of {author:?}: {refused:?}"
        );
        // Not theirs to begin with: the role says no, as without notes.
        let refused = delete(w.member2, &made.slug).await;
        assert!(
            matches!(refused, Err(ChallengeError::InsufficientRole)),
            "got {refused:?}"
        );
        assert_eq!(events(&db, made.id).await, before);
        let kept = challenge_notes::Entity::find_by_id(theirs).one(&db).await;
        assert!(kept.expect("readable").is_some(), "the note is still there");

        delete(w.admin, &made.slug)
            .await
            .expect("an admin deletes it all the same");
        assert_eq!(last_payload(made.id).await["notes"], 2);
    }

    // The end of the event refuses first, for everyone.
    let made = create(&db, w.workspace, w.member, "Ended").await;
    insert_note(&db, made.id, Some(w.member2)).await;
    set_ends_at(&db, w.workspace, Utc::now() - Duration::hours(1)).await;
    for actor in [w.member, w.admin] {
        let refused = delete(actor, &made.slug).await;
        assert!(
            matches!(refused, Err(ChallengeError::Locked)),
            "got {refused:?}"
        );
    }
}

/// The same for the files, which come after the notes and before the solve.
#[tokio::test]
async fn a_member_does_not_delete_the_files_of_others() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let ws = w.workspace;
    let delete =
        async |actor, slug: &str| challenge::delete_challenge(&db, &store(), ws, actor, slug).await;
    let last_payload = async |id| events(&db, id).await.pop().expect("a line").1;

    let own = create(&db, ws, w.member, "Own files").await;
    for _ in 0..2 {
        insert_file(&db, ws, own.id, Some(w.member)).await;
    }
    delete(w.member, &own.slug)
        .await
        .expect("their own files do not stop them");
    assert_eq!(last_payload(own.id).await["attachments"], 2);

    for uploader in [Some(w.member2), Some(w.admin), None] {
        let made = create(&db, ws, w.member, "Shared files").await;
        insert_file(&db, ws, made.id, Some(w.member)).await;
        let theirs = insert_file(&db, ws, made.id, uploader).await;
        solve(&db, ws, w.member2, &made.slug).await.expect("solved");
        let before = events(&db, made.id).await;

        let refused = delete(w.member, &made.slug).await;
        assert!(
            matches!(refused, Err(ChallengeError::AttachmentsOfOthers)),
            "a file of {uploader:?}: {refused:?}"
        );
        assert_eq!(events(&db, made.id).await, before);
        let kept = challenge_attachments::Entity::find_by_id(theirs)
            .one(&db)
            .await;
        assert!(kept.expect("readable").is_some(), "the file is still there");

        let note = insert_note(&db, made.id, Some(w.member2)).await;
        let refused = delete(w.member, &made.slug).await;
        assert!(
            matches!(refused, Err(ChallengeError::NotesOfOthers)),
            "the notes come first: {refused:?}"
        );
        challenge_notes::Entity::delete_by_id(note)
            .exec(&db)
            .await
            .expect("deleted");

        delete(w.admin, &made.slug)
            .await
            .expect("an admin deletes it all the same");
        assert_eq!(last_payload(made.id).await["attachments"], 2);
    }
}

/// Every operation says how many notes and files the challenge has, and its
/// own only. Many at once are counted in one call; one without any is left
/// out.
#[tokio::test]
async fn a_challenge_says_how_many_notes_and_files_it_has() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.member);
    let made = create(&db, ws, by, "Noted").await;
    assert_eq!((made.note_count, made.attachment_count), (0, 0));
    let busy = create(&db, ws, by, "Busier").await;
    for (challenge, notes) in [(made.id, 2), (busy.id, 3)] {
        for _ in 0..notes {
            insert_note(&db, challenge, Some(w.member2)).await;
        }
        for _ in 0..=notes {
            insert_file(&db, ws, challenge, Some(w.member2)).await;
        }
    }

    let slug = made.slug.as_str();
    for (what, response) in [
        ("get", challenge::get_challenge(&db, ws, by, slug).await),
        (
            "update",
            challenge::update_challenge(&db, ws, by, slug, patch(json!({"points": 7}))).await,
        ),
        (
            "status",
            challenge::set_status(&db, ws, by, slug, OpenStatus::Blocked).await,
        ),
        ("solve", solve(&db, ws, by, slug).await),
        (
            "unsolve",
            challenge::unsolve_challenge(&db, ws, by, slug).await,
        ),
        ("assign", challenge::assign(&db, ws, by, slug, by).await),
        ("unassign", challenge::unassign(&db, ws, by, slug, by).await),
        ("tags", challenge::set_tags(&db, ws, by, slug, &[]).await),
    ] {
        let shown = response.expect(what);
        assert_eq!((shown.note_count, shown.attachment_count), (2, 3), "{what}");
    }

    let empty = create(&db, ws, by, "Empty").await;
    let page = challenges::Entity::find()
        .filter(challenges::Column::WorkspaceId.eq(ws))
        .all(&db)
        .await
        .expect("readable");
    assert_eq!(page.len(), 3);
    let page: Vec<Uuid> = page.iter().map(|challenge| challenge.id).collect();
    let counts = note_service::count_notes(&db, &page)
        .await
        .expect("counted");
    assert_eq!(
        (
            counts.get(&made.id),
            counts.get(&busy.id),
            counts.get(&empty.id)
        ),
        (Some(&2), Some(&3), None)
    );
    let counts = attachment_service::count_attachments(&db, &page)
        .await
        .expect("counted");
    assert_eq!(
        (
            counts.get(&made.id),
            counts.get(&busy.id),
            counts.get(&empty.id)
        ),
        (Some(&3), Some(&4), None)
    );
    let of_none = note_service::count_notes(&db, &[]).await.expect("counted");
    assert!(of_none.is_empty());
}

/// A Member takes back only their own solve; an Admin takes back anyone's,
/// one whose solver's account is gone included.
#[tokio::test]
async fn an_admin_unsolves_any_solve_and_a_member_only_their_own() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;

    let solved = create(&db, w.workspace, w.captain, "Solved").await;
    solve(&db, w.workspace, w.member2, &solved.slug)
        .await
        .expect("a member solves");
    assert_eq!(
        outcome(challenge::unsolve_challenge(&db, w.workspace, w.member, &solved.slug).await),
        Outcome::Forbidden,
        "a member cannot take back another member's solve"
    );
    let unsolved = challenge::unsolve_challenge(&db, w.workspace, w.admin, &solved.slug)
        .await
        .expect("an admin takes back any solve");
    assert_eq!(unsolved.status, ChallengeStatus::InProgress);

    solve(&db, w.workspace, w.member2, &solved.slug)
        .await
        .expect("solved again");
    challenges::ActiveModel {
        id: Unchanged(solved.id),
        solved_by: Set(None),
        ..Default::default()
    }
    .update(&db)
    .await
    .expect("the solver's account goes");
    assert_eq!(
        outcome(challenge::unsolve_challenge(&db, w.workspace, w.member2, &solved.slug).await),
        Outcome::Forbidden,
        "with the solver gone, no member owns the solve"
    );
    challenge::unsolve_challenge(&db, w.workspace, w.admin, &solved.slug)
        .await
        .expect("an admin takes it back");
}

/// Taking a solve back needs Member before anything else is looked at: a
/// viewer gets 403 on a challenge that is not solved, where a member gets
/// `NotSolved`, and a solver since demoted to viewer gets 403 on their own
/// solve.
#[tokio::test]
async fn unsolve_needs_member_before_the_state_and_the_solver() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let open = create(&db, w.workspace, w.captain, "Open").await;
    for (who, viewer) in [("a viewer", w.viewer), ("a guest viewer", w.guest_viewer)] {
        let refused = challenge::unsolve_challenge(&db, w.workspace, viewer, &open.slug).await;
        assert!(
            matches!(refused, Err(ChallengeError::InsufficientRole)),
            "{who} on an unsolved challenge: {refused:?}"
        );
    }

    let solved = create(&db, w.workspace, w.captain, "Solved").await;
    solve(&db, w.workspace, w.member, &solved.slug)
        .await
        .expect("solved as a member");
    member_row(&db, w.workspace, w.member, "viewer", false).await;
    let refused = challenge::unsolve_challenge(&db, w.workspace, w.member, &solved.slug).await;
    assert!(
        matches!(refused, Err(ChallengeError::InsufficientRole)),
        "a demoted solver on their own solve: {refused:?}"
    );
    let read = challenge::get_challenge(&db, w.workspace, w.member, &solved.slug)
        .await
        .expect("a viewer still reads");
    assert_eq!(solver(&read), Some(w.member), "the solve stands");
}

/// On an archived workspace every write is refused and reads go on.
#[tokio::test]
async fn an_archived_workspace_refuses_every_write() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let open = create(&db, w.workspace, w.captain, "Open").await;
    let solved = create(&db, w.workspace, w.captain, "Solved").await;
    solve(&db, w.workspace, w.captain, &solved.slug)
        .await
        .expect("solved before the archive");
    challenge::assign(&db, w.workspace, w.captain, &open.slug, w.member)
        .await
        .expect("assigned before the archive");
    archive(&db, w.workspace).await;

    let (ws, by) = (w.workspace, w.captain);
    let refused = [
        (
            "create",
            challenge::create_challenge(&db, ws, by, input("Late"))
                .await
                .map(drop),
        ),
        (
            "update",
            challenge::update_challenge(&db, ws, by, &open.slug, patch(json!({"points": 1})))
                .await
                .map(drop),
        ),
        (
            "set_status",
            challenge::set_status(&db, ws, by, &open.slug, OpenStatus::Blocked)
                .await
                .map(drop),
        ),
        ("solve", solve(&db, ws, by, &open.slug).await.map(drop)),
        (
            "set_flag",
            set_flag(&db, ws, by, &solved.slug, None).await.map(drop),
        ),
        (
            "unsolve",
            challenge::unsolve_challenge(&db, ws, by, &solved.slug)
                .await
                .map(drop),
        ),
        (
            "assign",
            challenge::assign(&db, ws, by, &open.slug, w.member2)
                .await
                .map(drop),
        ),
        (
            "unassign",
            challenge::unassign(&db, ws, by, &open.slug, w.member)
                .await
                .map(drop),
        ),
        (
            "set_tags",
            challenge::set_tags(&db, ws, by, &open.slug, &[])
                .await
                .map(drop),
        ),
        (
            "delete",
            challenge::delete_challenge(&db, &store(), ws, by, &open.slug).await,
        ),
    ];
    for (op, result) in refused {
        assert!(
            matches!(
                result,
                Err(ChallengeError::Workspace(WorkspaceError::Archived))
            ),
            "{op} must be refused as archived, got {result:?}"
        );
    }
    challenge::get_challenge(&db, ws, w.viewer, &open.slug)
        .await
        .expect("an archived workspace stays readable");
}

/// The refusals come in the documented order: workspace, role, archive,
/// input, challenge, lock, state, owner; for a creation, the lock comes
/// before the input.
#[tokio::test]
async fn refusals_come_in_the_documented_order() {
    let db = connect().await;
    let archived = world(&db, Settings::default()).await;
    archive(&db, archived.workspace).await;
    let bad_name = || input("\u{200b}");

    let stranger =
        challenge::create_challenge(&db, archived.workspace, archived.stranger, bad_name()).await;
    assert!(
        matches!(
            stranger,
            Err(ChallengeError::Workspace(WorkspaceError::WorkspaceNotFound))
        ),
        "a stranger learns nothing else, got {stranger:?}"
    );
    let viewer =
        challenge::create_challenge(&db, archived.workspace, archived.viewer, bad_name()).await;
    assert!(
        matches!(viewer, Err(ChallengeError::InsufficientRole)),
        "a viewer on an archived workspace is refused for the role first, got {viewer:?}"
    );
    let captain =
        challenge::create_challenge(&db, archived.workspace, archived.captain, bad_name()).await;
    assert!(
        matches!(
            captain,
            Err(ChallengeError::Workspace(WorkspaceError::Archived))
        ),
        "then the archive, before the input, got {captain:?}"
    );

    let locked = world(
        &db,
        Settings {
            lock_after_end: true,
            ends_at: Some(Utc::now() - Duration::hours(1)),
            ..Settings::default()
        },
    )
    .await;
    let captain =
        challenge::create_challenge(&db, locked.workspace, locked.captain, bad_name()).await;
    assert!(
        matches!(captain, Err(ChallengeError::Locked)),
        "for a creation the lock comes before the input, got {captain:?}"
    );
    for (what, result) in [
        (
            "update",
            challenge::update_challenge(
                &db,
                locked.workspace,
                locked.captain,
                "no-such-challenge",
                patch(json!({"points": 1})),
            )
            .await
            .map(drop),
        ),
        (
            "delete",
            challenge::delete_challenge(
                &db,
                &store(),
                locked.workspace,
                locked.captain,
                "no-such-challenge",
            )
            .await,
        ),
    ] {
        assert!(
            matches!(result, Err(ChallengeError::ChallengeNotFound)),
            "{what}: an unknown challenge comes before the lock, got {result:?}"
        );
    }

    let open = world(&db, Settings::default()).await;
    let missing = challenge::update_challenge(
        &db,
        open.workspace,
        open.member,
        "no-such-challenge",
        patch(json!({"points": -1})),
    )
    .await;
    assert!(
        matches!(missing, Err(ChallengeError::InvalidPoints)),
        "the input comes before the challenge, got {missing:?}"
    );
    let (ws, by, unknown) = (open.workspace, open.member, [Uuid::now_v7()]);
    let missing = challenge::set_tags(&db, ws, by, "no-such-challenge", &unknown).await;
    assert!(
        matches!(missing, Err(ChallengeError::Tags(TagSetError::UnknownTag))),
        "the tags are input too, got {missing:?}"
    );
    let too_long = "x".repeat(513);
    for missing in [
        set_flag(&db, ws, by, "no-such-challenge", Some(&too_long)).await,
        solve_with(&db, ws, by, "no-such-challenge", &too_long).await,
    ] {
        assert!(
            matches!(missing, Err(ChallengeError::Flag(InvalidFlag::TooLong))),
            "so is the flag, got {missing:?}"
        );
    }
    let unsolved = create(&db, open.workspace, open.captain, "Unsolved").await;
    let not_mine = set_flag(&db, ws, by, &unsolved.slug, Some("CTF{x}")).await;
    assert!(
        matches!(not_mine, Err(ChallengeError::NotSolved)),
        "a flag too answers the state before who solved it, got {not_mine:?}"
    );
    let not_mine =
        challenge::unsolve_challenge(&db, open.workspace, open.member, &unsolved.slug).await;
    assert!(
        matches!(not_mine, Err(ChallengeError::NotSolved)),
        "unsolve answers the state before who solved it, got {not_mine:?}"
    );
}

/// Once the event has ended on a workspace that locks, creating, editing and
/// deleting are refused; before the end, or with the lock off, they are not.
#[tokio::test]
async fn after_the_end_metadata_writes_are_locked() {
    let db = connect().await;
    let w = world(
        &db,
        Settings {
            lock_after_end: true,
            ends_at: Some(Utc::now() + Duration::hours(1)),
            ..Settings::default()
        },
    )
    .await;
    let before = create(&db, w.workspace, w.captain, "Before the end").await;
    challenge::update_challenge(
        &db,
        w.workspace,
        w.member,
        &before.slug,
        patch(json!({"points": 7})),
    )
    .await
    .expect("metadata is open before the end");

    set_ends_at(&db, w.workspace, Utc::now() - Duration::minutes(1)).await;
    let (ws, by) = (w.workspace, w.captain);
    let locked = [
        (
            "create",
            challenge::create_challenge(&db, ws, by, input("After"))
                .await
                .map(drop),
        ),
        (
            "update",
            challenge::update_challenge(&db, ws, by, &before.slug, patch(json!({"points": 1})))
                .await
                .map(drop),
        ),
        (
            "delete",
            challenge::delete_challenge(&db, &store(), ws, by, &before.slug).await,
        ),
    ];
    for (op, result) in locked {
        assert!(
            matches!(result, Err(ChallengeError::Locked)),
            "{op} must be locked, got {result:?}"
        );
    }
}

/// After the end, status, solve, unsolve, assignment and tags stay open: the
/// feed can then hold a `challenge.updated` dated after `ends_at`.
#[tokio::test]
async fn after_the_end_progress_writes_stay_open() {
    let db = connect().await;
    let w = world(
        &db,
        Settings {
            lock_after_end: true,
            ends_at: Some(Utc::now() + Duration::hours(1)),
            ..Settings::default()
        },
    )
    .await;
    let open = create(&db, w.workspace, w.captain, "Progress").await;
    set_ends_at(&db, w.workspace, Utc::now() - Duration::minutes(1)).await;

    let (ws, by, slug) = (w.workspace, w.member, open.slug.as_str());
    challenge::set_status(&db, ws, by, slug, OpenStatus::InProgress)
        .await
        .expect("status");
    challenge::assign(&db, ws, by, slug, w.member)
        .await
        .expect("assign");
    challenge::unassign(&db, ws, by, slug, w.member)
        .await
        .expect("unassign");
    solve(&db, ws, by, slug).await.expect("solve");
    challenge::unsolve_challenge(&db, ws, by, slug)
        .await
        .expect("unsolve");
    let tag = insert_tag(&db, Some(ws), "after").await;
    let tagged = challenge::set_tags(&db, ws, by, slug, &[tag])
        .await
        .expect("tags");
    assert_eq!(
        dated(&db, open.id, "challenge.updated").await,
        tagged.updated_at
    );
}

/// With the setting off, an ended event locks nothing.
#[tokio::test]
async fn with_the_lock_off_nothing_is_locked() {
    let db = connect().await;
    let w = world(
        &db,
        Settings {
            lock_after_end: false,
            ends_at: Some(Utc::now() - Duration::hours(1)),
            ..Settings::default()
        },
    )
    .await;
    let made = create(&db, w.workspace, w.captain, "Unlocked").await;
    challenge::update_challenge(
        &db,
        w.workspace,
        w.captain,
        &made.slug,
        patch(json!({"points": 1})),
    )
    .await
    .expect("update");
    challenge::delete_challenge(&db, &store(), w.workspace, w.captain, &made.slug)
        .await
        .expect("delete");
}

/// A solve at or after `ends_at` is an upsolve, read from the workspace each
/// time: moving `ends_at` past it makes it an event solve again.
#[tokio::test]
async fn a_solve_after_the_end_is_an_upsolve_and_moving_ends_at_reclassifies_it() {
    let db = connect().await;
    let w = world(
        &db,
        Settings {
            ends_at: Some(Utc::now() + Duration::hours(1)),
            ..Settings::default()
        },
    )
    .await;
    let during = create(&db, w.workspace, w.captain, "During").await;
    let solved = solve(&db, w.workspace, w.member, &during.slug)
        .await
        .expect("solved during the event");
    assert!(!solved.is_upsolve);

    let after = create(&db, w.workspace, w.captain, "After").await;
    set_ends_at(&db, w.workspace, Utc::now() - Duration::minutes(1)).await;
    let upsolved = solve(&db, w.workspace, w.member, &after.slug)
        .await
        .expect("solved after the end");
    assert!(upsolved.is_upsolve);

    set_ends_at(&db, w.workspace, Utc::now() + Duration::days(1)).await;
    let read = challenge::get_challenge(&db, w.workspace, w.viewer, &after.slug)
        .await
        .expect("readable");
    assert!(!read.is_upsolve, "a later end makes it an event solve");
}

/// Status moves freely between the open three, never into or out of
/// `solved` but by solving; a move to the same status records nothing.
#[tokio::test]
async fn a_solved_challenge_changes_status_only_by_unsolve() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "States").await;
    let (ws, by, slug) = (w.workspace, w.member, made.slug.as_str());

    let blocked = challenge::set_status(&db, ws, by, slug, OpenStatus::Blocked)
        .await
        .expect("blocked");
    assert_eq!(blocked.status, ChallengeStatus::Blocked);
    challenge::set_status(&db, ws, by, slug, OpenStatus::Blocked)
        .await
        .expect("same status");
    solve(&db, ws, by, slug).await.expect("solve");
    let refused = challenge::set_status(&db, ws, by, slug, OpenStatus::Todo).await;
    assert!(
        matches!(refused, Err(ChallengeError::SolvedStatusLocked)),
        "got {refused:?}"
    );
    let read = challenge::get_challenge(&db, ws, by, slug)
        .await
        .expect("readable");
    assert_eq!(
        read.status,
        ChallengeStatus::Solved,
        "the refusal changed nothing"
    );

    let feed = events(&db, made.id).await;
    assert_eq!(
        kinds(&feed),
        [
            "challenge.created",
            "challenge.status_changed",
            "challenge.solved"
        ]
    );
    assert_eq!(feed[1].1, json!({"from": "todo", "to": "blocked"}));
}

/// The first solver keeps the solve: a second is refused and changes nothing.
#[tokio::test]
async fn solving_twice_keeps_the_first_solver() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Twice").await;
    let first = solve(&db, w.workspace, w.member, &made.slug)
        .await
        .expect("the first solve");
    let second = solve(&db, w.workspace, w.member2, &made.slug).await;
    assert!(
        matches!(second, Err(ChallengeError::AlreadySolved)),
        "got {second:?}"
    );
    let read = challenge::get_challenge(&db, w.workspace, w.member, &made.slug)
        .await
        .expect("read");
    assert_eq!(solver(&read), Some(w.member));
    assert_eq!(read.solved_at, first.solved_at);
}

/// Taking a solve back returns to `in_progress` and clears who and when; a
/// second time, there is nothing to take back.
#[tokio::test]
async fn unsolving_clears_the_solve() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Unsolve").await;
    solve(&db, w.workspace, w.member, &made.slug)
        .await
        .expect("solve");
    let unsolved = challenge::unsolve_challenge(&db, w.workspace, w.member, &made.slug)
        .await
        .expect("unsolve");
    assert_eq!(unsolved.status, ChallengeStatus::InProgress);
    assert_eq!(
        (
            unsolved.solved_by,
            unsolved.solved_at,
            unsolved.time_to_solve_secs
        ),
        (None, None, None)
    );
    let again = challenge::unsolve_challenge(&db, w.workspace, w.member, &made.slug).await;
    assert!(
        matches!(again, Err(ChallengeError::NotSolved)),
        "got {again:?}"
    );
    let feed = events(&db, made.id).await;
    assert_eq!(
        feed.last().map(|(_, p)| p.clone()),
        Some(json!({"solved_by": w.member}))
    );
}

/// The flag typed with a solve is kept, encrypted; blank or absent, there is
/// none. The feed gets one line either way, without a word on the flag.
#[tokio::test]
async fn a_solve_keeps_the_flag_it_is_given() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    for (flag, kept) in [
        (Some("  CTF{canary}\n"), Some("CTF{canary}")),
        (Some(" \n"), None),
        (None, None),
    ] {
        let made = create(&db, w.workspace, w.captain, "Kept").await;
        assert!(!made.has_flag);
        let solved = match flag {
            Some(flag) => solve_with(&db, w.workspace, w.member, &made.slug, flag).await,
            None => solve(&db, w.workspace, w.member, &made.slug).await,
        }
        .expect("solve");
        assert_eq!(solved.has_flag, kept.is_some(), "{flag:?}");

        let blob = row(&db, made.id).await.flag_encrypted;
        // The key's id, the nonce and the tag beside the text.
        assert_eq!(
            blob.as_ref().map(Vec::len),
            kept.map(|text| 1 + 12 + text.len() + 16)
        );
        if let Some(blob) = blob {
            assert_eq!(blob[0], 0xb8, "the id of the key");
            assert!(!blob.windows(6).any(|part| part == b"canary"));
        }
        // A viewer is told as much.
        let read = challenge::get_challenge(&db, w.workspace, w.viewer, &made.slug)
            .await
            .expect("read");
        assert_eq!(read.has_flag, kept.is_some());

        let feed = events(&db, made.id).await;
        assert_eq!(kinds(&feed), ["challenge.created", "challenge.solved"]);
        assert_eq!(feed[1].1, json!({"points": 100}));
    }
}

/// A flag that is refused leaves the challenge unsolved, and a refused
/// correction leaves the flag that was there.
#[tokio::test]
async fn a_refused_flag_changes_nothing() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.member);
    let made = create(&db, ws, by, "Refused").await;
    let too_long = "x".repeat(513);
    let bad: [(&str, InvalidFlag); 2] = [
        (&too_long, InvalidFlag::TooLong),
        ("CTF{a\nb}", InvalidFlag::Control),
    ];

    for (flag, why) in bad {
        let refused = solve_with(&db, ws, by, &made.slug, flag).await;
        assert!(
            matches!(&refused, Err(ChallengeError::Flag(got)) if *got == why),
            "{refused:?}"
        );
    }
    assert_eq!(row(&db, made.id).await.status, "todo");

    solve_with(&db, ws, by, &made.slug, "CTF{x}")
        .await
        .expect("solve");
    let (before, feed) = (row(&db, made.id).await, events(&db, made.id).await);
    for (flag, why) in bad {
        let refused = set_flag(&db, ws, by, &made.slug, Some(flag)).await;
        assert!(
            matches!(&refused, Err(ChallengeError::Flag(got)) if *got == why),
            "{refused:?}"
        );
    }
    assert_eq!(row(&db, made.id).await, before);
    assert_eq!(events(&db, made.id).await, feed);
}

/// Who solved it corrects its flag, and an Admin and up anyone's. Another
/// Member does not, not even to fill in one that is missing; nor does anyone
/// but an Admin once the solver's account is gone.
#[tokio::test]
async fn the_solver_and_the_admins_correct_a_flag() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Correct").await;
    let slug = made.slug.as_str();
    let set = async |actor| set_flag(&db, w.workspace, actor, slug, Some("CTF{x}")).await;

    for actor in [w.member, w.captain] {
        let early = set(actor).await;
        assert!(
            matches!(early, Err(ChallengeError::NotSolved)),
            "no flag without a solve, got {early:?}"
        );
    }

    solve(&db, w.workspace, w.member, slug)
        .await
        .expect("solve");
    for actor in [w.member2, w.guest_member, w.viewer] {
        assert_eq!(outcome(set(actor).await), Outcome::Forbidden);
    }
    assert_eq!(row(&db, made.id).await.flag_encrypted, None);
    for actor in [w.member, w.admin, w.captain] {
        assert!(set(actor).await.expect("they may").has_flag);
    }

    challenges::ActiveModel {
        id: Unchanged(made.id),
        solved_by: Set(None),
        ..Default::default()
    }
    .update(&db)
    .await
    .expect("the solver's account goes");
    assert_eq!(outcome(set(w.member).await), Outcome::Forbidden);
    set(w.admin).await.expect("an admin still may");
}

/// A correction writes the flag and the instant, never what the solve is
/// worth: who, when and the points stay. The same flag again is written and
/// recorded too, so that the answer tells nothing about a guess. Erasing
/// works once, and changes nothing the second time.
#[tokio::test]
async fn a_correction_writes_the_flag_and_nothing_else() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.member);
    let made = create(&db, ws, by, "Corrected").await;
    let slug = made.slug.as_str();
    solve_with(&db, ws, by, slug, "CTF{first}")
        .await
        .expect("solve");

    for flag in ["CTF{second}", "CTF{second}"] {
        let before = row(&db, made.id).await;
        // An Admin's correction does not make the solve theirs.
        let corrected = set_flag(&db, ws, w.admin, slug, Some(flag))
            .await
            .expect("a correction");
        let after = row(&db, made.id).await;
        assert_ne!(after.flag_encrypted, before.flag_encrypted, "written again");
        assert!(after.updated_at > before.updated_at);
        assert_eq!(
            DateTime::<Utc>::from(after.updated_at),
            corrected.updated_at
        );
        assert_eq!(
            challenges::Model {
                flag_encrypted: before.flag_encrypted.clone(),
                updated_at: before.updated_at,
                ..after
            },
            before,
            "nothing else moved"
        );
        let line = activity_log::Entity::find()
            .filter(activity_log::Column::TargetId.eq(made.id))
            .order_by_desc(activity_log::Column::CreatedAt)
            .one(&db)
            .await
            .expect("the feed reads")
            .expect("a line");
        assert_eq!(line.payload, json!({"fields": ["flag"]}));
        assert_eq!(line.created_at, after.updated_at);
    }

    for blank in [None, Some("  ")] {
        let erased = set_flag(&db, ws, by, slug, blank).await.expect("erased");
        assert!(!erased.has_flag);
        assert_eq!(row(&db, made.id).await.flag_encrypted, None);
    }
    assert_eq!(
        kinds(&events(&db, made.id).await),
        [
            "challenge.created",
            "challenge.solved",
            "challenge.updated",
            "challenge.updated",
            "challenge.updated",
        ],
        "erasing nothing is recorded nowhere"
    );
}

/// The flag goes with the solve: solved again without one, there is none.
#[tokio::test]
async fn unsolving_erases_the_flag() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.member);
    let made = create(&db, ws, by, "Erased").await;
    solve_with(&db, ws, by, &made.slug, "CTF{x}")
        .await
        .expect("solve");
    let unsolved = challenge::unsolve_challenge(&db, ws, by, &made.slug)
        .await
        .expect("unsolve");
    assert!(!unsolved.has_flag);
    assert_eq!(row(&db, made.id).await.flag_encrypted, None);
    let again = solve(&db, ws, by, &made.slug).await.expect("solve again");
    assert!(!again.has_flag);
}

/// After the end of an event that locks, a flag can still be typed, corrected
/// and erased. The solve keeps its date, so it stays in the event.
#[tokio::test]
async fn after_the_end_a_flag_is_corrected_without_moving_the_solve() {
    let db = connect().await;
    let open = Settings {
        lock_after_end: true,
        ends_at: Some(Utc::now() + Duration::hours(1)),
        ..Settings::default()
    };
    let w = world(&db, open).await;
    let (ws, by) = (w.workspace, w.member);
    let made = create(&db, ws, by, "In time").await;
    let solved = solve(&db, ws, by, &made.slug).await.expect("solve");
    set_ends_at(&db, ws, Utc::now()).await;

    for flag in [Some("CTF{late}"), Some("CTF{later}"), None] {
        let corrected = set_flag(&db, ws, by, &made.slug, flag)
            .await
            .expect("a flag is progress");
        assert_eq!(corrected.has_flag, flag.is_some());
        assert_eq!(corrected.solved_at, solved.solved_at);
        assert!(!corrected.is_upsolve);
    }
}

/// Neither a write nor its refusals log the flag, what is stored of it or
/// the workspace's salt. The error PostgreSQL answers quotes the row it
/// refused, so what is logged of it is `brief`.
#[tokio::test]
async fn a_flag_is_in_no_log() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        ensure_categories(&db).await;
        let owner = create_user(&db).await;
        let ws = create_workspace(&db, None, Some(owner), Settings::default()).await;
        let made = create(&db, ws, owner, "Logged").await;
        let logs = Logs::capture();

        solve_with(&db, ws, owner, &made.slug, "CTF{canary_1}")
            .await
            .expect("solve");
        let first = row(&db, made.id).await.flag_encrypted.expect("a flag");
        set_flag(&db, ws, owner, &made.slug, Some("CTF{canary_2}"))
            .await
            .expect("a correction");
        let second = row(&db, made.id).await.flag_encrypted.expect("a flag");
        let too_long = format!("CTF{{canary_3{}}}", "x".repeat(512));
        for refused in ["CTF{canary_4\n}", &too_long] {
            let error = set_flag(&db, ws, owner, &made.slug, Some(refused))
                .await
                .expect_err("refused");
            tracing::warn!(%error, ?error, "what a route may log");
        }

        db.execute_unprepared(
            "ALTER TABLE challenges ADD CONSTRAINT refused_by_the_test \
             CHECK (updated_at < created_at) NOT VALID",
        )
        .await
        .expect("the check must install");
        let refused = set_flag(&db, ws, owner, &made.slug, Some("CTF{canary_5}")).await;
        let Err(ChallengeError::Db(error)) = refused else {
            panic!("the database must refuse, got {refused:?}");
        };
        assert!(
            format!("{error:?}").contains("\\\\xb8"),
            "the row is no longer quoted, this test proves nothing: {error:?}"
        );
        tracing::error!(error = %brief(&error), "what a route logs");

        let written = logs.text();
        // Without this line, nothing was captured and the rest means nothing.
        assert!(written.contains("refused_by_the_test"), "{written}");
        assert!(written.contains("TooLong"), "{written}");
        let salt = workspaces::Entity::find_by_id(ws)
            .one(&db)
            .await
            .expect("the workspace reads")
            .expect("the workspace exists")
            .key_salt;
        assert!(!written.contains("canary"), "{written}");
        for secret in [&first, &second, &salt] {
            let part = &secret[..8];
            let hex: String = part.iter().map(|byte| format!("{byte:02x}")).collect();
            let decimal = format!("{part:?}");
            for form in [hex.as_str(), decimal.trim_matches(['[', ']'])] {
                assert!(
                    !written.to_lowercase().contains(form),
                    "{form} in {written}"
                );
            }
        }
        db.close().await.ok();
    })
    .await;
}

/// A Member does not delete the challenge they created once someone else
/// solved it, with a flag or without one; a solver whose account is gone is
/// someone else. Their own solve does not stop them, and an Admin is not
/// concerned.
#[tokio::test]
async fn a_member_does_not_delete_a_solve_of_someone_else() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let delete = async |actor, slug: &str| {
        challenge::delete_challenge(&db, &store(), w.workspace, actor, slug).await
    };

    for flag in [None, Some("CTF{x}")] {
        let solve_as = async |actor, slug: &str| match flag {
            Some(flag) => solve_with(&db, w.workspace, actor, slug, flag).await,
            None => solve(&db, w.workspace, actor, slug).await,
        };

        let own = create(&db, w.workspace, w.member, "Own").await;
        solve_as(w.member, &own.slug).await.expect("solve");
        delete(w.member, &own.slug)
            .await
            .expect("their own solve does not stop them");

        let gone = create(&db, w.workspace, w.member, "Solver gone").await;
        solve_as(w.member, &gone.slug).await.expect("solve");
        challenges::ActiveModel {
            id: Unchanged(gone.id),
            solved_by: Set(None),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the solver's account goes");
        let theirs = create(&db, w.workspace, w.member, "Theirs").await;
        solve_as(w.member2, &theirs.slug).await.expect("solve");

        for made in [gone, theirs] {
            let (before, feed) = (row(&db, made.id).await, events(&db, made.id).await);
            let refused = delete(w.member, &made.slug).await;
            assert!(
                matches!(refused, Err(ChallengeError::SolvedByOther)),
                "{}, flag {flag:?}: {refused:?}",
                made.name
            );
            // Not theirs to begin with: the role says no, solver or not.
            let refused = delete(w.member2, &made.slug).await;
            assert!(
                matches!(refused, Err(ChallengeError::InsufficientRole)),
                "{refused:?}"
            );
            assert_eq!(row(&db, made.id).await, before);
            assert_eq!(events(&db, made.id).await, feed);
            delete(w.admin, &made.slug)
                .await
                .expect("an admin deletes it all the same");
        }
    }

    // Taken back, the solve no longer counts.
    let made = create(&db, w.workspace, w.member, "Taken back").await;
    solve(&db, w.workspace, w.member2, &made.slug)
        .await
        .expect("solve");
    challenge::unsolve_challenge(&db, w.workspace, w.member2, &made.slug)
        .await
        .expect("unsolve");
    delete(w.member, &made.slug).await.expect("not solved");
}

/// What a solve returns is what a read returns afterwards, to the
/// microsecond, and `time_to_solve_secs` is the generated column's value,
/// rounded the same way, omitted when negative.
#[tokio::test]
async fn a_solve_reads_back_as_it_was_returned() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Precise").await;
    let solved = solve(&db, w.workspace, w.member, &made.slug)
        .await
        .expect("solve");
    let read = challenge::get_challenge(&db, w.workspace, w.member, &made.slug)
        .await
        .expect("read");
    assert_eq!(read, solved, "the solve's answer is what the row holds");

    let solved_at = solved.solved_at.expect("solved");
    for (offset_ms, expected) in [
        (2_500, Some(2)),
        (3_500, Some(4)),
        (59_999, Some(60)),
        (-1_000, None),
    ] {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE challenges SET created_at = $1 WHERE id = $2",
            [
                (solved_at - Duration::milliseconds(offset_ms)).into(),
                made.id.into(),
            ],
        ))
        .await
        .expect("created_at must be writable");
        let column = db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT time_to_solve_secs FROM challenges WHERE id = $1",
                [made.id.into()],
            ))
            .await
            .expect("the column must be readable")
            .and_then(|row| row.try_get::<Option<i64>>("", "time_to_solve_secs").ok())
            .flatten();
        let read = challenge::get_challenge(&db, w.workspace, w.member, &made.slug)
            .await
            .expect("read");
        assert_eq!(read.time_to_solve_secs, expected, "{offset_ms} ms");
        match expected {
            Some(secs) => assert_eq!(column, Some(secs), "the column agrees at {offset_ms} ms"),
            None => assert!(
                column.is_some_and(|secs| secs < 0),
                "the column is negative, the field omitted"
            ),
        }
    }
}

/// Which refusal a case expects.
type Refusal = fn(&ChallengeError) -> bool;

/// The bounds `ck_challenges_*` would refuse are refused by the service
/// first, as 422s, on creation and on update.
#[tokio::test]
async fn create_and_update_check_their_bounds_in_the_service() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Bounds").await;
    let (ws, by) = (w.workspace, w.member);
    let at_bound = json!({
        "description": "é".repeat(20_000),
        "connection_info": "c".repeat(2_000),
        "points": 0,
    });
    challenge::update_challenge(&db, ws, by, &made.slug, patch(at_bound))
        .await
        .expect("the bounds themselves are admitted");

    let cases: [(&str, Value, Refusal); 3] = [
        ("points", json!({"points": -1}), |e| {
            matches!(e, ChallengeError::InvalidPoints)
        }),
        (
            "description",
            json!({"description": "d".repeat(20_001)}),
            |e| matches!(e, ChallengeError::DescriptionTooLong),
        ),
        (
            "connection_info",
            json!({"connection_info": "c".repeat(2_001)}),
            |e| matches!(e, ChallengeError::ConnectionInfoTooLong),
        ),
    ];
    for (field, value, expected) in cases {
        let updated =
            challenge::update_challenge(&db, ws, by, &made.slug, patch(value.clone())).await;
        assert!(
            updated.as_ref().is_err_and(expected),
            "update {field}: got {updated:?}"
        );
        let mut creation = json!({"name": "Bounds", "category": "pwn"});
        creation
            .as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        let created =
            challenge::create_challenge(&db, ws, by, serde_json::from_value(creation).unwrap())
                .await;
        assert!(
            created.as_ref().is_err_and(expected),
            "create {field}: got {created:?}"
        );
    }
}

/// Runs `field: value` through a creation, then through an update of `slug`.
async fn set_text(
    db: &DatabaseConnection,
    (workspace, actor): (Uuid, Uuid),
    slug: &str,
    field: &str,
    value: &str,
) -> [Result<ChallengeResponse, ChallengeError>; 2] {
    let mut creation = json!({"name": "Text", "category": "pwn"});
    creation[field] = json!(value);
    let creation = serde_json::from_value(creation).expect("a well-formed creation");
    [
        challenge::create_challenge(db, workspace, actor, creation).await,
        challenge::update_challenge(db, workspace, actor, slug, patch(json!({field: value}))).await,
    ]
}

/// U+0000 in a description is a 422 of its own, not a database error, and the
/// only character refused there.
#[tokio::test]
async fn a_description_refuses_nul_and_nothing_else() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Described").await;
    let by = (w.workspace, w.member);
    for refused in set_text(&db, by, &made.slug, "description", "a\0b").await {
        assert!(
            matches!(refused, Err(ChallengeError::InvalidDescription)),
            "got {refused:?}"
        );
    }
    let odd = "line\r\n\u{1b}[31m\u{202e}\u{7f}";
    for stored in set_text(&db, by, &made.slug, "description", odd).await {
        assert_eq!(
            stored.expect("admitted").description.as_deref(),
            Some(odd),
            "a description is stored as written"
        );
    }
}

/// Connection info is pasted into a terminal: a control other than a newline
/// or a tab, or a bidirectional control, is a 422 of its own; CRLF line ends
/// are turned into LF, and a carriage return alone is refused.
#[tokio::test]
async fn connection_info_refuses_controls_and_bidirectional_controls() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Connected").await;
    let by = (w.workspace, w.member);
    for raw in [
        "nc a\u{0}1337",
        "nc a 1337\u{1b}[2Jx",
        "nc a\r1337",
        "nc a\u{85}1337",
        "nc a\u{202e}1337",
        "nc a\u{2066}1337",
        "nc a\u{200f}1337",
    ] {
        for refused in set_text(&db, by, &made.slug, "connection_info", raw).await {
            assert!(
                matches!(refused, Err(ChallengeError::InvalidConnectionInfo)),
                "{raw:?}: {refused:?}"
            );
        }
    }
    let typed = "nc a 1337\r\n\tnc b 1338\r\n";
    for stored in set_text(&db, by, &made.slug, "connection_info", typed).await {
        assert_eq!(
            stored.expect("admitted").connection_info.as_deref(),
            Some("nc a 1337\n\tnc b 1338")
        );
    }
}

/// U+0000 in a category names no category, in a slug no challenge: neither
/// reaches Postgres, which would answer an error.
#[tokio::test]
async fn nul_in_a_category_or_a_slug_names_nothing() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Nul").await;
    let by = (w.workspace, w.member);
    for refused in set_text(&db, by, &made.slug, "category", "p\0wn").await {
        assert!(
            matches!(refused, Err(ChallengeError::UnknownCategory)),
            "got {refused:?}"
        );
    }

    let (ws, by, slug) = (w.workspace, w.captain, "nul\0-x7k9");
    let attempts = [
        (
            "get",
            challenge::get_challenge(&db, ws, by, slug).await.map(drop),
        ),
        (
            "update",
            challenge::update_challenge(&db, ws, by, slug, patch(json!({"points": 1})))
                .await
                .map(drop),
        ),
        (
            "set_status",
            challenge::set_status(&db, ws, by, slug, OpenStatus::Blocked)
                .await
                .map(drop),
        ),
        ("solve", solve(&db, ws, by, slug).await.map(drop)),
        (
            "set_flag",
            set_flag(&db, ws, by, slug, Some("CTF{x}")).await.map(drop),
        ),
        (
            "unsolve",
            challenge::unsolve_challenge(&db, ws, by, slug)
                .await
                .map(drop),
        ),
        (
            "assign",
            challenge::assign(&db, ws, by, slug, w.member)
                .await
                .map(drop),
        ),
        (
            "unassign",
            challenge::unassign(&db, ws, by, slug, w.member)
                .await
                .map(drop),
        ),
        (
            "set_tags",
            challenge::set_tags(&db, ws, by, slug, &[]).await.map(drop),
        ),
        (
            "delete",
            challenge::delete_challenge(&db, &store(), ws, by, slug).await,
        ),
    ];
    for (op, result) in attempts {
        assert!(
            matches!(result, Err(ChallengeError::ChallengeNotFound)),
            "{op}: {result:?}"
        );
    }
}

/// Empty or blank text is stored as NULL, on creation and on update.
#[tokio::test]
async fn blank_optional_text_is_stored_as_null() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let created = challenge::create_challenge(
        &db,
        w.workspace,
        w.member,
        serde_json::from_value(json!({
            "name": "Blank", "category": "pwn",
            "description": "", "connection_info": "   ", "external_url": "",
        }))
        .unwrap(),
    )
    .await
    .expect("created");
    assert_eq!(
        (
            created.description,
            created.connection_info,
            created.external_url
        ),
        (None, None, None)
    );

    let filled = challenge::update_challenge(
        &db,
        w.workspace,
        w.member,
        &created.slug,
        patch(json!({"description": "x", "connection_info": "nc host 1", "external_url": "https://ctf.example/"})),
    )
    .await
    .expect("filled");
    assert!(
        filled.description.is_some()
            && filled.connection_info.is_some()
            && filled.external_url.is_some()
    );
    let cleared = challenge::update_challenge(
        &db,
        w.workspace,
        w.member,
        &created.slug,
        patch(json!({"description": " \n ", "connection_info": "", "external_url": "  "})),
    )
    .await
    .expect("cleared");
    assert_eq!(
        (
            cleared.description,
            cleared.connection_info,
            cleared.external_url
        ),
        (None, None, None)
    );
}

/// A name without a visible character, with a control or a bidirectional
/// control, or too long, is refused on creation and on rename.
#[tokio::test]
async fn a_name_without_visible_characters_is_refused() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Named").await;
    let long = "n".repeat(201);
    for raw in [
        "   ",
        "\u{200b}\u{200b}",
        "\u{3164}",
        "a\u{202e}b",
        "tab\there",
        long.as_str(),
    ] {
        let created = challenge::create_challenge(&db, w.workspace, w.member, input(raw)).await;
        assert!(
            matches!(created, Err(ChallengeError::InvalidName)),
            "create {raw:?}: {created:?}"
        );
        let renamed = challenge::update_challenge(
            &db,
            w.workspace,
            w.member,
            &made.slug,
            patch(json!({"name": raw})),
        )
        .await;
        assert!(
            matches!(renamed, Err(ChallengeError::InvalidName)),
            "rename {raw:?}: {renamed:?}"
        );
    }
    let trimmed =
        challenge::create_challenge(&db, w.workspace, w.member, input("  Baby ROP\u{200b} "))
            .await
            .expect("a padded name is trimmed");
    assert_eq!(trimmed.name, "Baby ROP");
}

/// An external URL is stored normalised, or refused when it is not an
/// absolute http(s) URL.
#[tokio::test]
async fn an_external_url_is_normalised_or_refused() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Linked").await;
    let set = challenge::update_challenge(
        &db,
        w.workspace,
        w.member,
        &made.slug,
        patch(json!({"external_url": " HTTPS://CTF.Example/Chall "})),
    )
    .await
    .expect("normalised");
    assert_eq!(
        set.external_url.as_deref(),
        Some("https://ctf.example/Chall")
    );
    for raw in [
        "javascript:alert(1)",
        "ftp://ctf.example/",
        "https://user:pw@ctf.example/",
    ] {
        let refused = challenge::update_challenge(
            &db,
            w.workspace,
            w.member,
            &made.slug,
            patch(json!({"external_url": raw})),
        )
        .await;
        assert!(
            matches!(refused, Err(ChallengeError::InvalidExternalUrl)),
            "{raw}: {refused:?}"
        );
    }
}

/// An unknown category is a 422, not a foreign-key failure; a known one is
/// stored as the table spells it.
#[tokio::test]
async fn an_unknown_category_is_refused_and_a_known_one_is_canonical() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let unknown = challenge::create_challenge(
        &db,
        w.workspace,
        w.member,
        serde_json::from_value(json!({"name": "Odd", "category": "no-such-category"})).unwrap(),
    )
    .await;
    assert!(
        matches!(unknown, Err(ChallengeError::UnknownCategory)),
        "got {unknown:?}"
    );
    let shouted = challenge::create_challenge(
        &db,
        w.workspace,
        w.member,
        serde_json::from_value(json!({"name": "Shouted", "category": " WEB "})).unwrap(),
    )
    .await
    .expect("a known category in capitals");
    assert_eq!(shouted.category, "web");
}

/// Only someone who can write on the workspace can be assigned: a stranger,
/// an excluded member and an unknown id are not members (404), a viewer is
/// read-only (422). A second assignment of the same person records nothing.
#[tokio::test]
async fn only_someone_who_can_write_can_be_assigned() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Assigned").await;
    let (ws, by, slug) = (w.workspace, w.member, made.slug.as_str());

    for (who, target) in [
        ("a stranger", w.stranger),
        ("an excluded member", w.excluded),
        ("an unknown id", Uuid::now_v7()),
    ] {
        let refused = challenge::assign(&db, ws, by, slug, target).await;
        assert!(
            matches!(refused, Err(ChallengeError::AssigneeNotFound)),
            "{who}: {refused:?}"
        );
    }
    for (who, target) in [("a viewer", w.viewer), ("a guest viewer", w.guest_viewer)] {
        let refused = challenge::assign(&db, ws, by, slug, target).await;
        assert!(
            matches!(refused, Err(ChallengeError::AssigneeReadOnly)),
            "{who}: {refused:?}"
        );
    }
    challenge::assign(&db, ws, by, slug, w.guest_member)
        .await
        .expect("a guest member");
    challenge::assign(&db, ws, by, slug, w.member)
        .await
        .expect("oneself");
    let twice = challenge::assign(&db, ws, by, slug, w.member)
        .await
        .expect("again");
    assert_eq!(assigned(&twice), [w.guest_member, w.member]);
    let feed = events(&db, made.id).await;
    assert_eq!(
        kinds(&feed),
        [
            "challenge.created",
            "challenge.assigned",
            "challenge.assigned"
        ]
    );
}

/// An assignee is shown as long as they have access, by the rule every route
/// applies, on a read as on the answer of a write. Their row stays, so they are
/// back in their place with their access.
#[tokio::test]
async fn an_assignee_is_shown_while_they_have_access() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.captain);
    let made = create(&db, ws, by, "Assigned").await;
    let everyone = [w.member, w.member2, w.guest_member, w.admin];
    for target in everyone {
        challenge::assign(&db, ws, by, &made.slug, target)
            .await
            .expect("assigned");
    }
    let shown = async |expected: &[Uuid], what: &str| {
        let read = challenge::get_challenge(&db, ws, w.viewer, &made.slug)
            .await
            .expect("readable");
        assert_eq!(assigned(&read), expected, "{what}, read");
        let written = challenge::set_status(&db, ws, by, &made.slug, OpenStatus::Todo)
            .await
            .expect("writable");
        assert_eq!(assigned(&written), expected, "{what}, written");
    };
    shown(&everyone, "all here").await;

    // Excluded, a guest removed, a member who left the team.
    member_row(&db, ws, w.member2, Membership::Excluded.as_str(), false).await;
    workspace_members::Entity::delete_by_id((ws, w.guest_member))
        .exec(&db)
        .await
        .expect("the guest leaves");
    let team = workspaces::Entity::find_by_id(ws)
        .one(&db)
        .await
        .expect("the workspace reads")
        .and_then(|workspace| workspace.team_id)
        .expect("a team workspace");
    team_members::Entity::delete_by_id((team, w.admin))
        .exec(&db)
        .await
        .expect("the admin leaves the team");
    shown(&[w.member], "three gone").await;

    // Less of a role, or a suspended account, is still someone there.
    member_row(&db, ws, w.member, "viewer", false).await;
    users::ActiveModel {
        id: Set(w.member),
        suspended_at: Set(Some(Utc::now().into())),
        ..Default::default()
    }
    .update(&db)
    .await
    .expect("suspended");
    shown(&[w.member], "a viewer").await;

    workspace_members::Entity::delete_by_id((ws, w.member2))
        .exec(&db)
        .await
        .expect("the exclusion is lifted");
    shown(&[w.member, w.member2], "one back").await;

    // Nobody but the owner of a solo workspace.
    let solo = create(&db, w.solo, w.owner, "Alone").await;
    let own = challenge::assign(&db, w.solo, w.owner, &solo.slug, w.owner)
        .await
        .expect("assigned");
    assert_eq!(assigned(&own), [w.owner]);
}

/// The creator and the solver keep their name once they have left: the list of
/// members no longer has it. Nobody is named once the account is gone.
#[tokio::test]
async fn a_creator_and_a_solver_keep_their_name_once_gone() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Named").await;
    let name = async |id: Uuid| {
        users::Entity::find_by_id(id)
            .one(&db)
            .await
            .expect("the account reads")
            .expect("it exists")
            .username
    };
    assert_eq!(
        made.created_by.map(|person| person.handle),
        Some(name(w.member).await)
    );
    solve(&db, w.workspace, w.member2, &made.slug)
        .await
        .expect("solved");
    for gone in [w.member, w.member2] {
        member_row(&db, w.workspace, gone, Membership::Excluded.as_str(), false).await;
    }
    let read = async || {
        challenge::get_challenge(&db, w.workspace, w.viewer, &made.slug)
            .await
            .expect("readable")
    };
    let shown = read().await;
    assert_eq!(
        shown.created_by.map(|person| person.handle),
        Some(name(w.member).await)
    );
    assert_eq!(
        shown.solved_by.map(|person| person.handle),
        Some(name(w.member2).await)
    );

    users::Entity::delete_by_id(w.member)
        .exec(&db)
        .await
        .expect("the account goes");
    let shown = read().await;
    assert_eq!(shown.created_by, None);
    assert_eq!(solver(&shown), Some(w.member2));
}

/// Someone excluded after being assigned can still be unassigned.
#[tokio::test]
async fn unassign_works_for_someone_excluded_since() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Excluded since").await;
    challenge::assign(&db, w.workspace, w.member, &made.slug, w.member2)
        .await
        .expect("assigned");
    member_row(
        &db,
        w.workspace,
        w.member2,
        Membership::Excluded.as_str(),
        false,
    )
    .await;

    let removed = challenge::unassign(&db, w.workspace, w.member, &made.slug, w.member2)
        .await
        .expect("an excluded assignee is still removable");
    assert!(removed.assignees.is_empty());
    let left = challenge_assignments::Entity::find()
        .filter(challenge_assignments::Column::ChallengeId.eq(made.id))
        .count(&db)
        .await
        .expect("countable");
    assert_eq!(left, 0, "gone, and not only hidden");
    challenge::unassign(&db, w.workspace, w.member, &made.slug, w.member2)
        .await
        .expect("removing nobody is a no-op");
    let feed = events(&db, made.id).await;
    assert_eq!(
        kinds(&feed),
        [
            "challenge.created",
            "challenge.assigned",
            "challenge.unassigned"
        ]
    );
}

/// Each write records exactly its line, with its payload and actor, and an
/// operation that changes nothing records nothing.
#[tokio::test]
async fn every_write_records_one_event() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.member);
    let made = challenge::create_challenge(&db, ws, by, input("Feed"))
        .await
        .expect("create");
    let slug = made.slug.as_str();
    challenge::update_challenge(
        &db,
        ws,
        by,
        slug,
        patch(json!({"points": 300, "name": "Feed 2"})),
    )
    .await
    .expect("update");
    challenge::set_status(&db, ws, by, slug, OpenStatus::InProgress)
        .await
        .expect("status");
    solve(&db, ws, by, slug).await.expect("solve");
    set_flag(&db, ws, by, slug, Some("CTF{x}"))
        .await
        .expect("flag");
    challenge::unsolve_challenge(&db, ws, by, slug)
        .await
        .expect("unsolve");
    challenge::assign(&db, ws, by, slug, w.member2)
        .await
        .expect("assign");
    challenge::unassign(&db, ws, by, slug, w.member2)
        .await
        .expect("unassign");
    let tag = insert_tag(&db, Some(ws), "feed").await;
    challenge::set_tags(&db, ws, by, slug, &[tag])
        .await
        .expect("tags");
    challenge::delete_challenge(&db, &store(), ws, by, slug)
        .await
        .expect("delete");

    let feed = events(&db, made.id).await;
    let expected = [
        (
            "challenge.created",
            json!({"name": "Feed", "category": "pwn"}),
        ),
        ("challenge.updated", json!({"fields": ["name", "points"]})),
        (
            "challenge.status_changed",
            json!({"from": "todo", "to": "in_progress"}),
        ),
        ("challenge.solved", json!({"points": 300})),
        ("challenge.updated", json!({"fields": ["flag"]})),
        ("challenge.unsolved", json!({"solved_by": w.member})),
        ("challenge.assigned", json!({"user_id": w.member2})),
        ("challenge.unassigned", json!({"user_id": w.member2})),
        ("challenge.updated", json!({"fields": ["tags"]})),
        (
            "challenge.deleted",
            json!({"name": "Feed 2", "category": "pwn", "notes": 0, "attachments": 0}),
        ),
    ];
    assert_eq!(feed.len(), expected.len(), "{feed:?}");
    for ((kind, payload), (expected_kind, expected_payload)) in feed.iter().zip(expected) {
        assert_eq!(kind, expected_kind);
        assert_eq!(payload, &expected_payload, "{kind}");
    }
    let actors: Vec<Option<Uuid>> = activity_log::Entity::find()
        .filter(activity_log::Column::TargetId.eq(made.id))
        .all(&db)
        .await
        .expect("readable")
        .into_iter()
        .map(|row| row.actor_id)
        .collect();
    assert!(
        actors.iter().all(|actor| *actor == Some(w.member)),
        "{actors:?}"
    );
}

/// An update that changes nothing writes nothing: no line, no new
/// `updated_at`.
#[tokio::test]
async fn an_update_that_changes_nothing_records_nothing() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Same").await;
    let same = challenge::update_challenge(
        &db,
        w.workspace,
        w.member,
        &made.slug,
        patch(json!({"name": "Same", "points": 100, "category": "PWN", "difficulty": null})),
    )
    .await
    .expect("a patch of the stored values");
    assert_eq!(same.updated_at, made.updated_at);
    assert_eq!(kinds(&events(&db, made.id).await), ["challenge.created"]);
}

/// A challenge whose name holds the word "flag" writes its line: the feed's
/// check looks at the keys of the payload, not at its values.
#[tokio::test]
async fn a_challenge_named_flag_checker_writes_its_event() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    for name in ["Flag checker", "flag"] {
        let made = create(&db, w.workspace, w.member, name).await;
        let feed = events(&db, made.id).await;
        assert_eq!(
            feed,
            [(
                "challenge.created".to_owned(),
                json!({"name": name, "category": "pwn"})
            )]
        );
    }
}

/// If the feed cannot be written, the change is not either: the line and
/// the change share a transaction. Checked with a trigger that refuses every
/// line, in a database of its own.
#[tokio::test]
async fn a_failed_event_write_rolls_the_change_back() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        ensure_categories(&db).await;
        let owner = create_user(&db).await;
        let workspace = create_workspace(&db, None, Some(owner), Settings::default()).await;
        let made = create(&db, workspace, owner, "Before").await;
        let (kept, refused_tag) = (
            insert_tag(&db, Some(workspace), "kept").await,
            insert_tag(&db, Some(workspace), "refused").await,
        );
        link(&db, made.id, kept).await;
        for sql in [
            "CREATE FUNCTION refuse_activity() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'activity refused by the test'; END $$",
            "CREATE TRIGGER refuse_activity BEFORE INSERT ON activity_log \
             FOR EACH ROW EXECUTE FUNCTION refuse_activity()",
        ] {
            db.execute_unprepared(sql)
                .await
                .expect("the trigger must install");
        }

        let refused = challenge::create_challenge(&db, workspace, owner, input("Atomic")).await;
        assert!(
            matches!(refused, Err(ChallengeError::Db(_))),
            "got {refused:?}"
        );
        let left = challenges::Entity::find()
            .filter(challenges::Column::WorkspaceId.eq(workspace))
            .all(&db)
            .await
            .expect("readable");
        assert_eq!(
            left.iter().map(|row| row.id).collect::<Vec<_>>(),
            [made.id],
            "the challenge must not outlive its line"
        );

        let refused = challenge::set_tags(&db, workspace, owner, &made.slug, &[refused_tag]).await;
        assert!(
            matches!(refused, Err(ChallengeError::Db(_))),
            "got {refused:?}"
        );
        let read = challenge::get_challenge(&db, workspace, owner, &made.slug)
            .await
            .expect("readable");
        assert_eq!(slugs(&read), ["kept"], "nor the tags outlive theirs");
        assert_eq!(read.updated_at, made.updated_at);
        db.close().await.ok();
    })
    .await;
}

/// A long name, or one `deunicode` lengthens, still gets a slug that
/// `ck_challenges_slug` admits; and a slug is matched without regard to case.
#[tokio::test]
async fn a_long_name_gets_a_slug_the_check_admits() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    for name in ["x".repeat(200), "\u{5317}\u{4eac}".repeat(100)] {
        let made = create(&db, w.workspace, w.member, &name).await;
        assert!(
            made.slug.len() <= 80,
            "{} is {} characters",
            made.slug,
            made.slug.len()
        );
        let read = challenge::get_challenge(&db, w.workspace, w.member, &made.slug.to_uppercase())
            .await
            .expect("a slug is matched without regard to case");
        assert_eq!(read.id, made.id);
    }
}

/// A challenge is reached only through its own workspace: its slug under
/// another workspace of the same team is not found, even for a member of
/// both.
#[tokio::test]
async fn a_challenge_is_reached_only_through_its_workspace() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let elsewhere = create(&db, w.other_workspace, w.captain, "Elsewhere").await;
    let (ws, by, slug) = (w.workspace, w.captain, elsewhere.slug.as_str());
    let attempts = [
        (
            "get",
            challenge::get_challenge(&db, ws, by, slug).await.map(drop),
        ),
        (
            "update",
            challenge::update_challenge(&db, ws, by, slug, patch(json!({"points": 1})))
                .await
                .map(drop),
        ),
        ("solve", solve(&db, ws, by, slug).await.map(drop)),
        (
            "assign",
            challenge::assign(&db, ws, by, slug, w.member)
                .await
                .map(drop),
        ),
        (
            "set_tags",
            challenge::set_tags(&db, ws, by, slug, &[]).await.map(drop),
        ),
        (
            "delete",
            challenge::delete_challenge(&db, &store(), ws, by, slug).await,
        ),
    ];
    for (op, result) in attempts {
        assert!(
            matches!(result, Err(ChallengeError::ChallengeNotFound)),
            "{op}: {result:?}"
        );
    }
}

/// An archive committed while a creation waits on the workspace row is seen
/// by it: the creation waits on the lock, then answers Archived.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archive_in_flight_is_seen_by_a_write() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;

    let archiving = db.begin().await.expect("a transaction must open");
    workspaces::Entity::find_by_id(w.workspace)
        .lock(LockType::NoKeyUpdate)
        .one(&archiving)
        .await
        .expect("the row must lock");
    workspaces::ActiveModel {
        id: Unchanged(w.workspace),
        archived: Set(true),
        ..Default::default()
    }
    .update(&archiving)
    .await
    .expect("the archive is written, not committed");

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, captain) = (w.workspace, w.captain);
    let creation = tokio::spawn(async move {
        challenge::create_challenge(&writer, workspace, captain, input("Racer")).await
    });
    assert!(
        reaches_lock(&db, writer_pid, || creation.is_finished()).await,
        "the creation must wait on the archive's lock"
    );

    archiving.commit().await.expect("the archive commits");
    let outcome = creation.await.expect("the creation task must not panic");
    assert!(
        matches!(
            outcome,
            Err(ChallengeError::Workspace(WorkspaceError::Archived))
        ),
        "got {outcome:?}"
    );
}

/// An assignment racing a deletion of the same challenge waits on its row,
/// then finds nothing: a 404, not a foreign-key failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_assignment_racing_a_deletion_finds_nothing() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Doomed").await;

    let deleting = db.begin().await.expect("a transaction must open");
    challenges::Entity::delete_by_id(made.id)
        .exec(&deleting)
        .await
        .expect("the deletion is written, not committed");

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, captain, member, slug) = (w.workspace, w.captain, w.member, made.slug.clone());
    let assignment =
        tokio::spawn(
            async move { challenge::assign(&writer, workspace, captain, &slug, member).await },
        );
    assert!(
        reaches_lock(&db, writer_pid, || assignment.is_finished()).await,
        "the assignment must wait on the deletion's lock"
    );

    deleting.commit().await.expect("the deletion commits");
    let outcome = assignment
        .await
        .expect("the assignment task must not panic");
    assert!(
        matches!(outcome, Err(ChallengeError::ChallengeNotFound)),
        "got {outcome:?}"
    );
}

/// The other way round: a deletion waits for an assignment in flight, then
/// takes it with the challenge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_racing_an_assignment_takes_it_along() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Assigned, then doomed").await;

    let assigning = db.begin().await.expect("a transaction must open");
    challenges::Entity::find_by_id(made.id)
        .lock(LockType::NoKeyUpdate)
        .one(&assigning)
        .await
        .expect("the row must lock");
    challenge_assignments::ActiveModel {
        challenge_id: Set(made.id),
        user_id: Set(w.member),
        assigned_at: Set(Utc::now().into()),
    }
    .insert(&assigning)
    .await
    .expect("the assignment is written, not committed");

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, captain, slug) = (w.workspace, w.captain, made.slug.clone());
    let deletion = tokio::spawn(async move {
        challenge::delete_challenge(&writer, &store(), workspace, captain, &slug).await
    });
    assert!(
        reaches_lock(&db, writer_pid, || deletion.is_finished()).await,
        "the deletion must wait on the assignment's lock"
    );

    assigning.commit().await.expect("the assignment commits");
    deletion
        .await
        .expect("the deletion task must not panic")
        .expect("the deletion goes through once the assignment is done");
    let left = challenge_assignments::Entity::find()
        .filter(challenge_assignments::Column::ChallengeId.eq(made.id))
        .all(&db)
        .await
        .expect("readable");
    assert!(left.is_empty(), "{left:?}");
}

/// A deletion that waited for a note sees it, and is refused: looked for
/// before the wait, someone else's note would have gone with the challenge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_racing_a_note_of_someone_else_sees_it() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Noted, not doomed").await;

    let writing = db.begin().await.expect("a transaction must open");
    challenges::Entity::find_by_id(made.id)
        .lock(LockType::NoKeyUpdate)
        .one(&writing)
        .await
        .expect("the row must lock");
    let note = insert_note(&writing, made.id, Some(w.member2)).await;

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, member, slug) = (w.workspace, w.member, made.slug.clone());
    let deletion = tokio::spawn(async move {
        challenge::delete_challenge(&writer, &store(), workspace, member, &slug).await
    });
    assert!(
        reaches_lock(&db, writer_pid, || deletion.is_finished()).await,
        "the deletion must wait on the note's lock"
    );

    writing.commit().await.expect("the note commits");
    let refused = deletion.await.expect("the deletion must not panic");
    assert!(
        matches!(refused, Err(ChallengeError::NotesOfOthers)),
        "got {refused:?}"
    );
    let kept = challenge_notes::Entity::find_by_id(note).one(&db).await;
    assert!(kept.expect("readable").is_some(), "the note is still there");
}

/// The same for a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_racing_a_file_of_someone_else_sees_it() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Attached, not doomed").await;

    let writing = db.begin().await.expect("a transaction must open");
    challenges::Entity::find_by_id(made.id)
        .lock(LockType::NoKeyUpdate)
        .one(&writing)
        .await
        .expect("the row must lock");
    let file = insert_file(&writing, w.workspace, made.id, Some(w.member2)).await;

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, member, slug) = (w.workspace, w.member, made.slug.clone());
    let deletion = tokio::spawn(async move {
        challenge::delete_challenge(&writer, &store(), workspace, member, &slug).await
    });
    assert!(
        reaches_lock(&db, writer_pid, || deletion.is_finished()).await,
        "the deletion must wait on the file's lock"
    );

    writing.commit().await.expect("the file commits");
    let refused = deletion.await.expect("the deletion must not panic");
    assert!(
        matches!(refused, Err(ChallengeError::AttachmentsOfOthers)),
        "got {refused:?}"
    );
    let kept = challenge_attachments::Entity::find_by_id(file)
        .one(&db)
        .await;
    assert!(kept.expect("readable").is_some(), "the file is still there");
}

/// A deletion that waited for a solve sees it, and is refused: looked at
/// before the wait, someone else's solve would have gone with the challenge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_racing_a_solve_of_someone_else_sees_it() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Solved, not doomed").await;

    let solving = db.begin().await.expect("a transaction must open");
    challenges::ActiveModel {
        id: Unchanged(made.id),
        status: Set("solved".to_owned()),
        solved_by: Set(Some(w.member2)),
        solved_at: Set(Some(Utc::now().into())),
        ..Default::default()
    }
    .update(&solving)
    .await
    .expect("the solve is written, not committed");

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, member, slug) = (w.workspace, w.member, made.slug.clone());
    let deletion = tokio::spawn(async move {
        challenge::delete_challenge(&writer, &store(), workspace, member, &slug).await
    });
    assert!(
        reaches_lock(&db, writer_pid, || deletion.is_finished()).await,
        "the deletion must wait on the solve's lock"
    );

    solving.commit().await.expect("the solve commits");
    let refused = deletion.await.expect("the deletion must not panic");
    assert!(
        matches!(refused, Err(ChallengeError::SolvedByOther)),
        "got {refused:?}"
    );
    assert_eq!(row(&db, made.id).await.solved_by, Some(w.member2));
}

/// The other way round: a solve that waited for a deletion finds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_solve_racing_a_deletion_finds_nothing() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Doomed, not solved").await;

    let deleting = db.begin().await.expect("a transaction must open");
    challenges::Entity::delete_by_id(made.id)
        .exec(&deleting)
        .await
        .expect("the deletion is written, not committed");

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, member, slug) = (w.workspace, w.member2, made.slug.clone());
    let solving =
        tokio::spawn(async move { solve_with(&writer, workspace, member, &slug, "CTF{x}").await });
    assert!(
        reaches_lock(&db, writer_pid, || solving.is_finished()).await,
        "the solve must wait on the deletion's lock"
    );

    deleting.commit().await.expect("the deletion commits");
    let refused = solving.await.expect("the solve must not panic");
    assert!(
        matches!(refused, Err(ChallengeError::ChallengeNotFound)),
        "got {refused:?}"
    );
}

/// The feed line of `kind` for a challenge, and its instant.
async fn dated(db: &DatabaseConnection, challenge_id: Uuid, kind: &str) -> DateTime<Utc> {
    activity_log::Entity::find()
        .filter(activity_log::Column::TargetId.eq(challenge_id))
        .filter(activity_log::Column::Type.eq(kind))
        .one(db)
        .await
        .expect("the feed must be readable")
        .unwrap_or_else(|| panic!("no {kind} line"))
        .created_at
        .into()
}

/// A write that waited for another on the same challenge is dated after it:
/// its line, its `solved_at` and its `updated_at`. The write in front takes
/// its instant once the other is seen waiting, so a waiting write dated
/// before its lock, or at the start of its transaction, would come first in
/// the feed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_that_waited_is_dated_after_the_one_it_waited_for() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Queue").await;

    let front = db.begin().await.expect("a transaction must open");
    challenges::Entity::find_by_id(made.id)
        .lock(LockType::NoKeyUpdate)
        .one(&front)
        .await
        .expect("the row must lock");

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, member, slug) = (w.workspace, w.member, made.slug.clone());
    let solve = tokio::spawn(async move { solve(&writer, workspace, member, &slug).await });
    assert!(
        reaches_lock(&db, writer_pid, || solve.is_finished()).await,
        "the solve must wait on the challenge's lock"
    );

    let front_at = Utc::now().trunc_subsecs(6);
    activity_service::record(
        &front,
        w.workspace,
        w.captain,
        front_at,
        &ActivityEvent::ChallengeStatusChanged {
            challenge_id: made.id,
            from: ChallengeStatus::Todo,
            to: ChallengeStatus::Blocked,
        },
    )
    .await
    .expect("the write in front records its line");
    front.commit().await.expect("the write in front commits");

    let solved = solve
        .await
        .expect("the solve task must not panic")
        .expect("the solve goes through");
    let line = dated(&db, made.id, "challenge.solved").await;
    assert!(
        line > front_at,
        "the solve waited, yet its line is dated {line}, before {front_at}"
    );
    assert_eq!(solved.solved_at, Some(line));
    assert_eq!(solved.updated_at, line);
    assert_eq!(
        kinds(&events(&db, made.id).await),
        [
            "challenge.created",
            "challenge.status_changed",
            "challenge.solved"
        ]
    );
}

/// A creation takes its instant once it holds the workspace: an event that
/// ends while it waits has ended for it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creation_that_waited_past_the_end_is_locked() {
    let db = connect().await;
    let w = world(
        &db,
        Settings {
            lock_after_end: true,
            ..Settings::default()
        },
    )
    .await;

    let closing = db.begin().await.expect("a transaction must open");
    workspaces::Entity::find_by_id(w.workspace)
        .lock(LockType::NoKeyUpdate)
        .one(&closing)
        .await
        .expect("the row must lock");

    let writer = single_connection(&url()).await;
    let writer_pid = backend_pid(&writer).await;
    let (workspace, captain) = (w.workspace, w.captain);
    let creation = tokio::spawn(async move {
        challenge::create_challenge(&writer, workspace, captain, input("Late")).await
    });
    assert!(
        reaches_lock(&db, writer_pid, || creation.is_finished()).await,
        "the creation must wait on the workspace's lock"
    );

    workspaces::ActiveModel {
        id: Unchanged(w.workspace),
        ends_at: Set(Some(Utc::now().into())),
        ..Default::default()
    }
    .update(&closing)
    .await
    .expect("the event ends now");
    closing.commit().await.expect("the end commits");

    let outcome = creation.await.expect("the creation task must not panic");
    assert!(
        matches!(outcome, Err(ChallengeError::Locked)),
        "got {outcome:?}"
    );
}

/// One instant per operation: the row and its line carry the same one.
#[tokio::test]
async fn a_row_and_its_line_carry_the_same_instant() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.member);
    let made = create(&db, ws, by, "Instants").await;
    let slug = made.slug.as_str();
    assert_eq!(made.created_at, made.updated_at);
    assert_eq!(
        dated(&db, made.id, "challenge.created").await,
        made.created_at
    );

    let updated = challenge::update_challenge(&db, ws, by, slug, patch(json!({"points": 3})))
        .await
        .expect("update");
    assert_eq!(
        dated(&db, made.id, "challenge.updated").await,
        updated.updated_at
    );
    let moved = challenge::set_status(&db, ws, by, slug, OpenStatus::Blocked)
        .await
        .expect("status");
    assert_eq!(
        dated(&db, made.id, "challenge.status_changed").await,
        moved.updated_at
    );
    let solved = solve(&db, ws, by, slug).await.expect("solve");
    assert_eq!(solved.solved_at, Some(solved.updated_at));
    assert_eq!(
        dated(&db, made.id, "challenge.solved").await,
        solved.updated_at
    );
    let unsolved = challenge::unsolve_challenge(&db, ws, by, slug)
        .await
        .expect("unsolve");
    assert_eq!(
        dated(&db, made.id, "challenge.unsolved").await,
        unsolved.updated_at
    );
    let assigned = challenge::assign(&db, ws, by, slug, w.member2)
        .await
        .expect("assign");
    assert_eq!(
        dated(&db, made.id, "challenge.assigned").await,
        assigned.assignees[0].assigned_at
    );
}

/// Setting the tags touches the challenge, at the instant of its line.
#[tokio::test]
async fn a_set_of_the_tags_and_its_line_carry_the_same_instant() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Instants").await;
    let tag = insert_tag(&db, Some(w.workspace), "now").await;
    let tagged = challenge::set_tags(&db, w.workspace, w.member, &made.slug, &[tag])
        .await
        .expect("tags");
    assert!(tagged.updated_at > made.updated_at);
    assert_eq!(
        dated(&db, made.id, "challenge.updated").await,
        tagged.updated_at
    );
}

/// Every operation answers with the challenge's tags, by slug, and a creation
/// with none.
#[tokio::test]
async fn a_challenge_is_shown_with_its_tags() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Tagged").await;
    assert!(made.tags.is_empty(), "{:?}", made.tags);
    // Inserted out of order, and one that sorts after the others.
    let system = format!("z{}", &Uuid::new_v4().simple().to_string()[..20]);
    let mut made_of = vec![insert_tag(&db, None, &system).await];
    for slug in ["rop", "c-x", "c++"] {
        made_of.push(insert_tag(&db, Some(w.workspace), slug).await);
    }
    for tag in &made_of {
        link(&db, made.id, *tag).await;
    }

    let (ws, by, slug) = (w.workspace, w.member, made.slug.as_str());
    let shown = [
        challenge::get_challenge(&db, ws, w.viewer, slug).await,
        challenge::update_challenge(&db, ws, by, slug, patch(json!({"points": 1}))).await,
        challenge::set_status(&db, ws, by, slug, OpenStatus::Blocked).await,
        solve(&db, ws, by, slug).await,
        challenge::unsolve_challenge(&db, ws, by, slug).await,
        challenge::assign(&db, ws, by, slug, w.member).await,
        challenge::unassign(&db, ws, by, slug, w.member).await,
        challenge::set_tags(&db, ws, by, slug, &made_of).await,
    ];
    for response in shown {
        let response = response.expect("a member may");
        assert_eq!(slugs(&response), ["c++", "c-x", "rop", &system]);
        assert!(response.tags[3].is_system && !response.tags[0].is_system);
    }
}

/// The database takes a link to a tag of another workspace; the service does
/// not show it.
#[tokio::test]
async fn a_tag_of_another_workspace_is_never_shown() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.captain, "Crossed").await;
    let foreign = insert_tag(&db, Some(w.other_workspace), "theirs").await;
    link(&db, made.id, foreign).await;

    let read = challenge::get_challenge(&db, w.workspace, w.viewer, &made.slug).await;
    assert!(
        matches!(read, Err(ChallengeError::DataIntegrity(id)) if id == made.id),
        "got {read:?}"
    );
}

/// The set replaces the one before it, whatever the order and the repeats,
/// and one that changes nothing writes nothing.
#[tokio::test]
async fn a_set_of_tags_replaces_the_one_before() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.member);
    let made = create(&db, ws, w.captain, "Replaced").await;
    let slug = made.slug.as_str();
    let a = insert_tag(&db, Some(ws), "a").await;
    let b = insert_tag(&db, Some(ws), "b").await;
    let c = insert_tag(&db, Some(ws), "c").await;

    let nothing = challenge::set_tags(&db, ws, by, slug, &[])
        .await
        .expect("no tag on a challenge that has none");
    assert_eq!(nothing.updated_at, made.updated_at);
    assert_eq!(kinds(&events(&db, made.id).await), ["challenge.created"]);

    let other = create(&db, ws, by, "Beside").await;
    challenge::set_tags(&db, ws, by, &other.slug, &[a, b])
        .await
        .expect("two tags on another challenge");

    let first = challenge::set_tags(&db, ws, by, slug, &[b, a, b])
        .await
        .expect("two tags");
    assert_eq!(slugs(&first), ["a", "b"]);
    let same = challenge::set_tags(&db, ws, by, slug, &[a, b])
        .await
        .expect("the same two");
    assert_eq!(slugs(&same), ["a", "b"]);
    assert_eq!(same.updated_at, first.updated_at);
    let replaced = challenge::set_tags(&db, ws, by, slug, &[c, b])
        .await
        .expect("one out, one in");
    assert_eq!(slugs(&replaced), ["b", "c"]);
    let cleared = challenge::set_tags(&db, ws, by, slug, &[])
        .await
        .expect("all out");
    assert!(cleared.tags.is_empty(), "{:?}", cleared.tags);
    let beside = challenge::get_challenge(&db, ws, by, &other.slug)
        .await
        .expect("readable");
    assert_eq!(
        slugs(&beside),
        ["a", "b"],
        "another challenge keeps its own"
    );

    let feed = events(&db, made.id).await;
    assert_eq!(feed.len(), 4, "one line per set that changes something");
    for line in &feed[1..] {
        assert_eq!(
            line,
            &("challenge.updated".to_owned(), json!({"fields": ["tags"]}))
        );
    }
}

/// A tag of another workspace is refused as one that does not exist, even for
/// a member of both, and refuses the whole set. A system tag is anyone's.
#[tokio::test]
async fn only_the_workspace_s_tags_and_the_system_ones_can_be_set() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.captain);
    let made = create(&db, ws, by, "Scoped").await;
    let own = insert_tag(&db, Some(ws), "own").await;
    let system = insert_tag(&db, None, &unique_tag()).await;
    let elsewhere = insert_tag(&db, Some(w.other_workspace), "theirs").await;
    challenge::set_tags(&db, ws, by, &made.slug, &[system])
        .await
        .expect("a system tag can be set");
    let before = events(&db, made.id).await;

    let mut answers = Vec::new();
    for unusable in [elsewhere, Uuid::now_v7(), Uuid::nil()] {
        for set in [vec![unusable], vec![own, unusable]] {
            let refused = challenge::set_tags(&db, ws, by, &made.slug, &set).await;
            assert!(
                matches!(refused, Err(ChallengeError::Tags(TagSetError::UnknownTag))),
                "got {refused:?}"
            );
            answers.push(format!("{refused:?}"));
        }
    }
    answers.dedup();
    assert_eq!(answers.len(), 1, "one answer for all: {answers:?}");

    let read = challenge::get_challenge(&db, ws, by, &made.slug)
        .await
        .expect("readable");
    let ids: Vec<Uuid> = read.tags.iter().map(|tag| tag.id).collect();
    assert_eq!(ids, [system], "a refused set changes nothing");
    assert_eq!(events(&db, made.id).await, before);
}

/// The bound counts what is sent, repeats included, and comes before the tags
/// are looked up.
#[tokio::test]
async fn a_challenge_carries_a_bounded_number_of_tags() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.member);
    let made = create(&db, ws, by, "Bounded").await;
    let mut ids = Vec::new();
    for n in 0..MAX_TAGS_PER_CHALLENGE {
        ids.push(insert_tag(&db, Some(ws), &format!("n{n}")).await);
    }
    let full = challenge::set_tags(&db, ws, by, &made.slug, &ids)
        .await
        .expect("as many as it may carry");
    assert_eq!(full.tags.len(), MAX_TAGS_PER_CHALLENGE);

    let extra = insert_tag(&db, Some(ws), "extra").await;
    for one_more in [extra, ids[0], Uuid::now_v7()] {
        let mut set = ids.clone();
        set.push(one_more);
        let refused = challenge::set_tags(&db, ws, by, &made.slug, &set).await;
        assert!(
            matches!(refused, Err(ChallengeError::Tags(TagSetError::TooManyTags))),
            "got {refused:?}"
        );
    }
}

type Setting = tokio::task::JoinHandle<Result<ChallengeResponse, ChallengeError>>;

/// Starts a set of the tags on a connection of its own, and says whether it
/// came to wait on a lock.
async fn set_in_background(
    db: &DatabaseConnection,
    (workspace, actor): (Uuid, Uuid),
    slug: &str,
    tag_ids: Vec<Uuid>,
) -> (Setting, bool) {
    let writer = single_connection(&url()).await;
    let pid = backend_pid(&writer).await;
    let slug = slug.to_owned();
    let setting = tokio::spawn(async move {
        challenge::set_tags(&writer, workspace, actor, &slug, &tag_ids).await
    });
    let waited = reaches_lock(db, pid, || setting.is_finished()).await;
    (setting, waited)
}

/// A set racing the deletion of one of its tags waits for it, then does not
/// know the tag: a 422, not a foreign-key failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_racing_a_tag_s_deletion_does_not_know_it() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Racing").await;
    let doomed = insert_tag(&db, Some(w.workspace), "doomed").await;

    let deleting = db.begin().await.expect("a transaction must open");
    tags::Entity::delete_by_id(doomed)
        .exec(&deleting)
        .await
        .expect("the deletion is written, not committed");
    let by = (w.workspace, w.member);
    let (setting, waited) = set_in_background(&db, by, &made.slug, vec![doomed]).await;
    assert!(waited, "the set must wait for the deletion");
    deleting.commit().await.expect("the deletion commits");

    let refused = setting.await.expect("the set must not panic");
    assert!(
        matches!(refused, Err(ChallengeError::Tags(TagSetError::UnknownTag))),
        "got {refused:?}"
    );
}

/// Two sets at once: the second waits for the first and replaces it, instead
/// of adding to a set it did not see.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_two_sets_at_once_the_last_one_stands() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Twice").await;
    let first = insert_tag(&db, Some(w.workspace), "first").await;
    let second = insert_tag(&db, Some(w.workspace), "second").await;

    // What a set in flight holds and has written.
    let setting = db.begin().await.expect("a transaction must open");
    challenges::Entity::find_by_id(made.id)
        .lock(LockType::NoKeyUpdate)
        .one(&setting)
        .await
        .expect("the row must lock");
    link(&setting, made.id, first).await;
    let by = (w.workspace, w.member);
    let (other, waited) = set_in_background(&db, by, &made.slug, vec![second]).await;
    assert!(waited, "the second set must wait for the first");
    let set_at = Utc::now();
    setting.commit().await.expect("the first set commits");

    let last = other
        .await
        .expect("the set must not panic")
        .expect("the second set goes through");
    assert_eq!(slugs(&last), ["second"]);
    assert!(last.updated_at >= set_at, "and is dated after its wait");
}

/// A rename in flight does not hold up a set of the same tag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_does_not_block_a_set() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let made = create(&db, w.workspace, w.member, "Renaming").await;
    let tag = insert_tag(&db, Some(w.workspace), "before").await;

    let renaming = db.begin().await.expect("a transaction must open");
    tags::ActiveModel {
        id: Unchanged(tag),
        slug: Set("after".to_owned()),
        ..Default::default()
    }
    .update(&renaming)
    .await
    .expect("the rename is written, not committed");
    let by = (w.workspace, w.member);
    let (setting, waited) = set_in_background(&db, by, &made.slug, vec![tag]).await;
    // Released first: a set that did wait must not outlive a failed test.
    renaming.commit().await.expect("the rename commits");
    let set = setting.await.expect("the set must not panic").expect("set");
    assert!(!waited, "the set must not wait for the rename");
    assert_eq!(slugs(&set), ["before"], "the rename was not committed yet");
}

/// The advisory lock the sessions paused by `close_gate` wait on.
const GATE: i64 = 0x6741_7465;

/// Stops every session set to `test.gated = 'yes'` on the first row it deletes
/// from `table`, that row locked, until the transaction returned ends.
async fn close_gate(db: &DatabaseConnection, table: &str) -> DatabaseTransaction {
    for sql in [
        "CREATE FUNCTION stop_at_gate() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF current_setting('test.gated', true) = 'yes' THEN \
         PERFORM pg_advisory_xact_lock_shared(TG_ARGV[0]::bigint); END IF; \
         RETURN OLD; END $$"
            .to_owned(),
        format!(
            "CREATE TRIGGER stop_at_gate BEFORE DELETE ON {table} \
             FOR EACH ROW EXECUTE FUNCTION stop_at_gate({GATE})"
        ),
    ] {
        db.execute_unprepared(&sql)
            .await
            .expect("the trigger must install");
    }
    let gate = db.begin().await.expect("a transaction must open");
    gate.execute_unprepared(&format!("SELECT pg_advisory_xact_lock({GATE})"))
        .await
        .expect("the gate closes");
    gate
}

/// Two sets and two deletions crossing on the same links all go through.
///
/// `challenge_tags` has a row lock per link, which nothing orders: a set takes
/// its challenge's links, a deletion its tag's, each in the order its plan
/// reads them. Were two deletions free to run at once, this would close a
/// cycle: the first set holds (one, a) and wants (one, b), which the deletion
/// of `b` holds while it wants (two, b), which the second set holds while it
/// wants (two, a), which the deletion of `a` holds while it wants (one, a).
/// The catalogue lock opens it, by keeping the second deletion out.
///
/// The order is imposed: the links are stored so that both deletions read them
/// the harmful way, the two sets are given opposite plans, and a trigger stops
/// each of them on its first link until all four are in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_deletions_and_two_sets_do_not_deadlock() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        ensure_categories(&db).await;
        let owner = create_user(&db).await;
        let ws = create_workspace(&db, None, Some(owner), Settings::default()).await;
        let one = create(&db, ws, owner, "One").await;
        let two = create(&db, ws, owner, "Two").await;
        // UUIDv7 ids: `a` sorts before `b`, in the primary key too.
        let a = insert_tag(&db, Some(ws), "a").await;
        let b = insert_tag(&db, Some(ws), "b").await;
        assert!(a < b);
        for (challenge, tag) in [(one.id, b), (two.id, b), (two.id, a), (one.id, a)] {
            link(&db, challenge, tag).await;
        }
        let gate = close_gate(&db, "challenge_tags").await;

        let here = scratch_url(&db).await;
        let mut sets = Vec::new();
        // The first follows the primary key, the second the table.
        for (slug, plan) in [(one.slug, "enable_seqscan"), (two.slug, "enable_indexscan")] {
            let writer = single_connection(&here).await;
            writer
                .execute_unprepared(&format!(
                    "SET test.gated = 'yes'; SET enable_bitmapscan = off; SET {plan} = off"
                ))
                .await
                .expect("the session must be set up");
            let pid = backend_pid(&writer).await;
            let set = tokio::spawn(async move {
                challenge::set_tags(&writer, ws, owner, &slug, &[])
                    .await
                    .map(drop)
            });
            assert!(
                reaches_lock(&db, pid, || set.is_finished()).await,
                "the set must stop at the gate"
            );
            sets.push(set);
        }
        // The premise, without which the test would prove nothing.
        let free: Vec<(Uuid, Uuid)> = challenge_tags::Entity::find()
            .lock_with_behavior(LockType::Update, LockBehavior::SkipLocked)
            .all(&db)
            .await
            .expect("readable")
            .into_iter()
            .map(|link| (link.challenge_id, link.tag_id))
            .collect();
        assert_eq!(
            free,
            [(one.id, b), (two.id, a)],
            "each set must hold one link, not the same tag's"
        );

        let mut deletions = Vec::new();
        for tag in [a, b] {
            let writer = single_connection(&here).await;
            let pid = backend_pid(&writer).await;
            let deletion =
                tokio::spawn(async move { tag_service::delete_tag(&writer, ws, owner, tag).await });
            assert!(
                reaches_lock(&db, pid, || deletion.is_finished()).await,
                "the deletion must wait"
            );
            deletions.push(deletion);
        }
        gate.commit().await.expect("the gate opens");

        for set in sets {
            set.await
                .expect("the set must not panic")
                .expect("the set goes through");
        }
        for deletion in deletions {
            deletion
                .await
                .expect("the deletion must not panic")
                .expect("the deletion goes through");
        }
        db.close().await.ok();
    })
    .await;
}

/// A tag two notes of a challenge carry, deleted while the challenge is: both
/// go through.
///
/// Each deletion takes the links of both notes, by a cascade: the challenge's
/// note after note, the tag's in the order the links are stored. Free to run at
/// once, the first would hold (one, tag) and want (two, tag), which the second
/// would hold while it wants (one, tag). The catalogue lock, which both take
/// first, keeps the second one out.
///
/// The order is imposed: the links are stored the harmful way, and a trigger
/// stops the deletion of the challenge on its first link until the other one
/// waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tag_and_a_challenge_deleted_at_once_do_not_deadlock() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        ensure_categories(&db).await;
        let owner = create_user(&db).await;
        let ws = create_workspace(&db, None, Some(owner), Settings::default()).await;
        let made = create(&db, ws, owner, "Crossed").await;
        let one = insert_note(&db, made.id, Some(owner)).await;
        let two = insert_note(&db, made.id, Some(owner)).await;
        let tag = insert_tag(&db, Some(ws), "crossed").await;
        for note in [two, one] {
            challenge_note_tags::ActiveModel {
                note_id: Set(note),
                tag_id: Set(tag),
            }
            .insert(&db)
            .await
            .expect("the link must insert");
        }
        let gate = close_gate(&db, "challenge_note_tags").await;

        let here = scratch_url(&db).await;
        let writer = single_connection(&here).await;
        writer
            .execute_unprepared("SET test.gated = 'yes'")
            .await
            .expect("the session must be set up");
        let pid = backend_pid(&writer).await;
        let slug = made.slug.clone();
        let of_challenge = tokio::spawn(async move {
            challenge::delete_challenge(&writer, &store(), ws, owner, &slug).await
        });
        assert!(
            reaches_lock(&db, pid, || of_challenge.is_finished()).await,
            "the deletion of the challenge must stop at the gate"
        );
        // The premise, without which the test would prove nothing.
        let free: Vec<Uuid> = challenge_note_tags::Entity::find()
            .lock_with_behavior(LockType::Update, LockBehavior::SkipLocked)
            .all(&db)
            .await
            .expect("readable")
            .into_iter()
            .map(|link| link.note_id)
            .collect();
        assert_eq!(free, [two], "it must hold the link stored last");

        let writer = single_connection(&here).await;
        let pid = backend_pid(&writer).await;
        let of_tag =
            tokio::spawn(async move { tag_service::delete_tag(&writer, ws, owner, tag).await });
        assert!(
            reaches_lock(&db, pid, || of_tag.is_finished()).await,
            "the deletion of the tag must wait"
        );
        gate.commit().await.expect("the gate opens");

        of_challenge
            .await
            .expect("the deletion must not panic")
            .expect("the deletion of the challenge goes through");
        of_tag
            .await
            .expect("the deletion must not panic")
            .expect("the deletion of the tag goes through");
        db.close().await.ok();
    })
    .await;
}

/// The deletion of a challenge, a set of its tags and the deletion of one of
/// them all go through, whichever comes first.
///
/// This is what the order of the locks is for. With the catalogue taken after
/// the challenge, the first deletion would hold the challenge and want the
/// catalogue, which the second would hold while it wants the tag, which the set
/// would hold while it wants the challenge.
///
/// The order is imposed: a transaction holds the challenge until each of the
/// three waits, the deletion of the challenge first in the queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_locks_are_taken_in_an_order_that_makes_no_cycle() {
    let db = connect().await;
    let w = world(&db, Settings::default()).await;
    let (ws, by) = (w.workspace, w.captain);
    let made = create(&db, ws, by, "Queued").await;
    let tag = insert_tag(&db, Some(ws), "queued").await;
    let holder = db.begin().await.expect("a transaction must open");
    challenges::Entity::find_by_id(made.id)
        .lock(LockType::NoKeyUpdate)
        .one(&holder)
        .await
        .expect("the row must lock");

    let writer = single_connection(&url()).await;
    let pid = backend_pid(&writer).await;
    let slug = made.slug.clone();
    let of_challenge =
        tokio::spawn(
            async move { challenge::delete_challenge(&writer, &store(), ws, by, &slug).await },
        );
    assert!(
        reaches_lock(&db, pid, || of_challenge.is_finished()).await,
        "the deletion of the challenge must wait for it"
    );
    let (setting, waited) = set_in_background(&db, (ws, by), &made.slug, vec![tag]).await;
    assert!(waited, "the set must wait for the challenge");
    let writer = single_connection(&url()).await;
    let pid = backend_pid(&writer).await;
    let of_tag = tokio::spawn(async move { tag_service::delete_tag(&writer, ws, by, tag).await });
    assert!(
        reaches_lock(&db, pid, || of_tag.is_finished()).await,
        "the deletion of the tag must wait"
    );
    holder.commit().await.expect("the challenge is released");

    let deleted = of_challenge.await.expect("the deletion must not panic");
    let set = setting.await.expect("the set must not panic");
    let untagged = of_tag.await.expect("the deletion must not panic");
    assert!(deleted.is_ok(), "got {deleted:?}");
    assert!(
        matches!(set, Err(ChallengeError::ChallengeNotFound)),
        "got {set:?}"
    );
    assert!(untagged.is_ok(), "got {untagged:?}");
}

/// The URL of the scratch database behind `db`.
async fn scratch_url(db: &DatabaseConnection) -> String {
    let name: String = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT current_database()::text AS name",
        ))
        .await
        .expect("the name query must succeed")
        .expect("one row")
        .try_get("", "name")
        .expect("a name");
    let url = url();
    let (server, _) = url
        .rsplit_once('/')
        .expect("the database URL must contain a database name");
    format!("{server}/{name}")
}

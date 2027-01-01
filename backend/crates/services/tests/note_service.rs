//! `note_service` against a real Postgres: who may do what, the refusals and
//! their order, revisions, what a list shows, what the feed and the logs get,
//! and what holds when two writes meet.
//!
//! Runs against the shared test database, on rows of the test's own; what
//! needs a schema of its own takes a throwaway database. The services come
//! from `test_env`.

use std::error::Error;

use chrono::{DateTime, Duration, Utc};
use domain::dto::challenge::ChallengeResponse;
use domain::dto::note::{CreateNoteInput, NoteKind, NoteResponse, NoteSummary, UpdateNoteInput};
use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{
    activity_log, categories, challenge_note_tags, challenge_notes, challenges, tags, team_members,
    teams, users, workspace_members, workspaces,
};
use migration::MigratorTrait;
use sea_orm::sea_query::{LockType, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use serde_json::{Value, json};
use services::challenge_service::{self, ChallengeError};
use services::log_error::brief;
use services::note_service::{self, NOTES_PER_PAGE, NoteError};
use services::quotas::{MAX_NOTES_PER_CHALLENGE, MAX_TAGS_PER_NOTE};
use services::revision::RevisionError;
use services::tag_service::TagSetError;
use services::workspace_service::WorkspaceError;
use tokio::task::JoinHandle;
use uuid::Uuid;

#[path = "common/lock_waits.rs"]
mod lock_waits;
#[path = "common/logs.rs"]
mod logs;
#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/shared.rs"]
mod shared;

use lock_waits::{backend_pid, reaches_lock, single_connection};
use logs::Logs;
use scratch::in_scratch_database;

async fn connect() -> DatabaseConnection {
    let db = shared::connect().await;
    ensure_category(&db).await;
    db
}

/// The category the tests use, as the seed writes it: the suite does not run
/// the seed, and a fresh database has none.
async fn ensure_category<C: ConnectionTrait>(db: &C) {
    categories::Entity::insert(categories::ActiveModel {
        slug: Set("pwn".to_owned()),
        color: Set("rose".to_owned()),
        display_order: Set(20),
    })
    .on_conflict(
        OnConflict::column(categories::Column::Slug)
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .await
    .expect("the category must be writable");
}

async fn create_user(db: &DatabaseConnection) -> Uuid {
    users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("note-{}", Uuid::now_v7().simple())),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

async fn create_workspace(
    db: &DatabaseConnection,
    team: Option<Uuid>,
    owner: Option<Uuid>,
) -> Uuid {
    workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(team),
        owner_id: Set(owner),
        slug: Set(format!("note-{}", Uuid::now_v7().simple())),
        name: Set("Notes".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set(if team.is_some() { "team" } else { "solo" }.to_owned()),
        default_writeup_visibility: Set("draft".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture workspace must insert")
    .id
}

async fn set_team_role(db: &DatabaseConnection, team: Uuid, user: Uuid, role: TeamRole) {
    team_members::Entity::insert(team_members::ActiveModel {
        team_id: Set(team),
        user_id: Set(user),
        role: Set(role.as_str().to_owned()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::columns([team_members::Column::TeamId, team_members::Column::UserId])
            .update_column(team_members::Column::Role)
            .to_owned(),
    )
    .exec_without_returning(db)
    .await
    .expect("the team role must be set");
}

/// A team workspace with a challenge, a second workspace of the same team, and
/// everyone a rule distinguishes. The challenge is `member`'s.
struct World {
    team: Uuid,
    workspace: Uuid,
    other_workspace: Uuid,
    captain: Uuid,
    admin: Uuid,
    member: Uuid,
    member2: Uuid,
    viewer: Uuid,
    guest_member: Uuid,
    guest_viewer: Uuid,
    excluded: Uuid,
    challenge: ChallengeResponse,
}

async fn world(db: &DatabaseConnection) -> World {
    let captain = create_user(db).await;
    let team = teams::ActiveModel {
        id: Set(Uuid::now_v7()),
        slug: Set(format!("note-{}", Uuid::now_v7().simple())),
        name: Set("Notes".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert")
    .id;
    set_team_role(db, team, captain, TeamRole::Captain).await;
    let mut people = Vec::new();
    for role in [
        TeamRole::Admin,
        TeamRole::Member,
        TeamRole::Member,
        TeamRole::Viewer,
        TeamRole::Member,
    ] {
        let user = create_user(db).await;
        set_team_role(db, team, user, role).await;
        people.push(user);
    }
    let [admin, member, member2, viewer, excluded] = people[..] else {
        unreachable!("one user per role above");
    };

    let workspace = create_workspace(db, Some(team), None).await;
    let other_workspace = create_workspace(db, Some(team), None).await;
    let (guest_member, guest_viewer) = (create_user(db).await, create_user(db).await);
    for (user, role, is_guest) in [
        (guest_member, "member", true),
        (guest_viewer, "viewer", true),
        (excluded, Membership::Excluded.as_str(), false),
    ] {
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

    World {
        team,
        workspace,
        other_workspace,
        captain,
        admin,
        member,
        member2,
        viewer,
        guest_member,
        guest_viewer,
        excluded,
        challenge: create_challenge(db, workspace, member).await,
    }
}

async fn create_challenge(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
) -> ChallengeResponse {
    let input = serde_json::from_value(json!({"name": "Baby ROP", "category": "pwn"}))
        .expect("a valid creation");
    challenge_service::create_challenge(db, workspace, actor, input)
        .await
        .expect("the fixture challenge must be created")
}

async fn set_workspace(db: &DatabaseConnection, change: workspaces::ActiveModel) {
    change.update(db).await.expect("the workspace must update");
}

async fn archive(db: &DatabaseConnection, workspace: Uuid) {
    let archived = workspaces::ActiveModel {
        id: Unchanged(workspace),
        archived: Set(true),
        ..Default::default()
    };
    set_workspace(db, archived).await;
}

fn text(title: &str, body: &str) -> CreateNoteInput {
    CreateNoteInput {
        title: title.to_owned(),
        kind: NoteKind::Plan,
        body: body.to_owned(),
    }
}

/// A change of the body alone, made from `revision`.
fn body_from(revision: i32, body: &str) -> UpdateNoteInput {
    UpdateNoteInput {
        revision,
        title: None,
        kind: None,
        body: Some(body.to_owned()),
    }
}

/// A note of `author` on the world's challenge.
async fn add(db: &DatabaseConnection, w: &World, author: Uuid) -> NoteResponse {
    let input = text("Plan", "leak, then rop");
    note_service::create_note(db, w.workspace, author, &w.challenge.slug, input)
        .await
        .expect("the fixture note must be written")
}

/// The note as the table holds it.
async fn row(db: &DatabaseConnection, note: Uuid) -> Option<challenge_notes::Model> {
    challenge_notes::Entity::find_by_id(note)
        .one(db)
        .await
        .expect("the note must be readable")
}

async fn note_ids(db: &DatabaseConnection, challenge: Uuid) -> Vec<Uuid> {
    challenge_notes::Entity::find()
        .filter(challenge_notes::Column::ChallengeId.eq(challenge))
        .order_by_asc(challenge_notes::Column::Id)
        .all(db)
        .await
        .expect("the notes must be readable")
        .into_iter()
        .map(|note| note.id)
        .collect()
}

/// `count` notes written behind the service's back.
async fn fill<C: ConnectionTrait>(db: &C, challenge: Uuid, author: Uuid, count: u64) {
    challenge_notes::Entity::insert_many((0..count).map(|n| challenge_notes::ActiveModel {
        challenge_id: Set(challenge),
        author_id: Set(Some(author)),
        title: Set(format!("Note {n}")),
        ..Default::default()
    }))
    .exec_without_returning(db)
    .await
    .expect("the notes must insert");
}

/// A tag of `workspace`, or a system one for `None`.
async fn insert_tag(db: &DatabaseConnection, workspace: Option<Uuid>, slug: &str) -> Uuid {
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

/// A tag put on a note behind the service's back.
async fn link(db: &DatabaseConnection, note: Uuid, tag: Uuid) {
    challenge_note_tags::ActiveModel {
        note_id: Set(note),
        tag_id: Set(tag),
    }
    .insert(db)
    .await
    .expect("the database takes the link");
}

/// The slugs a note shows, in its order.
fn slugs(note: &NoteResponse) -> Vec<&str> {
    note.tags.iter().map(|tag| tag.slug.as_str()).collect()
}

/// What the purge of the author's account does to a note.
async fn forget_author(db: &DatabaseConnection, note: Uuid) {
    challenge_notes::ActiveModel {
        id: Unchanged(note),
        author_id: Set(None),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the note must update");
}

/// The feed of a workspace, oldest first.
async fn feed(db: &DatabaseConnection, workspace: Uuid) -> Vec<activity_log::Model> {
    activity_log::Entity::find()
        .filter(activity_log::Column::WorkspaceId.eq(workspace))
        .order_by_asc(activity_log::Column::CreatedAt)
        .order_by_asc(activity_log::Column::Id)
        .all(db)
        .await
        .expect("the feed must be readable")
}

/// The refusal of an operation, whose response has no `Debug` to print.
fn refusal<T>(result: Result<T, NoteError>) -> NoteError {
    match result {
        Ok(_) => panic!("the operation must be refused"),
        Err(refusal) => refusal,
    }
}

/// The status each answer is documented to become. Anything that would be a
/// 500 fails the test.
fn status<T>(result: Result<T, NoteError>) -> u16 {
    match result {
        Ok(_) => 200,
        Err(
            NoteError::NoteNotFound
            | NoteError::Challenge(
                ChallengeError::ChallengeNotFound
                | ChallengeError::Workspace(WorkspaceError::WorkspaceNotFound),
            ),
        ) => 404,
        Err(NoteError::NotAuthor | NoteError::Challenge(ChallengeError::InsufficientRole)) => 403,
        Err(
            NoteError::Revision(_)
            | NoteError::Challenge(ChallengeError::Workspace(WorkspaceError::Archived)),
        ) => 409,
        Err(
            NoteError::InvalidTitle
            | NoteError::BodyTooLong
            | NoteError::InvalidBody
            | NoteError::NoteQuotaReached
            | NoteError::Tags(TagSetError::UnknownTag | TagSetError::TooManyTags),
        ) => 422,
        Err(other) => panic!("not a refusal: {other}"),
    }
}

/// Every operation for every kind of access. Everyone in the workspace reads,
/// a Member writes, only the author changes a note or its tags, whatever the
/// role, and an Admin deletes anyone's. A stranger, an excluded member and the owner of
/// another workspace get 404 on everything.
#[tokio::test]
async fn the_permission_matrix_holds() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let elsewhere = create_user(&db).await;
    create_workspace(&db, None, Some(elsewhere)).await;

    // Reads, a creation, then a change and a deletion of someone else's note.
    for (who, actor, read, create, change, delete) in [
        ("captain", w.captain, 200, 200, 403, 200),
        ("admin", w.admin, 200, 200, 403, 200),
        ("member", w.member2, 200, 200, 403, 403),
        ("guest member", w.guest_member, 200, 200, 403, 403),
        ("viewer", w.viewer, 200, 403, 403, 403),
        ("guest viewer", w.guest_viewer, 200, 403, 403, 403),
        ("excluded", w.excluded, 404, 404, 404, 404),
        ("stranger", create_user(&db).await, 404, 404, 404, 404),
        ("the owner of another", elsewhere, 404, 404, 404, 404),
    ] {
        let theirs = add(&db, &w, w.member).await.id;
        let got = [
            status(note_service::list_notes(&db, ws, actor, slug, None).await),
            status(note_service::get_note(&db, ws, actor, slug, theirs).await),
            status(
                note_service::update_note(&db, ws, actor, slug, theirs, body_from(1, "mine")).await,
            ),
            status(note_service::set_note_tags(&db, ws, actor, slug, theirs, &[]).await),
            status(note_service::delete_note(&db, ws, actor, slug, theirs).await),
        ];
        assert_eq!(got, [read, read, change, change, delete], "{who}");

        let own = note_service::create_note(&db, ws, actor, slug, text("Own", "")).await;
        let id = own.as_ref().ok().map(|note| note.id);
        assert_eq!(status(own), create, "{who} creates");
        if let Some(id) = id {
            let got = [
                status(
                    note_service::update_note(&db, ws, actor, slug, id, body_from(1, "mine")).await,
                ),
                status(note_service::set_note_tags(&db, ws, actor, slug, id, &[]).await),
                status(note_service::delete_note(&db, ws, actor, slug, id).await),
            ];
            assert_eq!(got, [200; 3], "{who} on their own note");
        }
    }
}

/// An author made a viewer reads their note and does nothing else to it; gone
/// from the team they get 404, while the note stays under their name; back,
/// they find it again.
#[tokio::test]
async fn an_author_keeps_their_notes_as_long_as_they_may_write() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let note = add(&db, &w, w.member).await.id;
    let change =
        async |body| status(note_service::update_note(&db, ws, w.member, slug, note, body).await);

    set_team_role(&db, w.team, w.member, TeamRole::Viewer).await;
    assert_eq!(change(body_from(1, "a")).await, 403);
    let deleted = note_service::delete_note(&db, ws, w.member, slug, note).await;
    assert_eq!(status(deleted), 403, "their own note, as a viewer");

    team_members::Entity::delete_many()
        .filter(team_members::Column::UserId.eq(w.member))
        .exec(&db)
        .await
        .expect("the member must leave");
    assert_eq!(change(body_from(1, "a")).await, 404);
    let read = note_service::get_note(&db, ws, w.viewer, slug, note)
        .await
        .expect("the note is still there");
    let author = read.author.expect("their account is too");
    assert_eq!(author.user_id, w.member);

    set_team_role(&db, w.team, w.member, TeamRole::Member).await;
    assert_eq!(change(body_from(1, "a")).await, 200);
}

/// Once its author's account is gone a note is shown without one. Nobody
/// changes it any more, and only an Admin deletes it.
#[tokio::test]
async fn a_note_without_an_author_is_deleted_by_an_admin_only() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let note = add(&db, &w, w.member).await.id;
    forget_author(&db, note).await;

    let read = note_service::get_note(&db, ws, w.viewer, slug, note).await;
    assert_eq!(read.expect("readable").author, None);
    let listed = note_service::list_notes(&db, ws, w.viewer, slug, None).await;
    assert_eq!(listed.expect("readable").notes[0].author, None);
    for actor in [w.member, w.admin] {
        let change = body_from(1, "mine");
        let changed = note_service::update_note(&db, ws, actor, slug, note, change).await;
        assert_eq!(status(changed), 403);
        let tagged = note_service::set_note_tags(&db, ws, actor, slug, note, &[]).await;
        assert_eq!(status(tagged), 403);
    }
    let by = async |actor| status(note_service::delete_note(&db, ws, actor, slug, note).await);
    assert_eq!(by(w.member).await, 403);
    assert_eq!(by(w.admin).await, 200);
    let line = feed(&db, ws).await.pop().expect("a line");
    assert_eq!(line.payload["author_id"], Value::Null);
}

/// A note of another challenge, one of another workspace and an id nobody has
/// are one answer, for every operation, and the notes are left alone.
#[tokio::test]
async fn a_note_of_another_challenge_is_an_unknown_one() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let mut foreign = Vec::new();
    for workspace in [ws, w.other_workspace] {
        let other = create_challenge(&db, workspace, w.member).await;
        let note =
            note_service::create_note(&db, workspace, w.member, &other.slug, text("Theirs", ""))
                .await
                .expect("written");
        foreign.push(note.id);
    }

    for id in foreign.iter().copied().chain([Uuid::now_v7()]) {
        // The admin too: nothing but the note stands in the way.
        for actor in [w.member, w.admin] {
            let change = body_from(1, "mine");
            for refused in [
                note_service::get_note(&db, ws, actor, slug, id)
                    .await
                    .map(drop),
                note_service::update_note(&db, ws, actor, slug, id, change)
                    .await
                    .map(drop),
                note_service::set_note_tags(&db, ws, actor, slug, id, &[])
                    .await
                    .map(drop),
                note_service::delete_note(&db, ws, actor, slug, id).await,
            ] {
                let refused = refusal(refused);
                assert!(matches!(refused, NoteError::NoteNotFound), "got {refused}");
            }
        }
    }
    for id in foreign {
        assert_eq!(row(&db, id).await.expect("still there").revision, 1);
    }
}

/// Each case breaks everything the later ones do, so that only the order says
/// which refusal comes out.
#[tokio::test]
async fn refusals_come_in_the_documented_order() {
    let db = connect().await;
    let w = world(&db).await;
    let ws = w.workspace;
    let slug = w.challenge.slug.as_str();
    let note = add(&db, &w, w.member).await.id;
    let stranger = create_user(&db).await;
    let nowhere = Uuid::now_v7();
    let bad = || body_from(9, "a\0b");
    let stale = || body_from(9, "late");

    let create = async |actor, slug, input| {
        refusal(note_service::create_note(&db, ws, actor, slug, input).await)
    };
    let update = async |actor, slug, note, input| {
        refusal(note_service::update_note(&db, ws, actor, slug, note, input).await)
    };
    let delete = async |actor, slug, note| {
        refusal(note_service::delete_note(&db, ws, actor, slug, note).await)
    };
    let tag = async |actor, slug, note, tag_ids: &[Uuid]| {
        refusal(note_service::set_note_tags(&db, ws, actor, slug, note, tag_ids).await)
    };
    let hidden = |error: NoteError| {
        matches!(
            error,
            NoteError::Challenge(ChallengeError::Workspace(WorkspaceError::WorkspaceNotFound))
        )
    };
    let low_role = |error: NoteError| {
        matches!(
            error,
            NoteError::Challenge(ChallengeError::InsufficientRole)
        )
    };
    let no_challenge = |error: NoteError| {
        matches!(
            error,
            NoteError::Challenge(ChallengeError::ChallengeNotFound)
        )
    };
    let archived = |error: NoteError| {
        matches!(
            error,
            NoteError::Challenge(ChallengeError::Workspace(WorkspaceError::Archived))
        )
    };

    // Reads: the workspace, the challenge, the note.
    let read =
        async |actor, slug| refusal(note_service::get_note(&db, ws, actor, slug, nowhere).await);
    let list = async |actor| refusal(note_service::list_notes(&db, ws, actor, "nope", None).await);
    assert!(hidden(read(stranger, "nope").await));
    assert!(hidden(list(stranger).await));
    assert!(no_challenge(read(w.viewer, "nope").await));
    assert!(no_challenge(read(w.viewer, "no\0pe").await));
    assert!(no_challenge(list(w.viewer).await));
    assert!(matches!(
        read(w.viewer, slug).await,
        NoteError::NoteNotFound
    ));

    // A creation: the quota comes last.
    fill(&db, w.challenge.id, w.member, MAX_NOTES_PER_CHALLENGE - 1).await;
    assert!(hidden(create(stranger, "nope", text("", "a\0b")).await));
    assert!(low_role(create(w.viewer, "nope", text("", "a\0b")).await));
    assert!(matches!(
        create(w.member, "nope", text("", "a\0b")).await,
        NoteError::InvalidTitle
    ));
    assert!(matches!(
        create(w.member, "nope", text("t", "a\0b")).await,
        NoteError::InvalidBody
    ));
    assert!(no_challenge(create(w.member, "nope", text("t", "")).await));
    assert!(matches!(
        create(w.member, slug, text("t", "")).await,
        NoteError::NoteQuotaReached
    ));

    // A change: the revision comes last.
    assert!(hidden(update(stranger, "nope", nowhere, bad()).await));
    assert!(low_role(update(w.viewer, "nope", nowhere, bad()).await));
    assert!(matches!(
        update(w.member, "nope", nowhere, bad()).await,
        NoteError::InvalidBody
    ));
    assert!(no_challenge(
        update(w.member, "nope", nowhere, stale()).await
    ));
    assert!(matches!(
        update(w.member, slug, nowhere, stale()).await,
        NoteError::NoteNotFound
    ));
    assert!(matches!(
        update(w.admin, slug, note, stale()).await,
        NoteError::NotAuthor
    ));
    assert!(matches!(
        update(w.member, slug, note, stale()).await,
        NoteError::Revision(RevisionError::Stale {
            expected: 9,
            current: 1
        })
    ));

    // A deletion: whose note it is comes last.
    assert!(hidden(delete(stranger, "nope", nowhere).await));
    assert!(low_role(delete(w.viewer, "nope", nowhere).await));
    assert!(no_challenge(delete(w.member, "nope", nowhere).await));
    assert!(matches!(
        delete(w.member2, slug, nowhere).await,
        NoteError::NoteNotFound
    ));
    assert!(low_role(delete(w.member2, slug, note).await));

    // The tags: too many, then unknown, before anything about the note.
    let unknown = [nowhere];
    let many = [nowhere; MAX_TAGS_PER_NOTE + 1];
    assert!(hidden(tag(stranger, "nope", nowhere, &many).await));
    assert!(low_role(tag(w.viewer, "nope", nowhere, &many).await));
    assert!(matches!(
        tag(w.member, "nope", nowhere, &many).await,
        NoteError::Tags(TagSetError::TooManyTags)
    ));
    assert!(matches!(
        tag(w.member, "nope", nowhere, &unknown).await,
        NoteError::Tags(TagSetError::UnknownTag)
    ));
    assert!(no_challenge(tag(w.member, "nope", nowhere, &[]).await));
    assert!(matches!(
        tag(w.member, slug, nowhere, &[]).await,
        NoteError::NoteNotFound
    ));
    assert!(matches!(
        tag(w.admin, slug, note, &[]).await,
        NoteError::NotAuthor
    ));

    // The archive: after the role, before the input.
    archive(&db, ws).await;
    assert!(low_role(create(w.viewer, "nope", text("", "")).await));
    assert!(low_role(update(w.viewer, "nope", nowhere, bad()).await));
    assert!(low_role(delete(w.viewer, "nope", nowhere).await));
    assert!(archived(create(w.member, "nope", text("", "")).await));
    assert!(archived(update(w.member, "nope", nowhere, bad()).await));
    assert!(archived(delete(w.member, "nope", nowhere).await));
    assert!(low_role(tag(w.viewer, "nope", nowhere, &many).await));
    assert!(archived(tag(w.member, "nope", nowhere, &many).await));
}

/// Notes are progress: the end of the event freezes nothing here, on a
/// workspace that locks its metadata too. An archive refuses every write and
/// no read.
#[tokio::test]
async fn an_archive_refuses_writes_and_the_end_of_the_event_does_not() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let ended = workspaces::ActiveModel {
        id: Unchanged(ws),
        lock_after_end: Set(true),
        ends_at: Set(Some((Utc::now() - Duration::hours(1)).into())),
        ..Default::default()
    };
    set_workspace(&db, ended).await;

    let writes = async |note, by| {
        [
            status(note_service::create_note(&db, ws, by, slug, text("Late", "")).await),
            status(note_service::update_note(&db, ws, by, slug, note, body_from(1, "x")).await),
            status(note_service::set_note_tags(&db, ws, by, slug, note, &[]).await),
            status(note_service::delete_note(&db, ws, by, slug, note).await),
        ]
    };
    let note = add(&db, &w, w.member).await.id;
    assert_eq!(writes(note, w.member).await, [200; 4]);

    let kept = add(&db, &w, w.member).await.id;
    archive(&db, ws).await;
    assert_eq!(writes(kept, w.member).await, [409; 4]);
    let listed = note_service::list_notes(&db, ws, w.viewer, slug, None).await;
    assert_eq!(listed.expect("readable").notes.len(), 2);
    assert_eq!(
        status(note_service::get_note(&db, ws, w.viewer, slug, kept).await),
        200
    );
}

/// A change moves the revision by one and gives what it wrote. One made from
/// an older revision, or from one that never was, is refused with the current
/// one, and leaves the row, its date and the feed as they were.
#[tokio::test]
async fn a_change_from_another_revision_writes_nothing() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let note = add(&db, &w, w.member).await;
    assert_eq!(note.revision, 1);
    let change =
        async |input| note_service::update_note(&db, ws, w.member, slug, note.id, input).await;

    let input = UpdateNoteInput {
        revision: 1,
        title: Some("  Findings ".to_owned()),
        kind: Some(NoteKind::Finding),
        body: Some("rop, then leak".to_owned()),
    };
    let changed = change(input).await.expect("made from the current one");
    assert_eq!(
        (changed.title.as_str(), changed.kind, changed.body.as_str()),
        ("Findings", NoteKind::Finding, "rop, then leak")
    );
    assert_eq!((changed.revision, changed.created_at), (2, note.created_at));
    assert!(changed.updated_at > note.updated_at);
    let read = note_service::get_note(&db, ws, w.viewer, slug, note.id).await;
    assert!(read.expect("readable") == changed, "reads back as returned");

    let before = (row(&db, note.id).await, feed(&db, ws).await);
    for expected in [1, 3, 0, -1, i32::MAX] {
        for input in [
            body_from(expected, "erased?"),
            UpdateNoteInput {
                revision: expected,
                title: Some("Erased?".to_owned()),
                kind: None,
                body: None,
            },
            UpdateNoteInput {
                revision: expected,
                title: None,
                kind: Some(NoteKind::Idea),
                body: None,
            },
        ] {
            let refused = refusal(change(input).await);
            assert!(
                matches!(
                    refused,
                    NoteError::Revision(RevisionError::Stale { expected: e, current: 2 })
                        if e == expected
                ),
                "from {expected}: {refused}"
            );
        }
    }
    assert!((row(&db, note.id).await, feed(&db, ws).await) == before);
}

/// A change to what the note already holds succeeds from any revision, and
/// writes nothing: neither the revision, nor the date, nor the feed. That is
/// a request sent again after its answer was lost.
#[tokio::test]
async fn a_change_already_made_succeeds_and_writes_nothing() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let note = add(&db, &w, w.member).await;
    let change =
        async |input| note_service::update_note(&db, ws, w.member, slug, note.id, input).await;
    let made = change(body_from(1, "rop")).await.expect("changed");

    let before = (row(&db, note.id).await, feed(&db, ws).await);
    for input in [
        body_from(1, "rop"),
        body_from(2, "rop"),
        UpdateNoteInput {
            revision: 1,
            title: Some(" Plan ".to_owned()),
            kind: Some(NoteKind::Plan),
            body: None,
        },
        UpdateNoteInput {
            revision: 1,
            title: None,
            kind: None,
            body: None,
        },
    ] {
        let again = change(input).await.expect("nothing to erase");
        assert!(again == made, "the answer is the note as it is");
    }
    assert!((row(&db, note.id).await, feed(&db, ws).await) == before);
}

/// The set replaces the one before, on this note alone, and shows by slug.
/// The date moves, the revision does not, so a text being edited stays
/// current; the feed says nothing. The same set again writes nothing.
#[tokio::test]
async fn a_set_of_tags_replaces_the_one_before() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let (note, other) = (add(&db, &w, w.member).await, add(&db, &w, w.member).await);
    let (rop, heap) = (
        insert_tag(&db, Some(ws), "rop").await,
        insert_tag(&db, Some(ws), "heap").await,
    );
    let system_slug = format!("zz-{}", &Uuid::new_v4().simple().to_string()[..16]);
    let system = insert_tag(&db, None, &system_slug).await;
    link(&db, other.id, rop).await;
    let lines = feed(&db, ws).await.len();
    let set = async |ids: &[Uuid]| {
        note_service::set_note_tags(&db, ws, w.member, slug, note.id, ids)
            .await
            .unwrap_or_else(|error| panic!("the tags must be set: {error}"))
    };

    let first = set(&[system, rop, heap, rop]).await;
    assert_eq!(slugs(&first), ["heap", "rop", &system_slug]);
    assert_eq!(first.revision, 1);
    assert!(first.updated_at > note.updated_at);
    let second = set(&[heap]).await;
    assert_eq!(slugs(&second), ["heap"]);
    let before = row(&db, note.id).await;
    assert!(set(&[heap, heap]).await == second, "nothing changes");
    assert!(row(&db, note.id).await == before, "nothing is written");

    let listed = note_service::list_notes(&db, ws, w.viewer, slug, None)
        .await
        .expect("readable")
        .notes;
    let shown: Vec<Vec<&str>> = listed
        .iter()
        .map(|note| note.tags.iter().map(|tag| tag.slug.as_str()).collect())
        .collect();
    assert_eq!(shown, [["rop"], ["heap"]], "each note with its own");
    assert!(slugs(&set(&[]).await).is_empty());
    assert_eq!(feed(&db, ws).await.len(), lines);

    // Made from the note as it was before its tags.
    let change = body_from(1, "still current");
    let changed = note_service::update_note(&db, ws, w.member, slug, note.id, change).await;
    assert_eq!(status(changed), 200);
}

/// Twenty tags at most, counted before the repeats are taken out.
#[tokio::test]
async fn a_note_carries_a_bounded_number_of_tags() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let note = add(&db, &w, w.member).await.id;
    let mut ids = Vec::new();
    for n in 0..=MAX_TAGS_PER_NOTE {
        ids.push(insert_tag(&db, Some(ws), &format!("t{n}")).await);
    }
    let set =
        async |ids: &[Uuid]| note_service::set_note_tags(&db, ws, w.member, slug, note, ids).await;

    let full = set(&ids[1..]).await;
    assert_eq!(full.map(|note| note.tags.len()).ok(), Some(20));
    for too_many in [ids.as_slice(), &[ids[0]; MAX_TAGS_PER_NOTE + 1]] {
        let refused = refusal(set(too_many).await);
        assert!(
            matches!(refused, NoteError::Tags(TagSetError::TooManyTags)),
            "got {refused}"
        );
    }
}

/// The service does not put another workspace's tag on a note, nor says that
/// it exists; one put there by other means fails the reads and the writes that
/// would show it.
/// The author repairs it by setting the tags again.
#[tokio::test]
async fn a_tag_of_another_workspace_is_never_shown() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let note = add(&db, &w, w.member).await.id;
    let own = insert_tag(&db, Some(ws), "ours").await;
    let foreign = insert_tag(&db, Some(w.other_workspace), "theirs").await;
    let set =
        async |ids: &[Uuid]| note_service::set_note_tags(&db, ws, w.member, slug, note, ids).await;

    for unknown in [foreign, Uuid::now_v7()] {
        let refused = refusal(set(&[own, unknown]).await);
        assert!(
            matches!(refused, NoteError::Tags(TagSetError::UnknownTag)),
            "got {refused}"
        );
    }
    let read = note_service::get_note(&db, ws, w.member, slug, note).await;
    assert!(read.expect("readable").tags.is_empty(), "none was put");

    link(&db, note, foreign).await;
    let read = refusal(note_service::get_note(&db, ws, w.member, slug, note).await);
    assert!(matches!(read, NoteError::DataIntegrity(id) if id == note));
    let listed = refusal(note_service::list_notes(&db, ws, w.member, slug, None).await);
    assert!(matches!(listed, NoteError::DataIntegrity(id) if id == note));

    // A write that could not show its note does not keep it either.
    let before = row(&db, note).await;
    let change = body_from(1, "unseen");
    let changed = refusal(note_service::update_note(&db, ws, w.member, slug, note, change).await);
    assert!(matches!(changed, NoteError::DataIntegrity(id) if id == note));
    assert!(row(&db, note).await == before, "nothing is written");

    let repaired = set(&[own]).await;
    assert_eq!(slugs(&repaired.expect("set")), ["ours"]);
}

/// The last number the column holds is not wrapped, nor left to the database:
/// a refusal of its own, and nothing written. The note can still be deleted.
#[tokio::test]
async fn a_note_at_its_last_revision_refuses_a_change() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let note = add(&db, &w, w.member).await.id;
    challenge_notes::ActiveModel {
        id: Unchanged(note),
        revision: Set(i32::MAX),
        ..Default::default()
    }
    .update(&db)
    .await
    .expect("the note must update");

    let before = (row(&db, note).await, feed(&db, ws).await);
    let change = body_from(i32::MAX, "one too many");
    let refused = refusal(note_service::update_note(&db, ws, w.member, slug, note, change).await);
    assert!(
        matches!(refused, NoteError::Revision(RevisionError::Exhausted)),
        "got {refused}"
    );
    assert!((row(&db, note).await, feed(&db, ws).await) == before);
    assert_eq!(
        status(note_service::delete_note(&db, ws, w.member, slug, note).await),
        200
    );
}

/// A title is a name; a body is kept to the byte, but for its bounds and
/// U+0000. The service checks both itself, whoever calls it.
#[tokio::test]
async fn a_body_is_kept_as_written() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let create = async |title: &str, body: &str| {
        note_service::create_note(&db, ws, w.member, slug, text(title, body)).await
    };

    let raw = "    indented\r\n\t\u{1b}[31m\u{202e}<script>\n  ";
    let made = create("  Plan\u{200b} ", raw).await.expect("written");
    assert_eq!((made.title.as_str(), made.body.as_str()), ("Plan", raw));
    let read = note_service::get_note(&db, ws, w.member, slug, made.id).await;
    assert!(read.expect("readable") == made, "reads back as returned");
    assert!(create("Empty", "").await.expect("written").body.is_empty());
    assert!(create(&"t".repeat(200), &"é".repeat(100_000)).await.is_ok());

    let count = note_ids(&db, w.challenge.id).await.len();
    for title in ["", " ", "\u{200b}", "a\nb", "a\u{202e}b", &"t".repeat(201)] {
        let refused = refusal(create(title, "").await);
        assert!(matches!(refused, NoteError::InvalidTitle), "{title:?}");
        let change = UpdateNoteInput {
            revision: 1,
            title: Some(title.to_owned()),
            kind: None,
            body: None,
        };
        let refused =
            refusal(note_service::update_note(&db, ws, w.member, slug, made.id, change).await);
        assert!(matches!(refused, NoteError::InvalidTitle), "{title:?}");
    }
    let too_long = "é".repeat(100_001);
    assert!(matches!(
        refusal(create("t", &too_long).await),
        NoteError::BodyTooLong
    ));
    assert!(matches!(
        refusal(create("t", "a\0b").await),
        NoteError::InvalidBody
    ));
    assert_eq!(note_ids(&db, w.challenge.id).await.len(), count);
    let kept = row(&db, made.id).await.expect("still there");
    assert_eq!((kept.title.as_str(), kept.revision), ("Plan", 1));
}

/// Newest first, each with its own author, and with the start of its body: the
/// rest is nowhere in what is sent.
#[tokio::test]
async fn a_list_shows_the_start_of_each_note() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let max = NoteSummary::EXCERPT_CHARS;
    let exact = "🔥".repeat(max);
    let long = format!("{exact}the-rest");
    let mut made = Vec::new();
    for (author, body) in [(w.member, ""), (w.member2, &exact), (w.member, &long)] {
        let input = text("Plan", body);
        let note = note_service::create_note(&db, ws, author, slug, input)
            .await
            .expect("written");
        made.push(note);
    }

    let listed = note_service::list_notes(&db, ws, w.viewer, slug, None)
        .await
        .expect("readable")
        .notes;
    assert_eq!(listed.len(), 3);
    for (summary, (note, excerpt, truncated)) in listed.iter().zip([
        (&made[2], exact.as_str(), true),
        (&made[1], &exact, false),
        (&made[0], "", false),
    ]) {
        assert_eq!(summary.id, note.id);
        assert_eq!(summary.excerpt, excerpt);
        assert_eq!(summary.excerpt_truncated, truncated);
        assert_eq!(summary.author, note.author);
        assert_eq!(
            (summary.kind, summary.title.as_str(), summary.revision),
            (NoteKind::Plan, "Plan", 1)
        );
        assert_eq!(
            (summary.created_at, summary.updated_at),
            (note.created_at, note.updated_at)
        );
    }
    let sent = serde_json::to_string(&listed).expect("the list serializes");
    assert!(!sent.contains("the-rest"), "the whole body is sent");
    assert!(!sent.contains(r#""body""#));

    // Of the same instant, the last written comes first.
    let at: DateTime<Utc> = made[0].created_at;
    challenge_notes::Entity::update_many()
        .col_expr(
            challenge_notes::Column::CreatedAt,
            sea_orm::sea_query::Expr::val(at),
        )
        .filter(challenge_notes::Column::ChallengeId.eq(w.challenge.id))
        .exec(&db)
        .await
        .expect("the notes must update");
    let again = note_service::list_notes(&db, ws, w.viewer, slug, None).await;
    let ids: Vec<Uuid> = again
        .expect("readable")
        .notes
        .iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(ids, [made[2].id, made[1].id, made[0].id]);
}

/// Fifty at a time, each note once, those of one instant included. What is
/// written meanwhile neither repeats one nor hides one.
#[tokio::test]
async fn the_notes_come_in_pages() {
    let db = connect().await;
    let w = world(&db).await;
    let slug = w.challenge.slug.as_str();
    let page = async |slug: &str, cursor: Option<&str>| {
        note_service::list_notes(&db, w.workspace, w.viewer, slug, cursor).await
    };
    // One statement, so one instant for all of them: more than two pages.
    fill(&db, w.challenge.id, w.member, 2 * NOTES_PER_PAGE + 10).await;
    let mut expected = note_ids(&db, w.challenge.id).await;
    expected.reverse();

    let mut seen = Vec::new();
    let mut sizes = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let read = page(slug, cursor.as_deref()).await.expect("readable");
        sizes.push(read.notes.len() as u64);
        seen.extend(read.notes.iter().map(|note| note.id));
        add(&db, &w, w.member).await;
        let Some(next) = read.next_cursor else { break };
        cursor = Some(next);
    }
    assert_eq!(sizes, [NOTES_PER_PAGE, NOTES_PER_PAGE, 10]);
    assert_eq!(seen, expected);

    // The cursor of another challenge only names a place in this one.
    let elsewhere = create_challenge(&db, w.workspace, w.member).await;
    let there = page(&elsewhere.slug, cursor.as_deref()).await;
    assert!(there.expect("readable").notes.is_empty());

    // Who has no access learns that first.
    let stranger = create_user(&db).await;
    let bad = |actor| note_service::list_notes(&db, w.workspace, actor, slug, Some("nonsense"));
    assert_eq!(status(bad(stranger).await), 404);
    assert!(matches!(
        refusal(bad(w.viewer).await),
        NoteError::InvalidCursor(_)
    ));
}

/// One line for a note written, one for a note deleted, whoever deletes it,
/// with ids alone, dated as the change is; none for a change.
#[tokio::test]
async fn the_feed_says_who_and_never_what() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
    let since = feed(&db, ws).await.len();
    let note = add(&db, &w, w.member).await;
    note_service::update_note(&db, ws, w.member, slug, note.id, body_from(1, "v2"))
        .await
        .expect("changed");
    note_service::delete_note(&db, ws, w.admin, slug, note.id)
        .await
        .expect("deleted");
    let own = add(&db, &w, w.member).await;
    note_service::delete_note(&db, ws, w.member, slug, own.id)
        .await
        .expect("deleted");

    let lines = feed(&db, ws).await.split_off(since);
    let told: Vec<_> = lines
        .iter()
        .map(|line| {
            assert_eq!(line.target_type, "note");
            (
                line.r#type.as_str(),
                line.actor_id,
                line.target_id,
                line.payload.clone(),
            )
        })
        .collect();
    let added = json!({"challenge_id": w.challenge.id});
    let deleted = json!({"challenge_id": w.challenge.id, "author_id": w.member});
    assert_eq!(
        told,
        [
            ("note.added", Some(w.member), Some(note.id), added.clone()),
            (
                "note.deleted",
                Some(w.admin),
                Some(note.id),
                deleted.clone()
            ),
            ("note.added", Some(w.member), Some(own.id), added),
            ("note.deleted", Some(w.member), Some(own.id), deleted),
        ]
    );
    assert_eq!(lines[0].created_at, note.created_at);
    assert_eq!(note.created_at, note.updated_at);
}

/// The latest schema on a throwaway database, and a world in it.
async fn scratch_world(db: &DatabaseConnection) -> World {
    migration::Migrator::up(db, None)
        .await
        .expect("migrations must apply");
    ensure_category(db).await;
    world(db).await
}

/// A note and its line commit together or not at all.
#[tokio::test]
async fn a_failed_event_write_rolls_the_change_back() {
    in_scratch_database(|db| async move {
        let w = scratch_world(&db).await;
        let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
        let kept = add(&db, &w, w.member).await.id;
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

        let created = note_service::create_note(&db, ws, w.member, slug, text("Atomic", "")).await;
        assert!(matches!(refusal(created), NoteError::Db(_)));
        let deleted = note_service::delete_note(&db, ws, w.member, slug, kept).await;
        assert!(matches!(refusal(deleted), NoteError::Db(_)));
        assert_eq!(note_ids(&db, w.challenge.id).await, [kept]);
        db.close().await.ok();
    })
    .await;
}

/// The logs of a creation, of a list and of every kind of refusal, at every
/// level, with each refusal logged as the API logs an error. Neither the
/// title, nor the start of the body that a list shows, nor the rest of it is
/// there; nor in the feed, nor in what an error says of itself.
#[tokio::test]
async fn a_note_s_text_stays_out_of_the_logs_the_feed_and_the_errors() {
    in_scratch_database(|db| async move {
        let w = scratch_world(&db).await;
        let (ws, slug) = (w.workspace, w.challenge.slug.as_str());
        // A refusal by the database itself, which quotes the row.
        db.execute_unprepared(
            "ALTER TABLE challenge_notes \
             ADD CONSTRAINT refused_by_the_test CHECK (kind <> 'gotcha')",
        )
        .await
        .expect("the check must install");
        let title = "canary-title";
        let body = format!("canary-start{}canary-end", " ".repeat(300));

        let logs = Logs::capture();
        let create = async |kind, title: &str, body: &str| {
            let input = CreateNoteInput {
                title: title.to_owned(),
                kind,
                body: body.to_owned(),
            };
            note_service::create_note(&db, ws, w.member, slug, input).await
        };
        let made = create(NoteKind::Plan, title, &body).await.expect("written");
        assert_eq!((made.title.as_str(), &made.body), (title, &body));
        let listed = note_service::list_notes(&db, ws, w.viewer, slug, None)
            .await
            .expect("readable");
        assert!(listed.notes[0].excerpt.starts_with("canary-start"));
        let by_the_database = refusal(create(NoteKind::Gotcha, title, &body).await);
        assert!(
            format!("{by_the_database:?}").contains("canary"),
            "the premise: this error holds the row"
        );

        let change = async |actor, revision| {
            let input = UpdateNoteInput {
                revision,
                title: Some("canary-title-2".to_owned()),
                kind: None,
                body: Some("canary-start-2".to_owned()),
            };
            refusal(note_service::update_note(&db, ws, actor, slug, made.id, input).await)
        };
        let ours = [
            refusal(create(NoteKind::Plan, "canary-title\n!", &body).await),
            refusal(create(NoteKind::Plan, title, &body.repeat(400)).await),
            refusal(create(NoteKind::Plan, title, "canary-start\0").await),
            change(w.member, 7).await,
            change(w.admin, 1).await,
            change(w.viewer, 1).await,
        ];
        for refused in &ours {
            assert!(!format!("{refused:?}").contains("canary"), "{refused:?}");
        }
        for refused in ours.iter().chain([&by_the_database]) {
            tracing::error!(error = %brief(refused), "note refused");
            let told = std::iter::successors(Some(refused as &(dyn Error + 'static)), |&error| {
                error.source()
            });
            for error in told {
                assert!(!error.to_string().contains("canary"), "{error}");
            }
        }

        let logged = logs.text();
        drop(logs);
        for control in [
            // The statements are logged, their quotes escaped, without their
            // values.
            r#"INSERT INTO \"challenge_notes\""#,
            "note refused",
            "refused_by_the_test",
        ] {
            assert!(logged.contains(control), "not captured: {control}");
        }
        assert!(!logged.contains("canary"), "{logged}");

        let lines = feed(&db, ws).await;
        assert!(lines.iter().any(|line| line.r#type == "note.added"));
        for line in lines {
            assert!(!format!("{line:?}").contains("canary"), "{line:?}");
        }
        db.close().await.ok();
    })
    .await;
}

/// Starts `write` on a connection of its own while the transaction returned
/// holds the challenge, and asserts that it came to wait on it.
async fn behind_the_challenge<T, F, Fut>(
    db: &DatabaseConnection,
    challenge: Uuid,
    write: F,
) -> (DatabaseTransaction, JoinHandle<T>)
where
    F: FnOnce(DatabaseConnection) -> Fut,
    Fut: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let holder = db.begin().await.expect("a transaction must open");
    challenges::Entity::find_by_id(challenge)
        .lock(LockType::NoKeyUpdate)
        .one(&holder)
        .await
        .expect("the challenge must lock");
    let writer = single_connection(&test_env::database_url()).await;
    let pid = backend_pid(&writer).await;
    let writing = tokio::spawn(write(writer));
    assert!(
        reaches_lock(db, pid, || writing.is_finished()).await,
        "the write must wait for the challenge"
    );
    (holder, writing)
}

/// A change that waited for another reads the revision the other left, and is
/// refused, rather than the one it would have read before the wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_behind_another_is_stale() {
    let db = connect().await;
    let w = world(&db).await;
    let note = add(&db, &w, w.member).await.id;
    let (ws, member, slug) = (w.workspace, w.member, w.challenge.slug.clone());
    let (first, second) = behind_the_challenge(&db, w.challenge.id, move |db| async move {
        let change = body_from(1, "second");
        note_service::update_note(&db, ws, member, &slug, note, change).await
    })
    .await;
    challenge_notes::ActiveModel {
        id: Unchanged(note),
        body: Set("first".to_owned()),
        revision: Set(2),
        ..Default::default()
    }
    .update(&first)
    .await
    .expect("the first change is written");
    first.commit().await.expect("the first change commits");

    let refused = refusal(second.await.expect("the change must not panic"));
    assert!(
        matches!(
            refused,
            NoteError::Revision(RevisionError::Stale {
                expected: 1,
                current: 2
            })
        ),
        "got {refused}"
    );
    let kept = row(&db, note).await.expect("still there");
    assert_eq!((kept.body.as_str(), kept.revision), ("first", 2));
}

/// Eight tabs that save from the same revision: one goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_many_changes_from_one_revision_one_goes_through() {
    let db = connect().await;
    let w = world(&db).await;
    let note = add(&db, &w, w.member).await.id;
    let mut tabs = Vec::new();
    for tab in 0..8 {
        let (db, slug) = (db.clone(), w.challenge.slug.clone());
        tabs.push(tokio::spawn(async move {
            let change = body_from(1, &format!("tab {tab}"));
            let saved =
                note_service::update_note(&db, w.workspace, w.member, &slug, note, change).await;
            saved.map(|note| note.body)
        }));
    }
    let mut saved = Vec::new();
    for tab in tabs {
        match tab.await.expect("the change must not panic") {
            Ok(body) => saved.push(body),
            Err(refused) => assert!(matches!(refused, NoteError::Revision(_)), "{refused}"),
        }
    }
    let kept = row(&db, note).await.expect("still there");
    assert_eq!((saved, kept.revision), (vec![kept.body], 2));
}

/// The quota counts the note a creation in flight is about to commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creation_behind_the_last_note_is_refused() {
    let db = connect().await;
    let w = world(&db).await;
    let challenge = w.challenge.id;
    fill(&db, challenge, w.member, MAX_NOTES_PER_CHALLENGE - 1).await;
    let (ws, member, slug) = (w.workspace, w.member, w.challenge.slug.clone());
    let (first, second) = behind_the_challenge(&db, challenge, move |db| async move {
        note_service::create_note(&db, ws, member, &slug, text("One too many", "")).await
    })
    .await;
    fill(&first, challenge, w.member, 1).await;
    first.commit().await.expect("the last note commits");

    let refused = refusal(second.await.expect("the creation must not panic"));
    assert!(
        matches!(refused, NoteError::NoteQuotaReached),
        "got {refused}"
    );
}

/// Twenty creations at once for five places: five go through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn creations_at_once_stop_at_the_quota() {
    let db = connect().await;
    let w = world(&db).await;
    fill(&db, w.challenge.id, w.member, MAX_NOTES_PER_CHALLENGE - 5).await;
    let mut creations = Vec::new();
    for _ in 0..20 {
        let (db, slug) = (db.clone(), w.challenge.slug.clone());
        creations.push(tokio::spawn(async move {
            note_service::create_note(&db, w.workspace, w.member, &slug, text("Rush", "")).await
        }));
    }
    let mut written = 0;
    for creation in creations {
        match creation.await.expect("the creation must not panic") {
            Ok(_) => written += 1,
            Err(refused) => assert!(matches!(refused, NoteError::NoteQuotaReached), "{refused}"),
        }
    }
    assert_eq!(written, 5);
    assert_eq!(
        note_ids(&db, w.challenge.id).await.len() as u64,
        MAX_NOTES_PER_CHALLENGE
    );
}

/// A set racing the deletion of one of its tags waits for it, then does not
/// know the tag: a 422, not a failure of the foreign key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_racing_a_tag_s_deletion_does_not_know_it() {
    let db = connect().await;
    let w = world(&db).await;
    let note = add(&db, &w, w.member).await.id;
    let doomed = insert_tag(&db, Some(w.workspace), "doomed").await;
    let deletion = db.begin().await.expect("a transaction must open");
    tags::Entity::delete_by_id(doomed)
        .exec(&deletion)
        .await
        .expect("the deletion is written, not committed");

    let writer = single_connection(&test_env::database_url()).await;
    let pid = backend_pid(&writer).await;
    let (ws, member, slug) = (w.workspace, w.member, w.challenge.slug.clone());
    let setting = tokio::spawn(async move {
        note_service::set_note_tags(&writer, ws, member, &slug, note, &[doomed]).await
    });
    assert!(
        reaches_lock(&db, pid, || setting.is_finished()).await,
        "the set must wait for the deletion"
    );
    deletion.commit().await.expect("the deletion commits");

    let refused = refusal(setting.await.expect("the set must not panic"));
    assert!(
        matches!(refused, NoteError::Tags(TagSetError::UnknownTag)),
        "got {refused}"
    );
}

/// Two sets at once: the second waits for the first and replaces it, instead
/// of adding to a set it did not see.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_two_sets_at_once_the_last_one_stands() {
    let db = connect().await;
    let w = world(&db).await;
    let note = add(&db, &w, w.member).await.id;
    let (first, last) = (
        insert_tag(&db, Some(w.workspace), "first").await,
        insert_tag(&db, Some(w.workspace), "last").await,
    );
    let (ws, member, slug) = (w.workspace, w.member, w.challenge.slug.clone());
    let (holder, setting) = behind_the_challenge(&db, w.challenge.id, move |db| async move {
        note_service::set_note_tags(&db, ws, member, &slug, note, &[last]).await
    })
    .await;
    challenge_note_tags::ActiveModel {
        note_id: Set(note),
        tag_id: Set(first),
    }
    .insert(&holder)
    .await
    .expect("the first set is written");
    holder.commit().await.expect("the first set commits");

    let set = setting.await.expect("the set must not panic");
    assert_eq!(slugs(&set.expect("set")), ["last"]);
}

/// A note written while its challenge is being deleted finds no challenge: a
/// 404, not a failure of the foreign key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_note_behind_a_deletion_finds_no_challenge() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, member, slug) = (w.workspace, w.member, w.challenge.slug.clone());
    let (deletion, creation) = behind_the_challenge(&db, w.challenge.id, move |db| async move {
        note_service::create_note(&db, ws, member, &slug, text("Too late", "")).await
    })
    .await;
    challenges::Entity::delete_by_id(w.challenge.id)
        .exec(&deletion)
        .await
        .expect("the challenge is deleted");
    deletion.commit().await.expect("the deletion commits");

    let refused = refusal(creation.await.expect("the creation must not panic"));
    assert!(
        matches!(
            refused,
            NoteError::Challenge(ChallengeError::ChallengeNotFound)
        ),
        "got {refused}"
    );
}

/// A write that waited is dated after what it waited for, the row and its line
/// alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_note_that_waited_is_dated_after_the_wait() {
    let db = connect().await;
    let w = world(&db).await;
    let (ws, member, slug) = (w.workspace, w.member, w.challenge.slug.clone());
    let (holder, creation) = behind_the_challenge(&db, w.challenge.id, move |db| async move {
        note_service::create_note(&db, ws, member, &slug, text("Waited", "")).await
    })
    .await;
    let released = Utc::now();
    holder.commit().await.expect("the challenge is released");

    let note = creation
        .await
        .expect("the creation must not panic")
        .unwrap_or_else(|error| panic!("the note is written: {error}"));
    // The service cuts its instant to the microsecond.
    assert!(note.created_at >= released - Duration::microseconds(1));
    let line = feed(&db, ws).await.pop().expect("a line");
    assert_eq!(line.created_at, note.created_at);
}

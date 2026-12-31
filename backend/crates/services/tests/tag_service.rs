//! `tag_service` against a real Postgres: who may do what, what a name makes,
//! the refusals and their order, what the feed gets, and what holds when two
//! changes meet.
//!
//! Runs against the shared test database, on rows of the test's own; what
//! needs a schema of its own takes a throwaway database. The services come
//! from `test_env`.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};
use domain::dto::tag::{TagInput, TagResponse};
use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{
    activity_log, categories, challenge_note_tags, challenge_notes, challenge_tags, challenges,
    tags, team_members, teams, users, workspace_members, workspaces,
};
use migration::MigratorTrait;
use sea_orm::sea_query::{LockType, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    TransactionTrait,
};
use serde_json::{Value, json};
use services::quotas::MAX_TAGS_PER_WORKSPACE;
use services::tag_service::{self, TAG_CATALOGUE_LOCK, TagError};
use services::workspace_service::WorkspaceError;
use uuid::Uuid;

#[path = "common/lock_waits.rs"]
mod lock_waits;
#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/shared.rs"]
mod shared;

use lock_waits::{backend_pid, reaches_lock, single_connection};
use scratch::in_scratch_database;
use shared::connect;

fn named(name: &str) -> TagInput {
    TagInput {
        name: name.to_owned(),
    }
}

/// A suffix no other test draws, short enough for a slug.
fn unique() -> String {
    Uuid::new_v4().simple().to_string()[..16].to_owned()
}

async fn create_user<C: ConnectionTrait>(db: &C) -> Uuid {
    users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("tag-{}", Uuid::now_v7().simple())),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

async fn create_workspace<C: ConnectionTrait>(
    db: &C,
    team_id: Option<Uuid>,
    owner_id: Option<Uuid>,
) -> Uuid {
    workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(team_id),
        owner_id: Set(owner_id),
        slug: Set(format!("tag-{}", Uuid::now_v7().simple())),
        name: Set("Tags".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set(if team_id.is_some() { "team" } else { "solo" }.to_owned()),
        default_writeup_visibility: Set("draft".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture workspace must insert")
    .id
}

/// A solo workspace and its owner: enough where roles do not matter.
async fn solo<C: ConnectionTrait>(db: &C) -> (Uuid, Uuid) {
    let owner = create_user(db).await;
    (create_workspace(db, None, Some(owner)).await, owner)
}

async fn join_team(db: &DatabaseConnection, team: Uuid, user: Uuid, role: TeamRole) {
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

/// A team, a workspace of it, and the team's captain.
async fn team_workspace(db: &DatabaseConnection) -> (Uuid, Uuid, Uuid) {
    let captain = create_user(db).await;
    let team = teams::ActiveModel {
        id: Set(Uuid::now_v7()),
        slug: Set(format!("tag-{}", Uuid::now_v7().simple())),
        name: Set("Tags".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert")
    .id;
    join_team(db, team, captain, TeamRole::Captain).await;
    (team, create_workspace(db, Some(team), None).await, captain)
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

async fn create(db: &DatabaseConnection, workspace: Uuid, actor: Uuid, name: &str) -> TagResponse {
    tag_service::create_tag(db, workspace, actor, named(name))
        .await
        .expect("the fixture tag must be created")
}

/// A system tag, as a seed would write one: the instance ships none.
async fn system_tag<C: ConnectionTrait>(db: &C, slug: &str) -> tags::Model {
    tags::ActiveModel {
        slug: Set(slug.to_owned()),
        is_system: Set(true),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the system tag must insert")
}

async fn insert_slugs<C: ConnectionTrait>(db: &C, workspace: Uuid, slugs: Vec<String>) {
    // Three parameters a row, and Postgres takes 65535 a statement.
    for chunk in slugs.chunks(10_000) {
        tags::Entity::insert_many(chunk.iter().map(|slug| tags::ActiveModel {
            workspace_id: Set(Some(workspace)),
            slug: Set(slug.clone()),
            is_system: Set(false),
            ..Default::default()
        }))
        .exec_without_returning(db)
        .await
        .expect("ck_tags_slug must admit every slug");
    }
}

async fn insert_challenge<C: ConnectionTrait>(db: &C, workspace: Uuid) -> Uuid {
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
    challenges::ActiveModel {
        workspace_id: Set(workspace),
        slug: Set(unique()),
        name: Set("Tagged".to_owned()),
        category: Set("pwn".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture challenge must insert")
    .id
}

async fn link<C: ConnectionTrait>(db: &C, challenge: Uuid, tag: Uuid) {
    challenge_tags::ActiveModel {
        challenge_id: Set(challenge),
        tag_id: Set(tag),
    }
    .insert(db)
    .await
    .expect("the link must insert");
}

/// The feed of a workspace, oldest first: actor, type, target and payload.
async fn feed(
    db: &DatabaseConnection,
    workspace: Uuid,
) -> Vec<(Option<Uuid>, String, Uuid, Value)> {
    activity_log::Entity::find()
        .filter(activity_log::Column::WorkspaceId.eq(workspace))
        .order_by_asc(activity_log::Column::CreatedAt)
        .order_by_asc(activity_log::Column::Id)
        .all(db)
        .await
        .expect("the feed must be readable")
        .into_iter()
        .map(|row| {
            let target = row.target_id.expect("every line here has a target");
            (row.actor_id, row.r#type, target, row.payload)
        })
        .collect()
}

async fn slugs(db: &DatabaseConnection, workspace: Uuid) -> Vec<String> {
    tags::Entity::find()
        .filter(tags::Column::WorkspaceId.eq(workspace))
        .order_by_asc(tags::Column::Id)
        .all(db)
        .await
        .expect("the tags must be readable")
        .into_iter()
        .map(|tag| tag.slug)
        .collect()
}

/// Takes the catalogue lock of `workspace` as the service does.
async fn hold_catalogue(txn: &DatabaseTransaction, workspace: Uuid) {
    let [.., a, b, c, d] = workspace.into_bytes();
    let key = i32::from_be_bytes([a, b, c, d]);
    txn.execute_unprepared(&format!(
        "SELECT pg_advisory_xact_lock({TAG_CATALOGUE_LOCK}, {key})"
    ))
    .await
    .expect("the catalogue must lock");
}

/// How a refusal reads to the route: hidden (404), forbidden (403), or done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Done,
    Forbidden,
    Hidden,
}

fn outcome<T: std::fmt::Debug>(result: Result<T, TagError>) -> Outcome {
    match result {
        Ok(_) => Outcome::Done,
        Err(TagError::InsufficientRole) => Outcome::Forbidden,
        Err(TagError::Workspace(WorkspaceError::WorkspaceNotFound)) => Outcome::Hidden,
        Err(other) => panic!("expected done, 403 or 404, got {other:?}"),
    }
}

/// Every operation for every kind of access: everyone in the workspace lists,
/// a Member creates, an Admin renames and deletes; a stranger and an excluded
/// member get 404 on everything, and so does a team's captain on someone's
/// solo workspace.
#[tokio::test]
async fn the_permission_matrix_holds() {
    use Outcome::{Done, Forbidden, Hidden};

    let db = connect().await;
    let (team, workspace, captain) = team_workspace(&db).await;
    let mut people = vec![("captain", captain, [Done, Done, Done, Done])];
    for (who, role, expected) in [
        ("admin", TeamRole::Admin, [Done, Done, Done, Done]),
        (
            "member",
            TeamRole::Member,
            [Done, Done, Forbidden, Forbidden],
        ),
        (
            "viewer",
            TeamRole::Viewer,
            [Done, Forbidden, Forbidden, Forbidden],
        ),
        ("excluded", TeamRole::Admin, [Hidden; 4]),
    ] {
        let user = create_user(&db).await;
        people.push((who, user, expected));
        join_team(&db, team, user, role).await;
        if who == "excluded" {
            workspace_role(&db, workspace, user, Membership::Excluded.as_str(), false).await;
        }
    }
    for (who, role, expected) in [
        ("guest member", "member", [Done, Done, Forbidden, Forbidden]),
        (
            "guest viewer",
            "viewer",
            [Done, Forbidden, Forbidden, Forbidden],
        ),
    ] {
        let user = create_user(&db).await;
        workspace_role(&db, workspace, user, role, true).await;
        people.push((who, user, expected));
    }
    people.push(("stranger", create_user(&db).await, [Hidden; 4]));

    let (solo, owner) = solo(&db).await;
    let attempts = people
        .into_iter()
        .map(|(who, actor, expected)| (who, workspace, captain, actor, expected))
        .chain([
            ("the solo owner", solo, owner, owner, [Done; 4]),
            ("a captain elsewhere", solo, owner, captain, [Hidden; 4]),
        ]);
    for (who, workspace, boss, actor, expected) in attempts {
        let tag = create(&db, workspace, boss, &unique()).await.id;
        let got = [
            outcome(tag_service::list_tags(&db, workspace, actor).await),
            outcome(tag_service::create_tag(&db, workspace, actor, named(&unique())).await),
            outcome(tag_service::rename_tag(&db, workspace, actor, tag, named(&unique())).await),
            outcome(tag_service::delete_tag(&db, workspace, actor, tag).await),
        ];
        assert_eq!(got, expected, "{who}: list, create, rename, delete");
    }
}

async fn workspace_role(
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

/// A workspace lists its own tags and the system ones, by slug, and nothing
/// of another workspace.
#[tokio::test]
async fn a_workspace_lists_its_tags_and_the_system_ones() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let (elsewhere, other) = solo(&db).await;
    let foreign = create(&db, elsewhere, other, "foreign").await;
    let system = system_tag(&db, &format!("sys-{}", unique())).await;
    for name in ["zip", "c-x", "C++", "c"] {
        create(&db, workspace, owner, name).await;
    }

    let listed = tag_service::list_tags(&db, workspace, owner)
        .await
        .expect("the owner lists");
    assert!(
        listed
            .iter()
            .any(|tag| tag.id == system.id && tag.is_system)
    );
    assert!(listed.iter().all(|tag| tag.id != foreign.id));
    let own: Vec<&str> = listed
        .iter()
        .filter(|tag| !tag.is_system)
        .map(|tag| tag.slug.as_str())
        .collect();
    assert_eq!(own, ["c", "c++", "c-x", "zip"]);
}

/// A tag of another workspace is answered as an unknown one, whatever is
/// asked, and is left alone.
#[tokio::test]
async fn a_foreign_tag_is_answered_as_an_unknown_one() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let (elsewhere, other) = solo(&db).await;
    let foreign = create(&db, elsewhere, other, "foreign").await;

    for (what, id) in [("foreign", foreign.id), ("unknown", Uuid::now_v7())] {
        for result in [
            tag_service::rename_tag(&db, workspace, owner, id, named("mine"))
                .await
                .map(drop),
            tag_service::delete_tag(&db, workspace, owner, id).await,
        ] {
            assert!(
                matches!(result, Err(TagError::TagNotFound)),
                "{what}: {result:?}"
            );
        }
    }
    assert_eq!(slugs(&db, elsewhere).await, ["foreign"]);
}

/// A system tag is changed by nobody, the owner included, and its slug is
/// taken in every workspace, for a creation and for a rename.
#[tokio::test]
async fn a_system_tag_is_read_only_and_its_slug_is_taken() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let system = system_tag(&db, &format!("sys-{}", unique())).await;
    let own = create(&db, workspace, owner, "own").await;

    for result in [
        tag_service::rename_tag(&db, workspace, owner, system.id, named("mine"))
            .await
            .map(drop),
        tag_service::delete_tag(&db, workspace, owner, system.id).await,
    ] {
        assert!(matches!(result, Err(TagError::SystemTag)), "{result:?}");
    }
    for result in [
        tag_service::create_tag(&db, workspace, owner, named(&system.slug)).await,
        tag_service::rename_tag(&db, workspace, owner, own.id, named(&system.slug)).await,
    ] {
        assert!(matches!(result, Err(TagError::TagExists)), "{result:?}");
    }
    let kept = tags::Entity::find_by_id(system.id)
        .one(&db)
        .await
        .expect("readable");
    assert_eq!(kept, Some(system));
    assert_eq!(slugs(&db, workspace).await, ["own"]);
}

/// Names that differ by case, accents or spacing are one tag, on creation and
/// on rename; a tag of another workspace is no duplicate.
#[tokio::test]
async fn one_tag_per_slug_in_a_workspace() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let (elsewhere, other) = solo(&db).await;
    create(&db, elsewhere, other, "heap overflow").await;
    create(&db, workspace, owner, "Hèap  overflow").await;
    let rop = create(&db, workspace, owner, "rop").await;

    for again in ["heap overflow", "HEAP_OVERFLOW", "heap-overflow"] {
        for result in [
            tag_service::create_tag(&db, workspace, owner, named(again)).await,
            tag_service::rename_tag(&db, workspace, owner, rop.id, named(again)).await,
        ] {
            assert!(
                matches!(result, Err(TagError::TagExists)),
                "{again:?}: {result:?}"
            );
        }
    }
    assert_eq!(slugs(&db, workspace).await, ["heap-overflow", "rop"]);
    let lines = feed(&db, workspace).await;
    assert_eq!(lines.len(), 2, "a refusal records nothing: {lines:?}");
}

/// An archived workspace refuses every write, and is still listed.
#[tokio::test]
async fn an_archived_workspace_refuses_every_write() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let tag = create(&db, workspace, owner, "kept").await;
    archive(&db, workspace).await;

    for result in [
        tag_service::create_tag(&db, workspace, owner, named("late"))
            .await
            .map(drop),
        tag_service::rename_tag(&db, workspace, owner, tag.id, named("late"))
            .await
            .map(drop),
        tag_service::delete_tag(&db, workspace, owner, tag.id).await,
    ] {
        assert!(
            matches!(result, Err(TagError::Workspace(WorkspaceError::Archived))),
            "{result:?}"
        );
    }
    let listed = tag_service::list_tags(&db, workspace, owner)
        .await
        .expect("an archived workspace stays readable");
    assert!(listed.contains(&tag));
}

/// The refusals come in the documented order: workspace, role, archive, name,
/// tag, system tag, slug taken, quota.
#[tokio::test]
async fn refusals_come_in_the_documented_order() {
    let db = connect().await;
    // On a team: a solo workspace has no viewer.
    let (_, archived, captain) = team_workspace(&db).await;
    let viewer = create_user(&db).await;
    workspace_role(&db, archived, viewer, "viewer", true).await;
    archive(&db, archived).await;
    let stranger = create_user(&db).await;
    let bad = || named("...");

    let hidden = tag_service::create_tag(&db, archived, stranger, bad()).await;
    assert_eq!(outcome(hidden), Outcome::Hidden);
    let refused = tag_service::create_tag(&db, archived, viewer, bad()).await;
    assert_eq!(outcome(refused), Outcome::Forbidden);
    let refused = tag_service::create_tag(&db, archived, captain, bad()).await;
    assert!(
        matches!(refused, Err(TagError::Workspace(WorkspaceError::Archived))),
        "the archive comes before the name, got {refused:?}"
    );

    let (workspace, owner) = solo(&db).await;
    let system = system_tag(&db, &format!("sys-{}", unique())).await;
    let taken = create(&db, workspace, owner, "taken").await;
    let refused = tag_service::rename_tag(&db, workspace, owner, Uuid::now_v7(), bad()).await;
    assert!(
        matches!(refused, Err(TagError::InvalidName)),
        "the name comes before the tag, got {refused:?}"
    );
    let refused = tag_service::rename_tag(&db, workspace, owner, system.id, named("taken")).await;
    assert!(
        matches!(refused, Err(TagError::SystemTag)),
        "the system tag comes before the slug, got {refused:?}"
    );

    let filler = (1..MAX_TAGS_PER_WORKSPACE).map(|n| format!("fill-{n}"));
    insert_slugs(&db, workspace, filler.collect()).await;
    let refused = tag_service::create_tag(&db, workspace, owner, named("TAKEN")).await;
    assert!(
        matches!(refused, Err(TagError::TagExists)),
        "the slug comes before the quota, got {refused:?}"
    );
    let refused = tag_service::create_tag(&db, workspace, owner, named("one more")).await;
    assert!(
        matches!(refused, Err(TagError::TagQuotaReached)),
        "got {refused:?}"
    );
    tag_service::rename_tag(&db, workspace, owner, taken.id, named("renamed"))
        .await
        .expect("a rename adds no tag, so the quota does not hold it");
}

/// Each write records its line, with its actor, target and payload, dated in
/// the order they were made; the deletion counts the challenges that carried
/// the tag and gives them no line.
#[tokio::test]
async fn every_write_records_one_line() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let before = Utc::now() - Duration::seconds(1);
    let tag = create(&db, workspace, owner, "ROP").await;
    let other = create(&db, workspace, owner, "other").await;
    let renamed = tag_service::rename_tag(&db, workspace, owner, tag.id, named("ret2libc"))
        .await
        .expect("rename");
    assert_eq!((renamed.id, renamed.slug.as_str()), (tag.id, "ret2libc"));
    let mut carriers = Vec::new();
    for _ in 0..3 {
        let challenge = insert_challenge(&db, workspace).await;
        link(&db, challenge, other.id).await;
        carriers.push(challenge);
    }
    link(&db, carriers[0], tag.id).await;
    link(&db, carriers[1], tag.id).await;
    tag_service::delete_tag(&db, workspace, owner, tag.id)
        .await
        .expect("delete");

    let line =
        |kind: &str, target: Uuid, payload: Value| (Some(owner), kind.to_owned(), target, payload);
    assert_eq!(
        feed(&db, workspace).await,
        [
            line("tag.created", tag.id, json!({"slug": "rop"})),
            line("tag.created", other.id, json!({"slug": "other"})),
            line(
                "tag.renamed",
                tag.id,
                json!({"from": "rop", "to": "ret2libc"})
            ),
            line(
                "tag.deleted",
                tag.id,
                json!({"slug": "ret2libc", "challenges": 2})
            ),
        ]
    );
    let dates: Vec<DateTime<Utc>> = activity_log::Entity::find()
        .filter(activity_log::Column::WorkspaceId.eq(workspace))
        .all(&db)
        .await
        .expect("readable")
        .into_iter()
        .map(|row| row.created_at.into())
        .collect();
    assert!(dates.iter().all(|at| (before..=Utc::now()).contains(at)));

    let left = challenge_tags::Entity::find()
        .filter(challenge_tags::Column::ChallengeId.is_in(carriers))
        .all(&db)
        .await
        .expect("readable");
    assert_eq!(left.len(), 3);
    assert!(left.iter().all(|row| row.tag_id == other.id), "{left:?}");
}

/// A rename to the slug the tag has, however typed, writes nothing.
#[tokio::test]
async fn a_rename_that_changes_nothing_records_nothing() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let tag = create(&db, workspace, owner, "heap overflow").await;
    for same in ["heap-overflow", "Heap  Overflow", "#heap_overflow"] {
        let kept = tag_service::rename_tag(&db, workspace, owner, tag.id, named(same))
            .await
            .expect("the slug it has is no conflict");
        assert_eq!(kept, tag);
    }
    let lines = feed(&db, workspace).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
}

/// Deleting a tag takes it off the notes that carry it, and leaves the notes.
#[tokio::test]
async fn deleting_a_tag_takes_it_off_the_notes() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let doomed = create(&db, workspace, owner, "doomed").await;
    let kept = create(&db, workspace, owner, "kept").await;
    let note = challenge_notes::ActiveModel {
        challenge_id: Set(insert_challenge(&db, workspace).await),
        author_id: Set(Some(owner)),
        title: Set("Leak".to_owned()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("the note must insert");
    for tag_id in [doomed.id, kept.id] {
        challenge_note_tags::ActiveModel {
            note_id: Set(note.id),
            tag_id: Set(tag_id),
        }
        .insert(&db)
        .await
        .expect("the note takes the tag");
    }

    tag_service::delete_tag(&db, workspace, owner, doomed.id)
        .await
        .expect("a tag on a note deletes");

    let left: Vec<Uuid> = challenge_note_tags::Entity::find()
        .filter(challenge_note_tags::Column::NoteId.eq(note.id))
        .all(&db)
        .await
        .expect("readable")
        .into_iter()
        .map(|row| row.tag_id)
        .collect();
    assert_eq!(left, [kept.id]);
    let note = challenge_notes::Entity::find_by_id(note.id)
        .one(&db)
        .await
        .expect("readable");
    assert!(note.is_some(), "the note stays");
    assert_eq!(
        feed(&db, workspace).await.last().map(|line| &line.3),
        Some(&json!({"slug": "doomed", "challenges": 0})),
        "the line counts challenges, not notes"
    );
}

/// If the feed cannot be written, the change is not either. Checked with a
/// trigger that refuses every line, in a database of its own.
#[tokio::test]
async fn a_failed_event_write_rolls_the_change_back() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        let (workspace, owner) = solo(&db).await;
        let tag = create(&db, workspace, owner, "stays").await;
        link(&db, insert_challenge(&db, workspace).await, tag.id).await;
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

        for (what, result) in [
            (
                "create",
                tag_service::create_tag(&db, workspace, owner, named("new"))
                    .await
                    .map(drop),
            ),
            (
                "rename",
                tag_service::rename_tag(&db, workspace, owner, tag.id, named("new"))
                    .await
                    .map(drop),
            ),
            (
                "delete",
                tag_service::delete_tag(&db, workspace, owner, tag.id).await,
            ),
        ] {
            assert!(matches!(result, Err(TagError::Db(_))), "{what}: {result:?}");
        }
        assert_eq!(slugs(&db, workspace).await, ["stays"]);
        let links = challenge_tags::Entity::find()
            .count(&db)
            .await
            .expect("readable");
        assert_eq!(links, 1, "the tag stays on its challenge");
        db.close().await.ok();
    })
    .await;
}

/// Whatever is typed, a slug the normalisation makes passes `ck_tags_slug`:
/// every name of up to five characters over the ones with a role in it, then
/// every character of the first Unicode planes, alone and inside a word. And
/// it is stable: a slug typed back makes itself.
#[tokio::test]
async fn every_slug_made_from_a_name_passes_the_check() {
    const ROLES: [char; 8] = ['a', '7', '+', '#', '.', '-', '_', ' '];
    let mut names = vec![String::new()];
    let mut last = names.clone();
    for _ in 0..5 {
        last = last
            .iter()
            .flat_map(|name| ROLES.map(|c| format!("{name}{c}")))
            .collect();
        names.extend(last.iter().cloned());
    }
    // Up to the end of the emoji; past it, `deunicode` knows nothing.
    for c in ('\u{0}'..='\u{1fbff}').filter(|c| !c.is_ascii_alphanumeric()) {
        names.extend([c.to_string(), format!("a{c}b")]);
    }

    let made: BTreeSet<String> = names
        .iter()
        .filter_map(|name| tag_service::slug_from_name(name))
        .collect();
    assert!(made.len() > 10_000, "only {} slugs", made.len());
    for slug in &made {
        assert_eq!(
            tag_service::slug_from_name(slug).as_ref(),
            Some(slug),
            "a slug typed back must make itself"
        );
    }

    let db = connect().await;
    let (workspace, _) = solo(&db).await;
    let txn = db.begin().await.expect("a transaction must open");
    insert_slugs(&txn, workspace, made.into_iter().collect()).await;
    txn.rollback().await.expect("the rows go");
}

/// A creation waits for the change of the catalogue in flight, then sees what
/// it did: a slug taken meanwhile is `TagExists`, not a failure of the index,
/// and the last place in the quota goes to one of the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creation_waits_for_the_one_in_flight() {
    let db = connect().await;
    for (filled, expected) in [(0, "exists"), (MAX_TAGS_PER_WORKSPACE - 1, "quota")] {
        let (workspace, owner) = solo(&db).await;
        let filler = (0..filled).map(|n| format!("fill-{n}"));
        if filled > 0 {
            insert_slugs(&db, workspace, filler.collect()).await;
        }
        let front = db.begin().await.expect("a transaction must open");
        hold_catalogue(&front, workspace).await;
        let slug = if expected == "exists" { "xss" } else { "other" };
        insert_slugs(&front, workspace, vec![slug.to_owned()]).await;

        let writer = single_connection(&test_env::database_url()).await;
        let writer_pid = backend_pid(&writer).await;
        let creation = tokio::spawn(async move {
            tag_service::create_tag(&writer, workspace, owner, named("XSS")).await
        });
        assert!(
            reaches_lock(&db, writer_pid, || creation.is_finished()).await,
            "{expected}: the creation must wait on the catalogue"
        );
        front.commit().await.expect("the change in front commits");

        let refused = creation.await.expect("the creation must not panic");
        match expected {
            "exists" => assert!(matches!(refused, Err(TagError::TagExists)), "{refused:?}"),
            _ => assert!(
                matches!(refused, Err(TagError::TagQuotaReached)),
                "{refused:?}"
            ),
        }
    }
}

/// A rename waits too, and does not take the slug a creation in flight takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_waits_for_the_creation_in_flight() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let tag = create(&db, workspace, owner, "before").await.id;
    let front = db.begin().await.expect("a transaction must open");
    hold_catalogue(&front, workspace).await;
    insert_slugs(&front, workspace, vec!["taken".to_owned()]).await;

    let writer = single_connection(&test_env::database_url()).await;
    let writer_pid = backend_pid(&writer).await;
    let rename = tokio::spawn(async move {
        tag_service::rename_tag(&writer, workspace, owner, tag, named("taken")).await
    });
    assert!(
        reaches_lock(&db, writer_pid, || rename.is_finished()).await,
        "the rename must wait"
    );
    front.commit().await.expect("the creation commits");

    let refused = rename.await.expect("the rename must not panic");
    assert!(matches!(refused, Err(TagError::TagExists)), "{refused:?}");
}

/// A creation and a rename that waited are dated after what they waited for,
/// so that the feed keeps the order of the changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_that_waited_is_dated_after_its_wait() {
    let db = connect().await;
    for kind in ["tag.created", "tag.renamed"] {
        let (workspace, owner) = solo(&db).await;
        let tag = create(&db, workspace, owner, "first").await.id;
        let front = db.begin().await.expect("a transaction must open");
        hold_catalogue(&front, workspace).await;

        let writer = single_connection(&test_env::database_url()).await;
        let writer_pid = backend_pid(&writer).await;
        let change = tokio::spawn(async move {
            match kind {
                "tag.created" => {
                    tag_service::create_tag(&writer, workspace, owner, named("last")).await
                }
                _ => tag_service::rename_tag(&writer, workspace, owner, tag, named("last")).await,
            }
        });
        assert!(
            reaches_lock(&db, writer_pid, || change.is_finished()).await,
            "{kind}: the change must wait"
        );
        let released_at = Utc::now();
        front.commit().await.expect("the change in front commits");
        change
            .await
            .expect("the change must not panic")
            .expect("the change goes through");

        let line = activity_log::Entity::find()
            .filter(activity_log::Column::WorkspaceId.eq(workspace))
            .filter(activity_log::Column::Type.eq(kind))
            .order_by_desc(activity_log::Column::CreatedAt)
            .one(&db)
            .await
            .expect("the feed must be readable")
            .expect("the change has its line");
        assert!(
            line.created_at.with_timezone(&Utc) >= released_at,
            "{kind} is dated before what it waited for"
        );
    }
}

/// Twenty creations at once with five places left: five go through, and the
/// others are told of the quota.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_quota_holds_against_creations_at_once() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let filler = (5..MAX_TAGS_PER_WORKSPACE).map(|n| format!("fill-{n}"));
    insert_slugs(&db, workspace, filler.collect()).await;

    let gate = std::sync::Arc::new(tokio::sync::Barrier::new(20));
    let creations: Vec<_> = (0..20)
        .map(|n| {
            let (db, gate) = (db.clone(), gate.clone());
            tokio::spawn(async move {
                gate.wait().await;
                tag_service::create_tag(&db, workspace, owner, named(&format!("new {n}"))).await
            })
        })
        .collect();
    let mut created = 0;
    for creation in creations {
        match creation.await.expect("a creation must not panic") {
            Ok(_) => created += 1,
            Err(TagError::TagQuotaReached) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!(created, 5);
    assert_eq!(
        slugs(&db, workspace).await.len() as u64,
        MAX_TAGS_PER_WORKSPACE
    );
}

/// A deletion waits for a challenge being given the tag, then takes the link
/// along and counts it; its line is dated after that wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_counts_a_link_in_flight() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let tag = create(&db, workspace, owner, "doomed").await.id;
    let challenge = insert_challenge(&db, workspace).await;

    // As a set of the tags does: the tag is held, then linked.
    let setting = db.begin().await.expect("a transaction must open");
    tags::Entity::find_by_id(tag)
        .lock(LockType::KeyShare)
        .one(&setting)
        .await
        .expect("the tag must lock");
    let (deletion, waited) = delete_in_background(&db, workspace, owner, tag).await;
    assert!(waited, "the deletion must wait for the tag");
    link(&setting, challenge, tag).await;
    let linked_at = Utc::now();
    setting.commit().await.expect("the link commits");

    deletion
        .await
        .expect("the deletion must not panic")
        .expect("the deletion goes through");
    assert_deleted_with(&db, workspace, 1, linked_at).await;
}

/// And it does not count a link that was being removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_does_not_count_a_link_being_removed() {
    let db = connect().await;
    let (workspace, owner) = solo(&db).await;
    let tag = create(&db, workspace, owner, "doomed").await.id;
    let (leaving, staying) = (
        insert_challenge(&db, workspace).await,
        insert_challenge(&db, workspace).await,
    );
    link(&db, leaving, tag).await;
    link(&db, staying, tag).await;

    let removing = db.begin().await.expect("a transaction must open");
    challenge_tags::Entity::delete_by_id((leaving, tag))
        .exec(&removing)
        .await
        .expect("the link is removed, not committed");
    let (deletion, waited) = delete_in_background(&db, workspace, owner, tag).await;
    assert!(waited, "the deletion must wait for the link");
    let removed_at = Utc::now();
    removing.commit().await.expect("the removal commits");

    deletion
        .await
        .expect("the deletion must not panic")
        .expect("the deletion goes through");
    assert_deleted_with(&db, workspace, 1, removed_at).await;
}

type Deletion = tokio::task::JoinHandle<Result<(), TagError>>;

/// Starts a deletion on a connection of its own, and says whether it came to
/// wait on a lock.
async fn delete_in_background(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
    tag: Uuid,
) -> (Deletion, bool) {
    let writer = single_connection(&test_env::database_url()).await;
    let pid = backend_pid(&writer).await;
    let deletion =
        tokio::spawn(async move { tag_service::delete_tag(&writer, workspace, actor, tag).await });
    let waited = reaches_lock(db, pid, || deletion.is_finished()).await;
    (deletion, waited)
}

/// The deletion's line counts `challenges`, no link is left behind the count,
/// and the line is dated after `after`.
async fn assert_deleted_with(
    db: &DatabaseConnection,
    workspace: Uuid,
    challenges: u64,
    after: DateTime<Utc>,
) {
    let line = activity_log::Entity::find()
        .filter(activity_log::Column::WorkspaceId.eq(workspace))
        .filter(activity_log::Column::Type.eq("tag.deleted"))
        .one(db)
        .await
        .expect("the feed must be readable")
        .expect("the deletion has its line");
    assert_eq!(
        line.payload,
        json!({"slug": "doomed", "challenges": challenges})
    );
    assert!(
        line.created_at.with_timezone(&Utc) >= after,
        "a deletion that waited is dated after what it waited for"
    );
    assert!(slugs(db, workspace).await.is_empty());
}

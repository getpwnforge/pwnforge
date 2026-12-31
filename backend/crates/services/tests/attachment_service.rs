//! `attachment_service` against a real Postgres and a real object store: who
//! may do what, the refusals and their order, the quotas and what holds when
//! uploads meet, what each way of failing leaves behind, and what the feed and
//! the logs get.
//!
//! Runs against the shared test database, on rows of the test's own. The quota
//! of the instance adds up every row there is, so its tests take a throwaway
//! database. The services come from `test_env`.

use std::error::Error;
use std::time::Duration;

use bytes::Bytes;
use domain::dto::attachment::AttachmentResponse;
use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{
    activity_log, categories, challenge_attachments, challenges, object_purge_queue, team_members,
    teams, users, workspace_members, workspaces,
};
use domain::filename::Filename;
use migration::MigratorTrait;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Func, OnConflict, Query};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
};
use serde_json::{Value, json};
use services::attachment_service::{
    self, AttachmentError, MAX_BYTES, NewAttachment, Upload, begin_upload,
};
use services::auth_service::AuthError;
use services::challenge_service::{self, ChallengeError};
use services::config::AttachmentQuotas;
use services::log_error::brief;
use services::object_purge_service::UploadReservation;
use services::storage_service::{Bucket, ObjectStore, S3Store, StorageError, attachment_key};
use services::transfer::{ChannelBody, Pace, TransferError, channel_body};
use services::workspace_service::{self, WorkspaceError};
use tokio::sync::mpsc;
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
#[path = "common/storage.rs"]
mod storage;

use lock_waits::{backend_pid, reaches_lock, single_connection};
use logs::Logs;
use scratch::in_scratch_database;
use storage::storage_config;

async fn connect() -> DatabaseConnection {
    let db = shared::connect().await;
    ensure_category(&db).await;
    db
}

/// The category the tests use, as the seed writes it.
async fn ensure_category(db: &DatabaseConnection) {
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

fn store() -> ObjectStore {
    ObjectStore::S3(S3Store::new(&storage_config()))
}

/// The same buckets behind a credential they do not know.
fn refusing_store() -> ObjectStore {
    let mut config = storage_config();
    config.secret_access_key = "0".repeat(64);
    ObjectStore::S3(S3Store::new(&config))
}

async fn create_user(db: &DatabaseConnection) -> Uuid {
    users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("att-{}", Uuid::now_v7().simple())),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

async fn create_workspace(db: &DatabaseConnection, team: Uuid) -> Uuid {
    workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(Some(team)),
        slug: Set(format!("att-{}", Uuid::now_v7().simple())),
        name: Set("Files".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set("team".to_owned()),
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

/// A team workspace with a challenge, and everyone a rule distinguishes.
#[derive(Clone)]
struct World {
    workspace: Uuid,
    captain: Uuid,
    admin: Uuid,
    member: Uuid,
    member2: Uuid,
    viewer: Uuid,
    guest_member: Uuid,
    guest_viewer: Uuid,
    excluded: Uuid,
    stranger: Uuid,
    challenge: Uuid,
    slug: String,
}

async fn world(db: &DatabaseConnection) -> World {
    let captain = create_user(db).await;
    let team = teams::ActiveModel {
        id: Set(Uuid::now_v7()),
        slug: Set(format!("att-{}", Uuid::now_v7().simple())),
        name: Set("Files".to_owned()),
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

    let workspace = create_workspace(db, team).await;
    let (guest_member, guest_viewer) = (create_user(db).await, create_user(db).await);
    for (user, role, is_guest) in [
        (guest_member, "member", true),
        (guest_viewer, "viewer", true),
        (excluded, Membership::Excluded.as_str(), false),
    ] {
        set_override(db, workspace, user, role, is_guest).await;
    }
    let (challenge, slug) = create_challenge(db, workspace, member).await;

    World {
        workspace,
        captain,
        admin,
        member,
        member2,
        viewer,
        guest_member,
        guest_viewer,
        excluded,
        stranger: create_user(db).await,
        challenge,
        slug,
    }
}

async fn set_override(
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

async fn create_challenge(db: &DatabaseConnection, ws: Uuid, actor: Uuid) -> (Uuid, String) {
    let input = serde_json::from_value(json!({"name": "Baby ROP", "category": "pwn"}))
        .expect("a valid creation");
    let created = challenge_service::create_challenge(db, ws, actor, input)
        .await
        .expect("the fixture challenge must be created");
    (created.id, created.slug)
}

async fn set_workspace(db: &DatabaseConnection, change: workspaces::ActiveModel) {
    change.update(db).await.expect("the workspace must update");
}

async fn archive(db: &DatabaseConnection, workspace: Uuid, archived: bool) {
    let change = workspaces::ActiveModel {
        id: Unchanged(workspace),
        archived: Set(archived),
        ..Default::default()
    };
    set_workspace(db, change).await;
}

fn new(name: &str, size: u64) -> NewAttachment {
    NewAttachment {
        filename: Filename::parse(name),
        size,
    }
}

const ROOMY: AttachmentQuotas = AttachmentQuotas {
    files_per_challenge: 1000,
    workspace_bytes: 1 << 40,
    instance_bytes: 1 << 50,
};

/// The address of the database behind `db`.
async fn url_of(db: &DatabaseConnection) -> String {
    let name = Query::select()
        .expr_as(
            Func::cust("current_database").cast_as(Alias::new("text")),
            "name",
        )
        .to_owned();
    let row = db.query_one(&name).await.expect("the query must succeed");
    let name: String = row
        .and_then(|row| row.try_get("", "name").ok())
        .expect("a database has a name");
    let url = test_env::database_url();
    let (server, _) = url.rsplit_once('/').expect("a URL with a database");
    format!("{server}/{name}")
}

/// The body of a client that has all of `content` ready.
fn whole(content: &[u8]) -> ChannelBody {
    let (client, body) = channel_body(content.len() as u64);
    let content = Bytes::copy_from_slice(content);
    tokio::spawn(async move { client.send(content).await });
    body
}

/// A file of `actor` on the world's challenge, through every step.
async fn send(
    db: &DatabaseConnection,
    w: &World,
    actor: Uuid,
    name: &str,
    content: &[u8],
) -> Result<AttachmentResponse, AttachmentError> {
    let new = new(name, content.len() as u64);
    begin_upload(db, ROOMY, w.workspace, actor, &w.slug, new)
        .await?
        .receive(db, &store(), whole(content), Pace::DEFAULT)
        .await
}

async fn sent(db: &DatabaseConnection, w: &World, actor: Uuid) -> AttachmentResponse {
    send(db, w, actor, "chall.zip", b"content")
        .await
        .expect("the fixture file must be sent")
}

/// Everything a download gives, and whether it ended well.
async fn download(
    db: &DatabaseConnection,
    w: &World,
    actor: Uuid,
    id: Uuid,
) -> Result<(Vec<u8>, bool), AttachmentError> {
    use http_body::Body;
    let file = attachment_service::readable_attachment(db, w.workspace, actor, &w.slug, id).await?;
    let (mut body, feed) = file.open(&store(), Pace::DEFAULT).await?;
    let read = async move {
        let mut read = Vec::new();
        while let Some(frame) =
            std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await
        {
            match frame {
                Ok(frame) => read.extend_from_slice(&frame.into_data().expect("data")),
                Err(_) => return (read, false),
            }
        }
        (read, true)
    };
    let ((), read) = tokio::join!(feed, read);
    Ok(read)
}

async fn holds(key: &str) -> bool {
    match store().get(Bucket::Attachments, key, 1 << 30).await {
        Ok(_) => true,
        Err(StorageError::NotFound) => false,
        Err(error) => panic!("reading {key} failed: {error}"),
    }
}

/// The rows of the queue about this workspace.
async fn queued(db: &DatabaseConnection, workspace: Uuid) -> Vec<object_purge_queue::Model> {
    object_purge_queue::Entity::find()
        .filter(object_purge_queue::Column::Path.starts_with(workspace.to_string()))
        .all(db)
        .await
        .expect("the queue must be readable")
}

async fn recorded(db: &DatabaseConnection, workspace: Uuid) -> u64 {
    challenge_attachments::Entity::find()
        .filter(challenge_attachments::Column::WorkspaceId.eq(workspace))
        .count(db)
        .await
        .expect("the attachments must be countable")
}

/// The feed of a workspace but for the creation of its challenges, oldest
/// first.
async fn feed(db: &DatabaseConnection, workspace: Uuid) -> Vec<activity_log::Model> {
    activity_log::Entity::find()
        .filter(activity_log::Column::WorkspaceId.eq(workspace))
        .filter(activity_log::Column::Type.ne("challenge.created"))
        .order_by_asc(activity_log::Column::CreatedAt)
        .order_by_asc(activity_log::Column::Id)
        .all(db)
        .await
        .expect("the feed must be readable")
}

/// What the purge of an account does to its files.
async fn forget_uploader(db: &DatabaseConnection, attachment: Uuid) {
    challenge_attachments::Entity::update_many()
        .col_expr(
            challenge_attachments::Column::UploaderId,
            Expr::value(Option::<Uuid>::None),
        )
        .filter(challenge_attachments::Column::Id.eq(attachment))
        .exec(db)
        .await
        .expect("the uploader must be cleared");
}

/// The outcome as a word, for the tables below.
fn outcome<T>(result: &Result<T, AttachmentError>) -> &'static str {
    use AttachmentError as E;
    match result {
        Ok(_) => "ok",
        Err(E::Challenge(ChallengeError::Workspace(WorkspaceError::WorkspaceNotFound))) => {
            "workspace"
        }
        Err(E::Challenge(ChallengeError::Workspace(WorkspaceError::Archived))) => "archived",
        Err(E::Challenge(ChallengeError::InsufficientRole)) => "role",
        Err(E::Challenge(ChallengeError::ChallengeNotFound)) => "challenge",
        Err(E::AttachmentNotFound) => "attachment",
        Err(E::InvalidFilename(_)) => "name",
        Err(E::TooLarge) => "size",
        Err(E::LimitReached) => "files",
        Err(E::WorkspaceFull) => "workspace bytes",
        Err(E::InstanceFull) => "instance bytes",
        Err(E::Transfer(TransferError::SizeMismatch)) => "mismatch",
        Err(E::Transfer(TransferError::ClientGone)) => "gone",
        Err(E::Transfer(TransferError::ClientStalled)) => "stalled",
        Err(E::Transfer(TransferError::Store(_) | TransferError::StoreStalled)) => "store",
        Err(E::Account(AuthError::AccountSuspended { .. })) => "suspended",
        Err(E::Account(AuthError::PendingDeletion)) => "leaving",
        Err(E::Expired) => "expired",
        Err(E::ObjectLost(_)) => "lost",
        Err(other) => panic!("unexpected: {other:?}"),
    }
}

/// A file goes through every step: the object under its ids, the row with
/// what was counted and hashed, one line of feed, an empty queue. It is
/// listed newest first, read back whole, and deleted with its object.
#[tokio::test]
async fn a_file_is_sent_listed_read_and_deleted() {
    let db = connect().await;
    let w = world(&db).await;
    let content = [b"\x89PNG\r\n\x1a\n".as_slice(), &[7; 3000]].concat();
    let file = send(&db, &w, w.member, "../d\u{e9}fi.png", &content)
        .await
        .expect("a member sends a file");

    assert_eq!(file.filename, ".._d\u{e9}fi.png");
    assert_eq!(file.content_type, "image/png");
    assert_eq!(file.size_bytes, 3008);
    use sha2::Digest;
    assert_eq!(file.sha256, hex::encode(sha2::Sha256::digest(&content)));
    let uploader = file.uploader.as_ref().expect("whoever sent it");
    assert_eq!(uploader.user_id, w.member);
    let key = attachment_key(w.workspace, w.challenge, file.id);
    assert!(holds(&key).await);
    assert!(queued(&db, w.workspace).await.is_empty(), "nothing is left");

    let empty = send(&db, &w, w.member2, "empty", b"")
        .await
        .expect("an empty file is a file");
    let ws = w.workspace;
    let listed = attachment_service::list_attachments(&db, ws, w.viewer, &w.slug)
        .await
        .expect("a viewer lists");
    assert!(listed == [empty.clone(), file.clone()], "newest first");
    for (file, content) in [(&file, &content[..]), (&empty, b"")] {
        let (read, whole) = download(&db, &w, w.viewer, file.id)
            .await
            .expect("a viewer downloads");
        assert!(read == content && whole);
    }

    attachment_service::delete_attachment(&db, &store(), ws, w.member, &w.slug, file.id)
        .await
        .expect("whoever sent it deletes it");
    assert!(!holds(&key).await);
    assert!(queued(&db, ws).await.is_empty());
    assert_eq!(recorded(&db, ws).await, 1);
    let lines: Vec<(String, Option<Uuid>, Option<Uuid>, Value)> = feed(&db, ws)
        .await
        .into_iter()
        .map(|line| (line.r#type, line.actor_id, line.target_id, line.payload))
        .collect();
    let on = json!({"challenge_id": w.challenge});
    assert_eq!(
        lines,
        [
            (
                "attachment.added".to_owned(),
                Some(w.member),
                Some(file.id),
                on.clone()
            ),
            (
                "attachment.added".to_owned(),
                Some(w.member2),
                Some(empty.id),
                on
            ),
            (
                "attachment.deleted".to_owned(),
                Some(w.member),
                Some(file.id),
                json!({"challenge_id": w.challenge, "uploader_id": w.member})
            ),
        ]
    );
    store()
        .delete_prefix(Bucket::Attachments, &format!("{ws}/"))
        .await
        .ok();
}

/// Who sends, who reads, in a live workspace and in an archived one.
#[tokio::test]
async fn access_follows_the_role() {
    let db = connect().await;
    let w = world(&db).await;
    let file = sent(&db, &w, w.member).await;
    for archived in [false, true] {
        archive(&db, w.workspace, archived).await;
        let writes = if archived { "archived" } else { "ok" };
        for (who, user, sends, reads) in [
            ("captain", w.captain, writes, "ok"),
            ("admin", w.admin, writes, "ok"),
            ("member", w.member2, writes, "ok"),
            ("guest member", w.guest_member, writes, "ok"),
            ("viewer", w.viewer, "role", "ok"),
            ("guest viewer", w.guest_viewer, "role", "ok"),
            ("excluded", w.excluded, "workspace", "workspace"),
            ("stranger", w.stranger, "workspace", "workspace"),
        ] {
            let what = format!("{who}, archived: {archived}");
            assert_eq!(
                outcome(&send(&db, &w, user, "a", b"a").await),
                sends,
                "{what}"
            );
            let listed =
                attachment_service::list_attachments(&db, w.workspace, user, &w.slug).await;
            assert_eq!(outcome(&listed), reads, "{what}");
            let read = download(&db, &w, user, file.id).await;
            assert_eq!(outcome(&read), reads, "{what}");
        }
    }
}

/// Who deletes: whoever sent it while a Member, and an Admin anyone's. A file
/// whose sender's account is gone is someone else's.
#[tokio::test]
async fn a_file_is_deleted_by_its_sender_or_an_admin() {
    let db = connect().await;
    let w = world(&db).await;
    for (who, user, own, others, orphaned) in [
        ("admin", w.admin, "ok", "ok", "ok"),
        ("captain", w.captain, "ok", "ok", "ok"),
        ("member", w.member2, "ok", "role", "role"),
        ("guest member", w.guest_member, "ok", "role", "role"),
        ("viewer", w.viewer, "role", "role", "role"),
        (
            "stranger",
            w.stranger,
            "workspace",
            "workspace",
            "workspace",
        ),
    ] {
        for (whose, expected) in [("own", own), ("others", others), ("orphaned", orphaned)] {
            let file = sent(&db, &w, w.member).await;
            if whose == "orphaned" {
                forget_uploader(&db, file.id).await;
            } else if whose == "own" {
                challenge_attachments::ActiveModel {
                    id: Unchanged(file.id),
                    uploader_id: Set(Some(user)),
                    ..Default::default()
                }
                .update(&db)
                .await
                .expect("the file changes hands");
            }
            let ws = w.workspace;
            let deleted =
                attachment_service::delete_attachment(&db, &store(), ws, user, &w.slug, file.id)
                    .await;
            assert_eq!(outcome(&deleted), expected, "{who}, {whose}");
            let key = attachment_key(ws, w.challenge, file.id);
            assert_eq!(holds(&key).await, expected != "ok", "{who}, {whose}");
        }
    }

    let orphan = attachment_service::list_attachments(&db, w.workspace, w.viewer, &w.slug)
        .await
        .expect("a viewer lists");
    assert!(orphan.iter().any(|file| file.uploader.is_none()));

    let file = sent(&db, &w, w.member).await;
    archive(&db, w.workspace, true).await;
    let deleted = attachment_service::delete_attachment(
        &db,
        &store(),
        w.workspace,
        w.admin,
        &w.slug,
        file.id,
    )
    .await;
    assert_eq!(outcome(&deleted), "archived");
}

/// The end of the event stops nothing, even on a workspace that locks its
/// challenges.
#[tokio::test]
async fn files_stay_open_after_the_event() {
    let db = connect().await;
    let w = world(&db).await;
    let yesterday = chrono::Utc::now() - chrono::Duration::days(1);
    let ended = workspaces::ActiveModel {
        id: Unchanged(w.workspace),
        starts_at: Set(Some((yesterday - chrono::Duration::days(1)).into())),
        ends_at: Set(Some(yesterday.into())),
        lock_after_end: Set(true),
        ..Default::default()
    };
    set_workspace(&db, ended).await;
    let file = sent(&db, &w, w.member).await;
    let (_, whole) = download(&db, &w, w.viewer, file.id)
        .await
        .expect("it reads");
    assert!(whole);
    let ws = w.workspace;
    attachment_service::delete_attachment(&db, &store(), ws, w.member, &w.slug, file.id)
        .await
        .expect("it deletes");
}

/// A file is found on its own challenge only, for a read and for a deletion.
#[tokio::test]
async fn a_file_belongs_to_one_challenge() {
    let db = connect().await;
    let (w, elsewhere) = (world(&db).await, world(&db).await);
    let file = sent(&db, &w, w.member).await;
    let foreign = sent(&db, &elsewhere, elsewhere.member).await;
    let (_, other) = create_challenge(&db, w.workspace, w.member).await;

    let ws = w.workspace;
    for (slug, id, expected) in [
        (&other, file.id, "attachment"),
        (&w.slug, foreign.id, "attachment"),
        (&w.slug, Uuid::now_v7(), "attachment"),
        (&"no-such".to_owned(), file.id, "challenge"),
        (&"a\0b".to_owned(), file.id, "challenge"),
    ] {
        let there = World {
            slug: slug.clone(),
            ..w.clone()
        };
        let read = download(&db, &there, w.admin, id).await;
        assert_eq!(outcome(&read), expected, "{slug}");
        let deleted =
            attachment_service::delete_attachment(&db, &store(), ws, w.admin, slug, id).await;
        assert_eq!(outcome(&deleted), expected, "{slug}");
    }
    assert_eq!(recorded(&db, ws).await, 1);
    assert_eq!(recorded(&db, elsewhere.workspace).await, 1);
}

/// Each refusal comes before the next: the access, the archive, the name, the
/// size, the challenge, the number of files, then the bytes.
#[tokio::test]
async fn refusals_come_in_order() {
    let db = connect().await;
    let w = world(&db).await;
    let nothing = AttachmentQuotas {
        files_per_challenge: 0,
        workspace_bytes: 1,
        instance_bytes: 1,
    };
    let no_bytes = AttachmentQuotas {
        files_per_challenge: 1,
        ..nothing
    };
    let (bad, big) = ("..", MAX_BYTES + 1);
    let try_with = async |actor, slug: &str, name: &str, size, quotas| {
        let begun = begin_upload(&db, quotas, w.workspace, actor, slug, new(name, size)).await;
        outcome(&begun)
    };
    assert_eq!(try_with(w.viewer, "x", bad, big, nothing).await, "role");
    archive(&db, w.workspace, true).await;
    assert_eq!(try_with(w.viewer, "x", bad, big, nothing).await, "role");
    assert_eq!(try_with(w.member, "x", bad, big, nothing).await, "archived");
    archive(&db, w.workspace, false).await;
    assert_eq!(try_with(w.member, "x", bad, big, nothing).await, "name");
    assert_eq!(try_with(w.member, "x", "a", big, nothing).await, "size");
    let most = MAX_BYTES;
    assert_eq!(
        try_with(w.member, "x", "a", most, nothing).await,
        "challenge"
    );
    let slug = &w.slug;
    assert_eq!(try_with(w.member, slug, "a", most, nothing).await, "files");
    assert_eq!(
        try_with(w.member, slug, "a", most, no_bytes).await,
        "workspace bytes"
    );
    assert!(
        queued(&db, w.workspace).await.is_empty(),
        "nothing reserved"
    );
    assert_eq!(try_with(w.member, slug, "a", most, ROOMY).await, "ok");
    assert_eq!(queued(&db, w.workspace).await.len(), 1);
}

/// An upload of `size` bytes begun by `w.member`, receiving in a task of its
/// own from the sender returned.
async fn receiving(
    db: &DatabaseConnection,
    w: &World,
    size: u64,
    store: ObjectStore,
) -> (
    mpsc::Sender<Bytes>,
    JoinHandle<Result<AttachmentResponse, AttachmentError>>,
) {
    let upload = begin_upload(db, ROOMY, w.workspace, w.member, &w.slug, new("a", size))
        .await
        .expect("the upload begins");
    let (client, body) = channel_body(size);
    let db = db.clone();
    let task = tokio::spawn(async move { upload.receive(&db, &store, body, Pace::DEFAULT).await });
    (client, task)
}

/// While the bytes come: the queue names the object, holds the size and is due
/// in an hour, nothing is listed, and no connection to the database is held:
/// the pool here has only one, and it answers.
#[tokio::test]
async fn an_upload_is_queued_and_holds_no_connection_while_it_lasts() {
    let shared = connect().await;
    let w = world(&shared).await;
    let db = single_connection(&test_env::database_url()).await;
    let (client, task) = receiving(&db, &w, 10, store()).await;
    client.send(vec![1; 4].into()).await.expect("it is read");

    let read = tokio::time::timeout(Duration::from_secs(5), queued(&db, w.workspace)).await;
    let rows = read.expect("the connection is free");
    let [row] = &rows[..] else {
        panic!("one row per upload: {rows:?}")
    };
    assert_eq!((&*row.target, row.reserved_bytes), ("key", Some(10)));
    assert!(
        row.path
            .starts_with(&format!("{}/{}/", w.workspace, w.challenge))
    );
    assert!(!holds(&row.path).await);
    assert_eq!(recorded(&db, w.workspace).await, 0);

    client.send(vec![2; 6].into()).await.expect("it is read");
    let file = task.await.expect("no panic").expect("the file is recorded");
    assert_eq!(
        row.path,
        attachment_key(w.workspace, w.challenge, file.id),
        "the id was drawn when the upload began"
    );
    assert!(queued(&db, w.workspace).await.is_empty());
}

/// Every way an upload fails: no file is recorded, the bytes come back at
/// once, no object is left, and the row stays for the retry pass.
#[tokio::test]
async fn a_failed_upload_leaves_nothing_but_a_row_to_retry() {
    let db = connect().await;
    let w = world(&db).await;
    let brisk = Pace {
        idle: Duration::from_millis(300),
        ..Pace::DEFAULT
    };
    for (expected, given, stays, store) in [
        ("mismatch", 11, false, store()),
        ("gone", 4, false, store()),
        ("stalled", 4, true, store()),
        ("store", 10, false, refusing_store()),
    ] {
        let begun = begin_upload(&db, ROOMY, w.workspace, w.member, &w.slug, new("a", 10));
        let upload = begun.await.expect("the upload begins");
        // The size this body announces is not the one the request did, as a
        // client that lies would have it.
        let announced = if expected == "store" { 10 } else { 20 };
        let (client, body) = channel_body(announced);
        client
            .send(vec![1; given].into())
            .await
            .expect("the first chunk waits in the channel");
        let client = stays.then_some(client);
        let received = upload.receive(&db, &store, body, brisk).await;
        assert_eq!(outcome(&received), expected);
        drop(client);

        let rows = queued(&db, w.workspace).await;
        let [row] = &rows[..] else {
            panic!("{expected}: {rows:?}")
        };
        assert_eq!(row.reserved_bytes, None, "{expected}");
        assert!(!holds(&row.path).await, "{expected}");
        assert_eq!(recorded(&db, w.workspace).await, 0, "{expected}");
        assert!(feed(&db, w.workspace).await.is_empty(), "{expected}");
        object_purge_queue::Entity::delete_by_id(row.id)
            .exec(&db)
            .await
            .expect("the row deletes");
    }
}

/// What changes while the bytes come is seen before the file is recorded: the
/// member excluded or made a viewer, the workspace archived, the challenge
/// deleted, even with another of the same slug in its place, the account
/// suspended or about to be deleted, and a reservation about to run out.
#[tokio::test]
async fn what_changes_during_an_upload_is_checked_again() {
    let db = connect().await;
    for (change, expected) in [
        ("excluded", "workspace"),
        ("viewer", "role"),
        ("archived", "archived"),
        ("deleted", "challenge"),
        ("replaced", "challenge"),
        ("suspended", "suspended"),
        ("leaving", "leaving"),
        ("late", "expired"),
    ] {
        let w = world(&db).await;
        let (client, task) = receiving(&db, &w, 10, store()).await;
        client.send(vec![1; 4].into()).await.expect("it is read");
        let key = queued(&db, w.workspace).await.remove(0).path;

        match change {
            "excluded" | "viewer" => {
                set_override(&db, w.workspace, w.member, change, false).await;
            }
            "archived" => archive(&db, w.workspace, true).await,
            "suspended" | "leaving" => {
                let now = Some(chrono::Utc::now().into());
                let mut account = users::ActiveModel {
                    id: Unchanged(w.member),
                    ..Default::default()
                };
                if change == "suspended" {
                    account.suspended_at = Set(now);
                } else {
                    account.purge_scheduled_at = Set(now);
                }
                account.update(&db).await.expect("the account updates");
            }
            "deleted" | "replaced" => {
                challenges::Entity::delete_by_id(w.challenge)
                    .exec(&db)
                    .await
                    .expect("the challenge deletes");
                if change == "replaced" {
                    // Slugs are drawn, so this one is given by hand.
                    let (id, _) = create_challenge(&db, w.workspace, w.admin).await;
                    challenges::ActiveModel {
                        id: Unchanged(id),
                        slug: Set(w.slug.clone()),
                        ..Default::default()
                    }
                    .update(&db)
                    .await
                    .expect("the slug is free again");
                }
            }
            _ => {
                object_purge_queue::Entity::update_many()
                    .col_expr(
                        object_purge_queue::Column::NextAttemptAt,
                        Expr::value(chrono::Utc::now() + chrono::Duration::minutes(4)),
                    )
                    .filter(object_purge_queue::Column::Path.eq(&key))
                    .exec(&db)
                    .await
                    .expect("the deadline moves");
            }
        }

        client.send(vec![2; 6].into()).await.expect("it is read");
        let received = task.await.expect("no panic");
        assert_eq!(outcome(&received), expected, "{change}");
        assert!(!holds(&key).await, "{change}: the object is gone");
        assert_eq!(recorded(&db, w.workspace).await, 0, "{change}");
        let rows = queued(&db, w.workspace).await;
        assert_eq!(rows.len(), 1, "{change}");
        assert_eq!(rows[0].reserved_bytes, None, "{change}");
    }
}

/// The number of files counts those on their way, and only those of the
/// challenge; deleting one makes room, and so does an upload that fails.
#[tokio::test]
async fn a_challenge_holds_so_many_files() {
    let db = connect().await;
    let w = world(&db).await;
    let quotas = AttachmentQuotas {
        files_per_challenge: 2,
        ..ROOMY
    };
    let (_, other) = create_challenge(&db, w.workspace, w.member).await;
    let begin = async |slug: &str| {
        begin_upload(&db, quotas, w.workspace, w.member, slug, new("a", 3)).await
    };
    let file = sent(&db, &w, w.member).await;
    let in_progress = begin(&w.slug).await.expect("the second fits");
    assert_eq!(outcome(&begin(&w.slug).await), "files");
    let elsewhere = begin(&other).await;
    assert_eq!(outcome(&elsewhere), "ok", "another challenge counts apart");

    let cut = channel_body(3).1;
    let failed = in_progress.receive(&db, &store(), cut, Pace::DEFAULT).await;
    assert_eq!(outcome(&failed), "gone");
    let again = begin(&w.slug).await.expect("the failed one made room");
    assert_eq!(outcome(&begin(&w.slug).await), "files");

    let ws = w.workspace;
    attachment_service::delete_attachment(&db, &store(), ws, w.member, &w.slug, file.id)
        .await
        .expect("it deletes");
    assert_eq!(outcome(&begin(&w.slug).await), "ok", "so did the deletion");
    drop(again);
}

/// The bytes of a workspace, to the last one: files and uploads in progress
/// add up, a failure gives its own back at once, an empty file always fits,
/// and what another workspace holds does not count.
#[tokio::test]
async fn a_workspace_fills_to_the_byte() {
    let db = connect().await;
    let (w, elsewhere) = (world(&db).await, world(&db).await);
    let quotas = AttachmentQuotas {
        workspace_bytes: 100,
        ..ROOMY
    };
    let (_, other) = create_challenge(&db, w.workspace, w.member).await;
    let begin = async |slug: &str, size| {
        begin_upload(&db, quotas, w.workspace, w.member, slug, new("a", size)).await
    };
    sent(&db, &elsewhere, elsewhere.member).await;
    send(&db, &w, w.member, "a", &[1; 40])
        .await
        .expect("40 of 100");

    assert_eq!(outcome(&begin(&other, 61).await), "workspace bytes");
    let in_progress = begin(&other, 60).await.expect("100 of 100");
    assert_eq!(outcome(&begin(&w.slug, 1).await), "workspace bytes");
    assert_eq!(
        outcome(&begin(&w.slug, 0).await),
        "ok",
        "nothing always fits"
    );

    let cut = channel_body(60).1;
    let failed = in_progress.receive(&db, &store(), cut, Pace::DEFAULT).await;
    assert_eq!(outcome(&failed), "gone");
    assert_eq!(outcome(&begin(&w.slug, 61).await), "workspace bytes");
    begin(&w.slug, 60)
        .await
        .expect("the room is back to the byte")
        .receive(&db, &store(), whole(&[2; 60]), Pace::DEFAULT)
        .await
        .expect("it is recorded");
    assert_eq!(outcome(&begin(&w.slug, 1).await), "workspace bytes");
}

/// Forty uploads at once on forty challenges, for five places: never a sixth,
/// whether the workspace or the instance is what runs out.
#[tokio::test]
async fn uploads_that_start_together_do_not_share_the_last_place() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        ensure_category(&db).await;
        for (full, quotas) in [
            (
                "workspace bytes",
                AttachmentQuotas {
                    workspace_bytes: 50,
                    ..ROOMY
                },
            ),
            (
                "instance bytes",
                AttachmentQuotas {
                    instance_bytes: 50,
                    ..ROOMY
                },
            ),
        ] {
            let mut starts = Vec::new();
            let w = world(&db).await;
            for _ in 0..40 {
                let (_, slug) = create_challenge(&db, w.workspace, w.member).await;
                starts.push(slug);
            }
            let starts = starts.into_iter().map(|slug| {
                let (db, w) = (db.clone(), w.clone());
                tokio::spawn(async move {
                    let new = new("a", 10);
                    let begun = begin_upload(&db, quotas, w.workspace, w.member, &slug, new).await;
                    outcome(&begun)
                })
            });
            let mut outcomes = Vec::new();
            for start in starts.collect::<Vec<_>>() {
                outcomes.push(start.await.expect("no panic"));
            }
            let count = |what| outcomes.iter().filter(|got| **got == what).count();
            assert_eq!((count("ok"), count(full)), (5, 35), "{outcomes:?}");
            // And to the byte: not one more, and an empty file still.
            for (size, expected) in [(1, full), (0, "ok")] {
                let new = new("a", size);
                let begun = begin_upload(&db, quotas, w.workspace, w.member, &w.slug, new).await;
                assert_eq!(outcome(&begun), expected, "{size} more");
            }
            object_purge_queue::Entity::delete_many()
                .exec(&db)
                .await
                .expect("the queue empties");
        }
        db.close().await.ok();
    })
    .await;
}

/// An upload that ends while another begins: its bytes pass from the
/// reservation to the file, and the one that begins sees them once, neither
/// twice nor not at all. The end is held in the middle of what the beginning
/// reads, on either table. In a database of its own: the uploads of another test
/// would wait on that table too, with the quota lock in hand, and this one
/// would then wait on them.
#[tokio::test]
async fn bytes_that_change_hands_are_counted_once() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");
        ensure_category(&db).await;
        let url = url_of(&db).await;
        for table in ["object_purge_queue", "challenge_attachments"] {
            let w = world(&db).await;
            let quotas = AttachmentQuotas {
                workspace_bytes: 100,
                ..ROOMY
            };
            let ids = (w.workspace, w.challenge, Uuid::now_v7());
            let txn = db.begin().await.expect("a transaction");
            let ending = UploadReservation::open(&txn, ids.0, ids.1, ids.2, 100)
                .await
                .expect("it reserves");
            txn.commit().await.expect("it commits");

            // The last step of an upload, not committed yet.
            let end = db.begin().await.expect("a transaction");
            assert!(ending.settle(&end).await.expect("it settles"));
            challenge_attachments::ActiveModel {
                id: Set(ids.2),
                workspace_id: Set(ids.0),
                challenge_id: Set(ids.1),
                uploader_id: Set(Some(w.member)),
                filename: Set("a".to_owned()),
                content_type: Set("application/octet-stream".to_owned()),
                size_bytes: Set(100),
                sha256: Set(vec![0; 32]),
                ..Default::default()
            }
            .insert(&end)
            .await
            .expect("it records");
            end.execute_unprepared(match table {
                "object_purge_queue" => "LOCK TABLE object_purge_queue IN ACCESS EXCLUSIVE MODE",
                _ => "LOCK TABLE challenge_attachments IN ACCESS EXCLUSIVE MODE",
            })
            .await
            .expect("the table locks");

            let alone = single_connection(&url).await;
            let pid = backend_pid(&alone).await;
            let begins = {
                let w = w.clone();
                tokio::spawn(async move {
                    let new = new("b", 1);
                    let begun =
                        begin_upload(&alone, quotas, w.workspace, w.member, &w.slug, new).await;
                    outcome(&begun)
                })
            };
            assert!(reaches_lock(&db, pid, || begins.is_finished()).await);
            end.commit().await.expect("it commits");
            assert_eq!(
                begins.await.expect("no panic"),
                "workspace bytes",
                "held on {table}"
            );
        }
        db.close().await.ok();
    })
    .await;
}

/// An object with one byte changed, the size kept: the download ends in a
/// failure before its last chunk, and the logs name the attachment. One that
/// is missing or of another size does not start.
#[tokio::test]
async fn an_object_that_is_not_the_file_is_never_given_as_one() {
    let logs = Logs::capture();
    let db = connect().await;
    let w = world(&db).await;
    let content: Vec<u8> = (0..300_000u32).flat_map(u32::to_le_bytes).collect();
    let file = send(&db, &w, w.member, "dump.bin", &content)
        .await
        .expect("it is sent");
    let key = attachment_key(w.workspace, w.challenge, file.id);
    let rewrite = async |content: Vec<u8>| {
        store()
            .put(Bucket::Attachments, &key, content, "")
            .await
            .expect("the object is replaced");
    };

    let mut altered = content.clone();
    altered[0] ^= 1;
    rewrite(altered).await;
    let (read, whole) = download(&db, &w, w.viewer, file.id)
        .await
        .expect("it starts");
    assert!(!whole, "the client must see a failure");
    assert!(read.len() < content.len(), "the last chunk is held back");
    let said = logs.text();
    assert!(said.contains(&file.id.to_string()), "{said}");
    assert!(
        said.contains("did not give the file as it was sent"),
        "{said}"
    );

    for lost in ["longer", "missing"] {
        if lost == "longer" {
            rewrite([&content[..], b"!"].concat()).await;
        } else {
            store()
                .delete(Bucket::Attachments, &key)
                .await
                .expect("gone");
        }
        let before = logs.text().len();
        let refused = download(&db, &w, w.viewer, file.id).await;
        assert_eq!(outcome(&refused), "lost", "{lost}");
        assert!(logs.text()[before..].contains("lost or damaged"), "{lost}");
    }

    rewrite(content.clone()).await;
    let (read, whole) = download(&db, &w, w.viewer, file.id)
        .await
        .expect("it starts");
    assert!(
        whole && read == content,
        "control: the file itself is given"
    );
}

/// A deletion the store refuses still deletes the file, and leaves its object
/// to the queue.
#[tokio::test]
async fn a_deletion_does_not_wait_for_the_store() {
    let db = connect().await;
    let w = world(&db).await;
    let file = sent(&db, &w, w.member).await;
    let ws = w.workspace;
    attachment_service::delete_attachment(&db, &refusing_store(), ws, w.member, &w.slug, file.id)
        .await
        .expect("the store is not asked for leave");
    assert_eq!(recorded(&db, ws).await, 0);
    let rows = queued(&db, ws).await;
    let [row] = &rows[..] else {
        panic!("its object must be queued: {rows:?}")
    };
    let key = attachment_key(ws, w.challenge, file.id);
    assert_eq!((&*row.target, &row.path), ("key", &key));
    assert_eq!((row.attempts, row.reserved_bytes), (1, None));
}

/// A challenge and a workspace go with their files, whatever the store
/// answers: what it refuses to delete is queued, as one prefix. A file being
/// sent meanwhile finds no challenge, and leaves no object either.
#[tokio::test]
async fn files_go_with_their_challenge_and_their_workspace() {
    let db = connect().await;
    for (what, store_then) in [("store up", store()), ("store down", refusing_store())] {
        let up = what == "store up";
        for whole_workspace in [false, true] {
            let what = format!("{what}, workspace: {whole_workspace}");
            let w = world(&db).await;
            let ws = w.workspace;
            let files = [
                sent(&db, &w, w.member).await.id,
                sent(&db, &w, w.captain).await.id,
            ];
            // Never recorded: an upload the process did not survive.
            let left = attachment_key(ws, w.challenge, Uuid::now_v7());
            store()
                .put(Bucket::Attachments, &left, b"left".to_vec(), "x/y")
                .await
                .expect("stored");
            let (_, other) = create_challenge(&db, ws, w.captain).await;
            let elsewhere = World {
                slug: other,
                ..w.clone()
            };
            let kept = send(&db, &elsewhere, w.member, "other.bin", b"other")
                .await
                .expect("sent");
            let kept = challenge_attachments::Entity::find_by_id(kept.id)
                .one(&db)
                .await
                .expect("readable")
                .expect("recorded");
            let kept = attachment_key(ws, kept.challenge_id, kept.id);
            let upload = begin_upload(&db, ROOMY, ws, w.member, &w.slug, new("late.bin", 4))
                .await
                .expect("it starts");

            if whole_workspace {
                workspace_service::delete_workspace(&db, &store_then, ws)
                    .await
                    .expect("deleted");
            } else {
                challenge_service::delete_challenge(&db, &store_then, ws, w.captain, &w.slug)
                    .await
                    .expect("deleted");
            }
            let late = upload
                .receive(&db, &store(), whole(b"late"), Pace::DEFAULT)
                .await;
            let gone = if whole_workspace {
                "workspace"
            } else {
                "challenge"
            };
            assert_eq!(outcome(&late), gone, "{what}");

            let mut keys = files.map(|id| attachment_key(ws, w.challenge, id)).to_vec();
            keys.push(left);
            for key in &keys {
                assert_eq!(holds(key).await, !up, "{what}");
            }
            assert_eq!(holds(&kept).await, !(up && whole_workspace), "{what}");

            let prefix = if whole_workspace {
                format!("{ws}/")
            } else {
                format!("{ws}/{}/", w.challenge)
            };
            let prefixes: Vec<_> = queued(&db, ws)
                .await
                .into_iter()
                .filter(|row| row.target == "prefix")
                .map(|row| (row.path, row.attempts))
                .collect();
            let expected = if up { vec![] } else { vec![(prefix, 1)] };
            assert_eq!(prefixes, expected, "{what}");
        }
    }
}

/// Neither the name nor the content of a file reaches the logs, the errors or
/// the feed, whatever happens to it: a success, each refusal, a store that
/// fails, a database that does.
#[tokio::test]
async fn neither_name_nor_content_leaks() {
    let (name, content) = ("n4me-0f-the-file", "c0ntent-0f-the-file");
    let logs = Logs::capture();
    let db = connect().await;
    let w = world(&db).await;
    let mut said = String::new();
    let mut note = |error: AttachmentError| {
        said.push_str(&format!("{error} {error:?} {}\n", brief(&error)));
        let mut source = error.source();
        while let Some(inner) = source {
            said.push_str(&format!("{inner} {inner:?}\n"));
            source = inner.source();
        }
    };

    let bytes = content.as_bytes();
    let file = send(&db, &w, w.member, name, bytes)
        .await
        .expect("it is sent");
    download(&db, &w, w.viewer, file.id)
        .await
        .expect("it is read");
    let size = bytes.len() as u64;
    for (actor, name, quotas) in [
        (w.viewer, name.to_owned(), ROOMY),
        (w.member, name.repeat(20), ROOMY),
        (
            w.member,
            name.to_owned(),
            AttachmentQuotas {
                files_per_challenge: 1,
                ..ROOMY
            },
        ),
        (
            w.member,
            name.to_owned(),
            AttachmentQuotas {
                workspace_bytes: 1,
                ..ROOMY
            },
        ),
        (
            w.member,
            name.to_owned(),
            AttachmentQuotas {
                instance_bytes: 1,
                ..ROOMY
            },
        ),
    ] {
        let new = new(&name, size);
        let begun = begin_upload(&db, quotas, w.workspace, actor, &w.slug, new).await;
        note(begun.err().expect("it is refused"));
    }
    let begin = async || -> Upload {
        let new = new(name, size);
        begin_upload(&db, ROOMY, w.workspace, w.member, &w.slug, new)
            .await
            .expect("it begins")
    };
    let (refusing, taking) = (refusing_store(), store());
    for (store, sent, why) in [
        (&refusing, bytes, "the store refuses"),
        (&taking, &bytes[1..], "a byte is missing"),
    ] {
        let upload = begin().await;
        let failed = upload.receive(&db, store, whole(sent), Pace::DEFAULT);
        note(failed.await.err().expect(why));
    }

    // The database refuses the row itself, and quotes it: the id is taken.
    let upload = begin().await;
    let key = queued(&db, w.workspace)
        .await
        .into_iter()
        .find(|row| row.reserved_bytes.is_some())
        .expect("its reservation")
        .path;
    let id: Uuid = key
        .rsplit('/')
        .next()
        .and_then(|id| id.parse().ok())
        .expect("an id");
    db.execute(
        Query::insert()
            .into_table(Alias::new("challenge_attachments"))
            .columns(
                [
                    "id",
                    "workspace_id",
                    "challenge_id",
                    "filename",
                    "content_type",
                    "size_bytes",
                    "sha256",
                ]
                .map(Alias::new),
            )
            .values_panic([
                id.into(),
                w.workspace.into(),
                w.challenge.into(),
                "x".into(),
                "a/b".into(),
                1.into(),
                vec![0u8; 32].into(),
            ]),
    )
    .await
    .expect("the id is taken");
    let failed = upload
        .receive(&db, &store(), whole(bytes), Pace::DEFAULT)
        .await;
    let failed = failed.err().expect("the row is refused");
    assert!(matches!(failed, AttachmentError::Db(_)), "{failed:?}");
    note(failed);

    attachment_service::delete_attachment(&db, &refusing, w.workspace, w.member, &w.slug, file.id)
        .await
        .expect("it deletes");

    let logged = logs.text();
    let fed = format!("{:?}", feed(&db, w.workspace).await);
    assert!(
        logged.contains("instance quota is reached"),
        "control: {logged}"
    );
    assert!(fed.contains(&file.id.to_string()), "control: {fed}");
    for (place, text) in [("errors", &said), ("logs", &logged), ("feed", &fed)] {
        for secret in [name, content] {
            assert!(!text.contains(secret), "in the {place}: {text}");
        }
    }
}

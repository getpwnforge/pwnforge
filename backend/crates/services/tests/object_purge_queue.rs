//! The queue that carries a deletion's objects to the purge: written in the
//! deletion's transaction or not at all, kept with a count and a delay when
//! the store refuses, taken by the retry pass once the store answers, the
//! retry delay doubling up to a day. A commit with no purge after it, as
//! after a crash, loses nothing. An avatar removal queues only the version
//! it cleared, so a later upload survives its retry, and a team deletion
//! takes its workspaces' attachments.
//!
//! Every test works in a throwaway database, so the retry pass sees no row
//! but its own. The objects go to the buckets the backend is configured
//! with, under ids no other test uses.

use chrono::{DateTime, Duration, Utc};
use domain::entities::{object_purge_queue, team_members, teams, users, workspaces};
use migration::MigratorTrait;
use sea_orm::{
    ActiveModelTrait, DatabaseConnection, EntityTrait, PaginatorTrait, Set, TransactionTrait,
    sea_query::Expr,
};
use services::avatar_service;
use services::background::Shutdown;
use services::object_purge_service::{self, ObjectsToPurge, RetryOutcome};
use services::storage_service::{
    AvatarKind, AvatarSize, Bucket, ObjectStore, S3Store, StorageError, attachment_key, avatar_key,
    avatar_prefix, avatar_version_prefix,
};
use services::{team_service, workspace_service};
use uuid::Uuid;

#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/storage.rs"]
mod storage;

use scratch::in_scratch_database;
use storage::storage_config;

/// A real 2x2 RGBA PNG, so the upload goes through the decoder.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72, 0xb6, 0x0d,
    0x24, 0x00, 0x00, 0x00, 0x16, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x60, 0x68, 0xf8,
    0x9f, 0x02, 0xc4, 0x0c, 0x0c, 0x29, 0x40, 0x06, 0x10, 0x03, 0x00, 0x39, 0x80, 0x07, 0x8d, 0xd8,
    0xcd, 0x2b, 0xa8, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn store() -> ObjectStore {
    ObjectStore::S3(S3Store::new(&storage_config()))
}

/// The same buckets behind a credential they do not know: every request is
/// refused, so every purge fails.
fn refusing_store() -> ObjectStore {
    let mut config = storage_config();
    config.access_key_id = "GK000000000000000000000000".to_owned();
    config.secret_access_key = "0".repeat(64);
    ObjectStore::S3(S3Store::new(&config))
}

async fn migrated(db: &DatabaseConnection) {
    migration::Migrator::up(db, None)
        .await
        .expect("migrations must apply");
}

async fn create_user(db: &DatabaseConnection) -> Uuid {
    users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("opq-{}", Uuid::now_v7().simple())),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

async fn create_team(db: &DatabaseConnection, captain: Uuid) -> Uuid {
    let team = teams::ActiveModel {
        id: Set(Uuid::now_v7()),
        slug: Set(format!("opq-{}", Uuid::now_v7().simple())),
        name: Set("Purge".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert");

    team_members::ActiveModel {
        team_id: Set(team.id),
        user_id: Set(captain),
        role: Set("captain".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture membership must insert");

    team.id
}

/// A team workspace when `team_id` is set, otherwise a solo one `owner_id`
/// owns.
async fn create_workspace(
    db: &DatabaseConnection,
    team_id: Option<Uuid>,
    owner_id: Option<Uuid>,
) -> Uuid {
    workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(team_id),
        owner_id: Set(owner_id),
        slug: Set(format!("opq-{}", Uuid::now_v7().simple())),
        name: Set("Purge".to_owned()),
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

async fn solo_workspace(db: &DatabaseConnection) -> Uuid {
    let owner = create_user(db).await;
    create_workspace(db, None, Some(owner)).await
}

/// Uploads an avatar through the service, against the store that answers,
/// and checks it landed.
async fn upload(db: &DatabaseConnection, kind: AvatarKind, id: Uuid) -> Uuid {
    let version = avatar_service::upload(db, &store(), kind, id, TINY_PNG.to_vec())
        .await
        .expect("the avatar upload must succeed");
    assert!(
        stored(kind, id, version).await,
        "control: the avatar is stored"
    );
    version
}

async fn stored(kind: AvatarKind, id: Uuid, version: Uuid) -> bool {
    exists(
        Bucket::Avatars,
        &avatar_key(kind, id, version, AvatarSize::Large),
    )
    .await
}

async fn exists(bucket: Bucket, key: &str) -> bool {
    match store().get(bucket, key, 1024 * 1024).await {
        Ok(_) => true,
        Err(StorageError::NotFound) => false,
        Err(error) => panic!("reading {key} failed: {error}"),
    }
}

async fn queue(db: &DatabaseConnection) -> Vec<object_purge_queue::Model> {
    object_purge_queue::Entity::find()
        .all(db)
        .await
        .expect("the queue must be readable")
}

async fn queued(db: &DatabaseConnection) -> u64 {
    object_purge_queue::Entity::find()
        .count(db)
        .await
        .expect("the queue must be countable")
}

/// Makes every queued row due now, as an hour or a day passing would.
async fn make_due(db: &DatabaseConnection) {
    object_purge_queue::Entity::update_many()
        .col_expr(
            object_purge_queue::Column::NextAttemptAt,
            Expr::value((Utc::now() - Duration::minutes(1)).fixed_offset()),
        )
        .exec(db)
        .await
        .expect("the rows must be made due");
}

async fn retry(db: &DatabaseConnection, store: &ObjectStore) -> RetryOutcome {
    object_purge_service::retry_due(db, store, &Shutdown::never())
        .await
        .expect("the retry pass must run")
}

/// Whether `at` is `hours` from now, give or take a minute either side.
fn hours_from_now(at: DateTime<chrono::FixedOffset>, hours: i64) -> bool {
    let expected = Utc::now() + Duration::hours(hours);
    let at = at.with_timezone(&Utc);
    at > expected - Duration::minutes(1) && at < expected + Duration::minutes(1)
}

/// Queued in a transaction that rolls back: no row. The same in one that
/// commits: a row per target, due at once, never attempted.
#[tokio::test]
async fn a_rolled_back_transaction_queues_nothing() {
    in_scratch_database(|db| async move {
        migrated(&db).await;

        let txn = db.begin().await.expect("a transaction");
        let _never_purged = ObjectsToPurge::workspace(Uuid::now_v7())
            .enqueue(&txn)
            .await
            .expect("the targets must queue");
        txn.rollback().await.expect("the rollback must succeed");
        assert_eq!(
            queued(&db).await,
            0,
            "a rolled back deletion queues nothing"
        );

        let txn = db.begin().await.expect("a transaction");
        let _never_purged = ObjectsToPurge::workspace(Uuid::now_v7())
            .enqueue(&txn)
            .await
            .expect("the targets must queue");
        txn.commit().await.expect("the commit must succeed");

        let rows = queue(&db).await;
        assert_eq!(rows.len(), 2, "control: the avatar and the attachments");
        for row in rows {
            assert_eq!(row.attempts, 0);
            assert_eq!(row.last_error, None);
            assert!(row.next_attempt_at.with_timezone(&Utc) <= Utc::now());
        }

        db.close().await.ok();
    })
    .await;
}

/// The store refuses: the workspace stays deleted, each of its targets stays
/// queued with one attempt, the reason, and an hour to wait. A pass before
/// then leaves them alone. A second refusal waits two hours. Once the store
/// answers, the retry takes the objects and empties the queue.
#[tokio::test]
async fn a_refused_purge_stays_queued_until_a_retry_takes_it() {
    in_scratch_database(|db| async move {
        migrated(&db).await;
        let workspace = solo_workspace(&db).await;
        let version = upload(&db, AvatarKind::Workspace, workspace).await;

        workspace_service::delete_workspace(&db, &refusing_store(), workspace)
            .await
            .expect("the deletion must not depend on the store");

        assert!(
            workspaces::Entity::find_by_id(workspace)
                .one(&db)
                .await
                .expect("the lookup must succeed")
                .is_none(),
            "the workspace stays deleted"
        );
        assert!(stored(AvatarKind::Workspace, workspace, version).await);

        let rows = queue(&db).await;
        assert_eq!(rows.len(), 2, "its avatar and its attachments");
        for row in &rows {
            assert_eq!(row.attempts, 1);
            assert!(
                row.last_error.as_deref().is_some_and(|e| !e.is_empty()),
                "the refusal is kept"
            );
            assert!(
                hours_from_now(row.next_attempt_at, 1),
                "an hour after the first failure, got {}",
                row.next_attempt_at
            );
        }

        assert_eq!(
            retry(&db, &store()).await,
            RetryOutcome::default(),
            "not due yet: nothing is tried"
        );
        assert_eq!(queued(&db).await, 2);

        make_due(&db).await;
        assert_eq!(
            retry(&db, &refusing_store()).await,
            RetryOutcome {
                purged: 0,
                failed: 2
            }
        );
        for row in queue(&db).await {
            assert_eq!(row.attempts, 2);
            assert!(
                hours_from_now(row.next_attempt_at, 2),
                "two hours after the second failure, got {}",
                row.next_attempt_at
            );
        }

        make_due(&db).await;
        assert_eq!(
            retry(&db, &store()).await,
            RetryOutcome {
                purged: 2,
                failed: 0
            }
        );
        assert_eq!(queued(&db).await, 0, "the queue is empty");
        assert!(
            !stored(AvatarKind::Workspace, workspace, version).await,
            "the retry took the avatar"
        );

        db.close().await.ok();
    })
    .await;
}

/// The count on the row drives the delay: the fifth failure waits sixteen
/// hours, and any failure past the sixth a day, however many came before.
#[tokio::test]
async fn the_retry_delay_follows_the_count_up_to_a_day() {
    in_scratch_database(|db| async move {
        migrated(&db).await;
        let txn = db.begin().await.expect("a transaction");
        let _never_purged = ObjectsToPurge::avatar(AvatarKind::User, Uuid::now_v7())
            .enqueue(&txn)
            .await
            .expect("the target must queue");
        txn.commit().await.expect("the commit must succeed");

        for (before, after, hours) in [(4, 5, 16), (5, 6, 24), (40, 41, 24)] {
            object_purge_queue::Entity::update_many()
                .col_expr(object_purge_queue::Column::Attempts, Expr::value(before))
                .exec(&db)
                .await
                .expect("the count must be set");
            make_due(&db).await;

            assert_eq!(
                retry(&db, &refusing_store()).await,
                RetryOutcome {
                    purged: 0,
                    failed: 1
                }
            );
            let row = queue(&db).await.remove(0);
            assert_eq!(row.attempts, after);
            assert!(
                hours_from_now(row.next_attempt_at, hours),
                "failure {after} must wait {hours} h, got {}",
                row.next_attempt_at
            );
        }

        db.close().await.ok();
    })
    .await;
}

/// The deletion commits with its objects queued, and no purge follows, as
/// when the process dies between the two. The objects stay until the retry
/// pass, which takes them from the queue alone.
#[tokio::test]
async fn a_commit_without_a_purge_is_taken_by_the_retry_pass() {
    in_scratch_database(|db| async move {
        migrated(&db).await;
        let workspace = solo_workspace(&db).await;
        let version = upload(&db, AvatarKind::Workspace, workspace).await;

        let txn = db.begin().await.expect("a transaction");
        workspaces::Entity::delete_by_id(workspace)
            .exec(&txn)
            .await
            .expect("the workspace must delete");
        let _crashed_before_the_purge = ObjectsToPurge::workspace(workspace)
            .enqueue(&txn)
            .await
            .expect("the targets must queue");
        txn.commit().await.expect("the commit must succeed");

        assert!(
            stored(AvatarKind::Workspace, workspace, version).await,
            "no purge ran"
        );

        assert_eq!(
            retry(&db, &store()).await,
            RetryOutcome {
                purged: 2,
                failed: 0
            }
        );
        assert!(
            !stored(AvatarKind::Workspace, workspace, version).await,
            "the retry pass took the avatar"
        );
        assert_eq!(queued(&db).await, 0);

        db.close().await.ok();
    })
    .await;
}

/// A removal the store refuses queues the version it cleared, and only that
/// one. An avatar uploaded before the retry comes is not under that prefix,
/// so the retry takes the cleared version and spares the new one.
#[tokio::test]
async fn removing_an_avatar_queues_its_version_and_spares_a_later_upload() {
    in_scratch_database(|db| async move {
        migrated(&db).await;
        let workspace = solo_workspace(&db).await;
        let cleared = upload(&db, AvatarKind::Workspace, workspace).await;

        avatar_service::remove(&db, &refusing_store(), AvatarKind::Workspace, workspace)
            .await
            .expect("the removal must not depend on the store");

        let rows = queue(&db).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].path,
            avatar_version_prefix(AvatarKind::Workspace, workspace, cleared),
            "the cleared version, not the entity's prefix"
        );

        let uploaded = upload(&db, AvatarKind::Workspace, workspace).await;
        assert_eq!(queued(&db).await, 1, "nothing replaced, nothing queued");

        make_due(&db).await;
        assert_eq!(
            retry(&db, &store()).await,
            RetryOutcome {
                purged: 1,
                failed: 0
            }
        );
        assert!(
            !stored(AvatarKind::Workspace, workspace, cleared).await,
            "the cleared version is gone"
        );
        assert!(
            stored(AvatarKind::Workspace, workspace, uploaded).await,
            "the avatar uploaded since survives the retry"
        );

        store()
            .delete_prefix(
                Bucket::Avatars,
                &avatar_prefix(AvatarKind::Workspace, workspace),
            )
            .await
            .expect("the surviving avatar must be cleaned up");
        db.close().await.ok();
    })
    .await;
}

/// A new upload queues the version it replaced and purges it at once: the
/// replaced version goes, the new one stays, the queue ends empty.
#[tokio::test]
async fn an_upload_purges_the_version_it_replaces() {
    in_scratch_database(|db| async move {
        migrated(&db).await;
        let workspace = solo_workspace(&db).await;
        let replaced = upload(&db, AvatarKind::Workspace, workspace).await;
        let current = upload(&db, AvatarKind::Workspace, workspace).await;

        assert!(!stored(AvatarKind::Workspace, workspace, replaced).await);
        assert!(stored(AvatarKind::Workspace, workspace, current).await);
        assert_eq!(queued(&db).await, 0, "the purge emptied the queue");

        store()
            .delete_prefix(
                Bucket::Avatars,
                &avatar_prefix(AvatarKind::Workspace, workspace),
            )
            .await
            .expect("the current avatar must be cleaned up");
        db.close().await.ok();
    })
    .await;
}

/// Deleting a team takes the attachments of its workspaces from the real
/// attachments bucket, and nothing under another workspace's id.
#[tokio::test]
async fn deleting_a_team_takes_its_workspaces_attachments() {
    in_scratch_database(|db| async move {
        migrated(&db).await;
        let captain = create_user(&db).await;
        let team = create_team(&db, captain).await;
        let workspace = create_workspace(&db, Some(team), None).await;
        let other = Uuid::now_v7();

        let taken = attachment_key(workspace, Uuid::now_v7(), Uuid::now_v7());
        let kept = attachment_key(other, Uuid::now_v7(), Uuid::now_v7());
        for key in [&taken, &kept] {
            store()
                .put(
                    Bucket::Attachments,
                    key,
                    b"flag{not-a-real-one}".to_vec(),
                    "application/octet-stream",
                )
                .await
                .expect("the fixture attachment must store");
        }

        team_service::delete_team(&db, &store(), team)
            .await
            .expect("the team deletion must succeed");

        assert!(
            !exists(Bucket::Attachments, &taken).await,
            "its workspace's attachment is gone"
        );
        assert!(
            exists(Bucket::Attachments, &kept).await,
            "another workspace's attachment stays"
        );
        assert_eq!(queued(&db).await, 0);

        store()
            .delete(Bucket::Attachments, &kept)
            .await
            .expect("the kept attachment must be cleaned up");
        db.close().await.ok();
    })
    .await;
}

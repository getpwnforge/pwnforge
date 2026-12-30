//! `orphan_service`: what is called an orphan or a loss, what is not, and what
//! a deletion refuses to touch.
//!
//! The dates come from a store of the tests' own, `common/fake_s3.rs`; one test
//! runs on the real one of `test_env`, under a prefix nobody else writes to.
//! Every test has its own database: the whole table is compared.

use chrono::{Duration, Utc};
use domain::entities::{
    categories, challenge_attachments, challenges, instance_audit_logs, object_purge_queue,
};
use migration::MigratorTrait;
use sea_orm::sea_query::Table;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, EntityTrait, Set, TransactionTrait,
};
use serde_json::{Value, json};
use services::audit_service::AuditContext;
use services::object_purge_service::{ObjectsToPurge, UploadReservation};
use services::orphan_service::{self, Attachment, Deleted, OrphanError, Survey, survey};
use services::storage_service::{Bucket, ObjectStore, S3Store, attachment_key};
use uuid::Uuid;

#[path = "common/fake_s3.rs"]
mod fake_s3;
#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/storage.rs"]
mod storage;

use fake_s3::FakeS3;
use fixtures::{insert_user, insert_workspace};
use scratch::in_scratch_database;
use storage::storage_config;

/// As the command does, with nobody named.
async fn delete(
    db: &DatabaseConnection,
    store: &ObjectStore,
    found: &Survey,
) -> (Deleted, Result<(), OrphanError>) {
    let nobody = AuditContext {
        actor_id: None,
        ip_address: None,
        user_agent: None,
    };
    orphan_service::delete(db, store, found, &nobody).await
}

/// What the audit log holds, action and content.
async fn audited(db: &DatabaseConnection) -> Vec<(String, Value)> {
    let entries = instance_audit_logs::Entity::find().all(db).await;
    let entries = entries.expect("the audit log reads").into_iter();
    entries.map(|entry| (entry.action, entry.meta)).collect()
}

fn old() -> Duration {
    Duration::hours(25)
}

fn client(endpoint: &str) -> ObjectStore {
    let mut config = storage_config();
    config.endpoint = Some(endpoint.to_owned());
    ObjectStore::S3(S3Store::new(&config))
}

struct World {
    db: DatabaseConnection,
    workspace: Uuid,
    challenge: Uuid,
}

async fn world(db: DatabaseConnection) -> World {
    migration::Migrator::up(&db, None)
        .await
        .expect("migrations must apply");
    categories::ActiveModel {
        slug: Set("pwn".to_owned()),
        color: Set("rose".to_owned()),
        display_order: Set(20),
    }
    .insert(&db)
    .await
    .expect("the category must insert");
    let owner = insert_user(&db).await;
    let workspace = insert_workspace(&db, owner).await;
    let challenge = insert_challenge(&db, workspace).await;
    World {
        db,
        workspace,
        challenge,
    }
}

async fn insert_challenge(db: &DatabaseConnection, workspace: Uuid) -> Uuid {
    challenges::ActiveModel {
        workspace_id: Set(workspace),
        slug: Set(format!("c{}", Uuid::now_v7().simple())),
        name: Set("Files".to_owned()),
        category: Set("pwn".to_owned()),
        points: Set(0),
        status: Set("todo".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the challenge must insert")
    .id
}

impl World {
    fn file(&self, id: Uuid) -> Attachment {
        Attachment {
            workspace_id: self.workspace,
            challenge_id: self.challenge,
            id,
            bytes: 7,
        }
    }

    fn row(&self, challenge: Uuid, age: Duration) -> challenge_attachments::ActiveModel {
        challenge_attachments::ActiveModel {
            id: Set(Uuid::now_v7()),
            workspace_id: Set(self.workspace),
            challenge_id: Set(challenge),
            uploader_id: Set(None),
            filename: Set("chall.zip".to_owned()),
            content_type: Set("application/zip".to_owned()),
            size_bytes: Set(7),
            sha256: Set(vec![0; 32]),
            created_at: Set((Utc::now() - age).into()),
        }
    }

    /// A row of that age, without its object.
    async fn record(&self, age: Duration) -> Attachment {
        let row = self.row(self.challenge, age).insert(&self.db).await;
        self.file(row.expect("the row must insert").id)
    }
}

/// One of each: a file with its object, an orphan, an object too recent to
/// tell, one in the queue on its own, by its challenge and by its workspace, a
/// row too recent, one the listing left out, one whose object is gone, and two
/// keys that are not ours. Only the orphan is deleted.
#[tokio::test]
async fn each_kind_is_told_apart_and_only_orphans_go() {
    in_scratch_database(|db| async move {
        let w = world(db).await;
        let s3 = FakeS3::start(2);
        let store = client(&s3.endpoint);

        let whole = w.record(old()).await;
        s3.put(&whole.key(), 7, old());
        let orphan = w.file(Uuid::now_v7());
        s3.put(&orphan.key(), 7, old());
        s3.put(&w.file(Uuid::now_v7()).key(), 7, Duration::hours(23));

        // An upload under way for longer than anything should last.
        let uploading = w.file(Uuid::now_v7());
        let txn = w.db.begin().await.expect("a transaction");
        let _reservation =
            UploadReservation::open(&txn, w.workspace, w.challenge, uploading.id, 7).await;
        txn.commit().await.expect("queued");
        s3.put(&uploading.key(), 7, old());
        let (gone_challenge, gone_workspace) = (Uuid::now_v7(), Uuid::now_v7());
        for objects in [
            ObjectsToPurge::challenge(w.workspace, gone_challenge),
            ObjectsToPurge::workspace(gone_workspace),
        ] {
            let _purge = objects.enqueue(&w.db).await.expect("queued");
        }
        for (workspace, challenge) in [
            (w.workspace, gone_challenge),
            (gone_workspace, Uuid::now_v7()),
        ] {
            s3.put(
                &attachment_key(workspace, challenge, Uuid::now_v7()),
                7,
                old(),
            );
        }

        w.record(Duration::hours(23)).await;
        let late = w.record(old()).await;
        s3.put(&late.key(), 7, old());
        s3.change(|state| state.unlisted.push(late.key()));
        let lost = w.record(old()).await;

        let shouted = w.file(Uuid::now_v7()).key().to_uppercase();
        let unknown = [shouted.as_str(), "backup/2026.tar"];
        for key in unknown {
            s3.put(key, 7, old());
        }

        let found = survey(&w.db, &store, Utc::now()).await.expect("compared");
        let expected = Survey {
            objects: 8,
            object_bytes: 56,
            matched: 1,
            orphans: vec![orphan],
            recent: 1,
            queued: 3,
            unknown: found.unknown.clone(),
            lost: vec![lost],
        };
        assert_eq!(found, expected);
        let mut listed = found.unknown.clone();
        listed.sort();
        let mut unknown = unknown.map(str::to_owned);
        unknown.sort();
        assert_eq!(listed, unknown);

        let before = s3.keys();
        let (done, ended) = delete(&w.db, &store, &found).await;
        ended.expect("deleted");
        assert_eq!(
            done,
            Deleted {
                deleted: 1,
                bytes: 7,
                kept: 0
            }
        );
        let left: Vec<String> = before
            .into_iter()
            .filter(|key| *key != orphan.key())
            .collect();
        assert_eq!(s3.keys(), left);
        let rows = challenge_attachments::Entity::find().all(&w.db).await;
        assert_eq!(rows.expect("readable").len(), 4, "no row is ever deleted");
        let queue = object_purge_queue::Entity::find().all(&w.db).await;
        assert_eq!(queue.expect("readable").len(), 4, "nor is the queue");
    })
    .await;
}

/// An orphan that has a row by the time it would go stays, wherever that row
/// says it is.
#[tokio::test]
async fn an_orphan_is_looked_up_again_before_it_goes() {
    in_scratch_database(|db| async move {
        let w = world(db).await;
        let s3 = FakeS3::start(1000);
        let store = client(&s3.endpoint);
        let whole = w.record(old()).await;
        let (first, second) = (w.file(Uuid::now_v7()), w.file(Uuid::now_v7()));
        for file in [&whole, &first, &second] {
            s3.put(&file.key(), 7, old());
        }
        let found = survey(&w.db, &store, Utc::now()).await.expect("compared");
        assert_eq!(found.orphans, [first, second]);

        let elsewhere = insert_challenge(&w.db, w.workspace).await;
        let mut row = w.row(elsewhere, old());
        row.id = Set(first.id);
        row.insert(&w.db).await.expect("the row must insert");
        let (done, ended) = delete(&w.db, &store, &found).await;
        ended.expect("deleted");
        assert_eq!(
            done,
            Deleted {
                deleted: 1,
                bytes: 7,
                kept: 1
            }
        );
        assert_eq!(s3.keys().len(), 2);
        assert!(s3.keys().contains(&first.key()));
    })
    .await;
}

/// The audit log holds what went, not what was found: with a store that refuses
/// one object halfway, the ones before it. Nothing went, nothing is written. An
/// entry that cannot be written is the error, even beside one of the store.
#[tokio::test]
async fn the_audit_log_says_what_really_went() {
    in_scratch_database(|db| async move {
        let w = world(db).await;
        let s3 = FakeS3::start(1000);
        let store = client(&s3.endpoint);
        s3.put(&w.record(old()).await.key(), 7, old());
        for bytes in [10, 200, 3000] {
            s3.put(&w.file(Uuid::now_v7()).key(), bytes, old());
        }
        let found = survey(&w.db, &store, Utc::now()).await.expect("compared");
        let [first, second, third] = found.orphans[..] else {
            panic!("three orphans: {found:?}");
        };
        assert_eq!(audited(&w.db).await, [], "looking changes nothing");

        s3.change(|state| state.kept = vec![first.key()]);
        let (done, ended) = delete(&w.db, &store, &found).await;
        assert!(matches!(ended, Err(OrphanError::Storage(_))));
        assert_eq!(done, Deleted::default());
        assert_eq!(audited(&w.db).await, [], "nothing went");

        s3.change(|state| state.kept = vec![third.key()]);
        let (done, ended) = delete(&w.db, &store, &found).await;
        assert!(matches!(ended, Err(OrphanError::Storage(_))));
        assert_eq!((done.deleted, done.bytes), (2, first.bytes + second.bytes));
        let halfway = (
            "storage.orphans_deleted".to_owned(),
            json!({ "objects": 2, "bytes": 210, "bucket_objects": 4, "percent": 50.0 }),
        );
        assert_eq!(audited(&w.db).await, [halfway]);

        let last = w.file(Uuid::now_v7()).key();
        s3.put(&last, 7, old());
        s3.change(|state| state.kept = vec![last]);
        let found = survey(&w.db, &store, Utc::now()).await.expect("compared");
        let log = Table::drop().table(instance_audit_logs::Entity).to_owned();
        w.db.execute(&log).await.expect("the log goes away");
        let (done, ended) = delete(&w.db, &store, &found).await;
        assert!(matches!(ended, Err(OrphanError::Unrecorded(_))));
        assert_eq!((done.deleted, s3.keys().len()), (1, 2));
    })
    .await;
}

/// A file deleted while the bucket is compared was not lost: its row is looked
/// up again once its object is known to be gone.
#[tokio::test]
async fn a_file_deleted_meanwhile_is_not_lost() {
    in_scratch_database(|db| async move {
        let w = world(db).await;
        let s3 = FakeS3::start(1000);
        let store = client(&s3.endpoint);
        let gone = w.record(old()).await;
        let (db, runtime) = (w.db.clone(), tokio::runtime::Handle::current());
        s3.change(|state| {
            state.on_head = Some(Box::new(move || {
                runtime
                    .block_on(challenge_attachments::Entity::delete_by_id(gone.id).exec(&db))
                    .expect("the row must go");
            }));
        });
        let found = survey(&w.db, &store, Utc::now()).await.expect("compared");
        assert_eq!(found, Survey::default());
    })
    .await;
}

/// A bucket none of whose objects has a row is another instance's: nothing in
/// it is deleted. Nor is anything found in a listing that is not in order.
#[tokio::test]
async fn the_wrong_bucket_is_left_alone() {
    in_scratch_database(|db| async move {
        let w = world(db).await;
        let s3 = FakeS3::start(1);
        let store = client(&s3.endpoint);
        w.record(old()).await;
        for _ in 0..3 {
            s3.put(&w.file(Uuid::now_v7()).key(), 7, old());
        }
        let found = survey(&w.db, &store, Utc::now()).await.expect("compared");
        assert_eq!((found.orphans.len(), found.lost.len()), (3, 1));
        let (done, ended) = delete(&w.db, &store, &found).await;
        assert!(matches!(ended, Err(OrphanError::NothingMatches)));
        assert_eq!((done.deleted, s3.keys().len()), (0, 3));
        assert_eq!(audited(&w.db).await, []);

        s3.change(|state| state.backwards = true);
        let refused = survey(&w.db, &store, Utc::now()).await;
        assert!(matches!(refused, Err(OrphanError::Unordered)));
    })
    .await;
}

/// More rows and more objects than a page of either holds, over several
/// challenges: every pair meets, and what is missing on one side is found.
#[tokio::test]
async fn pages_end_where_they_end() {
    in_scratch_database(|db| async move {
        let w = world(db).await;
        let s3 = FakeS3::start(300);
        let store = client(&s3.endpoint);
        let mut rows = Vec::new();
        for _ in 0..5 {
            let challenge = insert_challenge(&w.db, w.workspace).await;
            for _ in 0..430 {
                rows.push(w.row(challenge, old()));
            }
        }
        for row in &rows {
            let (challenge, id) = (*row.challenge_id.as_ref(), *row.id.as_ref());
            s3.put(&attachment_key(w.workspace, challenge, id), 7, old());
        }
        for chunk in rows.chunks(1000) {
            challenge_attachments::Entity::insert_many(chunk.to_vec())
                .exec_without_returning(&w.db)
                .await
                .expect("the rows must insert");
        }
        let mut orphans: Vec<Attachment> = Vec::new();
        for _ in 0..700 {
            orphans.push(w.file(Uuid::now_v7()));
        }
        for orphan in &orphans {
            s3.put(&orphan.key(), 7, old());
        }
        orphans.sort_by_key(Attachment::key);
        let lost = &rows[1500];
        let (challenge, id) = (*lost.challenge_id.as_ref(), *lost.id.as_ref());
        s3.remove(&attachment_key(w.workspace, challenge, id));

        let found = survey(&w.db, &store, Utc::now()).await.expect("compared");
        assert_eq!((found.objects, found.matched), (2849, 2149));
        assert!(found.orphans == orphans);
        assert_eq!(found.lost.len(), 1);
        assert_eq!(found.lost[0].id, id);
        assert!(found.is_suspicious());
    })
    .await;
}

/// The real store lists, answers for and deletes as the code expects, under
/// the prefix of the instance and nowhere else.
#[tokio::test]
async fn the_real_store_is_read_the_same_way() {
    in_scratch_database(|db| async move {
        let w = world(db).await;
        let mut config = storage_config();
        config.key_prefix = Some(format!("orphans-{}", Uuid::now_v7().simple()));
        let store = ObjectStore::S3(S3Store::new(&config));
        let (whole, lost) = (w.record(old()).await, w.record(old()).await);
        let orphan = w.file(Uuid::now_v7());
        for file in [&whole, &orphan] {
            store
                .put(Bucket::Attachments, &file.key(), b"content".to_vec(), "x/y")
                .await
                .expect("stored");
        }

        let today = survey(&w.db, &store, Utc::now()).await.expect("compared");
        assert_eq!((today.objects, today.recent), (2, 1), "{today:?}");
        let tomorrow = Utc::now() + old();
        let found = survey(&w.db, &store, tomorrow).await.expect("compared");
        assert_eq!(
            (found.objects, found.object_bytes, found.matched),
            (2, 14, 1)
        );
        assert_eq!(
            (found.orphans.clone(), found.lost.clone()),
            (vec![orphan], vec![lost])
        );

        let (done, ended) = delete(&w.db, &store, &found).await;
        ended.expect("deleted");
        assert_eq!(done.deleted, 1);
        for (file, there) in [(&whole, true), (&orphan, false)] {
            let exists = store.exists(Bucket::Attachments, &file.key()).await;
            assert_eq!(exists.expect("answered"), there);
        }
        store
            .delete(Bucket::Attachments, &whole.key())
            .await
            .expect("cleaned up");
    })
    .await;
}

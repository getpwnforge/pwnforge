//! `pwnforge-admin storage orphans`: what an operator reads, and what it takes
//! to delete. Runs the built binary, with no terminal, as a script would; the
//! answers typed on one are unit tests of the command.

use chrono::{Duration, Utc};
use domain::entities::{categories, challenge_attachments, challenges, instance_audit_logs};
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use serde_json::json;
use services::storage_service::attachment_key;
use uuid::Uuid;

#[path = "common/cli.rs"]
mod cli;
#[path = "../../services/tests/common/fake_s3.rs"]
mod fake_s3;
#[path = "../../services/tests/common/fixtures.rs"]
mod fixtures;
#[path = "../../services/tests/common/scratch.rs"]
mod scratch;

use cli::Cli;
use fake_s3::FakeS3;
use fixtures::{insert_user, insert_workspace};
use scratch::in_scratch_database;

/// A challenge with `files` attachments, all in the store: the prefix of their
/// keys.
async fn challenge(db: &DatabaseConnection, s3: &FakeS3, files: usize) -> (Uuid, Uuid) {
    categories::ActiveModel {
        slug: Set("pwn".to_owned()),
        color: Set("rose".to_owned()),
        display_order: Set(20),
    }
    .insert(db)
    .await
    .expect("the category must insert");
    let workspace = insert_workspace(db, insert_user(db).await).await;
    let challenge = challenges::ActiveModel {
        workspace_id: Set(workspace),
        slug: Set("files".to_owned()),
        name: Set("Files".to_owned()),
        category: Set("pwn".to_owned()),
        points: Set(0),
        status: Set("todo".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the challenge must insert")
    .id;
    for _ in 0..files {
        let file = challenge_attachments::ActiveModel {
            workspace_id: Set(workspace),
            challenge_id: Set(challenge),
            filename: Set("s3cret-name.zip".to_owned()),
            content_type: Set("application/zip".to_owned()),
            size_bytes: Set(1024),
            sha256: Set(vec![0; 32]),
            created_at: Set((Utc::now() - Duration::hours(25)).into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the file must insert");
        s3.put(
            &attachment_key(workspace, challenge, file.id),
            1024,
            Duration::hours(25),
        );
    }
    (workspace, challenge)
}

async fn audited(db: &DatabaseConnection) -> Vec<instance_audit_logs::Model> {
    let entries = instance_audit_logs::Entity::find().all(db).await;
    entries.expect("the audit log reads")
}

/// A tenth of the bucket: shown and kept without `--delete`, kept without an
/// answer, deleted with `--yes`. One object more, and `--yes` does not do. No
/// name of a file is printed, and nothing a stranger called an object reaches
/// the terminal as it is. The deletion alone leaves an entry in the audit log,
/// in numbers, with who asked for it.
#[tokio::test(flavor = "multi_thread")]
async fn orphans_are_shown_then_deleted_once_confirmed() {
    in_scratch_database(|db| async move {
        let s3 = FakeS3::start(1000);
        let mut cli = Cli::on(&db).await;
        cli.store.clone_from(&s3.endpoint);
        let (workspace, challenge) = challenge(&db, &s3, 18).await;
        let orphan = || attachment_key(workspace, challenge, Uuid::now_v7());
        let (first, second) = (orphan(), orphan());
        for key in [&first, &second] {
            s3.put(key, 1024, Duration::hours(25));
        }

        let shown = cli.run(&["storage", "orphans"]);
        assert!(shown.done, "{}", shown.said);
        for text in [
            "20 object(s) in the bucket, 20.0 KiB. 18 have their attachment.",
            "Objects no attachment names: 2, 2.0 KiB",
            first.rsplit('/').next().expect("an id"),
            "Attachments whose object is gone: 0",
        ] {
            assert!(shown.said.contains(text), "[{text}] in {}", shown.said);
        }
        let unconfirmed = cli.run(&["storage", "orphans", "--delete"]);
        assert!(!unconfirmed.done, "{}", unconfirmed.said);
        assert!(unconfirmed.said.contains("2 object(s), 2.0 KiB, 10.0% of"));
        assert!(unconfirmed.said.contains("storage orphans --delete --yes"));
        assert!(!cli.run(&["storage", "orphans", "--yes"]).done, "alone");
        assert_eq!(s3.keys().len(), 20, "nothing goes without a yes");

        let third = orphan();
        s3.put(&third, 1024, Duration::hours(25));
        for args in [
            &["storage", "orphans", "--delete", "--yes"][..],
            &["storage", "orphans", "--delete"],
        ] {
            let refused = cli.run(args);
            assert!(!refused.done, "{}", refused.said);
            for text in [
                "3 object(s), 3.0 KiB, 14.3% of",
                "restored from an old backup",
            ] {
                assert!(refused.said.contains(text), "[{text}] in {}", refused.said);
            }
            assert_eq!(s3.keys().len(), 21);
        }
        s3.remove(&third);
        assert_eq!(audited(&db).await, [], "nothing went, nothing is written");

        let admin = insert_user(&db).await;
        let named = format!("id:{admin}");
        let confirmed = cli.run(&["--actor", &named, "storage", "orphans", "--delete", "--yes"]);
        assert!(confirmed.done, "{}", confirmed.said);
        assert!(confirmed.said.contains("2 object(s) deleted."));
        assert_eq!(s3.keys().len(), 18);
        assert!(!s3.keys().contains(&first));
        let [entry] = &audited(&db).await[..] else {
            panic!("one deletion, one entry");
        };
        assert_eq!(entry.action, "storage.orphans_deleted");
        assert_eq!(entry.actor_id, Some(admin));
        assert_eq!(
            entry.meta,
            json!({ "objects": 2, "bytes": 2048, "bucket_objects": 20, "percent": 10.0 })
        );

        s3.put("a\u{9b}2Jb", 1, Duration::hours(25));
        let stranger = cli.run(&["storage", "orphans"]);
        assert!(stranger.said.contains("PwnForge did not write: 1"));
        assert!(!stranger.said.contains('\u{9b}'), "{:?}", stranger.said);
        assert_eq!(audited(&db).await.len(), 1, "looking writes nothing");
        for outcome in [shown, unconfirmed, confirmed, stranger] {
            assert!(!outcome.said.contains("s3cret"), "{}", outcome.said);
        }
        db.close().await.ok();
    })
    .await;
}

/// A bucket no object of which is known is not this instance's.
#[tokio::test(flavor = "multi_thread")]
async fn another_instance_s_bucket_is_refused() {
    in_scratch_database(|db| async move {
        let s3 = FakeS3::start(1000);
        let mut cli = Cli::on(&db).await;
        cli.store.clone_from(&s3.endpoint);
        for _ in 0..3 {
            let key = attachment_key(Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
            s3.put(&key, 1, Duration::hours(25));
        }
        let refused = cli.run(&["storage", "orphans", "--delete", "--yes"]);
        assert!(!refused.done, "{}", refused.said);
        assert!(refused.said.contains("wrong bucket"), "{}", refused.said);
        assert_eq!(s3.keys().len(), 3);
        assert_eq!(audited(&db).await, []);
        db.close().await.ok();
    })
    .await;
}

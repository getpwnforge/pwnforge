//! Changing the flag key against Postgres: every flag passes from the former
//! key to the new one, whatever is done to it meanwhile, and none is unreadable
//! or lost at any moment; then the erasure of the flags whose key is lost.
//!
//! In throwaway databases: a pass goes through every flag of the instance. The
//! services come from `test_env`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use domain::entities::{activity_log, challenges, instance_audit_logs, workspaces};
use domain::flag::{Flag, FlagInput};
use migration::MigratorTrait;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    Statement, TransactionTrait,
};
use serde_json::json;
use services::audit_service::AuditContext;
use services::background::Shutdown;
use services::challenge_service as challenge;
use services::flag_cipher::{FlagKeys, KeyId};
use services::flag_service::{self, ForgetError, KeyCheckError, Resealed};
use services::storage_service::{ObjectStore, S3Store};
use uuid::Uuid;

#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/flags.rs"]
mod flags;
#[path = "common/lock_waits.rs"]
mod lock_waits;
#[path = "common/logs.rs"]
mod logs;
#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/storage.rs"]
mod storage;

use fixtures::{insert_user, insert_workspace};
use flags::{FIRST, SECOND, insert_flag, keys};
use lock_waits::{backend_pid, reaches_lock, single_connection};
use logs::Logs;
use scratch::{base_url, in_scratch_database};

/// The first key alone, both during the change, then the second alone.
fn before() -> FlagKeys {
    keys(FIRST, None)
}
fn during() -> FlagKeys {
    keys(SECOND, Some(FIRST))
}
fn after() -> FlagKeys {
    keys(SECOND, None)
}

/// The same two keys the other way round, for a change taken back.
fn back() -> FlagKeys {
    keys(FIRST, Some(SECOND))
}

fn typed(text: &str) -> Option<FlagInput> {
    Some(FlagInput::new(text.to_owned()))
}

/// The schema, and a solo workspace with its owner, who may do everything.
async fn workspace(db: &DatabaseConnection) -> (Uuid, Uuid) {
    migration::Migrator::up(db, None)
        .await
        .expect("migrations must apply");
    let owner = insert_user(db).await;
    (insert_workspace(db, owner).await, owner)
}

async fn row(db: &DatabaseConnection, challenge: Uuid) -> challenges::Model {
    challenges::Entity::find_by_id(challenge)
        .one(db)
        .await
        .expect("the challenge reads")
        .expect("the challenge exists")
}

async fn all_rows(db: &DatabaseConnection) -> Vec<challenges::Model> {
    challenges::Entity::find()
        .order_by_asc(challenges::Column::Id)
        .all(db)
        .await
        .expect("the challenges read")
}

async fn store_blob(db: &DatabaseConnection, challenge: Uuid, blob: Vec<u8>) {
    challenges::ActiveModel {
        id: Unchanged(challenge),
        flag_encrypted: Set(Some(blob)),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the flag stores");
}

/// Changes one bit of a stored flag, which no longer opens.
async fn damage(db: &DatabaseConnection, challenge: Uuid) {
    let mut blob = row(db, challenge).await.flag_encrypted.expect("a flag");
    blob[20] ^= 1;
    store_blob(db, challenge, blob).await;
}

/// How many flags each key encrypts.
async fn in_use(db: &DatabaseConnection) -> HashMap<String, u64> {
    flag_service::keys_in_use(db)
        .await
        .expect("reads")
        .into_iter()
        .map(|used| (used.id.to_string(), used.flags))
        .collect()
}

async fn reseal(db: &DatabaseConnection) -> Resealed {
    flag_service::reseal(db, &during(), &Shutdown::never())
        .await
        .expect("the pass runs")
        .expect("a former key is configured")
}

/// Everything passes to the new key, past one page, and reads the same with
/// it alone. Nothing else of the challenges moves, and the feed stays silent.
#[tokio::test]
async fn every_flag_passes_to_the_new_key() {
    in_scratch_database(|db| async move {
        let (ws, owner) = workspace(&db).await;
        for n in 0..103 {
            insert_flag(&db, &before(), ws, &format!("CTF{{{n}}}")).await;
        }
        let was = all_rows(&db).await;
        assert_eq!(
            flag_service::reseal(&db, &before(), &Shutdown::never())
                .await
                .expect("runs"),
            None,
            "without a former key there is nothing to do"
        );
        assert_eq!(all_rows(&db).await, was);

        let feed = activity_log::Entity::find()
            .count(&db)
            .await
            .expect("reads");
        let all = Resealed {
            resealed: 103,
            unreadable: 0,
            remaining: 0,
        };
        assert_eq!(reseal(&db).await, all);
        assert_eq!(in_use(&db).await, [("18".to_owned(), 103)].into());

        let now = all_rows(&db).await;
        for (n, (was, now)) in was.iter().zip(&now).enumerate() {
            assert_ne!(was.flag_encrypted, now.flag_encrypted);
            let same = challenges::Model {
                flag_encrypted: was.flag_encrypted.clone(),
                ..now.clone()
            };
            assert_eq!(&same, was, "updated_at included, nothing else moves");
            let read = flag_service::reveal(&db, &after(), ws, owner, &now.slug, None)
                .await
                .expect("the new key alone opens it");
            assert_eq!(read.expose(), format!("CTF{{{n}}}"));
        }
        assert_eq!(
            activity_log::Entity::find()
                .count(&db)
                .await
                .expect("reads"),
            feed
        );
        flag_service::check_keys(&db, &after())
            .await
            .expect("the former key can go");

        assert_eq!(reseal(&db).await, Resealed::default(), "a second pass");
        assert_eq!(all_rows(&db).await, now, "writes nothing");
    })
    .await;
}

/// The instance starts with both keys, and not without the former one while a
/// flag needs it. The refusal gives the command that erases what is lost.
#[tokio::test]
async fn the_former_key_is_needed_until_the_last_flag() {
    in_scratch_database(|db| async move {
        let (ws, _) = workspace(&db).await;
        let old = insert_flag(&db, &before(), ws, "CTF{old}").await;
        insert_flag(&db, &during(), ws, "CTF{new}").await;
        assert_eq!(
            in_use(&db).await,
            [("b8".to_owned(), 1), ("18".to_owned(), 1)].into(),
            "a flag is written with the current key"
        );

        flag_service::check_keys(&db, &during())
            .await
            .expect("both keys open");
        let refused = flag_service::check_keys(&db, &after())
            .await
            .expect_err("removed too early");
        assert!(matches!(refused, KeyCheckError::NotConfigured { .. }));
        assert_eq!(
            refused.to_string(),
            "1 flag(s) in this database are encrypted with the key b8, and PWNFORGE_FLAG_KEY is \
             the key 18. After restoring a backup, set PWNFORGE_FLAG_KEY to the key in use when \
             it was taken. When changing keys, put the former one in PWNFORGE_FLAG_KEY_PREVIOUS. \
             If that key is lost, so are these flags; to erase them for good and start: docker \
             compose run --rm --entrypoint pwnforge-admin backend flags forget b8. See \"The flag \
             key\" in README.md."
        );

        // Nothing was lost by trying: put back, the key opens it again.
        flag_service::check_keys(&db, &during())
            .await
            .expect("both keys open");
        assert_eq!(reseal(&db).await.resealed, 1);
        assert!(row(&db, old).await.flag_encrypted.is_some());
    })
    .await;
}

/// A damaged flag is left as it is and logged by its challenge, at every pass,
/// without holding the others back. Once the former key is gone, only its
/// erasure lets the instance start.
#[tokio::test]
async fn a_damaged_flag_is_left_and_said() {
    in_scratch_database(|db| async move {
        let (ws, owner) = workspace(&db).await;
        let damaged = insert_flag(&db, &before(), ws, "CTF{canary_1}").await;
        damage(&db, damaged).await;
        let sound = insert_flag(&db, &before(), ws, "CTF{canary_2}").await;
        let was = row(&db, damaged).await;

        for resealed in [1, 0] {
            let logs = Logs::capture();
            assert_eq!(
                reseal(&db).await,
                Resealed {
                    resealed,
                    unreadable: 1,
                    remaining: 1
                }
            );
            let written = logs.text();
            assert!(
                written.contains(&format!("challenge={damaged}")),
                "{written}"
            );
            assert!(!written.contains(&sound.to_string()), "{written}");
            assert!(!written.contains("canary"), "{written}");
        }
        assert_eq!(row(&db, damaged).await, was);
        let slug = row(&db, sound).await.slug;
        let read = flag_service::reveal(&db, &after(), ws, owner, &slug, None).await;
        assert_eq!(read.expect("reads").expose(), "CTF{canary_2}");

        flag_service::check_keys(&db, &after())
            .await
            .expect_err("the damaged one still needs the former key");
        forget(&db, &after(), "b8").await.expect("erased");
        flag_service::check_keys(&db, &after())
            .await
            .expect("nothing needs the former key");
    })
    .await;
}

// ---- Races ----------------------------------------------------------------

/// The advisory lock the sessions paused by `close_gate` wait on.
const GATE: i64 = 0x666c_6167;

/// Stops every session set to `test.gated = 'yes'` as it writes a challenge,
/// that row locked and nothing written yet, until the transaction returned
/// ends.
async fn close_gate(db: &DatabaseConnection) -> DatabaseTransaction {
    for sql in [
        "CREATE OR REPLACE FUNCTION stop_at_gate() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF current_setting('test.gated', true) = 'yes' THEN \
         PERFORM pg_advisory_xact_lock_shared(TG_ARGV[0]::bigint); END IF; \
         RETURN COALESCE(NEW, OLD); END $$"
            .to_owned(),
        format!(
            "CREATE OR REPLACE TRIGGER stop_at_gate BEFORE UPDATE OR DELETE ON challenges \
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

/// A connection of its own to the scratch database behind `db`.
async fn session(db: &DatabaseConnection, gated: bool) -> (DatabaseConnection, i32) {
    let name: String = db
        .query_one_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT current_database()::text AS name",
        ))
        .await
        .expect("the name reads")
        .expect("one row")
        .try_get("", "name")
        .expect("a text");
    let url = base_url();
    let (server, _) = url.rsplit_once('/').expect("a database name in the URL");
    let conn = single_connection(&format!("{server}/{name}")).await;
    if gated {
        conn.execute_unprepared("SET test.gated = 'yes'")
            .await
            .expect("the setting takes");
    }
    let pid = backend_pid(&conn).await;
    (conn, pid)
}

/// What is done to a challenge while its flag passes from one key to the
/// other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Meanwhile {
    Correct,
    Unsolve,
    Delete,
}

fn store() -> ObjectStore {
    ObjectStore::S3(S3Store::new(&storage::storage_config()))
}

async fn apply(op: Meanwhile, db: DatabaseConnection, ws: Uuid, by: Uuid, slug: String) {
    match op {
        Meanwhile::Correct => {
            challenge::set_flag(&db, &during(), ws, by, &slug, typed("CTF{corrected}"))
                .await
                .map(drop)
        }
        Meanwhile::Unsolve => challenge::unsolve_challenge(&db, ws, by, &slug)
            .await
            .map(drop),
        Meanwhile::Delete => challenge::delete_challenge(&db, &store(), ws, by, &slug).await,
    }
    .unwrap_or_else(|error| panic!("{op:?}: {error:?}"));
}

/// A correction, an unsolve and a deletion, each caught by a pass in the middle
/// of its transaction, then each catching a pass in the middle of its own. The
/// second to come waits on the first, and what the person did stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_someone_does_meanwhile_stands() {
    in_scratch_database(|db| async move {
        let (ws, owner) = workspace(&db).await;
        for op in [Meanwhile::Correct, Meanwhile::Unsolve, Meanwhile::Delete] {
            for pass_first in [false, true] {
                let what = format!("{op:?}, the pass first: {pass_first}");
                let made = insert_flag(&db, &before(), ws, "CTF{first}").await;
                let slug = row(&db, made).await.slug;

                let gate = close_gate(&db).await;
                let (passing, pass_pid) = session(&db, pass_first).await;
                let (writing, write_pid) = session(&db, !pass_first).await;
                let start_pass = || tokio::spawn(async move { reseal(&passing).await });
                let start_write = || tokio::spawn(apply(op, writing, ws, owner, slug.clone()));

                let (pass, write) = if pass_first {
                    let pass = start_pass();
                    assert!(
                        reaches_lock(&db, pass_pid, || pass.is_finished()).await,
                        "{what}: the pass must stop at the gate"
                    );
                    let write = start_write();
                    assert!(
                        reaches_lock(&db, write_pid, || write.is_finished()).await,
                        "{what}: the write must wait on the pass"
                    );
                    (pass, write)
                } else {
                    let write = start_write();
                    assert!(
                        reaches_lock(&db, write_pid, || write.is_finished()).await,
                        "{what}: the write must stop at the gate"
                    );
                    let pass = start_pass();
                    assert!(
                        reaches_lock(&db, pass_pid, || pass.is_finished()).await,
                        "{what}: the pass must wait on the write"
                    );
                    (pass, write)
                };
                gate.commit().await.expect("the gate opens");
                write
                    .await
                    .unwrap_or_else(|error| panic!("{what}: {error}"));
                let pass = pass.await.unwrap_or_else(|error| panic!("{what}: {error}"));
                assert_eq!(
                    pass,
                    Resealed {
                        // What came first left it nothing to do.
                        resealed: u64::from(pass_first),
                        unreadable: 0,
                        remaining: 0
                    },
                    "{what}"
                );

                let left = challenges::Entity::find_by_id(made)
                    .one(&db)
                    .await
                    .expect("reads");
                match op {
                    Meanwhile::Correct => {
                        let read = flag_service::reveal(&db, &after(), ws, owner, &slug, None)
                            .await
                            .unwrap_or_else(|error| panic!("{what}: {error:?}"));
                        assert_eq!(read.expose(), "CTF{corrected}", "{what}");
                    }
                    Meanwhile::Unsolve => {
                        let left = left.expect("the challenge stays");
                        assert_eq!(
                            (left.status.as_str(), left.flag_encrypted),
                            ("in_progress", None),
                            "{what}"
                        );
                    }
                    Meanwhile::Delete => assert_eq!(left, None, "{what}"),
                }
            }
        }
    })
    .await;
}

/// A read does not wait for the pass, even stopped in the middle of its
/// transaction, and gets the flag before, during and after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_never_waits_and_always_gets_the_flag() {
    in_scratch_database(|db| async move {
        let (ws, owner) = workspace(&db).await;
        let made = insert_flag(&db, &before(), ws, "CTF{x}").await;
        let slug = row(&db, made).await.slug;
        let read = async |when: &str| -> Flag {
            let keys = during();
            let reading = flag_service::reveal(&db, &keys, ws, owner, &slug, None);
            tokio::time::timeout(std::time::Duration::from_secs(5), reading)
                .await
                .unwrap_or_else(|_| panic!("a read waits {when}"))
                .unwrap_or_else(|error| panic!("a read fails {when}: {error:?}"))
        };
        assert_eq!(read("before").await.expose(), "CTF{x}");

        let gate = close_gate(&db).await;
        let (passing, pid) = session(&db, true).await;
        let pass = tokio::spawn(async move { reseal(&passing).await });
        assert!(
            reaches_lock(&db, pid, || pass.is_finished()).await,
            "the pass must stop at the gate"
        );
        assert_eq!(read("during").await.expose(), "CTF{x}");

        gate.commit().await.expect("the gate opens");
        assert_eq!(pass.await.expect("the pass ends").resealed, 1);
        assert_eq!(read("after").await.expose(), "CTF{x}");
    })
    .await;
}

/// The pass takes the challenge's row and nothing before it in the order of
/// the locks: a workspace held by someone else does not stop it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pass_does_not_wait_on_a_workspace() {
    in_scratch_database(|db| async move {
        let (ws, _) = workspace(&db).await;
        insert_flag(&db, &before(), ws, "CTF{x}").await;
        let settings = db.begin().await.expect("a transaction must open");
        workspaces::Entity::find_by_id(ws)
            .lock(LockType::Update)
            .one(&settings)
            .await
            .expect("the workspace locks");

        let pass = tokio::time::timeout(std::time::Duration::from_secs(10), reseal(&db))
            .await
            .expect("the pass must not wait on the workspace");
        assert_eq!(pass.resealed, 1);
        settings.rollback().await.expect("the lock goes");
    })
    .await;
}

/// A shutdown in the middle of a flag lets that one end and starts no other;
/// what is left stays readable, and the next pass goes on with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupted_pass_goes_on_at_the_next_one() {
    in_scratch_database(|db| async move {
        let (ws, owner) = workspace(&db).await;
        let mut slugs = Vec::new();
        for n in 0..5 {
            let made = insert_flag(&db, &before(), ws, &format!("CTF{{{n}}}")).await;
            slugs.push(row(&db, made).await.slug);
        }
        let all_read = async |keys: &FlagKeys| {
            for (n, slug) in slugs.iter().enumerate() {
                let read = flag_service::reveal(&db, keys, ws, owner, slug, None).await;
                assert_eq!(read.expect("reads").expose(), format!("CTF{{{n}}}"));
            }
        };

        // Already requested, it starts nothing.
        let (trigger, shutdown) = Shutdown::channel();
        trigger.trigger();
        let pass = flag_service::reseal(&db, &during(), &shutdown).await;
        assert_eq!(
            pass.expect("runs").expect("a former key"),
            Resealed {
                resealed: 0,
                unreadable: 0,
                remaining: 5
            }
        );

        let gate = close_gate(&db).await;
        let (passing, pid) = session(&db, true).await;
        let (trigger, shutdown) = Shutdown::channel();
        let pass =
            tokio::spawn(async move { flag_service::reseal(&passing, &during(), &shutdown).await });
        assert!(
            reaches_lock(&db, pid, || pass.is_finished()).await,
            "the pass must stop at the gate"
        );
        trigger.trigger();
        gate.commit().await.expect("the gate opens");
        let pass = pass.await.expect("the pass ends").expect("runs");
        assert_eq!(
            pass.expect("a former key"),
            Resealed {
                resealed: 1,
                unreadable: 0,
                remaining: 4
            }
        );
        all_read(&during()).await;

        assert_eq!(
            reseal(&db).await,
            Resealed {
                resealed: 4,
                unreadable: 0,
                remaining: 0
            }
        );
        all_read(&after()).await;
    })
    .await;
}

/// The same with no order imposed: reads, corrections, unsolves and solves
/// crossing passes back and forth between the two keys. Every read gives the
/// flag last typed, and no flag is left that does not open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_lost_in_a_storm() {
    const CHALLENGES: usize = 12;
    const ROUNDS: usize = 12;

    in_scratch_database(|db| async move {
        let (ws, owner) = workspace(&db).await;
        let both_ways = [during(), back()];
        let running = AtomicBool::new(true);
        let resealed = AtomicUsize::new(0);

        let people = async {
            let mut crowd = Vec::new();
            for n in 0..CHALLENGES {
                let made = insert_flag(&db, &before(), ws, "CTF{0}").await;
                let slug = row(&db, made).await.slug;
                let (db, keys) = (db.clone(), if n % 2 == 0 { during() } else { back() });
                crowd.push(tokio::spawn(async move {
                    let read = async |expected: &str| {
                        let read = flag_service::reveal(&db, &keys, ws, owner, &slug, None).await;
                        assert_eq!(read.expect("always readable").expose(), expected);
                    };
                    read("CTF{0}").await;
                    for round in 1..=ROUNDS {
                        let flag = format!("CTF{{{round}}}");
                        if round % 3 == 0 {
                            challenge::unsolve_challenge(&db, ws, owner, &slug)
                                .await
                                .expect("unsolve");
                            let flag = typed(&flag);
                            challenge::solve_challenge(&db, &keys, ws, owner, &slug, flag)
                                .await
                                .expect("solve");
                        } else {
                            challenge::set_flag(&db, &keys, ws, owner, &slug, typed(&flag))
                                .await
                                .expect("correct");
                        }
                        read(&flag).await;
                        read(&flag).await;
                    }
                }));
            }
            for one in crowd {
                one.await.expect("nobody lost anything");
            }
            running.store(false, Ordering::SeqCst);
        };
        let passes = async {
            for keys in both_ways.iter().cycle() {
                if !running.load(Ordering::SeqCst) {
                    break;
                }
                let pass = flag_service::reseal(&db, keys, &Shutdown::never())
                    .await
                    .expect("the pass runs")
                    .expect("a former key");
                assert_eq!(pass.unreadable, 0);
                resealed.fetch_add(pass.resealed as usize, Ordering::SeqCst);
            }
        };
        tokio::join!(people, passes);
        assert!(
            resealed.load(Ordering::SeqCst) > CHALLENGES,
            "the passes and the people never crossed"
        );

        reseal(&db).await;
        assert_eq!(in_use(&db).await, [("18".to_owned(), 12)].into());
        for left in all_rows(&db).await {
            let read = flag_service::reveal(&db, &after(), ws, owner, &left.slug, None).await;
            assert_eq!(read.expect("reads").expose(), format!("CTF{{{ROUNDS}}}"));
        }
    })
    .await;
}

// ---- A lost key -----------------------------------------------------------

async fn forget(
    db: &DatabaseConnection,
    keys: &FlagKeys,
    id: &str,
) -> Result<flag_service::KeyUse, ForgetError> {
    let id: KeyId = id.parse().expect("a key id");
    let nobody = AuditContext {
        actor_id: None,
        ip_address: None,
        user_agent: None,
    };
    flag_service::forget(db, keys, id, &nobody).await
}

async fn audited(db: &DatabaseConnection) -> Vec<serde_json::Value> {
    instance_audit_logs::Entity::find()
        .filter(instance_audit_logs::Column::Action.eq("flags.forgotten"))
        .all(db)
        .await
        .expect("the audit log reads")
        .into_iter()
        .map(|entry| entry.meta)
        .collect()
}

/// Erases the flags of the lost key and no other, leaves the challenges
/// solved, and writes down how many went.
#[tokio::test]
async fn forgetting_a_lost_key_erases_its_flags_alone() {
    in_scratch_database(|db| async move {
        let (ws, owner) = workspace(&db).await;
        let someone = insert_user(&db).await;
        let other = insert_workspace(&db, someone).await;
        let mut lost = Vec::new();
        for ws in [ws, ws, other] {
            lost.push(insert_flag(&db, &before(), ws, "CTF{lost}").await);
        }
        let kept = insert_flag(&db, &after(), ws, "CTF{kept}").await;
        let was = row(&db, lost[0]).await;

        let erased = forget(&db, &after(), "b8").await.expect("erased");
        assert_eq!((erased.flags, erased.workspaces), (3, 2));
        for id in lost {
            let now = row(&db, id).await;
            assert_eq!((now.status.as_str(), now.flag_encrypted), ("solved", None));
            assert!(now.solved_at.is_some());
        }
        assert!(row(&db, was.id).await.updated_at > was.updated_at);
        let slug = row(&db, kept).await.slug;
        let read = flag_service::reveal(&db, &after(), ws, owner, &slug, None).await;
        assert_eq!(read.expect("reads").expose(), "CTF{kept}");
        assert_eq!(
            audited(&db).await,
            [json!({"key": "b8", "flags": 3, "workspaces": 2})]
        );
        flag_service::check_keys(&db, &after())
            .await
            .expect("the instance starts");

        let again = forget(&db, &after(), "b8").await;
        assert!(matches!(again, Err(ForgetError::NoFlag(_))), "{again:?}");
        assert_eq!(audited(&db).await.len(), 1);
    })
    .await;
}

/// A key that is configured and opens is not lost: nothing is erased, be there
/// more damaged flags in front than one page holds. Once none opens, it is.
#[tokio::test]
async fn a_key_that_opens_is_never_forgotten() {
    in_scratch_database(|db| async move {
        let (ws, _) = workspace(&db).await;
        let sound = insert_flag(&db, &before(), ws, "CTF{sound}").await;
        for _ in 0..101 {
            let damaged = insert_flag(&db, &before(), ws, "CTF{x}").await;
            damage(&db, damaged).await;
        }
        flag_service::check_keys(&db, &before())
            .await
            .expect("one that opens is enough to start");
        let was = all_rows(&db).await;
        for keys in [before(), during()] {
            let refused = forget(&db, &keys, "b8").await;
            assert!(
                matches!(refused, Err(ForgetError::StillOpens(_))),
                "{refused:?}"
            );
        }
        assert_eq!(all_rows(&db).await, was);
        assert_eq!(audited(&db).await, [] as [serde_json::Value; 0]);

        damage(&db, sound).await;
        let erased = forget(&db, &before(), "b8").await.expect("erased");
        assert_eq!(erased.flags, 102);
    })
    .await;
}

/// A flag corrected while they are being erased is under another key by then:
/// it is not one of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_correction_racing_the_erasure_stands() {
    in_scratch_database(|db| async move {
        let (ws, owner) = workspace(&db).await;
        let made = insert_flag(&db, &before(), ws, "CTF{lost}").await;
        insert_flag(&db, &before(), ws, "CTF{lost}").await;
        let slug = row(&db, made).await.slug;

        let gate = close_gate(&db).await;
        let (writing, pid) = session(&db, true).await;
        let write = tokio::spawn({
            let slug = slug.clone();
            async move {
                challenge::set_flag(&writing, &after(), ws, owner, &slug, typed("CTF{found}")).await
            }
        });
        assert!(
            reaches_lock(&db, pid, || write.is_finished()).await,
            "the correction must stop at the gate"
        );
        let (erasing, pid) = session(&db, false).await;
        let erasure = tokio::spawn(async move { forget(&erasing, &after(), "b8").await });
        assert!(
            reaches_lock(&db, pid, || erasure.is_finished()).await,
            "the erasure must wait on the correction"
        );

        gate.commit().await.expect("the gate opens");
        write.await.expect("ends").expect("the correction");
        let erased = erasure.await.expect("ends").expect("the erasure");
        assert_eq!(erased.flags, 1, "the other one alone");
        let read = flag_service::reveal(&db, &after(), ws, owner, &slug, None).await;
        assert_eq!(read.expect("reads").expose(), "CTF{found}");
    })
    .await;
}

//! `flag_service::reveal` against Postgres: who reads a flag, that every read
//! leaves its trace first, that no trace means no flag, and what becomes of
//! the traces: their retention, and the deletion of the account, the
//! challenge or the workspace.
//!
//! In throwaway databases: some tests change the table of traces, and the
//! purge reads all of it. The services come from `test_env`.

use chrono::{DateTime, Duration, Utc};
use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{
    activity_log, challenges, flag_reveals, team_members, teams, users, workspace_members,
    workspaces,
};
use domain::flag::{Flag, FlagInput};
use migration::MigratorTrait;
use sea_orm::prelude::IpNetwork;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set, Statement, TransactionTrait,
};
use services::admin_service;
use services::background::Shutdown;
use services::challenge_service::{self as challenge, ChallengeError};
use services::flag_service::{self, REVEAL_RETENTION_DAYS, RevealError};
use services::storage_service::{ObjectStore, S3Store};
use services::workspace_service::WorkspaceError;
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

const FLAG: &str = "CTF{canary_é\u{202e}}";

fn address() -> IpNetwork {
    "203.0.113.7/32".parse().expect("an address")
}

async fn migrated(db: &DatabaseConnection) {
    migration::Migrator::up(db, None)
        .await
        .expect("migrations must apply");
}

/// A solo workspace and its owner.
async fn solo(db: &DatabaseConnection) -> (Uuid, Uuid) {
    migrated(db).await;
    let owner = insert_user(db).await;
    (insert_workspace(db, owner).await, owner)
}

/// A team workspace, its team and its Captain.
async fn team_workspace(db: &DatabaseConnection) -> (Uuid, Uuid, Uuid) {
    migrated(db).await;
    let captain = insert_user(db).await;
    let team = teams::ActiveModel {
        id: Set(Uuid::now_v7()),
        slug: Set("reveal".to_owned()),
        name: Set("Reveal".to_owned()),
        color: Set("ember".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the team inserts")
    .id;
    join(db, team, captain, TeamRole::Captain).await;
    let workspace = workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(Some(team)),
        slug: Set("reveal".to_owned()),
        name: Set("Reveal".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set("team".to_owned()),
        default_writeup_visibility: Set("draft".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the workspace inserts")
    .id;
    (workspace, team, captain)
}

async fn join(db: &DatabaseConnection, team: Uuid, user: Uuid, role: TeamRole) {
    team_members::ActiveModel {
        team_id: Set(team),
        user_id: Set(user),
        role: Set(role.as_str().to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the member inserts");
}

async fn row(db: &DatabaseConnection, challenge: Uuid) -> challenges::Model {
    challenges::Entity::find_by_id(challenge)
        .one(db)
        .await
        .expect("the challenge reads")
        .expect("the challenge exists")
}

/// `reveal` with the first key and an address.
async fn reveal(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
    slug: &str,
) -> Result<Flag, RevealError> {
    let keys = keys(FIRST, None);
    flag_service::reveal(db, &keys, workspace, actor, slug, Some(address())).await
}

fn store() -> ObjectStore {
    ObjectStore::S3(S3Store::new(&storage::storage_config()))
}

/// The traces, oldest first.
async fn traces(db: &DatabaseConnection) -> Vec<flag_reveals::Model> {
    flag_reveals::Entity::find()
        .order_by_asc(flag_reveals::Column::Id)
        .all(db)
        .await
        .expect("the traces read")
}

/// What was typed comes back, to the byte: at the solve, once corrected. Each
/// read leaves a trace that says who, what, from where and when, and the feed
/// says nothing of it.
#[tokio::test]
async fn a_flag_comes_back_as_typed_and_leaves_a_trace() {
    in_scratch_database(|db| async move {
        let (ws, owner) = solo(&db).await;
        let keys = keys(FIRST, None);
        let made = insert_flag(&db, &keys, ws, "CTF{fixture}").await;
        let slug = row(&db, made).await.slug;
        let typed = |text: &str| Some(FlagInput::new(text.to_owned()));
        challenge::unsolve_challenge(&db, ws, owner, &slug)
            .await
            .expect("unsolve");
        let none = reveal(&db, ws, owner, &slug).await;
        assert!(matches!(none, Err(RevealError::FlagNotSet)), "{none:?}");
        assert_eq!(traces(&db).await, [], "nothing was read");

        challenge::solve_challenge(&db, &keys, ws, owner, &slug, typed(FLAG))
            .await
            .expect("solve");
        let before = Utc::now();
        assert_eq!(
            reveal(&db, ws, owner, &slug).await.expect("read").expose(),
            FLAG
        );
        challenge::set_flag(&db, &keys, ws, owner, &slug, typed("CTF{corrected}"))
            .await
            .expect("correct");
        let feed = activity_log::Entity::find()
            .count(&db)
            .await
            .expect("reads");
        let read = flag_service::reveal(&db, &keys, ws, owner, &slug, None)
            .await
            .expect("read without an address");
        assert_eq!(read.expose(), "CTF{corrected}");

        let left = traces(&db).await;
        assert_eq!(left.len(), 2);
        for (trace, ip) in left.iter().zip([Some(address()), None]) {
            assert_eq!(
                (trace.workspace_id, trace.challenge_id, trace.user_id),
                (ws, made, Some(owner))
            );
            assert_eq!(trace.ip_address, ip);
            let at = DateTime::<Utc>::from(trace.created_at);
            assert!(at >= before - Duration::seconds(5) && at <= Utc::now() + Duration::seconds(5));
        }
        let after = activity_log::Entity::find()
            .count(&db)
            .await
            .expect("reads");
        assert_eq!(after, feed, "a read is not in the feed");
    })
    .await;
}

/// Member and up read, guests included, on an archived workspace too. A
/// viewer gets 403, a stranger and an excluded member 404, and none of them a
/// trace.
#[tokio::test]
async fn members_read_and_the_others_leave_no_trace() {
    in_scratch_database(|db| async move {
        let (ws, team, captain) = team_workspace(&db).await;
        let [
            admin,
            member,
            viewer,
            excluded,
            guest_member,
            guest_viewer,
            stranger,
        ] = [
            insert_user(&db).await,
            insert_user(&db).await,
            insert_user(&db).await,
            insert_user(&db).await,
            insert_user(&db).await,
            insert_user(&db).await,
            insert_user(&db).await,
        ];
        for (user, role) in [
            (admin, TeamRole::Admin),
            (member, TeamRole::Member),
            (viewer, TeamRole::Viewer),
            (excluded, TeamRole::Member),
        ] {
            join(&db, team, user, role).await;
        }
        for (user, role, is_guest) in [
            (guest_member, "member", true),
            (guest_viewer, "viewer", true),
            (excluded, Membership::Excluded.as_str(), false),
        ] {
            workspace_members::ActiveModel {
                workspace_id: Set(ws),
                user_id: Set(user),
                role: Set(Some(role.to_owned())),
                is_guest: Set(is_guest),
                ..Default::default()
            }
            .insert(&db)
            .await
            .expect("the row inserts");
        }

        let made = insert_flag(&db, &keys(FIRST, None), ws, FLAG).await;
        let slug = row(&db, made).await.slug;
        let mut read = 0;
        for archived in [false, true] {
            workspaces::ActiveModel {
                id: Unchanged(ws),
                archived: Set(archived),
                ..Default::default()
            }
            .update(&db)
            .await
            .expect("the workspace updates");

            for actor in [captain, admin, member, guest_member] {
                let flag = reveal(&db, ws, actor, &slug).await.expect("a member reads");
                assert_eq!(flag.expose(), FLAG);
                read += 1;
                assert_eq!(
                    traces(&db).await.last().and_then(|t| t.user_id),
                    Some(actor)
                );
            }
            for actor in [viewer, guest_viewer] {
                let refused = reveal(&db, ws, actor, &slug).await;
                assert!(
                    matches!(
                        refused,
                        Err(RevealError::Challenge(ChallengeError::InsufficientRole))
                    ),
                    "{refused:?}"
                );
            }
            for actor in [excluded, stranger] {
                let refused = reveal(&db, ws, actor, &slug).await;
                assert!(
                    matches!(
                        refused,
                        Err(RevealError::Challenge(ChallengeError::Workspace(
                            WorkspaceError::WorkspaceNotFound
                        )))
                    ),
                    "{refused:?}"
                );
            }
            for unknown in ["no-such-challenge", "nul\0"] {
                let refused = reveal(&db, ws, member, unknown).await;
                assert!(
                    matches!(
                        refused,
                        Err(RevealError::Challenge(ChallengeError::ChallengeNotFound))
                    ),
                    "{refused:?}"
                );
            }
        }
        assert_eq!(traces(&db).await.len(), read, "a refusal leaves no trace");
    })
    .await;
}

/// No trace, no flag: refused when it is written, or as late as the commit.
#[tokio::test]
async fn without_its_trace_a_flag_stays_in() {
    in_scratch_database(|db| async move {
        let (ws, owner) = solo(&db).await;
        let made = insert_flag(&db, &keys(FIRST, None), ws, FLAG).await;
        let slug = row(&db, made).await.slug;

        for (what, install, remove) in [
            (
                "at the insert",
                "ALTER TABLE flag_reveals ADD CONSTRAINT refused CHECK (false) NOT VALID",
                "ALTER TABLE flag_reveals DROP CONSTRAINT refused",
            ),
            (
                "at the commit",
                "CREATE FUNCTION late() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN RAISE EXCEPTION 'refused at the commit'; END $$; \
                 CREATE CONSTRAINT TRIGGER late AFTER INSERT ON flag_reveals \
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION late()",
                "DROP TRIGGER late ON flag_reveals",
            ),
        ] {
            db.execute_unprepared(install).await.expect("installs");
            let refused = reveal(&db, ws, owner, &slug).await;
            assert!(
                matches!(refused, Err(RevealError::Db(_))),
                "{what}: {refused:?}"
            );
            db.execute_unprepared(remove).await.expect("removes");
            assert_eq!(traces(&db).await, [], "{what}");
        }

        reveal(&db, ws, owner, &slug)
            .await
            .expect("control: it reads once traces are written");
    })
    .await;
}

/// A flag that does not open is answered as an error that says nothing of it,
/// leaves no trace, and is logged with the challenge and the key. A read that
/// succeeds logs nothing of the flag either.
#[tokio::test]
async fn an_unreadable_flag_is_logged_without_its_content() {
    in_scratch_database(|db| async move {
        let (ws, owner) = solo(&db).await;
        let made = insert_flag(&db, &keys(FIRST, None), ws, FLAG).await;
        let stored = row(&db, made).await;
        let blob = stored.flag_encrypted.expect("a flag");
        let logs = Logs::capture();

        reveal(&db, ws, owner, &stored.slug).await.expect("reads");
        assert!(!logs.text().contains("canary"), "{}", logs.text());

        let other_key = keys(SECOND, None);
        let unknown = flag_service::reveal(&db, &other_key, ws, owner, &stored.slug, None).await;
        assert!(
            matches!(unknown, Err(RevealError::FlagUnreadable)),
            "{unknown:?}"
        );

        let mut damaged = blob.clone();
        damaged[20] ^= 1;
        challenges::ActiveModel {
            id: Unchanged(made),
            flag_encrypted: Set(Some(damaged)),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the flag stores");
        let refused = reveal(&db, ws, owner, &stored.slug).await;
        assert!(
            matches!(refused, Err(RevealError::FlagUnreadable)),
            "{refused:?}"
        );
        assert_eq!(traces(&db).await.len(), 1, "only the first one read");

        let written = logs.text();
        assert_eq!(
            written.matches(&format!("challenge={made} key=b8")).count(),
            2,
            "{written}"
        );
        let hex: String = blob[..8].iter().map(|byte| format!("{byte:02x}")).collect();
        let decimal = format!("{:?}", &blob[..8]);
        for form in ["canary", &hex, decimal.trim_matches(['[', ']'])] {
            assert!(!written.contains(form), "{form} in {written}");
        }
    })
    .await;
}

/// A deletion of the account in flight holds its reads back, then refuses
/// them: no flag comes out without someone to trace it to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_racing_the_deletion_of_its_reader_gives_nothing() {
    in_scratch_database(|db| async move {
        let (ws, team, _) = team_workspace(&db).await;
        let member = insert_user(&db).await;
        join(&db, team, member, TeamRole::Member).await;
        let made = insert_flag(&db, &keys(FIRST, None), ws, FLAG).await;
        let slug = row(&db, made).await.slug;

        let deleting = db.begin().await.expect("a transaction must open");
        users::Entity::delete_by_id(member)
            .exec(&deleting)
            .await
            .expect("the deletion is written, not committed");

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
        let reader = single_connection(&format!("{server}/{name}")).await;
        let pid = backend_pid(&reader).await;
        let reading = tokio::spawn(async move { reveal(&reader, ws, member, &slug).await });
        assert!(
            reaches_lock(&db, pid, || reading.is_finished()).await,
            "the trace must wait on the account's deletion"
        );

        deleting.commit().await.expect("the deletion commits");
        let refused = reading.await.expect("the read must not panic");
        assert!(matches!(refused, Err(RevealError::Db(_))), "{refused:?}");
        assert_eq!(traces(&db).await, []);
    })
    .await;
}

/// The account's name and address leave its traces with it, by the path every
/// deletion takes. Those of others keep theirs.
#[tokio::test]
async fn a_deleted_account_leaves_traces_without_name_nor_address() {
    in_scratch_database(|db| async move {
        let (ws, team, captain) = team_workspace(&db).await;
        let member = insert_user(&db).await;
        join(&db, team, member, TeamRole::Member).await;
        let made = insert_flag(&db, &keys(FIRST, None), ws, FLAG).await;
        let slug = row(&db, made).await.slug;
        for reader in [member, captain] {
            reveal(&db, ws, reader, &slug).await.expect("reads");
        }

        users::ActiveModel {
            id: Unchanged(member),
            purge_scheduled_at: Set(Some((Utc::now() - Duration::days(1)).into())),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the deletion is scheduled");
        let outcome = admin_service::purge_scheduled_deletions(&db, &store(), &Shutdown::never())
            .await
            .expect("the purge runs");
        assert_eq!((outcome.purged, outcome.failed), (1, 0));

        let left: Vec<_> = traces(&db)
            .await
            .into_iter()
            .map(|trace| (trace.challenge_id, trace.user_id, trace.ip_address))
            .collect();
        assert_eq!(
            left,
            [(made, None, None), (made, Some(captain), Some(address()))]
        );
    })
    .await;
}

/// A trace outlives the challenge: deleting it does not cover a read. It goes
/// with the workspace, since nobody is left who may look at it.
#[tokio::test]
async fn a_trace_outlives_its_challenge_and_goes_with_the_workspace() {
    in_scratch_database(|db| async move {
        let (ws, owner) = solo(&db).await;
        let made = insert_flag(&db, &keys(FIRST, None), ws, FLAG).await;
        let slug = row(&db, made).await.slug;
        reveal(&db, ws, owner, &slug).await.expect("reads");

        challenge::delete_challenge(&db, &store(), ws, owner, &slug)
            .await
            .expect("deletes");
        assert_eq!(traces(&db).await[0].challenge_id, made);
        workspaces::Entity::delete_by_id(ws)
            .exec(&db)
            .await
            .expect("deletes");
        assert_eq!(traces(&db).await, []);
    })
    .await;
}

/// 90 days, to the minute, in as many batches as it takes. The cleanup's own
/// tests cover the shutdown.
#[tokio::test]
async fn traces_are_kept_for_ninety_days() {
    in_scratch_database(|db| async move {
        let (ws, owner) = solo(&db).await;
        let now = Utc::now();
        assert_eq!(
            REVEAL_RETENTION_DAYS, 90,
            "the privacy templates say 90 days"
        );
        let limit = now - Duration::days(90);
        let aged = |at: DateTime<Utc>| flag_reveals::ActiveModel {
            workspace_id: Set(ws),
            challenge_id: Set(Uuid::now_v7()),
            user_id: Set(Some(owner)),
            created_at: Set(at.into()),
            ..Default::default()
        };
        let kept = aged(limit + Duration::minutes(1));
        let old = (0..1001).map(|_| aged(limit - Duration::minutes(1)));
        flag_reveals::Entity::insert_many(old.chain([kept]))
            .exec(&db)
            .await
            .expect("the traces insert");

        let purged = flag_service::purge_reveals(&db, now, &Shutdown::never())
            .await
            .expect("the purge runs");
        assert_eq!(purged, 1001);
        let recent = flag_reveals::Entity::find()
            .filter(flag_reveals::Column::CreatedAt.gt(limit))
            .count(&db)
            .await
            .expect("counts");
        assert_eq!((traces(&db).await.len(), recent), (1, 1));
    })
    .await;
}

//! `flag_service` against Postgres: which keys the stored flags use, and the
//! check that refuses to start with another one.
//!
//! In throwaway databases: the check reads every flag of the instance. The
//! services come from `test_env`.

use domain::entities::challenges;
use migration::MigratorTrait;
use sea_orm::{ActiveModelTrait, ActiveValue::Unchanged, DatabaseConnection, EntityTrait, Set};
use services::flag_service::{self, KeyCheckError};
use uuid::Uuid;

#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/flags.rs"]
mod flags;
#[path = "common/scratch.rs"]
mod scratch;

use fixtures::{insert_user, insert_workspace};
use flags::{FIRST, SECOND, insert_flag, keys};
use scratch::in_scratch_database;

/// The schema, and a workspace to hang challenges on.
async fn workspace(db: &DatabaseConnection) -> Uuid {
    migration::Migrator::up(db, None)
        .await
        .expect("migrations must apply");
    let owner = insert_user(db).await;
    insert_workspace(db, owner).await
}

/// Changes one byte of a stored flag, as a damaged row would have it.
async fn change_byte(db: &DatabaseConnection, challenge: Uuid, at: usize, to: impl Fn(u8) -> u8) {
    let mut blob = challenges::Entity::find_by_id(challenge)
        .one(db)
        .await
        .expect("the challenge reads")
        .expect("the challenge exists")
        .flag_encrypted
        .expect("a flag");
    blob[at] = to(blob[at]);
    challenges::ActiveModel {
        id: Unchanged(challenge),
        flag_encrypted: Set(Some(blob)),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the flag stores");
}

/// No flag, nothing to lose: every key starts. With one, only its own does.
#[tokio::test]
async fn the_database_only_starts_with_its_own_key() {
    in_scratch_database(|db| async move {
        let first = workspace(&db).await;
        let (own, other) = (keys(FIRST, None), keys(SECOND, None));
        assert_eq!(flag_service::keys_in_use(&db).await.expect("reads"), []);
        for any in [&own, &other] {
            flag_service::check_keys(&db, any)
                .await
                .expect("without a flag, any key starts");
        }

        let owner = insert_user(&db).await;
        let second = insert_workspace(&db, owner).await;
        for (workspace, text) in [(first, "CTF{a}"), (first, "CTF{b}"), (second, "CTF{c}")] {
            insert_flag(&db, &own, workspace, text).await;
        }

        let in_use = flag_service::keys_in_use(&db).await.expect("reads");
        assert_eq!(in_use.len(), 1);
        assert_eq!(in_use[0].id, own.current_id());
        assert_eq!((in_use[0].flags, in_use[0].workspaces), (3, 2));

        flag_service::check_keys(&db, &own)
            .await
            .expect("its own key starts");
        let refused = flag_service::check_keys(&db, &other)
            .await
            .expect_err("another key does not");
        assert!(
            matches!(refused, KeyCheckError::NotConfigured { .. }),
            "{refused:?}"
        );
        let said = refused.to_string();
        assert!(
            said.starts_with(
                "3 flag(s) in this database are encrypted with the key b8, and PWNFORGE_FLAG_KEY \
                 is the key 18."
            ),
            "{said}"
        );
        assert!(said.contains("\"The flag key\" in README.md"), "{said}");
    })
    .await;
}

/// The id alone proves nothing: one key in 256 has it. The flags have to open.
#[tokio::test]
async fn a_key_of_the_right_id_that_opens_nothing_does_not_start() {
    in_scratch_database(|db| async move {
        let workspace = workspace(&db).await;
        let (own, other) = (keys(FIRST, None), keys(SECOND, None));
        for text in ["CTF{a}", "CTF{b}"] {
            let challenge = insert_flag(&db, &own, workspace, text).await;
            // Sealed with one key, said to be sealed with the other.
            change_byte(&db, challenge, 0, |_| {
                u8::from_str_radix(&other.current_id().to_string(), 16).expect("an id")
            })
            .await;
        }

        let refused = flag_service::check_keys(&db, &other)
            .await
            .expect_err("nothing opens");
        assert!(
            matches!(refused, KeyCheckError::OpensNothing { .. }),
            "{refused:?}"
        );
        assert!(
            refused.to_string().contains("a key of the id 18"),
            "{refused}"
        );
    })
    .await;
}

/// A damaged row does not stop the instance, were it the latest: one flag
/// that opens proves the key.
#[tokio::test]
async fn a_damaged_flag_does_not_stop_the_instance() {
    in_scratch_database(|db| async move {
        let workspace = workspace(&db).await;
        let own = keys(FIRST, None);
        insert_flag(&db, &own, workspace, "CTF{a}").await;
        let latest = insert_flag(&db, &own, workspace, "CTF{b}").await;
        change_byte(&db, latest, 20, |byte| byte ^ 1).await;

        flag_service::check_keys(&db, &own)
            .await
            .expect("the other flag opens");
    })
    .await;
}

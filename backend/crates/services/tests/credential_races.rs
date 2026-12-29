//! Sign-ins, password changes and mailed links against what lands while they
//! are in flight.
//!
//! A real Postgres: what is under test is what a transaction reads once it
//! gets the account's row. Each race is forced by a transaction that holds
//! the row, and the one under test is known to wait on it (see
//! `common/lock_waits.rs`), so nothing here sleeps a guessed amount.

use std::net::{IpAddr, Ipv6Addr};

use chrono::Utc;
use domain::dto::auth::{LoggedInUser, LoginRequest, SessionContext};
use domain::entities::{auth_tokens, refresh_tokens, user_emails, users};
use domain::types::{RevokedReason, TokenKind};
use migration::MigratorTrait;
use redis::aio::ConnectionManager;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    DbBackend, EntityTrait, PaginatorTrait, QueryFilter, Set, Statement, TransactionTrait,
};
use services::auth_service::{self, AuthError, SignInOrigin};
use services::auth_token_service::{self, AuthTokenError};
use services::session_service::{self, SessionError};
use services::{jwt_service, password_service};
use tokio::task::JoinHandle;
use uuid::Uuid;

#[path = "common/config.rs"]
mod config;
#[path = "common/lock_waits.rs"]
mod lock_waits;

const PASSWORD: &str = "Correct-horse-battery-9!";
const NEXT_PASSWORD: &str = "Another-password-42!";

fn database_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgresql://pwnforge:changeme@127.0.0.1:5432/pwnforge".to_owned())
}

async fn connect() -> DatabaseConnection {
    let db = sea_orm::Database::connect(database_url())
        .await
        .expect("a Postgres instance must be reachable (see the module docs)");
    migration::Migrator::up(&db, None)
        .await
        .expect("migrations must apply");
    db
}

async fn connect_redis() -> ConnectionManager {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_owned());
    let client = redis::Client::open(url).expect("REDIS_URL must be a valid Redis URL");
    ConnectionManager::new(client)
        .await
        .expect("a Redis instance must be reachable")
}

/// An account with `PASSWORD` and a verified primary address.
async fn account(db: &DatabaseConnection) -> (users::Model, user_emails::Model) {
    let id = Uuid::now_v7();
    let username = format!("cr-{}", &id.simple().to_string()[4..]);
    let user = users::ActiveModel {
        id: Set(id),
        username: Set(username.clone()),
        password_hash: Set(password_service::hash_password(PASSWORD.to_owned())
            .await
            .expect("the fixture password must hash")),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert");
    let email = user_emails::ActiveModel {
        id: Set(Uuid::now_v7()),
        user_id: Set(id),
        email: Set(format!("{username}@example.test")),
        is_primary: Set(true),
        verified_at: Set(Some(Utc::now().into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture address must insert");
    (user, email)
}

fn ctx() -> SessionContext {
    SessionContext {
        user_agent: Some("credential-race-test".to_owned()),
        ip_address: None,
    }
}

/// An address of its own, so no test shares an IP window with another.
fn client_ip() -> IpAddr {
    IpAddr::V6(Ipv6Addr::from(Uuid::new_v4().as_u128()))
}

async fn sign_in(
    db: &DatabaseConnection,
    username: &str,
    password: &str,
) -> Result<LoggedInUser, AuthError> {
    auth_service::login(
        db,
        &mut connect_redis().await,
        &config::config(),
        LoginRequest {
            username_or_email: username.to_owned(),
            password: password.to_owned(),
            turnstile_token: String::new(),
        },
        &jwt_service::EncodingKey::from_secret(&[b'x'; 32]),
        SignInOrigin {
            session: ctx(),
            client_ip: client_ip(),
            device_cookie: None,
        },
    )
    .await
    .map(|signed_in| signed_in.session)
}

async fn live_sessions(db: &DatabaseConnection, user: Uuid) -> usize {
    session_service::list_active(db, user)
        .await
        .expect("listing sessions must succeed")
        .len()
}

async fn run(txn: &DatabaseTransaction, sql: &str, id: Uuid) {
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [id.into()],
    ))
    .await
    .expect("the concurrent write must succeed");
}

/// Runs `operation` on a connection of its own while another transaction
/// holds the account's row, lets that transaction run `writes` once the
/// operation waits behind it, commits, and answers the operation's outcome.
async fn overtaken_by<T, F, Fut>(
    db: &DatabaseConnection,
    user: Uuid,
    writes: &[&str],
    operation: F,
) -> T
where
    T: Send + 'static,
    F: FnOnce(DatabaseConnection) -> Fut,
    Fut: Future<Output = T> + Send + 'static,
{
    let other = db.begin().await.expect("the transaction opens");
    run(
        &other,
        "SELECT id FROM users WHERE id = $1 FOR NO KEY UPDATE",
        user,
    )
    .await;

    let own = lock_waits::single_connection(&database_url()).await;
    let pid = lock_waits::backend_pid(&own).await;
    let task: JoinHandle<T> = tokio::spawn(operation(own));
    let waited = lock_waits::reaches_lock(db, pid, || task.is_finished()).await;
    assert!(waited, "the operation must wait for the account's row");

    for sql in writes {
        run(&other, sql, user).await;
    }
    other.commit().await.expect("the concurrent write commits");
    task.await.expect("the operation must not panic")
}

/// A sign-in whose password was checked before a reset committed, and whose
/// session opens after it, opens nothing: the reset already swept the
/// sessions, and this one would outlive it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_in_flight_does_not_survive_a_new_password() {
    let db = connect().await;
    let (user, _) = account(&db).await;
    let username = user.username.clone();

    let outcome = overtaken_by(
        &db,
        user.id,
        &["UPDATE users SET password_hash = 'replaced' WHERE id = $1"],
        |own| async move { sign_in(&own, &username, PASSWORD).await },
    )
    .await;

    assert!(
        matches!(outcome, Err(AuthError::InvalidCredentials)),
        "the password it verified is gone, got {:?}",
        outcome.as_ref().err()
    );
    assert_eq!(live_sessions(&db, user.id).await, 0);
}

/// The same race against a suspension, and against a scheduled deletion.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_in_flight_does_not_survive_a_suspension() {
    let db = connect().await;
    for write in [
        "UPDATE users SET suspended_at = now(), suspended_reason = 'test' WHERE id = $1",
        "UPDATE users SET purge_scheduled_at = now() + interval '30 days' WHERE id = $1",
    ] {
        let (user, _) = account(&db).await;
        let username = user.username.clone();

        let outcome = overtaken_by(&db, user.id, &[write], |own| async move {
            sign_in(&own, &username, PASSWORD).await
        })
        .await;

        assert!(
            matches!(outcome, Err(AuthError::InvalidCredentials)),
            "after {write}, got {:?}",
            outcome.as_ref().err()
        );
        assert_eq!(live_sessions(&db, user.id).await, 0, "after {write}");
    }
}

/// Whoever holds a stolen password cannot undo a reset forced by an
/// administrator with a change that was in flight when it landed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_in_flight_cannot_overwrite_a_forced_reset() {
    let db = connect().await;
    let (user, _) = account(&db).await;
    let id = user.id;

    let outcome = overtaken_by(
        &db,
        id,
        &["UPDATE users SET password_hash = 'locked-by-admin' WHERE id = $1"],
        |own| async move {
            auth_service::password_change(
                &own,
                &config::config(),
                id,
                None,
                PASSWORD.to_owned(),
                NEXT_PASSWORD.to_owned(),
                ctx(),
            )
            .await
        },
    )
    .await;

    assert!(
        matches!(outcome, Err(AuthError::InvalidCredentials)),
        "got {:?}",
        outcome.as_ref().err()
    );
    let stored = users::Entity::find_by_id(id)
        .one(&db)
        .await
        .expect("the lookup must succeed")
        .expect("the user exists")
        .password_hash;
    assert_eq!(stored, "locked-by-admin");
}

/// Changing the password spends the reset links mailed before it: whoever
/// got hold of one would otherwise take the account back.
#[tokio::test]
async fn a_change_spends_the_pending_reset_links() {
    let db = connect().await;
    let (user, email) = account(&db).await;
    let link = auth_token_service::issue(&db, user.id, email.id, TokenKind::PasswordReset)
        .await
        .expect("the link must issue");

    auth_service::password_change(
        &db,
        &config::config(),
        user.id,
        None,
        PASSWORD.to_owned(),
        NEXT_PASSWORD.to_owned(),
        ctx(),
    )
    .await
    .expect("the change must succeed");

    let outcome = auth_service::password_reset(
        &db,
        &config::config(),
        &link,
        "Attacker-password-7!".to_owned(),
        ctx(),
    )
    .await;
    assert!(
        matches!(outcome, Err(AuthError::AuthToken(AuthTokenError::Consumed))),
        "got {:?}",
        outcome.as_ref().err()
    );
    sign_in(&db, &user.username, NEXT_PASSWORD)
        .await
        .expect("the owner's new password stands");
}

/// Requests for a link landing together leave one live link, not one each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_leave_one_live_link() {
    let db = connect().await;
    for kind in [TokenKind::PasswordReset, TokenKind::EmailVerification] {
        for round in 0..5 {
            let (user, email) = account(&db).await;
            let requests: Vec<_> = (0..4)
                .map(|_| {
                    let db = db.clone();
                    tokio::spawn(async move {
                        auth_token_service::issue(&db, user.id, email.id, kind).await
                    })
                })
                .collect();
            for request in requests {
                request
                    .await
                    .expect("the request must not panic")
                    .expect("the link must issue");
            }

            let live = auth_tokens::Entity::find()
                .filter(auth_tokens::Column::UserId.eq(user.id))
                .filter(auth_tokens::Column::UsedAt.is_null())
                .count(&db)
                .await
                .expect("the count must succeed");
            assert_eq!(live, 1, "{kind:?}, round {round}");
        }
    }
}

async fn revoked_reason(db: &DatabaseConnection, session: Uuid) -> Option<String> {
    refresh_tokens::Entity::find_by_id(session)
        .one(db)
        .await
        .expect("the lookup must succeed")
        .expect("the session exists")
        .revoked_reason
}

/// A refresh that loses to a password change on another device is a session
/// that ended, not a replay: the session the change spared stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_lost_to_a_password_change_is_not_a_replay() {
    let db = connect().await;
    let (user, _) = account(&db).await;
    let spared = session_service::issue(&db, &user, &ctx())
        .await
        .expect("the session must open");
    let other = session_service::issue(&db, &user, &ctx())
        .await
        .expect("the session must open");
    let sweep = format!(
        "UPDATE refresh_tokens SET revoked_at = now(), revoked_reason = 'password_change' \
         WHERE user_id = $1 AND id <> '{}'",
        spared.session_id
    );

    let outcome = overtaken_by(&db, user.id, &[&sweep], |own| async move {
        session_service::rotate(&own, &other.secret, &ctx()).await
    })
    .await;

    assert!(
        matches!(outcome, Err(SessionError::NotFound)),
        "got {:?}",
        outcome.as_ref().err()
    );
    assert_eq!(revoked_reason(&db, spared.session_id).await, None);
}

/// A sign-out that loses to a rotation leaves the rotation's reason: the
/// reuse detection reads it when the token comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_does_not_overwrite_a_rotation() {
    let db = connect().await;
    let (user, _) = account(&db).await;
    let session = session_service::issue(&db, &user, &ctx())
        .await
        .expect("the session must open");

    let rotation = db.begin().await.expect("the transaction opens");
    run(
        &rotation,
        "UPDATE refresh_tokens SET revoked_at = now(), revoked_reason = 'rotated' WHERE id = $1",
        session.session_id,
    )
    .await;

    let own = lock_waits::single_connection(&database_url()).await;
    let pid = lock_waits::backend_pid(&own).await;
    let sign_out = tokio::spawn(async move {
        session_service::revoke(&own, &session.secret, RevokedReason::UserLogout).await
    });
    assert!(
        lock_waits::reaches_lock(&db, pid, || sign_out.is_finished()).await,
        "the sign-out must wait for the token's row"
    );
    rotation.commit().await.expect("the rotation commits");
    sign_out
        .await
        .expect("the sign-out must not panic")
        .expect("the sign-out must succeed");

    assert_eq!(
        revoked_reason(&db, session.session_id).await.as_deref(),
        Some("rotated")
    );
}

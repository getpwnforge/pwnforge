//! The slots the services share, all held by the test: what each flow that
//! needs one then answers.
//!
//! A binary of its own, since the slots are the process's: a test holding
//! them would refuse the work of every other one beside it. For the same
//! reason only one test here holds the Argon2 ones. CI provisions Postgres
//! and Redis and sets their URLs; locally the dev compose exposes them.

use std::time::{Duration, Instant};

use chrono::Utc;
use domain::dto::auth::{LoginRequest, RegisterRequest, SessionContext};
use domain::dto::legal::LegalAcceptanceInput;
use domain::dto::setup::SetupRequest;
use domain::entities::{instance_settings, user_emails, users};
use domain::legal::{CURRENT_PRIVACY_VERSION, CURRENT_TERMS_VERSION};
use domain::types::TokenKind;
use migration::MigratorTrait;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use services::audit_service::AuditContext;
use services::auth_service::{self, AuthError, SignInOrigin};
use services::avatar_service::{self, AvatarError};
use services::background::BackgroundTasks;
use services::instance_service::SETTINGS_ID;
use services::password_service::{HASHES, PasswordError, hash_password};
use services::setup_service::{self, SetupError};
use services::work_slots::{Permit, WorkSlots};
use services::{admin_service, auth_token_service, known_device};
use uuid::Uuid;

#[path = "common/address.rs"]
#[allow(dead_code)]
mod address;
#[path = "common/config.rs"]
mod config;
#[path = "common/scratch.rs"]
mod scratch;

use address::fresh_ip;
use config::config;
use scratch::in_scratch_database;

const PASSWORD: &str = "Correct-Horse-Battery-42!";

async fn take_all(slots: &'static WorkSlots) -> Vec<Permit> {
    let mut held = Vec::new();
    while slots.free() > 0 {
        held.push(slots.acquire().await.expect("a slot is free"));
    }
    held
}

async fn redis() -> ConnectionManager {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_owned());
    ConnectionManager::new(redis::Client::open(url).expect("a valid Redis URL"))
        .await
        .expect("a Redis instance must be reachable")
}

fn context() -> SessionContext {
    SessionContext {
        user_agent: None,
        ip_address: None,
    }
}

fn audit() -> AuditContext {
    AuditContext {
        actor_id: None,
        ip_address: None,
        user_agent: None,
    }
}

async fn login(db: &DatabaseConnection, name: &str, password: &str) -> Result<(), AuthError> {
    login_from(db, name, password, None).await
}

async fn login_from(
    db: &DatabaseConnection,
    name: &str,
    password: &str,
    device_cookie: Option<String>,
) -> Result<(), AuthError> {
    auth_service::login(
        db,
        &mut redis().await,
        &config(),
        LoginRequest {
            username_or_email: name.to_owned(),
            password: password.to_owned(),
            turnstile_token: String::new(),
        },
        &jsonwebtoken::EncodingKey::from_secret(&[b'x'; 32]),
        SignInOrigin {
            session: context(),
            client_ip: fresh_ip(),
            device_cookie,
        },
    )
    .await
    .map(|_| ())
}

fn is_busy<T>(outcome: Result<T, AuthError>) -> bool {
    matches!(outcome, Err(AuthError::Password(PasswordError::Busy(_))))
}

/// Every flow that runs Argon2 is refused while the slots are taken, after
/// the same wait, and a sign-in is refused alike whether its account exists,
/// its password is right, or neither. The refusal counts as no failed
/// password, and the same calls go through once the slots are back.
#[tokio::test]
async fn no_flow_runs_argon2_without_a_slot() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("migrations must apply");

        let name = format!("u{}", &Uuid::now_v7().simple().to_string()[1..]);
        let user = users::ActiveModel {
            id: Set(Uuid::now_v7()),
            username: Set(name.clone()),
            password_hash: Set(hash_password(PASSWORD.to_owned()).await.expect("a hash")),
            locale: Set("en".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("the account inserts")
        .id;
        let email = user_emails::ActiveModel {
            id: Set(Uuid::now_v7()),
            user_id: Set(user),
            email: Set(format!("{name}@example.test")),
            is_primary: Set(true),
            verified_at: Set(Some(Utc::now().into())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("the address inserts")
        .id;
        let reset = auth_token_service::issue(&db, user, email, TokenKind::PasswordReset)
            .await
            .expect("the reset link is issued");
        let unknown = format!("n{}", &name[1..]);
        let hash = users::Entity::find_by_id(user)
            .one(&db)
            .await
            .expect("the account reads")
            .expect("the account exists")
            .password_hash;
        let cookie = known_device::issue(&config(), user, &hash, None).expect("a device");
        let device = known_device::read(&config(), &cookie)
            .expect("it is ours")
            .id();

        let (config, redis_conn, background) = (config(), redis().await, BackgroundTasks::new());
        let admin = audit();
        let register = async || {
            auth_service::register(
                &db,
                &redis_conn,
                &config,
                &background,
                RegisterRequest {
                    email: format!("r{name}@example.test"),
                    username: format!("r{}", &name[1..]),
                    password: PASSWORD.to_owned(),
                    legal: LegalAcceptanceInput {
                        terms_version: CURRENT_TERMS_VERSION.to_owned(),
                        privacy_version: CURRENT_PRIVACY_VERSION.to_owned(),
                    },
                    turnstile_token: String::new(),
                },
                context(),
                fresh_ip(),
            )
            .await
        };
        let change = async |new: &str| {
            auth_service::password_change(
                &db,
                &config,
                user,
                None,
                PASSWORD.to_owned(),
                new.to_owned(),
                context(),
            )
            .await
        };
        let setup = async || {
            setup_service::complete(
                &db,
                &config,
                &audit(),
                SetupRequest {
                    admin_username: format!("s{}", &name[1..]),
                    admin_email: format!("s{name}@example.test"),
                    admin_password: PASSWORD.to_owned(),
                    default_locale: "en".to_owned(),
                    default_timezone: "Europe/Paris".to_owned(),
                    allow_public_signup: true,
                    hide_landing_page: false,
                },
            )
            .await
        };

        // Before the setup has run, for its own flow, then as if it had, for
        // registration: both need the slots taken.
        let held = take_all(&HASHES).await;
        let refused = setup().await;
        assert!(
            matches!(refused, Err(SetupError::Password(PasswordError::Busy(_)))),
            "setup: got {:?}",
            refused.err()
        );
        instance_settings::ActiveModel {
            id: Set(SETTINGS_ID),
            setup_completed_at: Set(Some(Utc::now().into())),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the setup must be marked as run");

        let timed = async |name: &str, password: &str| {
            let started = Instant::now();
            let outcome = login(&db, name, password).await;
            (is_busy(outcome), started.elapsed())
        };
        let (known, right, wrong, nobody, registered, changed, reset_done, forced) = tokio::join!(
            login_from(&db, &name, PASSWORD, Some(cookie)),
            timed(&name, PASSWORD),
            timed(&name, "Not-The-Password-42!"),
            timed(&unknown, PASSWORD),
            register(),
            change("Another-Horse-Battery-43!"),
            auth_service::password_reset(
                &db,
                &config,
                &reset,
                "Another-Horse-Battery-43!".to_owned(),
                context(),
            ),
            admin_service::force_password_reset(&db, &config, &admin, user, None),
        );
        for (case, (busy, took)) in [("right", right), ("wrong", wrong), ("nobody", nobody)] {
            assert!(
                busy,
                "{case}: the sign-in must be refused for lack of a slot"
            );
            assert!(
                took >= Duration::from_secs(5) && took < Duration::from_secs(8),
                "{case}: waited {took:?}"
            );
        }
        assert!(is_busy(known), "sign-in from a known device");
        let spent: i64 = redis()
            .await
            .get(format!("ratelimit:login:device:{device}"))
            .await
            .expect("the count reads");
        assert_eq!(spent, 0, "a refusal costs a known device no attempt");
        assert!(is_busy(registered), "register");
        assert!(is_busy(changed), "password change");
        assert!(is_busy(reset_done), "password reset");
        assert!(forced.is_err(), "forced reset");

        // Refused is not failed: nothing counts towards the windows of an
        // identifier. Nine failures and the refusals leave one attempt, which
        // the sign-in below takes.
        drop(held);
        for _ in 0..9 {
            assert!(matches!(
                login(&db, &name, "Not-The-Password-42!").await,
                Err(AuthError::InvalidCredentials)
            ));
        }

        login(&db, &name, PASSWORD)
            .await
            .expect("the same sign-in goes through with a slot");
        assert!(matches!(
            login(&db, &unknown, PASSWORD).await,
            Err(AuthError::InvalidCredentials)
        ));
        register().await.expect("so does the registration");
        // Its link survived the refusal, unspent.
        auth_service::password_reset(
            &db,
            &config,
            &reset,
            "Another-Horse-Battery-43!".to_owned(),
            context(),
        )
        .await
        .expect("and the reset");

        background
            .wait_until(tokio::time::Instant::now() + Duration::from_secs(10))
            .await;
        db.close().await.ok();
    })
    .await;
}

#[tokio::test]
async fn no_avatar_renders_without_a_slot() {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend([0; 32]);

    let held = take_all(&avatar_service::RENDERS).await;
    let refused = avatar_service::render(png.clone()).await;
    assert!(
        matches!(refused, Err(AvatarError::Busy(_))),
        "got {:?}",
        refused.err()
    );

    drop(held);
    let read = avatar_service::render(png).await;
    assert!(
        matches!(read, Err(AvatarError::Undecodable)),
        "got {:?}",
        read.err()
    );
}

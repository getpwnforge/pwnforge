//! The windows of a sign-in, counted by Redis itself: attempts sent together
//! must not all read the count of the first.
//!
//! Needs a real Redis, for the scripts it runs. CI sets REDIS_URL; locally the
//! dev compose exposes one.

use std::net::{IpAddr, Ipv6Addr};

use domain::dto::auth::{LoginRequest, SessionContext};
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use sea_orm::{DatabaseBackend, MockDatabase};
use services::auth_service::{self, AuthError, SignInOrigin};
use services::rate_limit_service::{self, LoginAttempt};
use services::{jwt_service, token_service};
use tokio::task::JoinSet;
use uuid::Uuid;

#[path = "common/config.rs"]
mod config;

async fn connect() -> ConnectionManager {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_owned());
    let client = redis::Client::open(url).expect("REDIS_URL must be a valid Redis URL");
    ConnectionManager::new(client)
        .await
        .expect("a Redis instance must be reachable")
}

/// A network no other test counts on.
fn network() -> IpAddr {
    IpAddr::V6(Ipv6Addr::from(Uuid::new_v4().as_u128()))
}

/// How many of `attempts` sent at once get through.
async fn admitted(name: &str, attempts: Vec<IpAddr>) -> usize {
    let redis = connect().await;
    let mut sent = JoinSet::new();
    for ip in attempts {
        let (mut redis, name) = (redis.clone(), name.to_owned());
        sent.spawn(async move {
            let attempt = rate_limit_service::reserve_login(&mut redis, &name, ip)
                .await
                .expect("Redis must answer");
            matches!(attempt, LoginAttempt::Reserved(_))
        });
    }
    sent.join_all()
        .await
        .into_iter()
        .filter(|admitted| *admitted)
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn attempts_sent_together_share_one_count() {
    let name = format!("lw-{}", Uuid::new_v4().simple());
    let ip = network();
    assert_eq!(admitted(&name, vec![ip; 60]).await, 10, "one network");

    // The fifty refused above counted for nothing: a network that is blocked
    // cannot close the name to the others.
    let others = (0..100).map(|_| network()).collect();
    assert_eq!(admitted(&name, others).await, 40, "every other one");
}

/// Given back, an attempt is one more to make, and never one too many.
#[tokio::test]
async fn a_reservation_given_back_is_worth_one_attempt() {
    let mut redis = connect().await;
    let name = format!("lw-{}", Uuid::new_v4().simple());
    let ip = network();
    let LoginAttempt::Reserved(reservation) =
        rate_limit_service::reserve_login(&mut redis, &name, ip)
            .await
            .expect("Redis must answer")
    else {
        panic!("the first attempt gets through");
    };
    for _ in 0..3 {
        rate_limit_service::release_login(&mut redis, &reservation)
            .await
            .expect("Redis must answer");
    }
    assert_eq!(admitted(&name, vec![ip; 20]).await, 10);
}

/// A made-up cookie costs no query, and does not get past the IP window. The
/// database here answers nothing, so any query is an error.
#[tokio::test]
async fn a_forged_device_reaches_no_database() {
    let mut redis = connect().await;
    let db = MockDatabase::new(DatabaseBackend::Postgres).into_connection();
    let ip = network();
    let IpAddr::V6(address) = ip else {
        unreachable!("an IPv6 network")
    };
    let prefix = Ipv6Addr::from_bits(address.to_bits() & !u128::from(u64::MAX));
    let _: () = redis
        .set_ex(format!("ratelimit:login:ip:{prefix}/64"), 60, 120)
        .await
        .expect("must seed");

    let outcome = auth_service::login(
        &db,
        &mut redis,
        &config::config(),
        LoginRequest {
            username_or_email: "somebody".to_owned(),
            password: "a-long-password-1!".to_owned(),
            turnstile_token: String::new(),
        },
        &jwt_service::EncodingKey::from_secret(&[b'x'; 32]),
        SignInOrigin {
            session: SessionContext {
                user_agent: None,
                ip_address: None,
            },
            client_ip: ip,
            device_cookie: Some(token_service::generate_opaque_token().secret),
        },
    )
    .await;
    assert!(matches!(outcome, Err(AuthError::RateLimited { .. })));
    assert!(db.into_transaction_log().is_empty());
}

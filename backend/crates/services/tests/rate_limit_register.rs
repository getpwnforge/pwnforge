//! Integration tests for the registration rate limit.
//!
//! These talk to a real Redis rather than a mock: `check_window` leans on
//! INCR/EXPIRE/TTL semantics, and a hand-rolled mock would assert our
//! assumptions about Redis instead of Redis itself. CI provides the instance
//! (`REDIS_URL` is set for `cargo test` in ci.yml); locally the dev compose
//! exposes one on the default port.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use services::rate_limit_service::{self, RateLimitDecision};
use uuid::Uuid;

#[path = "common/address.rs"]
mod address;

use address::{fresh_ip, ip_bucket};

/// Mirrors `REGISTER_IP_LIMIT` in rate_limit_service. Kept as a literal so a
/// change to the production limit fails these tests loudly rather than
/// silently re-deriving whatever the new value happens to be.
const REGISTER_IP_LIMIT: u32 = 30;

/// Mirrors `REGISTER_WINDOW_SECS`, same reasoning.
const REGISTER_WINDOW_SECS: u64 = 60 * 60;

async fn connect_redis() -> ConnectionManager {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_owned());
    let client = redis::Client::open(url).expect("REDIS_URL must be a valid Redis URL");

    let mut conn = ConnectionManager::new(client)
        .await
        .expect("a Redis instance must be reachable");

    // The dev compose sets `requirepass`, so a bare `redis://host:port` is
    // refused with NOAUTH. CI's service has no password and works as-is.
    //
    // This has to be a command, not just the constructor above: that one
    // succeeds against a password-protected Redis, since the connection is
    // accepted and only the commands are refused. The guidance below used to
    // hang off the constructor, where it could never fire.
    redis::cmd("PING")
        .query_async::<String>(&mut conn)
        .await
        .expect(
            "Redis must answer PING; if this is NOAUTH the URL needs the \
             password, as REDIS_URL=redis://:$REDIS_PASSWORD@127.0.0.1:6379 \
             (see .env.example)",
        );

    conn
}

/// Positive: a caller under the limit is let through every time.
#[tokio::test]
async fn register_under_the_limit_is_allowed() {
    let mut redis = connect_redis().await;
    let ip = fresh_ip();

    for attempt in 1..=REGISTER_IP_LIMIT {
        let decision = rate_limit_service::check_register_attempt(&mut redis, ip)
            .await
            .expect("the limiter must answer while Redis is up");

        assert!(
            matches!(decision, RateLimitDecision::Allowed),
            "attempt {attempt} of {REGISTER_IP_LIMIT} must be allowed"
        );
    }
}

/// Negative: the attempt past the limit is refused, and carries a retry delay
/// the caller can actually wait on.
#[tokio::test]
async fn register_over_the_limit_is_refused_with_a_retry_delay() {
    let mut redis = connect_redis().await;
    let ip = fresh_ip();

    for _ in 0..REGISTER_IP_LIMIT {
        rate_limit_service::check_register_attempt(&mut redis, ip)
            .await
            .expect("the limiter must answer while Redis is up");
    }

    let decision = rate_limit_service::check_register_attempt(&mut redis, ip)
        .await
        .expect("the limiter must answer while Redis is up");

    let RateLimitDecision::Limited { retry_after_secs } = decision else {
        panic!("attempt {} must be refused", REGISTER_IP_LIMIT + 1);
    };

    // Bounded by the window itself: a delay of zero would tell the client to
    // retry immediately into another refusal, and anything above the window
    // would mean the key outlived its TTL.
    assert!(
        retry_after_secs > 0 && retry_after_secs <= REGISTER_WINDOW_SECS,
        "retry_after_secs must fall within the window, got {retry_after_secs}"
    );
}

/// The limit is per address, not global: one caller exhausting their quota must
/// not lock everyone else out. This is the property that broke in production
/// when every request resolved to the reverse proxy's address.
#[tokio::test]
async fn register_limit_is_scoped_to_one_address() {
    let mut redis = connect_redis().await;
    let exhausted = fresh_ip();
    let untouched = fresh_ip();

    for _ in 0..=REGISTER_IP_LIMIT {
        rate_limit_service::check_register_attempt(&mut redis, exhausted)
            .await
            .expect("the limiter must answer while Redis is up");
    }

    let decision = rate_limit_service::check_register_attempt(&mut redis, untouched)
        .await
        .expect("the limiter must answer while Redis is up");

    assert!(
        matches!(decision, RateLimitDecision::Allowed),
        "a second address must keep its own quota"
    );
}

/// The same host part, or another, in the network of `ip`: what a client with
/// one IPv6 connection picks from at will.
fn neighbour(ip: IpAddr, host: u64) -> IpAddr {
    let IpAddr::V6(address) = ip else {
        panic!("an IPv6 address");
    };
    let network = address.to_bits() & !u128::from(u64::MAX);
    IpAddr::V6(Ipv6Addr::from_bits(network | u128::from(host)))
}

/// Changing address inside one's own /64 buys nothing; the /64 next to it is
/// someone else.
#[tokio::test]
async fn the_addresses_of_one_ipv6_network_share_one_limit() {
    let mut redis = connect_redis().await;
    let ip = fresh_ip();

    for host in 1..=REGISTER_IP_LIMIT {
        let decision =
            rate_limit_service::check_register_attempt(&mut redis, neighbour(ip, host.into()))
                .await
                .expect("the limiter must answer while Redis is up");
        assert!(matches!(decision, RateLimitDecision::Allowed), "{host}");
    }

    let same = rate_limit_service::check_register_attempt(&mut redis, neighbour(ip, u64::MAX))
        .await
        .expect("the limiter must answer while Redis is up");
    assert!(
        matches!(same, RateLimitDecision::Limited { .. }),
        "a new address of the same /64 is the same client"
    );

    let IpAddr::V6(address) = ip else {
        panic!("an IPv6 address");
    };
    let next = IpAddr::V6(Ipv6Addr::from_bits(address.to_bits() ^ (1 << 64)));
    let other = rate_limit_service::check_register_attempt(&mut redis, next)
        .await
        .expect("the limiter must answer while Redis is up");
    assert!(
        matches!(other, RateLimitDecision::Allowed),
        "the /64 next to it is another client"
    );
}

/// `::ffff:a.b.c.d` is `a.b.c.d`: one client, one window, and not the window
/// of every other IPv4 client, whose mapped forms are all in one /64.
#[tokio::test]
async fn an_ipv4_client_has_one_limit_however_it_is_written() {
    let mut redis = connect_redis().await;
    // 240.0.0.0/4 is reserved: no real client's bucket.
    let address = Ipv4Addr::from_bits(0xf000_0000 | (Uuid::now_v7().as_u128() as u32 >> 4));
    let (plain, mapped) = (IpAddr::V4(address), IpAddr::V6(address.to_ipv6_mapped()));

    for _ in 0..2 {
        for ip in [plain, mapped] {
            rate_limit_service::check_register_attempt(&mut redis, ip)
                .await
                .expect("the limiter must answer while Redis is up");
        }
    }

    let counted: Option<u32> = redis
        .get(format!("ratelimit:register:ip:{address}"))
        .await
        .expect("GET must answer");
    assert_eq!(counted, Some(4));
}

/// Every per-IP window counts the /64, under the name written here.
#[tokio::test]
async fn every_ip_window_counts_ipv6_clients_by_network() {
    let mut redis = connect_redis().await;

    macro_rules! counts_the_network {
        ($($check:ident => $prefix:literal),* $(,)?) => {$(
            let ip = fresh_ip();
            for host in 1..=2 {
                rate_limit_service::$check(&mut redis, neighbour(ip, host))
                    .await
                    .expect("the limiter must answer while Redis is up");
            }
            let counted: Option<u32> = redis
                .get(format!("ratelimit:{}:{}", $prefix, ip_bucket(ip)))
                .await
                .expect("GET must answer");
            assert_eq!(counted, Some(2), stringify!($check));
        )*};
    }
    counts_the_network! {
        check_register_attempt => "register:ip",
        check_login_ip => "login:ip",
        check_password_forgot_ip => "forgot:ip",
        check_password_reset => "reset:ip",
        check_email_resend_ip => "resend:ip",
        check_email_verify_ip => "verify:ip",
        check_setup_attempt => "setup:ip",
        check_setup_test_email => "setup:test_email:ip",
        check_setup_validate => "setup:validate:ip",
        check_contact_attempt => "contact:ip",
    }
}

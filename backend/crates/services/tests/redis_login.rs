//! A Redis that refuses the login, or that still reads its data: what stops the
//! start, what is waited for, and what the logs say of it while the process
//! runs. The Redis is a fake one, whose mood each test sets.

use std::time::{Duration, Instant};

use redis::RedisResult;
use services::config::Config;
use services::redis_link::RedisLink;
use test_env::fake_redis::{FakeRedis, Mood};

#[path = "common/config.rs"]
mod config;
#[path = "common/logs.rs"]
mod logs;

use logs::Logs;

const PASSWORD: &str = "canary-6b1f";

async fn start(redis_url: String) -> anyhow::Result<RedisLink> {
    services::connect_redis(&Config {
        redis_url,
        ..config::config()
    })
    .await
}

async fn ping(link: &RedisLink) -> RedisResult<String> {
    redis::cmd("PING").query_async(&mut link.clone()).await
}

/// Until `tries` more connections were opened.
async fn wait_for_tries(redis: &FakeRedis, tries: usize) {
    let seen = redis.connections();
    let tried = async {
        while redis.connections() < seen + tries {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), tried)
        .await
        .expect("the link must go on trying");
}

/// At once, and with what to look at. The first two URLs have no password, and
/// Redis says so to another command for each.
#[tokio::test]
async fn a_refused_login_stops_the_start() {
    for (login, rest) in [
        ("", "/0"),
        ("", "/1"),
        (":canary-6b1f@", "/0"),
        (":canary-6b1f@", "/0?protocol=resp3"),
    ] {
        let redis = FakeRedis::new(Mood::Locked).await;
        let url = format!("redis://{login}{}{rest}", redis.address);
        let asked = Instant::now();
        let Err(error) = start(url).await else {
            panic!("{login}{rest}: it starts");
        };
        assert!(asked.elapsed() < Duration::from_secs(2), "{login}{rest}");
        assert_eq!(redis.connections(), 1, "{login}{rest}");
        // As `main` ends with it.
        let said = format!("{error:?}");
        for name in ["REDIS_PASSWORD", "REDIS_URL"] {
            assert!(said.contains(name), "{login}{rest}: {said}");
        }
        assert!(!said.contains(PASSWORD), "{said}");
    }
}

#[tokio::test]
async fn a_redis_that_reads_its_data_does_not_stop_the_start() {
    let redis = FakeRedis::new(Mood::Loading).await;
    let ready = async {
        wait_for_tries(&redis, 2).await;
        redis.restart(Mood::Ready);
    };
    let (link, ()) = tokio::join!(start(format!("redis://{}/0", redis.address)), ready);
    assert_eq!(ping(&link.expect("ready")).await.expect("open"), "PONG");
}

/// Neither opens the link, and the logs say each once, however many attempts
/// it takes.
#[tokio::test]
async fn a_link_stays_closed_while_redis_refuses_it() {
    let redis = FakeRedis::new(Mood::Ready).await;
    let url = format!("redis://:{PASSWORD}@{}/0", redis.address);
    let link = start(url).await.expect("a link");
    let logs = Logs::capture();

    for mood in [Mood::Locked, Mood::Loading] {
        redis.restart(mood);
        assert!(ping(&link).await.is_err());
        for _ in 0..3 {
            wait_for_tries(&redis, 1).await;
            assert!(ping(&link).await.is_err());
        }
    }
    let said = logs.text();
    assert_eq!(said.matches("redis is gone, going on").count(), 1, "{said}");
    assert_eq!(said.matches("cannot be used again").count(), 2, "{said}");
    assert_eq!(said.matches("REDIS_PASSWORD").count(), 1, "{said}");
    assert_eq!(said.matches("loading the dataset").count(), 1, "{said}");
    assert!(!said.contains("redis is back"), "{said}");

    redis.restart(Mood::Ready);
    let back = async {
        while ping(&link).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), back)
        .await
        .expect("Redis must be found again");
    let said = logs.text();
    assert_eq!(said.matches("redis is back").count(), 1, "{said}");
    assert_eq!(said.matches("cannot be used again").count(), 2, "{said}");
    assert!(!said.contains(PASSWORD), "{said}");
}

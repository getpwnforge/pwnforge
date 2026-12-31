//! The real binary, given a Redis that refuses its login: it does not listen.
//! It would serve every request, with none of the limits that let through when
//! Redis does not count.

use test_env::fake_redis::{FakeRedis, Mood};

#[path = "common/server.rs"]
mod server;

use server::{LISTENING, until};

const FLAG_KEY: &str = "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588";

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_redis_login_does_not_start() {
    for login in ["", ":canary-6b1f@"] {
        let redis = FakeRedis::new(Mood::Locked).await;
        let mut server = server::start(&[
            ("DATABASE_URL", &test_env::database_url()),
            ("REDIS_URL", &format!("redis://{login}{}/0", redis.address)),
            ("PWNFORGE_FLAG_KEY", FLAG_KEY),
        ]);
        let (listening, said) = until(&mut server, LISTENING);
        assert!(!listening, "it listens: {said}");
        assert!(!server.wait().expect("it stopped").success());
        for name in ["REDIS_PASSWORD", "REDIS_URL"] {
            assert!(said.contains(name), "{said}");
        }
        assert!(!said.contains("canary-6b1f"), "{said}");
        assert_eq!(redis.connections(), 1, "it tried again: {said}");
    }
}

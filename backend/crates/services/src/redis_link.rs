// backend/crates/services/src/redis_link.rs

//! The one way to Redis, and how long it may keep a request.
//!
//! Nothing here holds data that would be missed: Redis has the rate limits and
//! a cache. So a request never waits long for it, and not once per command. The
//! first command that Redis does not answer within `PATIENCE` closes the link,
//! and from then on every command fails at once, while a task of its own
//! connects again. A request waits a second time only if Redis comes back and
//! goes again under it. What a failure means is each caller's to say: see
//! docs/security-invariants.md.
//!
//! The connection manager of `redis` does not do this. While it reconnects,
//! each command waits for the attempts under way: a sign-in sends five, one
//! after the other. A bound short enough for five would refuse a Redis that is
//! only slow, whose connection takes several round trips.
//!
//! No command that waits on purpose goes through here, `BLPOP` or a
//! subscription for one: it would close the link for everyone.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use redis::aio::{ConnectionLike, MultiplexedConnection};
use redis::{
    AsyncConnectionConfig, Client, Cmd, ErrorKind, Pipeline, RedisError, RedisFuture, RedisResult,
    Value,
};

use crate::log_error::brief;

/// How long a command waits for its answer. Past it, Redis is taken for gone,
/// so it is well above what a slow one takes, and a request that finds out
/// stays under two seconds.
const PATIENCE: Duration = Duration::from_secs(1);

/// How long one attempt to connect may take, the lookup of the name and the
/// password included. The `PING` that follows has `PATIENCE`. No request waits
/// for either.
const CONNECTING: Duration = Duration::from_secs(5);

/// Between two attempts.
const PAUSE: Duration = Duration::from_millis(500);

/// What to look at when Redis refuses the login. Names, never a value.
const LOGIN_REFUSED: &str = "Redis refuses the login: REDIS_URL must carry the password of this \
                             Redis, which is REDIS_PASSWORD under Docker Compose";

/// A connection to Redis, shared by its clones, that opens itself again.
#[derive(Clone)]
pub struct RedisLink(Arc<Shared>);

struct Shared {
    client: Client,
    state: Mutex<State>,
}

enum State {
    /// The connection, and its number: a command sent on a former one says
    /// nothing of this one when it fails.
    Open(MultiplexedConnection, u64),
    /// Closed, and being opened again.
    Closed(u64),
}

impl RedisLink {
    /// Connects, in one attempt.
    pub async fn new(client: Client) -> RedisResult<Self> {
        let connection = connect(&client).await?;
        Ok(Self(Arc::new(Shared {
            client,
            state: Mutex::new(State::Open(connection, 0)),
        })))
    }

    /// `new`, tried again for as long as `within`: at startup, Redis may
    /// come after us, or still be reading its data.
    ///
    /// A login Redis refuses is not tried again.
    pub(crate) async fn within(client: &Client, within: Duration) -> RedisResult<Self> {
        let started = Instant::now();
        loop {
            let error = match Self::new(client.clone()).await {
                Ok(link) => return Ok(link),
                Err(error) => error,
            };
            let hopeless = refuses_login(&error) || error.kind() == ErrorKind::InvalidClientConfig;
            if hopeless || started.elapsed() + PAUSE >= within {
                return Err(error);
            }
            tracing::warn!(error = %brief(&error), "redis is not ready yet, trying again");
            tokio::time::sleep(PAUSE).await;
        }
    }

    fn open(&self) -> RedisResult<(MultiplexedConnection, u64)> {
        match &*self.0.state() {
            State::Open(connection, number) => Ok((connection.clone(), *number)),
            State::Closed(_) => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "redis is gone, and the link to it is not open again yet",
            )
            .into()),
        }
    }

    /// Closes the link when `result`, had on the connection `number`, says that
    /// Redis is gone. An error it answers with, about a command or a key, does
    /// not: it comes as a `Value`, and never gets here as an error.
    fn judge<T>(&self, number: u64, result: RedisResult<T>) -> RedisResult<T> {
        if let Err(error) = &result
            && (error.is_io_error() || error.is_unrecoverable_error())
        {
            self.close(number, error);
        }
        result
    }

    fn close(&self, number: u64, error: &RedisError) {
        let mut state = self.0.state();
        if !matches!(*state, State::Open(_, open) if open == number) {
            return;
        }
        *state = State::Closed(number);
        drop(state);
        tracing::error!(error = %brief(error), "redis is gone, going on without it");
        tokio::spawn(reopen(Arc::downgrade(&self.0), Instant::now()));
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Connects until it can, or until nobody holds the link any more. Says what
/// prevents it once, not at each attempt, and again when that changes.
async fn reopen(link: Weak<Shared>, closed_at: Instant) {
    let mut told = String::new();
    loop {
        let Some(shared) = link.upgrade() else {
            return;
        };
        match connect(&shared.client).await {
            Ok(connection) => {
                let mut state = shared.state();
                let (State::Open(_, number) | State::Closed(number)) = *state;
                *state = State::Open(connection, number + 1);
                drop(state);
                tracing::info!(after_ms = closed_at.elapsed().as_millis(), "redis is back");
                return;
            }
            Err(error) => {
                let cause = cause(&error);
                if cause != told {
                    tracing::error!(%cause, "redis cannot be used again yet, still trying");
                    told = cause;
                }
            }
        }
        drop(shared);
        tokio::time::sleep(PAUSE).await;
    }
}

/// A connection that Redis answers on. To connect is not enough: the library
/// reports a success on a Redis that wants a password it was not given, or that
/// is still reading its data, where every command then fails.
async fn connect(client: &Client) -> RedisResult<MultiplexedConnection> {
    let config = AsyncConnectionConfig::new()
        .set_connection_timeout(Some(CONNECTING))
        .set_response_timeout(Some(PATIENCE));
    let mut connection = client
        .get_multiplexed_async_connection_with_config(&config)
        .await?;
    let _: () = redis::cmd("PING").query_async(&mut connection).await?;
    Ok(connection)
}

/// Why Redis cannot be used, for the logs and for who starts the process: the
/// message of `error` and, for a refused login, what to look at.
pub(crate) fn cause(error: &RedisError) -> String {
    if refuses_login(error) {
        format!("{LOGIN_REFUSED} ({})", brief(error))
    } else {
        brief(error).to_string()
    }
}

/// Whether Redis wants a password it was not given, or not the one it was.
fn refuses_login(error: &RedisError) -> bool {
    error.kind() == ErrorKind::AuthenticationFailed
        || matches!(error.code(), Some("NOAUTH" | "WRONGPASS"))
        // `NOAUTH` again, answered to the `SELECT` of a database other than 0:
        // the library keeps its text and not its code.
        || error.detail() == Some("Authentication required.")
}

impl ConnectionLike for RedisLink {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a Cmd) -> RedisFuture<'a, Value> {
        Box::pin(async move {
            let (mut connection, number) = self.open()?;
            self.judge(number, connection.req_packed_command(cmd).await)
        })
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a Pipeline,
        offset: usize,
        count: usize,
    ) -> RedisFuture<'a, Vec<Value>> {
        Box::pin(async move {
            let (mut connection, number) = self.open()?;
            let answers = connection.req_packed_commands(pipeline, offset, count);
            self.judge(number, answers.await)
        })
    }

    fn get_db(&self) -> i64 {
        self.0.client.get_connection_info().redis_settings().db()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redis::AsyncCommands;
    use test_env::fake_redis::{FakeRedis, Mood};
    use test_env::redis_door::RedisDoor;
    use uuid::Uuid;

    fn client(door: &RedisDoor) -> Client {
        Client::open(door.url.as_str()).expect("a Redis URL")
    }

    async fn through(door: &RedisDoor) -> RedisLink {
        RedisLink::new(client(door)).await.expect("a link")
    }

    async fn ping(link: &RedisLink) -> RedisResult<String> {
        redis::cmd("PING").query_async(&mut link.clone()).await
    }

    fn is_open(link: &RedisLink) -> bool {
        link.open().is_ok()
    }

    async fn back(link: &RedisLink) {
        let answered = async {
            while ping(link).await.is_err() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(8), answered)
            .await
            .expect("Redis must be found again");
    }

    /// One command waits, whatever is sent after it or beside it.
    #[tokio::test]
    async fn a_frozen_redis_costs_a_single_wait() {
        let door = RedisDoor::new().await;
        let link = through(&door).await;
        door.freeze();

        let asked = Instant::now();
        let mut beside = tokio::task::JoinSet::new();
        for _ in 0..80 {
            let link = link.clone();
            beside.spawn(async move { ping(&link).await.is_err() });
        }
        assert!(ping(&link).await.is_err());
        assert!(asked.elapsed() >= PATIENCE, "{:?}", asked.elapsed());
        assert!(beside.join_all().await.into_iter().all(|failed| failed));
        for _ in 0..10 {
            assert!(ping(&link).await.is_err());
        }
        let waited = asked.elapsed();
        assert!(waited < PATIENCE + Duration::from_millis(500), "{waited:?}");
    }

    #[tokio::test]
    async fn a_closed_redis_costs_no_wait() {
        let door = RedisDoor::new().await;
        let link = through(&door).await;
        door.close();
        let asked = Instant::now();
        for _ in 0..10 {
            assert!(ping(&link).await.is_err());
        }
        let waited = asked.elapsed();
        assert!(waited < Duration::from_millis(500), "{waited:?}");
    }

    /// The same link, whether the connection was lost or only held up.
    #[tokio::test]
    async fn redis_is_found_again_when_it_is_back() {
        let door = RedisDoor::new().await;
        let link = through(&door).await;
        for leave in [RedisDoor::close, RedisDoor::freeze] {
            leave(&door);
            assert!(ping(&link).await.is_err());
            // Longer than an attempt to connect waits between two.
            tokio::time::sleep(PAUSE * 2).await;
            assert!(!is_open(&link));
            door.open();
            back(&link).await;
            assert_eq!(ping(&link).await.expect("answered"), "PONG");
        }
    }

    /// Slow is not gone: nothing fails, the link stays the same one, and a
    /// Redis that was gone is found again although it answers slowly.
    #[tokio::test]
    async fn a_slow_redis_is_not_a_redis_that_is_gone() {
        let slow = [100, 300].map(|millis| async move {
            let door = RedisDoor::new().await;
            door.slow(Duration::from_millis(millis));
            let link = through(&door).await;
            for _ in 0..8 {
                assert_eq!(ping(&link).await.expect("answered"), "PONG", "{millis} ms");
            }
            assert!(matches!(*link.0.state(), State::Open(_, 0)));
            door.close();
            assert!(ping(&link).await.is_err());
            door.open();
            back(&link).await;
        });
        let [a, b] = slow;
        tokio::join!(a, b);
    }

    /// An answer that is an error is still an answer.
    #[tokio::test]
    async fn an_error_about_a_key_does_not_close_the_link() {
        let door = RedisDoor::new().await;
        let mut link = through(&door).await;
        let key = format!("test:link:{}", Uuid::now_v7());
        let _: () = link.set_ex(&key, "text", 60).await.expect("written");
        assert!(link.incr::<_, _, i64>(&key, 1).await.is_err());
        assert!(matches!(*link.0.state(), State::Open(_, 0)));
        assert_eq!(ping(&link).await.expect("answered"), "PONG");
    }

    /// A command that fails late, on a connection already replaced, does not
    /// close the new one.
    #[tokio::test]
    async fn a_former_connection_says_nothing_of_the_new_one() {
        let door = RedisDoor::new().await;
        let link = through(&door).await;
        let late = || RedisError::from(std::io::Error::from(std::io::ErrorKind::TimedOut));
        link.close(0, &late());
        back(&link).await;
        link.close(0, &late());
        assert!(matches!(*link.0.state(), State::Open(_, 1)));
    }

    #[tokio::test]
    async fn starting_waits_for_redis_but_not_for_ever() {
        let door = RedisDoor::new().await;
        door.close();
        let opening = async {
            tokio::time::sleep(PAUSE * 3).await;
            door.open();
        };
        let client = client(&door);
        let (started, ()) =
            tokio::join!(RedisLink::within(&client, Duration::from_secs(10)), opening);
        assert!(is_open(&started.expect("Redis came in time")));

        door.close();
        let asked = Instant::now();
        assert!(RedisLink::within(&client, PAUSE * 3).await.is_err());
        assert!(asked.elapsed() < PAUSE * 4, "{:?}", asked.elapsed());
    }

    /// Connected to, and of no use yet: the start waits, for as long as for a
    /// Redis that is not there.
    #[tokio::test]
    async fn starting_waits_for_redis_to_read_its_data() {
        let redis = FakeRedis::new(Mood::Loading).await;
        let client = Client::open(format!("redis://{}", redis.address)).expect("a URL");
        let ready = async {
            tokio::time::sleep(PAUSE * 3).await;
            redis.restart(Mood::Ready);
        };
        let (started, ()) =
            tokio::join!(RedisLink::within(&client, Duration::from_secs(10)), ready);
        assert!(is_open(&started.expect("Redis was ready in time")));

        redis.restart(Mood::Loading);
        let asked = Instant::now();
        assert!(RedisLink::within(&client, PAUSE * 3).await.is_err());
        assert!(asked.elapsed() > PAUSE, "{:?}", asked.elapsed());
        assert!(asked.elapsed() < PAUSE * 4, "{:?}", asked.elapsed());
    }

    /// Once the last clone is dropped, nothing goes on connecting.
    #[tokio::test]
    async fn a_link_nobody_holds_is_not_opened_again() {
        let door = RedisDoor::new().await;
        let link = through(&door).await;
        door.close();
        assert!(ping(&link).await.is_err());
        // Between two attempts.
        tokio::time::sleep(PAUSE / 2).await;
        let held = Arc::downgrade(&link.0);
        drop(link);
        tokio::time::sleep(PAUSE * 2).await;
        assert!(held.upgrade().is_none());
    }
}

// backend/crates/test-env/src/redis_door.rs

//! A way to the test Redis that can be slow, freeze or close, for one test
//! alone: the Redis itself is shared, and must not be stopped.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

pub struct RedisDoor {
    state: watch::Sender<State>,
    /// What to connect to instead of `redis_url()`.
    pub url: String,
}

#[derive(Clone, Copy)]
struct State {
    way: Way,
    /// Added to every answer, and to the opening of a connection.
    latency: Duration,
    /// The answers left before the door closes by itself.
    answers: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Open,
    /// Connections are taken and nothing passes, as in a paused container.
    Frozen,
    /// Connections are dropped at once.
    Closed,
}

impl RedisDoor {
    pub async fn new() -> Self {
        let url = super::redis_url();
        let (scheme, rest) = url.split_once("://").expect("a URL");
        let (login, rest) = rest.rsplit_once('@').unwrap_or(("", rest));
        let (address, database) = rest.split_once('/').unwrap_or((rest, "0"));
        let door = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let port = door.local_addr().expect("bound").port();
        let (state, seen) = watch::channel(State {
            way: Way::Open,
            latency: Duration::ZERO,
            answers: None,
        });
        tokio::spawn(serve(door, address.to_owned(), state.clone(), seen));
        Self {
            state,
            url: format!("{scheme}://{login}@127.0.0.1:{port}/{database}"),
        }
    }

    pub fn open(&self) {
        self.state.send_modify(|state| {
            state.way = Way::Open;
            state.answers = None;
        });
    }

    pub fn freeze(&self) {
        self.state.send_modify(|state| state.way = Way::Frozen);
    }

    pub fn close(&self) {
        self.state.send_modify(|state| state.way = Way::Closed);
    }

    /// Closes the door once `answers` more have passed.
    pub fn close_after(&self, answers: usize) {
        self.state
            .send_modify(|state| state.answers = Some(answers));
    }

    pub fn slow(&self, latency: Duration) {
        self.state.send_modify(|state| state.latency = latency);
    }
}

/// Until the runtime of the test ends.
async fn serve(
    door: TcpListener,
    redis: String,
    state: watch::Sender<State>,
    seen: watch::Receiver<State>,
) {
    loop {
        let (near, _) = door.accept().await.expect("a connection");
        if seen.borrow().way == Way::Closed {
            continue;
        }
        tokio::spawn(pass(near, redis.clone(), state.clone(), seen.clone()));
    }
}

async fn pass(
    near: TcpStream,
    redis: String,
    state: watch::Sender<State>,
    mut seen: watch::Receiver<State>,
) {
    let far = TcpStream::connect(redis).await.expect("the test Redis");
    let (mut from_client, mut to_client) = near.into_split();
    let (mut from_redis, mut to_redis) = far.into_split();
    let latency = seen.borrow().latency;
    tokio::time::sleep(latency).await;

    let mut closed = seen.clone();
    let mut asking = seen.clone();
    let there = async {
        let mut bytes = vec![0; 64 * 1024];
        while let Ok(read @ 1..) = from_client.read(&mut bytes).await {
            opened(&mut asking).await;
            if to_redis.write_all(&bytes[..read]).await.is_err() {
                return;
            }
        }
    };
    let back = async {
        let mut bytes = vec![0; 64 * 1024];
        while let Ok(read @ 1..) = from_redis.read(&mut bytes).await {
            let latency = seen.borrow().latency;
            tokio::time::sleep(latency).await;
            opened(&mut seen).await;
            if to_client.write_all(&bytes[..read]).await.is_err() {
                return;
            }
            state.send_if_modified(|state| {
                let Some(answers) = &mut state.answers else {
                    return false;
                };
                *answers = answers.saturating_sub(1);
                if *answers == 0 {
                    state.way = Way::Closed;
                }
                true
            });
        }
    };
    tokio::select! {
        () = there => {}
        () = back => {}
        _ = closed.wait_for(|state| state.way == Way::Closed) => {}
    }
}

async fn opened(seen: &mut watch::Receiver<State>) {
    // An error is a door that is gone: nothing more to wait for.
    let _ = seen.wait_for(|state| state.way != Way::Frozen).await;
}

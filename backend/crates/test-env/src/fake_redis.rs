// backend/crates/test-env/src/fake_redis.rs

//! A Redis that knows how to be connected to, and nothing else: for what the
//! test Redis cannot be made to answer. That one is shared, and has a password
//! under `make test-backend` and none in the CI.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

pub struct FakeRedis {
    mood: watch::Sender<Mood>,
    connections: Arc<AtomicUsize>,
    /// `127.0.0.1:port`, for the URL that the test writes.
    pub address: String,
}

#[derive(Clone, Copy)]
pub enum Mood {
    Ready,
    /// Has a password, which is not the one it is given.
    Locked,
    /// Is reading its data: a login passes, and nothing after it.
    Loading,
}

impl FakeRedis {
    pub async fn new(mood: Mood) -> Self {
        let server = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = server.local_addr().expect("bound").to_string();
        let (mood, seen) = watch::channel(mood);
        let connections = Arc::new(AtomicUsize::new(0));
        tokio::spawn(serve(server, seen, Arc::clone(&connections)));
        Self {
            mood,
            connections,
            address,
        }
    }

    /// Drops every connection, and answers the next ones as `mood` says.
    pub fn restart(&self, mood: Mood) {
        self.mood.send_replace(mood);
    }

    /// How many were opened since the start.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

/// Until the runtime of the test ends.
async fn serve(server: TcpListener, mood: watch::Receiver<Mood>, connections: Arc<AtomicUsize>) {
    loop {
        let (client, _) = server.accept().await.expect("a connection");
        connections.fetch_add(1, Ordering::SeqCst);
        let mut seen = mood.clone();
        let now = *seen.borrow_and_update();
        tokio::spawn(async move {
            tokio::select! {
                () = answer(client, now) => {}
                _ = seen.changed() => {}
            }
        });
    }
}

async fn answer(mut client: TcpStream, mood: Mood) {
    let mut bytes = vec![0; 4096];
    while let Ok(read @ 1..) = client.read(&mut bytes).await {
        // A command is `*<words>`, then `$<length>` and the word for each.
        let asked = String::from_utf8_lossy(&bytes[..read]);
        let mut lines = asked.split("\r\n");
        let mut answers = String::new();
        while let Some(line) = lines.next() {
            if line.starts_with('*') {
                let name = lines.nth(1).unwrap_or_default();
                answers.push_str(said(mood, name));
                answers.push_str("\r\n");
            }
        }
        if client.write_all(answers.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// Word for word what Redis 7 answers.
fn said(mood: Mood, command: &str) -> &'static str {
    match (mood, command) {
        (Mood::Locked, "AUTH" | "HELLO") => {
            "-WRONGPASS invalid username-password pair or user is disabled."
        }
        (Mood::Locked, _) => "-NOAUTH Authentication required.",
        (Mood::Loading, "PING") => "-LOADING Redis is loading the dataset in memory",
        (Mood::Ready, "PING") => "+PONG",
        (Mood::Ready | Mood::Loading, _) => "+OK",
    }
}

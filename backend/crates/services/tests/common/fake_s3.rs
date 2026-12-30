//! An object store that lists, answers for and deletes objects of any date,
//! which a real one does not let a test choose. Path-style, one request a
//! connection, no signature checked.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, SecondsFormat, Utc};

#[derive(Default)]
pub struct State {
    /// By key: the size and the date.
    pub objects: BTreeMap<String, (i64, DateTime<Utc>)>,
    /// Keys the listing leaves out, as one that lags would.
    pub unlisted: Vec<String>,
    /// Lists the last page first.
    pub backwards: bool,
    /// Keys it refuses to delete.
    pub kept: Vec<String>,
    /// Runs before a `HEAD` is answered.
    pub on_head: Option<Box<dyn Fn() + Send>>,
}

pub struct FakeS3 {
    pub endpoint: String,
    state: Arc<Mutex<State>>,
}

impl FakeS3 {
    /// Lists `page` objects at a time.
    pub fn start(page: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let endpoint = format!("http://{}", listener.local_addr().expect("an address"));
        let state = Arc::<Mutex<State>>::default();
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = answer(stream, &shared, page);
            }
        });
        Self { endpoint, state }
    }

    pub fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().expect("the store"));
    }

    pub fn put(&self, key: &str, bytes: i64, age: Duration) {
        let object = (bytes, Utc::now() - age);
        self.change(|state| {
            state.objects.insert(key.to_owned(), object);
        });
    }

    pub fn remove(&self, key: &str) {
        self.change(|state| {
            state.objects.remove(key);
        });
    }

    pub fn keys(&self) -> Vec<String> {
        let state = self.state.lock().expect("the store");
        state.objects.keys().cloned().collect()
    }
}

fn answer(mut stream: TcpStream, state: &Mutex<State>, page: usize) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        line.clear();
    }

    let mut parts = request.split(' ');
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let key = path.trim_start_matches('/').split_once('/');
    let key = key.map_or("", |(_, key)| key);
    let mut state = state.lock().expect("the store");
    if let ("HEAD", Some(first)) = (method, &state.on_head) {
        first();
    }
    let (status, body) = match method {
        "GET" => ("200 OK", listing(&state, query, page)),
        "HEAD" if state.objects.contains_key(key) => ("200 OK", String::new()),
        "HEAD" => ("404 Not Found", String::new()),
        "DELETE" if state.kept.iter().any(|kept| kept == key) => ("403 Forbidden", String::new()),
        "DELETE" => {
            state.objects.remove(key);
            ("204 No Content", String::new())
        }
        _ => ("501 Not Implemented", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The token is the number of the page.
fn listing(state: &State, query: &str, page: usize) -> String {
    let at: usize = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("continuation-token="))
        .map_or(0, |token| token.parse().expect("a token of ours"));
    let mut listed: Vec<_> = state
        .objects
        .iter()
        .filter(|(key, _)| !state.unlisted.contains(key))
        .collect();
    if state.backwards {
        listed.reverse();
    }
    let more = listed.len() > (at + 1) * page;
    let mut body = format!("<ListBucketResult><IsTruncated>{more}</IsTruncated>");
    if more {
        body += &format!("<NextContinuationToken>{}</NextContinuationToken>", at + 1);
    }
    for (key, (size, date)) in listed.into_iter().skip(at * page).take(page) {
        let date = date.to_rfc3339_opts(SecondsFormat::Millis, true);
        body += &format!(
            "<Contents><Key>{key}</Key><LastModified>{date}</LastModified><Size>{size}</Size>\
             </Contents>"
        );
    }
    body + "</ListBucketResult>"
}

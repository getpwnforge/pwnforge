//! The real binary, run by a test.
//!
//! Included with `#[path]` by the tests that use it.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Long enough for a slow machine: the binary answers in about a second.
const PATIENCE: Duration = Duration::from_secs(60);

/// Killed when the test ends, a failed assertion included.
pub struct Server(Child);

impl Server {
    /// Once it has stopped.
    pub fn wait(&mut self) -> std::io::Result<ExitStatus> {
        self.0.wait()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts the binary with this environment, what every test needs beside it and
/// no other, from a directory `.env` is not found from, on a port the system
/// picks.
pub fn start(environment: &[(&str, &str)]) -> Server {
    let storage = test_env::object_storage();
    Server(
        Command::new(env!("CARGO_BIN_EXE_api"))
            .env_clear()
            .current_dir(std::env::temp_dir())
            .env("BACKEND_ENV", "production")
            .env("PORT", "0")
            .env("PUBLIC_URL", "http://localhost")
            .env("CORS_ORIGIN", "http://localhost")
            .env("JWT_SECRET", "x".repeat(64))
            .env("EMAIL_BACKEND", "console")
            .env("PWNFORGE_S3_ENDPOINT", storage.endpoint)
            .env("PWNFORGE_S3_REGION", storage.region)
            .env("PWNFORGE_S3_FORCE_PATH_STYLE", "true")
            .env("PWNFORGE_S3_ACCESS_KEY_ID", storage.access_key_id)
            .env("PWNFORGE_S3_SECRET_ACCESS_KEY", storage.secret_access_key)
            .env("PWNFORGE_S3_BUCKET_ATTACHMENTS", storage.bucket_attachments)
            .env("PWNFORGE_S3_BUCKET_AVATARS", storage.bucket_avatars)
            .envs(environment.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the server must run"),
    )
}

/// What the server says until all of `awaited` is said (`true`), in any order,
/// or until it stops (`false`).
pub fn until(server: &mut Server, awaited: &'static [&str]) -> (bool, String) {
    let stdout = server.0.stdout.take().expect("piped");
    let mut stderr = server.0.stderr.take().expect("piped");
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut said = String::new();
        for line in BufReader::new(stdout).lines() {
            let line = line.expect("the log is text");
            said.push_str(&line);
            said.push('\n');
            if awaited.iter().all(|text| said.contains(text)) {
                let _ = send.send((true, said));
                return;
            }
        }
        // Its output is closed: it stopped, and stderr says why.
        stderr.read_to_string(&mut said).expect("the error is text");
        let _ = send.send((false, said));
    });
    receive
        .recv_timeout(PATIENCE)
        .expect("the server must say it or stop")
}

pub const LISTENING: &[&str] = &["listening on"];

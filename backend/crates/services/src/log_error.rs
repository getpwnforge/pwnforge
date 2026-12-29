//! What of an error goes to the logs: its nature, never a text that came from
//! a client or from another service.
//!
//! The `Debug` of an error is no such thing. PostgreSQL quotes the row it
//! refused (`Key (email)=(ada@example.test) already exists`), a mail server
//! the address it does not know, an HTTP client the URL it called. So the logs
//! take [`brief`], and `tests/log_fields.rs` refuses an error logged raw.

use std::error::Error;
use std::fmt;

use jsonwebtoken::{Algorithm, EncodingKey, crypto};
use sea_orm::RuntimeErr;

use crate::config::Config;
use crate::token_service::derive_key;

/// `err` as the logs may hold it, on one line. For the database, a mail
/// server or an HTTP call: the code of the failure. For any other error: its
/// message and those of its causes.
pub fn brief<'a>(err: &'a (dyn Error + 'static)) -> Brief<'a> {
    Brief(err)
}

pub struct Brief<'a>(&'a (dyn Error + 'static));

impl fmt::Display for Brief<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let foreign = causes(self.0).find_map(|err| Some((err.to_string(), nature_of(err)?)));
        let mut line = String::new();
        for err in causes(self.0) {
            let message = err.to_string();
            if let Some((said, nature)) = &foreign {
                // This error repeats what the other service said, or is it.
                if message.contains(said.as_str()) {
                    append(&mut line, nature);
                    break;
                }
            }
            append(&mut line, &message);
        }

        f.write_str(&line)
    }
}

/// Only for the logs: see `pseudonym`.
const PSEUDONYM_KEY: &str = "pwnforge logs: pseudonym";

/// Stands for `value` in the logs: the same value gives the same pseudonym, so
/// that repeated attempts can be told, while a guess cannot be checked against
/// the logs without the instance's secret, as it could against a plain digest.
pub(crate) fn pseudonym(config: &Config, value: &str) -> String {
    let signed = derive_key(config, PSEUDONYM_KEY).and_then(|key| {
        crypto::sign(
            value.as_bytes(),
            &EncodingKey::from_secret(key.as_bytes()),
            Algorithm::HS256,
        )
    });
    match signed {
        // 96 bits, in base64url.
        Ok(mut signed) => {
            signed.truncate(16);
            signed
        }
        Err(_) => "-".to_owned(),
    }
}

fn causes<'a>(err: &'a (dyn Error + 'static)) -> impl Iterator<Item = &'a (dyn Error + 'static)> {
    std::iter::successors(Some(err), |&err| err.source())
}

/// Adds a message, unless the ones before already say it: an error often
/// prints its cause.
fn append(line: &mut String, message: &str) {
    // One line whatever the message holds.
    let message = message.replace(char::is_control, " ");
    if line.contains(&message) {
        return;
    }
    if !line.is_empty() {
        line.push_str(": ");
    }
    line.push_str(&message);
}

/// The nature of an error whose message can quote what it was given. `None`
/// for any other.
fn nature_of(err: &(dyn Error + 'static)) -> Option<String> {
    if let Some(RuntimeErr::SqlxError(err)) = err.downcast_ref::<RuntimeErr>() {
        let refusal = err.as_database_error()?;
        let mut nature = "the database refused the query".to_owned();
        if let Some(code) = refusal.code() {
            nature.push_str(&format!(", SQLSTATE {code}"));
        }
        if let Some(constraint) = refusal.constraint() {
            nature.push_str(&format!(", constraint {constraint}"));
        }
        return Some(nature);
    }

    if let Some(err) = err.downcast_ref::<lettre::transport::smtp::Error>() {
        return match err.status() {
            Some(code) => Some(format!("the mail server answered {code}")),
            None if err.is_response() => Some("unreadable answer from the mail server".to_owned()),
            // Unreachable, or refused by lettre itself: nothing was said.
            None => None,
        };
    }

    let err = err.downcast_ref::<reqwest::Error>()?;
    Some(match err.status() {
        Some(status) => format!("HTTP {}", status.as_u16()),
        None if err.is_timeout() => "the HTTP request timed out".to_owned(),
        None if err.is_connect() => "the HTTP connection failed".to_owned(),
        None => "the HTTP request failed".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use thiserror::Error;

    #[derive(Debug, Error)]
    enum Outer {
        #[error("storing the file failed")]
        Opaque(#[from] Inner),
        #[error(transparent)]
        Transparent(Inner),
        #[error("wrapped: {0}")]
        Quoting(#[source] Inner),
    }

    #[derive(Debug, Error)]
    #[error("the disk is\nfull")]
    struct Inner;

    /// An error of ours is told with its causes, each once, on one line.
    #[test]
    fn an_error_is_told_with_its_causes() {
        for (err, told) in [
            (
                Outer::Opaque(Inner),
                "storing the file failed: the disk is full",
            ),
            (Outer::Transparent(Inner), "the disk is full"),
            (Outer::Quoting(Inner), "wrapped: the disk is full"),
        ] {
            assert_eq!(brief(&err).to_string(), told);
        }
    }

    /// The URL of a call is not in the line: it can hold part of a secret.
    #[tokio::test]
    async fn an_http_failure_is_told_without_its_url() {
        // Port 9 of the loopback: refused, or unreachable.
        let err = reqwest::Client::new()
            .get("http://127.0.0.1:9/range/CAFE5")
            .timeout(std::time::Duration::from_secs(1))
            .send()
            .await
            .expect_err("nobody listens there");
        assert!(err.to_string().contains("CAFE5"), "what is left out: {err}");
        let told = brief(&err).to_string();
        assert!(!told.contains("CAFE5"), "{told}");
        assert!(told.starts_with("the HTTP "), "{told}");
    }
}

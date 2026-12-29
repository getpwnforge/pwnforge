// crates/services/src/password_service.rs
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::Rng;
use sha1::{Digest, Sha1};
use std::sync::OnceLock;
use std::time::Duration;
use thiserror::Error;

use crate::work_slots::{Busy, WorkSlots};

const API_URL: &str = "https://api.pwnedpasswords.com/range";
const TIMEOUT: Duration = Duration::from_secs(3);

// OWASP recommends the following parameters for Argon2id:
// - Memory cost: 19 MiB
// - Iteration count: 2
// - Parallelism: 1
const ARGON2_MEMORY_COST: u32 = 19 * 1024; // 19 MiB
const ARGON2_ITERATIONS: u32 = 2;
const ARGON2_PARALLELISM: u32 = 1;
const OUTPUT_HASH_LENGTH: usize = 32; // 32 bytes

/// Every Argon2 computation of the process, whatever asks for it: each one
/// fills 19 MiB (see `work_slots` for the budget they share).
///
/// The wait is short of the request's own 30 seconds, twice over for a
/// password change, which verifies then hashes.
pub static HASHES: WorkSlots = WorkSlots::new(4, Duration::from_secs(5));

/// Errors that can occur during password hashing and verification.
#[derive(Debug, Error)]
pub enum PasswordError {
    #[error("password hashing failed: {0}")]
    Hashing(#[from] argon2::password_hash::Error),

    #[error(transparent)]
    Phc(#[from] argon2::password_hash::phc::Error),

    #[error("password task failed to complete")]
    Join(#[from] tokio::task::JoinError),

    /// Too many hashes under way. The same answer whatever the password and
    /// whoever the account: nothing was computed.
    #[error(transparent)]
    Busy(#[from] Busy),
}

#[derive(Debug, Error)]
pub enum HibpError {
    #[error("network error: {0}")]
    Network(reqwest::Error),
}

impl From<reqwest::Error> for HibpError {
    /// Without its URL, which ends with the start of the password's digest.
    fn from(err: reqwest::Error) -> Self {
        Self::Network(err.without_url())
    }
}

/// Returns a reference to a static Argon2 instance with the recommended parameters.
fn hasher() -> &'static Argon2<'static> {
    static HASHER: OnceLock<Argon2<'static>> = OnceLock::new();
    HASHER.get_or_init(|| {
        Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(
                ARGON2_MEMORY_COST,
                ARGON2_ITERATIONS,
                ARGON2_PARALLELISM,
                Some(OUTPUT_HASH_LENGTH),
            )
            .expect("Invalid Argon2 parameters"),
        )
    })
}

/// Hashes a plaintext password using Argon2id.
///
/// Runs on a blocking thread pool: hashing takes 50-100ms of CPU with the
/// configured parameters and would otherwise stall the async executor.
///
/// # Errors
///
/// Returns [`PasswordError::Hashing`] if hashing fails,
/// [`PasswordError::Join`] if the blocking task panicked, or
/// [`PasswordError::Busy`] if no slot came free in time.
pub async fn hash_password(password: String) -> Result<String, PasswordError> {
    HASHES
        .spawn_blocking(move || {
            let hash = hasher()
                .hash_password(password.as_bytes())
                .map_err(PasswordError::from)?;
            Ok(hash.to_string())
        })
        .await?
        .await?
}

/// Checks a password against the Pwned Passwords range API using k-anonymity.
///
/// Network-bound, unlike the rest of this module. Kept here anyway because
/// "is this password acceptable" is a property of the password, and callers
/// should not have to know which third party answers that.
pub async fn is_compromised(password: &str) -> Result<bool, HibpError> {
    let hash = hex::encode_upper(Sha1::digest(password.as_bytes()));
    let (prefix, suffix) = hash.split_at(5);

    let body = reqwest::Client::new()
        .get(format!("{API_URL}/{prefix}"))
        // Asks the service to pad the response with fake entries, so the
        // response size does not leak how many real matches exist.
        .header("Add-Padding", "true")
        .timeout(TIMEOUT)
        .send()
        .await?
        .text()
        .await?;

    Ok(body
        .lines()
        .filter_map(|line| line.split_once(':'))
        .any(|(candidate, count)| candidate == suffix && count.trim() != "0"))
}

/// Verifies a plaintext password against an account's hash, or against none
/// when no account matched: `None` never verifies, and costs what a wrong
/// password does (see `NO_ACCOUNT_HASH`).
///
/// Runs on a blocking thread pool: verification takes 50-100ms of CPU with the
/// configured parameters and would otherwise stall the async executor.
///
/// # Errors
///
/// Returns [`PasswordError::Phc`] if the hash is malformed,
/// [`PasswordError::Join`] if the blocking task panicked, or
/// [`PasswordError::Busy`] if no slot came free in time.
pub async fn verify_password(
    password: String,
    hash: Option<String>,
) -> Result<bool, PasswordError> {
    HASHES
        .spawn_blocking(move || {
            let parsed_hash = PasswordHash::new(hash.as_deref().unwrap_or(NO_ACCOUNT_HASH))
                .map_err(PasswordError::from)?;
            let matches = hasher()
                .verify_password(password.as_bytes(), &parsed_hash)
                .is_ok();
            Ok(matches && hash.is_some())
        })
        .await?
        .await?
}

/// What a password is verified against when no account matches, so that the
/// time says nothing about whether one exists. The hash of random bytes
/// nobody kept.
///
/// Written out rather than computed at first use: that first sign-in would
/// take twice as long as the others, and use memory outside `HASHES`. A test
/// holds its parameters to those of `hasher`.
const NO_ACCOUNT_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$hEaSd5ujesdo7oVnAW2PXg$LdOPWhzmGyJBLVKPHPeClX26xhW1MOTVegt+PfXpmPs";

/// Produces a valid Argon2 hash of random bytes. Used to lock an account out
/// without leaving a sentinel value in the column: verify_password keeps its
/// usual behaviour and timing, and no code path has to special-case an
/// "unusable" password.
pub async fn unusable_hash() -> Result<String, PasswordError> {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hash_password(hex::encode(bytes)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[tokio::test]
    async fn hash_then_verify_succeeds() {
        let hash = hash_password("correct horse battery".into()).await.unwrap();
        assert!(
            verify_password("correct horse battery".into(), Some(hash))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn wrong_password_fails() {
        let hash = hash_password("correct horse battery".into()).await.unwrap();
        assert!(!verify_password("wrong".into(), Some(hash)).await.unwrap());
    }

    #[tokio::test]
    async fn same_password_produces_different_hashes() {
        let a = hash_password("same".into()).await.unwrap();
        let b = hash_password("same".into()).await.unwrap();
        assert_ne!(a, b); // random salt per hash
    }

    #[tokio::test]
    async fn malformed_hash_returns_error() {
        let result = verify_password("whatever".into(), Some("not-a-phc-string".into())).await;
        assert!(matches!(result, Err(PasswordError::Phc(_))));
    }

    /// The hash read when no account matches costs what a real one does: the
    /// same algorithm, version, memory, passes, lanes and output length.
    #[tokio::test]
    async fn the_hash_of_no_account_costs_what_a_real_one_does() {
        let real = hash_password("a real password".into()).await.unwrap();
        let real = PasswordHash::new(&real).unwrap();
        let none = PasswordHash::new(NO_ACCOUNT_HASH).unwrap();

        assert_eq!(none.algorithm, real.algorithm);
        assert_eq!(none.version, real.version);
        assert_eq!(none.params, real.params);
        assert_eq!(
            none.salt.map(|salt| salt.len()),
            real.salt.map(|salt| salt.len())
        );
        assert_eq!(
            none.hash.map(|hash| hash.len()),
            real.hash.map(|hash| hash.len())
        );
    }

    #[tokio::test]
    async fn no_account_never_verifies() {
        assert!(
            !verify_password("anything at all".into(), None)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    #[ignore] // needs network access
    async fn known_compromised_password_is_detected() {
        assert!(is_compromised("password123").await.unwrap());
    }

    #[tokio::test]
    #[ignore] // needs network access
    async fn random_password_is_not_flagged() {
        let unique = format!("pwnforge-{}", Uuid::now_v7());
        assert!(!is_compromised(&unique).await.unwrap());
    }
}

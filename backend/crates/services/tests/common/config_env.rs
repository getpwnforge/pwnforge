//! The environment `Config::from_env` accepts, for the tests of one variable.
//!
//! `set_var` is only sound while no other thread reads the environment, and
//! the harness runs every test of a binary on its own thread: a binary that
//! includes this holds a single test.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

const VALID: &[(&str, &str)] = &[
    ("PORT", "3000"),
    ("PUBLIC_URL", "http://localhost:5173"),
    ("CORS_ORIGIN", "http://localhost:5173"),
    ("DATABASE_URL", "postgresql://user:pass@127.0.0.1:5432/db"),
    ("REDIS_URL", "redis://127.0.0.1:6379/0"),
    ("JWT_SECRET", "0123456789abcdef0123456789abcdef"),
    (
        "PWNFORGE_FLAG_KEY",
        "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588",
    ),
    ("EMAIL_BACKEND", "console"),
    ("PWNFORGE_S3_REGION", "garage"),
    ("PWNFORGE_S3_ACCESS_KEY_ID", "test-access-key"),
    ("PWNFORGE_S3_SECRET_ACCESS_KEY", "test-secret-key"),
    ("PWNFORGE_S3_BUCKET_ATTACHMENTS", "attachments"),
    ("PWNFORGE_S3_BUCKET_AVATARS", "avatars"),
];

const UNSET: &[&str] = &[
    "SETUP_TOKEN",
    "DATABASE_MAX_CONNECTIONS",
    "PWNFORGE_S3_ENDPOINT",
    "PWNFORGE_S3_KEY_PREFIX",
    "PWNFORGE_S3_PUBLIC_BASE_URL",
    "PWNFORGE_FLAG_KEY_PREVIOUS",
    "PWNFORGE_ATTACHMENTS_PER_CHALLENGE",
    "PWNFORGE_ATTACHMENTS_WORKSPACE_BYTES",
    "PWNFORGE_ATTACHMENTS_INSTANCE_BYTES",
    "TURNSTILE_SITE_KEY",
    "TURNSTILE_SECRET_KEY",
];

/// Sets every variable `from_env` validates, so the outcome does not depend
/// on what the shell exports.
///
/// # Safety
///
/// No other thread may read or write the environment meanwhile.
pub unsafe fn set_valid() {
    for (key, value) in VALID {
        // SAFETY: promised by the caller.
        unsafe { std::env::set_var(key, value) };
    }
    for key in UNSET {
        // SAFETY: promised by the caller.
        unsafe { std::env::remove_var(key) };
    }
}

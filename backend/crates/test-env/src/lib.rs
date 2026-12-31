//! Where the tests find their Postgres, their Redis and their object store.
//!
//! In variables of their own, the `PWNFORGE_TEST_*` ones, and never in those
//! the application reads: `DATABASE_URL` and the others name the development
//! services as soon as `.env` is loaded, and a suite creates accounts, drops
//! databases and fills buckets. There is no default either. Without its
//! variable a test fails, and says how to run it.
//!
//! `make test-backend` starts services for the run, sets the variables and
//! removes the services; CI sets them for its own.
//!
//! A dev-dependency of the crates whose tests need a service, and nothing
//! else: the application never links it.

pub mod fake_redis;
pub mod redis_door;

/// The database the tests share. Those that need one of their own create it
/// beside this one, on the same server.
#[track_caller]
pub fn database_url() -> String {
    required("PWNFORGE_TEST_DATABASE_URL")
}

#[track_caller]
pub fn redis_url() -> String {
    required("PWNFORGE_TEST_REDIS_URL")
}

/// An S3-compatible store with both buckets, and a key that may use them.
///
/// The region is part of it: Garage signs against `garage` and Cloudflare R2
/// against `auto`, so a value written in a test would pass on one provider
/// and fail on a signature mismatch everywhere else.
pub struct ObjectStorage {
    pub endpoint: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub bucket_attachments: String,
    pub bucket_avatars: String,
}

#[track_caller]
pub fn object_storage() -> ObjectStorage {
    ObjectStorage {
        endpoint: required("PWNFORGE_TEST_S3_ENDPOINT"),
        region: required("PWNFORGE_TEST_S3_REGION"),
        access_key_id: required("PWNFORGE_TEST_S3_ACCESS_KEY_ID"),
        secret_access_key: required("PWNFORGE_TEST_S3_SECRET_ACCESS_KEY"),
        bucket_attachments: required("PWNFORGE_TEST_S3_BUCKET_ATTACHMENTS"),
        bucket_avatars: required("PWNFORGE_TEST_S3_BUCKET_AVATARS"),
    }
}

#[track_caller]
fn required(key: &str) -> String {
    match checked(key, std::env::var(key).ok()) {
        Ok(value) => value,
        Err(refusal) => panic!("{refusal}"),
    }
}

/// `value`, or what to do about its absence. Blank is absent: it is what an
/// unset variable expands to in a script or a workflow.
fn checked(key: &str, value: Option<String>) -> Result<String, String> {
    value
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            format!(
                "{key} is not set.\n\
             \n\
             This test needs a service of its own, and does not fall back on the \
             development ones or on .env. From the repository root:\n\
             \n\
             \x20   make test-backend                                  the whole suite\n\
             \x20   make test-backend ARGS='-p api routes::teams'      part of it\n\
             \n\
             It starts the services, sets the variables and removes the services.\n"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_blank_variable_is_refused_with_what_to_run() {
        for value in [None, Some(String::new()), Some("  ".to_owned())] {
            let refusal = checked("PWNFORGE_TEST_REDIS_URL", value).expect_err("refused");
            assert!(refusal.starts_with("PWNFORGE_TEST_REDIS_URL is not set"));
            assert!(refusal.contains("make test-backend"), "{refusal}");
        }
    }

    /// No default and no other source: a variable nobody sets fails the test.
    #[test]
    #[should_panic(expected = "PWNFORGE_TEST_SET_BY_NOBODY is not set")]
    fn an_unset_variable_has_no_default() {
        required("PWNFORGE_TEST_SET_BY_NOBODY");
    }

    #[test]
    fn a_value_is_kept_as_it_is() {
        assert_eq!(
            checked("PWNFORGE_TEST_REDIS_URL", Some("redis://h:1/0".to_owned())),
            Ok("redis://h:1/0".to_owned())
        );
    }
}

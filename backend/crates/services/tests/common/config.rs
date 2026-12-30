//! A `Config` for the tests that call a service taking one: mail goes to the
//! console, Turnstile and the breach check are off, and nothing in it points
//! at a real store or server. A test that needs a field set builds on it with
//! struct update syntax.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use services::config::{AttachmentQuotas, Config, EmailBackend, SmtpTls, StorageConfig};
use services::flag_cipher::{FlagKeys, MasterKey};

/// A key drawn for the tests.
fn flag_keys() -> FlagKeys {
    let key = "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588";
    FlagKeys::new(MasterKey::parse(key).expect("a valid key"), None).expect("one key")
}

pub fn config() -> Config {
    Config {
        port: 0,
        public_url: "http://localhost".to_owned(),
        cors_origin: "http://localhost:5173".to_owned(),
        setup_token: None,
        shutdown_grace_secs: 25,
        database_url: String::new(),
        database_max_connections: 1,
        redis_url: String::new(),
        jwt_secret: "x".repeat(32),
        flag_keys: flag_keys(),
        turnstile_site_key: None,
        turnstile_secret_key: None,
        cookie_secure: false,
        behind_nginx: false,
        block_disposable_emails: false,
        // No network call to the breach database from a test.
        check_pwned_passwords: false,
        email_backend: EmailBackend::Console,
        email_from: String::new(),
        support_email: None,
        smtp_host: String::new(),
        smtp_port: 0,
        smtp_username: String::new(),
        smtp_password: String::new(),
        smtp_tls: SmtpTls::None,
        resend_api_key: String::new(),
        // No service reads it: the ones that touch the bucket take the store
        // as an argument.
        storage: StorageConfig {
            endpoint: None,
            region: "unused".to_owned(),
            access_key_id: "unused".to_owned(),
            secret_access_key: "unused".to_owned(),
            force_path_style: true,
            bucket_attachments: "unused".to_owned(),
            bucket_avatars: "unused".to_owned(),
            key_prefix: None,
            public_base_url: None,
        },
        attachments: AttachmentQuotas::default(),
    }
}

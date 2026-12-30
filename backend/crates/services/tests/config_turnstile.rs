//! The two Turnstile keys read through `Config::from_env`: a blank value is no
//! key at all, and the instance refuses to start with only one of them.
//!
//! A single test, because it writes the process environment; see
//! `common/config_env.rs`.

use services::config::Config;

#[path = "common/config_env.rs"]
mod config_env;

/// The Turnstile keys `from_env` reads, after setting both.
fn turnstile_keys(site: &str, secret: &str) -> anyhow::Result<(Option<String>, Option<String>)> {
    // SAFETY: the only test in this binary, so no other thread reads or
    // writes the environment while it changes.
    unsafe {
        std::env::set_var("TURNSTILE_SITE_KEY", site);
        std::env::set_var("TURNSTILE_SECRET_KEY", secret);
    }

    Config::from_env().map(|config| (config.turnstile_site_key, config.turnstile_secret_key))
}

#[test]
fn turnstile_keys_are_read_together_or_not_at_all() {
    // SAFETY: see turnstile_keys.
    unsafe { config_env::set_valid() };

    assert_eq!(
        turnstile_keys("", "").expect("both empty must boot"),
        (None, None),
        "empty values are no keys: Turnstile is off"
    );
    assert_eq!(
        turnstile_keys("  ", "   ").expect("both blank must boot"),
        (None, None),
        "nor is whitespace"
    );
    assert_eq!(
        turnstile_keys(
            "1x00000000000000000000AA",
            "1x0000000000000000000000000000000AA"
        )
        .expect("both set must boot"),
        (
            Some("1x00000000000000000000AA".to_owned()),
            Some("1x0000000000000000000000000000000AA".to_owned())
        ),
        "real values are kept"
    );

    for (site, secret, which) in [
        ("1x00000000000000000000AA", "", "a site key alone"),
        (
            "",
            "1x0000000000000000000000000000000AA",
            "a secret key alone",
        ),
    ] {
        let error = turnstile_keys(site, secret)
            .expect_err(&format!("{which} must refuse to boot"))
            .to_string();
        assert!(
            error.contains("TURNSTILE_SITE_KEY") && error.contains("TURNSTILE_SECRET_KEY"),
            "the message for {which} must name both variables, got: {error}"
        );
    }
}

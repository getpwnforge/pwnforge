//! The key flags are encrypted with, read through `Config::from_env`: the
//! instance does not start without a drawn one, and no refusal quotes it.
//!
//! A single test, because it writes the process environment; see
//! `common/config_env.rs`.

use services::config::Config;

#[path = "common/config_env.rs"]
mod config_env;

const KEY: &str = "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588";
const FORMER: &str = "e2947b06d15ca83f700e9d4eb62c81f319d86a57c40be3a27f3510cc68fb9d24";

fn set(name: &str, value: Option<&str>) {
    // SAFETY: the only test in this binary, so no other thread reads or
    // writes the environment while it changes.
    unsafe {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

/// What the instance says when it refuses to start, `Debug` form included:
/// `main` prints that one.
fn refusal(what: &str) -> String {
    let error = Config::from_env()
        .err()
        .unwrap_or_else(|| panic!("{what} must refuse to start"));
    format!("{error:?}")
}

#[test]
fn the_flag_key_is_drawn_and_never_shown() {
    // SAFETY: see `set`.
    unsafe { config_env::set_valid() };

    let config = Config::from_env().expect("a drawn key starts");
    assert_eq!(config.flag_keys.current_id().to_string(), "b8");
    let shown = format!("{config:?}");
    assert!(shown.contains("MasterKey(b8)"), "{shown}");
    assert!(!shown.contains(&KEY[..8]), "the key is in: {shown}");

    // The former key: blank is none, and it is checked like the other.
    let former = "PWNFORGE_FLAG_KEY_PREVIOUS";
    for blank in ["", "  "] {
        set(former, Some(blank));
        let keys = Config::from_env().expect("blank is unset").flag_keys;
        assert_eq!(keys.previous_id(), None);
    }
    set(former, Some(FORMER));
    let config = Config::from_env().expect("two keys start");
    assert_eq!(config.flag_keys.current_id().to_string(), "b8");
    let previous = config.flag_keys.previous_id().expect("a former key");
    assert_eq!(previous.to_string(), "18");
    assert!(!format!("{config:?}").contains(&FORMER[..8]));
    for (value, why) in [
        (KEY, "the two are the same key"),
        (&KEY.to_uppercase(), "the two are the same key"),
        (&FORMER[..62], "64 hexadecimal characters"),
        (&"0".repeat(64), "an example or a repeated pattern"),
    ] {
        set(former, Some(value));
        let said = refusal(value);
        assert!(said.contains(former) && said.contains(why), "{said}");
        assert!(!said.contains(&value[..8]), "the value is quoted: {said}");
    }
    set(former, None);

    // The variable it replaces does not stand in for it.
    set("PWNFORGE_FLAG_KEY", None);
    set("ENCRYPTION_KEY", Some(KEY));
    let said = refusal("the former variable alone");
    assert!(
        said.contains("PWNFORGE_FLAG_KEY must be set (it replaces ENCRYPTION_KEY"),
        "{said}"
    );

    for (value, why) in [
        ("", "64 hexadecimal characters"),
        ("your_flag_key_here", "64 hexadecimal characters"),
        (&KEY[..62], "64 hexadecimal characters"),
        (&format!("{KEY} "), "64 hexadecimal characters"),
        (&KEY.replace('5', "g"), "64 hexadecimal characters"),
        (&"0".repeat(64), "an example or a repeated pattern"),
        (&"deadbeef".repeat(8), "an example or a repeated pattern"),
    ] {
        set("PWNFORGE_FLAG_KEY", Some(value));
        let said = refusal(value);
        assert!(
            said.contains("PWNFORGE_FLAG_KEY") && said.contains(why),
            "{said}"
        );
        assert!(
            value.is_empty() || !said.contains(value.trim()),
            "the value is quoted: {said}"
        );
        assert!(
            !said.contains("'g'"),
            "the wrong character is quoted: {said}"
        );
    }

    // One secret for both uses, whatever its case.
    set("PWNFORGE_FLAG_KEY", Some(KEY));
    for secret in [KEY.to_owned(), KEY.to_uppercase()] {
        set("JWT_SECRET", Some(&secret));
        let said = refusal("the signing secret as the flag key");
        assert!(
            said.contains("must not be the same value as JWT_SECRET"),
            "{said}"
        );
        assert!(!said.contains(&secret[..8]), "the value is quoted: {said}");
    }
}

//! The three quotas of attachments, read through `Config::from_env`: their
//! defaults, and an instance that does not start on a value it cannot read.
//!
//! A single test, because it writes the process environment; see
//! `common/config_env.rs`.

use services::config::{AttachmentQuotas, Config};

#[path = "common/config_env.rs"]
mod config_env;

const NAMES: [&str; 3] = [
    "PWNFORGE_ATTACHMENTS_PER_CHALLENGE",
    "PWNFORGE_ATTACHMENTS_WORKSPACE_BYTES",
    "PWNFORGE_ATTACHMENTS_INSTANCE_BYTES",
];

fn set(name: &str, value: &str) {
    // SAFETY: the only test in this binary, so no other thread reads or
    // writes the environment while it changes.
    unsafe { std::env::set_var(name, value) }
}

#[test]
fn a_quota_is_a_whole_number_of_at_least_one() {
    // SAFETY: see `set`.
    unsafe { config_env::set_valid() };

    let read = || Config::from_env().expect("the instance starts").attachments;
    let gib = 1024 * 1024 * 1024;
    assert_eq!(
        read(),
        AttachmentQuotas {
            files_per_challenge: 50,
            workspace_bytes: 5 * gib,
            instance_bytes: 20 * gib,
        }
    );

    for (name, value) in NAMES.into_iter().zip(["7", "8", "9"]) {
        set(name, value);
    }
    let own = AttachmentQuotas {
        files_per_challenge: 7,
        workspace_bytes: 8,
        instance_bytes: 9,
    };
    assert_eq!(read(), own);

    for name in NAMES {
        for wrong in ["0", "-1", "", " ", "5G", "5.5", "9223372036854775808"] {
            set(name, wrong);
            let error = Config::from_env()
                .err()
                .unwrap_or_else(|| panic!("{name}={wrong:?} must refuse to start"));
            assert!(format!("{error:?}").contains(name), "{error:?}");
        }
        set(name, "1");
        assert!(Config::from_env().is_ok(), "{name}=1 starts");
    }
}

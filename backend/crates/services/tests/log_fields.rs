//! No error is logged raw. Its `Debug`, and for some its message, quotes what
//! it was given: an address, a URL. `log_error::brief` says what it was and
//! nothing else, and this test keeps every log line going through it.

use std::fs;
use std::path::{Path, PathBuf};

/// Where an error is logged whole on purpose, with the reason beside it.
const RAW: [&str; 1] = ["storage_service.rs"];

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("the directory reads") {
        let path = entry.expect("the entry reads").path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// The name given to a log field by `?name` or `%name`, if the text has one
/// that is an error's.
fn raw_error(line: &str) -> Option<&str> {
    line.match_indices(['?', '%']).find_map(|(at, _)| {
        // A field, not the `?` that ends an expression.
        if !line[..at].ends_with(['=', ' ', '(', ',']) && at != 0 {
            return None;
        }
        let name = line[at + 1..]
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()?;
        ["err", "error", "rejection"]
            .iter()
            .any(|end| name == *end || name.ends_with(&format!("_{end}")))
            .then_some(name)
    })
}

#[test]
fn no_log_line_holds_a_raw_error() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for dir in ["api/src", "services/src", "admin-cli/src"] {
        sources(&crates.join(dir), &mut files);
    }
    assert!(files.len() > 50, "the sources are found");

    let mut raw = Vec::new();
    for file in files {
        if RAW.iter().any(|name| file.ends_with(name)) {
            continue;
        }
        let source = fs::read_to_string(&file).expect("the file reads");
        for (number, line) in source.lines().enumerate() {
            if let Some(name) = raw_error(line.trim_start()) {
                raw.push(format!("{}:{}: {name}", file.display(), number + 1));
            }
        }
    }
    assert!(
        raw.is_empty(),
        "logged raw, use `error = %brief(&err)`:\n{}",
        raw.join("\n")
    );
}

#[test]
fn a_raw_error_is_recognised_however_it_is_written() {
    for line in [
        "tracing::error!(error = ?err, \"failed\");",
        "tracing::error!(?error, \"failed\");",
        "%db_error,",
        "error = ?rejection,",
    ] {
        assert!(raw_error(line).is_some(), "{line}");
    }
    for line in [
        "tracing::error!(error = %brief(&err), %user_id, \"failed\");",
        "tracing::warn!(kind = ?mail.kind);",
        "find(db).await?;",
    ] {
        assert!(raw_error(line).is_none(), "{line}");
    }
}

//! The text of a flag is read where it is sealed, and nowhere else: every
//! other reader is one more way for it to reach a log, an error or an answer.
//! This test reads the sources, and a file has to be added below, with a
//! reason, before it can call `Flag::expose`.

use std::fs;
use std::path::{Path, PathBuf};

/// The files that may read the text of a flag.
const READERS: [&str; 3] = [
    // Defines it, and tests it.
    "domain/src/flag.rs",
    // Answers a reveal.
    "domain/src/dto/flag.rs",
    // Seals it.
    "services/src/flag_cipher.rs",
];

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

#[test]
fn only_the_cipher_reads_the_text_of_a_flag() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for dir in [
        "api",
        "domain",
        "services",
        "admin-cli",
        "seed",
        "ws-pubsub",
    ] {
        sources(&crates.join(dir).join("src"), &mut files);
    }

    let readers: Vec<String> = files
        .iter()
        .filter(|file| {
            // Written as a call or as a path, `Flag::expose` alike.
            let source = fs::read_to_string(file).expect("the file reads");
            source.contains("expose(") || source.contains("::expose")
        })
        .map(|file| {
            let path = file.strip_prefix(&crates).expect("under the crates");
            path.to_string_lossy().into_owned()
        })
        .collect();
    // They are found, so the search does see a reader.
    for expected in READERS {
        assert!(readers.iter().any(|file| file == expected), "{readers:?}");
    }
    let others: Vec<&String> = readers
        .iter()
        .filter(|file| !READERS.contains(&file.as_str()))
        .collect();
    assert!(others.is_empty(), "read the text of a flag: {others:?}");
}

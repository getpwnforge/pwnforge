// backend/crates/services/src/url.rs

//! The normalisation every stored link goes through: a workspace's event
//! URL, a challenge's external URL. The frontend renders both as links, so
//! neither may be a `javascript:` or a `data:` URL.

/// A raw string that is not a link that can be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InvalidHttpUrl;

/// The URL as it will be stored: parsed and normalised (lowercase scheme and
/// host, punycode), absolute, http or https, with a host and no credentials,
/// and at most `max_chars` characters once normalised. A blank string reads
/// as no URL at all.
pub(crate) fn normalize_http_url(
    raw: &str,
    max_chars: usize,
) -> Result<Option<String>, InvalidHttpUrl> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let url = reqwest::Url::parse(raw).map_err(|_| InvalidHttpUrl)?;
    let valid = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none();
    let stored = String::from(url);
    if !valid || stored.chars().count() > max_chars {
        return Err(InvalidHttpUrl);
    }
    Ok(Some(stored))
}

#[cfg(test)]
mod tests {
    use super::{InvalidHttpUrl, normalize_http_url};

    /// The bound applies to the normalised form, at the character, both
    /// sides of it.
    #[test]
    fn the_bound_is_the_callers_and_counts_the_stored_form() {
        let at = format!("https://ctf.example/{}", "a".repeat(30));
        let limit = at.chars().count();
        assert_eq!(
            normalize_http_url(&at, limit),
            Ok(Some(at.clone())),
            "exactly the bound is admitted"
        );
        assert_eq!(normalize_http_url(&at, limit - 1), Err(InvalidHttpUrl));
        // Normalisation lowercases the scheme and the host before measuring.
        assert_eq!(
            normalize_http_url("HTTPS://CTF.EXAMPLE/X", 21),
            Ok(Some("https://ctf.example/X".to_owned()))
        );
    }

    /// What is stored holds no control and no bidirectional control, a NUL
    /// included, which Postgres would refuse: the parser drops a tab or a
    /// newline, percent-encodes the rest, or refuses the URL.
    #[test]
    fn a_stored_url_holds_no_control_character() {
        for c in [
            '\0', '\t', '\n', '\r', '\u{1b}', '\u{7f}', '\u{85}', '\u{202e}',
        ] {
            for raw in [
                format!("https://ctf.example/a{c}b"),
                format!("https://ctf.example/?q=a{c}b"),
                format!("https://ctf.example/#a{c}b"),
                format!("https://ctf{c}.example/"),
                format!("{c}https://ctf.example/{c}"),
            ] {
                if let Ok(stored) = normalize_http_url(&raw, 2048) {
                    let stored = stored.expect("not blank");
                    assert!(
                        stored.chars().all(|c| c.is_ascii_graphic()),
                        "{raw:?} is stored as {stored:?}"
                    );
                }
            }
        }
        assert_eq!(
            normalize_http_url("https://ctf.example/a\0b", 2048),
            Ok(Some("https://ctf.example/a%00b".to_owned()))
        );
        assert_eq!(
            normalize_http_url("https://ctf\0.example/", 2048),
            Err(InvalidHttpUrl)
        );
    }

    #[test]
    fn blank_is_no_url_and_anything_else_is_refused() {
        assert_eq!(normalize_http_url(" \t ", 10), Ok(None));
        for raw in [
            "javascript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
        ] {
            assert_eq!(normalize_http_url(raw, 2048), Err(InvalidHttpUrl), "{raw}");
        }
    }
}

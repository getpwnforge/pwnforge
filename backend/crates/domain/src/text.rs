// crates/domain/src/text.rs
//
// Rules for text that people read as a name, or copy into a terminal. Not tied
// to any one entity: a challenge name and its connection info go through this
// today, and nothing in it knows that. And the one rule every stored text has,
// `no_nul`.

use std::sync::LazyLock;

use regex::Regex;
use validator::ValidationError;

/// Blank or default-ignorable at either end of the text, trimmed off: an
/// edge of zero-width characters would make two names look identical.
static EDGES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\s\p{Default_Ignorable_Code_Point}]+|[\s\p{Default_Ignorable_Code_Point}]+$")
        .unwrap()
});

/// Refused anywhere in a name: control characters, and the bidirectional
/// controls (embeddings, overrides, isolates, marks), which reorder what is
/// displayed so that `invoice<U+202E>fdp.exe` reads as `invoiceexe.pdf`.
/// Written as escapes: the characters themselves would be invisible here.
static FORBIDDEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Cc}\x{202A}-\x{202E}\x{2066}-\x{2069}\x{200E}\x{200F}\x{061C}]").unwrap()
});

/// Refused anywhere in text meant to be copied: the same characters, but for
/// the newline and the tab, which such text may be laid out with. An escape
/// starts a terminal sequence, and a bidirectional control makes a command
/// read as another.
static FORBIDDEN_IN_COPIED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Cc}\x{202A}-\x{202E}\x{2066}-\x{2069}\x{200E}\x{200F}\x{061C}--\n\t]").unwrap()
});

/// One character a reader sees. Not a default-ignorable code point (the
/// zero-width characters, the Hangul fillers, the soft hyphen), a control, a
/// separator (every Unicode space), a combining mark on its own, an
/// unassigned or private-use code point, or the blank Braille pattern, which
/// is a symbol that draws nothing.
static VISIBLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[^\p{Default_Ignorable_Code_Point}\p{Cc}\p{Z}\p{M}\p{Cn}\p{Co}\x{2800}]").unwrap()
});

/// A display name as it will be stored, or `None` when it cannot be one:
/// trimmed of blank and default-ignorable characters at both ends, holding no
/// control and no bidirectional control anywhere, at least one character a
/// reader sees, and at most `max_chars` characters once trimmed.
///
/// Characters inside the name are otherwise kept as written: a zero-width
/// joiner binds an emoji sequence, a zero-width non-joiner is spelling in
/// Persian.
pub fn normalize_display_name(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = EDGES.replace_all(raw, "");
    if FORBIDDEN.is_match(&trimmed) || !VISIBLE.is_match(&trimmed) {
        return None;
    }
    if trimmed.chars().count() > max_chars {
        return None;
    }
    Some(trimmed.into_owned())
}

/// Whether `text`, meant to be copied into a terminal or a client, holds a
/// control character other than a newline or a tab, or a bidirectional
/// control. A carriage return is one: a caller that accepts CRLF line ends
/// converts them first.
pub fn holds_unsafe_control(text: &str) -> bool {
    FORBIDDEN_IN_COPIED.is_match(text)
}

/// Refuses U+0000, the one character a PostgreSQL text cannot hold: the query
/// fails with SQLSTATE 22021. JSON can carry it (`\u0000`), so every request
/// field stored as the client sent it needs this rule.
///
/// Forgetting it is not a 500: `AppError` turns that failure into a 422
/// `invalid_text`. What the rule adds is the name of the field.
pub fn no_nul(value: &str) -> Result<(), ValidationError> {
    if value.contains('\0') {
        Err(ValidationError::new("nul_character"))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{holds_unsafe_control, normalize_display_name};

    const MAX: usize = 200;

    /// Names with nothing a reader sees: spaces of every kind, zero-width
    /// characters, the Hangul fillers, the blank Braille pattern, combining
    /// marks alone, and controls.
    #[test]
    fn a_name_without_a_visible_character_is_refused() {
        for (what, raw) in [
            ("empty", ""),
            ("spaces", "   "),
            ("no-break spaces", "\u{a0}\u{a0}"),
            ("an ideographic space", "\u{3000}"),
            ("zero-width spaces", "\u{200b}\u{200b}"),
            ("a word joiner and a byte order mark", "\u{2060}\u{feff}"),
            ("a Hangul filler", "\u{3164}"),
            ("a halfwidth Hangul filler", "\u{ffa0}"),
            ("the Hangul choseong filler", "\u{115f}"),
            ("the blank Braille pattern", "\u{2800}"),
            ("combining marks alone", "\u{301}\u{302}"),
            ("a soft hyphen", "\u{ad}"),
            ("tabs and newlines", "\t\n\r"),
            // Edges that are not trimmed around a default-ignorable middle:
            // what the visible test itself has to catch.
            (
                "a Hangul filler between combining marks",
                "\u{301}\u{3164}\u{301}",
            ),
        ] {
            assert_eq!(
                normalize_display_name(raw, MAX),
                None,
                "{what} must not make a name"
            );
        }
    }

    /// A control or a bidirectional control is refused wherever it sits,
    /// even next to visible text.
    #[test]
    fn controls_and_bidirectional_controls_are_refused_anywhere() {
        for raw in [
            "Baby\tROP",
            "Baby\nROP",
            "Baby\u{7f}ROP",
            "Baby\u{85}ROP",
            "invoice\u{202e}fdp.exe",
            "a\u{202a}b",
            "a\u{202b}b",
            "a\u{202c}b",
            "a\u{202d}b",
            "a\u{2066}b\u{2069}",
            "a\u{2067}b",
            "a\u{2068}b",
            "left\u{200e}mark",
            "right\u{200f}mark",
            "arabic\u{61c}mark",
        ] {
            assert_eq!(normalize_display_name(raw, MAX), None, "{raw:?}");
        }
    }

    /// Every control but the newline and the tab, and every bidirectional
    /// control, each on its own; ordinary text in any script is not one.
    #[test]
    fn copied_text_holds_no_control_but_newline_and_tab() {
        let controls = ('\u{0}'..='\u{1f}').chain('\u{7f}'..='\u{9f}');
        let bidi = ('\u{202a}'..='\u{202e}')
            .chain('\u{2066}'..='\u{2069}')
            .chain(['\u{200e}', '\u{200f}', '\u{61c}']);
        for c in controls.chain(bidi) {
            assert_eq!(
                holds_unsafe_control(&format!("nc host{c}1337")),
                !matches!(c, '\n' | '\t'),
                "{c:?}"
            );
        }
        for fine in [
            "nc chall.example 1337",
            "ssh é北京@host -p 22",
            "a\u{200d}b",
        ] {
            assert!(!holds_unsafe_control(fine), "{fine:?}");
        }
    }

    /// Visible names are kept as written, inside characters included, and
    /// only their edges trimmed.
    #[test]
    fn a_visible_name_is_trimmed_and_otherwise_kept() {
        for (raw, stored) in [
            ("Baby ROP", "Baby ROP"),
            ("  Baby ROP \t\n", "Baby ROP"),
            ("\u{200b}Baby ROP\u{feff}", "Baby ROP"),
            ("\u{3000}Défi ünïcode\u{a0}", "Défi ünïcode"),
            (
                "\u{1f468}\u{200d}\u{1f4bb} pwn",
                "\u{1f468}\u{200d}\u{1f4bb} pwn",
            ),
            ("می\u{200c}خواهم", "می\u{200c}خواهم"),
            ("北京", "北京"),
            ("a", "a"),
        ] {
            assert_eq!(
                normalize_display_name(raw, MAX).as_deref(),
                Some(stored),
                "{raw:?}"
            );
        }
    }

    /// The bound counts characters of the trimmed name, not bytes.
    #[test]
    fn the_bound_counts_characters_once_trimmed() {
        let at = "é".repeat(MAX);
        assert_eq!(
            normalize_display_name(&at, MAX).as_deref(),
            Some(at.as_str())
        );
        let padded = format!("  {at}  ");
        assert!(
            normalize_display_name(&padded, MAX).is_some(),
            "the padding is not counted"
        );
        let past = "é".repeat(MAX + 1);
        assert_eq!(normalize_display_name(&past, MAX), None);
    }
}

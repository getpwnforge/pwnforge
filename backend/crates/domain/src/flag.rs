//! A flag in clear, between the moment it enters the server and the moment it
//! is sealed, or opened and answered.
//!
//! Its text comes out through `Flag::expose` alone, which
//! `services/tests/flag_exposure.rs` keeps to the files that need it. There is
//! no `Serialize` and no `Display`, `Debug` is masked, and the memory is erased
//! once the value is dropped. That last point covers our own buffers, not those
//! of the HTTP server or of the JSON parser: it makes a copy less likely to be
//! found, no more.

use std::fmt;

use serde::{Deserialize, Deserializer};
use zeroize::Zeroizing;

/// The longest flag kept, in characters. `ck_challenges_flag_length` bounds
/// what it becomes once sealed.
pub const FLAG_MAX_CHARS: usize = 512;

#[derive(Clone, PartialEq, Eq)]
pub struct Flag(Zeroizing<String>);

/// Why a text is no flag. Says nothing of the text, so that it can be logged:
/// `#[validate(length)]` would hold the value in its error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidFlag {
    TooLong,
    Control,
}

impl fmt::Display for InvalidFlag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InvalidFlag::TooLong => write!(f, "flag is longer than {FLAG_MAX_CHARS} characters"),
            InvalidFlag::Control => f.write_str("flag holds a control character"),
        }
    }
}

impl std::error::Error for InvalidFlag {}

impl Flag {
    /// The flag a person typed: its edges trimmed, and `None` when nothing is
    /// left. Refused past `FLAG_MAX_CHARS`, or with a control character, a
    /// newline and a tab included.
    ///
    /// Bidirectional and invisible characters stay: a flag may hold one on
    /// purpose, and has to come back byte for byte. Showing them safely is up
    /// to whoever displays it.
    pub fn parse(input: &FlagInput) -> Result<Option<Self>, InvalidFlag> {
        let text = input.0.trim();
        if text.is_empty() {
            return Ok(None);
        }
        if text.chars().count() > FLAG_MAX_CHARS {
            return Err(InvalidFlag::TooLong);
        }
        if text.chars().any(char::is_control) {
            return Err(InvalidFlag::Control);
        }
        Ok(Some(Self(Zeroizing::new(text.to_owned()))))
    }

    /// The text of a flag just opened, which `parse` accepted before it was
    /// sealed. Not checked again: a rule that tightened since would make the
    /// flags stored before it unreadable.
    pub fn from_opened(text: Zeroizing<String>) -> Self {
        Self(text)
    }

    /// The text itself. For sealing it and for answering a reveal, nothing
    /// else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Flag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Flag([redacted])")
    }
}

/// A flag as a request sends it, not checked yet: `Flag::parse` is the one
/// thing to do with it. No `Debug`, like every request that carries a secret.
#[derive(Deserialize)]
#[serde(transparent)]
pub struct FlagInput(#[serde(deserialize_with = "erased_on_drop")] Zeroizing<String>);

impl FlagInput {
    pub fn new(text: String) -> Self {
        Self(Zeroizing::new(text))
    }
}

fn erased_on_drop<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(deserializer).map(Zeroizing::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Option<Flag>, InvalidFlag> {
        Flag::parse(&FlagInput::new(text.to_owned()))
    }

    fn kept(text: &str) -> String {
        parse(text)
            .expect("accepted")
            .expect("not blank")
            .expose()
            .to_owned()
    }

    #[test]
    fn the_edges_are_trimmed_and_blank_is_no_flag() {
        assert_eq!(kept(" \u{a0}\tCTF{a b}\r\n"), "CTF{a b}");
        for blank in ["", "   ", "\n\t", "\u{2003}"] {
            assert_eq!(parse(blank), Ok(None), "{blank:?}");
        }
    }

    /// 512 characters, whatever their size, counted once trimmed.
    #[test]
    fn the_length_is_counted_in_characters_once_trimmed() {
        let longest = "\u{1f6a9}".repeat(FLAG_MAX_CHARS);
        assert_eq!(longest.len(), 2048);
        assert_eq!(kept(&format!("  {longest}  ")), longest);
        assert_eq!(parse(&format!("{longest}x")), Err(InvalidFlag::TooLong));
    }

    #[test]
    fn a_control_character_is_refused_wherever_it_is() {
        for text in [
            "CTF{\0}",
            "CTF{a\nb}",
            "CTF{a\tb}",
            "CTF{\u{7f}}",
            "a\u{85}b",
        ] {
            assert_eq!(parse(text), Err(InvalidFlag::Control), "{text:?}");
        }
    }

    /// What does not show is kept as sent, down to the byte.
    #[test]
    fn invisible_and_bidirectional_characters_are_kept() {
        for text in ["a\u{202e}b", "a\u{200b}b", "e\u{301}", "\u{e9}", "\u{200b}"] {
            assert_eq!(kept(text), text);
        }
    }

    /// Neither the value nor why it was refused shows the text, an `expect`
    /// that panics on one included.
    #[test]
    fn neither_a_flag_nor_its_refusal_shows_the_text() {
        const CANARY: &str = "CTF{canary";
        let flag = parse(&format!("{CANARY}}}")).expect("accepted");
        assert_eq!(format!("{flag:?}"), "Some(Flag([redacted]))");
        for text in [
            format!("{CANARY}\0"),
            format!("{CANARY}{}", "x".repeat(600)),
        ] {
            let refused = parse(&text).expect_err("refused");
            assert!(!format!("{refused:?} {refused}").contains("canary"));
        }

        let panicked = std::panic::catch_unwind(|| {
            // What `Result::expect` does with an error that holds a flag.
            let flag = parse("CTF{canary}").unwrap().unwrap();
            panic!("sealing: {flag:?}");
        })
        .expect_err("it panics");
        let message = panicked.downcast_ref::<String>().expect("a message");
        assert_eq!(message, "sealing: Flag([redacted])");
    }

    #[test]
    fn a_text_is_taken_and_nothing_else() {
        let sent: FlagInput = serde_json::from_str(r#"" CTF{x} ""#).expect("a text");
        assert_eq!(Flag::parse(&sent).unwrap().unwrap().expose(), "CTF{x}");
        for other in ["918273645", "null", "[\"CTF{x}\"]", "{}", "true"] {
            assert!(serde_json::from_str::<FlagInput>(other).is_err(), "{other}");
        }
    }
}

// crates/domain/src/filename.rs

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

/// The bound of `ck_challenge_attachments_filename`, in characters.
const MAX_CHARS: usize = 255;

/// The longest name offered to a browser, in bytes: Chromium cancels the
/// download past 247, and 255 ideographs are 765 of them.
const MAX_OFFERED_BYTES: usize = 200;

/// Past this, what follows the last dot is not an extension worth keeping
/// when the name is cut.
const MAX_EXTENSION_BYTES: usize = 20;

/// What a name may not carry: a path, a control character, a line or paragraph
/// separator, or a bidirectional control, which makes `photo<U+202E>gnp.exe`
/// read as `photoexe.png`. Written as escapes, since most would be invisible
/// here.
static REPLACED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"[/\\\p{Cc}\x{2028}\x{2029}\x{202A}-\x{202E}\x{2066}-\x{2069}\x{200E}\x{200F}\x{061C}]",
    )
    .unwrap()
});

/// Blank or default-ignorable at either end, as for a display name.
static EDGES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\s\p{Default_Ignorable_Code_Point}]+|[\s\p{Default_Ignorable_Code_Point}]+$")
        .unwrap()
});

/// The name of an attachment, as it is stored, shown and offered back. Never
/// part of a path: the object is named after ids.
///
/// Its `Debug` hides it. A name says what a team works on, and none goes to
/// the logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Filename(String);

impl fmt::Debug for Filename {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Filename(..)")
    }
}

/// Holds nothing of the name it refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidFilename;

impl fmt::Display for InvalidFilename {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a file name of 1 to {MAX_CHARS} characters")
    }
}

impl std::error::Error for InvalidFilename {}

impl Filename {
    /// The name a client typed. What it may not carry becomes `_` rather than
    /// a refusal: a file that comes out of an archive is named as it is. Kept
    /// otherwise as written, without Unicode normalisation: nothing compares
    /// two names.
    pub fn parse(raw: &str) -> Result<Self, InvalidFilename> {
        let replaced = REPLACED.replace_all(raw, "_");
        let name = EDGES.replace_all(&replaced, "");
        if matches!(&*name, "" | "." | "..") || name.chars().count() > MAX_CHARS {
            return Err(InvalidFilename);
        }
        Ok(Self(name.into_owned()))
    }

    /// The name as a header carries it: UTF-8, percent-encoded, as
    /// `encodeURIComponent` writes it. Anything else, a stray `%` or a byte
    /// that is not ASCII, is refused rather than guessed at.
    pub fn from_header(raw: &[u8]) -> Result<Self, InvalidFilename> {
        let mut decoded = Vec::with_capacity(raw.len());
        let mut rest = raw;
        while let [first, after @ ..] = rest {
            rest = match (first, after) {
                (b'%', [high, low, after @ ..]) => {
                    let digit = |byte: &u8| char::from(*byte).to_digit(16);
                    let (Some(high), Some(low)) = (digit(high), digit(low)) else {
                        return Err(InvalidFilename);
                    };
                    decoded.push((high * 16 + low) as u8);
                    after
                }
                (b'%', _) | (0x80.., _) => return Err(InvalidFilename),
                (byte, after) => {
                    decoded.push(*byte);
                    after
                }
            };
        }
        let name = String::from_utf8(decoded).map_err(|_| InvalidFilename)?;
        Self::parse(&name)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The `Content-Disposition` that has a browser save the file under this
    /// name, and never show it: RFC 6266, with an ASCII form for old clients
    /// and the whole name in the encoding of RFC 8187. ASCII whatever the
    /// name, and holding no quote but its own two.
    pub fn content_disposition(&self) -> String {
        let name = self.offered();
        let ascii: String = name
            .chars()
            .map(|c| match c {
                '"' | '\\' | '%' => '_',
                ' '..='~' => c,
                _ => '_',
            })
            .collect();
        let mut encoded = String::with_capacity(name.len() * 3);
        for byte in name.bytes() {
            // `attr-char`, the ones that stand for themselves.
            if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
                encoded.push(byte.into());
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
        format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
    }

    /// The name, cut in the middle of what precedes its extension when a
    /// browser would not take it whole.
    fn offered(&self) -> String {
        let name = &self.0;
        if name.len() <= MAX_OFFERED_BYTES {
            return name.clone();
        }
        let extension = name
            .rfind('.')
            .map(|dot| &name[dot..])
            .filter(|extension| extension.len() <= MAX_EXTENSION_BYTES)
            .unwrap_or_default();
        let kept = name.floor_char_boundary(MAX_OFFERED_BYTES - extension.len());
        format!("{}{extension}", &name[..kept])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(raw: &str) -> String {
        let name = Filename::parse(raw);
        name.unwrap_or_else(|_| panic!("{raw:?} is a name")).0
    }

    #[test]
    fn what_a_name_may_not_carry_becomes_an_underscore() {
        for (raw, stored) in [
            ("chall.zip", "chall.zip"),
            ("../../etc/passwd", ".._.._etc_passwd"),
            (r"C:\temp\a.exe", "C:_temp_a.exe"),
            ("a\r\nSet-Cookie: x", "a__Set-Cookie: x"),
            ("a\0b\u{7f}c\u{85}d", "a_b_c_d"),
            ("photo\u{202e}gnp.exe", "photo_gnp.exe"),
            ("a\u{2066}b\u{2069}c\u{200f}d\u{61c}e", "a_b_c_d_e"),
            ("a\u{2028}b\u{2029}c", "a_b_c"),
            // Kept: an accent on its own, a joiner inside an emoji, quotes.
            ("e\u{301}t\u{e9}.txt", "e\u{301}t\u{e9}.txt"),
            (
                "\u{1f469}\u{200d}\u{1f4bb}.png",
                "\u{1f469}\u{200d}\u{1f4bb}.png",
            ),
            (r#"a"b'c%41.txt"#, r#"a"b'c%41.txt"#),
            // Blank edges, seen or not.
            (" \u{3000}\u{200b}a b.txt\u{feff} ", "a b.txt"),
            (".bashrc", ".bashrc"),
            ("...", "..."),
        ] {
            assert_eq!(parsed(raw), stored, "{raw:?}");
        }
    }

    #[test]
    fn what_is_not_a_name_is_refused_without_quoting_it() {
        let long = "\u{1f600}".repeat(256);
        for raw in ["", "  ", ".", "..", " .. ", "\u{200b}", &long] {
            assert_eq!(Filename::parse(raw), Err(InvalidFilename), "{raw:?}");
        }
        let longest = "\u{1f600}".repeat(255);
        assert_eq!(parsed(&longest), longest);
        assert!(!InvalidFilename.to_string().contains('\u{1f600}'));
        assert_eq!(
            format!("{:?}", Filename::parse("secret.txt")),
            "Ok(Filename(..))"
        );
    }

    #[test]
    fn a_header_is_percent_encoded_utf8() {
        for (raw, name) in [
            ("chall.zip", "chall.zip"),
            ("a%20b%2B+c.txt", "a b++c.txt"),
            ("%C3%A9%e6%bc%a2.bin", "\u{e9}\u{6f22}.bin"),
            ("50%2541.txt", "50%41.txt"),
            ("..%2F..%2Fetc%2Fpasswd", ".._.._etc_passwd"),
            ("a%0D%0Ab", "a__b"),
        ] {
            let read = Filename::from_header(raw.as_bytes()).expect(raw);
            assert_eq!(read.as_str(), name);
        }
        for raw in [
            &b"%"[..],
            b"a%4",
            b"a%zz",
            b"a%+1b",
            // Cut in the middle of a character, or raw.
            b"%C3",
            b"%ff",
            b"%ED%A0%80",
            "\u{e9}".as_bytes(),
            b"",
            b"%20",
            b"%2E%2E",
        ] {
            assert_eq!(Filename::from_header(raw), Err(InvalidFilename), "{raw:?}");
        }
    }

    /// A header holds ASCII, two quotes and two parameters, whatever the name.
    #[test]
    fn no_name_escapes_its_header() {
        for name in [
            "a\"; filename=\"evil.exe",
            "a\\\"b",
            "\u{e9}\u{6f22}\u{5b57}.bin",
            "50%41.txt",
            "x;y=z, w",
            "a'b*c(d).txt",
            "a\r\nSet-Cookie: x=1",
        ] {
            let header = Filename::parse(name).expect(name).content_disposition();
            assert!(
                header.bytes().all(|b| (b' '..=b'~').contains(&b)),
                "{header}"
            );
            assert!(header.starts_with("attachment; filename=\""), "{header}");
            assert_eq!(header.matches('"').count(), 2, "{header}");
            let (_, encoded) = header
                .split_once("; filename*=UTF-8''")
                .expect("the encoded form");
            assert!(!encoded.contains([';', '"', '\'', ' ', ',']), "{header}");
        }
        assert_eq!(
            Filename::parse("\u{e9}t\u{e9} 1%.txt")
                .expect("a name")
                .content_disposition(),
            "attachment; filename=\"_t_ 1_.txt\"; filename*=UTF-8''%C3%A9t%C3%A9%201%25.txt"
        );
    }

    /// Cut to 200 bytes, between two characters, the extension kept; one that
    /// is no extension goes with the rest.
    #[test]
    fn a_long_name_is_cut_before_its_extension() {
        let offered = |raw: &str| Filename::parse(raw).expect("a name").offered();

        let exact = format!("{}.tar.gz", "a".repeat(193));
        assert_eq!(offered(&exact), exact, "200 bytes are not cut");
        assert_eq!(
            offered(&format!("{}.gz", "a".repeat(250))),
            format!("{}.gz", "a".repeat(197))
        );
        // 3 bytes each: 65 of them make 195, and a 66th would not fit.
        assert_eq!(
            offered(&format!("{}.png", "\u{6f22}".repeat(200))),
            format!("{}.png", "\u{6f22}".repeat(65))
        );
        assert_eq!(
            offered(&format!("a.{}", "\u{6f22}".repeat(200))),
            format!("a.{}", "\u{6f22}".repeat(66))
        );
    }
}

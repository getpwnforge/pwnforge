// backend/crates/services/src/flag_cipher.rs

//! How a flag is sealed in `challenges.flag_encrypted`.
//!
//! ```text
//! key of the workspace = HKDF-SHA256(master key, salt = workspaces.key_salt,
//!                                    info = "pwnforge-flag-v1")
//! key id               = HKDF-SHA256(master key, no salt,
//!                                    info = "pwnforge-flag-key-id"), 1st byte
//! authenticated data   = key id || workspace id || challenge id
//! stored               = key id || nonce (12) || ciphertext || tag (16)
//! ```
//!
//! AES-256-GCM, with a nonce the library draws for each flag. The authenticated
//! data ties the blob to its place: moved to another challenge or workspace, it
//! does not open. The key id says which master key sealed it, so that two can
//! be configured while flags go from one to the other. It is worked out from
//! the key, so nobody numbers keys, nor gives two of them one number.
//!
//! **The version of the format is in the two `info` strings, and nowhere in the
//! blob.** Whoever changes the format (the cipher, the derivation, what is
//! authenticated, the layout) changes both strings together. The flag's own
//! gives other keys; the key id's gives the same master key another id, and
//! that id is what tells an old blob from a new one. The old format is then to
//! the new one what a former key is to the current one: the code reads both,
//! writes the new one, and the rotation converts what is stored. Changing one
//! string alone leaves blobs of both formats under one id, where a flag in the
//! old one cannot be told from a damaged one. The two ids are equal for one
//! master key in 256: `FlagKeys::new` has to refuse that pair too, as it does
//! for two keys.
//!
//! The fixed blob in the tests was computed by another implementation. It is
//! the format: if it stops opening, the code is wrong, not the blob.

use std::fmt;
use std::str::FromStr;

use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use domain::entities::{challenges, workspaces};
use domain::flag::Flag;
use zeroize::Zeroizing;

const FLAG_KEY_INFO: &[u8] = b"pwnforge-flag-v1";
const KEY_ID_INFO: &[u8] = b"pwnforge-flag-key-id";

const KEY_BYTES: usize = 32;
const ID_BYTES: usize = 1;
const TAG_BYTES: usize = 16;
const AAD_BYTES: usize = ID_BYTES + 16 + 16;
/// What the format adds to the text of a flag. `ck_challenges_flag_length`
/// admits this plus 1 to 2048 bytes.
const OVERHEAD: usize = ID_BYTES + NONCE_LEN + TAG_BYTES;

/// Which master key sealed a flag: the first byte of the blob. Not a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyId(u8);

impl KeyId {
    /// The key a stored flag says it is sealed with.
    pub(crate) fn of(blob: &[u8]) -> Option<Self> {
        blob.first().copied().map(Self)
    }

    pub(crate) fn from_byte(byte: u8) -> Self {
        Self(byte)
    }

    pub(crate) fn byte(self) -> u8 {
        self.0
    }
}

/// Two hexadecimal digits, as the messages show it.
impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02x}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a key id is two hexadecimal digits, like b8")]
pub struct InvalidKeyId;

/// As `Display` writes it, for the command line.
impl FromStr for KeyId {
    type Err = InvalidKeyId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut id = [0u8; ID_BYTES];
        hex::decode_to_slice(text, &mut id).map_err(|_| InvalidKeyId)?;
        Ok(Self(id[0]))
    }
}

struct Length(usize);

impl KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

fn derive(master: &[u8], salt: &[u8], info: &[u8], out: &mut [u8]) {
    Salt::new(HKDF_SHA256, salt)
        .extract(master)
        .expand(&[info], Length(out.len()))
        .and_then(|okm| okm.fill(out))
        .expect("HKDF-SHA256 gives up to 8160 bytes, and at most 32 are asked for");
}

/// The key every flag of the instance depends on. `Debug` shows its id alone.
#[derive(Clone)]
pub struct MasterKey {
    id: KeyId,
    bytes: Zeroizing<[u8; KEY_BYTES]>,
}

/// Neither message quotes the value, nor carries the error of `hex`, which
/// names the character it stopped at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MasterKeyError {
    #[error("must be 64 hexadecimal characters, from `openssl rand -hex 32`")]
    Format,
    #[error("is an example or a repeated pattern, not a random key: use `openssl rand -hex 32`")]
    NotRandom,
}

impl MasterKey {
    pub fn parse(text: &str) -> Result<Self, MasterKeyError> {
        let mut bytes = Zeroizing::new([0u8; KEY_BYTES]);
        hex::decode_to_slice(text, bytes.as_mut_slice()).map_err(|_| MasterKeyError::Format)?;
        if looks_made_up(&bytes) {
            return Err(MasterKeyError::NotRandom);
        }
        Ok(Self::from_bytes(bytes))
    }

    /// Not public: it takes the keys `parse` refuses, the fixed one of the
    /// tests among them.
    fn from_bytes(bytes: Zeroizing<[u8; KEY_BYTES]>) -> Self {
        let mut id = [0u8; ID_BYTES];
        derive(bytes.as_slice(), &[], KEY_ID_INFO, &mut id);
        Self {
            id: KeyId(id[0]),
            bytes,
        }
    }

    pub fn id(&self) -> KeyId {
        self.id
    }

    fn workspace_key(&self, workspace: &workspaces::Model) -> RandomizedNonceKey {
        let mut key = Zeroizing::new([0u8; KEY_BYTES]);
        derive(
            self.bytes.as_slice(),
            &workspace.key_salt,
            FLAG_KEY_INFO,
            key.as_mut_slice(),
        );
        RandomizedNonceKey::new(&AES_256_GCM, key.as_slice()).expect("AES-256 takes 32 bytes")
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MasterKey({})", self.id)
    }
}

/// Catches the keys people type or copy instead of drawing one: few different
/// bytes, a half repeated, a regular sequence. A drawn key has fewer than 16
/// different bytes about 3 times in 10^17.
fn looks_made_up(key: &[u8; KEY_BYTES]) -> bool {
    let mut seen = [false; 256];
    for byte in key {
        seen[usize::from(*byte)] = true;
    }
    let different = seen.iter().filter(|seen| **seen).count();
    let (first, second) = key.split_at(KEY_BYTES / 2);
    let step = key[1].wrapping_sub(key[0]);
    let regular = key
        .windows(2)
        .all(|pair| pair[1].wrapping_sub(pair[0]) == step);

    different < 16 || first == second || regular
}

/// The master keys configured: the one that seals, and during a change of key
/// the former one, which only opens.
#[derive(Debug, Clone)]
pub struct FlagKeys {
    current: MasterKey,
    previous: Option<MasterKey>,
}

/// Why two keys cannot be configured together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyPairError {
    #[error("the two are the same key")]
    Same,
    #[error("the two are different keys with the same id, {0}: draw another new key")]
    SameId(KeyId),
}

/// Why a stored flag does not open, or one is not sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CipherError {
    #[error("the stored flag is too short to be one")]
    Malformed,
    #[error("the flag is encrypted with the key {0}, which is not configured")]
    UnknownKey(KeyId),
    #[error("the stored flag does not open: altered, moved, or under another key")]
    Refused,
    #[error("the challenge is not one of this workspace")]
    ForeignChallenge,
}

impl FlagKeys {
    pub fn new(current: MasterKey, previous: Option<MasterKey>) -> Result<Self, KeyPairError> {
        if let Some(previous) = &previous
            && previous.id == current.id
        {
            return Err(if previous.bytes == current.bytes {
                KeyPairError::Same
            } else {
                KeyPairError::SameId(current.id)
            });
        }
        Ok(Self { current, previous })
    }

    /// The key every flag is written with.
    pub fn current_id(&self) -> KeyId {
        self.current.id
    }

    /// The former key, while there is one.
    pub fn previous_id(&self) -> Option<KeyId> {
        self.previous.as_ref().map(MasterKey::id)
    }

    fn key(&self, id: KeyId) -> Option<&MasterKey> {
        std::iter::once(&self.current)
            .chain(&self.previous)
            .find(|key| key.id == id)
    }

    /// Whether a key of this id is configured.
    pub fn knows(&self, id: KeyId) -> bool {
        self.key(id).is_some()
    }

    /// Seals `flag` for `challenge`, with the current key.
    ///
    /// The two rows are taken whole rather than as ids and a salt, so that no
    /// caller can swap them, or pair the salt of one workspace with a
    /// challenge of another.
    pub fn seal(
        &self,
        workspace: &workspaces::Model,
        challenge: &challenges::Model,
        flag: &Flag,
    ) -> Result<Vec<u8>, CipherError> {
        let key = &self.current;
        let aad = authenticated(key.id, workspace, challenge)?;

        // Sized once: a buffer that grew would leave the clear text behind in
        // the memory it gave back.
        let text = flag.expose().as_bytes();
        let mut sealed = Vec::with_capacity(text.len() + TAG_BYTES);
        sealed.extend_from_slice(text);
        let nonce = key
            .workspace_key(workspace)
            .seal_in_place_append_tag(Aad::from(aad), &mut sealed)
            .map_err(|_| CipherError::Refused)?;

        let mut blob = Vec::with_capacity(OVERHEAD + text.len());
        blob.push(key.id.0);
        blob.extend_from_slice(nonce.as_ref());
        blob.extend_from_slice(&sealed);
        Ok(blob)
    }

    /// Opens what `seal` stored for this challenge, with the key it names.
    pub(crate) fn open(
        &self,
        workspace: &workspaces::Model,
        challenge: &challenges::Model,
        blob: &[u8],
    ) -> Result<Flag, CipherError> {
        if blob.len() <= OVERHEAD {
            return Err(CipherError::Malformed);
        }
        let id = KeyId(blob[0]);
        let aad = authenticated(id, workspace, challenge)?;
        let key = self.key(id).ok_or(CipherError::UnknownKey(id))?;
        let (nonce, sealed) = blob[ID_BYTES..].split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| CipherError::Malformed)?;

        let mut buffer = Zeroizing::new(sealed.to_vec());
        let clear = key
            .workspace_key(workspace)
            .open_in_place(nonce, Aad::from(aad), &mut buffer)
            .map_err(|_| CipherError::Refused)?;
        // Not `String::from_utf8`: its error holds the bytes, and shows them.
        let text = std::str::from_utf8(clear).map_err(|_| CipherError::Refused)?;
        Ok(Flag::from_opened(Zeroizing::new(text.to_owned())))
    }
}

/// What the tag covers beside the text. Refuses a challenge of another
/// workspace before anything is computed.
fn authenticated(
    id: KeyId,
    workspace: &workspaces::Model,
    challenge: &challenges::Model,
) -> Result<[u8; AAD_BYTES], CipherError> {
    if challenge.workspace_id != workspace.id {
        return Err(CipherError::ForeignChallenge);
    }
    let mut aad = [0u8; AAD_BYTES];
    aad[0] = id.0;
    aad[1..17].copy_from_slice(workspace.id.as_bytes());
    aad[17..].copy_from_slice(challenge.id.as_bytes());
    Ok(aad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::flag::FlagInput;
    use uuid::Uuid;

    // The fixed vector, computed with Node and OpenSSL. Never recompute it: it
    // is what the flags of every instance are stored in.
    const MASTER: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const SALT: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebf";
    const WORKSPACE: Uuid = Uuid::from_u128(0x0193a5b0_0000_7000_8000_000000000001);
    const CHALLENGE: Uuid = Uuid::from_u128(0x0193a5b0_0000_7000_8000_000000000002);
    const FLAG: &str = "CTF{f1x3d_v3ct0r_é}";
    const KEY_ID: &str = "bd";
    const WORKSPACE_KEY: &str = "196192ddd3f87566cc71ee3f417b406abd74977e56f8a53e0bc6caa6fbcc7e6e";
    const BLOB: &str = "bdc0c1c2c3c4c5c6c7c8c9cacbec968ba201120df63aceab53d75faf0140ee6c\
                        7491080c5575bd1cf475631c5e3c26b6bb";

    // Two keys of the tests, drawn for them.
    const FIRST: &str = "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588";
    const SECOND: &str = "e2947b06d15ca83f700e9d4eb62c81f319d86a57c40be3a27f3510cc68fb9d24";

    fn flag(text: &str) -> Flag {
        Flag::parse(&FlagInput::new(text.to_owned()))
            .expect("a valid flag")
            .expect("not blank")
    }

    fn key(text: &str) -> MasterKey {
        MasterKey::parse(text).expect("a valid key")
    }

    fn keys(current: &str, previous: Option<&str>) -> FlagKeys {
        FlagKeys::new(key(current), previous.map(key)).expect("two keys that go together")
    }

    fn vector_key() -> MasterKey {
        let mut bytes = Zeroizing::new([0u8; KEY_BYTES]);
        hex::decode_to_slice(MASTER, bytes.as_mut_slice()).expect("hexadecimal");
        MasterKey::from_bytes(bytes)
    }

    fn workspace(id: Uuid, key_salt: Vec<u8>) -> workspaces::Model {
        let now = chrono::Utc::now().into();
        workspaces::Model {
            id,
            team_id: None,
            owner_id: Some(Uuid::now_v7()),
            slug: "ws".to_owned(),
            name: "Workspace".to_owned(),
            description: None,
            color: "ember".to_owned(),
            r#type: "event".to_owned(),
            platform: None,
            mode: "solo".to_owned(),
            starts_at: None,
            ends_at: None,
            lock_after_end: false,
            default_writeup_visibility: "draft".to_owned(),
            archived: false,
            created_at: now,
            updated_at: now,
            avatar_version: None,
            event_url: None,
            key_salt,
        }
    }

    fn challenge(id: Uuid, workspace_id: Uuid) -> challenges::Model {
        let now = chrono::Utc::now().into();
        challenges::Model {
            id,
            workspace_id,
            slug: "baby-rop".to_owned(),
            name: "Baby ROP".to_owned(),
            description: None,
            connection_info: None,
            external_url: None,
            category: "pwn".to_owned(),
            difficulty: None,
            points: 100,
            status: "solved".to_owned(),
            flag_encrypted: None,
            created_by: None,
            solved_by: None,
            solved_at: Some(now),
            created_at: now,
            updated_at: now,
        }
    }

    /// Every step of the format against another implementation. The key id and
    /// the workspace's key hold the two `info` strings, on which nothing else
    /// here would notice a change.
    #[test]
    fn the_fixed_blob_opens() {
        let here = workspace(WORKSPACE, hex::decode(SALT).expect("hexadecimal"));
        let master = vector_key();
        assert_eq!(master.id().to_string(), KEY_ID);
        let mut derived = [0u8; KEY_BYTES];
        derive(
            master.bytes.as_slice(),
            &here.key_salt,
            FLAG_KEY_INFO,
            &mut derived,
        );
        assert_eq!(hex::encode(derived), WORKSPACE_KEY);

        let keys = FlagKeys::new(master, None).expect("one key");
        let blob = hex::decode(BLOB).expect("hexadecimal");
        let opened = keys.open(&here, &challenge(CHALLENGE, WORKSPACE), &blob);
        assert_eq!(opened.expect("it opens").expose(), FLAG);
    }

    /// A blob has the documented size, never comes twice, and opens to the
    /// same text, down to the longest one `ck_challenges_flag_length` admits.
    #[test]
    fn a_flag_comes_back_as_it_was_sealed() {
        let here = workspace(WORKSPACE, vec![7; 32]);
        let there = challenge(CHALLENGE, WORKSPACE);
        let keys = keys(FIRST, None);
        for (text, stored) in [
            ("x".to_owned(), 30),
            ("a\u{202e}\u{200b}é".to_owned(), 29 + 9),
            ("\u{1f6a9}".repeat(512), 2077),
        ] {
            let blob = keys.seal(&here, &there, &flag(&text)).expect("sealed");
            assert_eq!(blob.len(), stored);
            assert_eq!(KeyId(blob[0]), keys.current_id());
            assert_ne!(
                blob,
                keys.seal(&here, &there, &flag(&text)).expect("sealed"),
                "a nonce of its own each time"
            );
            let opened = keys.open(&here, &there, &blob).expect("it opens");
            assert_eq!(opened.expose(), text);
        }
    }

    /// The blob opens in its place and nowhere else.
    #[test]
    fn a_blob_that_moved_does_not_open() {
        let here = workspace(WORKSPACE, vec![7; 32]);
        let there = challenge(CHALLENGE, WORKSPACE);
        let keys = keys(FIRST, None);
        let blob = keys.seal(&here, &there, &flag("CTF{x}")).expect("sealed");

        let sibling = challenge(Uuid::now_v7(), WORKSPACE);
        assert_eq!(
            keys.open(&here, &sibling, &blob),
            Err(CipherError::Refused),
            "on another challenge of the workspace"
        );
        // The same salt and challenge: only the authenticated data differs.
        let elsewhere = Uuid::now_v7();
        assert_eq!(
            keys.open(
                &workspace(elsewhere, vec![7; 32]),
                &challenge(CHALLENGE, elsewhere),
                &blob
            ),
            Err(CipherError::Refused),
            "in another workspace"
        );
        assert_eq!(
            keys.open(&workspace(WORKSPACE, vec![8; 32]), &there, &blob),
            Err(CipherError::Refused),
            "under another salt"
        );

        let foreign = challenge(CHALLENGE, elsewhere);
        assert_eq!(
            keys.open(&here, &foreign, &blob),
            Err(CipherError::ForeignChallenge)
        );
        assert_eq!(
            keys.seal(&here, &foreign, &flag("CTF{x}")),
            Err(CipherError::ForeignChallenge)
        );
    }

    /// Any byte changed, any byte missing, and the flag does not open.
    #[test]
    fn a_blob_that_was_altered_does_not_open() {
        let here = workspace(WORKSPACE, vec![7; 32]);
        let there = challenge(CHALLENGE, WORKSPACE);
        let keys = keys(FIRST, None);
        let blob = keys.seal(&here, &there, &flag("CTF{x}")).expect("sealed");
        for at in 1..blob.len() {
            let mut altered = blob.clone();
            altered[at] ^= 1;
            assert_eq!(
                keys.open(&here, &there, &altered),
                Err(CipherError::Refused),
                "byte {at}"
            );
        }
        for length in 0..blob.len() {
            let refused = keys.open(&here, &there, &blob[..length]);
            let expected = if length <= OVERHEAD {
                CipherError::Malformed
            } else {
                CipherError::Refused
            };
            assert_eq!(refused, Err(expected), "{length} bytes");
        }
    }

    /// The id finds the key: the former one opens and never seals, one that is
    /// not configured is named, and a forged id does not pass for the key.
    #[test]
    fn the_key_id_says_which_key_opens() {
        let here = workspace(WORKSPACE, vec![7; 32]);
        let there = challenge(CHALLENGE, WORKSPACE);
        let (before, during, after) = (
            keys(FIRST, None),
            keys(SECOND, Some(FIRST)),
            keys(SECOND, None),
        );
        let old = before.seal(&here, &there, &flag("CTF{x}")).expect("sealed");

        let opened = during.open(&here, &there, &old).expect("the former key");
        assert_eq!(opened.expose(), "CTF{x}");
        assert_eq!(
            after.open(&here, &there, &old),
            Err(CipherError::UnknownKey(key(FIRST).id()))
        );
        let new = during.seal(&here, &there, &flag("CTF{x}")).expect("sealed");
        assert_eq!(KeyId(new[0]), key(SECOND).id());
        after.open(&here, &there, &new).expect("the new key alone");

        let mut forged = old;
        forged[0] = key(SECOND).id().0;
        for keys in [&during, &after] {
            assert_eq!(keys.open(&here, &there, &forged), Err(CipherError::Refused));
        }
    }

    /// Sealed bytes that are no text are refused without being shown.
    #[test]
    fn a_blob_that_holds_no_text_is_refused_without_showing_it() {
        let here = workspace(WORKSPACE, vec![7; 32]);
        let there = challenge(CHALLENGE, WORKSPACE);
        let keys = keys(FIRST, None);
        let mut sealed = b"CTF{\xff}".to_vec();
        let aad = authenticated(keys.current_id(), &here, &there).expect("its own workspace");
        let nonce = keys
            .current
            .workspace_key(&here)
            .seal_in_place_append_tag(Aad::from(aad), &mut sealed)
            .expect("sealed");
        let blob = [&[keys.current_id().0], &nonce.as_ref()[..], &sealed].concat();

        let refused = keys.open(&here, &there, &blob).expect_err("refused");
        assert_eq!(refused, CipherError::Refused);
        // `CTF{` as text, and as the list of numbers a `Debug` of bytes gives.
        let told = format!("{refused:?} {refused}");
        assert!(!told.contains("CTF") && !told.contains("67, 84"), "{told}");
    }

    /// Only a drawn key is taken, and no refusal quotes the value.
    #[test]
    fn a_key_that_was_not_drawn_is_refused() {
        let halves = &FIRST[..32];
        for (text, why) in [
            ("", MasterKeyError::Format),
            ("change-me-with-openssl-rand-hex-32", MasterKeyError::Format),
            (&FIRST[..62], MasterKeyError::Format),
            (&format!("{FIRST}00"), MasterKeyError::Format),
            (&format!("{FIRST}\n"), MasterKeyError::Format),
            (&format!(" {}", &FIRST[1..]), MasterKeyError::Format),
            (&FIRST.replace('5', "g"), MasterKeyError::Format),
            (&"0".repeat(64), MasterKeyError::NotRandom),
            // Neither a repeated half nor a regular sequence.
            (&format!("{}1", "0".repeat(63)), MasterKeyError::NotRandom),
            (&"0123456789abcdef".repeat(4), MasterKeyError::NotRandom),
            (&"deadbeef".repeat(8), MasterKeyError::NotRandom),
            (&halves.repeat(2), MasterKeyError::NotRandom),
            (MASTER, MasterKeyError::NotRandom),
        ] {
            let refused = MasterKey::parse(text).err();
            assert_eq!(refused, Some(why), "{text:?}");
            let told = format!("{why:?} {why}");
            assert!(text.len() < 8 || !told.contains(&text[..8]), "{told}");
        }
        assert_eq!(key(&FIRST.to_uppercase()).id(), key(FIRST).id());
        for _ in 0..20_000 {
            let drawn = hex::encode(rand::random::<[u8; KEY_BYTES]>());
            assert!(MasterKey::parse(&drawn).is_ok(), "{drawn}");
        }
    }

    /// The same key twice, and two keys of one id, which would make every flag
    /// of the one look like a damaged flag of the other.
    #[test]
    fn two_keys_that_cannot_be_told_apart_are_refused() {
        assert_eq!(
            FlagKeys::new(key(FIRST), Some(key(FIRST))).err(),
            Some(KeyPairError::Same)
        );
        let twin = std::iter::repeat_with(|| hex::encode(rand::random::<[u8; KEY_BYTES]>()))
            .take(20_000)
            .map(|drawn| key(&drawn))
            .find(|drawn| drawn.id() == key(FIRST).id())
            .expect("one key in 256 has the same id");
        assert_eq!(
            FlagKeys::new(key(FIRST), Some(twin)).err(),
            Some(KeyPairError::SameId(key(FIRST).id()))
        );
    }

    #[test]
    fn the_keys_show_their_ids_alone() {
        let keys = keys(SECOND, Some(FIRST));
        assert_eq!(
            format!("{keys:?}"),
            format!(
                "FlagKeys {{ current: MasterKey({}), previous: Some(MasterKey({})) }}",
                key(SECOND).id(),
                key(FIRST).id()
            )
        );
        assert_eq!(KeyId(0x0a).to_string(), "0a");
    }

    /// As the messages write it, and as an operator types it back.
    #[test]
    fn a_key_id_reads_as_it_is_written() {
        for byte in 0..=u8::MAX {
            let id = KeyId::from_byte(byte);
            assert_eq!(id.to_string().parse(), Ok(id));
        }
        for text in ["", "b", "b8b8", "0xb8", " b8", "g8"] {
            assert_eq!(text.parse::<KeyId>(), Err(InvalidKeyId), "{text:?}");
        }
    }
}

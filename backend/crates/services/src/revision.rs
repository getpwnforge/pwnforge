// backend/crates/services/src/revision.rs

//! The number of the version a text is at, so that a change made from an older
//! version is refused instead of erasing what came between. Notes have one;
//! writeups are meant to take the same.
//!
//! # What the caller must hold
//!
//! `next` compares two numbers and locks nothing. Before calling it, in the
//! transaction that will write:
//!
//! 1. lock a row that every writer of the text locks, in a mode that excludes
//!    another writer. For a note it is its challenge, `FOR NO KEY UPDATE`,
//!    through `challenge_service::locked_challenge`; for a writeup, which has
//!    no such parent, it is the writeup's own row in the same mode;
//! 2. only then read the current revision. One read before the wait is the one
//!    the other writer has just replaced;
//! 3. write the number `next` returns in the same statement as the text, and
//!    commit both together.
//!
//! Without the lock, two changes made from version 3 both read 3, both pass
//! and both write 4: the second erases the first, which is what the number is
//! there to prevent, and nothing shows it.
//!
//! # What does not move it
//!
//! Only a change of the text the author edits. A tag, or the author's account
//! going away, would otherwise make a text being written stale for nothing.

/// Why a change does not get a number. Neither holds anything of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RevisionError {
    /// 409, as `stale_revision`, with `current`: the text moved since the
    /// version the change was made from, or never was at that version.
    #[error("made from revision {expected}, now at {current}")]
    Stale { expected: i32, current: i32 },

    /// 409, as `revision_exhausted`: the column holds no higher number. Not a
    /// wrap to a negative one, nor a failed query: the text stays readable and
    /// can still be copied elsewhere or deleted.
    #[error("no revision is left")]
    Exhausted,
}

/// The number the changed text takes. `current` is the row's, read under the
/// lock described above; `expected` is the one the client says it started
/// from. There is no other way to get the number, so none to forget the
/// comparison.
pub fn next(current: i32, expected: i32) -> Result<i32, RevisionError> {
    if current != expected {
        return Err(RevisionError::Stale { expected, current });
    }
    current.checked_add(1).ok_or(RevisionError::Exhausted)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Behind or ahead, a number that is not the current one is refused, and
    /// the answer says which one is.
    #[test]
    fn only_the_current_revision_gets_the_next() {
        assert_eq!(next(1, 1), Ok(2));
        assert_eq!(next(i32::MAX - 1, i32::MAX - 1), Ok(i32::MAX));
        for expected in [1, 3, 0, -1, i32::MIN, i32::MAX] {
            assert_eq!(
                next(2, expected),
                Err(RevisionError::Stale {
                    expected,
                    current: 2
                })
            );
        }
    }

    /// The last number is refused rather than wrapped, and a stale change is
    /// still told that it is stale.
    #[test]
    fn the_last_revision_has_no_next() {
        assert_eq!(next(i32::MAX, i32::MAX), Err(RevisionError::Exhausted));
        assert_eq!(
            next(i32::MAX, 1),
            Err(RevisionError::Stale {
                expected: 1,
                current: i32::MAX
            })
        );
    }
}

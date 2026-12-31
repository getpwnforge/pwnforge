// backend/crates/services/src/quotas.rs

//! How many rows one owner may have: every bound of the instance that is a
//! count, in one place.
//!
//! They keep an account from filling the database, and hold what the memory
//! budget and the unpaged lists assume. They are constants for now; a setting
//! would replace them here. The bounds on attachments already are settings:
//! see `config::AttachmentQuotas`.
//!
//! A bound is only worth the lock it is counted under. Two requests that
//! count without one both see the last place free: each constant names its
//! lock.

/// The teams one account may create. Locked on the account's row.
///
/// Counts the teams they *created*, not the ones they belong to: being
/// invited is not up to the invitee, so charging it to them would let anyone
/// else exhaust their quota. Set above what organisers running several events
/// at once need.
pub const MAX_TEAMS_PER_USER: u64 = 20;

/// The solo workspaces one account may own, archived ones counted: archiving
/// would otherwise empty the quota. Locked on the account's row.
pub const MAX_SOLO_WORKSPACES_PER_USER: u64 = 100;

/// The workspaces one team may have, archived ones counted, whoever created
/// them: a workspace does not say who did. Locked on the team's row.
pub const MAX_WORKSPACES_PER_TEAM: u64 = 500;

/// The challenges one workspace may have, solved ones counted. A whole training
/// platform fits in it. Locked by `tag_service::lock_catalogue`.
pub const MAX_CHALLENGES_PER_WORKSPACE: u64 = 2_000;

/// The notes one challenge may have. Locked on the challenge's row.
pub const MAX_NOTES_PER_CHALLENGE: u64 = 200;

/// The tags a workspace may have, the system ones not counted. Locked by
/// `tag_service::lock_catalogue`.
pub const MAX_TAGS_PER_WORKSPACE: u64 = 200;

/// The tags one challenge may carry, the system ones counted. No lock: a set
/// is replaced whole. `SetTagsInput` has the same bound.
pub const MAX_TAGS_PER_CHALLENGE: usize = 20;

/// The same for one note.
pub const MAX_TAGS_PER_NOTE: usize = 20;

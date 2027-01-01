// crates/domain/src/dto/activity.rs

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

use crate::dto::challenge::ChallengeStatus;
use crate::dto::person::Person;

/// What a change of a challenge can name: a metadata field, its tags or its
/// flag. By name only: nothing says which tags, nor whether the flag was
/// replaced or erased.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChallengeField {
    Name,
    Description,
    ConnectionInfo,
    ExternalUrl,
    Category,
    Difficulty,
    Points,
    Tags,
    Flag,
}

/// Which page of a challenge's history.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    /// `next_cursor` of the page before; absent for the first.
    pub cursor: Option<String>,
    #[serde(default = "default_limit")]
    #[validate(range(min = 1, max = 100))]
    pub limit: u64,
}

impl HistoryQuery {
    pub const DEFAULT_LIMIT: u64 = 50;
    pub const MAX_LIMIT: u64 = 100;
}

fn default_limit() -> u64 {
    HistoryQuery::DEFAULT_LIMIT
}

/// What happened, under the name the feed gives it. Someone whose account is
/// deleted is `null`; someone who left is still named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "type")]
pub enum ChallengeEvent {
    /// The name and the category it had then.
    #[serde(rename = "challenge.created")]
    Created { name: String, category: String },
    /// Which fields changed, not what they hold.
    #[serde(rename = "challenge.updated")]
    Updated { fields: Vec<ChallengeField> },
    #[serde(rename = "challenge.status_changed")]
    StatusChanged {
        from: ChallengeStatus,
        to: ChallengeStatus,
    },
    /// The points it was worth then.
    #[serde(rename = "challenge.solved")]
    Solved { points: i32 },
    /// Whose solve was taken back.
    #[serde(rename = "challenge.unsolved")]
    Unsolved { solved_by: Option<Person> },
    #[serde(rename = "challenge.assigned")]
    Assigned { user: Option<Person> },
    #[serde(rename = "challenge.unassigned")]
    Unassigned { user: Option<Person> },
    /// Seen only by a request that crosses the deletion: the challenge has no
    /// history to ask for afterwards.
    #[serde(rename = "challenge.deleted")]
    Deleted,
    /// `title` is the one it has now, `null` once the note is deleted.
    #[serde(rename = "note.added")]
    NoteAdded {
        note_id: Uuid,
        title: Option<String>,
    },
    /// Whose note it was.
    #[serde(rename = "note.deleted")]
    NoteDeleted {
        note_id: Uuid,
        author: Option<Person>,
    },
    /// `filename` is `null` once the file is deleted.
    #[serde(rename = "attachment.added")]
    AttachmentAdded {
        attachment_id: Uuid,
        filename: Option<String>,
    },
    /// Whose file it was.
    #[serde(rename = "attachment.deleted")]
    AttachmentDeleted {
        attachment_id: Uuid,
        uploader: Option<Person>,
    },
}

/// One line of a challenge's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ChallengeActivity {
    pub id: Uuid,
    pub at: DateTime<Utc>,
    /// Who did it. `null` once their account is deleted.
    pub actor: Option<Person>,
    #[serde(flatten)]
    pub event: ChallengeEvent,
}

/// A page of a challenge's history, the latest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ChallengeHistoryPage {
    pub items: Vec<ChallengeActivity>,
    /// Asks for the next page. `null` on the last one.
    pub next_cursor: Option<String>,
}

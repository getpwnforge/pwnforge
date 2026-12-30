// crates/domain/src/dto/attachment.rs

use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::entities::{challenge_attachments, users};

/// Who sent a file, shown even once they left the workspace. Same contract as
/// `ChallengeAssignee` for the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AttachmentUploader {
    pub user_id: Uuid,
    pub handle: String,
    pub first_name: String,
    pub last_name: String,
    /// Under `/api/v1/avatars/users/{user_id}/{avatar_version}/64.webp`.
    pub avatar_version: Option<Uuid>,
}

impl From<users::Model> for AttachmentUploader {
    fn from(user: users::Model) -> Self {
        Self {
            user_id: user.id,
            handle: user.username,
            first_name: user.first_name.unwrap_or_default(),
            last_name: user.last_name.unwrap_or_default(),
            avatar_version: user.avatar_version,
        }
    }
}

/// A file attached to a challenge.
///
/// No `Debug`, and in the list of `dto/mod.rs`: its name says what a team
/// works on, and stays out of the logs.
#[derive(Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AttachmentResponse {
    pub id: Uuid,
    /// As it was sent, but for the characters replaced by `_`. Two files of a
    /// challenge may have the same.
    pub filename: String,
    /// What the first bytes look like, `application/octet-stream` when they
    /// look like nothing known. An indication: the download is served as
    /// `application/octet-stream` whatever this says.
    pub content_type: String,
    pub size_bytes: i64,
    /// Lowercase hexadecimal, of the bytes the server received.
    pub sha256: String,
    /// `null` once the account of whoever sent it is gone.
    pub uploader: Option<AttachmentUploader>,
    pub created_at: DateTime<Utc>,
}

impl AttachmentResponse {
    pub fn new(model: challenge_attachments::Model, uploader: Option<AttachmentUploader>) -> Self {
        // Exhaustive on purpose: a column added to the table stops this from
        // compiling until someone decides whether it may be shown.
        let challenge_attachments::Model {
            id,
            workspace_id: _,
            challenge_id: _,
            uploader_id: _,
            filename,
            content_type,
            size_bytes,
            sha256,
            created_at,
        } = model;
        Self {
            id,
            filename,
            content_type,
            size_bytes,
            sha256: sha256.iter().map(|byte| format!("{byte:02x}")).collect(),
            uploader,
            created_at: created_at.into(),
        }
    }
}

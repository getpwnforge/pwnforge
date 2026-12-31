// crates/domain/src/dto/person.rs

use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::entities::users;

/// Someone who did something in a workspace: wrote a note, sent a file, created
/// or solved a challenge. Shown even once they left it, which is why they are
/// named here: the list of members no longer has them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Person {
    pub user_id: Uuid,
    pub handle: String,
    pub first_name: String,
    pub last_name: String,
    /// Under `/api/v1/avatars/users/{user_id}/{avatar_version}/64.webp`.
    pub avatar_version: Option<Uuid>,
}

impl From<users::Model> for Person {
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

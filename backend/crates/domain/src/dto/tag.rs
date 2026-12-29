// crates/domain/src/dto/tag.rs

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

use crate::entities::tags;

/// Payload for creating or renaming a tag. A tag is its slug: what is sent
/// here is normalised into one, and only the slug is stored.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TagInput {
    /// Refused when it makes no slug of 1 to 32 characters (422
    /// `invalid_tag_name`).
    #[validate(length(min = 1, max = 64))]
    pub name: String,
}

/// A tag as a workspace sees it. Named by its id wherever a request needs
/// one: the slug changes with a rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct TagResponse {
    pub id: Uuid,
    pub slug: String,
    /// Shared by every workspace of the instance, and read-only.
    pub is_system: bool,
}

impl From<tags::Model> for TagResponse {
    fn from(model: tags::Model) -> Self {
        // Exhaustive on purpose, as for a challenge: a new column has to be
        // decided on before it is shown.
        let tags::Model {
            id,
            workspace_id: _,
            slug,
            is_system,
        } = model;
        Self {
            id,
            slug,
            is_system,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field the service would ignore is refused, not dropped: a tag has no
    /// colour, and nobody makes a system tag through a request.
    #[test]
    fn an_unknown_field_is_refused() {
        for body in [
            r#"{"name": "xss", "is_system": true}"#,
            r#"{"name": "xss", "workspace_id": null}"#,
            r#"{"slug": "xss"}"#,
            "{}",
        ] {
            assert!(serde_json::from_str::<TagInput>(body).is_err(), "{body}");
        }
    }
}

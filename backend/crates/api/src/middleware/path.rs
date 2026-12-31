// crates/api/src/middleware/path.rs
use serde::{Deserialize, Deserializer};
use uuid::Uuid;

/// An id in a path, for `Path<(String, PathId)>`.
///
/// One that does not parse is read as the nil id, which no row bears: it gets
/// the answer of an id nobody uses, once the route's own refusals have been
/// made. With `Uuid` in its place, axum answers 400 by itself, before the
/// session is looked at, in plain text and with its parser's message.
///
/// utoipa cannot name it: such a route declares its `params(...)` itself, the
/// id as `Uuid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathId(pub Uuid);

impl<'de> Deserialize<'de> for PathId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(Self(Uuid::parse_str(&text).unwrap_or(Uuid::nil())))
    }
}

// crates/domain/src/dto/flag.rs

use chrono::{DateTime, Utc};
use serde::{Serialize, Serializer};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::dto::person::Person;
use crate::flag::Flag;

/// The answer to a reveal, and the only one that holds a flag. No `Debug`.
#[derive(Serialize, ToSchema)]
pub struct RevealedFlag {
    /// As it was typed. It may hold bidirectional or invisible characters:
    /// show it so that they are seen.
    #[serde(serialize_with = "in_clear")]
    #[schema(value_type = String)]
    flag: Flag,
}

impl From<Flag> for RevealedFlag {
    fn from(flag: Flag) -> Self {
        Self { flag }
    }
}

fn in_clear<S: Serializer>(flag: &Flag, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(flag.expose())
}

/// One flag read, by whom and when.
///
/// The address it was read from is kept too, and is not here: it is for an
/// administrator of the instance who investigates, not for a workspace's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FlagRevealResponse {
    pub id: Uuid,
    pub revealed_at: DateTime<Utc>,
    /// `null` once their account is gone.
    pub user: Option<Person>,
    /// The challenge the flag was read on. Always given: two traces of one
    /// deleted challenge are still seen to be of the same.
    pub challenge_id: Uuid,
    /// How to name it and where to find it; `null` once it is deleted.
    pub challenge: Option<RevealedChallenge>,
}

/// The challenge a flag was read on, while there is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct RevealedChallenge {
    pub slug: String,
    pub name: String,
}

/// Reveals, the latest first. They are kept 90 days.
#[derive(Debug, Serialize, ToSchema)]
pub struct FlagRevealPage {
    pub reveals: Vec<FlagRevealResponse>,
    /// Asks for the page that follows; `null` on the last one.
    pub next_cursor: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flag::FlagInput;

    #[test]
    fn a_revealed_flag_is_the_text_typed() {
        let text = "CTF{\"\\ \u{202e}é}";
        let flag = Flag::parse(&FlagInput::new(text.to_owned()))
            .expect("accepted")
            .expect("not blank");
        let answer = serde_json::to_value(RevealedFlag::from(flag)).expect("serializable");
        assert_eq!(answer, serde_json::json!({ "flag": text }));
    }
}

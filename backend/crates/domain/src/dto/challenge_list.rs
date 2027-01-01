// crates/domain/src/dto/challenge_list.rs

use std::collections::HashMap;
use std::fmt;

use chrono::{DateTime, Utc};
use sea_orm::FromQueryResult;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::{Validate, ValidationError};

use crate::dto::challenge::{
    ChallengeAssignee, ChallengeStatus, Difficulty, is_upsolve, time_to_solve_secs,
};
use crate::dto::person::Person;
use crate::dto::tag::TagResponse;
use crate::entities::{tags, workspaces};
use crate::text::no_nul;

/// A difficulty to look for, or the lack of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DifficultyFilter {
    Easy,
    Medium,
    Hard,
    Insane,
    /// Challenges that have none.
    None,
}

impl DifficultyFilter {
    /// The difficulty it names; `None` for the lack of one.
    pub fn difficulty(self) -> Option<Difficulty> {
        match self {
            Self::Easy => Some(Difficulty::Easy),
            Self::Medium => Some(Difficulty::Medium),
            Self::Hard => Some(Difficulty::Hard),
            Self::Insane => Some(Difficulty::Insane),
            Self::None => None,
        }
    }
}

/// Whose challenges to look for: `me`, `none`, or the id of someone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssigneeFilter {
    Me,
    /// Challenges nobody is seen to be assigned to: one whose only assignee
    /// lost their access is free.
    None,
    User(Uuid),
}

impl<'de> Deserialize<'de> for AssigneeFilter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        match text.as_str() {
            "me" => Ok(Self::Me),
            "none" => Ok(Self::None),
            id => Uuid::parse_str(id)
                .map(Self::User)
                .map_err(|_| serde::de::Error::custom("expected me, none or an id")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChallengeSort {
    #[default]
    CreatedAt,
    UpdatedAt,
    /// As a dictionary would, whatever the case and the accents.
    Name,
    Points,
    /// From easy to insane. A challenge without a difficulty comes last, in
    /// both directions.
    Difficulty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    Asc,
    #[default]
    Desc,
}

/// What a search looks for: words, all of which a challenge must hold.
///
/// It tells what a team is stuck on, and is in no log. `Debug` is masked, and
/// so is `Serialize`, which is there only because `validator` keeps the value
/// it refuses in its error.
#[derive(Clone, Deserialize, ToSchema)]
#[schema(value_type = String)]
pub struct SearchText(String);

impl SearchText {
    pub const MAX_CHARS: usize = 64;
    pub const MAX_WORDS: usize = 4;

    /// None in a blank text, which searches nothing.
    pub fn words(&self) -> impl Iterator<Item = &str> {
        self.0.split_whitespace()
    }

    fn check(&self) -> Result<(), ValidationError> {
        no_nul(&self.0)?;
        if self.0.chars().count() > Self::MAX_CHARS {
            return Err(ValidationError::new("length"));
        }
        if self.words().count() > Self::MAX_WORDS {
            return Err(ValidationError::new("too_many_words"));
        }
        Ok(())
    }
}

impl fmt::Debug for SearchText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SearchText([redacted])")
    }
}

impl Serialize for SearchText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("[redacted]")
    }
}

/// What to list of a workspace's challenges. Every field may be left out, and
/// an empty list filters nothing. What names nothing here, a tag of another
/// workspace included, matches nothing, without a word on whether it exists.
///
/// A body rather than parameters: a URL ends up in the logs of every proxy on
/// the way.
#[derive(Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChallengeSearchInput {
    /// Words to look for in the name, the description and the tags, whatever
    /// the case and the accents: all of them, each anywhere, inside a word
    /// too. At most 64 characters and 4 words. A word of one or two characters
    /// is not looked for in the description. Notes and `connection_info` are
    /// not searched.
    #[validate(custom(function = SearchText::check))]
    pub q: Option<SearchText>,
    /// Category slugs: any of them, whatever the case.
    #[serde(default)]
    #[validate(length(max = 50), custom(function = no_nul_in_any))]
    pub categories: Vec<String>,
    /// Any of them.
    #[serde(default)]
    #[validate(length(max = 10))]
    pub statuses: Vec<ChallengeStatus>,
    /// Any of them; `none` for the challenges without one.
    #[serde(default)]
    #[validate(length(max = 10))]
    pub difficulties: Vec<DifficultyFilter>,
    /// `me`, `none` for the challenges with no visible assignee, or the id of
    /// a member.
    #[schema(value_type = Option<String>)]
    pub assignee: Option<AssigneeFilter>,
    /// Tags the challenge must carry, all of them.
    #[serde(default)]
    #[validate(length(max = 10))]
    pub tag_ids: Vec<Uuid>,
    /// `created_at` when absent.
    #[serde(default)]
    pub sort: ChallengeSort,
    /// `desc` when absent, whatever the sort.
    #[serde(default)]
    pub order: SortOrder,
    /// How many to a page: 50 when absent.
    #[serde(default = "default_limit")]
    #[validate(range(min = 1, max = 100))]
    pub limit: u64,
    /// `next_cursor` of the page before, asked for with the same sort and
    /// order (422 `invalid_cursor` otherwise).
    pub cursor: Option<String>,
}

impl ChallengeSearchInput {
    pub const DEFAULT_LIMIT: u64 = 50;
    pub const MAX_LIMIT: u64 = 100;

    /// The words to look for, none when this only lists.
    pub fn words(&self) -> impl Iterator<Item = &str> {
        self.q.iter().flat_map(SearchText::words)
    }
}

fn default_limit() -> u64 {
    ChallengeSearchInput::DEFAULT_LIMIT
}

/// PostgreSQL refuses to compare a text that holds U+0000.
fn no_nul_in_any(values: &[String]) -> Result<(), ValidationError> {
    values.iter().try_for_each(|value| no_nul(value))
}

/// What the list reads of a challenge: its row without the long texts, and
/// without the flag, of which it reads whether there is one.
#[derive(FromQueryResult)]
pub struct ChallengeHead {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub slug: String,
    pub name: String,
    pub category: String,
    pub difficulty: Option<String>,
    pub points: i32,
    pub status: String,
    pub created_by: Option<Uuid>,
    pub solved_by: Option<Uuid>,
    pub solved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub has_flag: bool,
}

/// What a summary shows beside the challenge's own row.
#[derive(Default)]
pub struct ChallengeExtras {
    /// The first of its visible assignees.
    pub assignees: Vec<ChallengeAssignee>,
    /// How many it has.
    pub assignee_count: u64,
    pub tags: Vec<tags::Model>,
    pub note_count: u64,
    pub attachment_count: u64,
}

/// A challenge as a list shows it: `ChallengeResponse` without its
/// `description`, `connection_info` and `external_url`, and with the first of
/// its assignees only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ChallengeSummary {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub category: String,
    pub difficulty: Option<Difficulty>,
    pub points: i32,
    pub status: ChallengeStatus,
    /// `null` once the creator's account is gone.
    pub created_by: Option<Person>,
    /// `null` until solved, and once the solver's account is gone.
    pub solved_by: Option<Person>,
    pub solved_at: Option<DateTime<Utc>>,
    /// Whole seconds from creation to solve; see `ChallengeResponse`.
    pub time_to_solve_secs: Option<i64>,
    /// Solved at or after the end of the workspace's event.
    pub is_upsolve: bool,
    pub has_flag: bool,
    /// The first five, in the order they were assigned. Whoever lost their
    /// access is neither here nor in the count.
    pub assignees: Vec<ChallengeAssignee>,
    pub assignee_count: u64,
    /// By slug.
    pub tags: Vec<TagResponse>,
    pub note_count: u64,
    pub attachment_count: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ChallengeSummary {
    /// How many assignees a summary names. A page has to have a size whatever
    /// the number of people in a team: see the budget in the services'
    /// `work_slots`.
    pub const ASSIGNEES: usize = 5;

    /// `None` in the same cases as `ChallengeResponse::try_from_model`, and the
    /// people found the same way.
    pub fn try_from_head(
        head: ChallengeHead,
        workspace: &workspaces::Model,
        people: &HashMap<Uuid, Person>,
        extras: ChallengeExtras,
    ) -> Option<Self> {
        let ChallengeHead {
            id,
            workspace_id,
            slug,
            name,
            category,
            difficulty,
            points,
            status,
            created_by,
            solved_by,
            solved_at,
            created_at,
            updated_at,
            has_flag,
        } = head;
        if workspace_id != workspace.id {
            return None;
        }
        let ends_at: Option<DateTime<Utc>> = workspace.ends_at.map(Into::into);
        let difficulty = match difficulty.as_deref() {
            None => None,
            Some(raw) => Some(Difficulty::parse(raw)?),
        };
        let person = |id: Option<Uuid>| id.and_then(|id| people.get(&id).cloned());

        Some(Self {
            id,
            slug,
            name,
            category,
            difficulty,
            points,
            status: ChallengeStatus::parse(&status)?,
            created_by: person(created_by),
            solved_by: person(solved_by),
            solved_at,
            time_to_solve_secs: solved_at.and_then(|solved| time_to_solve_secs(created_at, solved)),
            is_upsolve: is_upsolve(solved_at, ends_at),
            has_flag,
            assignees: extras.assignees,
            assignee_count: extras.assignee_count,
            tags: TagResponse::all_of(extras.tags, workspace)?,
            note_count: extras.note_count,
            attachment_count: extras.attachment_count,
            created_at,
            updated_at,
        })
    }
}

/// How many challenges of a workspace are in each status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, ToSchema)]
pub struct ChallengeCounts {
    pub todo: u64,
    pub in_progress: u64,
    pub solved: u64,
    pub blocked: u64,
}

/// How many challenges of a workspace are in a category, and how many of them
/// are solved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CategoryCounts {
    /// The slug of the category.
    pub category: String,
    pub total: u64,
    pub solved: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ChallengePage {
    pub items: Vec<ChallengeSummary>,
    /// Asks for the page that follows; `null` on the last one.
    pub next_cursor: Option<String>,
    /// Over the whole workspace, whatever the filters. With the first page
    /// only, `null` on the others.
    pub counts: Option<ChallengeCounts>,
    /// As `counts`, by category: one entry for each category that holds a
    /// challenge, in the order of the slugs.
    pub category_counts: Option<Vec<CategoryCounts>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(body: serde_json::Value) -> Result<ChallengeSearchInput, serde_json::Error> {
        serde_json::from_value(body)
    }

    #[test]
    fn every_field_may_be_left_out() {
        let input = read(json!({})).expect("nothing is required");
        assert_eq!(input.limit, 50);
        assert_eq!(input.sort, ChallengeSort::CreatedAt);
        assert_eq!(input.order, SortOrder::Desc);
        assert!(input.assignee.is_none() && input.cursor.is_none());
        assert!(input.validate().is_ok());
    }

    #[test]
    fn what_is_not_a_filter_is_refused() {
        for body in [
            json!({ "category": "pwn" }),
            json!({ "statuses": ["done"] }),
            json!({ "difficulties": ["easy", null] }),
            json!({ "assignee": "someone" }),
            json!({ "assignee": "ME" }),
            json!({ "sort": "status" }),
            json!({ "order": "random" }),
            json!({ "limit": -1 }),
            json!({ "tag_ids": ["pwn"] }),
        ] {
            assert!(read(body.clone()).is_err(), "{body}");
        }
    }

    #[test]
    fn every_filter_has_a_bound() {
        let id = Uuid::nil();
        for (fits, body) in [
            (true, json!({ "limit": 1 })),
            (true, json!({ "limit": 100 })),
            (false, json!({ "limit": 0 })),
            (false, json!({ "limit": 101 })),
            (true, json!({ "tag_ids": vec![id; 10] })),
            (false, json!({ "tag_ids": vec![id; 11] })),
            (true, json!({ "categories": vec!["pwn"; 50] })),
            (false, json!({ "categories": vec!["pwn"; 51] })),
            (false, json!({ "categories": ["pwn", "a\0b"] })),
            (false, json!({ "statuses": vec!["todo"; 11] })),
            (false, json!({ "difficulties": vec!["none"; 11] })),
        ] {
            let input = read(body.clone()).expect("the right shape");
            assert_eq!(input.validate().is_ok(), fits, "{body}");
        }
    }

    #[test]
    fn an_assignee_is_oneself_nobody_or_an_id() {
        let id = Uuid::now_v7();
        for (text, expected) in [
            ("me".to_owned(), AssigneeFilter::Me),
            ("none".to_owned(), AssigneeFilter::None),
            (id.to_string(), AssigneeFilter::User(id)),
        ] {
            let input = read(json!({ "assignee": text })).expect("a filter");
            assert_eq!(input.assignee, Some(expected));
        }
    }

    /// The largest page there is fits in what the budget of `work_slots` gives
    /// an answer: every name of four-byte characters, every tag, and as many
    /// assignees as are shown.
    ///
    /// Nothing sets a first or a last name yet. Whoever does bounds them, and
    /// counts them here.
    #[test]
    fn the_largest_page_fits_its_share_of_the_memory() {
        let at = DateTime::from_timestamp_micros(1_798_000_000_123_456).expect("a date");
        let id = Uuid::now_v7();
        let person = Person {
            user_id: id,
            handle: "h".repeat(32),
            first_name: String::new(),
            last_name: String::new(),
            avatar_version: Some(id),
        };
        let item = ChallengeSummary {
            id,
            slug: "s".repeat(80),
            name: "\u{1f6a9}".repeat(200),
            category: "c".repeat(32),
            difficulty: Some(Difficulty::Medium),
            points: i32::MAX,
            status: ChallengeStatus::InProgress,
            created_by: Some(person.clone()),
            solved_by: Some(person.clone()),
            solved_at: Some(at),
            time_to_solve_secs: Some(i64::from(u32::MAX)),
            is_upsolve: false,
            has_flag: false,
            assignees: vec![
                ChallengeAssignee {
                    user_id: id,
                    handle: person.handle.clone(),
                    first_name: String::new(),
                    last_name: String::new(),
                    avatar_version: Some(id),
                    assigned_at: at,
                };
                ChallengeSummary::ASSIGNEES
            ],
            assignee_count: 1_000,
            tags: vec![
                TagResponse {
                    id,
                    slug: "t".repeat(32),
                    is_system: false,
                };
                20
            ],
            note_count: 200,
            attachment_count: 1_000,
            created_at: at,
            updated_at: at,
        };
        let page = ChallengePage {
            items: vec![item; ChallengeSearchInput::MAX_LIMIT as usize],
            next_cursor: Some("c".repeat(1_200)),
            counts: Some(ChallengeCounts::default()),
            // Nothing bounds the categories of an instance. Fifty is what the
            // list filters by at most.
            category_counts: Some(vec![
                CategoryCounts {
                    category: "c".repeat(32),
                    total: 2_000,
                    solved: 2_000,
                };
                50
            ]),
        };
        let bytes = serde_json::to_vec(&page).expect("serializable").len();
        assert!(bytes <= 512 * 1024, "{bytes} bytes");
    }

    /// The error of a refused text goes to whoever wants to log it, and
    /// `validator` puts the value in it.
    #[test]
    fn a_refused_search_does_not_repeat_its_text() {
        for (q, code) in [
            ("canary".repeat(11), "length"),
            ("canary a b c d".to_owned(), "too_many_words"),
            ("canary\0".to_owned(), "nul_character"),
        ] {
            let input: ChallengeSearchInput =
                serde_json::from_value(serde_json::json!({ "q": q })).expect("a text");
            let refused = input.validate().expect_err("refused");
            let said = format!("{refused} {refused:?} {:?}", input.q);
            assert!(said.contains(code), "{said}");
            assert!(!said.contains("canary"), "{said}");
        }
    }
}

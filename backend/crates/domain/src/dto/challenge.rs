// crates/domain/src/dto/challenge.rs

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

use crate::dto::person::Person;
use crate::dto::tag::TagResponse;
use crate::entities::{categories, challenges, tags, workspaces};
use crate::flag::FlagInput;
use crate::serde_helpers::{deserialize_some, deserialize_some_trimmed};

/// Where a challenge stands. `solved` is reached only by solving it, which
/// records who and when; see `OpenStatus` for the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChallengeStatus {
    Todo,
    InProgress,
    Solved,
    Blocked,
}

/// The statuses a challenge can be moved to freely. Not `solved`: a type
/// without it is what keeps a status change from claiming a solve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpenStatus {
    Todo,
    InProgress,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Easy,
    Medium,
    Hard,
    Insane,
}

impl ChallengeStatus {
    /// The value `challenges.status` stores, which `ck_challenges_status`
    /// admits.
    pub fn as_str(&self) -> &'static str {
        match self {
            ChallengeStatus::Todo => "todo",
            ChallengeStatus::InProgress => "in_progress",
            ChallengeStatus::Solved => "solved",
            ChallengeStatus::Blocked => "blocked",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "todo" => Some(Self::Todo),
            "in_progress" => Some(Self::InProgress),
            "solved" => Some(Self::Solved),
            "blocked" => Some(Self::Blocked),
            _ => None,
        }
    }
}

impl From<OpenStatus> for ChallengeStatus {
    fn from(status: OpenStatus) -> Self {
        match status {
            OpenStatus::Todo => ChallengeStatus::Todo,
            OpenStatus::InProgress => ChallengeStatus::InProgress,
            OpenStatus::Blocked => ChallengeStatus::Blocked,
        }
    }
}

impl Difficulty {
    /// The value `challenges.difficulty` stores, which
    /// `ck_challenges_difficulty` admits.
    pub fn as_str(&self) -> &'static str {
        match self {
            Difficulty::Easy => "easy",
            Difficulty::Medium => "medium",
            Difficulty::Hard => "hard",
            Difficulty::Insane => "insane",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "easy" => Some(Self::Easy),
            "medium" => Some(Self::Medium),
            "hard" => Some(Self::Hard),
            "insane" => Some(Self::Insane),
            _ => None,
        }
    }
}

/// Payload for creating a challenge. It always starts as `todo`.
///
/// No flag field, and unknown fields refused: a `flag` sent here is an error,
/// not something silently dropped. The service checks every bound again,
/// since it may be called without this validation.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateChallengeInput {
    /// Trimmed, and refused without a visible character (422
    /// `invalid_challenge_name`).
    #[validate(length(min = 1, max = 200))]
    pub name: String,
    /// A category slug, matched without regard to case (422
    /// `unknown_category`).
    #[validate(length(min = 1, max = 32))]
    pub category: String,
    pub difficulty: Option<Difficulty>,
    #[serde(default)]
    #[validate(range(min = 0))]
    pub points: i32,
    /// Markdown, stored as written; blank reads as none. U+0000 is refused
    /// (422 `invalid_description`).
    #[validate(length(max = 20000))]
    pub description: Option<String>,
    /// Trimmed, CRLF turned into LF; blank reads as none. Refused with a
    /// control character other than a newline or a tab, or a bidirectional
    /// control (422 `invalid_connection_info`).
    #[validate(length(max = 2000))]
    pub connection_info: Option<String>,
    /// An absolute http(s) URL, normalised (422 `invalid_external_url`);
    /// blank reads as none.
    pub external_url: Option<String>,
}

/// Payload for changing a challenge's metadata. Absent leaves a field
/// unchanged, null clears a nullable one, a value replaces it. Status, solve
/// and assignment have operations of their own; the flag is not here.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateChallengeInput {
    #[validate(length(min = 1, max = 200))]
    pub name: Option<String>,
    #[validate(length(min = 1, max = 32))]
    pub category: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<Difficulty>)]
    pub difficulty: Option<Option<Difficulty>>,
    #[validate(range(min = 0))]
    pub points: Option<i32>,
    /// Markdown, stored as written; blank clears it. Refused as in a creation.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<String>)]
    #[validate(length(max = 20000))]
    pub description: Option<Option<String>>,
    /// Same rules as in a creation; blank clears it.
    #[serde(default, deserialize_with = "deserialize_some_trimmed")]
    #[schema(value_type = Option<String>)]
    #[validate(length(max = 2000))]
    pub connection_info: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<String>)]
    pub external_url: Option<Option<String>>,
}

/// Payload for moving a challenge to another status. Never to `solved`, which
/// is an unknown value here: solving is an operation of its own.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetStatusInput {
    pub status: OpenStatus,
}

/// Payload for solving a challenge. The flag is optional: absent, null and
/// blank all solve without one.
///
/// Checked by the service alone (422 `flag_too_long`, `invalid_flag`):
/// `#[validate]` would hold the flag in its error.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SolveInput {
    /// At most 512 characters, once its edges are trimmed.
    #[schema(value_type = Option<String>)]
    pub flag: Option<FlagInput>,
}

/// Payload for correcting the flag of a solved challenge: a value replaces
/// it, null or blank clears it. Never absent, so that an empty body does not
/// erase a flag nobody can find again.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetFlagInput {
    /// Same rules as in a solve.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(value_type = Option<String>, required = true)]
    pub flag: Option<FlagInput>,
}

/// A category a challenge may have. The instance seeds them, nobody edits them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CategoryResponse {
    pub slug: String,
    /// The name of a colour of the interface, not a CSS value.
    pub color: String,
}

impl From<categories::Model> for CategoryResponse {
    fn from(model: categories::Model) -> Self {
        // Their order is the one they come in.
        let categories::Model {
            slug,
            color,
            display_order: _,
        } = model;
        Self { slug, color }
    }
}

/// Someone assigned to a challenge, who still has access to its workspace.
/// Same contract as `EffectiveMember` for the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ChallengeAssignee {
    pub user_id: Uuid,
    pub handle: String,
    pub first_name: String,
    pub last_name: String,
    /// Under `/api/v1/avatars/users/{user_id}/{avatar_version}/64.webp`.
    pub avatar_version: Option<Uuid>,
    pub assigned_at: DateTime<Utc>,
}

/// One challenge as every operation returns it.
///
/// Never carries the flag, encrypted or not: `try_from_model` destructures
/// the row field by field and keeps only whether there is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ChallengeResponse {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub connection_info: Option<String>,
    pub external_url: Option<String>,
    pub category: String,
    pub difficulty: Option<Difficulty>,
    pub points: i32,
    pub status: ChallengeStatus,
    /// `null` once the creator's account is gone.
    pub created_by: Option<Person>,
    /// `null` until solved, and once the solver's account is gone.
    pub solved_by: Option<Person>,
    pub solved_at: Option<DateTime<Utc>>,
    /// Whole seconds from creation to solve, rounded as the generated column
    /// `challenges.time_to_solve_secs` rounds them. `null` when unsolved, and
    /// when negative: an import may date a solve before the row.
    pub time_to_solve_secs: Option<i64>,
    /// Solved at or after the end of the workspace's event, so outside its
    /// statistics. Derived, never stored: a corrected `ends_at` reclassifies.
    pub is_upsolve: bool,
    /// Whether a flag was kept with the solve. Reading it is another request,
    /// which leaves a trace.
    pub has_flag: bool,
    /// In the order they were assigned. Whoever lost their access is left out,
    /// and comes back with it.
    pub assignees: Vec<ChallengeAssignee>,
    /// By slug.
    pub tags: Vec<TagResponse>,
    /// How many notes it has.
    pub note_count: u64,
    /// How many files are attached to it.
    pub attachment_count: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ChallengeResponse {
    /// `None` when a stored status or difficulty is unrecognised, when the
    /// challenge is not one of `workspace`'s, or when a tag may not be shown
    /// there (see `TagResponse::all_of`); the caller turns each into a data
    /// integrity error.
    ///
    /// The creator and the solver are looked up in `people` by the challenge's
    /// own columns, so neither can be shown as someone else.
    ///
    /// The workspace is taken whole rather than its `ends_at`, so the upsolve
    /// cannot be judged against some other instant.
    pub fn try_from_model(
        model: challenges::Model,
        workspace: &workspaces::Model,
        people: &HashMap<Uuid, Person>,
        assignees: Vec<ChallengeAssignee>,
        tags: Vec<tags::Model>,
        note_count: u64,
        attachment_count: u64,
    ) -> Option<Self> {
        // Exhaustive on purpose: a column added to the table stops this from
        // compiling until someone decides whether it may be shown. The flag
        // may not, only that there is one.
        let challenges::Model {
            id,
            workspace_id,
            slug,
            name,
            description,
            connection_info,
            external_url,
            category,
            difficulty,
            points,
            status,
            flag_encrypted,
            created_by,
            solved_by,
            solved_at,
            created_at,
            updated_at,
        } = model;

        if workspace_id != workspace.id {
            return None;
        }
        let ends_at: Option<DateTime<Utc>> = workspace.ends_at.map(Into::into);
        let status = ChallengeStatus::parse(&status)?;
        let difficulty = match difficulty.as_deref() {
            None => None,
            Some(raw) => Some(Difficulty::parse(raw)?),
        };
        let created_at: DateTime<Utc> = created_at.into();
        let solved_at: Option<DateTime<Utc>> = solved_at.map(Into::into);

        let person = |id: Option<Uuid>| id.and_then(|id| people.get(&id).cloned());

        Some(Self {
            id,
            slug,
            name,
            description,
            connection_info,
            external_url,
            category,
            difficulty,
            points,
            status,
            created_by: person(created_by),
            solved_by: person(solved_by),
            solved_at,
            time_to_solve_secs: solved_at.and_then(|solved| time_to_solve_secs(created_at, solved)),
            is_upsolve: is_upsolve(solved_at, ends_at),
            has_flag: flag_encrypted.is_some(),
            assignees,
            tags: TagResponse::all_of(tags, workspace)?,
            note_count,
            attachment_count,
            created_at,
            updated_at: updated_at.into(),
        })
    }
}

/// `date_part('epoch', solved_at - created_at)::bigint`, as the generated
/// column computes it: a cast from `double precision` rounds half to even
/// (0.5 s is 0, 1.5 s and 2.5 s are 2). `None` when the result is negative.
pub(super) fn time_to_solve_secs(
    created_at: DateTime<Utc>,
    solved_at: DateTime<Utc>,
) -> Option<i64> {
    let micros = (solved_at - created_at).num_microseconds()?;
    let secs = (micros as f64 / 1_000_000.0).round_ties_even() as i64;
    (secs >= 0).then_some(secs)
}

/// The event's window is half open: the lock and the upsolve both start at
/// `ends_at` itself. No `ends_at`, no upsolve.
pub(super) fn is_upsolve(solved_at: Option<DateTime<Utc>>, ends_at: Option<DateTime<Utc>>) -> bool {
    matches!((solved_at, ends_at), (Some(solved), Some(end)) if solved >= end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap()
    }

    /// A workspace whose event ended at `ends_at`, if any.
    fn workspace(ends_at: Option<DateTime<Utc>>) -> workspaces::Model {
        workspaces::Model {
            id: Uuid::nil(),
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
            ends_at: ends_at.map(Into::into),
            lock_after_end: true,
            default_writeup_visibility: "draft".to_owned(),
            archived: false,
            created_at: t0().into(),
            updated_at: t0().into(),
            avatar_version: None,
            event_url: None,
            key_salt: vec![0; 32],
        }
    }

    fn model() -> challenges::Model {
        challenges::Model {
            id: Uuid::now_v7(),
            workspace_id: Uuid::nil(),
            slug: "baby-rop-x7k9".to_owned(),
            name: "Baby ROP".to_owned(),
            description: None,
            connection_info: None,
            external_url: None,
            category: "pwn".to_owned(),
            difficulty: Some("medium".to_owned()),
            points: 100,
            status: "solved".to_owned(),
            flag_encrypted: Some(vec![0xde, 0xad, 0xbe, 0xef]),
            created_by: None,
            solved_by: None,
            solved_at: Some((t0() + Duration::hours(1)).into()),
            created_at: t0().into(),
            updated_at: t0().into(),
        }
    }

    /// A flag sent with a creation or an update is refused, not dropped.
    #[test]
    fn a_flag_field_is_refused_in_create_and_update() {
        let create = serde_json::from_str::<CreateChallengeInput>(
            r#"{"name": "Baby ROP", "category": "pwn", "flag": "CTF{x}"}"#,
        );
        assert!(create.is_err(), "a flag in a creation must be refused");
        for field in ["flag", "flag_encrypted", "status", "solved_by"] {
            let update =
                serde_json::from_str::<UpdateChallengeInput>(&format!(r#"{{"{field}": "x"}}"#));
            assert!(update.is_err(), "{field} in an update must be refused");
        }
        let fine = serde_json::from_str::<CreateChallengeInput>(
            r#"{"name": "Baby ROP", "category": "pwn"}"#,
        )
        .expect("the required fields alone make a creation");
        assert_eq!(fine.points, 0, "points default to 0");
    }

    /// The response says whether there is a flag, and nothing of it: the blob
    /// is in the row, and in no form in the JSON.
    #[test]
    fn the_response_never_carries_the_flag() {
        let shown = |model: challenges::Model| {
            let response = ChallengeResponse::try_from_model(
                model,
                &workspace(None),
                &HashMap::new(),
                Vec::new(),
                Vec::new(),
                0,
                0,
            )
            .expect("a valid row converts");
            serde_json::to_value(&response).expect("the response serializes")
        };

        let with = shown(model());
        let named: Vec<_> = with
            .as_object()
            .expect("an object")
            .iter()
            .filter(|(key, _)| key.contains("flag"))
            .collect();
        assert_eq!(named, [(&"has_flag".to_owned(), &serde_json::json!(true))]);
        let text = with.to_string().to_lowercase();
        for form in ["deadbeef", "222,173,190,239", "3q2+7w"] {
            assert!(!text.contains(form), "the blob is in {text}");
        }

        let mut without = model();
        without.flag_encrypted = None;
        assert_eq!(shown(without)["has_flag"], false);
    }

    /// A solve does without a flag; a correction says what it wants. Neither
    /// takes anything but a text.
    #[test]
    fn a_correction_names_its_flag_and_a_solve_may_not() {
        let solve =
            |json| serde_json::from_str::<SolveInput>(json).map(|input| input.flag.is_some());
        let set =
            |json| serde_json::from_str::<SetFlagInput>(json).map(|input| input.flag.is_some());

        for (json, holds_one) in [
            (r#"{"flag": "CTF{x}"}"#, true),
            (r#"{"flag": null}"#, false),
        ] {
            assert_eq!(solve(json).expect("a solve"), holds_one, "{json}");
            assert_eq!(set(json).expect("a correction"), holds_one, "{json}");
        }
        assert!(!solve("{}").expect("a solve without a flag"));
        assert!(set("{}").is_err(), "an empty correction must not erase");
        for refused in [
            r#"{"flag": 918273645}"#,
            r#"{"flag": ["CTF{x}"]}"#,
            r#"{"flag": "CTF{x}", "solved_by": "x"}"#,
        ] {
            assert!(solve(refused).is_err(), "{refused}");
            assert!(set(refused).is_err(), "{refused}");
        }
    }

    /// Every stored value converts both ways, and nothing else does.
    #[test]
    fn stored_values_round_trip() {
        for status in [
            ChallengeStatus::Todo,
            ChallengeStatus::InProgress,
            ChallengeStatus::Solved,
            ChallengeStatus::Blocked,
        ] {
            assert_eq!(ChallengeStatus::parse(status.as_str()), Some(status));
        }
        for difficulty in [
            Difficulty::Easy,
            Difficulty::Medium,
            Difficulty::Hard,
            Difficulty::Insane,
        ] {
            assert_eq!(Difficulty::parse(difficulty.as_str()), Some(difficulty));
        }
        assert_eq!(ChallengeStatus::parse("stuck"), None);
        assert_eq!(Difficulty::parse("med"), None);

        let mut corrupt = model();
        corrupt.status = "stuck".to_owned();
        assert_eq!(
            ChallengeResponse::try_from_model(
                corrupt,
                &workspace(None),
                &HashMap::new(),
                Vec::new(),
                Vec::new(),
                0,
                0
            ),
            None
        );
    }

    /// A challenge is only ever shown with its own workspace, whose end
    /// decides the upsolve.
    #[test]
    fn the_response_is_built_against_the_challenges_own_workspace() {
        let mut elsewhere = workspace(None);
        elsewhere.id = Uuid::now_v7();
        assert_eq!(
            ChallengeResponse::try_from_model(
                model(),
                &elsewhere,
                &HashMap::new(),
                Vec::new(),
                Vec::new(),
                0,
                0
            ),
            None,
            "a challenge of another workspace does not convert"
        );
        let ended = t0() + Duration::minutes(30);
        let response = ChallengeResponse::try_from_model(
            model(),
            &workspace(Some(ended)),
            &HashMap::new(),
            Vec::new(),
            Vec::new(),
            0,
            0,
        )
        .expect("converts");
        assert!(
            response.is_upsolve,
            "solved an hour in, after an end at 30 minutes"
        );
    }

    /// The creator is the challenge's and so is the solver, whoever else is in
    /// the map; none is shown once the account is gone.
    #[test]
    fn a_challenge_names_who_created_and_who_solved_it() {
        let named = |user_id| Person {
            user_id,
            handle: format!("u-{user_id}"),
            first_name: String::new(),
            last_name: String::new(),
            avatar_version: None,
        };
        let [creator, solver, someone] = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
        let shown = |ids: &[Uuid]| {
            let people = ids.iter().map(|id| (*id, named(*id))).collect();
            let mut model = model();
            model.created_by = Some(creator);
            model.solved_by = Some(solver);
            let response = ChallengeResponse::try_from_model(
                model,
                &workspace(None),
                &people,
                Vec::new(),
                Vec::new(),
                0,
                0,
            )
            .expect("converts");
            (response.created_by, response.solved_by)
        };
        assert_eq!(
            shown(&[someone, solver, creator]),
            (Some(named(creator)), Some(named(solver)))
        );
        assert_eq!(shown(&[someone]), (None, None));
    }

    /// A tag of the workspace and a system one are shown, in the order given;
    /// one of another workspace stops the conversion.
    #[test]
    fn the_response_shows_no_tag_of_another_workspace() {
        let tag = |workspace_id: Option<Uuid>, slug: &str| tags::Model {
            id: Uuid::now_v7(),
            workspace_id,
            slug: slug.to_owned(),
            is_system: workspace_id.is_none(),
        };
        let here = workspace(None);
        let (own, system) = (tag(Some(here.id), "rop"), tag(None, "osint"));

        let shown = ChallengeResponse::try_from_model(
            model(),
            &here,
            &HashMap::new(),
            Vec::new(),
            vec![own.clone(), system.clone()],
            0,
            0,
        )
        .expect("both may be shown");
        assert_eq!(shown.tags, [own.clone().into(), system.into()]);

        let foreign = tag(Some(Uuid::now_v7()), "theirs");
        assert_eq!(
            ChallengeResponse::try_from_model(
                model(),
                &here,
                &HashMap::new(),
                Vec::new(),
                vec![own, foreign],
                0,
                0
            ),
            None
        );
    }

    /// Rounded half to even, like the column; negative omitted.
    #[test]
    fn time_to_solve_rounds_like_the_generated_column() {
        let at = |millis: i64| t0() + Duration::milliseconds(millis);
        for (millis, secs) in [
            (0, Some(0)),
            (500, Some(0)),
            (1_500, Some(2)),
            (2_500, Some(2)),
            (3_500, Some(4)),
            (3_600_000, Some(3_600)),
            (-400, Some(0)),
            (-500, Some(0)),
            (-1_000, None),
        ] {
            assert_eq!(time_to_solve_secs(t0(), at(millis)), secs, "{millis} ms");
        }
    }

    /// The upsolve starts at `ends_at` itself, and needs one.
    #[test]
    fn an_upsolve_starts_at_the_end_of_the_event() {
        let end = t0();
        assert!(!is_upsolve(
            Some(end - Duration::microseconds(1)),
            Some(end)
        ));
        assert!(is_upsolve(Some(end), Some(end)));
        assert!(is_upsolve(Some(end + Duration::hours(1)), Some(end)));
        assert!(!is_upsolve(Some(end), None), "no end, no upsolve");
        assert!(!is_upsolve(None, Some(end)), "not solved, not an upsolve");
    }
}

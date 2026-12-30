// crates/domain/src/dto/note.rs

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sea_orm::FromQueryResult;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

use crate::dto::tag::TagResponse;
use crate::entities::{challenge_notes, challenges, tags, users, workspaces};
use crate::text::no_nul;

// Nothing here that holds a title or a body has a `Debug`: a flag may be
// written in either, and one `?note` would put it in the logs. The list in
// `dto/mod.rs` holds it.

/// What a note is for. `other` when nobody says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    Analysis,
    Plan,
    Gotcha,
    Idea,
    Finding,
    Reference,
    #[default]
    Other,
}

impl NoteKind {
    /// The value `challenge_notes.kind` stores, which
    /// `ck_challenge_notes_kind` admits.
    pub fn as_str(&self) -> &'static str {
        match self {
            NoteKind::Analysis => "analysis",
            NoteKind::Plan => "plan",
            NoteKind::Gotcha => "gotcha",
            NoteKind::Idea => "idea",
            NoteKind::Finding => "finding",
            NoteKind::Reference => "reference",
            NoteKind::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "analysis" => Some(Self::Analysis),
            "plan" => Some(Self::Plan),
            "gotcha" => Some(Self::Gotcha),
            "idea" => Some(Self::Idea),
            "finding" => Some(Self::Finding),
            "reference" => Some(Self::Reference),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

/// Payload for writing a note on a challenge. The caller is its author. Its
/// tags are set apart, with `SetTagsInput`.
#[derive(Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateNoteInput {
    /// Trimmed, and refused without a visible character (422
    /// `invalid_note_title`).
    #[validate(length(min = 1, max = 200))]
    pub title: String,
    #[serde(default)]
    pub kind: NoteKind,
    /// Markdown, stored as written, empty included.
    #[serde(default)]
    #[validate(length(max = 100000), custom(function = no_nul))]
    pub body: String,
}

/// Payload for changing a note. Absent leaves a field unchanged.
#[derive(Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateNoteInput {
    /// The `revision` the change was made from, as the note was read. When the
    /// note has moved since, nothing is written (409 `stale_revision`).
    pub revision: i32,
    #[validate(length(min = 1, max = 200))]
    pub title: Option<String>,
    pub kind: Option<NoteKind>,
    #[validate(length(max = 100000), custom(function = no_nul))]
    pub body: Option<String>,
}

/// Who wrote a note, shown even once they left the workspace. Same contract
/// as `ChallengeAssignee` for the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NoteAuthor {
    pub user_id: Uuid,
    pub handle: String,
    pub first_name: String,
    pub last_name: String,
    /// Under `/api/v1/avatars/users/{user_id}/{avatar_version}/64.webp`.
    pub avatar_version: Option<Uuid>,
}

impl From<users::Model> for NoteAuthor {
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

/// A note as a list shows it: the start of its body, never the whole.
#[derive(Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NoteSummary {
    pub id: Uuid,
    pub kind: NoteKind,
    pub title: String,
    /// The first 280 characters of the body. Markdown cut anywhere, so to be
    /// shown as plain text.
    pub excerpt: String,
    /// Whether the body goes on after the excerpt.
    pub excerpt_truncated: bool,
    /// `null` once the author's account is gone.
    pub author: Option<NoteAuthor>,
    /// By slug.
    pub tags: Vec<TagResponse>,
    pub revision: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One note, whole, as every operation but the list returns it.
#[derive(Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NoteResponse {
    pub id: Uuid,
    pub kind: NoteKind,
    pub title: String,
    /// Markdown as it was written: whoever renders it sanitises it.
    pub body: String,
    /// `null` once the author's account is gone.
    pub author: Option<NoteAuthor>,
    /// By slug.
    pub tags: Vec<TagResponse>,
    /// To send back with a change. Moves with the title, the kind and the
    /// body, and with nothing else: not with the tags.
    pub revision: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// What a list reads of a note: every column but the body, of which it reads
/// the start.
#[derive(FromQueryResult)]
pub struct NoteHead {
    pub id: Uuid,
    pub challenge_id: Uuid,
    pub author_id: Option<Uuid>,
    pub kind: String,
    pub title: String,
    pub revision: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The first `NoteSummary::START_CHARS` characters of the body.
    pub start: String,
}

/// Whether a note may be shown as one of `challenge`, itself one of
/// `workspace`. The queries already say so; a caller that mixed two up would
/// otherwise show a note to people it was not written for.
fn belongs(
    challenge_id: Uuid,
    challenge: &challenges::Model,
    workspace: &workspaces::Model,
) -> bool {
    challenge_id == challenge.id && challenge.workspace_id == workspace.id
}

impl NoteSummary {
    /// How much of a body a list shows.
    pub const EXCERPT_CHARS: usize = 280;
    /// How much of it a list reads: one more, which tells whether it goes on.
    pub const START_CHARS: i32 = 281;

    /// `None` when the note, `challenge` and `workspace` do not go together,
    /// when the stored kind is unrecognised, or when a tag may not be shown in
    /// `workspace` (see `TagResponse::all_of`); the caller turns each into a
    /// data integrity error.
    ///
    /// The author is looked up in `authors` by the note's own `author_id`, so
    /// a note cannot be shown under another name.
    pub fn try_from_head(
        head: NoteHead,
        challenge: &challenges::Model,
        workspace: &workspaces::Model,
        authors: &HashMap<Uuid, NoteAuthor>,
        tags: Vec<tags::Model>,
    ) -> Option<Self> {
        let NoteHead {
            id,
            challenge_id,
            author_id,
            kind,
            title,
            revision,
            created_at,
            updated_at,
            start,
        } = head;
        if !belongs(challenge_id, challenge, workspace) {
            return None;
        }

        let excerpt: String = start.chars().take(Self::EXCERPT_CHARS).collect();
        Some(Self {
            id,
            kind: NoteKind::parse(&kind)?,
            title,
            excerpt_truncated: excerpt.len() < start.len(),
            excerpt,
            author: author_id.and_then(|id| authors.get(&id).cloned()),
            tags: TagResponse::all_of(tags, workspace)?,
            revision,
            created_at,
            updated_at,
        })
    }
}

impl NoteResponse {
    /// `None` in the same cases as `NoteSummary::try_from_head`, and the
    /// author found the same way.
    pub fn try_from_model(
        model: challenge_notes::Model,
        challenge: &challenges::Model,
        workspace: &workspaces::Model,
        authors: &HashMap<Uuid, NoteAuthor>,
        tags: Vec<tags::Model>,
    ) -> Option<Self> {
        // Exhaustive on purpose, as for a challenge: a new column has to be
        // decided on before it is shown.
        let challenge_notes::Model {
            id,
            challenge_id,
            author_id,
            kind,
            title,
            body,
            created_at,
            updated_at,
            revision,
        } = model;
        if !belongs(challenge_id, challenge, workspace) {
            return None;
        }

        Some(Self {
            id,
            kind: NoteKind::parse(&kind)?,
            title,
            body,
            author: author_id.and_then(|id| authors.get(&id).cloned()),
            tags: TagResponse::all_of(tags, workspace)?,
            revision,
            created_at: created_at.into(),
            updated_at: updated_at.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> workspaces::Model {
        let now = Utc::now();
        workspaces::Model {
            id: Uuid::now_v7(),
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
            ends_at: None,
            lock_after_end: false,
            default_writeup_visibility: "draft".to_owned(),
            archived: false,
            created_at: now.into(),
            updated_at: now.into(),
            avatar_version: None,
            event_url: None,
            key_salt: vec![0; 32],
        }
    }

    fn challenge(workspace: &workspaces::Model) -> challenges::Model {
        challenges::Model {
            id: Uuid::now_v7(),
            workspace_id: workspace.id,
            slug: "baby-rop-x7k9".to_owned(),
            name: "Baby ROP".to_owned(),
            description: None,
            connection_info: None,
            external_url: None,
            category: "pwn".to_owned(),
            difficulty: None,
            points: 0,
            status: "todo".to_owned(),
            flag_encrypted: None,
            created_by: None,
            solved_by: None,
            solved_at: None,
            created_at: workspace.created_at,
            updated_at: workspace.updated_at,
        }
    }

    fn note(challenge: &challenges::Model) -> challenge_notes::Model {
        challenge_notes::Model {
            id: Uuid::now_v7(),
            challenge_id: challenge.id,
            author_id: Some(Uuid::now_v7()),
            kind: "plan".to_owned(),
            title: "Plan".to_owned(),
            body: "leak, then rop".to_owned(),
            created_at: challenge.created_at,
            updated_at: challenge.updated_at,
            revision: 1,
        }
    }

    fn head(note: &challenge_notes::Model, start: String) -> NoteHead {
        NoteHead {
            id: note.id,
            challenge_id: note.challenge_id,
            author_id: note.author_id,
            kind: note.kind.clone(),
            title: note.title.clone(),
            revision: note.revision,
            created_at: note.created_at.into(),
            updated_at: note.updated_at.into(),
            start,
        }
    }

    /// Every stored value converts both ways, and nothing else does.
    #[test]
    fn stored_kinds_round_trip() {
        for kind in [
            NoteKind::Analysis,
            NoteKind::Plan,
            NoteKind::Gotcha,
            NoteKind::Idea,
            NoteKind::Finding,
            NoteKind::Reference,
            NoteKind::Other,
        ] {
            assert_eq!(NoteKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(NoteKind::parse("todo"), None);
    }

    /// A field the service would ignore is refused, and a change that does not
    /// say what it was made from too: the easy mistake is an error, never an
    /// overwrite.
    #[test]
    fn unknown_fields_and_a_missing_revision_are_refused() {
        for body in [
            r#"{"title": "Plan", "author_id": null}"#,
            r#"{"title": "Plan", "tag_ids": []}"#,
            r#"{"title": "Plan", "revision": 1}"#,
            r#"{"title": "Plan", "kind": "todo"}"#,
            r#"{"body": "leak"}"#,
        ] {
            assert!(
                serde_json::from_str::<CreateNoteInput>(body).is_err(),
                "{body}"
            );
        }
        for body in [
            r#"{"body": "leak"}"#,
            r#"{"revision": null, "body": "leak"}"#,
            r#"{"revision": 1, "author_id": null}"#,
            r#"{"revision": 1, "tag_ids": []}"#,
        ] {
            assert!(
                serde_json::from_str::<UpdateNoteInput>(body).is_err(),
                "{body}"
            );
        }
        let bare = serde_json::from_str::<CreateNoteInput>(r#"{"title": "Plan"}"#)
            .expect("the title alone makes a note");
        assert_eq!((bare.kind, bare.body.as_str()), (NoteKind::Other, ""));
    }

    /// Lengths count characters, and U+0000 is named by its field.
    #[test]
    fn a_body_has_a_bound_and_no_nul() {
        for (body, fits) in [
            ("é".repeat(100_000), true),
            ("é".repeat(100_001), false),
            ("a\0b".to_owned(), false),
        ] {
            let create = CreateNoteInput {
                title: "Plan".to_owned(),
                kind: NoteKind::Plan,
                body: body.clone(),
            };
            let update = UpdateNoteInput {
                revision: 1,
                title: None,
                kind: None,
                body: Some(body),
            };
            assert_eq!(create.validate().is_ok(), fits);
            assert_eq!(update.validate().is_ok(), fits);
        }
    }

    /// A note is only ever shown with its own challenge, and that one with its
    /// own workspace. No query of the service hands anything else over, which
    /// is why this is tested here.
    #[test]
    fn a_note_is_shown_with_its_own_challenge_and_workspace() {
        let (here, elsewhere) = (workspace(), workspace());
        let (own, sibling) = (challenge(&here), challenge(&here));
        let note = note(&own);
        for (challenge, workspace, shown) in [
            (&own, &here, true),
            (&sibling, &here, false),
            (&own, &elsewhere, false),
        ] {
            let nobody = HashMap::new();
            let whole = NoteResponse::try_from_model(
                note.clone(),
                challenge,
                workspace,
                &nobody,
                Vec::new(),
            );
            let head = head(&note, note.body.clone());
            let summary =
                NoteSummary::try_from_head(head, challenge, workspace, &nobody, Vec::new());
            assert_eq!((whole.is_some(), summary.is_some()), (shown, shown));
        }

        let mut corrupt = note.clone();
        corrupt.kind = "todo".to_owned();
        assert!(
            NoteResponse::try_from_model(corrupt, &own, &here, &HashMap::new(), Vec::new())
                .is_none()
        );
    }

    /// The author is the note's, whoever else is in the map; none is shown
    /// when the account is gone.
    #[test]
    fn a_note_is_shown_under_its_author_s_name() {
        let here = workspace();
        let own = challenge(&here);
        let note = note(&own);
        let named = |user_id| NoteAuthor {
            user_id,
            handle: "ada".to_owned(),
            first_name: String::new(),
            last_name: String::new(),
            avatar_version: None,
        };
        let someone = Uuid::now_v7();
        let mut authors = HashMap::from([(someone, named(someone))]);
        let shown = |authors: &HashMap<Uuid, NoteAuthor>| {
            NoteResponse::try_from_model(note.clone(), &own, &here, authors, Vec::new())
                .expect("the note converts")
                .author
                .map(|author| author.user_id)
        };
        assert_eq!(shown(&authors), None);
        let author = note.author_id.expect("the note has one");
        authors.insert(author, named(author));
        assert_eq!(shown(&authors), Some(author));
    }

    /// A tag of the workspace and a system one are shown, whole or in a list;
    /// one of another workspace stops both.
    #[test]
    fn a_note_shows_no_tag_of_another_workspace() {
        let here = workspace();
        let own = challenge(&here);
        let note = note(&own);
        let tag = |workspace_id: Option<Uuid>| tags::Model {
            id: Uuid::now_v7(),
            workspace_id,
            slug: "rop".to_owned(),
            is_system: workspace_id.is_none(),
        };
        let fine = vec![tag(Some(here.id)), tag(None)];
        let foreign = vec![tag(Some(here.id)), tag(Some(Uuid::now_v7()))];
        for (tags, shown) in [(fine, Some(2)), (foreign, None)] {
            let nobody = HashMap::new();
            let whole =
                NoteResponse::try_from_model(note.clone(), &own, &here, &nobody, tags.clone());
            let head = head(&note, String::new());
            let summary = NoteSummary::try_from_head(head, &own, &here, &nobody, tags);
            assert_eq!(whole.map(|note| note.tags.len()), shown);
            assert_eq!(summary.map(|note| note.tags.len()), shown);
        }
    }

    /// Cut on characters, and said to go on only when it does.
    #[test]
    fn an_excerpt_says_whether_the_body_goes_on() {
        let here = workspace();
        let own = challenge(&here);
        assert_eq!(
            NoteSummary::START_CHARS as usize,
            NoteSummary::EXCERPT_CHARS + 1
        );
        for (chars, kept, cut) in [(0, 0, false), (280, 280, false), (281, 280, true)] {
            let head = head(&note(&own), "🔥".repeat(chars));
            let summary =
                NoteSummary::try_from_head(head, &own, &here, &HashMap::new(), Vec::new())
                    .expect("the note converts");
            assert_eq!(summary.excerpt.chars().count(), kept);
            assert_eq!(summary.excerpt_truncated, cut, "{chars} characters");
        }
    }
}

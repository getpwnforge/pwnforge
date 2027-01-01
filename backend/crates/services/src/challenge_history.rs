// backend/crates/services/src/challenge_history.rs

//! What happened to a challenge, to its notes and to its files, the latest
//! first. For any member, archived or not: it only reads.
//!
//! The feed keeps ids where a name could be taken back: the title of a note
//! and the name of a file are read as they are now, and are no longer there
//! once the note or the file is deleted. Whoever acted is named even after
//! they left, as the author of a note is.

use std::collections::HashMap;

use domain::dto::activity::{
    ChallengeActivity, ChallengeEvent, ChallengeHistoryPage, HistoryQuery,
};
use domain::dto::person::Person;
use domain::entities::{activity_log, challenge_attachments, challenge_notes};
use sea_orm::sea_query::{Alias, Expr, ExprTrait};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect};
use uuid::Uuid;

use crate::activity_service::ActivityEvent;
use crate::challenge_service::{self, ChallengeError};
use crate::page_cursor::{self, TimeCursor};
use crate::people;

/// A page of the history of a challenge.
///
/// `query` has been through `validate()`, for the names of the fields. The size
/// of the page is held here all the same.
pub async fn challenge_history(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    slug: &str,
    query: &HistoryQuery,
) -> Result<ChallengeHistoryPage, ChallengeError> {
    use activity_log::Column;

    let (workspace, challenge) =
        challenge_service::readable_challenge(db, workspace_id, actor_id, slug).await?;
    let limit = query.limit.clamp(1, HistoryQuery::MAX_LIMIT);
    // A generated column, which the entity does not have.
    let of_the_challenge =
        Expr::col((activity_log::Entity, Alias::new("challenge_id"))).eq(challenge.id);
    let lines = activity_log::Entity::find()
        .filter(Column::WorkspaceId.eq(workspace.id))
        .filter(of_the_challenge);
    let place = (Column::CreatedAt, Column::Id);
    let mut lines = page_cursor::latest_first(lines, place, query.cursor.as_deref(), limit)?
        .all(db)
        .await?;
    let next_cursor = page_cursor::next_cursor(&mut lines, limit, |line| TimeCursor {
        at: line.created_at.into(),
        id: line.id,
    });

    let lines = lines
        .into_iter()
        .map(|line| {
            let event = ActivityEvent::read(&line.r#type, line.target_id, line.payload)
                .ok_or(ChallengeError::UnreadableActivity(line.id))?;
            Ok((line.id, line.created_at.into(), line.actor_id, event))
        })
        .collect::<Result<Vec<_>, ChallengeError>>()?;

    let mut notes = Vec::new();
    let mut files = Vec::new();
    let mut named = Vec::new();
    for (_, _, actor, event) in &lines {
        named.push(*actor);
        match event {
            ActivityEvent::NoteAdded { note_id, .. } => notes.push(*note_id),
            ActivityEvent::AttachmentAdded { attachment_id, .. } => files.push(*attachment_id),
            ActivityEvent::ChallengeUnsolved { solved_by: who, .. }
            | ActivityEvent::NoteDeleted { author_id: who, .. }
            | ActivityEvent::AttachmentDeleted {
                uploader_id: who, ..
            } => named.push(*who),
            ActivityEvent::ChallengeAssigned { user_id, .. }
            | ActivityEvent::ChallengeUnassigned { user_id, .. } => named.push(Some(*user_id)),
            _ => {}
        }
    }
    let shown = Shown {
        people: people::load(db, named).await?,
        titles: challenge_notes::Entity::find()
            .select_only()
            .columns([challenge_notes::Column::Id, challenge_notes::Column::Title])
            .filter(challenge_notes::Column::ChallengeId.eq(challenge.id))
            .filter(challenge_notes::Column::Id.is_in(notes))
            .into_tuple::<(Uuid, String)>()
            .all(db)
            .await?
            .into_iter()
            .collect(),
        filenames: challenge_attachments::Entity::find()
            .select_only()
            .columns([
                challenge_attachments::Column::Id,
                challenge_attachments::Column::Filename,
            ])
            .filter(challenge_attachments::Column::ChallengeId.eq(challenge.id))
            .filter(challenge_attachments::Column::Id.is_in(files))
            .into_tuple::<(Uuid, String)>()
            .all(db)
            .await?
            .into_iter()
            .collect(),
    };

    let items = lines
        .into_iter()
        .map(|(id, at, actor, event)| {
            Ok(ChallengeActivity {
                id,
                at,
                actor: shown.person(actor),
                event: shown
                    .event(event)
                    .ok_or(ChallengeError::UnreadableActivity(id))?,
            })
        })
        .collect::<Result<_, ChallengeError>>()?;
    Ok(ChallengeHistoryPage { items, next_cursor })
}

/// What a page shows beside its lines.
struct Shown {
    people: HashMap<Uuid, Person>,
    titles: HashMap<Uuid, String>,
    filenames: HashMap<Uuid, String>,
}

impl Shown {
    fn person(&self, id: Option<Uuid>) -> Option<Person> {
        self.people.get(&id?).cloned()
    }

    /// `None` for an event that is about no challenge.
    fn event(&self, event: ActivityEvent) -> Option<ChallengeEvent> {
        Some(match event {
            ActivityEvent::ChallengeCreated { name, category, .. } => {
                ChallengeEvent::Created { name, category }
            }
            ActivityEvent::ChallengeUpdated { fields, .. } => ChallengeEvent::Updated {
                fields: fields.into_iter().collect(),
            },
            ActivityEvent::ChallengeStatusChanged { from, to, .. } => {
                ChallengeEvent::StatusChanged { from, to }
            }
            ActivityEvent::ChallengeSolved { points, .. } => ChallengeEvent::Solved { points },
            ActivityEvent::ChallengeUnsolved { solved_by, .. } => ChallengeEvent::Unsolved {
                solved_by: self.person(solved_by),
            },
            ActivityEvent::ChallengeAssigned { user_id, .. } => ChallengeEvent::Assigned {
                user: self.person(Some(user_id)),
            },
            ActivityEvent::ChallengeUnassigned { user_id, .. } => ChallengeEvent::Unassigned {
                user: self.person(Some(user_id)),
            },
            ActivityEvent::ChallengeDeleted { .. } => ChallengeEvent::Deleted,
            ActivityEvent::NoteAdded { note_id, .. } => ChallengeEvent::NoteAdded {
                note_id,
                title: self.titles.get(&note_id).cloned(),
            },
            ActivityEvent::NoteDeleted {
                note_id, author_id, ..
            } => ChallengeEvent::NoteDeleted {
                note_id,
                author: self.person(author_id),
            },
            ActivityEvent::AttachmentAdded { attachment_id, .. } => {
                ChallengeEvent::AttachmentAdded {
                    attachment_id,
                    filename: self.filenames.get(&attachment_id).cloned(),
                }
            }
            ActivityEvent::AttachmentDeleted {
                attachment_id,
                uploader_id,
                ..
            } => ChallengeEvent::AttachmentDeleted {
                attachment_id,
                uploader: self.person(uploader_id),
            },
            ActivityEvent::TagCreated { .. }
            | ActivityEvent::TagRenamed { .. }
            | ActivityEvent::TagDeleted { .. }
            | ActivityEvent::MemberJoined { .. } => return None,
        })
    }
}

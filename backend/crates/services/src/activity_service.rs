// backend/crates/services/src/activity_service.rs

//! The feed of a workspace: one `activity_log` row per thing its members
//! did, written in the same transaction as the change it records, so a
//! change and its line commit together or not at all.
//!
//! Every member of the workspace reads the feed, guests and viewers
//! included. So a payload carries what the feed shows and nothing more: never
//! a flag, and for `challenge.updated` the names of the fields that changed,
//! never their values. Both hold by type: `ActivityEvent` has no field that
//! could hold a flag, `ChallengeField` is a closed list of names, and each
//! payload is a struct with fixed keys. `ck_activity_log_no_flag` is the
//! database's tripwire behind this, not the guarantee.
//!
//! Only the challenge events of Phase 4.2 exist here; `note.added`,
//! `attachment.added` and `member.joined` come with the lots that write them.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use domain::dto::challenge::ChallengeStatus;
use domain::entities::activity_log;
use sea_orm::{DatabaseTransaction, DbErr, EntityTrait, Set};
use serde::Serialize;
use uuid::Uuid;

/// A metadata field of a challenge, by name only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChallengeField {
    Name,
    Description,
    ConnectionInfo,
    ExternalUrl,
    Category,
    Difficulty,
    Points,
}

/// One line of a workspace's feed. The challenge id becomes the row's
/// `target_id`, not part of the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityEvent {
    /// The name and category the challenge had then, so the line stays
    /// readable once it is renamed or deleted.
    ChallengeCreated {
        challenge_id: Uuid,
        name: String,
        category: String,
    },
    /// Which fields changed; never what they hold.
    ChallengeUpdated {
        challenge_id: Uuid,
        fields: BTreeSet<ChallengeField>,
    },
    ChallengeStatusChanged {
        challenge_id: Uuid,
        from: ChallengeStatus,
        to: ChallengeStatus,
    },
    /// The points it was worth when solved. Whether it is an upsolve is not
    /// recorded: it is derived from `ends_at`, which can still move.
    ChallengeSolved {
        challenge_id: Uuid,
        points: i32,
    },
    /// Whose solve was taken back; `None` once that account is gone.
    ChallengeUnsolved {
        challenge_id: Uuid,
        solved_by: Option<Uuid>,
    },
    ChallengeAssigned {
        challenge_id: Uuid,
        user_id: Uuid,
    },
    ChallengeUnassigned {
        challenge_id: Uuid,
        user_id: Uuid,
    },
    /// What the challenge was called, since the row is gone.
    ChallengeDeleted {
        challenge_id: Uuid,
        name: String,
        category: String,
    },
}

#[derive(Serialize)]
struct Named<'a> {
    name: &'a str,
    category: &'a str,
}

#[derive(Serialize)]
struct Fields<'a> {
    fields: &'a BTreeSet<ChallengeField>,
}

#[derive(Serialize)]
struct StatusChange {
    from: ChallengeStatus,
    to: ChallengeStatus,
}

#[derive(Serialize)]
struct Points {
    points: i32,
}

#[derive(Serialize)]
struct PreviousSolver {
    solved_by: Option<Uuid>,
}

#[derive(Serialize)]
struct Person {
    user_id: Uuid,
}

impl ActivityEvent {
    /// The `type` column, one of those `ck_activity_log_type` admits.
    pub fn kind(&self) -> &'static str {
        match self {
            ActivityEvent::ChallengeCreated { .. } => "challenge.created",
            ActivityEvent::ChallengeUpdated { .. } => "challenge.updated",
            ActivityEvent::ChallengeStatusChanged { .. } => "challenge.status_changed",
            ActivityEvent::ChallengeSolved { .. } => "challenge.solved",
            ActivityEvent::ChallengeUnsolved { .. } => "challenge.unsolved",
            ActivityEvent::ChallengeAssigned { .. } => "challenge.assigned",
            ActivityEvent::ChallengeUnassigned { .. } => "challenge.unassigned",
            ActivityEvent::ChallengeDeleted { .. } => "challenge.deleted",
        }
    }

    /// The `target_type` and `target_id` columns. Every event here targets a
    /// challenge, which `ck_activity_log_type_matches_target` requires of a
    /// `challenge.` type.
    fn target(&self) -> (&'static str, Uuid) {
        let challenge_id = match self {
            ActivityEvent::ChallengeCreated { challenge_id, .. }
            | ActivityEvent::ChallengeUpdated { challenge_id, .. }
            | ActivityEvent::ChallengeStatusChanged { challenge_id, .. }
            | ActivityEvent::ChallengeSolved { challenge_id, .. }
            | ActivityEvent::ChallengeUnsolved { challenge_id, .. }
            | ActivityEvent::ChallengeAssigned { challenge_id, .. }
            | ActivityEvent::ChallengeUnassigned { challenge_id, .. }
            | ActivityEvent::ChallengeDeleted { challenge_id, .. } => *challenge_id,
        };
        ("challenge", challenge_id)
    }

    /// The `payload` column.
    fn payload(&self) -> serde_json::Value {
        let value = match self {
            ActivityEvent::ChallengeCreated { name, category, .. }
            | ActivityEvent::ChallengeDeleted { name, category, .. } => {
                serde_json::to_value(Named { name, category })
            }
            ActivityEvent::ChallengeUpdated { fields, .. } => {
                serde_json::to_value(Fields { fields })
            }
            ActivityEvent::ChallengeStatusChanged { from, to, .. } => {
                serde_json::to_value(StatusChange {
                    from: *from,
                    to: *to,
                })
            }
            ActivityEvent::ChallengeSolved { points, .. } => {
                serde_json::to_value(Points { points: *points })
            }
            ActivityEvent::ChallengeUnsolved { solved_by, .. } => {
                serde_json::to_value(PreviousSolver {
                    solved_by: *solved_by,
                })
            }
            ActivityEvent::ChallengeAssigned { user_id, .. }
            | ActivityEvent::ChallengeUnassigned { user_id, .. } => {
                serde_json::to_value(Person { user_id: *user_id })
            }
        };
        value.expect("a payload of strings, numbers and ids always serializes")
    }
}

/// Writes `event` to the feed of `workspace_id`, as done by `actor_id` at
/// `at`.
///
/// `at` is the instant of the change itself, taken once the change holds its
/// last lock, and required for that reason: the column's default, `now()`, is
/// the start of the transaction. A write that waited for another would be
/// dated before it, and the feed, read by `created_at`, would show the two in
/// the wrong order.
///
/// `txn` is the transaction of the change being recorded, so that the line
/// and the change commit together; a transaction is what the type asks for,
/// since on a pooled connection the line would commit on its own. The
/// challenge service is the only writer: a route never records an event of
/// its own.
pub async fn record(
    txn: &DatabaseTransaction,
    workspace_id: Uuid,
    actor_id: Uuid,
    at: DateTime<Utc>,
    event: &ActivityEvent,
) -> Result<(), DbErr> {
    let (target_type, target_id) = event.target();
    activity_log::Entity::insert(activity_log::ActiveModel {
        workspace_id: Set(workspace_id),
        actor_id: Set(Some(actor_id)),
        r#type: Set(event.kind().to_owned()),
        target_type: Set(target_type.to_owned()),
        target_id: Set(Some(target_id)),
        payload: Set(event.payload()),
        created_at: Set(at.into()),
        ..Default::default()
    })
    .exec_without_returning(txn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One of each variant, with the type and payload each must produce.
    fn every_event() -> Vec<(ActivityEvent, &'static str, serde_json::Value)> {
        let id = Uuid::nil();
        let user = Uuid::from_u128(7);
        vec![
            (
                ActivityEvent::ChallengeCreated {
                    challenge_id: id,
                    name: "Baby ROP".to_owned(),
                    category: "pwn".to_owned(),
                },
                "challenge.created",
                json!({"name": "Baby ROP", "category": "pwn"}),
            ),
            (
                ActivityEvent::ChallengeUpdated {
                    challenge_id: id,
                    fields: [
                        ChallengeField::Points,
                        ChallengeField::Name,
                        ChallengeField::ExternalUrl,
                    ]
                    .into(),
                },
                "challenge.updated",
                json!({"fields": ["name", "external_url", "points"]}),
            ),
            (
                ActivityEvent::ChallengeStatusChanged {
                    challenge_id: id,
                    from: ChallengeStatus::Todo,
                    to: ChallengeStatus::InProgress,
                },
                "challenge.status_changed",
                json!({"from": "todo", "to": "in_progress"}),
            ),
            (
                ActivityEvent::ChallengeSolved {
                    challenge_id: id,
                    points: 100,
                },
                "challenge.solved",
                json!({"points": 100}),
            ),
            (
                ActivityEvent::ChallengeUnsolved {
                    challenge_id: id,
                    solved_by: None,
                },
                "challenge.unsolved",
                json!({"solved_by": null}),
            ),
            (
                ActivityEvent::ChallengeAssigned {
                    challenge_id: id,
                    user_id: user,
                },
                "challenge.assigned",
                json!({"user_id": user}),
            ),
            (
                ActivityEvent::ChallengeUnassigned {
                    challenge_id: id,
                    user_id: user,
                },
                "challenge.unassigned",
                json!({"user_id": user}),
            ),
            (
                ActivityEvent::ChallengeDeleted {
                    challenge_id: id,
                    name: "Baby ROP".to_owned(),
                    category: "pwn".to_owned(),
                },
                "challenge.deleted",
                json!({"name": "Baby ROP", "category": "pwn"}),
            ),
        ]
    }

    /// Each variant has its type, a challenge target and exactly its payload:
    /// field names in a fixed order, no value of a changed field.
    #[test]
    fn every_event_has_its_type_target_and_payload() {
        for (event, kind, payload) in every_event() {
            assert_eq!(event.kind(), kind);
            assert_eq!(event.target(), ("challenge", Uuid::nil()), "{kind}");
            assert_eq!(event.payload(), payload, "{kind}");
        }
    }

    /// No payload has a top-level key naming the flag, which is what
    /// `ck_activity_log_no_flag` would refuse.
    #[test]
    fn no_payload_names_the_flag() {
        for (event, kind, _) in every_event() {
            let payload = event.payload();
            let keys = payload.as_object().expect("every payload is an object");
            assert!(
                keys.keys().all(|key| !key.starts_with("flag")),
                "{kind}: {keys:?}"
            );
        }
    }
}

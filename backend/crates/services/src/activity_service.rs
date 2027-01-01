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
//! A line outlives what it is about. So those about a note or a file hold ids
//! alone, and neither its title nor its name: a flag typed there would stay in
//! the feed once the note or the file is deleted, with no way to take it out.
//!
//! The arrival of a guest names people by id, never by the address they were
//! invited at, and loses the id of an account that is deleted
//! (`forget_arrivals`). Joining the team has no line here: that is about all of
//! its workspaces.

use std::borrow::Cow;
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use domain::dto::activity::ChallengeField;
use domain::dto::challenge::ChallengeStatus;
use domain::dto::workspace::GuestRole;
use domain::entities::activity_log;
use sea_orm::sea_query::extension::postgres::PgExpr;
use sea_orm::sea_query::{CaseStatement, Expr, ExprTrait, Func};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseTransaction, DbErr, EntityTrait, QueryFilter,
    Set,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MEMBER_JOINED: &str = "member.joined";

/// One line of a workspace's feed. The id of the challenge, of the tag, of the
/// note, of the attachment or of the guest becomes the row's `target_id`, not
/// part of the payload.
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
    /// What the challenge was called, since the row is gone, and how many
    /// notes and files went with it: they get no line of their own. A line
    /// older than the files has no `attachments`, which reads as none.
    ChallengeDeleted {
        challenge_id: Uuid,
        name: String,
        category: String,
        notes: u64,
        attachments: u64,
    },
    TagCreated {
        tag_id: Uuid,
        slug: String,
    },
    TagRenamed {
        tag_id: Uuid,
        from: String,
        to: String,
    },
    /// What the tag was called, since the row is gone, and how many
    /// challenges carried it: they get no line of their own.
    TagDeleted {
        tag_id: Uuid,
        slug: String,
        challenges: u64,
    },
    /// No event for a change: only its author changes a note, and a line for
    /// each save would bury the rest.
    NoteAdded {
        note_id: Uuid,
        challenge_id: Uuid,
    },
    /// Whose note it was, since the row is gone and an Admin may delete
    /// anyone's; `None` once that account is gone.
    NoteDeleted {
        note_id: Uuid,
        challenge_id: Uuid,
        author_id: Option<Uuid>,
    },
    AttachmentAdded {
        attachment_id: Uuid,
        challenge_id: Uuid,
    },
    /// Whose file it was, as for a note.
    AttachmentDeleted {
        attachment_id: Uuid,
        challenge_id: Uuid,
        uploader_id: Option<Uuid>,
    },
    /// A guest came in. The role is the one they got, which can be lower than
    /// the one offered; who invited them is not who acted. Each of the two
    /// people is `None` once their account is gone.
    MemberJoined {
        user_id: Option<Uuid>,
        role: GuestRole,
        invited_by: Option<Uuid>,
    },
}

#[derive(Serialize, Deserialize)]
struct Named<'a> {
    name: Cow<'a, str>,
    category: Cow<'a, str>,
}

#[derive(Serialize, Deserialize)]
struct DeletedChallenge<'a> {
    name: Cow<'a, str>,
    category: Cow<'a, str>,
    notes: u64,
    /// Not in the lines older than the files.
    #[serde(default)]
    attachments: u64,
}

#[derive(Serialize, Deserialize)]
struct Fields<'a> {
    fields: Cow<'a, BTreeSet<ChallengeField>>,
}

#[derive(Serialize, Deserialize)]
struct StatusChange {
    from: ChallengeStatus,
    to: ChallengeStatus,
}

#[derive(Serialize, Deserialize)]
struct Points {
    points: i32,
}

#[derive(Serialize, Deserialize)]
struct PreviousSolver {
    solved_by: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
struct Person {
    user_id: Uuid,
}

#[derive(Serialize, Deserialize)]
struct Tag<'a> {
    slug: Cow<'a, str>,
}

#[derive(Serialize, Deserialize)]
struct Rename<'a> {
    from: Cow<'a, str>,
    to: Cow<'a, str>,
}

#[derive(Serialize, Deserialize)]
struct DeletedTag<'a> {
    slug: Cow<'a, str>,
    challenges: u64,
}

#[derive(Serialize, Deserialize)]
struct OnChallenge {
    challenge_id: Uuid,
}

#[derive(Serialize, Deserialize)]
struct DeletedNote {
    challenge_id: Uuid,
    author_id: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
struct DeletedAttachment {
    challenge_id: Uuid,
    uploader_id: Option<Uuid>,
}

/// `forget_arrivals` names `invited_by` in SQL: rename them together.
#[derive(Serialize, Deserialize)]
struct Arrival {
    role: GuestRole,
    invited_by: Option<Uuid>,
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
            ActivityEvent::TagCreated { .. } => "tag.created",
            ActivityEvent::TagRenamed { .. } => "tag.renamed",
            ActivityEvent::TagDeleted { .. } => "tag.deleted",
            ActivityEvent::NoteAdded { .. } => "note.added",
            ActivityEvent::NoteDeleted { .. } => "note.deleted",
            ActivityEvent::AttachmentAdded { .. } => "attachment.added",
            ActivityEvent::AttachmentDeleted { .. } => "attachment.deleted",
            ActivityEvent::MemberJoined { .. } => MEMBER_JOINED,
        }
    }

    /// The `target_type` and `target_id` columns. The target is what the type
    /// starts with, as `ck_activity_log_type_matches_target` requires.
    fn target(&self) -> (&'static str, Option<Uuid>) {
        let (kind, id) = match self {
            ActivityEvent::MemberJoined { user_id, .. } => return ("member", *user_id),
            ActivityEvent::ChallengeCreated { challenge_id, .. }
            | ActivityEvent::ChallengeUpdated { challenge_id, .. }
            | ActivityEvent::ChallengeStatusChanged { challenge_id, .. }
            | ActivityEvent::ChallengeSolved { challenge_id, .. }
            | ActivityEvent::ChallengeUnsolved { challenge_id, .. }
            | ActivityEvent::ChallengeAssigned { challenge_id, .. }
            | ActivityEvent::ChallengeUnassigned { challenge_id, .. }
            | ActivityEvent::ChallengeDeleted { challenge_id, .. } => ("challenge", *challenge_id),
            ActivityEvent::TagCreated { tag_id, .. }
            | ActivityEvent::TagRenamed { tag_id, .. }
            | ActivityEvent::TagDeleted { tag_id, .. } => ("tag", *tag_id),
            ActivityEvent::NoteAdded { note_id, .. }
            | ActivityEvent::NoteDeleted { note_id, .. } => ("note", *note_id),
            ActivityEvent::AttachmentAdded { attachment_id, .. }
            | ActivityEvent::AttachmentDeleted { attachment_id, .. } => {
                ("attachment", *attachment_id)
            }
        };
        (kind, Some(id))
    }

    /// The `payload` column.
    fn payload(&self) -> serde_json::Value {
        let value = match self {
            ActivityEvent::ChallengeCreated { name, category, .. } => serde_json::to_value(Named {
                name: name.into(),
                category: category.into(),
            }),
            ActivityEvent::ChallengeDeleted {
                name,
                category,
                notes,
                attachments,
                ..
            } => serde_json::to_value(DeletedChallenge {
                name: name.into(),
                category: category.into(),
                notes: *notes,
                attachments: *attachments,
            }),
            ActivityEvent::ChallengeUpdated { fields, .. } => serde_json::to_value(Fields {
                fields: Cow::Borrowed(fields),
            }),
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
            ActivityEvent::TagCreated { slug, .. } => {
                serde_json::to_value(Tag { slug: slug.into() })
            }
            ActivityEvent::TagRenamed { from, to, .. } => serde_json::to_value(Rename {
                from: from.into(),
                to: to.into(),
            }),
            ActivityEvent::TagDeleted {
                slug, challenges, ..
            } => serde_json::to_value(DeletedTag {
                slug: slug.into(),
                challenges: *challenges,
            }),
            ActivityEvent::NoteAdded { challenge_id, .. }
            | ActivityEvent::AttachmentAdded { challenge_id, .. } => {
                serde_json::to_value(OnChallenge {
                    challenge_id: *challenge_id,
                })
            }
            ActivityEvent::NoteDeleted {
                challenge_id,
                author_id,
                ..
            } => serde_json::to_value(DeletedNote {
                challenge_id: *challenge_id,
                author_id: *author_id,
            }),
            ActivityEvent::AttachmentDeleted {
                challenge_id,
                uploader_id,
                ..
            } => serde_json::to_value(DeletedAttachment {
                challenge_id: *challenge_id,
                uploader_id: *uploader_id,
            }),
            ActivityEvent::MemberJoined {
                role, invited_by, ..
            } => serde_json::to_value(Arrival {
                role: *role,
                invited_by: *invited_by,
            }),
        };
        value.expect("a payload of strings, numbers and ids always serializes")
    }

    /// The event a row holds, from its `type`, `target_id` and `payload`.
    /// `None` when it is none of those `record` writes.
    pub(crate) fn read(
        kind: &str,
        target_id: Option<Uuid>,
        payload: serde_json::Value,
    ) -> Option<Self> {
        fn of<T: DeserializeOwned>(payload: serde_json::Value) -> Option<T> {
            serde_json::from_value(payload).ok()
        }

        // The one target that is taken out of its line.
        if kind == MEMBER_JOINED {
            let Arrival { role, invited_by } = of(payload)?;
            return Some(ActivityEvent::MemberJoined {
                user_id: target_id,
                role,
                invited_by,
            });
        }

        let id = target_id?;
        Some(match kind {
            "challenge.created" => {
                let Named { name, category } = of(payload)?;
                ActivityEvent::ChallengeCreated {
                    challenge_id: id,
                    name: name.into_owned(),
                    category: category.into_owned(),
                }
            }
            "challenge.updated" => ActivityEvent::ChallengeUpdated {
                challenge_id: id,
                fields: of::<Fields>(payload)?.fields.into_owned(),
            },
            "challenge.status_changed" => {
                let StatusChange { from, to } = of(payload)?;
                ActivityEvent::ChallengeStatusChanged {
                    challenge_id: id,
                    from,
                    to,
                }
            }
            "challenge.solved" => ActivityEvent::ChallengeSolved {
                challenge_id: id,
                points: of::<Points>(payload)?.points,
            },
            "challenge.unsolved" => ActivityEvent::ChallengeUnsolved {
                challenge_id: id,
                solved_by: of::<PreviousSolver>(payload)?.solved_by,
            },
            "challenge.assigned" => ActivityEvent::ChallengeAssigned {
                challenge_id: id,
                user_id: of::<Person>(payload)?.user_id,
            },
            "challenge.unassigned" => ActivityEvent::ChallengeUnassigned {
                challenge_id: id,
                user_id: of::<Person>(payload)?.user_id,
            },
            "challenge.deleted" => {
                let gone: DeletedChallenge = of(payload)?;
                ActivityEvent::ChallengeDeleted {
                    challenge_id: id,
                    name: gone.name.into_owned(),
                    category: gone.category.into_owned(),
                    notes: gone.notes,
                    attachments: gone.attachments,
                }
            }
            "tag.created" => ActivityEvent::TagCreated {
                tag_id: id,
                slug: of::<Tag>(payload)?.slug.into_owned(),
            },
            "tag.renamed" => {
                let Rename { from, to } = of(payload)?;
                ActivityEvent::TagRenamed {
                    tag_id: id,
                    from: from.into_owned(),
                    to: to.into_owned(),
                }
            }
            "tag.deleted" => {
                let DeletedTag { slug, challenges } = of(payload)?;
                ActivityEvent::TagDeleted {
                    tag_id: id,
                    slug: slug.into_owned(),
                    challenges,
                }
            }
            "note.added" => ActivityEvent::NoteAdded {
                note_id: id,
                challenge_id: of::<OnChallenge>(payload)?.challenge_id,
            },
            "note.deleted" => {
                let gone: DeletedNote = of(payload)?;
                ActivityEvent::NoteDeleted {
                    note_id: id,
                    challenge_id: gone.challenge_id,
                    author_id: gone.author_id,
                }
            }
            "attachment.added" => ActivityEvent::AttachmentAdded {
                attachment_id: id,
                challenge_id: of::<OnChallenge>(payload)?.challenge_id,
            },
            "attachment.deleted" => {
                let gone: DeletedAttachment = of(payload)?;
                ActivityEvent::AttachmentDeleted {
                    attachment_id: id,
                    challenge_id: gone.challenge_id,
                    uploader_id: gone.uploader_id,
                }
            }
            _ => return None,
        })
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
/// since on a pooled connection the line would commit on its own. Only the
/// service that makes a change records it: a route never records an event of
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
        target_id: Set(target_id),
        payload: Set(event.payload()),
        created_at: Set(at.into()),
        ..Default::default()
    })
    .exec_without_returning(txn)
    .await?;
    Ok(())
}

/// Takes `user_id` out of the arrivals that name them, as the guest or as who
/// invited them, in the transaction that deletes their account. The lines stay.
/// The foreign key does it for the actor only.
///
/// Called once the account's row is gone:
/// - an acceptance holds that row, so one that came first has committed its
///   line, and none can come later;
/// - the deletion of a workspace takes the members, then the feed. So does the
///   deletion of the account, members by cascade and then this, and the two
///   wait for each other in one order.
///
/// Reads the whole feed of the instance: no index leads to a name in a payload.
pub(crate) async fn forget_arrivals<C: ConnectionTrait>(
    conn: &C,
    user_id: Uuid,
) -> Result<(), DbErr> {
    use activity_log::Column;

    let invited_by_them = Expr::col(Column::Payload)
        .cast_json_field("invited_by")
        .eq(user_id.to_string());
    let without_them = CaseStatement::new()
        .case(
            invited_by_them.clone(),
            Expr::col(Column::Payload).concatenate(serde_json::json!({ "invited_by": null })),
        )
        .finally(Expr::col(Column::Payload));

    activity_log::Entity::update_many()
        .col_expr(
            Column::TargetId,
            Func::cust("NULLIF")
                .arg(Expr::col(Column::TargetId))
                .arg(user_id)
                .into(),
        )
        .col_expr(Column::Payload, without_them.into())
        .filter(Column::Type.eq(MEMBER_JOINED))
        .filter(
            Condition::any()
                .add(Column::TargetId.eq(user_id))
                .add(invited_by_them),
        )
        .exec(conn)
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
        let challenge = Uuid::from_u128(9);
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
                        ChallengeField::Flag,
                        ChallengeField::Tags,
                        ChallengeField::Points,
                        ChallengeField::Name,
                        ChallengeField::ExternalUrl,
                    ]
                    .into(),
                },
                "challenge.updated",
                json!({"fields": ["name", "external_url", "points", "tags", "flag"]}),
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
                    notes: 4,
                    attachments: 2,
                },
                "challenge.deleted",
                json!({"name": "Baby ROP", "category": "pwn", "notes": 4, "attachments": 2}),
            ),
            (
                ActivityEvent::TagCreated {
                    tag_id: id,
                    slug: "c++".to_owned(),
                },
                "tag.created",
                json!({"slug": "c++"}),
            ),
            (
                ActivityEvent::TagRenamed {
                    tag_id: id,
                    from: "rop".to_owned(),
                    to: "ret2libc".to_owned(),
                },
                "tag.renamed",
                json!({"from": "rop", "to": "ret2libc"}),
            ),
            (
                ActivityEvent::TagDeleted {
                    tag_id: id,
                    slug: "rop".to_owned(),
                    challenges: 3,
                },
                "tag.deleted",
                json!({"slug": "rop", "challenges": 3}),
            ),
            (
                ActivityEvent::NoteAdded {
                    note_id: id,
                    challenge_id: challenge,
                },
                "note.added",
                json!({"challenge_id": challenge}),
            ),
            (
                ActivityEvent::NoteDeleted {
                    note_id: id,
                    challenge_id: challenge,
                    author_id: None,
                },
                "note.deleted",
                json!({"challenge_id": challenge, "author_id": null}),
            ),
            (
                ActivityEvent::AttachmentAdded {
                    attachment_id: id,
                    challenge_id: challenge,
                },
                "attachment.added",
                json!({"challenge_id": challenge}),
            ),
            (
                ActivityEvent::AttachmentDeleted {
                    attachment_id: id,
                    challenge_id: challenge,
                    uploader_id: Some(user),
                },
                "attachment.deleted",
                json!({"challenge_id": challenge, "uploader_id": user}),
            ),
            (
                ActivityEvent::MemberJoined {
                    user_id: Some(id),
                    role: GuestRole::Viewer,
                    invited_by: Some(user),
                },
                "member.joined",
                json!({"role": "viewer", "invited_by": user}),
            ),
        ]
    }

    /// Each variant has its type, the target that type starts with and exactly
    /// its payload: field names in a fixed order, no value of a changed field.
    #[test]
    fn every_event_has_its_type_target_and_payload() {
        for (event, kind, payload) in every_event() {
            assert_eq!(event.kind(), kind);
            let target = kind.split('.').next().expect("a type has a prefix");
            assert_eq!(event.target(), (target, Some(Uuid::nil())), "{kind}");
            assert_eq!(event.payload(), payload, "{kind}");
        }
    }

    /// What `record` writes, `read` takes back, a line older than the files
    /// included. Anything else is no event, a line without its target too, save
    /// an arrival.
    #[test]
    fn every_event_reads_back() {
        let id = Some(Uuid::nil());
        for (event, kind, payload) in every_event() {
            assert_eq!(
                ActivityEvent::read(kind, id, payload.clone()),
                Some(event),
                "{kind}"
            );
            if kind != MEMBER_JOINED {
                assert_eq!(ActivityEvent::read(kind, None, payload), None, "{kind}");
            }
            assert_eq!(ActivityEvent::read(kind, id, json!(null)), None, "{kind}");
        }
        assert_eq!(
            ActivityEvent::read(
                "challenge.deleted",
                id,
                json!({"name": "a", "category": "pwn", "notes": 2})
            ),
            Some(ActivityEvent::ChallengeDeleted {
                challenge_id: Uuid::nil(),
                name: "a".to_owned(),
                category: "pwn".to_owned(),
                notes: 2,
                attachments: 0,
            })
        );
        assert_eq!(ActivityEvent::read("member.left", id, json!({})), None);
    }

    /// An arrival reads back without the people whose account is gone, and not
    /// without its role.
    #[test]
    fn an_arrival_reads_back_without_its_people() {
        assert_eq!(
            ActivityEvent::read(
                MEMBER_JOINED,
                None,
                json!({"role": "member", "invited_by": null})
            ),
            Some(ActivityEvent::MemberJoined {
                user_id: None,
                role: GuestRole::Member,
                invited_by: None,
            })
        );
        assert_eq!(
            ActivityEvent::read(MEMBER_JOINED, None, json!({"invited_by": null})),
            None
        );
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

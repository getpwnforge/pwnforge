//! `activity_service::record` against the real `activity_log`: every event
//! the service can write is admitted by the table's checks and reads back as
//! written, a name that merely contains the word "flag" included.
//!
//! Runs against the shared test database; every row is the test's own. The
//! services come from `test_env`.

use std::collections::BTreeSet;

use chrono::{TimeZone, Utc};
use domain::dto::activity::ChallengeField;
use domain::dto::challenge::ChallengeStatus;
use domain::dto::workspace::GuestRole;
use domain::entities::{activity_log, users, workspaces};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set,
    TransactionTrait,
};
use serde_json::json;
use services::activity_service::{self, ActivityEvent};
use uuid::Uuid;

#[path = "common/shared.rs"]
mod shared;

use shared::connect;

/// A solo workspace and its owner, the actor of every line.
async fn workspace(db: &DatabaseConnection) -> (Uuid, Uuid) {
    let owner = users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("activity-{}", Uuid::now_v7().simple())),
        password_hash: Set("not-a-real-hash".to_owned()),
        locale: Set("en".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id;
    let workspace = workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        owner_id: Set(Some(owner)),
        slug: Set(format!("activity-{}", Uuid::now_v7().simple())),
        name: Set("Activity".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set("solo".to_owned()),
        default_writeup_visibility: Set("draft".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture workspace must insert")
    .id;
    (workspace, owner)
}

/// Every variant is admitted by `ck_activity_log_type`, its target by
/// `ck_activity_log_type_matches_target`, its payload by the object and
/// no-flag checks, and each row reads back with its actor, type, target,
/// payload and instant. A challenge named "Flag checker", or a challenge or a
/// tag plainly named "flag", is a value, not a key, and goes through
/// `ck_activity_log_no_flag`.
#[tokio::test]
async fn every_event_is_admitted_and_reads_back_as_written() {
    let db = connect().await;
    let (workspace_id, actor) = workspace(&db).await;
    let challenge = Uuid::now_v7();
    let user = Uuid::now_v7();
    let tag = Uuid::now_v7();
    let note = Uuid::now_v7();

    let events = [
        (
            ActivityEvent::ChallengeCreated {
                challenge_id: challenge,
                name: "Flag checker".to_owned(),
                category: "rev".to_owned(),
            },
            json!({"name": "Flag checker", "category": "rev"}),
        ),
        (
            ActivityEvent::ChallengeUpdated {
                challenge_id: challenge,
                fields: BTreeSet::from([ChallengeField::Name, ChallengeField::Points]),
            },
            json!({"fields": ["name", "points"]}),
        ),
        (
            ActivityEvent::ChallengeStatusChanged {
                challenge_id: challenge,
                from: ChallengeStatus::Todo,
                to: ChallengeStatus::Blocked,
            },
            json!({"from": "todo", "to": "blocked"}),
        ),
        (
            ActivityEvent::ChallengeSolved {
                challenge_id: challenge,
                points: 250,
            },
            json!({"points": 250}),
        ),
        (
            ActivityEvent::ChallengeUnsolved {
                challenge_id: challenge,
                solved_by: Some(actor),
            },
            json!({"solved_by": actor}),
        ),
        (
            ActivityEvent::ChallengeAssigned {
                challenge_id: challenge,
                user_id: user,
            },
            json!({"user_id": user}),
        ),
        (
            ActivityEvent::ChallengeUnassigned {
                challenge_id: challenge,
                user_id: user,
            },
            json!({"user_id": user}),
        ),
        (
            ActivityEvent::ChallengeDeleted {
                challenge_id: challenge,
                name: "flag".to_owned(),
                category: "rev".to_owned(),
                notes: 1,
                attachments: 3,
            },
            json!({"name": "flag", "category": "rev", "notes": 1, "attachments": 3}),
        ),
        (
            ActivityEvent::TagCreated {
                tag_id: tag,
                slug: "flag".to_owned(),
            },
            json!({"slug": "flag"}),
        ),
        (
            ActivityEvent::TagRenamed {
                tag_id: tag,
                from: "flag".to_owned(),
                to: "c#".to_owned(),
            },
            json!({"from": "flag", "to": "c#"}),
        ),
        (
            ActivityEvent::TagDeleted {
                tag_id: tag,
                slug: "c#".to_owned(),
                challenges: 2,
            },
            json!({"slug": "c#", "challenges": 2}),
        ),
        (
            ActivityEvent::NoteAdded {
                note_id: note,
                challenge_id: challenge,
            },
            json!({"challenge_id": challenge}),
        ),
        (
            ActivityEvent::NoteDeleted {
                note_id: note,
                challenge_id: challenge,
                author_id: Some(user),
            },
            json!({"challenge_id": challenge, "author_id": user}),
        ),
        (
            ActivityEvent::MemberJoined {
                user_id: Some(user),
                role: GuestRole::Member,
                invited_by: Some(actor),
            },
            json!({"role": "member", "invited_by": actor}),
        ),
    ];

    // Long before the transaction: the line is dated by its caller, not by the
    // column's default.
    let at = Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();
    let txn = db.begin().await.expect("a transaction must open");
    for (event, _) in &events {
        activity_service::record(&txn, workspace_id, actor, at, event)
            .await
            .unwrap_or_else(|error| panic!("{} must be admitted: {error}", event.kind()));
    }
    txn.commit().await.expect("the lines commit");

    let rows = activity_log::Entity::find()
        .filter(activity_log::Column::WorkspaceId.eq(workspace_id))
        .all(&db)
        .await
        .expect("the feed must be readable");
    assert_eq!(rows.len(), events.len(), "one row per event");
    for (event, payload) in &events {
        let row = rows
            .iter()
            .find(|row| row.r#type == event.kind())
            .unwrap_or_else(|| panic!("no row for {}", event.kind()));
        assert_eq!(row.actor_id, Some(actor));
        let target = match event.kind().split('.').next() {
            Some("tag") => ("tag", tag),
            Some("note") => ("note", note),
            Some("member") => ("member", user),
            _ => ("challenge", challenge),
        };
        assert_eq!(
            (row.target_type.as_str(), row.target_id),
            (target.0, Some(target.1))
        );
        assert_eq!(&row.payload, payload, "{}", event.kind());
        assert_eq!(row.created_at, at, "{}", event.kind());
    }
}

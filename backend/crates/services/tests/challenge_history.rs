//! The history of a challenge against Postgres: every event it shows, who it
//! names, what it reads of the notes and of the files, and its pages.
//!
//! Runs against the shared test database, on rows of the test's own, except the
//! count of queries, which gets a database where nothing else runs. The
//! services come from `test_env`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, Duration, SubsecRound, Utc};
use domain::dto::activity::{ChallengeEvent, ChallengeField, ChallengeHistoryPage, HistoryQuery};
use domain::dto::challenge::ChallengeStatus;
use domain::dto::team::TeamRole;
use domain::entities::{
    categories, challenge_attachments, challenge_notes, challenges, team_members, teams, users,
    workspaces,
};
use migration::MigratorTrait;
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set, TransactionTrait};
use services::activity_service::{self, ActivityEvent};
use services::challenge_history::challenge_history;
use services::challenge_service::ChallengeError;
use services::workspace_service::WorkspaceError;
use uuid::Uuid;

#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/shared.rs"]
mod shared;

use scratch::in_scratch_database;

async fn create_user(db: &DatabaseConnection) -> Uuid {
    users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("h{}", &Uuid::now_v7().simple().to_string()[4..])),
        password_hash: Set("not-a-real-hash".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

struct World {
    team: Uuid,
    workspace: Uuid,
    captain: Uuid,
    viewer: Uuid,
}

async fn world(db: &DatabaseConnection) -> World {
    categories::Entity::insert(categories::ActiveModel {
        slug: Set("pwn".to_owned()),
        color: Set("rose".to_owned()),
        display_order: Set(20),
    })
    .on_conflict(
        OnConflict::column(categories::Column::Slug)
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .await
    .expect("the category must be writable");
    let (captain, viewer) = (create_user(db).await, create_user(db).await);
    let team = Uuid::now_v7();
    teams::ActiveModel {
        id: Set(team),
        slug: Set(format!("history-{}", team.simple())),
        name: Set("History".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert");
    for (user, role) in [(captain, TeamRole::Captain), (viewer, TeamRole::Viewer)] {
        team_members::ActiveModel {
            team_id: Set(team),
            user_id: Set(user),
            role: Set(role.as_str().to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the fixture team member must insert");
    }
    World {
        workspace: create_workspace(db, team).await,
        team,
        captain,
        viewer,
    }
}

async fn create_workspace(db: &DatabaseConnection, team: Uuid) -> Uuid {
    workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(Some(team)),
        slug: Set(format!("history-{}", Uuid::now_v7().simple())),
        name: Set("History".to_owned()),
        color: Set("ember".to_owned()),
        r#type: Set("event".to_owned()),
        mode: Set("team".to_owned()),
        default_writeup_visibility: Set("draft".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture workspace must insert")
    .id
}

/// A challenge whose slug is its name.
async fn create_challenge(db: &DatabaseConnection, workspace: Uuid, name: &str) -> Uuid {
    challenges::ActiveModel {
        id: Set(Uuid::now_v7()),
        workspace_id: Set(workspace),
        slug: Set(name.to_owned()),
        name: Set(name.to_owned()),
        category: Set("pwn".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture challenge must insert")
    .id
}

async fn create_note(db: &DatabaseConnection, challenge: Uuid, author: Uuid, title: &str) -> Uuid {
    challenge_notes::ActiveModel {
        challenge_id: Set(challenge),
        author_id: Set(Some(author)),
        title: Set(title.to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the note must insert")
    .id
}

async fn create_file(db: &DatabaseConnection, w: &World, challenge: Uuid, name: &str) -> Uuid {
    challenge_attachments::ActiveModel {
        workspace_id: Set(w.workspace),
        challenge_id: Set(challenge),
        uploader_id: Set(Some(w.captain)),
        filename: Set(name.to_owned()),
        content_type: Set("application/octet-stream".to_owned()),
        size_bytes: Set(1),
        sha256: Set(vec![0; 32]),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the file must insert")
    .id
}

async fn record(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
    at: DateTime<Utc>,
    event: &ActivityEvent,
) {
    let txn = db.begin().await.expect("a transaction must begin");
    activity_service::record(&txn, workspace, actor, at, event)
        .await
        .expect("the line must be written");
    txn.commit().await.expect("the transaction must commit");
}

async fn read(
    db: &DatabaseConnection,
    w: &World,
    slug: &str,
    cursor: Option<String>,
    limit: u64,
) -> Result<ChallengeHistoryPage, ChallengeError> {
    let query = HistoryQuery { cursor, limit };
    challenge_history(db, w.workspace, w.viewer, slug, &query).await
}

/// Every event about a challenge, its notes and its files, and no other: the
/// workspace has its tags, other challenges and theirs.
#[tokio::test]
async fn the_history_holds_every_event_of_the_challenge() {
    let db = shared::connect().await;
    let w = world(&db).await;
    let leaver = create_user(&db).await;
    let gone = create_user(&db).await;
    let ours = create_challenge(&db, w.workspace, "ours").await;
    let other = create_challenge(&db, w.workspace, "other").await;
    let kept = create_note(&db, ours, w.captain, "Kept").await;
    let file = create_file(&db, &w, ours, "kept.bin").await;
    let foreign_note = create_note(&db, other, w.captain, "Theirs").await;
    let (lost_note, lost_file) = (Uuid::now_v7(), Uuid::now_v7());

    let named = |user: Uuid| Some(user);
    // Each event, and who the history names beside its actor.
    let events = [
        ActivityEvent::ChallengeCreated {
            challenge_id: ours,
            name: "First name".to_owned(),
            category: "pwn".to_owned(),
        },
        ActivityEvent::ChallengeUpdated {
            challenge_id: ours,
            fields: BTreeSet::from([ChallengeField::Flag, ChallengeField::Name]),
        },
        ActivityEvent::ChallengeStatusChanged {
            challenge_id: ours,
            from: ChallengeStatus::Todo,
            to: ChallengeStatus::Blocked,
        },
        ActivityEvent::ChallengeAssigned {
            challenge_id: ours,
            user_id: leaver,
        },
        ActivityEvent::ChallengeUnassigned {
            challenge_id: ours,
            user_id: gone,
        },
        ActivityEvent::ChallengeSolved {
            challenge_id: ours,
            points: 250,
        },
        ActivityEvent::ChallengeUnsolved {
            challenge_id: ours,
            solved_by: named(leaver),
        },
        ActivityEvent::NoteAdded {
            note_id: kept,
            challenge_id: ours,
        },
        ActivityEvent::NoteAdded {
            note_id: lost_note,
            challenge_id: ours,
        },
        ActivityEvent::NoteDeleted {
            note_id: lost_note,
            challenge_id: ours,
            author_id: named(leaver),
        },
        ActivityEvent::AttachmentAdded {
            attachment_id: file,
            challenge_id: ours,
        },
        ActivityEvent::AttachmentAdded {
            attachment_id: lost_file,
            challenge_id: ours,
        },
        ActivityEvent::AttachmentDeleted {
            attachment_id: lost_file,
            challenge_id: ours,
            uploader_id: None,
        },
    ];
    let start = Utc::now().trunc_subsecs(6) - Duration::hours(1);
    for (n, event) in events.iter().enumerate() {
        let actor = if n == 0 { gone } else { leaver };
        record(
            &db,
            w.workspace,
            actor,
            start + Duration::seconds(n as i64),
            event,
        )
        .await;
    }
    for event in [
        ActivityEvent::ChallengeSolved {
            challenge_id: other,
            points: 1,
        },
        ActivityEvent::NoteAdded {
            note_id: foreign_note,
            challenge_id: other,
        },
        ActivityEvent::TagCreated {
            tag_id: ours,
            slug: "rop".to_owned(),
        },
    ] {
        record(&db, w.workspace, w.captain, Utc::now(), &event).await;
    }
    users::Entity::delete_by_id(gone)
        .exec(&db)
        .await
        .expect("the account must go");

    let page = read(&db, &w, "ours", None, 50).await.expect("readable");
    assert_eq!(page.next_cursor, None);
    let mut lines = page.items;
    lines.reverse();
    assert_eq!(lines.len(), events.len());
    for (n, line) in lines.iter().enumerate() {
        assert_eq!(line.at, start + Duration::seconds(n as i64));
        // `leaver` never had access here, and is named all the same.
        let actor = line.actor.as_ref().map(|who| who.user_id);
        assert_eq!(actor, (n != 0).then_some(leaver), "{:?}", line.event);
    }
    let who = lines[1].actor.clone();
    let expected = [
        ChallengeEvent::Created {
            name: "First name".to_owned(),
            category: "pwn".to_owned(),
        },
        ChallengeEvent::Updated {
            fields: vec![ChallengeField::Name, ChallengeField::Flag],
        },
        ChallengeEvent::StatusChanged {
            from: ChallengeStatus::Todo,
            to: ChallengeStatus::Blocked,
        },
        ChallengeEvent::Assigned { user: who.clone() },
        ChallengeEvent::Unassigned { user: None },
        ChallengeEvent::Solved { points: 250 },
        ChallengeEvent::Unsolved {
            solved_by: who.clone(),
        },
        ChallengeEvent::NoteAdded {
            note_id: kept,
            title: Some("Kept".to_owned()),
        },
        ChallengeEvent::NoteAdded {
            note_id: lost_note,
            title: None,
        },
        ChallengeEvent::NoteDeleted {
            note_id: lost_note,
            author: who,
        },
        ChallengeEvent::AttachmentAdded {
            attachment_id: file,
            filename: Some("kept.bin".to_owned()),
        },
        ChallengeEvent::AttachmentAdded {
            attachment_id: lost_file,
            filename: None,
        },
        ChallengeEvent::AttachmentDeleted {
            attachment_id: lost_file,
            uploader: None,
        },
    ];
    let shown: Vec<ChallengeEvent> = lines.into_iter().map(|line| line.event).collect();
    assert_eq!(shown, expected);
}

/// A line that names what is not of this challenge, or that another workspace
/// holds, tells nothing of it. Nothing writes one: this is what is left if
/// something ever does.
#[tokio::test]
async fn a_line_that_lies_shows_nothing_of_elsewhere() {
    let db = shared::connect().await;
    let w = world(&db).await;
    let ours = create_challenge(&db, w.workspace, "ours").await;
    let elsewhere = create_workspace(&db, w.team).await;
    let theirs = create_challenge(&db, elsewhere, "theirs").await;
    let note = create_note(&db, theirs, w.captain, "Secret").await;
    let there = World {
        workspace: elsewhere,
        ..w
    };
    let file = create_file(&db, &there, theirs, "secret.bin").await;
    let at = Utc::now();
    for (workspace, event) in [
        (
            w.workspace,
            ActivityEvent::NoteAdded {
                note_id: note,
                challenge_id: ours,
            },
        ),
        (
            w.workspace,
            ActivityEvent::AttachmentAdded {
                attachment_id: file,
                challenge_id: ours,
            },
        ),
        (
            elsewhere,
            ActivityEvent::ChallengeSolved {
                challenge_id: ours,
                points: 1,
            },
        ),
    ] {
        record(&db, workspace, w.captain, at, &event).await;
    }
    let page = read(&db, &w, "ours", None, 50).await.expect("readable");
    let shown: Vec<ChallengeEvent> = page.items.into_iter().map(|line| line.event).collect();
    assert_eq!(shown.len(), 2);
    assert!(shown.contains(&ChallengeEvent::NoteAdded {
        note_id: note,
        title: None,
    }));
    assert!(shown.contains(&ChallengeEvent::AttachmentAdded {
        attachment_id: file,
        filename: None,
    }));
}

/// Sixty lines of one instant, over several pages: each comes once.
#[tokio::test]
async fn equal_dates_neither_repeat_nor_hide_a_line() {
    let db = shared::connect().await;
    let w = world(&db).await;
    let challenge = create_challenge(&db, w.workspace, "busy").await;
    let at = Utc::now();
    for points in 0..60 {
        let event = ActivityEvent::ChallengeSolved {
            challenge_id: challenge,
            points,
        };
        record(&db, w.workspace, w.captain, at, &event).await;
    }
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = read(&db, &w, "busy", cursor, 25).await.expect("readable");
        assert!(page.items.len() <= 25);
        seen.extend(page.items.into_iter().map(|line| match line.event {
            ChallengeEvent::Solved { points } => points,
            other => panic!("{other:?}"),
        }));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 60);
    assert_eq!(BTreeSet::from_iter(seen), BTreeSet::from_iter(0..60));
    // Whoever calls the service without `validate()` gets a page all the same.
    let none = read(&db, &w, "busy", None, 0).await.expect("readable");
    assert_eq!(none.items.len(), 1);
    let refused = read(&db, &w, "busy", Some("x".to_owned()), 25).await;
    assert!(matches!(refused, Err(ChallengeError::InvalidCursor(_))));
}

/// Whoever is not in the workspace learns nothing, and neither a challenge of
/// another workspace nor one that is gone has a history here.
#[tokio::test]
async fn the_history_is_the_workspace_s() {
    let db = shared::connect().await;
    let w = world(&db).await;
    let challenge = create_challenge(&db, w.workspace, "ours").await;
    let elsewhere = create_workspace(&db, w.team).await;
    create_challenge(&db, elsewhere, "theirs").await;

    let query = HistoryQuery {
        cursor: Some("nonsense".to_owned()),
        limit: 50,
    };
    let stranger = create_user(&db).await;
    let refused = challenge_history(&db, w.workspace, stranger, "ours", &query).await;
    assert!(matches!(
        refused,
        Err(ChallengeError::Workspace(WorkspaceError::WorkspaceNotFound))
    ));
    let refused = read(&db, &w, "theirs", None, 50).await;
    assert!(matches!(refused, Err(ChallengeError::ChallengeNotFound)));

    let empty = read(&db, &w, "ours", None, 50).await.expect("readable");
    assert!(empty.items.is_empty() && empty.next_cursor.is_none());
    challenges::Entity::delete_by_id(challenge)
        .exec(&db)
        .await
        .expect("the challenge must go");
    let refused = read(&db, &w, "ours", None, 50).await;
    assert!(matches!(refused, Err(ChallengeError::ChallengeNotFound)));
}

/// Ten lines and a hundred cost the same number of queries.
#[tokio::test]
async fn a_page_costs_a_fixed_number_of_queries() {
    in_scratch_database(|mut db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("the migrations must apply");
        let w = world(&db).await;
        let challenge = create_challenge(&db, w.workspace, "busy").await;
        for n in 0..100 {
            let event = match n % 2 {
                0 => ActivityEvent::NoteAdded {
                    note_id: create_note(&db, challenge, w.captain, "x").await,
                    challenge_id: challenge,
                },
                _ => ActivityEvent::AttachmentAdded {
                    attachment_id: create_file(&db, &w, challenge, "x").await,
                    challenge_id: challenge,
                },
            };
            record(&db, w.workspace, create_user(&db).await, Utc::now(), &event).await;
        }
        let queries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&queries);
        db.set_metric_callback(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let mut costs = Vec::new();
        for limit in [10, 100] {
            queries.store(0, Ordering::SeqCst);
            let page = read(&db, &w, "busy", None, limit).await.expect("readable");
            assert_eq!(page.items.len() as u64, limit);
            assert!(page.items.iter().all(|line| line.actor.is_some()));
            costs.push(queries.load(Ordering::SeqCst));
        }
        assert_eq!(costs[0], costs[1], "{costs:?}");
        db.close().await.ok();
    })
    .await;
}

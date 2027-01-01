//! The list of a workspace's challenges against Postgres: what each filter
//! keeps, the order of every sort and its pages, who is shown as assigned, and
//! what a page costs.
//!
//! Runs against the shared test database, on rows of the test's own, except the
//! count of queries, which gets a database where nothing else runs. The
//! services come from `test_env`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Duration, SubsecRound, Utc};
use domain::dto::challenge::{ChallengeStatus, Difficulty};
use domain::dto::challenge_list::{
    CategoryCounts, ChallengeCounts, ChallengePage, ChallengeSearchInput,
};
use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{
    categories, challenge_assignments, challenge_attachments, challenge_notes, challenge_tags,
    challenges, tags, team_members, teams, users, workspace_members, workspaces,
};
use migration::MigratorTrait;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, OnConflict, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection,
    DbBackend, EntityTrait, QueryFilter, Set, Statement,
};
use serde_json::{Value, json};
use services::challenge_list::search_challenges;
use services::challenge_service::ChallengeError;
use services::search_text::normalised;
use services::workspace_service::WorkspaceError;
use uuid::Uuid;

#[path = "common/scratch.rs"]
mod scratch;
#[path = "common/shared.rs"]
mod shared;

use scratch::{base_url, in_scratch_database, with_database};

async fn connect() -> DatabaseConnection {
    let db = shared::connect().await;
    ensure_categories(&db).await;
    db
}

async fn ensure_categories(db: &DatabaseConnection) {
    for (slug, color, order) in [
        ("web", "blue", 10),
        ("pwn", "rose", 20),
        ("rev", "teal", 30),
    ] {
        categories::Entity::insert(categories::ActiveModel {
            slug: Set(slug.to_owned()),
            color: Set(color.to_owned()),
            display_order: Set(order),
        })
        .on_conflict(
            OnConflict::column(categories::Column::Slug)
                .do_nothing()
                .to_owned(),
        )
        .exec_without_returning(db)
        .await
        .expect("the categories must be writable");
    }
}

async fn create_user(db: &DatabaseConnection) -> Uuid {
    users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(format!("l{}", &Uuid::now_v7().simple().to_string()[4..])),
        password_hash: Set("not-a-real-hash".to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture user must insert")
    .id
}

async fn join(db: &DatabaseConnection, team: Uuid, user: Uuid, role: TeamRole) {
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

async fn exclude(db: &DatabaseConnection, workspace: Uuid, user: Uuid) {
    workspace_members::ActiveModel {
        workspace_id: Set(workspace),
        user_id: Set(user),
        role: Set(Some(Membership::Excluded.as_str().to_owned())),
        is_guest: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the exclusion must insert");
}

async fn create_workspace(db: &DatabaseConnection, team: Uuid) -> Uuid {
    workspaces::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(Some(team)),
        slug: Set(format!("list-{}", Uuid::now_v7().simple())),
        name: Set("List".to_owned()),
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

struct World {
    team: Uuid,
    workspace: Uuid,
    captain: Uuid,
    member: Uuid,
    viewer: Uuid,
}

async fn world(db: &DatabaseConnection) -> World {
    let [captain, member, viewer] = [
        create_user(db).await,
        create_user(db).await,
        create_user(db).await,
    ];
    let team = Uuid::now_v7();
    teams::ActiveModel {
        id: Set(team),
        slug: Set(format!("list-{}", team.simple())),
        name: Set("List".to_owned()),
        color: Set("ember".to_owned()),
        created_by: Set(Some(captain)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture team must insert");
    join(db, team, captain, TeamRole::Captain).await;
    join(db, team, member, TeamRole::Member).await;
    join(db, team, viewer, TeamRole::Viewer).await;
    World {
        workspace: create_workspace(db, team).await,
        team,
        captain,
        member,
        viewer,
    }
}

/// A challenge written in the table, for what a creation does not choose.
async fn insert(
    db: &DatabaseConnection,
    workspace: Uuid,
    name: &str,
    change: impl FnOnce(&mut challenges::ActiveModel),
) -> Uuid {
    let id = Uuid::now_v7();
    let mut row = challenges::ActiveModel {
        id: Set(id),
        workspace_id: Set(workspace),
        slug: Set(format!("c-{}", id.simple())),
        name: Set(name.to_owned()),
        category: Set("pwn".to_owned()),
        ..Default::default()
    };
    change(&mut row);
    row.insert(db)
        .await
        .expect("the fixture challenge must insert");
    id
}

async fn assign(db: &DatabaseConnection, challenge: Uuid, user: Uuid, at: DateTime<Utc>) {
    challenge_assignments::ActiveModel {
        challenge_id: Set(challenge),
        user_id: Set(user),
        assigned_at: Set(at.into()),
    }
    .insert(db)
    .await
    .expect("the assignment must insert");
}

async fn tag(db: &DatabaseConnection, workspace: Option<Uuid>, slug: &str, on: &[Uuid]) -> Uuid {
    let tag = tags::ActiveModel {
        workspace_id: Set(workspace),
        slug: Set(slug.to_owned()),
        is_system: Set(workspace.is_none()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the fixture tag must insert")
    .id;
    for challenge in on {
        challenge_tags::ActiveModel {
            challenge_id: Set(*challenge),
            tag_id: Set(tag),
        }
        .insert(db)
        .await
        .expect("the tag must be put on");
    }
    tag
}

fn asking(body: Value) -> ChallengeSearchInput {
    serde_json::from_value(body).expect("a body the route takes")
}

async fn list(
    db: &DatabaseConnection,
    workspace: Uuid,
    actor: Uuid,
    body: Value,
) -> Result<ChallengePage, ChallengeError> {
    search_challenges(db, workspace, actor, &asking(body)).await
}

/// The names `body` finds, in the order they come.
async fn names(db: &DatabaseConnection, w: &World, body: Value) -> Vec<String> {
    let page = list(db, w.workspace, w.viewer, body)
        .await
        .expect("readable");
    page.items.into_iter().map(|item| item.name).collect()
}

/// Each filter alone, then together: what they share is kept. One that names
/// nothing of this workspace keeps nothing, and says no more.
#[tokio::test]
async fn each_filter_keeps_what_it_says() {
    let db = connect().await;
    let w = world(&db).await;
    let ws = w.workspace;
    let heap = insert(&db, ws, "heap", |row| {
        row.difficulty = Set(Some("hard".to_owned()));
    })
    .await;
    let rop = insert(&db, ws, "rop", |row| {
        row.difficulty = Set(Some("easy".to_owned()));
        row.status = Set("blocked".to_owned());
    })
    .await;
    let xss = insert(&db, ws, "xss", |row| {
        row.category = Set("web".to_owned());
        row.status = Set("in_progress".to_owned());
    })
    .await;
    insert(&db, ws, "crackme", |row| {
        row.category = Set("rev".to_owned());
    })
    .await;
    let now = Utc::now();
    assign(&db, heap, w.member, now).await;
    assign(&db, xss, w.captain, now).await;
    assign(&db, xss, w.viewer, now).await;
    let both = tag(&db, Some(ws), "both", &[heap, rop]).await;
    let one = tag(&db, Some(ws), "one", &[rop, xss]).await;
    let unused = tag(&db, Some(ws), "unused", &[]).await;

    // The same names elsewhere, which nothing here must find.
    let elsewhere = create_workspace(&db, w.team).await;
    let foreign = insert(&db, elsewhere, "heap", |_| {}).await;
    assign(&db, foreign, w.member, now).await;
    let foreign_tag = tag(&db, Some(elsewhere), "theirs", &[foreign]).await;
    let stranger = create_user(&db).await;

    for (body, expected) in [
        (json!({}), "crackme heap rop xss"),
        (
            json!({ "categories": [], "statuses": [], "difficulties": [], "tag_ids": [],
                    "assignee": null, "cursor": null }),
            "crackme heap rop xss",
        ),
        (json!({ "categories": ["PWN"] }), "heap rop"),
        (json!({ "categories": ["web", "rev"] }), "crackme xss"),
        (json!({ "categories": ["no-such"] }), ""),
        (json!({ "statuses": ["todo"] }), "crackme heap"),
        (json!({ "statuses": ["blocked", "in_progress"] }), "rop xss"),
        (json!({ "statuses": ["solved"] }), ""),
        (json!({ "difficulties": ["hard"] }), "heap"),
        (json!({ "difficulties": ["none"] }), "crackme xss"),
        (
            json!({ "difficulties": ["none", "easy"] }),
            "crackme rop xss",
        ),
        (json!({ "assignee": "me" }), "xss"),
        (json!({ "assignee": "none" }), "crackme rop"),
        (json!({ "assignee": w.member }), "heap"),
        (json!({ "assignee": stranger }), ""),
        (json!({ "assignee": Uuid::now_v7() }), ""),
        (json!({ "tag_ids": [both] }), "heap rop"),
        (json!({ "tag_ids": [both, one] }), "rop"),
        (json!({ "tag_ids": [one, one] }), "rop xss"),
        (json!({ "tag_ids": [one, unused] }), ""),
        (json!({ "tag_ids": [foreign_tag] }), ""),
        (json!({ "tag_ids": [Uuid::now_v7()] }), ""),
        (json!({ "categories": ["pwn"], "tag_ids": [one] }), "rop"),
        (
            json!({ "categories": ["pwn"], "statuses": ["todo"], "assignee": w.member }),
            "heap",
        ),
    ] {
        let mut found = names(&db, &w, body.clone()).await;
        found.sort();
        assert_eq!(found.join(" "), expected, "{body}");
    }
}

/// Every sort in both directions, whole and two by two: the pages put together
/// are the list. The id decides between equals, and a challenge without a
/// difficulty comes last whichever way.
#[tokio::test]
async fn every_sort_has_its_order_and_its_pages() {
    let db = connect().await;
    let w = world(&db).await;
    let start = Utc::now().trunc_subsecs(6) - Duration::days(1);
    // Name, difficulty, points, day it was created, day it changed.
    let rows = [
        ("Zebra", Some("easy"), 500, 0, 9),
        ("abc", None, 100, 1, 8),
        ("Éclair", Some("insane"), 100, 2, 7),
        ("Abc", Some("medium"), 0, 2, 7),
        ("ábc", Some("easy"), 300, 3, 6),
        ("Zoo", None, 500, 4, 5),
        ("Zebra", Some("hard"), 250, 5, 5),
    ];
    for (name, difficulty, points, created, updated) in rows {
        insert(&db, w.workspace, name, |row| {
            row.difficulty = Set(difficulty.map(str::to_owned));
            row.points = Set(points);
            row.created_at = Set((start + Duration::minutes(created)).into());
            row.updated_at = Set((start + Duration::minutes(updated)).into());
        })
        .await;
    }
    // What each challenge is called below: its place in `rows`.
    let stored = challenges::Entity::find()
        .filter(challenges::Column::WorkspaceId.eq(w.workspace))
        .all(&db)
        .await
        .expect("readable");
    let mut ids: Vec<Uuid> = stored.iter().map(|row| row.id).collect();
    ids.sort();

    for (sort, order, expected) in [
        ("created_at", "asc", [0, 1, 2, 3, 4, 5, 6]),
        ("created_at", "desc", [6, 5, 4, 3, 2, 1, 0]),
        ("updated_at", "asc", [5, 6, 4, 2, 3, 1, 0]),
        ("updated_at", "desc", [0, 1, 3, 2, 4, 6, 5]),
        ("name", "asc", [1, 3, 4, 2, 0, 6, 5]),
        ("name", "desc", [5, 6, 0, 2, 4, 3, 1]),
        ("points", "asc", [3, 1, 2, 6, 4, 0, 5]),
        ("points", "desc", [5, 0, 4, 6, 2, 1, 3]),
        ("difficulty", "asc", [0, 4, 3, 6, 2, 1, 5]),
        ("difficulty", "desc", [2, 6, 3, 4, 0, 5, 1]),
    ] {
        for limit in [100, 2] {
            let mut seen = Vec::new();
            let mut cursor = Value::Null;
            loop {
                let body =
                    json!({ "sort": sort, "order": order, "limit": limit, "cursor": cursor });
                let page = list(&db, w.workspace, w.viewer, body)
                    .await
                    .expect("readable");
                assert_eq!(
                    page.counts.is_some(),
                    cursor == Value::Null,
                    "the first page"
                );
                assert!(page.items.len() <= limit);
                seen.extend(page.items.iter().map(|item| {
                    ids.iter()
                        .position(|id| *id == item.id)
                        .expect("one of these")
                }));
                let Some(next) = page.next_cursor else { break };
                cursor = json!(next);
            }
            assert_eq!(seen, expected, "{sort} {order}, by {limit}");
        }
    }
}

/// Sixty challenges of one instant, over several pages: each comes once.
#[tokio::test]
async fn equal_dates_neither_repeat_nor_hide_a_challenge() {
    let db = connect().await;
    let w = world(&db).await;
    let at = Utc::now().trunc_subsecs(6);
    let mut expected = BTreeSet::new();
    for n in 0..60 {
        let id = insert(&db, w.workspace, &format!("c{n}"), |row| {
            row.created_at = Set(at.into());
        })
        .await;
        expected.insert(id);
    }
    // Whoever calls the service without `validate()` gets a page all the same.
    let none = list(&db, w.workspace, w.viewer, json!({ "limit": 0 })).await;
    assert_eq!(none.expect("readable").items.len(), 1);
    for order in ["asc", "desc"] {
        let mut seen = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let body = json!({ "order": order, "limit": 25, "cursor": cursor });
            let page = list(&db, w.workspace, w.viewer, body)
                .await
                .expect("readable");
            seen.extend(page.items.iter().map(|item| item.id));
            let Some(next) = page.next_cursor else { break };
            cursor = json!(next);
        }
        assert_eq!(seen.len(), 60, "{order}");
        assert_eq!(BTreeSet::from_iter(seen), expected, "{order}");
    }
}

/// A cursor goes with its sort and its order. Under any other, it is refused
/// rather than read as something else.
#[tokio::test]
async fn a_cursor_of_another_sort_is_refused() {
    let db = connect().await;
    let w = world(&db).await;
    for name in ["a", "b"] {
        insert(&db, w.workspace, name, |_| {}).await;
    }
    let ask = async |sort: &str, order: &str, cursor: Option<&str>| {
        let body = json!({ "sort": sort, "order": order, "limit": 1, "cursor": cursor });
        list(&db, w.workspace, w.viewer, body).await
    };
    let first = ask("created_at", "desc", None).await.expect("readable");
    let cursor = first.next_cursor.expect("there is another page");
    assert!(ask("created_at", "desc", Some(&cursor)).await.is_ok());
    // `updated_at` is an instant too: only the name of the sort tells them
    // apart.
    for (sort, order) in [
        ("updated_at", "desc"),
        ("created_at", "asc"),
        ("name", "desc"),
        ("points", "desc"),
    ] {
        let refused = ask(sort, order, Some(&cursor)).await;
        assert!(
            matches!(refused, Err(ChallengeError::InvalidCursor(_))),
            "{sort} {order}"
        );
    }
}

/// Whoever lost their access is nobody's assignee: not shown, not counted, not
/// found, and a challenge that was theirs alone is free. Back, they have it
/// again. A viewer still has access.
#[tokio::test]
async fn who_lost_their_access_is_assigned_nowhere() {
    let db = connect().await;
    let w = world(&db).await;
    let (gone, excluded) = (create_user(&db).await, create_user(&db).await);
    join(&db, w.team, gone, TeamRole::Member).await;
    join(&db, w.team, excluded, TeamRole::Member).await;
    let now = Utc::now().trunc_subsecs(6);
    let theirs = insert(&db, w.workspace, "theirs", |_| {}).await;
    let shared = insert(&db, w.workspace, "shared", |_| {}).await;
    insert(&db, w.workspace, "free", |_| {}).await;
    for (n, user) in [gone, excluded].into_iter().enumerate() {
        let at = now + Duration::seconds(n as i64);
        assign(&db, theirs, user, at).await;
        assign(&db, shared, user, at).await;
    }
    assign(&db, shared, w.viewer, now + Duration::seconds(5)).await;

    let assignees = async || {
        let page = list(
            &db,
            w.workspace,
            w.captain,
            json!({ "sort": "name", "order": "asc" }),
        )
        .await
        .expect("readable");
        page.items
            .into_iter()
            .map(|item| {
                let users: Vec<Uuid> = item.assignees.iter().map(|who| who.user_id).collect();
                assert_eq!(item.assignee_count, users.len() as u64);
                (item.name, users)
            })
            .collect::<Vec<_>>()
    };
    let named = |name: &str, users: &[Uuid]| (name.to_owned(), users.to_vec());
    let sorted = json!({ "sort": "name", "order": "asc" });
    let filtered = async |assignee: Value| {
        let mut body = sorted.clone();
        body["assignee"] = assignee;
        names(&db, &w, body).await
    };

    assert_eq!(
        assignees().await,
        [
            named("free", &[]),
            named("shared", &[gone, excluded, w.viewer]),
            named("theirs", &[gone, excluded]),
        ]
    );
    assert_eq!(filtered(json!("none")).await, ["free"]);
    assert_eq!(filtered(json!(gone)).await, ["shared", "theirs"]);
    assert_eq!(filtered(json!(excluded)).await, ["shared", "theirs"]);

    exclude(&db, w.workspace, excluded).await;
    team_members::Entity::delete_by_id((w.team, gone))
        .exec(&db)
        .await
        .expect("the member must leave");
    assert_eq!(
        assignees().await,
        [
            named("free", &[]),
            named("shared", &[w.viewer]),
            named("theirs", &[]),
        ]
    );
    assert_eq!(filtered(json!("none")).await, ["free", "theirs"]);
    assert!(filtered(json!(gone)).await.is_empty());
    assert!(filtered(json!(excluded)).await.is_empty());
    assert_eq!(filtered(json!("me")).await, ["shared"], "the viewer's own");

    join(&db, w.team, gone, TeamRole::Viewer).await;
    assert_eq!(filtered(json!(gone)).await, ["shared", "theirs"]);
    assert_eq!(filtered(json!("none")).await, ["free"]);
}

/// A challenge as the list shows it: what hangs off it is counted, its people
/// are named, five of its assignees at most, and its long texts are left out.
#[tokio::test]
async fn an_item_is_the_challenge_without_its_long_texts() {
    let db = connect().await;
    let w = world(&db).await;
    let now = Utc::now().trunc_subsecs(6);
    let leaver = create_user(&db).await;
    let busy = insert(&db, w.workspace, "busy", |row| {
        row.description = Set(Some("canary-description".to_owned()));
        row.connection_info = Set(Some("canary-connection".to_owned()));
        row.external_url = Set(Some("https://canary.test/".to_owned()));
        row.flag_encrypted = Set(Some(b"canary-flag".repeat(3)));
        row.difficulty = Set(Some("insane".to_owned()));
        row.points = Set(321);
        row.status = Set("solved".to_owned());
        row.created_by = Set(Some(leaver));
        row.solved_by = Set(Some(w.member));
        row.created_at = Set((now - Duration::seconds(90)).into());
        row.solved_at = Set(Some(now.into()));
    })
    .await;
    insert(&db, w.workspace, "bare", |_| {}).await;
    let mut crowd = Vec::new();
    for n in 0..7 {
        let user = create_user(&db).await;
        join(&db, w.team, user, TeamRole::Member).await;
        assign(&db, busy, user, now + Duration::seconds(n)).await;
        crowd.push(user);
    }
    tag(&db, Some(w.workspace), "zz", &[busy]).await;
    tag(&db, Some(w.workspace), "aa", &[busy]).await;
    for author in [w.member, w.captain] {
        challenge_notes::ActiveModel {
            challenge_id: Set(busy),
            author_id: Set(Some(author)),
            title: Set("Note".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("the note must insert");
    }
    challenge_attachments::ActiveModel {
        workspace_id: Set(w.workspace),
        challenge_id: Set(busy),
        uploader_id: Set(Some(w.member)),
        filename: Set("a.bin".to_owned()),
        content_type: Set("application/octet-stream".to_owned()),
        size_bytes: Set(1),
        sha256: Set(vec![0; 32]),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("the file must insert");

    let page = list(&db, w.workspace, w.viewer, json!({ "sort": "name" }))
        .await
        .expect("readable");
    let sent = serde_json::to_string(&page).expect("serializable");
    assert!(!sent.contains("canary"), "{sent}");
    let [item, bare] = &page.items[..] else {
        panic!("two challenges")
    };
    assert_eq!(
        (item.id, item.name.as_str(), item.points),
        (busy, "busy", 321)
    );
    assert_eq!(item.status, ChallengeStatus::Solved);
    assert_eq!(item.difficulty, Some(Difficulty::Insane));
    // Off the team, and still named as who created it.
    assert_eq!(
        item.created_by.as_ref().map(|who| who.user_id),
        Some(leaver)
    );
    assert_eq!(
        item.solved_by.as_ref().map(|who| who.user_id),
        Some(w.member)
    );
    assert_eq!(item.time_to_solve_secs, Some(90));
    assert!(item.has_flag && !item.is_upsolve);
    let shown: Vec<Uuid> = item.assignees.iter().map(|who| who.user_id).collect();
    assert_eq!(shown, crowd[..5]);
    assert_eq!(item.assignees[1].assigned_at, now + Duration::seconds(1));
    assert_eq!(item.assignee_count, 7);
    let slugs: Vec<&str> = item.tags.iter().map(|tag| tag.slug.as_str()).collect();
    assert_eq!(slugs, ["aa", "zz"]);
    assert_eq!((item.note_count, item.attachment_count), (2, 1));

    assert!(bare.assignees.is_empty() && bare.tags.is_empty() && !bare.has_flag);
    assert_eq!(
        (bare.assignee_count, bare.note_count, bare.attachment_count),
        (0, 0, 0)
    );
    assert!(bare.created_by.is_none() && bare.solved_by.is_none());
}

/// The counts are of the whole workspace and of no other, whatever is filtered
/// or searched, and come with the first page alone.
#[tokio::test]
async fn the_counts_ignore_the_filters() {
    let db = connect().await;
    let w = world(&db).await;
    let elsewhere = create_workspace(&db, w.team).await;
    insert(&db, elsewhere, "theirs", |row| {
        row.category = Set("rev".to_owned());
    })
    .await;
    for (status, category) in [
        ("todo", "web"),
        ("todo", "pwn"),
        ("in_progress", "web"),
        ("blocked", "web"),
        ("solved", "web"),
        ("solved", "pwn"),
    ] {
        insert(&db, w.workspace, status, |row| {
            row.category = Set(category.to_owned());
            row.status = Set(status.to_owned());
            row.solved_at = Set((status == "solved").then(|| Utc::now().into()));
        })
        .await;
    }
    let by_status = ChallengeCounts {
        todo: 2,
        in_progress: 1,
        solved: 2,
        blocked: 1,
    };
    let by_category = [("pwn", 2, 1), ("web", 4, 1)].map(|(category, total, solved)| {
        // `rev` holds nothing here: it has no entry.
        CategoryCounts {
            category: category.to_owned(),
            total,
            solved,
        }
    });
    for body in [
        json!({}),
        json!({ "statuses": ["solved"] }),
        json!({ "categories": ["web"] }),
        json!({ "categories": ["no-such"] }),
        json!({ "q": "todo" }),
    ] {
        let page = list(&db, w.workspace, w.viewer, body.clone()).await;
        let page = page.expect("readable");
        assert_eq!(page.counts, Some(by_status), "{body}");
        assert_eq!(
            page.category_counts.as_deref(),
            Some(&by_category[..]),
            "{body}"
        );
    }

    let first = list(&db, w.workspace, w.viewer, json!({ "limit": 2 })).await;
    let cursor = first.expect("readable").next_cursor.expect("another page");
    let body = json!({ "limit": 2, "cursor": cursor });
    let next = list(&db, w.workspace, w.viewer, body)
        .await
        .expect("readable");
    assert_eq!((next.counts, next.category_counts), (None, None));
}

/// The access comes first, whatever is sent, and an archived workspace is read
/// like another.
#[tokio::test]
async fn who_has_no_access_learns_nothing_and_an_archive_is_read() {
    let db = connect().await;
    let w = world(&db).await;
    insert(&db, w.workspace, "one", |_| {}).await;
    let (stranger, excluded) = (create_user(&db).await, create_user(&db).await);
    join(&db, w.team, excluded, TeamRole::Admin).await;
    exclude(&db, w.workspace, excluded).await;
    for actor in [stranger, excluded] {
        for body in [json!({}), json!({ "cursor": "nonsense" })] {
            let refused = list(&db, w.workspace, actor, body).await;
            assert!(matches!(
                refused,
                Err(ChallengeError::Workspace(WorkspaceError::WorkspaceNotFound))
            ));
        }
    }

    workspaces::ActiveModel {
        id: Set(w.workspace),
        archived: Set(true),
        updated_at: Set(Utc::now().into()),
        ..Default::default()
    }
    .update(&db)
    .await
    .expect("the workspace must be archived");
    assert_eq!(names(&db, &w, json!({})).await, ["one"]);
}

/// What a search finds, and where: any part of a word, whatever the case and
/// the accents on either side, in the name, the description or a tag.
#[tokio::test]
async fn a_search_finds_words_whatever_their_accents() {
    let db = connect().await;
    let w = world(&db).await;
    let described = |text: &str| {
        let text = text.to_owned();
        move |row: &mut challenges::ActiveModel| row.description = Set(Some(text))
    };
    let ws = w.workspace;
    insert(&db, ws, "Déchiffrer", described("Un cœur à nu")).await;
    insert(
        &db,
        ws,
        "DECHIFFRER 2",
        described("50% of _x_ \\ \"q\" it's"),
    )
    .await;
    insert(&db, ws, "Baby heap", described("An OVERFLOW in ptmalloc")).await;
    let rop = insert(&db, ws, "E\u{301}te\u{301}", |_| {}).await;
    insert(&db, ws, "漢字", |row| {
        row.connection_info = Set(Some("nc secret.test 1".to_owned()));
        row.external_url = Set(Some("https://secret.test/".to_owned()));
    })
    .await;
    challenge_notes::ActiveModel {
        challenge_id: Set(rop),
        author_id: Set(Some(w.member)),
        title: Set("secret".to_owned()),
        body: Set("secret".to_owned()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("the note must insert");
    tag(&db, Some(ws), "heap-overflow", &[rop]).await;
    let elsewhere = create_workspace(&db, w.team).await;
    let foreign = insert(&db, elsewhere, "Déchiffrer", |_| {}).await;
    tag(&db, Some(elsewhere), "zzz", &[foreign]).await;

    let (d1, d2, heap, ete, kanji) = ("Déchiffrer", "DECHIFFRER 2", "Baby heap", "Été", "漢字");
    for (q, expected) in [
        ("DECHIFFRER", vec![d1, d2]),
        ("déchiffrer", vec![d1, d2]),
        ("de\u{301}chiffrer", vec![d1, d2]),
        ("chiff", vec![d1, d2]),
        ("ÉTÉ", vec![ete]),
        ("flow", vec![heap, ete]),
        ("Heap", vec![heap, ete]),
        // Each word anywhere, all of them somewhere.
        ("overflow baby", vec![heap]),
        ("  baby \t ptmalloc ", vec![heap]),
        ("baby déchiffrer", vec![]),
        ("coeur", vec![d1]),
        ("CŒUR", vec![d1]),
        ("漢字", vec![kanji]),
        // One or two characters: in the name and the tags, not in the
        // description of nearly everything.
        ("2", vec![d2]),
        ("in", vec![]),
        ("ap", vec![heap, ete]),
        ("漢", vec![kanji]),
        // Characters like the others.
        ("50%", vec![d2]),
        ("%%%", vec![]),
        ("_x_", vec![d2]),
        ("___", vec![]),
        ("\"q\"", vec![d2]),
        ("it's", vec![d2]),
        ("' OR 1=1", vec![]),
        // Nowhere it says it does not look.
        ("secret", vec![]),
        ("zzz", vec![]),
        // Not across the name and the description.
        ("heapan", vec![]),
        // A blank text searches nothing.
        ("   ", vec![d1, d2, heap, ete, kanji]),
    ] {
        let mut found: Vec<String> = names(&db, &w, json!({ "q": q }))
            .await
            .into_iter()
            .map(|name| name.replace("e\u{301}", "é").replace("E\u{301}", "É"))
            .collect();
        found.sort();
        let mut expected = expected;
        expected.sort();
        assert_eq!(found, expected, "{q:?}");
    }

    // One filter more, and pages like any other.
    let body = json!({ "q": "déchiffrer", "sort": "name", "order": "asc", "limit": 1 });
    let first = list(&db, ws, w.viewer, body.clone()).await.expect("found");
    assert_eq!(first.items[0].name, d1);
    assert_eq!(first.counts.map(|counts| counts.todo), Some(5));
    let mut next = body;
    next["cursor"] = json!(first.next_cursor);
    let second = list(&db, ws, w.viewer, next).await.expect("found");
    assert_eq!(second.items[0].name, d2);
    assert_eq!(second.next_cursor, None);
    assert!(
        names(&db, &w, json!({ "q": "heap", "categories": ["web"] }))
            .await
            .is_empty()
    );
}

/// The words go through the expression the column was made with. Compared on
/// the texts where two versions of it would part.
#[tokio::test]
async fn the_search_compares_what_the_column_holds() {
    let db = connect().await;
    let w = world(&db).await;
    let name = "ÀÉÎÕÜ Çñ Œuvre œ Æther æ ŞşĞğİıI ẞß ΑΣς Ёй ＡＢ ﬁ ②";
    let description = "e\u{301}\u{302} \u{212b} ệ Ḯ\nMiXeD 漢字 かが 한 \u{1f6a9} \\ % _";
    let id = insert(&db, w.workspace, name, |row| {
        row.description = Set(Some(description.to_owned()));
    })
    .await;
    let row = db
        .query_one(
            Query::select()
                .column(Alias::new("search_text"))
                .expr(normalised(Expr::val(format!("{name}\n{description}"))))
                .from(challenges::Entity)
                .and_where(Expr::col(challenges::Column::Id).eq(id)),
        )
        .await
        .expect("the query must succeed")
        .expect("the challenge is there");
    let of = |index: usize| -> String { row.try_get_by_index(index).expect("a text") };
    assert_eq!(of(0), of(1));
    assert_ne!(of(0), format!("{name}\n{description}"));
}

/// Replaces `strpos` in the database `db` is on, for the connections opened
/// after, and opens some: whatever a search runs into there does not depend on
/// how fast this machine is. Everything a statement is bound to goes with its
/// error there, as its owner may ask of PostgreSQL.
async fn with_strpos(db: &DatabaseConnection, body: &str) -> DatabaseConnection {
    let name: String = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT current_database()::text",
        ))
        .await
        .expect("the query must succeed")
        .expect("one row")
        .try_get_by_index(0)
        .expect("a name");
    db.execute_unprepared(&format!(
        "CREATE OR REPLACE FUNCTION public.strpos(text, text) RETURNS integer \
         LANGUAGE plpgsql AS $$ BEGIN {body}; RETURN 0; END $$; \
         ALTER DATABASE {name} SET search_path TO public, pg_catalog; \
         ALTER DATABASE {name} SET log_parameter_max_length_on_error TO '-1'"
    ))
    .await
    .expect("the function must be replaced");
    // One connection: what a search leaves on it, the next query finds.
    let mut options = ConnectOptions::new(with_database(&base_url(), &name));
    options.max_connections(1);
    Database::connect(options)
        .await
        .expect("the scratch database must be reachable")
}

/// A search is stopped after two seconds, and gives its connection back as it
/// was. A list without a search is not concerned.
#[tokio::test]
async fn a_search_that_takes_too_long_is_stopped() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("the migrations must apply");
        ensure_categories(&db).await;
        let w = world(&db).await;
        insert(&db, w.workspace, "one", |_| {}).await;
        let slow = with_strpos(&db, "PERFORM pg_sleep(20)").await;

        let started = Instant::now();
        let stopped = list(&slow, w.workspace, w.viewer, json!({ "q": "canary" })).await;
        assert!(
            matches!(stopped, Err(ChallengeError::SearchTimeout)),
            "{:?}",
            stopped.err()
        );
        let took = started.elapsed().as_secs_f32();
        assert!((1.9..10.0).contains(&took), "{took}");

        assert_eq!(names(&slow, &w, json!({})).await, ["one"]);

        let fast = with_strpos(&db, "NULL").await;
        assert!(names(&fast, &w, json!({ "q": "canary" })).await.is_empty());
        let left: String = fast
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SHOW statement_timeout",
            ))
            .await
            .expect("the query must succeed")
            .expect("one row")
            .try_get_by_index(0)
            .expect("a setting");
        assert_eq!(left, "0", "the bound is the search's alone");
    })
    .await;
}

/// What PostgreSQL says of a search that fails, to its log as to us, does not
/// hold the text, on a server that is asked to log it with every error. It also
/// says what the search was run with.
#[tokio::test]
async fn an_error_of_a_search_does_not_hold_the_text() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("the migrations must apply");
        ensure_categories(&db).await;
        let w = world(&db).await;
        insert(&db, w.workspace, "one", |_| {}).await;
        let failing = with_strpos(
            &db,
            "RAISE EXCEPTION 'refused here, jit %, workers %', current_setting('jit'), \
             current_setting('max_parallel_workers_per_gather')",
        )
        .await;

        let failed = list(&failing, w.workspace, w.viewer, json!({ "q": "canary" })).await;
        let said = format!("{:?}", failed.expect_err("the function refuses"));
        // Compiled or on several cores, a few of them would exhaust the
        // memory of the database.
        assert!(said.contains("refused here, jit off, workers 0"), "{said}");
        assert!(!said.contains("canary"), "{said}");

        // Any other query, on that server, shows what it was given.
        let other = failing
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT strpos($1, $1)",
                ["canary".into()],
            ))
            .await;
        let said = format!("{:?}", other.expect_err("the function refuses"));
        assert!(said.contains("canary"), "{said}");
    })
    .await;
}

/// A page of ten and a page of a hundred cost the same number of queries,
/// whatever hangs off their challenges, on the first page and on the next.
#[tokio::test]
async fn a_page_costs_a_fixed_number_of_queries() {
    in_scratch_database(|mut db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("the migrations must apply");
        ensure_categories(&db).await;
        let w = world(&db).await;
        let now = Utc::now();
        let mut all = Vec::new();
        for n in 0..101 {
            let challenge = insert(&db, w.workspace, &format!("c{n}"), |row| {
                row.created_by = Set(Some(w.member));
            })
            .await;
            for user in [w.member, w.captain, w.viewer] {
                assign(&db, challenge, user, now).await;
            }
            all.push(challenge);
        }
        for slug in ["one", "two"] {
            tag(&db, Some(w.workspace), slug, &all).await;
        }

        let queries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&queries);
        db.set_metric_callback(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let mut costs = Vec::new();
        for filter in [
            json!({}),
            json!({ "assignee": "none" }),
            json!({ "assignee": "me" }),
            json!({ "q": "c one" }),
        ] {
            for limit in [10, 100] {
                let mut body = filter.clone();
                body["limit"] = json!(limit);
                queries.store(0, Ordering::SeqCst);
                let page = list(&db, w.workspace, w.viewer, body.clone())
                    .await
                    .expect("readable");
                costs.push(queries.load(Ordering::SeqCst));
                if filter == json!({}) {
                    assert_eq!(page.items.len(), limit);
                    body["cursor"] = json!(page.next_cursor.expect("another page"));
                    queries.store(0, Ordering::SeqCst);
                    list(&db, w.workspace, w.viewer, body)
                        .await
                        .expect("readable");
                    costs.push(queries.load(Ordering::SeqCst));
                }
            }
        }
        // The access takes three, the page one, and what goes with it seven:
        // tags, assignments, two for who has access, notes, files, people. The
        // counts, by status and by category, are one more, on the first page.
        assert_eq!(costs[..4], [12, 11, 12, 11], "{costs:?}");
        assert_eq!(costs[4], costs[5], "{costs:?}");
        assert_eq!(costs[6], costs[7], "{costs:?}");
        assert_eq!(costs[8], costs[9], "{costs:?}");
        db.close().await.ok();
    })
    .await;
}

/// Every query of the heaviest list, planned in little memory. The planner puts
/// joins in order by trying them: one join for each tag asked for took 12 MiB
/// at ten, on every connection at once, of a database that had 256.
#[tokio::test]
async fn the_heaviest_list_is_planned_in_little_memory() {
    in_scratch_database(|mut db| async move {
        migration::Migrator::up(&db, None)
            .await
            .expect("the migrations must apply");
        ensure_categories(&db).await;
        let w = world(&db).await;
        let mut tags = Vec::new();
        let challenge = insert(&db, w.workspace, "one", |_| {}).await;
        for n in 0..10 {
            tags.push(tag(&db, Some(w.workspace), &format!("t{n}"), &[challenge]).await);
        }

        let plain = db.clone();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&sent);
        db.set_metric_callback(move |info| {
            seen.lock().unwrap().push(info.statement.clone());
        });
        for q in [json!(null), json!("one t1 t2 t3")] {
            let page = list(
                &db,
                w.workspace,
                w.viewer,
                json!({ "q": q, "tag_ids": tags, "assignee": "none",
                    "categories": vec!["pwn"; 50], "statuses": vec!["todo"; 10],
                    "difficulties": vec!["none"; 10], "sort": "difficulty" }),
            )
            .await
            .expect("readable");
            assert_eq!(page.items.len(), 1);
        }

        let sent = sent.lock().unwrap().clone();
        let mut planned = 0;
        for mut query in sent {
            if !query.sql.contains("challenges") {
                continue;
            }
            query.sql = format!("EXPLAIN (MEMORY, FORMAT JSON) {}", query.sql);
            let plan: serde_json::Value = plain
                .query_one_raw(query.clone())
                .await
                .expect("the query must be planned")
                .expect("one row")
                .try_get_by_index(0)
                .expect("a plan");
            let kib = plan[0]["Planning"]["Memory Used"].as_u64().expect("kB");
            assert!(kib < 1024, "{kib} KiB: {}", query.sql);
            planned += 1;
        }
        assert!(planned >= 4, "only {planned} queries were seen");
        plain.close().await.ok();
        db.close().await.ok();
    })
    .await;
}

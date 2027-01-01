// crates/api/src/content_matrix.rs
//
// Who may do what to the content of a workspace, for every route that touches
// it: each role, on a workspace that is live, archived, or past an event that
// locks it. What a stranger is told is `spec_walk`'s; what each route does is
// tested beside it.
//
// A route of the spec under one of `CONTENT` without a line in `actions` fails
// the first test here.

use axum::http::StatusCode;
use domain::dto::team::TeamRole;
use domain::entities::{
    challenge_assignments, challenge_attachments, challenge_note_tags, challenge_notes, challenges,
    tags, workspace_members, workspaces,
};
use domain::flag::{Flag, FlagInput};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::{Value, json};
use utoipa::OpenApi;
use uuid::Uuid;

use crate::openapi::ApiDoc;
use crate::test_support::{
    add_team_member, app, create_challenge, create_solo_workspace, create_team,
    create_team_workspace, create_user, db, flag_keys, request_as, set_window,
};

const WORKSPACE: &str = "/api/v1/workspaces/{slug}";
const CONTENT: [&str; 4] = [
    "/api/v1/workspaces/{slug}/challenges",
    "/api/v1/workspaces/{slug}/flag-reveals",
    "/api/v1/workspaces/{slug}/storage",
    "/api/v1/workspaces/{slug}/tags",
];

/// Routes with a body of their own kind, whose tests are in
/// `routes::attachments`.
const TESTED_ELSEWHERE: [(&str, &str); 2] = [
    ("post", "/challenges/{challenge_slug}/attachments"),
    ("get", "/challenges/{challenge_slug}/attachments/{id}"),
];

/// Someone of the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Caller {
    Viewer,
    /// Created the challenge and all that hangs off it, then was made a viewer.
    DemotedAuthor,
    Member,
    /// A guest of the workspace, outside the team, as a member.
    Guest,
    /// A member who created the challenge and all that hangs off it.
    Author,
    Admin,
    Captain,
    /// Of a solo workspace.
    Owner,
}

impl Caller {
    const TEAM: [Self; 7] = [
        Self::Viewer,
        Self::DemotedAuthor,
        Self::Member,
        Self::Guest,
        Self::Author,
        Self::Admin,
        Self::Captain,
    ];

    fn role(self) -> TeamRole {
        match self {
            Self::Viewer | Self::DemotedAuthor => TeamRole::Viewer,
            Self::Member | Self::Guest | Self::Author => TeamRole::Member,
            Self::Admin => TeamRole::Admin,
            Self::Captain | Self::Owner => TeamRole::Captain,
        }
    }

    fn is_admin(self) -> bool {
        matches!(self, Self::Admin | Self::Captain | Self::Owner)
    }
}

/// Who a route lets through on a live workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Viewers,
    Members,
    /// Whoever made the thing, while they may still write, and the Admins.
    AuthorOrAdmin,
    /// Whoever wrote the note, and nobody else.
    Author,
    Admins,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Live,
    Archived,
    /// The event is over, and the workspace locks its challenges then.
    Ended,
}

struct Action {
    method: &'static str,
    /// As the spec has it, after `WORKSPACE`.
    path: &'static str,
    who: Who,
    /// Whether the end of an event that locks refuses it.
    locks: bool,
    /// Whether it only reads, and so works on an archived workspace.
    reads: bool,
    /// Whether it acts on a solved challenge, which has a flag.
    solved: bool,
    ok: StatusCode,
    body: Option<fn(&Subject) -> Value>,
    /// A body the service refuses with 422, when there is one: it must not be
    /// what an archived workspace answers.
    bad: Option<Value>,
}

impl Action {
    fn new(method: &'static str, path: &'static str, who: Who, ok: StatusCode) -> Self {
        Self {
            method,
            path,
            who,
            locks: false,
            reads: method == "get",
            solved: false,
            ok,
            body: None,
            bad: None,
        }
    }

    fn locks(self) -> Self {
        Self {
            locks: true,
            ..self
        }
    }

    fn with(self, body: fn(&Subject) -> Value, bad: Value) -> Self {
        Self {
            body: Some(body),
            bad: Some(bad),
            ..self
        }
    }

    /// Whether `caller` has the role the handler's signature asks for.
    fn signature_admits(&self, caller: Caller) -> bool {
        let least = match self.who {
            Who::Viewers => TeamRole::Viewer,
            Who::Members | Who::AuthorOrAdmin | Who::Author => TeamRole::Member,
            Who::Admins => TeamRole::Admin,
        };
        caller.role().level() >= least.level()
    }

    /// The answer to `caller`: the code, and the error when there is one.
    fn expected(&self, caller: Caller, state: State) -> (StatusCode, Option<&'static str>) {
        let forbidden = (StatusCode::FORBIDDEN, Some("insufficient_role"));
        // The role in the signature comes before the state of the workspace,
        // and what the service says of the thing itself comes after.
        if !self.signature_admits(caller) {
            return forbidden;
        }
        if state == State::Archived && !self.reads {
            return (StatusCode::CONFLICT, Some("workspace_archived"));
        }
        if state == State::Ended && self.locks {
            return (StatusCode::CONFLICT, Some("challenge_locked"));
        }
        let author = matches!(caller, Caller::Author | Caller::Owner);
        let admitted = match self.who {
            Who::AuthorOrAdmin => author || caller.is_admin(),
            Who::Author => author,
            _ => true,
        };
        if !admitted {
            // No role would do.
            let code = if self.who == Who::Author {
                "not_note_author"
            } else {
                "insufficient_role"
            };
            return (StatusCode::FORBIDDEN, Some(code));
        }
        (self.ok, None)
    }
}

fn actions() -> Vec<Action> {
    use StatusCode as S;
    use Who::{Admins, Author, AuthorOrAdmin, Members, Viewers};
    let new_challenge = |_: &Subject| json!({ "name": "Baby heap", "category": "pwn" });
    let new_tag = |_: &Subject| json!({ "name": short("new") });

    vec![
        Action::new("post", "/challenges", Members, S::CREATED)
            .locks()
            .with(new_challenge, json!({ "name": "", "category": "pwn" })),
        Action {
            reads: true,
            ..Action::new("post", "/challenges/search", Viewers, S::OK)
        }
        .with(|_| json!({ "sort": "name" }), json!({ "limit": 101 })),
        Action::new("get", "/challenges/{challenge_slug}", Viewers, S::OK),
        Action::new(
            "get",
            "/challenges/{challenge_slug}/activity",
            Viewers,
            S::OK,
        ),
        Action::new("patch", "/challenges/{challenge_slug}", Members, S::OK)
            .locks()
            .with(|_| json!({ "points": 5 }), json!({ "points": -1 })),
        Action::new(
            "delete",
            "/challenges/{challenge_slug}",
            AuthorOrAdmin,
            S::NO_CONTENT,
        )
        .locks(),
        Action {
            body: Some(|_| json!({ "status": "blocked" })),
            ..Action::new(
                "patch",
                "/challenges/{challenge_slug}/status",
                Members,
                S::OK,
            )
        },
        Action::new(
            "post",
            "/challenges/{challenge_slug}/assignees/{user_id}",
            Members,
            S::OK,
        ),
        Action::new(
            "delete",
            "/challenges/{challenge_slug}/assignees/{user_id}",
            Members,
            S::OK,
        ),
        Action::new("patch", "/challenges/{challenge_slug}/tags", Members, S::OK).with(
            |subject| json!({ "tag_ids": [subject.tag] }),
            json!({ "tag_ids": [Uuid::nil()] }),
        ),
        Action::new("post", "/challenges/{challenge_slug}/solve", Members, S::OK)
            .with(|_| json!({ "flag": "CTF{x}" }), json!({ "flag": "\u{0}" })),
        Action {
            solved: true,
            ..Action::new(
                "delete",
                "/challenges/{challenge_slug}/solve",
                AuthorOrAdmin,
                S::OK,
            )
        },
        Action {
            solved: true,
            ..Action::new(
                "patch",
                "/challenges/{challenge_slug}/flag",
                AuthorOrAdmin,
                S::OK,
            )
        }
        .with(|_| json!({ "flag": null }), json!({ "flag": "\u{0}" })),
        Action {
            solved: true,
            reads: true,
            ..Action::new(
                "post",
                "/challenges/{challenge_slug}/flag/reveal",
                Members,
                S::OK,
            )
        },
        Action::new("get", "/flag-reveals", Admins, S::OK),
        Action::new("get", "/challenges/{challenge_slug}/notes", Viewers, S::OK),
        Action::new(
            "post",
            "/challenges/{challenge_slug}/notes",
            Members,
            S::CREATED,
        )
        .with(|_| json!({ "title": "x" }), json!({ "title": "" })),
        Action::new(
            "get",
            "/challenges/{challenge_slug}/notes/{id}",
            Viewers,
            S::OK,
        ),
        Action::new(
            "patch",
            "/challenges/{challenge_slug}/notes/{id}",
            Author,
            S::OK,
        )
        .with(
            |_| json!({ "revision": 1, "title": "x" }),
            json!({ "revision": 1, "title": "" }),
        ),
        Action::new(
            "delete",
            "/challenges/{challenge_slug}/notes/{id}",
            AuthorOrAdmin,
            S::NO_CONTENT,
        ),
        Action::new(
            "patch",
            "/challenges/{challenge_slug}/notes/{id}/tags",
            Author,
            S::OK,
        )
        .with(
            |subject| json!({ "tag_ids": [subject.tag] }),
            json!({ "tag_ids": [Uuid::nil()] }),
        ),
        Action::new(
            "get",
            "/challenges/{challenge_slug}/attachments",
            Viewers,
            S::OK,
        ),
        Action::new(
            "delete",
            "/challenges/{challenge_slug}/attachments/{id}",
            AuthorOrAdmin,
            S::NO_CONTENT,
        ),
        Action::new("get", "/storage", Viewers, S::OK),
        Action::new("get", "/tags", Viewers, S::OK),
        Action::new("post", "/tags", Members, S::CREATED).with(new_tag, json!({ "name": "" })),
        Action::new("patch", "/tags/{id}", Admins, S::OK).with(new_tag, json!({ "name": "" })),
        Action::new("delete", "/tags/{id}", Admins, S::NO_CONTENT),
    ]
}

/// A tag name no other test has, within its 32 characters.
fn short(prefix: &str) -> String {
    format!("{prefix}-{}", &Uuid::now_v7().simple().to_string()[12..])
}

struct World {
    workspace: workspaces::Model,
    state: State,
    callers: Vec<(Caller, Uuid)>,
}

impl World {
    /// The user `caller` is.
    fn user(&self, caller: Caller) -> Uuid {
        self.callers
            .iter()
            .find(|(who, _)| *who == caller)
            .map(|(_, user)| *user)
            .expect("one of this world")
    }

    /// Who made what `caller` acts on.
    fn author(&self, caller: Caller) -> Uuid {
        let author = match caller {
            // Nothing of theirs in a solo workspace: they act as an Admin.
            Caller::Owner => return self.user(Caller::Owner),
            Caller::DemotedAuthor => Caller::DemotedAuthor,
            _ => Caller::Author,
        };
        self.user(author)
    }
}

async fn put_in(
    db: &DatabaseConnection,
    workspace: workspaces::Model,
    state: State,
) -> workspaces::Model {
    let mut workspace: workspaces::ActiveModel = workspace.into();
    match state {
        State::Live => {}
        State::Archived => workspace.archived = Set(true),
        State::Ended => {
            let now = chrono::Utc::now();
            workspace.starts_at = Set(Some((now - chrono::Duration::days(2)).into()));
            workspace.ends_at = Set(Some((now - chrono::Duration::days(1)).into()));
            workspace.lock_after_end = Set(true);
        }
    }
    workspace.updated_at = Set(chrono::Utc::now().into());
    workspace
        .update(db)
        .await
        .expect("the state must be written")
}

async fn team_world(db: &DatabaseConnection, state: State) -> World {
    let captain = create_user(db).await;
    let team = create_team(db, captain).await;
    let workspace = create_team_workspace(db, team, "Matrix").await;
    let mut callers = Vec::new();
    for caller in Caller::TEAM {
        if caller == Caller::Captain {
            callers.push((caller, captain));
            continue;
        }
        let user = create_user(db).await;
        if caller == Caller::Guest {
            workspace_members::ActiveModel {
                workspace_id: Set(workspace.id),
                user_id: Set(user),
                role: Set(Some("member".to_owned())),
                is_guest: Set(true),
                ..Default::default()
            }
            .insert(db)
            .await
            .expect("the guest must insert");
        } else {
            add_team_member(db, team, user, caller.role()).await;
        }
        callers.push((caller, user));
    }
    World {
        workspace: put_in(db, workspace, state).await,
        state,
        callers,
    }
}

async fn solo_world(db: &DatabaseConnection, state: State) -> World {
    let owner = create_user(db).await;
    let workspace = create_solo_workspace(db, owner, "Matrix").await;
    World {
        workspace: put_in(db, workspace, state).await,
        state,
        callers: vec![(Caller::Owner, owner)],
    }
}

/// What one request acts on, made for it alone and in the database directly:
/// the services would refuse on an archived workspace.
struct Subject {
    challenge: challenges::Model,
    tag: Uuid,
    note: Uuid,
    file: Uuid,
    assignee: Uuid,
}

async fn subject(db: &DatabaseConnection, world: &World, author: Uuid, solved: bool) -> Subject {
    let challenge = create_challenge(db, world.workspace.id).await;
    let flag = Flag::parse(&FlagInput::new("CTF{x}".to_owned()))
        .expect("accepted")
        .expect("not blank");
    let sealed = flag_keys()
        .seal(&world.workspace, &challenge, &flag)
        .expect("the flag must seal");
    let mut challenge: challenges::ActiveModel = challenge.into();
    challenge.created_by = Set(Some(author));
    if solved {
        challenge.status = Set("solved".to_owned());
        challenge.solved_by = Set(Some(author));
        challenge.solved_at = Set(Some(chrono::Utc::now().into()));
        challenge.flag_encrypted = Set(Some(sealed));
    }
    let challenge = challenge
        .update(db)
        .await
        .expect("the author must be written");
    let tag = tags::ActiveModel {
        workspace_id: Set(Some(world.workspace.id)),
        slug: Set(short("tag")),
        is_system: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the tag must insert")
    .id;
    let note = challenge_notes::ActiveModel {
        challenge_id: Set(challenge.id),
        author_id: Set(Some(author)),
        kind: Set("other".to_owned()),
        title: Set("Fixture".to_owned()),
        body: Set(String::new()),
        revision: Set(1),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the note must insert");
    let file = challenge_attachments::ActiveModel {
        workspace_id: Set(world.workspace.id),
        challenge_id: Set(challenge.id),
        uploader_id: Set(Some(author)),
        filename: Set("fixture.bin".to_owned()),
        content_type: Set("application/octet-stream".to_owned()),
        size_bytes: Set(1),
        sha256: Set(vec![0; 32]),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the file must insert");
    let assignee = world
        .callers
        .iter()
        .find(|(caller, _)| caller.role().level() >= TeamRole::Member.level())
        .map(|(_, user)| *user)
        .expect("someone who can work on it");
    Subject {
        note: note.id,
        file: file.id,
        challenge,
        tag,
        assignee,
    }
}

impl Subject {
    fn uri(&self, world: &World, action: &Action) -> String {
        let id = match action.path {
            path if path.starts_with("/tags/") => self.tag.to_string(),
            path if path.contains("/notes/") => self.note.to_string(),
            path if path.contains("/attachments/") => self.file.to_string(),
            _ => String::new(),
        };
        let uri = format!("{WORKSPACE}{}", action.path)
            .replace("{slug}", &world.workspace.slug)
            .replace("{challenge_slug}", &self.challenge.slug)
            .replace("{user_id}", &self.assignee.to_string())
            .replace("{id}", &id);
        assert!(!uri.contains('{') && !uri.ends_with('/'), "{uri}");
        uri
    }

    /// All that a refusal must leave as it was.
    async fn stored(&self, db: &DatabaseConnection, world: &World) -> String {
        let challenge = challenges::Entity::find_by_id(self.challenge.id);
        let tags = tags::Entity::find()
            .filter(tags::Column::WorkspaceId.eq(world.workspace.id))
            .order_by_asc(tags::Column::Id);
        let assignments = challenge_assignments::Entity::find()
            .filter(challenge_assignments::Column::ChallengeId.eq(self.challenge.id));
        let notes = challenge_notes::Entity::find()
            .filter(challenge_notes::Column::ChallengeId.eq(self.challenge.id))
            .order_by_asc(challenge_notes::Column::Id);
        let files = challenge_attachments::Entity::find()
            .filter(challenge_attachments::Column::ChallengeId.eq(self.challenge.id));
        let links = challenge_note_tags::Entity::find()
            .filter(challenge_note_tags::Column::NoteId.eq(self.note));
        let count = challenges::Entity::find()
            .filter(challenges::Column::WorkspaceId.eq(world.workspace.id));
        format!(
            "{:?} {:?} {:?} {:?} {:?} {:?} {}",
            challenge.one(db).await.expect("the challenge must load"),
            tags.all(db).await.expect("the tags must load"),
            assignments.all(db).await.expect("the assignees must load"),
            notes.all(db).await.expect("the notes must load"),
            links.all(db).await.expect("the tags must load"),
            files.all(db).await.expect("the files must load"),
            count.all(db).await.expect("the challenges must load").len(),
        )
    }
}

async fn holds(world: World) {
    let db = db().await;
    let app = app(&db).await;
    for action in actions() {
        for (caller, user) in world.callers.clone() {
            let name = format!(
                "{} {} by {caller:?}, {:?}",
                action.method, action.path, world.state
            );
            let subject = subject(&db, &world, world.author(caller), action.solved).await;
            let uri = subject.uri(&world, &action);
            let method = action.method.to_uppercase();
            let (status, error) = action.expected(caller, world.state);
            let before = subject.stored(&db, &world).await;
            // Whoever the signature refuses is refused before their writes are
            // counted: with none left, they still get a 403. The services
            // would refuse them too, but after the count.
            let left = if action.signature_admits(caller) {
                "0"
            } else {
                "9999"
            };
            let window = format!("ratelimit:workspace:write:burst:user:{user}");
            set_window(&window, left).await;

            if let Some(bad) = &action.bad {
                let (got, answer) =
                    request_as(&app, &method, &uri, Some(user), Some(bad.clone())).await;
                // What is sent is looked at after the role and the archive, and
                // before the challenge: its author, and the end of its event
                // unless there is no challenge yet.
                let read = action.signature_admits(caller)
                    && error != Some("workspace_archived")
                    && !(error == Some("challenge_locked") && action.path == "/challenges");
                if read {
                    assert_eq!(got, StatusCode::UNPROCESSABLE_ENTITY, "{name}: {answer}");
                } else {
                    assert_eq!(
                        (got, answer),
                        (status, json!({ "error": error })),
                        "{name}, with a body to refuse"
                    );
                }
                assert_eq!(subject.stored(&db, &world).await, before, "{name}");
            }

            let body = action.body.map(|body| body(&subject));
            let (got, answer) = request_as(&app, &method, &uri, Some(user), body).await;
            assert_eq!(got, status, "{name}: {answer}");
            if let Some(error) = error {
                assert_eq!(answer, json!({ "error": error }), "{name}");
                assert_eq!(subject.stored(&db, &world).await, before, "{name}");
            }
        }
    }
}

#[tokio::test]
async fn every_role_on_a_live_workspace() {
    let db = db().await;
    holds(team_world(&db, State::Live).await).await;
    holds(solo_world(&db, State::Live).await).await;
}

#[tokio::test]
async fn every_role_on_an_archived_workspace() {
    let db = db().await;
    holds(team_world(&db, State::Archived).await).await;
    holds(solo_world(&db, State::Archived).await).await;
}

#[tokio::test]
async fn every_role_once_the_event_has_ended() {
    let db = db().await;
    holds(team_world(&db, State::Ended).await).await;
}

#[test]
fn every_route_on_content_is_in_the_matrix() {
    let spec = serde_json::to_value(ApiDoc::openapi()).expect("the spec must serialize");
    let mut known: Vec<(&str, String)> = actions()
        .iter()
        .map(|action| (action.method, format!("{WORKSPACE}{}", action.path)))
        .collect();
    known.extend(TESTED_ELSEWHERE.map(|(method, path)| (method, format!("{WORKSPACE}{path}"))));

    let mut found = 0;
    for (path, item) in spec["paths"].as_object().expect("the spec must have paths") {
        if !CONTENT.iter().any(|content| path.starts_with(content)) {
            continue;
        }
        for method in item.as_object().expect("a path item is an object").keys() {
            assert!(
                known
                    .iter()
                    .any(|(verb, route)| verb == method && route == path),
                "{method} {path}: say in `actions` who may use it"
            );
            found += 1;
        }
    }
    assert_eq!(found, known.len(), "a route here is not in the spec");
}

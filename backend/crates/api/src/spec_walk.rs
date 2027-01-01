// crates/api/src/spec_walk.rs
//
// What every route owes whoever may not use it, checked on each route the
// OpenAPI spec names. A route added later is held to it without a test of its
// own; one these tests do not know how to call makes them fail, it is never
// skipped.

use std::collections::BTreeMap;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use domain::dto::team::TeamRole;
use domain::entities::{teams, users};
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use serde_json::{Value, json};
use services::workspace_service;
use tower::ServiceExt;
use utoipa::OpenApi;
use uuid::Uuid;

use crate::openapi::ApiDoc;
use crate::test_support::{
    add_team_member, app, cookie_for, create_challenge, create_team, create_team_workspace,
    create_user, db, set_window, suspend,
};

const WORKSPACES: &str = "/api/v1/workspaces";

/// The routes under `WORKSPACES` that name no workspace: a stranger to one has
/// nothing to be refused there. Any other must have a `{slug}`.
const ABOUT_NO_WORKSPACE: [&str; 6] = [
    "/api/v1/workspaces",
    "/api/v1/workspaces/join",
    "/api/v1/workspaces/invitations/pending",
    "/api/v1/workspaces/invitations/preview",
    "/api/v1/workspaces/invitations/{id}/accept",
    "/api/v1/workspaces/invitations/{id}/reject",
];

struct Route {
    method: Method,
    path: String,
    /// One the route accepts, so that whatever refuses is not the body.
    body: Option<Value>,
    /// The parameters that are ids.
    ids: Vec<String>,
    /// The codes the spec says it answers.
    codes: Vec<String>,
}

impl Route {
    fn name(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    /// The path with a value for each parameter. One without a value here
    /// fails the test.
    fn uri(&self, slug: &str, challenge: &str, id: &str) -> String {
        let uri = self
            .path
            .replace("{slug}", slug)
            .replace("{challenge_slug}", challenge)
            .replace("{id}", id)
            .replace("{user_id}", id);
        assert!(
            !uri.contains('{'),
            "{}: give its other parameter a value",
            self.name()
        );
        uri
    }
}

/// A body `schema` accepts. One without an example here fails the test.
fn accepted(route: &str, schema: &str) -> Value {
    let id = Uuid::now_v7();
    match schema {
        "TeamPatch" | "UpdateWorkspaceInput" => json!({}),
        "CreateInvitationRequest" => json!({ "default_role": "member" }),
        "ChangeMemberRoleRequest" => json!({ "role": "member" }),
        "TransferCaptaincyRequest" => json!({ "user_id": id }),
        "CreateWorkspaceInvitationRequest" => json!({ "role": "viewer", "username": "nobody" }),
        "SetMemberRoleRequest" => json!({ "role": "viewer" }),
        "InvitationTokenRequest" | "JoinTeamRequest" => json!({ "token": "unknown" }),
        "CreateTeamRequest" => json!({ "name": "Walk", "color": "ember" }),
        "CreateWorkspaceInput" => {
            json!({ "name": "Walk", "color": "ember", "type": "event", "mode": "solo" })
        }
        "CreateChallengeInput" => json!({ "name": "Walk", "category": "pwn" }),
        "UpdateChallengeInput" | "ChallengeSearchInput" => json!({}),
        "SetStatusInput" => json!({ "status": "in_progress" }),
        "SolveInput" => json!({}),
        "SetFlagInput" => json!({ "flag": null }),
        "CreateNoteInput" => json!({ "title": "Walk" }),
        "UpdateNoteInput" => json!({ "revision": 1 }),
        "SetTagsInput" => json!({ "tag_ids": [] }),
        "TagInput" => json!({ "name": format!("walk-{}", &id.simple().to_string()[20..]) }),
        other => panic!("{route}: add a valid {other} here"),
    }
}

/// Every route of the spec whose path is `wanted`.
fn routes(wanted: impl Fn(&str) -> bool) -> Vec<Route> {
    let spec = serde_json::to_value(ApiDoc::openapi()).expect("the spec must serialize");
    let mut routes = Vec::new();
    for (path, item) in spec["paths"].as_object().expect("the spec must have paths") {
        if !wanted(path) {
            continue;
        }
        for (method, operation) in item.as_object().expect("a path item is an object") {
            let name = format!("{method} {path}");
            let content = operation["requestBody"]["content"].as_object();
            let body = match content.map(|content| content.keys().next().expect("a type")) {
                None => None,
                Some(kind) if kind == "application/json" => {
                    let schema = operation["requestBody"]["content"][kind]["schema"]["$ref"]
                        .as_str()
                        .unwrap_or_else(|| panic!("{name}: its body has no named schema"));
                    let schema = schema.rsplit('/').next().unwrap_or_default();
                    Some(accepted(&name, schema))
                }
                // A file: any bytes will do, none here.
                Some(kind) if kind == "application/octet-stream" => None,
                Some(kind) => panic!("{name}: send it some {kind}"),
            };
            let ids = path
                .split('/')
                .filter_map(|part| part.strip_prefix('{')?.strip_suffix('}'))
                .filter(|name| *name == "id" || name.ends_with("_id"))
                .map(str::to_owned)
                .collect();
            routes.push(Route {
                method: method.to_uppercase().parse().expect("a method"),
                path: path.clone(),
                body,
                ids,
                codes: operation["responses"]
                    .as_object()
                    .map(|codes| codes.keys().cloned().collect())
                    .unwrap_or_default(),
            });
        }
    }
    routes
}

/// All a client sees of an answer, but the id each request has of its own.
#[derive(Debug, PartialEq, Eq)]
struct Answer {
    status: StatusCode,
    headers: BTreeMap<String, String>,
    body: String,
}

impl Answer {
    fn is(&self, status: StatusCode, code: &str) -> bool {
        self.status == status
            && serde_json::from_str::<Value>(&self.body).ok() == Some(json!({ "error": code }))
    }
}

async fn ask(
    app: &axum::Router,
    method: &Method,
    uri: &str,
    caller: Option<Uuid>,
    body: Option<String>,
) -> Answer {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(caller) = caller {
        request = request.header(header::COOKIE, cookie_for(caller));
    }
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let request = request
        .body(body.map_or_else(Body::empty, Body::from))
        .expect("the request must build");
    let response = app.clone().oneshot(request).await.expect("infallible");
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .filter(|(name, _)| *name != "x-request-id")
        .map(|(name, value)| (name.to_string(), format!("{value:?}")))
        .collect();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the body must be readable");
    Answer {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

/// A slug holding U+0000, which PostgreSQL refuses, names nothing: every
/// route that takes a slug answers as for one nobody uses.
#[tokio::test]
async fn a_slug_with_a_nul_names_nothing_on_any_route() {
    let db = db().await;
    let app = app(&db).await;
    let user = create_user(&db).await;
    let mut tried = 0;

    for route in routes(|path| path.contains("{slug}")) {
        let uri = route.uri("a%00b", "chall", &Uuid::now_v7().to_string());
        let body = route.body.as_ref().map(Value::to_string);
        let answer = ask(&app, &route.method, &uri, Some(user), body).await;
        assert_eq!(
            answer.status,
            StatusCode::NOT_FOUND,
            "{}: {answer:?}",
            route.name()
        );
        tried += 1;
    }
    assert!(tried >= 28, "only {tried} routes take a slug");
}

/// An id that does not parse gets the answer of one nobody uses, from whoever
/// has every right on the team or the workspace, and never axum's own 400.
#[tokio::test]
async fn an_id_that_does_not_parse_is_an_unknown_one_on_any_route() {
    let db = db().await;
    let app = app(&db).await;
    let w = world(&db).await;
    let mut tried = 0;

    for prefix in ["/api/v1/teams", WORKSPACES] {
        for route in routes(|path| path.starts_with(prefix)) {
            if route.ids.is_empty() {
                continue;
            }
            let slug = if prefix == WORKSPACES {
                &w.workspace
            } else {
                &w.team
            };
            let body = || route.body.as_ref().map(Value::to_string);
            let unknown = route.uri(slug, &w.challenge, &Uuid::now_v7().to_string());
            let unknown = ask(&app, &route.method, &unknown, Some(w.captain), body()).await;
            for id in ["not-a-uuid", "1", "%20", "%00"] {
                let uri = route.uri(slug, &w.challenge, id);
                let answer = ask(&app, &route.method, &uri, Some(w.captain), body()).await;
                assert_eq!(answer, unknown, "{} with {id}", route.name());
            }
            // Without a session, that alone is said.
            let uri = route.uri(slug, &w.challenge, "not-a-uuid");
            let answer = ask(&app, &route.method, &uri, None, body()).await;
            assert!(
                answer.is(StatusCode::UNAUTHORIZED, "unauthorized"),
                "{}: {answer:?}",
                route.name()
            );
            tried += 1;
        }
    }
    assert!(tried >= 13, "only {tried} routes take an id");
}

struct World {
    /// Slugs.
    team: String,
    workspace: String,
    challenge: String,
    captain: Uuid,
    excluded: Uuid,
    stranger: Uuid,
    suspended: Uuid,
    leaving: Uuid,
}

/// A team workspace with a challenge, and everyone who must be refused there.
async fn world(db: &DatabaseConnection) -> World {
    let captain = create_user(db).await;
    let team = create_team(db, captain).await;
    let workspace = create_team_workspace(db, team, "Walk").await;
    let [excluded, suspended, leaving] = [
        create_user(db).await,
        create_user(db).await,
        create_user(db).await,
    ];
    for member in [excluded, suspended, leaving] {
        add_team_member(db, team, member, TeamRole::Admin).await;
    }
    workspace_service::exclude_member(db, workspace.id, excluded)
        .await
        .expect("the exclusion must be written");
    suspend(db, suspended, true).await;
    users::ActiveModel {
        id: Set(leaving),
        purge_scheduled_at: Set(Some(chrono::Utc::now().into())),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the account must be written");
    let challenge = create_challenge(db, workspace.id).await;
    let team = teams::Entity::find_by_id(team)
        .one(db)
        .await
        .expect("the team must load")
        .expect("it was created")
        .slug;

    World {
        team,
        workspace: workspace.slug,
        challenge: challenge.slug,
        captain,
        excluded,
        stranger: create_user(db).await,
        suspended,
        leaving,
    }
}

/// Without a session, or from an account that may no longer act: 401. From a
/// stranger or an excluded member: the answer of a workspace that does not
/// exist, headers and body included, whatever the request holds.
#[tokio::test]
async fn no_route_of_a_workspace_answers_who_has_no_access() {
    let db = db().await;
    let app = app(&db).await;
    let w = world(&db).await;
    let id = Uuid::now_v7().to_string();
    let mut elsewhere = ABOUT_NO_WORKSPACE.to_vec();
    let mut tried = 0;

    for route in routes(|path| path.starts_with(WORKSPACES)) {
        let name = route.name();
        let here = route.uri(&w.workspace, &w.challenge, &id);
        let body = || route.body.as_ref().map(Value::to_string);

        let anonymous = ask(&app, &route.method, &here, None, body()).await;
        assert!(
            anonymous.is(StatusCode::UNAUTHORIZED, "unauthorized"),
            "{name}: {anonymous:?}"
        );
        for blocked in [w.suspended, w.leaving] {
            let answer = ask(&app, &route.method, &here, Some(blocked), body()).await;
            assert!(
                answer.is(StatusCode::UNAUTHORIZED, "invalid_credentials"),
                "{name}: {answer:?}"
            );
        }

        if !route.path.starts_with("/api/v1/workspaces/{slug}") {
            assert!(
                ABOUT_NO_WORKSPACE.contains(&route.path.as_str()),
                "{name}: under {WORKSPACES} without a workspace; say so in ABOUT_NO_WORKSPACE, \
                 or give it one"
            );
            elsewhere.retain(|path| *path != route.path);
            continue;
        }

        let nowhere = route.uri("no-such-workspace", &w.challenge, &id);
        for caller in [w.stranger, w.excluded] {
            // A body the route would refuse says nothing more.
            for body in [body(), Some("{".to_owned())] {
                let missing = ask(&app, &route.method, &nowhere, Some(caller), body.clone()).await;
                assert!(
                    missing.is(StatusCode::NOT_FOUND, "workspace_not_found"),
                    "{name}: {missing:?}"
                );
                let answer = ask(&app, &route.method, &here, Some(caller), body).await;
                assert_eq!(answer, missing, "{name}");
            }
        }
        tried += 1;
    }
    assert!(tried >= 20, "only {tried} routes name a workspace");
    assert!(elsewhere.is_empty(), "gone from the spec: {elsewhere:?}");
}

/// The tests above see what the spec names, and a handler left out of
/// `openapi.rs` is left out of the spec in silence: every handler given to a
/// router must be there.
#[test]
fn every_routed_handler_is_in_the_spec() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let spec = std::fs::read_to_string(src.join("openapi.rs")).expect("readable");
    let mut found = 0;

    for file in std::fs::read_dir(src.join("routes")).expect("readable") {
        let file = file.expect("readable").path();
        let module = file.file_stem().and_then(|n| n.to_str()).expect("a name");
        let source = std::fs::read_to_string(&file).expect("readable");
        let source = source.split("#[cfg(test)]").next().unwrap_or_default();

        for call in source.split(".route(").skip(1) {
            let call = balanced(call);
            let handlers: Vec<&str> = ["get(", "post(", "patch(", "delete(", "put("]
                .iter()
                .flat_map(|method| call.split(method).skip(1))
                .map(|rest| rest.split([')', ',']).next().unwrap_or_default().trim())
                .collect();
            assert!(!handlers.is_empty(), "{module}: no handler in {call}");
            for handler in handlers {
                assert!(
                    spec.contains(&format!("crate::routes::{module}::{handler},")),
                    "{module}::{handler} is not in the paths of openapi.rs"
                );
                found += 1;
            }
        }
    }
    assert!(found >= 60, "only {found} handlers were found");
}

/// What comes before the parenthesis that closes a call.
fn balanced(call: &str) -> &str {
    let mut depth = 1;
    for (at, c) in call.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return &call[..at];
        }
    }
    panic!("a call that does not close: {call}");
}

/// The POST that only read: they do not count as writes, and have a limit of
/// their own where they cost more than a list.
const READS_BY_POST: [&str; 2] = [
    "/api/v1/workspaces/{slug}/challenges/search",
    "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/flag/reveal",
];

/// Every write under a workspace counts against its author, on every route
/// there is, and no read does.
#[tokio::test]
async fn every_write_under_a_workspace_is_counted() {
    let db = db().await;
    let app = app(&db).await;
    let w = world(&db).await;
    let id = Uuid::now_v7().to_string();
    let burst = format!("ratelimit:workspace:write:burst:user:{}", w.captain);
    let hourly = format!("ratelimit:workspace:write:hourly:user:{}", w.captain);
    let mut exempt = READS_BY_POST.to_vec();
    let mut counted = 0;

    for route in routes(|path| path.starts_with("/api/v1/workspaces/{slug}")) {
        let name = route.name();
        let uri = route.uri(&w.workspace, &w.challenge, &id);
        let reads = route.method == Method::GET || READS_BY_POST.contains(&route.path.as_str());
        exempt.retain(|path| *path != route.path);
        for (key, full, other) in [(&burst, "120", &hourly), (&hourly, "2000", &burst)] {
            set_window(key, full).await;
            set_window(other, "0").await;
            let body = route.body.as_ref().map(Value::to_string);
            let answer = ask(&app, &route.method, &uri, Some(w.captain), body).await;
            if reads {
                assert_ne!(
                    answer.status,
                    StatusCode::TOO_MANY_REQUESTS,
                    "{name} is a read"
                );
            } else {
                assert!(
                    answer.status == StatusCode::TOO_MANY_REQUESTS
                        && answer.body.contains("\"rate_limited\""),
                    "{name}, with {key} full: {answer:?}"
                );
                assert!(
                    route.codes.iter().any(|code| code == "429"),
                    "{name}: say so"
                );
                counted += 1;
            }
        }
    }
    assert!(counted >= 40, "only {counted} writes were tried");
    assert!(exempt.is_empty(), "gone from the spec: {exempt:?}");
}

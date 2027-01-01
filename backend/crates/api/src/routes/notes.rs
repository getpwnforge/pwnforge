// backend/crates/api/src/routes/notes.rs
//
// A note may be large: what that takes of the memory is in `large_text`. No
// `validate()` here: see `routes/challenges.rs`.

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::StatusCode,
    response::Response,
    routing::{get, patch, post},
};

use crate::large_text::{self, NOTE_BODY_BYTES, announced};
use crate::middleware::workspace::{WorkspaceMember, role};
use crate::middleware::{json::JsonBody, path::PathId, query::QueryParams};
use crate::routes::enforce_limit;
use crate::{error::AppError, state::AppState};
use domain::dto::error_responses::{SimpleErrorResponse, UnprocessableErrorResponse};
use domain::dto::note::{CreateNoteInput, NotePage, NoteResponse, UpdateNoteInput};
use domain::dto::page::CursorQuery;
use domain::dto::tag::SetTagsInput;
use services::{note_service, rate_limit_service};

/// `nginx.conf` has a `location` for the first two paths, which take more than
/// the rest: they go together.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/notes",
            post(create_note)
                .get(list_notes)
                .layer(DefaultBodyLimit::max(NOTE_BODY_BYTES)),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/notes/{id}",
            get(get_note)
                .patch(update_note)
                .delete(delete_note)
                .layer(DefaultBodyLimit::max(NOTE_BODY_BYTES)),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/notes/{id}/tags",
            patch(set_note_tags),
        )
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/notes",
    tag = "Notes",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("cursor" = Option<String>, Query, description = "next_cursor of the page before"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "A page of the notes, the latest first, with the start of each; fifty at most", body = NotePage),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 422, description = "invalid_cursor; invalid_query: a parameter other than cursor", body = UnprocessableErrorResponse),
    )
)]
async fn list_notes(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Viewer>,
    Path((_slug, challenge)): Path<(String, String)>,
    QueryParams(query): QueryParams<CursorQuery>,
) -> Result<Json<NotePage>, AppError> {
    let page = note_service::list_notes(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        query.cursor.as_deref(),
    )
    .await?;
    Ok(Json(page))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/notes",
    tag = "Notes",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    request_body = CreateNoteInput,
    security(("access_token" = [])),
    responses(
        (status = 201, description = "Note written, by whoever sends it", body = NoteResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 640 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body, invalid_note_title, note_body_too_long: over 100,000 characters, or invalid_note_body: U+0000; note_quota_reached: the challenge has 200 notes", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 200 notes an hour, 120 writes a minute and 2,000 an hour under workspaces; too_many_transfers: four texts of 64 KiB or more of the account's are under way", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: too many large texts under way, or the rate limiter cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn create_note(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge)): Path<(String, String)>,
    request: Request,
) -> Result<Response, AppError> {
    let place = large_text::place_for(&state, member.user_id, announced(&request), 0).await?;
    let JsonBody(input) = JsonBody::<CreateNoteInput>::from_request(request, &state).await?;
    let mut redis = state.redis.clone();
    enforce_limit(
        "note creation",
        rate_limit_service::check_note_creation(&mut redis, member.user_id).await,
    )?;
    let note = note_service::create_note(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        input,
    )
    .await?;
    large_text::note_answer(&state, member.user_id, StatusCode::CREATED, note, place).await
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/notes/{id}",
    tag = "Notes",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("id" = Uuid, Path, description = "Id of the note"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The note, whole", body = NoteResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found; note_not_found", body = SimpleErrorResponse),
        (status = 429, description = "too_many_transfers: four texts of 64 KiB or more of the account's are under way", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: too many large texts under way", body = SimpleErrorResponse),
    )
)]
async fn get_note(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Viewer>,
    Path((_slug, challenge, id)): Path<(String, String, PathId)>,
) -> Result<Response, AppError> {
    let (workspace, user) = (member.workspace.id, member.user_id);
    let stored = note_service::body_bytes(&state.db, workspace, &challenge, id.0).await?;
    let place = large_text::place_for_read(&state, user, stored).await?;
    let note = note_service::get_note(&state.db, workspace, user, &challenge, id.0).await?;
    large_text::note_answer(&state, user, StatusCode::OK, note, place).await
}

#[utoipa::path(
    patch,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/notes/{id}",
    tag = "Notes",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("id" = Uuid, Path, description = "Id of the note"),
    ),
    request_body = UpdateNoteInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Note changed. Its revision moved, unless nothing changed", body = NoteResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace; not_note_author", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found; note_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; stale_revision: the note moved since the revision sent, current gives the one it has; revision_exhausted", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 640 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body, invalid_note_title, note_body_too_long: over 100,000 characters, or invalid_note_body: U+0000", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces; too_many_transfers: four texts of 64 KiB or more of the account's are under way", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: too many large texts under way", body = SimpleErrorResponse),
    )
)]
async fn update_note(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge, id)): Path<(String, String, PathId)>,
    request: Request,
) -> Result<Response, AppError> {
    let (workspace, user) = (member.workspace.id, member.user_id);
    // The answer is the whole note, however little of it changes.
    let stored = note_service::body_bytes(&state.db, workspace, &challenge, id.0).await?;
    let place = large_text::place_for(&state, user, announced(&request), stored).await?;
    let JsonBody(input) = JsonBody::<UpdateNoteInput>::from_request(request, &state).await?;
    let note =
        note_service::update_note(&state.db, workspace, user, &challenge, id.0, input).await?;
    large_text::note_answer(&state, user, StatusCode::OK, note, place).await
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/notes/{id}",
    tag = "Notes",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("id" = Uuid, Path, description = "Id of the note"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 204, description = "Note deleted"),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: neither its author, as a member still, nor an Admin", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found; note_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived", body = SimpleErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn delete_note(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge, id)): Path<(String, String, PathId)>,
) -> Result<StatusCode, AppError> {
    note_service::delete_note(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        id.0,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    patch,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/notes/{id}/tags",
    tag = "Notes",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("id" = Uuid, Path, description = "Id of the note"),
    ),
    request_body = SetTagsInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The tags given replace the ones it had. Its revision does not move", body = NoteResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace; not_note_author", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found; note_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body, unknown_tag, or too_many_tags: over 20", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces; too_many_transfers: four texts of 64 KiB or more of the account's are under way", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: too many large texts under way", body = SimpleErrorResponse),
    )
)]
async fn set_note_tags(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge, id)): Path<(String, String, PathId)>,
    JsonBody(input): JsonBody<SetTagsInput>,
) -> Result<Response, AppError> {
    let (workspace, user) = (member.workspace.id, member.user_id);
    let stored = note_service::body_bytes(&state.db, workspace, &challenge, id.0).await?;
    let place = large_text::place_for_read(&state, user, stored).await?;
    let note =
        note_service::set_note_tags(&state.db, workspace, user, &challenge, id.0, &input.tag_ids)
            .await?;
    large_text::note_answer(&state, user, StatusCode::OK, note, place).await
}

#[cfg(test)]
mod tests {
    use crate::large_text::{CHALLENGE_BODY_BYTES, LARGE_TEXT_BYTES, NOTE_BODY_BYTES};
    use crate::test_support::{
        TransferSlotsPair, add_team_member, app, app_with_transfers, config, cookie_for,
        create_challenge, create_team, create_team_workspace, create_user, db, request_as,
        set_window,
    };
    use axum::body::{Body, HttpBody, to_bytes};
    use axum::http::{Request, StatusCode};
    use domain::dto::team::TeamRole;
    use domain::entities::{challenge_note_tags, challenge_notes, challenges, tags, workspaces};
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
        QueryFilter, Set,
    };
    use serde_json::{Value, json};
    use services::background::BackgroundTasks;
    use services::transfer_slots::TransferSlots;
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tower::ServiceExt;
    use uuid::Uuid;

    const LARGE: usize = LARGE_TEXT_BYTES as usize;

    struct World {
        workspace: workspaces::Model,
        challenge: challenges::Model,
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
        let team = create_team(db, captain).await;
        add_team_member(db, team, member, TeamRole::Member).await;
        add_team_member(db, team, viewer, TeamRole::Viewer).await;
        let workspace = create_team_workspace(db, team, "Notes").await;
        World {
            challenge: create_challenge(db, workspace.id).await,
            workspace,
            captain,
            member,
            viewer,
        }
    }

    impl World {
        fn challenges(&self) -> String {
            format!("/api/v1/workspaces/{}/challenges", self.workspace.slug)
        }

        fn notes(&self) -> String {
            format!("{}/{}/notes", self.challenges(), self.challenge.slug)
        }

        async fn insert_note(
            &self,
            db: &DatabaseConnection,
            body: String,
        ) -> challenge_notes::Model {
            challenge_notes::ActiveModel {
                challenge_id: Set(self.challenge.id),
                author_id: Set(Some(self.member)),
                kind: Set("other".to_owned()),
                title: Set("Fixture".to_owned()),
                body: Set(body),
                revision: Set(1),
                ..Default::default()
            }
            .insert(db)
            .await
            .expect("the note must insert")
        }
    }

    async fn insert_tag(db: &DatabaseConnection, workspace: Uuid) -> Uuid {
        tags::ActiveModel {
            workspace_id: Set(Some(workspace)),
            slug: Set("leak".to_owned()),
            is_system: Set(false),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the tag must insert")
        .id
    }

    /// `app`, with `count` places for large texts, `account` of them for one.
    async fn app_with_places(
        db: &DatabaseConnection,
        count: usize,
        account: usize,
    ) -> (axum::Router, &'static TransferSlots) {
        let wait = Duration::from_millis(50);
        let places = &*Box::leak(Box::new(TransferSlots::new(count, account, wait)));
        let slots = TransferSlotsPair {
            large_texts: places,
            ..Default::default()
        };
        let app = app_with_transfers(db, config(), BackgroundTasks::new(), slots).await;
        (app, places)
    }

    async fn free(places: &TransferSlots, count: usize) -> bool {
        for _ in 0..100 {
            if places.free() == count {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn a_note_from_its_first_line_to_its_deletion() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let text = "# Leak\n\n\"quoted\" \\ \u{1b}[31m \u{1f6a9}\r\n".repeat(400);

        let body = json!({ "title": " Leak ", "kind": "finding", "body": text });
        let (status, note) = request_as(&app, "POST", &w.notes(), Some(w.member), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{note}");
        assert_eq!(note["title"], "Leak");
        assert_eq!(note["kind"], "finding");
        assert_eq!(note["revision"], 1);
        assert_eq!(note["body"], json!(text));
        assert_eq!(note["author"]["user_id"], json!(w.member));

        let one = format!("{}/{}", w.notes(), note["id"].as_str().expect("an id"));
        let (status, read) = request_as(&app, "GET", &one, Some(w.viewer), None).await;
        assert_eq!((status, &read), (StatusCode::OK, &note));
        let (_, list) = request_as(&app, "GET", &w.notes(), Some(w.viewer), None).await;
        assert_eq!(list["notes"].as_array().map(Vec::len), Some(1));
        assert_eq!(list["notes"][0]["excerpt_truncated"], true);
        assert_eq!(list["notes"][0].get("body"), None);
        assert_eq!(list["next_cursor"], json!(null));

        let change = json!({ "revision": 1, "body": "short" });
        let (status, changed) = request_as(&app, "PATCH", &one, Some(w.member), Some(change)).await;
        assert_eq!(status, StatusCode::OK, "{changed}");
        assert_eq!(
            (&changed["body"], &changed["revision"]),
            (&json!("short"), &json!(2))
        );
        assert_eq!(changed["title"], "Leak");
        // Written from a revision that is no longer the one.
        let late = json!({ "revision": 1, "body": "shorter" });
        let (status, stale) = request_as(&app, "PATCH", &one, Some(w.member), Some(late)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(stale, json!({ "error": "stale_revision", "current": 2 }));

        let tag = insert_tag(&db, w.workspace.id).await;
        let body = json!({ "tag_ids": [tag] });
        let uri = format!("{one}/tags");
        let (status, tagged) = request_as(&app, "PATCH", &uri, Some(w.member), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{tagged}");
        assert_eq!(tagged["tags"][0]["id"], json!(tag));
        assert_eq!(tagged["revision"], 2);

        let (status, _) = request_as(&app, "DELETE", &one, Some(w.captain), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, gone) = request_as(&app, "GET", &one, Some(w.member), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(gone, json!({ "error": "note_not_found" }));
    }

    /// A note of another challenge, of the same workspace or not, is one that
    /// does not exist: the same status, headers and body.
    #[tokio::test]
    async fn a_note_of_another_challenge_does_not_exist_here() {
        let db = db().await;
        // With no place left, a size looked at too widely would answer 503.
        let (app, places) = app_with_places(&db, 1, 1).await;
        let _taken = places.acquire(Uuid::now_v7()).await.expect("the one place");
        let (here, there) = (world(&db).await, world(&db).await);
        let foreign = there.insert_note(&db, "x".repeat(LARGE)).await;
        let sibling = challenge_notes::ActiveModel {
            challenge_id: Set(create_challenge(&db, here.workspace.id).await.id),
            author_id: Set(Some(here.captain)),
            kind: Set("other".to_owned()),
            title: Set("Sibling".to_owned()),
            body: Set("x".to_owned()),
            revision: Set(1),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("the note must insert");

        for (method, end, body) in [
            ("GET", "", None),
            ("PATCH", "", Some(json!({ "revision": 1, "title": "x" }))),
            ("DELETE", "", None),
            ("PATCH", "/tags", Some(json!({ "tag_ids": [] }))),
        ] {
            let ask = |id: Uuid| {
                let mut request = Request::builder()
                    .method(method)
                    .uri(format!("{}/{id}{end}", here.notes()))
                    .header("cookie", cookie_for(here.captain));
                if body.is_some() {
                    request = request.header("content-type", "application/json");
                }
                let body = body
                    .as_ref()
                    .map_or_else(Body::empty, |b: &Value| b.to_string().into());
                let request = request.body(body).expect("the request must build");
                let app = app.clone();
                async move {
                    let mut response = app.oneshot(request).await.expect("infallible");
                    response.headers_mut().remove("x-request-id");
                    let head = format!("{} {:?}", response.status(), response.headers());
                    let body = to_bytes(response.into_body(), usize::MAX)
                        .await
                        .expect("a body");
                    (head, body)
                }
            };
            let unknown = ask(Uuid::now_v7()).await;
            assert!(unknown.0.starts_with("404"), "{method}{end}: {}", unknown.0);
            for note in [foreign.id, sibling.id] {
                assert_eq!(ask(note).await, unknown, "{method}{end}");
            }
        }
        let left = challenge_notes::Entity::find()
            .filter(challenge_notes::Column::Id.is_in([foreign.id, sibling.id]))
            .count(&db)
            .await;
        assert_eq!(left.expect("the count must read"), 2);
    }

    /// A request of exactly `size` bytes: `json` and the spaces it takes.
    fn padded(json: &Value, size: usize) -> String {
        let mut body = json.to_string();
        assert!(body.len() <= size);
        body.push_str(&" ".repeat(size - body.len()));
        body
    }

    async fn send(
        app: &axum::Router,
        method: &str,
        uri: &str,
        user: Uuid,
        body: String,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("cookie", cookie_for(user))
            .header("content-type", "application/json")
            .body(Body::from(body))
            .expect("the request must build");
        let response = app.clone().oneshot(request).await.expect("infallible");
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body");
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    /// Each route takes a body of its size, and not one byte more.
    #[tokio::test]
    async fn each_route_has_its_body_limit() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let note = w.insert_note(&db, "x".to_owned()).await;
        let one = format!("{}/{}", w.notes(), note.id);
        let challenge = format!("{}/{}", w.challenges(), w.challenge.slug);
        let title = json!({ "title": "x" });
        let change = json!({ "revision": 1 });
        let tags = json!({ "tag_ids": [] });

        for (method, uri, body, size) in [
            ("POST", w.notes(), &title, NOTE_BODY_BYTES),
            ("PATCH", one.clone(), &change, NOTE_BODY_BYTES),
            ("PATCH", format!("{one}/tags"), &tags, 64 * 1024),
            (
                "POST",
                w.challenges(),
                &json!({ "name": "Baby heap", "category": "pwn" }),
                CHALLENGE_BODY_BYTES,
            ),
            (
                "POST",
                format!("{}/search", w.challenges()),
                &json!({}),
                64 * 1024,
            ),
            ("PATCH", challenge.clone(), &json!({}), CHALLENGE_BODY_BYTES),
            ("PATCH", format!("{challenge}/tags"), &tags, 64 * 1024),
            ("POST", format!("{challenge}/solve"), &json!({}), 64 * 1024),
            (
                "POST",
                format!("/api/v1/workspaces/{}/tags", w.workspace.slug),
                &json!({ "name": "limit" }),
                64 * 1024,
            ),
        ] {
            let (status, answer) = send(&app, method, &uri, w.member, padded(body, size)).await;
            assert!(status.is_success(), "{method} {uri}: {status} {answer}");
            let (status, answer) = send(&app, method, &uri, w.member, padded(body, size + 1)).await;
            assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{method} {uri}");
            assert_eq!(
                answer,
                json!({ "error": "body_too_large" }),
                "{method} {uri}"
            );
        }

        // The longest texts there are, as a browser sends them.
        let body = json!({ "title": "x", "body": "\u{1f6a9}".repeat(100_000) }).to_string();
        let (status, _) = send(&app, "POST", &w.notes(), w.member, body).await;
        assert_eq!(status, StatusCode::CREATED);
        let body = json!({ "description": "\u{1f6a9}".repeat(20_000) }).to_string();
        let (status, _) = send(&app, "PATCH", &challenge, w.member, body).await;
        assert_eq!(status, StatusCode::OK);
    }

    /// With every place taken, a text under 64 KiB is read and written as
    /// ever, by anyone, and only the large ones are refused.
    #[tokio::test]
    async fn small_texts_go_through_while_every_place_is_taken() {
        let db = db().await;
        let (app, places) = app_with_places(&db, 1, 1).await;
        let w = world(&db).await;
        let small = w.insert_note(&db, "\u{1}".repeat(LARGE - 1)).await;
        let large = w.insert_note(&db, "x".repeat(LARGE)).await;
        let uri = |note: &challenge_notes::Model| format!("{}/{}", w.notes(), note.id);
        let challenge = format!("{}/{}", w.challenges(), w.challenge.slug);
        let tag = insert_tag(&db, w.workspace.id).await;
        let someone = places.acquire(Uuid::now_v7()).await.expect("the one place");

        let (status, read) = request_as(&app, "GET", &uri(&small), Some(w.viewer), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(read["body"].as_str().map(str::len), Some(LARGE - 1));
        let written = json!({ "title": "x", "body": "x".repeat(50_000) });
        let new = json!({ "name": "Baby heap", "category": "pwn" });
        for (method, uri, body, status) in [
            ("POST", w.notes(), padded(&written, LARGE - 1), 201),
            (
                "PATCH",
                uri(&small),
                json!({ "revision": 1, "title": "y" }).to_string(),
                200,
            ),
            (
                "PATCH",
                format!("{}/tags", uri(&small)),
                json!({ "tag_ids": [] }).to_string(),
                200,
            ),
            ("POST", w.challenges(), padded(&new, LARGE - 1), 201),
            (
                "PATCH",
                challenge.clone(),
                padded(&json!({}), LARGE - 1),
                200,
            ),
            // By what is sent, then by what is stored.
            ("POST", w.notes(), padded(&written, LARGE), 503),
            (
                "PATCH",
                uri(&small),
                padded(&json!({ "revision": 2 }), LARGE),
                503,
            ),
            ("POST", w.challenges(), padded(&new, LARGE), 503),
            ("PATCH", challenge, padded(&json!({}), LARGE), 503),
            (
                "PATCH",
                uri(&large),
                json!({ "revision": 1, "title": "y" }).to_string(),
                503,
            ),
            (
                "PATCH",
                format!("{}/tags", uri(&large)),
                json!({ "tag_ids": [tag] }).to_string(),
                503,
            ),
        ] {
            let (got, answer) = send(&app, method, &uri, w.member, body).await;
            assert_eq!(got.as_u16(), status, "{method} {uri}: {answer}");
            if status == 503 {
                assert_eq!(answer, json!({ "error": "service_unavailable" }));
            }
        }
        // Refused before anything was written.
        let left = challenge_notes::Entity::find_by_id(large.id).one(&db).await;
        assert!(left.expect("the note must load") == Some(large.clone()));
        let links = challenge_note_tags::Entity::find()
            .filter(challenge_note_tags::Column::NoteId.eq(large.id))
            .count(&db)
            .await;
        assert_eq!(links.expect("the count must read"), 0);
        let (status, _) = request_as(&app, "GET", &uri(&large), Some(w.viewer), None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        // Who may not see it is told so, and waits for nothing.
        let stranger = create_user(&db).await;
        let (status, _) = request_as(&app, "GET", &uri(&large), Some(stranger), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(&app, "POST", &w.notes(), w.viewer, padded(&written, LARGE)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        drop(someone);
        let _mine = places.acquire(w.viewer).await.expect("the one place");
        let (status, answer) = request_as(&app, "GET", &uri(&large), Some(w.viewer), None).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(answer, json!({ "error": "too_many_transfers" }));
    }

    /// Escaped, a small note may be six times as long: a client that does not
    /// read has a few pieces of it waiting, never the whole.
    #[tokio::test]
    async fn a_small_note_that_escapes_to_a_large_answer_goes_in_pieces() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let note = w.insert_note(&db, "\u{1}".repeat(LARGE - 1)).await;
        let request = Request::builder()
            .uri(format!("{}/{}", w.notes(), note.id))
            .header("cookie", cookie_for(w.viewer))
            .body(Body::empty())
            .expect("the request must build");
        let response = app.oneshot(request).await.expect("infallible");
        let mut body = response.into_body();
        let (mut pieces, mut largest, mut whole) = (0, 0, 0);
        while let Some(piece) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
            let size = piece
                .expect("a piece")
                .into_data()
                .map_or(0, |data| data.len());
            (pieces, largest, whole) = (pieces + 1, largest.max(size), whole + size);
        }
        assert!(whole > 6 * (LARGE - 1), "{whole}");
        assert!(
            largest < LARGE / 4 && pieces > 20,
            "{pieces} up to {largest}"
        );
    }

    /// A place goes back whatever comes of the request it was taken for.
    #[tokio::test]
    async fn a_refused_text_gives_its_place_back() {
        let db = db().await;
        let (app, places) = app_with_places(&db, 1, 1).await;
        let w = world(&db).await;
        for (body, status) in [
            (padded(&json!({ "title": "" }), LARGE), 422),
            (format!("{{{}", " ".repeat(LARGE)), 400),
            (" ".repeat(NOTE_BODY_BYTES + 1), 413),
            (padded(&json!({ "title": "x" }), LARGE), 201),
        ] {
            let (got, answer) = send(&app, "POST", &w.notes(), w.member, body).await;
            assert_eq!(got.as_u16(), status, "{answer}");
            assert!(free(places, 1).await, "after a {status}");
        }
    }

    /// The place of a large note is held until its client has read it, and
    /// given back when the client leaves instead. Over a real connection: what
    /// hyper keeps is the point.
    #[tokio::test]
    async fn a_large_note_holds_its_place_until_its_last_byte() {
        let db = db().await;
        let (app, places) = app_with_places(&db, 1, 1).await;
        let w = world(&db).await;
        // Escaped, some 600 KB: more than hyper and these sockets take in.
        let note = w.insert_note(&db, "\u{1}".repeat(100_000)).await;
        let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
        socket.set_send_buffer_size(4096).expect("a small buffer");
        let local = "127.0.0.1:0".parse().expect("an address");
        socket.bind(local).expect("a port");
        let listener = socket.listen(8).expect("a listener");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move { axum::serve(listener, app).await });
        let request = format!(
            "GET {}/{} HTTP/1.1\r\nHost: x\r\nCookie: {}\r\n\r\n",
            w.notes(),
            note.id,
            cookie_for(w.viewer)
        );

        for leaves in [false, true] {
            let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
            socket.set_recv_buffer_size(4096).expect("a small buffer");
            let mut client = socket.connect(address).await.expect("a connection");
            client.write_all(request.as_bytes()).await.expect("sent");
            let mut start = [0; 512];
            let read = client.read(&mut start).await.expect("the head");
            let head = String::from_utf8_lossy(&start[..read]).into_owned();
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            let length: usize = head
                .lines()
                .find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse()
                        .ok()
                })
                .expect("its size is announced");
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(places.free(), 0, "a client that has not read it");

            if leaves {
                drop(client);
            } else {
                let body_start = head.find("\r\n\r\n").expect("the end of the head") + 4;
                let mut body = start[body_start..read].to_vec();
                while body.len() < length {
                    let mut chunk = [0; 16 * 1024];
                    let read = client.read(&mut chunk).await.expect("the body");
                    assert!(read > 0, "cut at {} of {length}", body.len());
                    body.extend_from_slice(&chunk[..read]);
                }
                let read: Value = serde_json::from_slice(&body).expect("the JSON, whole");
                assert_eq!(read["body"], json!(note.body));
            }
            // The connection of the client that read it all is still open.
            assert!(free(places, 1).await, "leaves: {leaves}");
        }
    }

    /// A note that grew since its size was read takes its place then, or is
    /// refused.
    #[tokio::test]
    async fn a_note_that_grew_meanwhile_still_takes_a_place() {
        let db = db().await;
        let w = world(&db).await;
        let wait = Duration::from_millis(50);
        let places = &*Box::leak(Box::new(TransferSlots::new(1, 1, wait)));
        let state = crate::test_support::state_with_large_texts(&db, places).await;
        let id = w.insert_note(&db, "x".repeat(LARGE)).await.id;
        let note = || async {
            services::note_service::get_note(&db, w.workspace.id, w.viewer, &w.challenge.slug, id)
                .await
                .expect("the note must load")
        };

        let answer =
            crate::large_text::note_answer(&state, w.viewer, StatusCode::OK, note().await, None)
                .await
                .expect("there is a place");
        assert_eq!(places.free(), 0);
        let body = to_bytes(answer.into_body(), usize::MAX)
            .await
            .expect("whole");
        assert!(body.len() > LARGE);
        assert!(free(places, 1).await);

        let _taken = places.acquire(Uuid::now_v7()).await.expect("the one place");
        let refused =
            crate::large_text::note_answer(&state, w.viewer, StatusCode::OK, note().await, None)
                .await;
        assert!(refused.is_err());
    }

    #[tokio::test]
    async fn the_parameters_of_the_list_are_checked() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        for (query, code) in [
            ("cursor=nonsense", "invalid_cursor"),
            ("cursor=", "invalid_cursor"),
            ("curser=x", "invalid_query"),
            ("limit=200", "invalid_query"),
        ] {
            let uri = format!("{}?{query}", w.notes());
            let (status, answer) = request_as(&app, "GET", &uri, Some(w.viewer), None).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
            assert_eq!(answer, json!({ "error": code }), "{query}");
        }
    }

    #[tokio::test]
    async fn creations_are_limited_by_the_hour() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let key = format!("ratelimit:note:create:user:{}", w.member);
        let create = || {
            let (app, uri, body) = (&app, w.notes(), json!({ "title": "x" }));
            async move { request_as(app, "POST", &uri, Some(w.member), Some(body)).await }
        };
        set_window(&key, "199").await;
        assert_eq!(create().await.0, StatusCode::CREATED);
        let (status, answer) = create().await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(answer["error"], "rate_limited");
        set_window(&key, "broken").await;
        let (status, answer) = create().await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer, json!({ "error": "service_unavailable" }));
    }
}

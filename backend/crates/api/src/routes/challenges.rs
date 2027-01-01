// backend/crates/api/src/routes/challenges.rs
//
// No handler that writes calls `validate()`: the services check every bound,
// after the state of the workspace. A 422 for what the body holds would
// otherwise come before the 409 of an archived one. The list only reads, which
// an archive does not refuse.

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::StatusCode,
    routing::{get, patch, post},
};

use crate::large_text::{self, CHALLENGE_BODY_BYTES, announced};
use crate::middleware::workspace::{WorkspaceMember, role};
use crate::middleware::{auth::AuthUser, json::JsonBody, path::PathId};
use crate::routes::enforce_limit;
use crate::{error::AppError, state::AppState};
use domain::dto::challenge::{
    CategoryResponse, ChallengeResponse, CreateChallengeInput, SetStatusInput, UpdateChallengeInput,
};
use domain::dto::challenge_list::{ChallengePage, ChallengeSearchInput};
use domain::dto::error_responses::{SimpleErrorResponse, UnprocessableErrorResponse};
use domain::dto::tag::SetTagsInput;
use services::{challenge_list, challenge_service, rate_limit_service};
use validator::Validate;

/// Who may do what beyond the role in the signature, the creator of a
/// challenge among others, is for the service to say, under its locks.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/categories", get(list_categories))
        .route(
            "/workspaces/{slug}/challenges",
            post(create_challenge).layer(DefaultBodyLimit::max(CHALLENGE_BODY_BYTES)),
        )
        // `search` is a reserved slug: no challenge has it.
        .route(
            "/workspaces/{slug}/challenges/search",
            post(search_challenges),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}",
            get(get_challenge)
                .patch(update_challenge)
                .delete(delete_challenge)
                .layer(DefaultBodyLimit::max(CHALLENGE_BODY_BYTES)),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/status",
            patch(set_status),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/assignees/{user_id}",
            post(assign).delete(unassign),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/tags",
            patch(set_challenge_tags),
        )
}

#[utoipa::path(
    get,
    path = "/api/v1/categories",
    tag = "Challenges",
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The categories a challenge may have, in the order to show them", body = [CategoryResponse]),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
    )
)]
async fn list_categories(
    State(state): State<AppState>,
    _user: AuthUser,
) -> Result<Json<Vec<CategoryResponse>>, AppError> {
    Ok(Json(challenge_service::list_categories(&state.db).await?))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{slug}/challenges",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
    ),
    request_body = CreateChallengeInput,
    security(("access_token" = [])),
    responses(
        (status = 201, description = "Challenge created, as todo", body = ChallengeResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; challenge_locked: the event has ended, and the workspace locks its challenges then", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 256 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body, invalid_challenge_name, challenge_name_not_sluggable, challenge_name_reserved, unknown_category, invalid_points, description_too_long, invalid_description, connection_info_too_long, invalid_connection_info, invalid_external_url, or challenge_quota_reached: the workspace has 2,000 challenges", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 300 challenges an hour, 120 writes a minute and 2,000 an hour under workspaces; too_many_transfers: four texts of 64 KiB or more of the account's are under way", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: too many large texts under way, or the rate limiter cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn create_challenge(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    request: Request,
) -> Result<(StatusCode, Json<ChallengeResponse>), AppError> {
    // Until the answer, whose size the budget counts apart.
    let _place = large_text::place_for(&state, member.user_id, announced(&request), 0).await?;
    let JsonBody(input) = JsonBody::<CreateChallengeInput>::from_request(request, &state).await?;
    let mut redis = state.redis.clone();
    enforce_limit(
        "challenge creation",
        rate_limit_service::check_challenge_creation(&mut redis, member.user_id).await,
    )?;
    let challenge =
        challenge_service::create_challenge(&state.db, member.workspace.id, member.user_id, input)
            .await?;
    Ok((StatusCode::CREATED, Json(challenge)))
}

/// Lists the challenges of a workspace: filtered, sorted, a page at a time.
///
/// A POST that only reads, so that what is looked for stays out of URLs, and of
/// the logs that keep them.
#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{slug}/challenges/search",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
    ),
    request_body = ChallengeSearchInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "A page of challenges, and how many are in each status with the first", body = ChallengePage),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body; validation_failed: a filter over its bound; invalid_cursor: not one of this sort and order", body = UnprocessableErrorResponse),
    )
)]
async fn search_challenges(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Reading<role::Viewer>>,
    JsonBody(input): JsonBody<ChallengeSearchInput>,
) -> Result<Json<ChallengePage>, AppError> {
    input.validate()?;
    let page =
        challenge_list::search_challenges(&state.db, member.workspace.id, member.user_id, &input)
            .await?;
    Ok(Json(page))
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The challenge", body = ChallengeResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
    )
)]
async fn get_challenge(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Viewer>,
    Path((_slug, challenge)): Path<(String, String)>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let challenge = challenge_service::get_challenge(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
    )
    .await?;
    Ok(Json(challenge))
}

#[utoipa::path(
    patch,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    request_body = UpdateChallengeInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Challenge updated. Its slug never changes", body = ChallengeResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; challenge_locked: the event has ended, and the workspace locks its challenges then", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 256 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body, invalid_challenge_name, unknown_category, invalid_points, description_too_long, invalid_description, connection_info_too_long, invalid_connection_info, invalid_external_url", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces; too_many_transfers: four texts of 64 KiB or more of the account's are under way", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: too many large texts under way", body = SimpleErrorResponse),
    )
)]
async fn update_challenge(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge)): Path<(String, String)>,
    request: Request,
) -> Result<Json<ChallengeResponse>, AppError> {
    let _place = large_text::place_for(&state, member.user_id, announced(&request), 0).await?;
    let JsonBody(input) = JsonBody::<UpdateChallengeInput>::from_request(request, &state).await?;
    let challenge = challenge_service::update_challenge(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        input,
    )
    .await?;
    Ok(Json(challenge))
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 204, description = "Challenge deleted, with its notes and its files"),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: neither who created it nor an Admin. For its creator: challenge_has_others_notes, challenge_has_others_attachments, or challenge_solved_by_other", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; challenge_locked: the event has ended, and the workspace locks its challenges then", body = SimpleErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn delete_challenge(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge)): Path<(String, String)>,
) -> Result<StatusCode, AppError> {
    challenge_service::delete_challenge(
        &state.db,
        &state.storage,
        member.workspace.id,
        member.user_id,
        &challenge,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    patch,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/status",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    request_body = SetStatusInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Status changed", body = ChallengeResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; solved_status_locked: a solved challenge leaves solved only when its solve is cancelled", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body: solved among others, which only a solve reaches", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn set_status(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge)): Path<(String, String)>,
    JsonBody(input): JsonBody<SetStatusInput>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let challenge = challenge_service::set_status(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        input.status,
    )
    .await?;
    Ok(Json(challenge))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/assignees/{user_id}",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("user_id" = Uuid, Path, description = "Id of the member"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Member assigned; idempotent", body = ChallengeResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found; member_not_found: not someone with access to the workspace", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived", body = SimpleErrorResponse),
        (status = 422, description = "assignee_read_only: a viewer cannot be assigned", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn assign(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge, assignee)): Path<(String, String, PathId)>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let challenge = challenge_service::assign(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        assignee.0,
    )
    .await?;
    Ok(Json(challenge))
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/assignees/{user_id}",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("user_id" = Uuid, Path, description = "Id of the member"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Member no longer assigned; idempotent, whoever the id is", body = ChallengeResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived", body = SimpleErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn unassign(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge, assignee)): Path<(String, String, PathId)>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let challenge = challenge_service::unassign(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        assignee.0,
    )
    .await?;
    Ok(Json(challenge))
}

#[utoipa::path(
    patch,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/tags",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    request_body = SetTagsInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The tags given replace the ones it had", body = ChallengeResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body, unknown_tag, or too_many_tags: over 20", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn set_challenge_tags(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge)): Path<(String, String)>,
    JsonBody(input): JsonBody<SetTagsInput>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let challenge = challenge_service::set_tags(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        &input.tag_ids,
    )
    .await?;
    Ok(Json(challenge))
}

#[cfg(test)]
mod tests {
    use crate::test_support::{
        Logs, add_team_member, app, cookie_for, create_challenge, create_team,
        create_team_workspace, create_user, db, request_as, set_window, suspend,
    };
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use domain::dto::team::TeamRole;
    use domain::entities::{activity_log, categories, challenges, tags, workspaces};
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
        QueryFilter, Set,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use uuid::Uuid;

    struct World {
        workspace: workspaces::Model,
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
        World {
            workspace: create_team_workspace(db, team, "Challenges").await,
            captain,
            member,
            viewer,
        }
    }

    impl World {
        fn path(&self) -> String {
            format!("/api/v1/workspaces/{}/challenges", self.workspace.slug)
        }

        async fn count(&self, db: &DatabaseConnection) -> u64 {
            challenges::Entity::find()
                .filter(challenges::Column::WorkspaceId.eq(self.workspace.id))
                .count(db)
                .await
                .expect("the count must read")
        }
    }

    async fn insert_tag(db: &DatabaseConnection, workspace: Uuid) -> Uuid {
        tags::ActiveModel {
            workspace_id: Set(Some(workspace)),
            slug: Set(Uuid::now_v7().simple().to_string()),
            is_system: Set(false),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the tag must insert")
        .id
    }

    /// Status, headers but the id of the request, and body, byte for byte.
    async fn whole(
        app: &axum::Router,
        method: &str,
        uri: &str,
        user: Uuid,
        body: Option<Value>,
    ) -> (StatusCode, String, Vec<u8>) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("cookie", cookie_for(user))
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .expect("the request must build");
        let mut response = app.clone().oneshot(request).await.expect("infallible");
        response.headers_mut().remove("x-request-id");
        let (status, headers) = (response.status(), format!("{:?}", response.headers()));
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body must be readable");
        (status, headers, body.to_vec())
    }

    #[tokio::test]
    async fn a_challenge_from_its_creation_to_its_deletion() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        create_challenge(&db, w.workspace.id).await;
        let tag = insert_tag(&db, w.workspace.id).await;

        let input = json!({
            "name": "  Heap of trouble ",
            "category": "PWN",
            "difficulty": "hard",
            "points": 300,
            "description": "# Heap",
            "connection_info": "nc host 1337",
            "external_url": "https://ctf.example/1",
        });
        let (status, created) =
            request_as(&app, "POST", &w.path(), Some(w.member), Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let slug = created["slug"].as_str().expect("a slug");
        assert!(slug.starts_with("heap-of-trouble-"), "{slug}");
        assert_eq!(created["name"], "Heap of trouble");
        assert_eq!(created["category"], "pwn");
        assert_eq!(created["status"], "todo");
        assert_eq!(created["points"], 300);
        assert_eq!(created["created_by"]["user_id"], json!(w.member));

        let uri = format!("{}/{slug}", w.path());
        let (status, read) = request_as(&app, "GET", &uri, Some(w.viewer), None).await;
        assert_eq!((status, &read), (StatusCode::OK, &created));

        // Absent leaves alone, null clears.
        let patch = json!({ "name": "Renamed", "difficulty": null });
        let (status, changed) = request_as(&app, "PATCH", &uri, Some(w.member), Some(patch)).await;
        assert_eq!(status, StatusCode::OK, "{changed}");
        assert_eq!(changed["name"], "Renamed");
        assert_eq!(changed["slug"], created["slug"]);
        assert_eq!(changed["difficulty"], Value::Null);
        assert_eq!(changed["description"], "# Heap");

        let status_uri = format!("{uri}/status");
        let patch = json!({ "status": "blocked" });
        let (status, blocked) =
            request_as(&app, "PATCH", &status_uri, Some(w.member), Some(patch)).await;
        assert_eq!(
            (status, &blocked["status"]),
            (StatusCode::OK, &json!("blocked"))
        );

        let tags_uri = format!("{uri}/tags");
        for (sent, kept) in [(vec![tag, tag], 1), (vec![], 0)] {
            let body = json!({ "tag_ids": sent });
            let (status, tagged) =
                request_as(&app, "PATCH", &tags_uri, Some(w.member), Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{tagged}");
            assert_eq!(tagged["tags"].as_array().map(Vec::len), Some(kept));
        }

        let assignee = format!("{uri}/assignees/{}", w.captain);
        for (method, assigned) in [("POST", 1), ("POST", 1), ("DELETE", 0), ("DELETE", 0)] {
            let (status, answer) = request_as(&app, method, &assignee, Some(w.member), None).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(answer["assignees"].as_array().map(Vec::len), Some(assigned));
        }

        let (status, _) = request_as(&app, "DELETE", &uri, Some(w.member), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        for method in ["GET", "DELETE"] {
            let (status, gone) = request_as(&app, method, &uri, Some(w.member), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(gone, json!({ "error": "challenge_not_found" }));
        }
        assert_eq!(w.count(&db).await, 1);
    }

    #[tokio::test]
    async fn a_refusal_names_its_reason() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let challenge = create_challenge(&db, w.workspace.id).await;
        let uri = format!("{}/{}", w.path(), challenge.slug);
        let stranger = create_user(&db).await;
        let (viewer, nobody) = (w.viewer, Uuid::now_v7());

        let post = |body: Value| ("POST", w.path(), Some(body));
        for ((method, uri, body), status, code) in [
            (
                post(json!({ "name": " ", "category": "pwn" })),
                422,
                "invalid_challenge_name",
            ),
            (
                post(json!({ "name": "x", "category": "none" })),
                422,
                "unknown_category",
            ),
            (
                post(json!({ "name": "x", "category": "pwn", "description": "a".repeat(20_001) })),
                422,
                "description_too_long",
            ),
            // The flag goes with the solve, and is not dropped in silence.
            (
                post(json!({ "name": "x", "category": "pwn", "flag": "x" })),
                422,
                "invalid_body",
            ),
            (
                (
                    "PATCH",
                    format!("{uri}/status"),
                    Some(json!({ "status": "solved" })),
                ),
                422,
                "invalid_body",
            ),
            (
                ("PATCH", format!("{uri}/tags"), Some(json!({}))),
                422,
                "invalid_body",
            ),
            (
                (
                    "PATCH",
                    format!("{uri}/tags"),
                    Some(json!({ "tag_ids": vec![nobody; 21] })),
                ),
                422,
                "too_many_tags",
            ),
            (
                ("POST", format!("{uri}/assignees/{viewer}"), None),
                422,
                "assignee_read_only",
            ),
            (
                ("POST", format!("{uri}/assignees/{stranger}"), None),
                404,
                "member_not_found",
            ),
            (
                ("POST", format!("{uri}/assignees/{nobody}"), None),
                404,
                "member_not_found",
            ),
        ] {
            let (got, answer) = request_as(&app, method, &uri, Some(w.member), body).await;
            assert_eq!(got.as_u16(), status, "{method} {uri}: {answer}");
            assert_eq!(answer, json!({ "error": code }), "{method} {uri}");
        }
        assert_eq!(w.count(&db).await, 1);
    }

    /// The list over HTTP: what a page holds, the way to the next one, and the
    /// reason of each refusal. A tag or a person of elsewhere is no error.
    #[tokio::test]
    async fn the_list_answers_a_page_or_a_reason() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let [first, second] = [
            create_challenge(&db, w.workspace.id).await,
            create_challenge(&db, w.workspace.id).await,
        ];
        let uri = format!("{}/search", w.path());
        let ask =
            async |body: Value| request_as(&app, "POST", &uri, Some(w.viewer), Some(body)).await;

        let (status, page) = ask(json!({ "sort": "name", "order": "asc", "limit": 1 })).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let (_, whole) = ask(json!({ "sort": "name", "order": "asc" })).await;
        assert_eq!(whole["next_cursor"], Value::Null);
        assert_eq!(whole["items"].as_array().map(Vec::len), Some(2));
        assert_eq!(page["items"], json!([whole["items"][0]]));
        assert_eq!(
            page["counts"],
            json!({ "todo": 2, "in_progress": 0, "solved": 0, "blocked": 0 })
        );
        let (_, next) = ask(json!({
            "sort": "name", "order": "asc", "limit": 1, "cursor": page["next_cursor"],
        }))
        .await;
        assert_eq!(next["items"], json!([whole["items"][1]]));
        assert_eq!(
            (&next["counts"], &next["next_cursor"]),
            (&Value::Null, &Value::Null)
        );
        let shown = whole["items"][0].as_object().expect("an item");
        for left_out in ["description", "connection_info", "external_url"] {
            assert!(!shown.contains_key(left_out), "{left_out}");
        }
        let mut slugs = [&first.slug, &second.slug];
        slugs.sort_by_key(|slug| **slug != whole["items"][0]["slug"]);
        assert_eq!(
            slugs.map(|slug| json!(slug)),
            [0, 1].map(|n| whole["items"][n]["slug"].clone())
        );

        let many = |count: usize| vec![Uuid::now_v7(); count];
        for nothing in [
            json!({ "tag_ids": many(10) }),
            json!({ "assignee": Uuid::now_v7() }),
            json!({ "categories": vec!["x"; 50] }),
        ] {
            let (status, page) = ask(nothing).await;
            assert_eq!((status, &page["items"]), (StatusCode::OK, &json!([])));
        }

        for (body, field, code) in [
            (json!({ "limit": 0 }), "limit", "range"),
            (json!({ "limit": 101 }), "limit", "range"),
            (json!({ "tag_ids": many(11) }), "tag_ids", "length"),
            (
                json!({ "categories": vec!["x"; 51] }),
                "categories",
                "length",
            ),
            (
                json!({ "categories": ["a\u{0}"] }),
                "categories",
                "nul_character",
            ),
            (
                json!({ "statuses": vec!["todo"; 11] }),
                "statuses",
                "length",
            ),
            (
                json!({ "difficulties": vec!["none"; 11] }),
                "difficulties",
                "length",
            ),
        ] {
            let (status, answer) = ask(body).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}");
            assert_eq!(
                answer,
                json!({ "error": "validation_failed", "fields": { field: [code] } })
            );
        }
        for (body, code) in [
            (json!({ "cursor": "x" }), "invalid_cursor"),
            (json!({ "cursor": page["next_cursor"] }), "invalid_cursor"),
            (json!({ "statuses": ["done"] }), "invalid_body"),
            (json!({ "assignee": "someone" }), "invalid_body"),
            (json!({ "sort": "slug" }), "invalid_body"),
            // A filter with a typo is refused, not dropped.
            (json!({ "category": ["pwn"] }), "invalid_body"),
        ] {
            let (status, answer) = ask(body).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{code}");
            assert_eq!(answer, json!({ "error": code }));
        }
    }

    /// What belongs to another workspace, one the caller is in included, is
    /// what does not exist: the same status, headers and body.
    #[tokio::test]
    async fn what_is_elsewhere_does_not_exist_here() {
        let db = db().await;
        let app = app(&db).await;
        let (here, there) = (world(&db).await, world(&db).await);
        let mine = create_challenge(&db, here.workspace.id).await;
        let foreign = create_challenge(&db, there.workspace.id).await;
        let foreign_tag = insert_tag(&db, there.workspace.id).await;

        for (method, end, body) in [
            ("GET", "".to_owned(), None),
            ("PATCH", "".to_owned(), Some(json!({ "points": 1 }))),
            ("DELETE", "".to_owned(), None),
            (
                "PATCH",
                "/status".to_owned(),
                Some(json!({ "status": "blocked" })),
            ),
            ("PATCH", "/tags".to_owned(), Some(json!({ "tag_ids": [] }))),
            ("POST", format!("/assignees/{}", here.captain), None),
            ("DELETE", format!("/assignees/{}", here.captain), None),
            ("GET", "/notes".to_owned(), None),
            ("POST", "/notes".to_owned(), Some(json!({ "title": "x" }))),
            ("GET", "/attachments".to_owned(), None),
            ("POST", "/solve".to_owned(), Some(json!({}))),
            ("DELETE", "/solve".to_owned(), None),
            ("PATCH", "/flag".to_owned(), Some(json!({ "flag": null }))),
            ("POST", "/flag/reveal".to_owned(), None),
        ] {
            let ask = |slug: &str| {
                let uri = format!("{}/{slug}{end}", here.path());
                let (app, body) = (&app, body.clone());
                async move { whole(app, method, &uri, here.captain, body).await }
            };
            let unknown = ask("no-such-challenge").await;
            assert_eq!(unknown.0, StatusCode::NOT_FOUND, "{method} {end}");
            assert_eq!(ask(&foreign.slug).await, unknown, "{method} {end}");
        }

        let uri = format!("{}/{}/tags", here.path(), mine.slug);
        let set = |tag: Uuid| {
            whole(
                &app,
                "PATCH",
                &uri,
                here.captain,
                Some(json!({ "tag_ids": [tag] })),
            )
        };
        let unknown = set(Uuid::now_v7()).await;
        assert_eq!(unknown.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(set(foreign_tag).await, unknown);
        let left = challenges::Entity::find_by_id(foreign.id)
            .one(&db)
            .await
            .expect("the challenge must load");
        assert_eq!(left, Some(foreign));
    }

    /// The categories are the instance's: any session reads them, and none
    /// goes without.
    #[tokio::test]
    async fn the_categories_come_in_their_order() {
        let db = db().await;
        let app = app(&db).await;
        for (slug, color, order) in [("web", "blue", 10), ("pwn", "rose", 20)] {
            categories::Entity::insert(categories::ActiveModel {
                slug: Set(slug.to_owned()),
                color: Set(color.to_owned()),
                display_order: Set(order),
            })
            .on_conflict_do_nothing_on([categories::Column::Slug])
            .exec_without_returning(&db)
            .await
            .expect("the category must insert");
        }

        let user = create_user(&db).await;
        let (status, answer) =
            request_as(&app, "GET", "/api/v1/categories", Some(user), None).await;
        assert_eq!(status, StatusCode::OK);
        let slugs: Vec<&str> = answer
            .as_array()
            .expect("a list")
            .iter()
            .filter_map(|category| category["slug"].as_str())
            .collect();
        let web = slugs.iter().position(|slug| *slug == "web");
        let pwn = slugs.iter().position(|slug| *slug == "pwn");
        assert!(web.is_some() && web < pwn, "{slugs:?}");
        assert!(
            answer
                .as_array()
                .expect("a list")
                .contains(&json!({ "slug": "pwn", "color": "rose" })),
            "{answer}"
        );

        let (status, answer) = request_as(&app, "GET", "/api/v1/categories", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(answer, json!({ "error": "unauthorized" }));
        let blocked = create_user(&db).await;
        suspend(&db, blocked, true).await;
        let (status, answer) =
            request_as(&app, "GET", "/api/v1/categories", Some(blocked), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(answer, json!({ "error": "invalid_credentials" }));
    }

    #[tokio::test]
    async fn creations_are_limited_by_the_hour() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        create_challenge(&db, w.workspace.id).await;
        let key = format!("ratelimit:challenge:create:user:{}", w.member);
        let create = |name: &'static str| {
            let body = json!({ "name": name, "category": "pwn" });
            let (app, uri, user) = (&app, w.path(), w.member);
            async move { request_as(app, "POST", &uri, Some(user), Some(body)).await }
        };

        set_window(&key, "299").await;
        assert_eq!(create("last").await.0, StatusCode::CREATED);
        let (status, answer) = create("one too many").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(answer["error"], "rate_limited");

        set_window(&key, "broken").await;
        let (status, answer) = create("uncounted").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer, json!({ "error": "service_unavailable" }));
        assert_eq!(w.count(&db).await, 2);
    }

    /// Alone of the limits, the one on writes at large lets them through when
    /// Redis cannot count: a CTF goes on. It is said, but not once a write.
    #[tokio::test]
    async fn writes_go_on_without_redis_and_it_is_said_once() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let challenge = create_challenge(&db, w.workspace.id).await;
        let uri = format!("{}/{}/status", w.path(), challenge.slug);
        set_window(
            &format!("ratelimit:workspace:write:burst:user:{}", w.member),
            "broken",
        )
        .await;

        let logs = Logs::capture();
        for turn in 0..10 {
            let status = ["in_progress", "blocked"][turn % 2];
            let body = json!({ "status": status });
            let (got, answer) = request_as(&app, "PATCH", &uri, Some(w.member), Some(body)).await;
            assert_eq!((got, &answer["status"]), (StatusCode::OK, &json!(status)));
        }
        let text = logs.text();
        assert_eq!(text.matches("writes go uncounted").count(), 1, "{text}");
        assert!(!text.contains(&w.member.to_string()), "{text}");

        let written = activity_log::Entity::find()
            .filter(activity_log::Column::WorkspaceId.eq(w.workspace.id))
            .count(&db)
            .await
            .expect("the feed must read");
        assert_eq!(written, 10);
    }
}

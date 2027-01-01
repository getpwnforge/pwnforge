// backend/crates/api/src/routes/challenges.rs
//
// No handler that writes calls `validate()`: the services check every bound,
// after the state of the workspace. A 422 for what the body holds would
// otherwise come before the 409 of an archived one. The list and the history
// only read, which an archive does not refuse.

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::StatusCode,
    routing::{get, patch, post},
};

use crate::large_text::{self, CHALLENGE_BODY_BYTES, announced};
use crate::middleware::workspace::{WorkspaceMember, role};
use crate::middleware::{auth::AuthUser, json::JsonBody, path::PathId, query::QueryParams};
use crate::routes::enforce_limit;
use crate::{error::AppError, state::AppState};
use domain::dto::activity::{ChallengeHistoryPage, HistoryQuery};
use domain::dto::challenge::{
    CategoryResponse, ChallengeResponse, CreateChallengeInput, SetStatusInput, UpdateChallengeInput,
};
use domain::dto::challenge_list::{ChallengePage, ChallengeSearchInput};
use domain::dto::error_responses::{SimpleErrorResponse, UnprocessableErrorResponse};
use domain::dto::tag::SetTagsInput;
use services::transfer_slots::TransferSlotError;
use services::{challenge_history, challenge_list, challenge_service, rate_limit_service};
use tokio::sync::oneshot;
use tracing::Instrument;
use uuid::Uuid;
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
            "/workspaces/{slug}/challenges/{challenge_slug}/activity",
            get(get_history),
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

/// Tells what happened to a challenge, to its notes and to its files.
///
/// The latest first. Someone who left is still named; someone whose account is
/// deleted is `null`.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/activity",
    tag = "Challenges",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("cursor" = Option<String>, Query, description = "next_cursor of the page before"),
        ("limit" = Option<u64>, Query, description = "How many to a page: 50 when absent, 100 at most"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "A page of the history", body = ChallengeHistoryPage),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed: limit out of its bounds; invalid_cursor; invalid_query: another parameter", body = UnprocessableErrorResponse),
    )
)]
async fn get_history(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Viewer>,
    Path((_slug, challenge)): Path<(String, String)>,
    QueryParams(query): QueryParams<HistoryQuery>,
) -> Result<Json<ChallengeHistoryPage>, AppError> {
    query.validate()?;
    let page = challenge_history::challenge_history(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
        &query,
    )
    .await?;
    Ok(Json(page))
}

/// Lists the challenges of a workspace: filtered, searched, sorted, a page at a
/// time.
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
        (status = 429, description = "Rate limited, for the requests with a q: 60 a minute, and two at once", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable, with a q only: the search took over 2 seconds, too many run at once, or the rate limiter cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn search_challenges(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Reading<role::Viewer>>,
    JsonBody(input): JsonBody<ChallengeSearchInput>,
) -> Result<Json<ChallengePage>, AppError> {
    input.validate()?;
    let (workspace, actor) = (member.workspace.id, member.user_id);
    let searches = input.words().next().is_some();
    let page = match searches {
        true => search(&state, workspace, actor, input).await?,
        false => challenge_list::search_challenges(&state.db, workspace, actor, &input).await?,
    };
    Ok(Json(page))
}

/// A list that searches, within the limits searches have.
///
/// It runs in a task of its own, which holds its place: PostgreSQL goes on with
/// a query whose client left, so a place given back with the request would be
/// taken again while the connection is still busy.
async fn search(
    state: &AppState,
    workspace: Uuid,
    actor: Uuid,
    input: ChallengeSearchInput,
) -> Result<ChallengePage, AppError> {
    let mut redis = state.redis.clone();
    enforce_limit(
        "challenge search",
        rate_limit_service::check_challenge_search(&mut redis, actor).await,
    )?;
    let place = match state.searches.acquire(actor).await {
        // Its own searches hold the places, and end within seconds.
        Err(TransferSlotError::AccountFull) => {
            return Err(AppError::RateLimited {
                retry_after_secs: 1,
            });
        }
        other => other?,
    };

    let db = state.db.clone();
    let (done, answer) = oneshot::channel();
    let running = async move {
        let page = challenge_list::search_challenges(&db, workspace, actor, &input).await;
        // Before the answer: the next search of the account may follow it.
        drop(place);
        // Nobody is there to read it when the client left.
        let _ = done.send(page);
    };
    state.background.spawn(running.in_current_span());
    // Without an answer the task panicked, which the logs say.
    let page = answer.await.map_err(|_| AppError::Internal)?;
    Ok(page?)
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
        Logs, TransferSlotsPair, add_team_member, app, app_with_transfers, config, cookie_for,
        create_challenge, create_team, create_team_workspace, create_user, db, in_scratch_database,
        request_as, set_window, suspend, with_database,
    };
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use domain::dto::team::TeamRole;
    use domain::entities::{activity_log, categories, challenges, tags, workspaces};
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, ConnectionTrait, Database, DatabaseConnection, DbBackend,
        EntityTrait, PaginatorTrait, QueryFilter, Set, Statement,
    };
    use serde_json::{Value, json};
    use services::background::BackgroundTasks;
    use services::transfer_slots::TransferSlots;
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
        assert_eq!(
            page["category_counts"],
            json!([{ "category": first.category, "total": 2, "solved": 0 }])
        );
        let (_, next) = ask(json!({
            "sort": "name", "order": "asc", "limit": 1, "cursor": page["next_cursor"],
        }))
        .await;
        assert_eq!(next["items"], json!([whole["items"][1]]));
        for absent in ["counts", "category_counts", "next_cursor"] {
            assert_eq!(next[absent], Value::Null, "{absent}");
        }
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
            json!({ "q": "\u{1f6a9}".repeat(64) }),
            json!({ "q": " a  b c d " }),
        ] {
            let (status, page) = ask(nothing).await;
            assert_eq!((status, &page["items"]), (StatusCode::OK, &json!([])));
        }

        for (body, field, code) in [
            (json!({ "limit": 0 }), "limit", "range"),
            (json!({ "q": "\u{1f6a9}".repeat(65) }), "q", "length"),
            (json!({ "q": "a b c d e" }), "q", "too_many_words"),
            (json!({ "q": "a\u{0}" }), "q", "nul_character"),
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

    /// The history over HTTP, from what the routes write to what this one
    /// shows, and the reason of each refusal.
    #[tokio::test]
    async fn the_history_tells_what_the_routes_did() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        create_challenge(&db, w.workspace.id).await;
        let send = async |method: &str, uri: &str, body: Value| {
            let (status, answer) = request_as(&app, method, uri, Some(w.member), Some(body)).await;
            assert!(status.is_success(), "{method} {uri}: {answer}");
            answer
        };
        let input = json!({ "name": "Heap", "category": "pwn" });
        let created = send("POST", &w.path(), input).await;
        let uri = format!("{}/{}", w.path(), created["slug"].as_str().expect("a slug"));
        send(
            "PATCH",
            &uri,
            json!({ "points": 5, "description": "canary" }),
        )
        .await;
        send(
            "PATCH",
            &format!("{uri}/status"),
            json!({ "status": "in_progress" }),
        )
        .await;
        send("POST", &format!("{uri}/assignees/{}", w.captain), json!({})).await;
        let note = send("POST", &format!("{uri}/notes"), json!({ "title": "Leak" })).await;
        let body = json!({ "flag": "canary{flag}" });
        send("POST", &format!("{uri}/solve"), body).await;

        let history = format!("{uri}/activity");
        let read = async |end: &str| {
            let uri = format!("{history}{end}");
            request_as(&app, "GET", &uri, Some(w.viewer), None).await
        };
        let (status, page) = read("").await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(!page.to_string().contains("canary"), "{page}");
        let items = page["items"].as_array().expect("a list");
        let types: Vec<&str> = items
            .iter()
            .filter_map(|item| item["type"].as_str())
            .collect();
        assert_eq!(
            types,
            [
                "challenge.solved",
                "note.added",
                "challenge.assigned",
                "challenge.status_changed",
                "challenge.updated",
                "challenge.created",
            ]
        );
        assert!(
            items
                .iter()
                .all(|item| item["actor"]["user_id"] == json!(w.member))
        );
        assert_eq!(items[0]["points"], 5);
        assert_eq!(
            (&items[1]["note_id"], &items[1]["title"]),
            (&note["id"], &json!("Leak"))
        );
        assert_eq!(items[2]["user"]["user_id"], json!(w.captain));
        assert_eq!(
            (&items[3]["from"], &items[3]["to"]),
            (&json!("todo"), &json!("in_progress"))
        );
        assert_eq!(items[4]["fields"], json!(["description", "points"]));
        assert_eq!(items[5]["name"], "Heap");

        let (_, first) = read("?limit=4").await;
        let cursor = first["next_cursor"].as_str().expect("another page");
        let (_, second) = read(&format!("?limit=4&cursor={cursor}")).await;
        assert_eq!(second["next_cursor"], Value::Null);
        assert_eq!(
            (&first["items"], &second["items"]),
            (&json!(items[..4]), &json!(items[4..]))
        );

        let out_of_bounds =
            json!({ "error": "validation_failed", "fields": { "limit": ["range"] } });
        for (end, answer) in [
            ("?limit=0", out_of_bounds.clone()),
            ("?limit=101", out_of_bounds),
            ("?cursor=x", json!({ "error": "invalid_cursor" })),
            ("?type=note.added", json!({ "error": "invalid_query" })),
        ] {
            let refused = (StatusCode::UNPROCESSABLE_ENTITY, answer);
            assert_eq!(read(end).await, refused, "{end}");
        }
    }

    /// Sixty searches a minute, and none when nothing can count them. A list
    /// that searches nothing is not counted, a blank `q` included.
    #[tokio::test]
    async fn searches_are_limited() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let uri = format!("{}/search", w.path());
        let ask = async |body: Value| {
            let (status, _) = request_as(&app, "POST", &uri, Some(w.viewer), Some(body)).await;
            status.as_u16()
        };
        let key = format!("ratelimit:challenge:search:user:{}", w.viewer);
        set_window(&key, "59").await;
        for body in [json!({}), json!({ "q": " " }), json!({ "q": null })] {
            assert_eq!(ask(body).await, 200);
        }
        // Refused for what it holds, it has searched nothing either.
        assert_eq!(ask(json!({ "q": "a b c d e" })).await, 422);
        assert_eq!(ask(json!({ "q": "x" })).await, 200);
        assert_eq!(ask(json!({ "q": "x" })).await, 429);
        assert_eq!(ask(json!({})).await, 200);

        set_window(&key, "broken").await;
        assert_eq!(ask(json!({ "q": "x" })).await, 503);
        assert_eq!(ask(json!({})).await, 200);
    }

    /// Two searches at once for an account, and a few for everyone. A list that
    /// searches nothing takes no place.
    #[tokio::test]
    async fn searches_wait_for_a_place() {
        let db = db().await;
        let (app, places) = app_with_searches(&db, 2, 1).await;
        let w = world(&db).await;
        let uri = format!("{}/search", w.path());
        let ask = async |body: Value| {
            let (status, _) = request_as(&app, "POST", &uri, Some(w.viewer), Some(body)).await;
            status.as_u16()
        };
        let search = || json!({ "q": "x" });
        // Each gives its place back before it answers.
        for _ in 0..3 {
            assert_eq!(ask(search()).await, 200);
        }

        let own = places.acquire(w.viewer).await.expect("a free place");
        assert_eq!(ask(search()).await, 429);
        let other = places.acquire(w.member).await.expect("a free place");
        assert_eq!(ask(json!({})).await, 200);
        drop(own);
        let third = places.acquire(w.captain).await.expect("a free place");
        assert_eq!(ask(search()).await, 503);
        drop((other, third));
        assert_eq!(ask(search()).await, 200);
    }

    /// A client that leaves does not free the place of a query PostgreSQL is
    /// still running.
    #[tokio::test]
    async fn a_search_keeps_its_place_until_its_query_ends() {
        in_scratch_database(|db| async move {
            let w = world(&db).await;
            create_challenge(&db, w.workspace.id).await;
            let slow = with_strpos(&db, "PERFORM pg_sleep(20)").await;
            let (app, places) = app_with_searches(&slow, 2, 1).await;
            let uri = format!("{}/search", w.path());
            let body = Some(json!({ "q": "x" }));
            let second = std::time::Duration::from_secs(1);
            let left =
                tokio::time::timeout(second, request_as(&app, "POST", &uri, Some(w.viewer), body))
                    .await;
            assert!(left.is_err(), "the client leaves before the answer");
            assert_eq!(places.held_by(w.viewer), 1);
            tokio::time::timeout(10 * second, async {
                while places.held_by(w.viewer) > 0 {
                    tokio::time::sleep(second / 50).await;
                }
            })
            .await
            .expect("the place must come back with the end of the query");
            assert_eq!(places.free(), 2);
        })
        .await;
    }

    /// `app`, with places for searches the test can hold.
    async fn app_with_searches(
        db: &DatabaseConnection,
        process: usize,
        account: usize,
    ) -> (axum::Router, &'static TransferSlots) {
        let wait = std::time::Duration::from_millis(50);
        let searches: &TransferSlots =
            Box::leak(Box::new(TransferSlots::new(process, account, wait)));
        let transfers = TransferSlotsPair {
            searches,
            ..Default::default()
        };
        let app = app_with_transfers(db, config(), BackgroundTasks::new(), transfers).await;
        (app, searches)
    }

    /// What is searched is in none of our logs, however the search ends, nor
    /// in the statement PostgreSQL logs with the one it stops.
    #[tokio::test]
    async fn what_is_searched_is_in_no_log() {
        in_scratch_database(|db| async move {
            let w = world(&db).await;
            create_challenge(&db, w.workspace.id).await;
            let uri = format!("{}/search", w.path());
            let logs = Logs::capture();
            let ask = async |app: &axum::Router, q: String| {
                let body = Some(json!({ "q": q }));
                let (status, answer) = request_as(app, "POST", &uri, Some(w.viewer), body).await;
                assert!(!answer.to_string().contains("canary"), "{answer}");
                status.as_u16()
            };

            let as_it_is = app(&db).await;
            for (q, status) in [
                ("canary".to_owned(), 200),
                ("canary".repeat(11), 422),
                ("canary a b c d".to_owned(), 422),
                ("canary\u{0}".to_owned(), 422),
            ] {
                assert_eq!(ask(&as_it_is, q).await, status);
            }

            let failing = with_strpos(&db, "RAISE EXCEPTION 'refused here'").await;
            assert_eq!(ask(&app(&failing).await, "canary".to_owned()).await, 500);

            let slow = app(&with_strpos(&db, "PERFORM pg_sleep(20)").await).await;
            let running = async {
                loop {
                    let found = db
                        .query_one_raw(Statement::from_string(
                            DbBackend::Postgres,
                            "SELECT query FROM pg_stat_activity WHERE state = 'active' \
                             AND pid <> pg_backend_pid() AND datname = current_database() \
                             AND query LIKE '%strpos%'",
                        ))
                        .await
                        .expect("the query must succeed");
                    if let Some(row) = found {
                        break row.try_get_by_index::<String>(0).expect("a text");
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            };
            let (status, statement) = tokio::join!(
                ask(&slow, "canary".to_owned()),
                tokio::time::timeout(std::time::Duration::from_secs(10), running)
            );
            let statement = statement.expect("the search must be seen running");
            assert_eq!(status, 503);
            assert!(statement.contains('$'), "{statement}");
            assert!(!statement.contains("canary"), "{statement}");

            let logged = logs.text();
            for expected in ["strpos", "ran out of time", "SQLSTATE P0001"] {
                assert!(logged.contains(expected), "{expected}: {logged}");
            }
            assert!(!logged.contains("canary"), "{logged}");
        })
        .await;
    }

    /// Replaces `strpos` in the database `db` is on, for the connections
    /// opened after, and opens some.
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
             ALTER DATABASE {name} SET search_path TO public, pg_catalog"
        ))
        .await
        .expect("the function must be replaced");
        Database::connect(with_database(&test_env::database_url(), &name))
            .await
            .expect("the scratch database must be reachable")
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
            ("GET", "/activity".to_owned(), None),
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

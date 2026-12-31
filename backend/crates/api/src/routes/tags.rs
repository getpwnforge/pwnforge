// backend/crates/api/src/routes/tags.rs
//
// No `validate()` here either: see `routes/challenges.rs`.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch},
};

use crate::middleware::workspace::{WorkspaceMember, role};
use crate::middleware::{json::JsonBody, path::PathId};
use crate::routes::enforce_limit;
use crate::{error::AppError, state::AppState};
use domain::dto::error_responses::{SimpleErrorResponse, UnprocessableErrorResponse};
use domain::dto::tag::{TagInput, TagResponse};
use services::{rate_limit_service, tag_service};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/workspaces/{slug}/tags", get(list_tags).post(create_tag))
        .route(
            "/workspaces/{slug}/tags/{id}",
            patch(rename_tag).delete(delete_tag),
        )
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/tags",
    tag = "Tags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The tags of the workspace and the system ones, by slug; at most 200 of its own", body = [TagResponse]),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it", body = SimpleErrorResponse),
    )
)]
async fn list_tags(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Viewer>,
) -> Result<Json<Vec<TagResponse>>, AppError> {
    let tags = tag_service::list_tags(&state.db, member.workspace.id, member.user_id).await?;
    Ok(Json(tags))
}

#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{slug}/tags",
    tag = "Tags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
    ),
    request_body = TagInput,
    security(("access_token" = [])),
    responses(
        (status = 201, description = "Tag created. Its slug is the name, normalised", body = TagResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; tag_exists: the workspace or the system has it already", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body, invalid_tag_name, or tag_quota_reached: the workspace has 200 tags", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 100 tags an hour, 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: the rate limiter cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn create_tag(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    JsonBody(input): JsonBody<TagInput>,
) -> Result<(StatusCode, Json<TagResponse>), AppError> {
    let mut redis = state.redis.clone();
    enforce_limit(
        "tag creation",
        rate_limit_service::check_tag_creation(&mut redis, member.user_id).await,
    )?;
    let tag =
        tag_service::create_tag(&state.db, member.workspace.id, member.user_id, input).await?;
    Ok((StatusCode::CREATED, Json(tag)))
}

#[utoipa::path(
    patch,
    path = "/api/v1/workspaces/{slug}/tags/{id}",
    tag = "Tags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("id" = Uuid, Path, description = "Id of the tag"),
    ),
    request_body = TagInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Tag renamed, wherever it is used", body = TagResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: below Admin", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; tag_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; system_tag: shared by every workspace, and read-only; tag_exists", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body or invalid_tag_name", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn rename_tag(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Admin>,
    Path((_slug, id)): Path<(String, PathId)>,
    JsonBody(input): JsonBody<TagInput>,
) -> Result<Json<TagResponse>, AppError> {
    let tag = tag_service::rename_tag(&state.db, member.workspace.id, member.user_id, id.0, input)
        .await?;
    Ok(Json(tag))
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{slug}/tags/{id}",
    tag = "Tags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("id" = Uuid, Path, description = "Id of the tag"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 204, description = "Tag deleted, and taken off whatever carried it"),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: below Admin", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; tag_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; system_tag", body = SimpleErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn delete_tag(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Admin>,
    Path((_slug, id)): Path<(String, PathId)>,
) -> Result<StatusCode, AppError> {
    tag_service::delete_tag(&state.db, member.workspace.id, member.user_id, id.0).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use crate::test_support::{
        add_team_member, app, create_team, create_team_workspace, create_user, db,
        in_scratch_database, request_as, set_window,
    };
    use axum::http::StatusCode;
    use domain::dto::team::TeamRole;
    use domain::entities::{tags, workspaces};
    use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
    use serde_json::{Value, json};
    use uuid::Uuid;

    async fn insert_tag(db: &DatabaseConnection, workspace: Option<Uuid>) -> tags::Model {
        tags::ActiveModel {
            workspace_id: Set(workspace),
            slug: Set(short("tag")),
            is_system: Set(workspace.is_none()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the tag must insert")
    }

    fn short(prefix: &str) -> String {
        format!("{prefix}-{}", &Uuid::now_v7().simple().to_string()[12..])
    }

    /// A workspace, its captain and one of its members.
    async fn world(db: &DatabaseConnection) -> (workspaces::Model, Uuid, Uuid) {
        let (captain, member) = (create_user(db).await, create_user(db).await);
        let team = create_team(db, captain).await;
        add_team_member(db, team, member, TeamRole::Member).await;
        let workspace = create_team_workspace(db, team, "Tags").await;
        (workspace, captain, member)
    }

    fn slugs(list: &Value) -> Vec<&str> {
        let list = list.as_array().expect("a list");
        list.iter().filter_map(|tag| tag["slug"].as_str()).collect()
    }

    #[tokio::test]
    async fn a_tag_from_its_creation_to_its_deletion() {
        let db = db().await;
        let app = app(&db).await;
        let (workspace, captain, member) = world(&db).await;
        let uri = format!("/api/v1/workspaces/{}/tags", workspace.slug);
        let of = |name: &str| Some(json!({ "name": name }));

        let (status, tag) =
            request_as(&app, "POST", &uri, Some(member), of("#Heap  Overflow")).await;
        assert_eq!(status, StatusCode::CREATED, "{tag}");
        assert_eq!(tag["slug"], "heap-overflow");
        assert_eq!(tag["is_system"], false);
        let (status, again) =
            request_as(&app, "POST", &uri, Some(member), of("heap overflow")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(again, json!({ "error": "tag_exists" }));

        let (_, list) = request_as(&app, "GET", &uri, Some(member), None).await;
        assert!(slugs(&list).contains(&"heap-overflow"), "{list}");

        let one = format!("{uri}/{}", tag["id"].as_str().expect("an id"));
        let (status, renamed) = request_as(&app, "PATCH", &one, Some(captain), of("uaf")).await;
        assert_eq!((status, &renamed["slug"]), (StatusCode::OK, &json!("uaf")));
        let (status, _) = request_as(&app, "DELETE", &one, Some(captain), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, list) = request_as(&app, "GET", &uri, Some(member), None).await;
        assert!(!slugs(&list).contains(&"uaf"), "{list}");
    }

    /// A tag of another workspace gets the answer of an unknown id, and stays
    /// out of the list. A system one is seen, and says it cannot be changed.
    #[tokio::test]
    async fn only_the_tags_of_the_workspace_are_changed_from_it() {
        // A system tag shows in every workspace of its database.
        in_scratch_database(async |db| {
            let app = app(&db).await;
            let (workspace, captain, _) = world(&db).await;
            let (elsewhere, ..) = world(&db).await;
            let foreign = insert_tag(&db, Some(elsewhere.id)).await;
            let system = insert_tag(&db, None).await;
            let uri = format!("/api/v1/workspaces/{}/tags", workspace.slug);

            let (_, list) = request_as(&app, "GET", &uri, Some(captain), None).await;
            assert!(!slugs(&list).contains(&foreign.slug.as_str()), "{list}");
            assert!(slugs(&list).contains(&system.slug.as_str()), "{list}");

            for (method, body) in [
                ("PATCH", Some(json!({ "name": short("x") }))),
                ("DELETE", None),
            ] {
                for (id, status, code) in [
                    (Uuid::now_v7(), 404, "tag_not_found"),
                    (foreign.id, 404, "tag_not_found"),
                    (system.id, 409, "system_tag"),
                ] {
                    let one = format!("{uri}/{id}");
                    let (got, answer) =
                        request_as(&app, method, &one, Some(captain), body.clone()).await;
                    assert_eq!(got.as_u16(), status, "{method} {code}");
                    assert_eq!(answer, json!({ "error": code }), "{method}");
                }
            }
            for tag in [foreign, system] {
                let left = tags::Entity::find_by_id(tag.id).one(&db).await;
                assert_eq!(left.expect("the tag must load"), Some(tag));
            }
        })
        .await;
    }

    #[tokio::test]
    async fn creations_are_limited_by_the_hour() {
        let db = db().await;
        let app = app(&db).await;
        let (workspace, _, member) = world(&db).await;
        let uri = format!("/api/v1/workspaces/{}/tags", workspace.slug);
        let key = format!("ratelimit:tag:create:user:{member}");
        let create = |name: &'static str| {
            let (app, uri) = (&app, uri.clone());
            async move {
                request_as(
                    app,
                    "POST",
                    &uri,
                    Some(member),
                    Some(json!({ "name": name })),
                )
                .await
            }
        };

        set_window(&key, "99").await;
        assert_eq!(create("last").await.0, StatusCode::CREATED);
        let (status, answer) = create("too-many").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(answer["error"], "rate_limited");
        set_window(&key, "broken").await;
        let (status, answer) = create("uncounted").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer, json!({ "error": "service_unavailable" }));
    }
}

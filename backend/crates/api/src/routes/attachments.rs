// backend/crates/api/src/routes/attachments.rs
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use tokio::sync::oneshot;

use crate::middleware::path::PathId;
use crate::middleware::transfer::Opening;
use crate::middleware::workspace::{WorkspaceMember, role};
use crate::{error::AppError, state::AppState};
use domain::dto::attachment::{AttachmentResponse, StorageResponse};
use domain::dto::error_responses::{SimpleErrorResponse, UnprocessableErrorResponse};
use domain::filename::{Filename, InvalidFilename};
use services::attachment_service::{self, NewAttachment};
use services::log_error::brief;
use services::rate_limit_service::{self, RateLimitDecision};
use services::transfer::Pace;

/// Carries the name of a file, in UTF-8 and percent-encoded. A header, never
/// the query string: that one is in nginx's access log.
pub const FILENAME_HEADER: &str = "x-filename";

/// Apart from `router`, for what `app.rs` puts around it. `nginx.conf` has a
/// `location` for this path: the two go together.
pub fn upload_router() -> Router<AppState> {
    Router::new().route(
        "/workspaces/{slug}/challenges/{challenge_slug}/attachments",
        post(upload_attachment),
    )
}

pub fn router() -> Router<AppState> {
    Router::new()
        // Here and not beside the upload, whose layers are not for a list.
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/attachments",
            get(list_attachments),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/attachments/{id}",
            get(download_attachment).delete(delete_attachment),
        )
        .route("/workspaces/{slug}/storage", get(workspace_storage))
}

/// The size the client announces. Required: the quotas are checked against it
/// before the first byte. hyper has refused by then anything but one number.
fn announced_size(headers: &HeaderMap) -> Result<u64, AppError> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .ok_or(AppError::LengthRequired)
}

/// Attaches a file to a challenge.
///
/// The body is the file itself, not a multipart form. The request's
/// `Content-Type` is ignored, and nothing is refused for what it holds.
//
// Raw, as for the avatars: there is one file, and its size is then known
// before its first byte, which is what the quotas are checked against.
//
// The work runs in a task of its own: a client that leaves drops the handler,
// and what the upload reserved still has to be given back.
#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/attachments",
    tag = "Attachments",
    security(("access_token" = [])),
    request_body(
        content = Vec<u8>,
        content_type = "application/octet-stream",
        description = "The file as it is, 50 MiB at most. Not multipart; the request Content-Type is ignored.",
    ),
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("X-Filename" = String, Header, description = "Name of the file, percent-encoded UTF-8 as encodeURIComponent writes it; 255 characters at most once decoded"),
        ("Content-Length" = u64, Header, description = "Size of the file. Browsers set it"),
    ),
    responses(
        (status = 201, description = "Attached", body = AttachmentResponse),
        (status = 400, description = "size_mismatch: the body does not have the size it announced", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "Member of the workspace, but only as a viewer", body = SimpleErrorResponse),
        (status = 404, description = "No such workspace or challenge, or the caller may not know it exists", body = SimpleErrorResponse),
        (status = 408, description = "upload_stalled: nothing came for 30 seconds, or the file came too slowly", body = SimpleErrorResponse),
        (status = 409, description = "The workspace is archived", body = SimpleErrorResponse),
        (status = 411, description = "length_required: no Content-Length", body = SimpleErrorResponse),
        (status = 413, description = "attachment_too_large: over 50 MiB", body = SimpleErrorResponse),
        (status = 422, description = "invalid_filename; attachment_limit_reached: the challenge has as many files as it may", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited; too_many_transfers: the account has two uploads under way", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: too many uploads under way, or the rate limiter or the object store cannot be reached", body = SimpleErrorResponse),
        (status = 507, description = "workspace_quota_exceeded, instance_quota_exceeded, or storage_quota_exceeded when the object store itself is full", body = SimpleErrorResponse),
    )
)]
async fn upload_attachment(
    State(state): State<AppState>,
    // First, so that a refusal by anything below gives its place back.
    opening: Opening,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge_slug)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<AttachmentResponse>), AppError> {
    let new = NewAttachment {
        size: announced_size(&headers)?,
        filename: match headers.get(FILENAME_HEADER) {
            Some(name) => Filename::from_header(name.as_bytes()),
            None => Err(InvalidFilename),
        },
    };

    // Before the hourly limit, so that a file refused for want of a slot does
    // not count in it: an interface may well send ten at once.
    let slot = state.uploads.acquire(member.user_id).await?;

    let mut redis = state.redis.clone();
    match rate_limit_service::check_attachment_upload(&mut redis, member.user_id).await {
        Ok(RateLimitDecision::Allowed) => {}
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        // Fail closed, as for the avatars.
        Err(error) => {
            tracing::error!(error = %brief(&error), "attachment rate limiter unavailable");
            return Err(AppError::ServiceUnavailable);
        }
    }

    let (answer, answered) = oneshot::channel();
    let background = state.background.clone();
    background.spawn(async move {
        let (db, store) = (&state.db, &*state.storage);
        let received = async {
            let upload = attachment_service::begin_upload(
                db,
                state.config.attachments,
                member.workspace.id,
                member.user_id,
                &challenge_slug,
                new,
            )
            .await?;
            if answer.is_closed() {
                // The client left, or was told that this took too long.
                upload.give_up(db, store).await;
                return Ok(None);
            }
            drop(opening);
            upload
                .receive(db, store, body, Pace::DEFAULT)
                .await
                .map(Some)
        }
        .await;
        // Before the answer, or a client that sends its next file on it could
        // be refused for the one before.
        drop(slot);
        let _ = answer.send(received);
    });

    match answered.await {
        Ok(received) => {
            let attachment = received?.ok_or(AppError::ServiceUnavailable)?;
            Ok((StatusCode::CREATED, Json(attachment)))
        }
        // The task panicked, and the panic is in the logs.
        Err(_) => Err(AppError::Internal),
    }
}

/// Downloads a file.
///
/// Every request re-checks the caller's access: there is no link that outlives
/// it. The type is always `application/octet-stream`, whatever the file looks
/// like, and ranges are not supported.
//
// In the common router: the layers there end with the headers, once the access
// is checked and the object open. The body then has its own slot, which goes
// with the task that feeds it and not with this handler.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/attachments/{id}",
    tag = "Attachments",
    security(("access_token" = [])),
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("id" = Uuid, Path, description = "Id of the attachment"),
    ),
    responses(
        (status = 200, description = "The file, always as an attachment. A connection cut before Content-Length bytes means that the file did not come whole", content_type = "application/octet-stream", body = Vec<u8>),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "No such workspace, challenge or attachment, or the caller may not know it exists", body = SimpleErrorResponse),
        (status = 429, description = "too_many_transfers: the account has four downloads under way", body = SimpleErrorResponse),
        (status = 500, description = "internal_error: among others, the file is lost or damaged in the object store", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: too many downloads under way, or the object store cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn download_attachment(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Viewer>,
    Path((_slug, challenge_slug, id)): Path<(String, String, PathId)>,
) -> Result<Response, AppError> {
    let file = attachment_service::readable_attachment(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge_slug,
        id.0,
    )
    .await?;
    let disposition = file.content_disposition();

    let slot = state.downloads.acquire(member.user_id).await?;
    let (body, feed) = file.open(&state.storage, Pace::DEFAULT).await?;
    state.background.spawn(async move {
        let _slot = slot;
        feed.await;
    });

    let mut response = Response::new(Body::new(body));
    let headers = response.headers_mut();
    // Whatever the file is, a browser saves it and runs nothing of it: these
    // may be malware, and an HTML page among them would run on the origin of
    // the application. Each of the first four would do on its own.
    for (name, value) in [
        (header::CONTENT_TYPE, "application/octet-stream"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; sandbox",
        ),
        // Not for another site to load, signed in as the visitor.
        (
            header::HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
        // Kept by no cache, the browser's included: the next request checks
        // the access again.
        (header::CACHE_CONTROL, "private, no-store"),
        (header::ACCEPT_RANGES, "none"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(|_| AppError::Internal)?,
    );
    Ok(response)
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/attachments",
    tag = "Attachments",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The files of the challenge, the latest first; those still on their way are not there", body = [AttachmentResponse]),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
    )
)]
async fn list_attachments(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Viewer>,
    Path((_slug, challenge)): Path<(String, String)>,
) -> Result<Json<Vec<AttachmentResponse>>, AppError> {
    let files = attachment_service::list_attachments(
        &state.db,
        member.workspace.id,
        member.user_id,
        &challenge,
    )
    .await?;
    Ok(Json(files))
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/attachments/{id}",
    tag = "Attachments",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
        ("id" = Uuid, Path, description = "Id of the attachment"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 204, description = "File deleted. Its object goes at once, or later when the store does not answer"),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: neither who sent it, as a member still, nor an Admin", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found; attachment_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived", body = SimpleErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn delete_attachment(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge, id)): Path<(String, String, PathId)>,
) -> Result<StatusCode, AppError> {
    attachment_service::delete_attachment(
        &state.db,
        &state.storage,
        member.workspace.id,
        member.user_id,
        &challenge,
        id.0,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/storage",
    tag = "Attachments",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The space its files take, the most they may, and the most files one challenge may have", body = StorageResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it", body = SimpleErrorResponse),
    )
)]
async fn workspace_storage(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Viewer>,
) -> Result<Json<StorageResponse>, AppError> {
    let storage = attachment_service::storage(
        &state.db,
        state.config.attachments,
        member.workspace.id,
        member.user_id,
    )
    .await?;
    Ok(Json(storage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        Logs, TransferSlotsPair, add_team_member, app, app_with_background, app_with_config,
        app_with_transfers, config, cookie_for, create_challenge, create_team,
        create_team_workspace, create_user, db, request_as, set_window, suspend,
    };
    use axum::body::{Bytes, to_bytes};
    use axum::http::{Method, Request};
    use domain::dto::team::TeamRole;
    use domain::entities::{
        activity_log, challenge_attachments, challenge_notes, challenges, object_purge_queue,
        workspaces,
    };
    use sea_orm::sea_query::Expr;
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
        QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
    };
    use serde_json::{Value, json};
    use services::background::BackgroundTasks;
    use services::config::AttachmentQuotas;
    use services::storage_service::{Bucket, attachment_key};
    use services::transfer::{ChannelBody, channel_body};
    use services::transfer_slots::TransferSlots;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::task::JoinHandle;
    use tower::ServiceExt;
    use uuid::Uuid;

    struct World {
        workspace: workspaces::Model,
        challenge: challenges::Model,
        captain: Uuid,
        member: Uuid,
        viewer: Uuid,
        stranger: Uuid,
    }

    async fn world(db: &DatabaseConnection) -> World {
        let [captain, member, viewer, stranger] = [
            create_user(db).await,
            create_user(db).await,
            create_user(db).await,
            create_user(db).await,
        ];
        let team = create_team(db, captain).await;
        add_team_member(db, team, member, TeamRole::Member).await;
        add_team_member(db, team, viewer, TeamRole::Viewer).await;
        let workspace = create_team_workspace(db, team, "Files").await;
        let challenge = create_challenge(db, workspace.id).await;
        World {
            workspace,
            challenge,
            captain,
            member,
            viewer,
            stranger,
        }
    }

    impl World {
        fn path(&self) -> String {
            let (workspace, challenge) = (&self.workspace.slug, &self.challenge.slug);
            format!("/api/v1/workspaces/{workspace}/challenges/{challenge}/attachments")
        }

        fn upload(&self, user: Uuid, name: &str, size: u64, body: Body) -> Request<Body> {
            Request::post(self.path())
                .header("cookie", cookie_for(user))
                .header("content-length", size)
                .header(FILENAME_HEADER, name)
                .body(body)
                .expect("a request")
        }

        fn download(&self, user: Uuid, id: &str) -> Request<Body> {
            Request::get(format!("{}/{id}", self.path()))
                .header("cookie", cookie_for(user))
                .body(Body::empty())
                .expect("a request")
        }
    }

    async fn answer(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
        let response = app.clone().oneshot(request).await.expect("an answer");
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("readable");
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn send(
        app: &Router,
        w: &World,
        user: Uuid,
        content: &'static [u8],
    ) -> (StatusCode, Value) {
        let size = content.len() as u64;
        answer(app, w.upload(user, "chall.zip", size, Body::from(content))).await
    }

    /// Waits for `done`, which something behind the answer brings about.
    async fn until(what: &str, done: impl AsyncFn() -> bool) {
        let waiting = async {
            while !done().await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), waiting)
            .await
            .unwrap_or_else(|_| panic!("{what}"));
    }

    /// An upload whose client sent its headers and nothing more, once it holds
    /// its slot and its transfer started: the sender of its bytes, and what it
    /// will be answered.
    type Stalled = (
        tokio::sync::mpsc::Sender<Bytes>,
        JoinHandle<(StatusCode, Value)>,
    );

    async fn stalled_upload(app: &Router, w: &World, user: Uuid, size: u64) -> Stalled {
        let (bytes, body): (_, ChannelBody) = channel_body(size);
        // One byte, taken once the transfer runs.
        bytes.send(Bytes::from_static(b"x")).await.expect("room");
        let request = w.upload(user, "slow.bin", size, Body::new(body));
        let app = app.clone();
        let answered = tokio::spawn(async move { answer(&app, request).await });
        until("the transfer must start", async || {
            bytes.capacity() == 1 || answered.is_finished()
        })
        .await;
        (bytes, answered)
    }

    async fn reserved(db: &DatabaseConnection, workspace: Uuid) -> u64 {
        object_purge_queue::Entity::find()
            .filter(object_purge_queue::Column::Path.starts_with(workspace.to_string()))
            .filter(object_purge_queue::Column::ReservedBytes.is_not_null())
            .count(db)
            .await
            .expect("countable")
    }

    /// A file goes in and comes out as it was, under headers no browser runs
    /// anything from. The request's `Content-Type` changes nothing, and a
    /// range is not an error: the whole file answers it.
    #[tokio::test]
    async fn a_file_goes_in_and_comes_out_as_an_attachment() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let page = b"<html><script>alert(1)</script></html>";

        let mut request = w.upload(
            w.member,
            "%C3%A9t%C3%A9%22%0D%0AX-Evil%3A%201.html",
            page.len() as u64,
            Body::from(&page[..]),
        );
        request
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
        let (status, file) = answer(&app, request).await;
        assert_eq!(status, StatusCode::CREATED, "{file}");
        assert_eq!(file["filename"], "été\"__X-Evil: 1.html");
        assert_eq!(file["content_type"], "text/html");
        assert_eq!(file["size_bytes"], page.len());
        assert_eq!(file["uploader"]["user_id"], json!(w.member));
        let id = file["id"].as_str().expect("an id");

        let mut request = w.download(w.viewer, id);
        request
            .headers_mut()
            .insert(header::RANGE, HeaderValue::from_static("bytes=0-3"));
        let response = app.clone().oneshot(request).await.expect("an answer");
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        for (name, value) in [
            ("content-type", "application/octet-stream"),
            ("x-content-type-options", "nosniff"),
            ("content-security-policy", "default-src 'none'; sandbox"),
            ("cross-origin-resource-policy", "same-origin"),
            ("cache-control", "private, no-store"),
            ("accept-ranges", "none"),
            ("content-length", "38"),
        ] {
            assert_eq!(headers[name], value, "{name}");
        }
        let disposition = headers["content-disposition"].to_str().expect("ASCII");
        assert!(disposition.starts_with("attachment; filename=\""));
        assert!(!headers.contains_key("x-evil"));
        let body = to_bytes(response.into_body(), usize::MAX).await;
        assert_eq!(body.expect("whole"), &page[..]);
    }

    /// A browser on the origin of `CORS_ORIGIN` may send the name.
    #[tokio::test]
    async fn the_name_passes_cors() {
        let db = db().await;
        let request = Request::builder()
            .method(Method::OPTIONS)
            .uri("/api/v1/workspaces/w/challenges/c/attachments")
            .header("origin", config().cors_origin)
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", FILENAME_HEADER)
            .body(Body::empty())
            .expect("a request");
        let response = app(&db).await.oneshot(request).await.expect("an answer");
        let allowed = &response.headers()["access-control-allow-headers"];
        assert!(
            allowed.to_str().expect("ASCII").contains(FILENAME_HEADER),
            "{allowed:?}"
        );
    }

    /// 404 for whoever has no access, 403 for a viewer who sends, and a file
    /// is looked for on its challenge only.
    #[tokio::test]
    async fn access_is_checked_on_every_request() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let (_, file) = send(&app, &w, w.member, b"content").await;
        let id = file["id"].as_str().expect("an id");
        let missing = Uuid::now_v7().to_string();
        let mut other = world(&db).await;
        other.captain = w.captain;

        let anonymous = |method: &str, path: String| {
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-length", 0)
                .body(Body::empty())
                .expect("a request")
        };
        for (what, request, status, code) in [
            (
                "anonymous upload",
                anonymous("POST", w.path()),
                401,
                "unauthorized",
            ),
            (
                "anonymous download",
                anonymous("GET", format!("{}/{id}", w.path())),
                401,
                "unauthorized",
            ),
            (
                "a stranger sends",
                w.upload(w.stranger, "a", 1, Body::from("x")),
                404,
                "workspace_not_found",
            ),
            (
                "a stranger reads",
                w.download(w.stranger, id),
                404,
                "workspace_not_found",
            ),
            (
                "a viewer sends",
                w.upload(w.viewer, "a", 1, Body::from("x")),
                403,
                "insufficient_role",
            ),
            (
                "an unknown file",
                w.download(w.viewer, &missing),
                404,
                "attachment_not_found",
            ),
            (
                "a file of another workspace",
                other.download(w.captain, id),
                404,
                "workspace_not_found",
            ),
        ] {
            let (got, body) = answer(&app, request).await;
            assert_eq!(
                (got.as_u16(), &body["error"]),
                (status, &json!(code)),
                "{what}"
            );
        }

        let elsewhere = World {
            challenge: create_challenge(&db, w.workspace.id).await,
            ..w
        };
        let (status, body) = answer(&app, elsewhere.download(elsewhere.member, id)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "attachment_not_found");

        let gone = World {
            challenge: challenges::Model {
                slug: "no-such-challenge".to_owned(),
                ..elsewhere.challenge
            },
            ..elsewhere
        };
        let (status, body) = send(&app, &gone, gone.member, b"x").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "challenge_not_found");
    }

    /// Each refusal has its status and its code, and leaves no slot taken and
    /// nothing reserved.
    #[tokio::test]
    async fn a_refusal_says_why() {
        let db = db().await;
        let quotas = |files_per_challenge, workspace_bytes, instance_bytes| AttachmentQuotas {
            files_per_challenge,
            workspace_bytes,
            instance_bytes,
        };
        let roomy = quotas(50, 1 << 30, i64::MAX);
        let max = attachment_service::MAX_BYTES;
        let short = || Body::from("four");
        for (what, quotas, name, size, status, code) in [
            ("no size", roomy, Some("a"), None, 411, "length_required"),
            ("no name", roomy, None, Some(4), 422, "invalid_filename"),
            (
                "a bad name",
                roomy,
                Some("%FF"),
                Some(4),
                422,
                "invalid_filename",
            ),
            (
                "one byte too many",
                roomy,
                Some("a"),
                Some(max + 1),
                413,
                "attachment_too_large",
            ),
            (
                "more than announced",
                roomy,
                Some("a"),
                Some(3),
                400,
                "size_mismatch",
            ),
            (
                "less than announced",
                roomy,
                Some("a"),
                Some(5),
                400,
                "size_mismatch",
            ),
            (
                "files",
                quotas(0, 1 << 30, i64::MAX),
                Some("a"),
                Some(4),
                422,
                "attachment_limit_reached",
            ),
            (
                "workspace",
                quotas(50, 3, i64::MAX),
                Some("a"),
                Some(4),
                507,
                "workspace_quota_exceeded",
            ),
            (
                "instance",
                quotas(50, 1 << 30, 3),
                Some("a"),
                Some(4),
                507,
                "instance_quota_exceeded",
            ),
        ] {
            let w = world(&db).await;
            let slots = TransferSlotsPair::default();
            let mut config = config();
            config.attachments = quotas;
            let app = app_with_transfers(&db, config, BackgroundTasks::new(), slots).await;

            let mut request = Request::post(w.path()).header("cookie", cookie_for(w.member));
            if let Some(name) = name {
                request = request.header(FILENAME_HEADER, name);
            }
            if let Some(size) = size {
                request = request.header("content-length", size);
            }
            let (got, body) = answer(&app, request.body(short()).expect("a request")).await;
            assert_eq!(
                (got.as_u16(), &body["error"]),
                (status, &json!(code)),
                "{what}"
            );
            assert_eq!(slots.uploads.held_by(w.member), 0, "{what}");
            assert_eq!(slots.uploads.free(), 8, "{what}");
            assert_eq!(reserved(&db, w.workspace.id).await, 0, "{what}");
        }

        let w = world(&db).await;
        workspaces::Entity::update_many()
            .col_expr(workspaces::Column::Archived, Expr::value(true))
            .filter(workspaces::Column::Id.eq(w.workspace.id))
            .exec(&db)
            .await
            .expect("archived");
        let (status, _) = send(&app(&db).await, &w, w.member, b"x").await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    /// Past 60 in an hour the account is told when to come back. A file refused
    /// for want of a slot does not count. When the count cannot be read, the
    /// file is refused.
    #[tokio::test]
    async fn uploads_are_limited_by_the_hour() {
        let db = db().await;
        let w = world(&db).await;
        let slots = TransferSlotsPair::default();
        let app = app_with_transfers(&db, config(), BackgroundTasks::new(), slots).await;
        let held = [
            slots.uploads.acquire(w.member).await.expect("free"),
            slots.uploads.acquire(w.member).await.expect("free"),
        ];
        for _ in 0..5 {
            let (status, body) = send(&app, &w, w.member, b"x").await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(body["error"], "too_many_transfers");
        }
        drop(held);
        // Refused by the service, so nothing is stored; counted all the same.
        for turn in 0..60 {
            let request = w.upload(w.member, "", 1, Body::from("x"));
            let (status, _) = answer(&app, request).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{turn}");
        }
        let (status, body) = send(&app, &w, w.member, b"x").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body["error"], "rate_limited");
        let (status, _) = send(&app, &w, w.captain, b"x").await;
        assert_eq!(status, StatusCode::CREATED, "another account");

        // A limiter that answers with an error, here for want of a number.
        let key = format!("ratelimit:attachment:hourly:user:{}", w.captain);
        set_window(&key, "broken").await;
        let (status, body) = send(&app, &w, w.captain, b"x").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "service_unavailable");
    }

    /// The gate let the request in minutes ago, and its cache still says that
    /// the account may act: once the file is there, the account's row decides,
    /// with the gate's own answer.
    #[tokio::test]
    async fn an_account_suspended_while_its_file_comes_gets_the_answer_of_the_gate() {
        let db = db().await;
        let w = world(&db).await;
        let app = app(&db).await;
        let (bytes, answered) = stalled_upload(&app, &w, w.member, 4).await;
        suspend(&db, w.member, true).await;

        bytes.send(Bytes::from_static(b"xyz")).await.expect("read");
        let (status, body) = answered.await.expect("no panic");
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, json!({ "error": "invalid_credentials" }));
        let recorded = challenge_attachments::Entity::find()
            .filter(challenge_attachments::Column::WorkspaceId.eq(w.workspace.id))
            .count(&db)
            .await
            .expect("countable");
        assert_eq!(recorded, 0);
        until("the room comes back", async || {
            reserved(&db, w.workspace.id).await == 0
        })
        .await;

        // The control: the cache, which nothing told, still lets them in.
        let uri = format!("/api/v1/workspaces/{}", w.workspace.slug);
        let (status, _) = request_as(&app, "GET", &uri, Some(w.member), None).await;
        assert_eq!(status, StatusCode::OK);
    }

    /// Panics on its second read, as a bug somewhere under a transfer would.
    struct Broken(bool);

    impl axum::body::HttpBody for Broken {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<services::transfer::Frame<Bytes>, Self::Error>>> {
            assert!(!std::mem::replace(&mut self.0, true), "a bug in a body");
            Poll::Ready(Some(Ok(services::transfer::Frame::data(
                Bytes::from_static(b"x"),
            ))))
        }
    }

    /// Two uploads for one account, and a third refused at once while another
    /// account goes on. Each way an upload can end gives its place back, and
    /// what it reserved, but for a panic, whose reservation waits for the
    /// retry pass.
    #[tokio::test]
    async fn an_upload_gives_its_place_back_however_it_ends() {
        let db = db().await;
        let w = world(&db).await;
        let slots = TransferSlotsPair::default();
        let app = app_with_transfers(&db, config(), BackgroundTasks::new(), slots).await;
        let _other = stalled_upload(&app, &w, w.member, 4).await;

        for how in ["well", "cut", "gone", "error", "panic"] {
            if how == "panic" {
                let request = w.upload(w.member, "a", 9, Body::new(Broken(false)));
                let (status, body) = answer(&app, request).await;
                assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
                assert_eq!(body["error"], "internal_error");
            } else {
                let (bytes, answered) = stalled_upload(&app, &w, w.member, 4).await;
                assert_eq!(slots.uploads.held_by(w.member), 2, "{how}");
                let (status, body) = send(&app, &w, w.member, b"x").await;
                assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{how}");
                assert_eq!(body["error"], "too_many_transfers");
                let (status, _) = send(&app, &w, w.captain, b"x").await;
                assert_eq!(status, StatusCode::CREATED, "another account");

                let status = match how {
                    "well" => {
                        bytes.send(Bytes::from_static(b"abc")).await.expect("read");
                        answered.await.expect("no panic").0
                    }
                    // The connection breaks: hyper fails the body.
                    "cut" => {
                        drop(bytes);
                        answered.await.expect("no panic").0
                    }
                    // The same, and the handler goes with it. The place stays
                    // with the task, which still has to clean up.
                    "gone" => {
                        answered.abort();
                        let _ = answered.await;
                        assert_eq!(slots.uploads.held_by(w.member), 2);
                        drop(bytes);
                        StatusCode::BAD_REQUEST
                    }
                    _ => {
                        bytes
                            .send(Bytes::from_static(b"abcde"))
                            .await
                            .expect("read");
                        answered.await.expect("no panic").0
                    }
                };
                let expected = if how == "well" { 201 } else { 400 };
                assert_eq!(status.as_u16(), expected, "{how}");
            }
            until(&format!("{how}: its place must come back"), async || {
                slots.uploads.held_by(w.member) == 1 && slots.uploads.free() == 7
            })
            .await;
            let left = if how == "panic" { 2 } else { 1 };
            until(&format!("{how}: its bytes must come back"), async || {
                reserved(&db, w.workspace.id).await == left
            })
            .await;
        }
    }

    /// The same for a download, of which an account may have four. Its place
    /// goes with the body: it outlives the handler, and comes back once the
    /// client has it all, leaves, or never wanted it.
    #[tokio::test]
    async fn a_download_gives_its_place_back_however_it_ends() {
        let db = db().await;
        let w = world(&db).await;
        let slots = TransferSlotsPair::default();
        let background = BackgroundTasks::new();
        let app = app_with_transfers(&db, config(), background.clone(), slots).await;
        // More than the buffers between the store and the client hold.
        let content: &'static [u8] = vec![7; 8 << 20].leak();
        let (status, file) = send(&app, &w, w.member, content).await;
        assert_eq!(status, StatusCode::CREATED);
        let id = file["id"].as_str().expect("an id").to_owned();
        let start = async || {
            let response = app.clone().oneshot(w.download(w.viewer, &id)).await;
            let response = response.expect("an answer");
            assert_eq!(response.status(), StatusCode::OK);
            response.into_body()
        };

        let mut under_way = Vec::new();
        for _ in 0..4 {
            under_way.push(start().await);
        }
        assert_eq!(slots.downloads.held_by(w.viewer), 4);
        assert_eq!(
            background.running(),
            4,
            "a stop of the server waits for them"
        );
        let (status, body) = answer(&app, w.download(w.viewer, &id)).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body["error"], "too_many_transfers");
        let (status, _) = answer(&app, w.download(w.member, &id)).await;
        assert_eq!(status, StatusCode::OK, "another account");

        let mut left = 4;
        for how in ["read", "left"] {
            let body = under_way.pop().expect("one more");
            if how == "read" {
                let read = to_bytes(body, usize::MAX).await.expect("whole");
                assert!(read == content);
            } else {
                drop(body);
            }
            left -= 1;
            until(&format!("{how}: its place must come back"), async || {
                slots.downloads.held_by(w.viewer) == left
            })
            .await;
        }

        let mut head = w.download(w.viewer, &id);
        *head.method_mut() = Method::HEAD;
        let response = app.clone().oneshot(head).await.expect("an answer");
        assert_eq!(response.headers()["content-length"], "8388608");
        until("HEAD: its place must come back", async || {
            slots.downloads.held_by(w.viewer) == left
        })
        .await;

        // The object is gone: refused before a byte, with the slot in hand.
        let file_id: Uuid = id.parse().expect("an id");
        let key = attachment_key(w.workspace.id, w.challenge.id, file_id);
        crate::test_support::store()
            .delete(Bucket::Attachments, &key)
            .await
            .expect("deleted");
        let (status, body) = answer(&app, w.download(w.viewer, &id)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"], "internal_error");
        assert_eq!(slots.downloads.held_by(w.viewer), left);
    }

    /// A server that stops in the middle of transfers, both sides still there:
    /// its tasks are dropped where they are, and their places with them.
    #[test]
    fn a_stop_gives_every_place_back() {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let slots = TransferSlotsPair::default();
        let (user, _under_way) = runtime.block_on(async {
            let db = db().await;
            let w = world(&db).await;
            let app = app_with_transfers(&db, config(), BackgroundTasks::new(), slots).await;
            let content: &'static [u8] = vec![7; 8 << 20].leak();
            let (_, file) = send(&app, &w, w.member, content).await;
            let id = file["id"].as_str().expect("an id");
            let upload = stalled_upload(&app, &w, w.member, 4).await;
            let download = app.oneshot(w.download(w.member, id)).await;
            (w.member, (upload, download.expect("an answer")))
        });
        assert_eq!(slots.uploads.held_by(user), 1);
        assert_eq!(slots.downloads.held_by(user), 1);

        runtime.shutdown_timeout(Duration::from_secs(5));
        assert_eq!((slots.uploads.held_by(user), slots.uploads.free()), (0, 8));
        assert_eq!(
            (slots.downloads.held_by(user), slots.downloads.free()),
            (0, 16)
        );
    }

    /// With all of the process's slots taken, a transfer is refused after the
    /// wait, before anything is reserved.
    #[tokio::test]
    async fn a_busy_process_refuses() {
        let db = db().await;
        let w = world(&db).await;
        let one = || -> &'static TransferSlots {
            Box::leak(Box::new(TransferSlots::new(
                1,
                1,
                Duration::from_millis(50),
            )))
        };
        let slots = TransferSlotsPair {
            uploads: one(),
            downloads: one(),
            ..Default::default()
        };
        let app = app_with_transfers(&db, config(), BackgroundTasks::new(), slots).await;
        let (_, file) = send(&app, &w, w.member, b"content").await;
        let id = file["id"].as_str().expect("an id");
        let _up = slots.uploads.acquire(w.captain).await.expect("free");
        let _down = slots.downloads.acquire(w.captain).await.expect("free");
        for request in [
            w.upload(w.member, "a", 1, Body::from("x")),
            w.download(w.member, id),
        ] {
            let (status, body) = answer(&app, request).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(body["error"], "service_unavailable");
        }
        assert_eq!(reserved(&db, w.workspace.id).await, 0);
    }

    /// Four requests at a time for this router. What comes before the bytes of
    /// a file takes one of the four places; the bytes take none, either way.
    #[tokio::test]
    async fn only_the_transfer_leaves_the_count_of_requests() {
        let db = db().await;
        let w = world(&db).await;
        let mut config = config();
        config.database_max_connections = 1;
        let app = app_with_background(&db, config, BackgroundTasks::new()).await;
        let health = async || {
            let answered = request_as(&app, "GET", "/api/v1/health", None, None);
            let answered = tokio::time::timeout(Duration::from_millis(500), answered).await;
            answered.is_ok_and(|(status, _)| status == StatusCode::OK)
        };
        let content: &'static [u8] = vec![7; 8 << 20].leak();
        let (_, file) = send(&app, &w, w.member, content).await;
        let id = file["id"].as_str().expect("an id");

        // Eight transfers under way.
        let mut uploads = Vec::new();
        let mut downloads = Vec::new();
        for user in [w.member, w.captain] {
            for _ in 0..2 {
                uploads.push(stalled_upload(&app, &w, user, 4).await);
                let response = app.clone().oneshot(w.download(user, id)).await;
                downloads.push(response.expect("an answer"));
            }
        }
        assert!(downloads.iter().all(|d| d.status() == StatusCode::OK));
        assert!(uploads.iter().all(|(_, answered)| !answered.is_finished()));
        assert!(health().await, "the transfers must not take a place");
        for (bytes, answered) in uploads {
            bytes.send(Bytes::from_static(b"abc")).await.expect("read");
            assert_eq!(answered.await.expect("no panic").0, StatusCode::CREATED);
        }

        // Four openings, held on the lock of the challenge.
        let holding = db.begin().await.expect("a transaction");
        challenges::Entity::find_by_id(w.challenge.id)
            .lock_exclusive()
            .one(&holding)
            .await
            .expect("locked");
        let mut openings = Vec::new();
        for user in [w.member, w.member, w.captain, w.captain] {
            let (app, request) = (app.clone(), w.upload(user, "a", 1, Body::from("x")));
            openings.push(tokio::spawn(async move { answer(&app, request).await }));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!health().await, "the openings must take the four places");
        holding.commit().await.expect("released");
        for opening in openings {
            assert_eq!(opening.await.expect("no panic").0, StatusCode::CREATED);
        }
        assert!(health().await);
    }

    /// A client that left while its upload was still waiting for its rights
    /// leaves nothing behind.
    #[tokio::test]
    async fn an_upload_abandoned_before_its_first_byte_reserves_nothing() {
        let db = db().await;
        let w = world(&db).await;
        let slots = TransferSlotsPair::default();
        let background = BackgroundTasks::new();
        let app = app_with_transfers(&db, config(), background.clone(), slots).await;
        let holding = db.begin().await.expect("a transaction");
        challenges::Entity::find_by_id(w.challenge.id)
            .lock_exclusive()
            .one(&holding)
            .await
            .expect("locked");
        let request = w.upload(w.member, "a", 1, Body::from("x"));
        let sent = tokio::spawn({
            let app = app.clone();
            async move { answer(&app, request).await }
        });
        until("it must reach its task", async || background.running() == 1).await;
        sent.abort();
        let _ = sent.await;
        holding.commit().await.expect("released");
        until("the task must end", async || background.running() == 0).await;

        assert_eq!(reserved(&db, w.workspace.id).await, 0);
        assert_eq!(slots.uploads.free(), 8);
        let files = challenge_attachments::Entity::find()
            .filter(challenge_attachments::Column::WorkspaceId.eq(w.workspace.id))
            .count(&db)
            .await
            .expect("countable");
        assert_eq!(files, 0, "nobody was there to be told of it");
    }

    /// Serves `app` on a port of its own.
    async fn served(app: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        });
        address
    }

    /// A client refused in the middle of a large file reads why. Without the
    /// reading of the rest, the connection is reset under it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refusal_reaches_a_client_that_is_still_sending() {
        let db = db().await;
        let w = world(&db).await;
        let address = served(app(&db).await).await;
        let size = 20 << 20;
        let head = format!(
            "POST {} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\ncookie: {}\r\n\
             content-length: {size}\r\n{FILENAME_HEADER}: a\r\n\r\n",
            w.path(),
            cookie_for(w.viewer)
        );
        let clients: Vec<_> = (0..20)
            .map(|_| {
                let head = head.clone();
                tokio::spawn(async move {
                    let mut stream = tokio::net::TcpStream::connect(address).await?;
                    stream.write_all(head.as_bytes()).await?;
                    let chunk = vec![0; 1 << 16];
                    for _ in 0..size / chunk.len() {
                        stream.write_all(&chunk).await?;
                    }
                    let mut answer = String::new();
                    stream.read_to_string(&mut answer).await?;
                    std::io::Result::Ok(answer)
                })
            })
            .collect();
        for client in clients {
            let answer = client.await.expect("no panic").expect("not reset");
            assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
            assert!(answer.contains("insufficient_role"), "{answer}");
        }
    }

    /// Nothing of a file in what the routes log or answer in error: its name
    /// in the clear or encoded, nor its content.
    #[tokio::test]
    async fn neither_name_nor_content_is_logged() {
        let logs = Logs::capture();
        tracing::info!("the control line");
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let mut said = String::new();
        let mut id = String::new();
        for (user, size) in [
            (w.member, 11),
            (w.member, 12),
            (w.member, 10),
            (w.viewer, 11),
            (w.stranger, 11),
            (w.member, attachment_service::MAX_BYTES + 1),
        ] {
            let request = w.upload(user, "s%C3%A9cr3t-n4me", size, Body::from("c0ntent-0f1"));
            let (status, body) = answer(&app, request).await;
            if status == StatusCode::CREATED {
                id = body["id"].as_str().expect("an id").to_owned();
            } else {
                said.push_str(&body.to_string());
            }
        }
        let response = app.clone().oneshot(w.download(w.viewer, &id)).await;
        to_bytes(response.expect("an answer").into_body(), usize::MAX)
            .await
            .expect("whole");
        let file: Uuid = id.parse().expect("an id");
        let key = attachment_key(w.workspace.id, w.challenge.id, file);
        crate::test_support::store()
            .delete(Bucket::Attachments, &key)
            .await
            .expect("deleted");
        said.push_str(&answer(&app, w.download(w.viewer, &id)).await.1.to_string());

        let logs = logs.text();
        assert!(logs.contains("the control line"), "the capture works");
        assert!(logs.contains("lost or damaged"), "so do its tasks");
        for text in [&logs, &said] {
            for secret in ["cr3t-n4me", "c0ntent"] {
                assert!(!text.contains(secret), "{secret} in {text}");
            }
        }
    }

    /// The client checks the limits before it sends a file: they are those of
    /// this instance, not the defaults.
    #[tokio::test]
    async fn the_storage_gives_the_limits_of_the_instance() {
        let db = db().await;
        let w = world(&db).await;
        let mut config = config();
        config.attachments = AttachmentQuotas {
            files_per_challenge: 7,
            workspace_bytes: 1234,
            ..AttachmentQuotas::default()
        };
        let app = app_with_config(&db, config).await;
        let uri = format!("/api/v1/workspaces/{}/storage", w.workspace.slug);
        let (status, answer) = request_as(&app, "GET", &uri, Some(w.viewer), None).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            answer,
            json!({ "used_bytes": 0, "limit_bytes": 1234, "files_per_challenge": 7 })
        );
    }

    /// `app`, whose object store does not answer.
    async fn app_without_a_store(db: &DatabaseConnection) -> Router {
        let mut config = config();
        // Nothing listens on the discard port.
        config.storage.endpoint = Some("http://127.0.0.1:9".to_owned());
        app_with_config(db, config).await
    }

    impl World {
        /// The uri of the challenge itself.
        fn challenge(&self) -> String {
            self.path().replace("/attachments", "")
        }

        async fn used(&self, app: &Router) -> Value {
            let uri = format!("/api/v1/workspaces/{}/storage", self.workspace.slug);
            let (status, answer) = request_as(app, "GET", &uri, Some(self.viewer), None).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(
                answer["limit_bytes"],
                json!(AttachmentQuotas::default().workspace_bytes)
            );
            answer["used_bytes"].clone()
        }

        /// The names in the list, the latest first.
        async fn listed(&self, app: &Router) -> Vec<Value> {
            let (status, list) =
                request_as(app, "GET", &self.path(), Some(self.viewer), None).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            list.as_array().expect("a list").clone()
        }

        /// The kinds of the lines of the feed, in their order.
        async fn feed(&self, db: &DatabaseConnection) -> Vec<String> {
            activity_log::Entity::find()
                .filter(activity_log::Column::WorkspaceId.eq(self.workspace.id))
                .order_by_asc(activity_log::Column::Id)
                .all(db)
                .await
                .expect("the feed must load")
                .into_iter()
                .map(|line| line.r#type)
                .collect()
        }
    }

    async fn stored(w: &World, id: &str) -> bool {
        let id = id.parse().expect("an id");
        let key = attachment_key(w.workspace.id, w.challenge.id, id);
        crate::test_support::store()
            .get(Bucket::Attachments, &key, 1024)
            .await
            .is_ok()
    }

    async fn queued(db: &DatabaseConnection, w: &World) -> u64 {
        object_purge_queue::Entity::find()
            .filter(object_purge_queue::Column::Path.starts_with(w.workspace.id.to_string()))
            .count(db)
            .await
            .expect("countable")
    }

    fn id_of(file: &Value) -> String {
        file["id"].as_str().expect("an id").to_owned()
    }

    /// A deletion takes the row, the object and the space, and says so in the
    /// feed: by who sent the file, or by an Admin.
    #[tokio::test]
    async fn a_file_is_listed_then_deleted() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        assert_eq!(w.used(&app).await, 0);
        let mut ids = Vec::new();
        for content in [&b"first"[..], b"second!"] {
            let (status, file) = send(&app, &w, w.member, content).await;
            assert_eq!(status, StatusCode::CREATED, "{file}");
            ids.push(id_of(&file));
        }
        let list = w.listed(&app).await;
        assert_eq!(list.iter().map(id_of).rev().collect::<Vec<_>>(), ids);
        assert_eq!(list[0]["filename"], "chall.zip");
        assert_eq!(list[0]["size_bytes"], 7);
        assert_eq!(list[0]["uploader"]["user_id"], json!(w.member));
        assert_eq!(w.used(&app).await, 12);

        for (id, who, left) in [(&ids[0], w.member, 7), (&ids[1], w.captain, 0)] {
            let uri = format!("{}/{id}", w.path());
            assert!(stored(&w, id).await);
            let (status, _) = request_as(&app, "DELETE", &uri, Some(who), None).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert!(!stored(&w, id).await, "the object goes too");
            assert_eq!(w.used(&app).await, left);
            for method in ["GET", "DELETE"] {
                let (status, gone) = request_as(&app, method, &uri, Some(who), None).await;
                assert_eq!(status, StatusCode::NOT_FOUND);
                assert_eq!(gone, json!({ "error": "attachment_not_found" }));
            }
        }
        assert!(w.listed(&app).await.is_empty());
        assert_eq!(queued(&db, &w).await, 0);
        assert_eq!(
            w.feed(&db).await,
            [
                "attachment.added",
                "attachment.added",
                "attachment.deleted",
                "attachment.deleted"
            ]
        );
    }

    /// A file of another challenge, one nobody has, and an id that is none:
    /// one answer, byte for byte, and the file stays.
    #[tokio::test]
    async fn a_file_is_deleted_from_its_own_challenge_only() {
        let db = db().await;
        let app = app(&db).await;
        let (w, elsewhere) = (world(&db).await, world(&db).await);
        let (_, foreign) = send(&app, &elsewhere, elsewhere.member, b"foreign").await;
        let sibling = create_challenge(&db, w.workspace.id).await;
        let (_, own) = send(&app, &w, w.member, b"own").await;
        let beside = w.path().replace(&w.challenge.slug, &sibling.slug);
        let (status, list) = request_as(&app, "GET", &beside, Some(w.captain), None).await;
        assert_eq!((status, list), (StatusCode::OK, json!([])));

        let ask = |uri: String| {
            let request = Request::delete(uri)
                .header("cookie", cookie_for(w.captain))
                .body(Body::empty())
                .expect("a request");
            let app = app.clone();
            async move {
                let mut response = app.oneshot(request).await.expect("an answer");
                response.headers_mut().remove("x-request-id");
                let head = format!("{} {:?}", response.status(), response.headers());
                (
                    head,
                    to_bytes(response.into_body(), 1024).await.expect("a body"),
                )
            }
        };
        let unknown = ask(format!("{}/{}", w.path(), Uuid::now_v7())).await;
        assert!(unknown.0.starts_with("404"), "{}", unknown.0);
        for uri in [
            format!("{}/{}", w.path(), id_of(&foreign)),
            format!("{beside}/{}", id_of(&own)),
            format!("{}/nonsense", w.path()),
        ] {
            assert_eq!(ask(uri.clone()).await, unknown, "{uri}");
        }
        assert_eq!(w.listed(&app).await.len(), 1);
        assert_eq!(elsewhere.listed(&app).await.len(), 1);
    }

    /// Who created a challenge deletes it while everything on it is theirs.
    /// What someone else left there, their account gone or not, is for an
    /// Admin to delete, who can always.
    #[tokio::test]
    async fn a_creator_does_not_delete_what_others_left() {
        let db = db().await;
        let app = app(&db).await;
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Left {
            Nothing,
            Own,
            Note(bool),
            File(bool),
            Solve(bool),
            /// The account of the creator is gone.
            Orphan,
        }
        for (left, code) in [
            (Left::Nothing, None),
            (Left::Own, None),
            (Left::Note(false), Some("challenge_has_others_notes")),
            (Left::Note(true), Some("challenge_has_others_notes")),
            (Left::File(false), Some("challenge_has_others_attachments")),
            (Left::File(true), Some("challenge_has_others_attachments")),
            (Left::Solve(false), Some("challenge_solved_by_other")),
            (Left::Solve(true), Some("challenge_solved_by_other")),
            (Left::Orphan, Some("insufficient_role")),
        ] {
            let w = world(&db).await;
            let creator = (left != Left::Orphan).then_some(w.member);
            let (who, gone) = match left {
                Left::Note(gone) | Left::File(gone) | Left::Solve(gone) => (w.captain, gone),
                _ => (w.member, false),
            };
            let author = (!gone).then_some(who);
            let own = left == Left::Own;
            if own || matches!(left, Left::Note(_)) {
                challenge_notes::ActiveModel {
                    challenge_id: Set(w.challenge.id),
                    author_id: Set(author),
                    kind: Set("other".to_owned()),
                    title: Set("x".to_owned()),
                    body: Set(String::new()),
                    revision: Set(1),
                    ..Default::default()
                }
                .insert(&db)
                .await
                .expect("the note must insert");
            }
            let mut file = None;
            if own || matches!(left, Left::File(_)) {
                let (status, sent) = send(&app, &w, who, b"content").await;
                assert_eq!(status, StatusCode::CREATED, "{sent}");
                if gone {
                    challenge_attachments::ActiveModel {
                        id: Set(id_of(&sent).parse().expect("an id")),
                        uploader_id: Set(None),
                        ..Default::default()
                    }
                    .update(&db)
                    .await
                    .expect("the sender must go");
                    assert_eq!(w.listed(&app).await[0]["uploader"], Value::Null);
                }
                file = Some(id_of(&sent));
                if who == w.captain {
                    let uri = format!("{}/{}", w.path(), id_of(&sent));
                    let (status, answer) =
                        request_as(&app, "DELETE", &uri, Some(w.member), None).await;
                    assert_eq!(status, StatusCode::FORBIDDEN, "{left:?}");
                    assert_eq!(answer, json!({ "error": "insufficient_role" }));
                }
            }
            let mut challenge = challenges::ActiveModel {
                id: Set(w.challenge.id),
                created_by: Set(creator),
                ..Default::default()
            };
            if own || matches!(left, Left::Solve(_)) {
                challenge.status = Set("solved".to_owned());
                challenge.solved_by = Set(author);
                challenge.solved_at = Set(Some(chrono::Utc::now().into()));
            }
            challenge
                .update(&db)
                .await
                .expect("the challenge must be written");

            let uri = w.challenge();
            let (status, answer) = request_as(&app, "DELETE", &uri, Some(w.member), None).await;
            if let Some(code) = code {
                assert_eq!(status, StatusCode::FORBIDDEN, "{left:?}: {answer}");
                assert_eq!(answer, json!({ "error": code }), "{left:?}");
                if let Some(file) = &file {
                    assert!(stored(&w, file).await);
                }
                let (status, _) = request_as(&app, "DELETE", &uri, Some(w.captain), None).await;
                assert_eq!(status, StatusCode::NO_CONTENT, "{left:?} by an Admin");
            } else {
                assert_eq!(status, StatusCode::NO_CONTENT, "{left:?}: {answer}");
            }

            let (status, _) = request_as(&app, "GET", &uri, Some(w.captain), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{left:?}");
            if let Some(file) = &file {
                assert!(!stored(&w, file).await, "{left:?}: the objects go too");
            }
            let notes = challenge_notes::Entity::find()
                .filter(challenge_notes::Column::ChallengeId.eq(w.challenge.id))
                .count(&db)
                .await;
            assert_eq!(notes.expect("countable"), 0);
            assert_eq!(w.used(&app).await, 0);
            assert_eq!(queued(&db, &w).await, 0);
            assert_eq!(
                w.feed(&db).await.last().map(String::as_str),
                Some("challenge.deleted")
            );
        }
    }

    /// Two deletions of one thing at once: one did it, and one finds nothing.
    #[tokio::test]
    async fn of_two_deletions_at_once_one_finds_nothing() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        for _ in 0..5 {
            let (_, file) = send(&app, &w, w.member, b"content").await;
            let one = format!("{}/{}", w.path(), id_of(&file));
            let challenge = create_challenge(&db, w.workspace.id).await;
            let other = w.challenge().replace(&w.challenge.slug, &challenge.slug);
            for uri in [one, other] {
                let (a, b) = tokio::join!(
                    request_as(&app, "DELETE", &uri, Some(w.captain), None),
                    request_as(&app, "DELETE", &uri, Some(w.captain), None),
                );
                let mut statuses = [a.0.as_u16(), b.0.as_u16()];
                statuses.sort_unstable();
                assert_eq!(statuses, [204, 404], "{uri}");
            }
        }
        let feed = w.feed(&db).await;
        let count = |kind: &str| feed.iter().filter(|line| *line == kind).count();
        assert_eq!(count("attachment.deleted"), 5);
        assert_eq!(count("challenge.deleted"), 5);
    }

    /// A file on its way is in no list, though its space is taken. Its
    /// challenge can go meanwhile: the upload then ends in a 404, and leaves
    /// nothing.
    #[tokio::test]
    async fn a_challenge_deleted_during_an_upload_takes_it_along() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let (bytes, answered) = stalled_upload(&app, &w, w.member, 100).await;
        assert!(w.listed(&app).await.is_empty());
        assert_eq!(w.used(&app).await, 100);

        let (status, _) = request_as(&app, "DELETE", &w.challenge(), Some(w.captain), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        bytes
            .send(Bytes::from_static(&[b'x'; 99]))
            .await
            .expect("room");
        let (status, answer) = answered.await.expect("no panic");
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(answer, json!({ "error": "challenge_not_found" }));
        until("nothing must be left", async || {
            reserved(&db, w.workspace.id).await == 0
        })
        .await;
        assert_eq!(w.used(&app).await, 0);
    }

    /// The store down, files are still listed and deleted: their objects wait
    /// in the queue.
    #[tokio::test]
    async fn a_deletion_does_not_need_the_store() {
        let db = db().await;
        let (app, down) = (app(&db).await, app_without_a_store(&db).await);
        let w = world(&db).await;
        let mut ids = Vec::new();
        for _ in 0..2 {
            ids.push(id_of(&send(&app, &w, w.member, b"content").await.1));
        }
        assert_eq!(w.listed(&down).await.len(), 2);

        let one = format!("{}/{}", w.path(), ids[0]);
        for (uri, waiting) in [(one, 1), (w.challenge(), 2)] {
            let (status, answer) = request_as(&down, "DELETE", &uri, Some(w.captain), None).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
            assert_eq!(queued(&db, &w).await, waiting, "{uri}");
        }
        // Still there, for the pass that will empty the queue.
        for id in &ids {
            assert!(stored(&w, id).await);
        }
        assert_eq!(w.used(&app).await, 0);
    }
}

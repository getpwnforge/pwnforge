// backend/crates/api/src/routes/flags.rs
//
// A flag goes in with a solve or a correction, and comes out of a reveal
// alone. No `validate()` here: see `routes/challenges.rs`.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderValue, header},
    middleware::map_response,
    response::Response,
    routing::{get, patch, post},
};
use sea_orm::prelude::IpNetwork;

use crate::middleware::workspace::{WorkspaceMember, role};
use crate::middleware::{client_ip::ClientIp, json::JsonBody, query::QueryParams};
use crate::routes::enforce_limit;
use crate::{error::AppError, state::AppState};
use domain::dto::challenge::{ChallengeResponse, SetFlagInput, SolveInput};
use domain::dto::error_responses::{SimpleErrorResponse, UnprocessableErrorResponse};
use domain::dto::flag::{FlagRevealPage, RevealedFlag};
use domain::dto::page::CursorQuery;
use services::{challenge_service, flag_service, rate_limit_service};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/solve",
            post(solve).delete(unsolve),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/flag",
            patch(set_flag),
        )
        .route(
            "/workspaces/{slug}/challenges/{challenge_slug}/flag/reveal",
            post(reveal_flag).layer(map_response(never_stored)),
        )
        .route("/workspaces/{slug}/flag-reveals", get(list_reveals))
}

/// No cache keeps an answer of this route, a refusal included: whether there is
/// a flag changes too.
async fn never_stored(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Solves a challenge, with its flag or without.
///
/// Whoever sends it is the solver. The flag is kept encrypted, and no answer
/// but that of a reveal holds it.
#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/solve",
    tag = "Flags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    request_body = SolveInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Challenge solved", body = ChallengeResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; challenge_already_solved", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body; flag_too_long: over 512 characters; invalid_flag: a control character", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn solve(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge)): Path<(String, String)>,
    JsonBody(input): JsonBody<SolveInput>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let challenge = challenge_service::solve_challenge(
        &state.db,
        &state.config.flag_keys,
        member.workspace.id,
        member.user_id,
        &challenge,
        input.flag,
    )
    .await?;
    Ok(Json(challenge))
}

#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/solve",
    tag = "Flags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Solve cancelled: the challenge is back in progress, and its flag is erased", body = ChallengeResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: neither who solved it nor an Admin", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; challenge_not_solved", body = SimpleErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn unsolve(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge)): Path<(String, String)>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let challenge = challenge_service::unsolve_challenge(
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
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/flag",
    tag = "Flags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    request_body = SetFlagInput,
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Flag replaced, or erased by null. Who solved the challenge and when does not change", body = ChallengeResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: neither who solved it nor an Admin", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found", body = SimpleErrorResponse),
        (status = 409, description = "workspace_archived; challenge_not_solved", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body; flag_too_long: over 512 characters; invalid_flag: a control character", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 120 writes a minute and 2,000 an hour under workspaces", body = SimpleErrorResponse),
    )
)]
async fn set_flag(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Member>,
    Path((_slug, challenge)): Path<(String, String)>,
    JsonBody(input): JsonBody<SetFlagInput>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let challenge = challenge_service::set_flag(
        &state.db,
        &state.config.flag_keys,
        member.workspace.id,
        member.user_id,
        &challenge,
        input.flag,
    )
    .await?;
    Ok(Json(challenge))
}

/// Reads the flag of a challenge.
///
/// Leaves a trace that the Admins of the workspace see: who, and when. A POST,
/// so that no link and no prefetch sets it off. An archived workspace still
/// answers.
#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{slug}/challenges/{challenge_slug}/flag/reveal",
    tag = "Flags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("challenge_slug" = String, Path, description = "Challenge slug"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "The flag, never to be stored (Cache-Control: no-store)", body = RevealedFlag),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: a viewer of the workspace", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it; challenge_not_found; flag_not_set", body = SimpleErrorResponse),
        (status = 429, description = "Rate limited: 30 reveals a minute and 200 an hour", body = SimpleErrorResponse),
        (status = 500, description = "flag_unreadable: the key it was encrypted with is not the one of the instance", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: the rate limiter cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn reveal_flag(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Reading<role::Member>>,
    Path((_slug, challenge)): Path<(String, String)>,
    ClientIp(ip): ClientIp,
) -> Result<Json<RevealedFlag>, AppError> {
    let mut redis = state.redis.clone();
    enforce_limit(
        "flag reveal",
        rate_limit_service::check_flag_reveal(&mut redis, member.user_id).await,
    )?;
    let flag = flag_service::reveal(
        &state.db,
        &state.config.flag_keys,
        member.workspace.id,
        member.user_id,
        &challenge,
        ip.map(IpNetwork::from),
    )
    .await?;
    Ok(Json(flag.into()))
}

/// Lists who read which flag, the latest first.
///
/// Fifty at a time, for 90 days. The address each one came from is kept, and is
/// not shown here.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{slug}/flag-reveals",
    tag = "Flags",
    params(
        ("slug" = String, Path, description = "Workspace slug"),
        ("cursor" = Option<String>, Query, description = "next_cursor of the page before"),
    ),
    security(("access_token" = [])),
    responses(
        (status = 200, description = "A page of reveals", body = FlagRevealPage),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 403, description = "insufficient_role: below Admin", body = SimpleErrorResponse),
        (status = 404, description = "Workspace not found, or no access to it", body = SimpleErrorResponse),
        (status = 422, description = "invalid_cursor; invalid_query: a parameter other than cursor", body = UnprocessableErrorResponse),
    )
)]
async fn list_reveals(
    State(state): State<AppState>,
    member: WorkspaceMember<role::Admin>,
    QueryParams(query): QueryParams<CursorQuery>,
) -> Result<Json<FlagRevealPage>, AppError> {
    let page = flag_service::list_reveals(
        &state.db,
        member.workspace.id,
        member.user_id,
        query.cursor.as_deref(),
    )
    .await?;
    Ok(Json(page))
}

#[cfg(test)]
mod tests {
    use crate::test_support::{
        Logs, add_team_member, app, app_with_config, config, cookie_for, create_challenge,
        create_team, create_team_workspace, create_user, db, fresh_ip, set_window,
    };
    use axum::body::{Body, to_bytes};
    use axum::extract::ConnectInfo;
    use axum::http::{HeaderMap, Request, StatusCode};
    use chrono::{DateTime, Utc};
    use domain::dto::team::TeamRole;
    use domain::entities::{challenges, flag_reveals, users, workspaces};
    use sea_orm::prelude::IpNetwork;
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set,
    };
    use serde_json::{Value, json};
    use services::flag_service::REVEALS_PER_PAGE;
    use std::collections::BTreeSet;
    use std::net::{IpAddr, SocketAddr};
    use tower::ServiceExt;
    use uuid::Uuid;

    struct World {
        workspace: workspaces::Model,
        challenge: challenges::Model,
        captain: Uuid,
        member: Uuid,
        other: Uuid,
        viewer: Uuid,
    }

    async fn world(db: &DatabaseConnection) -> World {
        let [captain, member, other, viewer] = [
            create_user(db).await,
            create_user(db).await,
            create_user(db).await,
            create_user(db).await,
        ];
        let team = create_team(db, captain).await;
        add_team_member(db, team, member, TeamRole::Member).await;
        add_team_member(db, team, other, TeamRole::Member).await;
        add_team_member(db, team, viewer, TeamRole::Viewer).await;
        let workspace = create_team_workspace(db, team, "Flags").await;
        World {
            challenge: create_challenge(db, workspace.id).await,
            workspace,
            captain,
            member,
            other,
            viewer,
        }
    }

    impl World {
        fn uri(&self, end: &str) -> String {
            let (workspace, challenge) = (&self.workspace.slug, &self.challenge.slug);
            format!("/api/v1/workspaces/{workspace}/challenges/{challenge}{end}")
        }

        fn traces(&self) -> String {
            format!("/api/v1/workspaces/{}/flag-reveals", self.workspace.slug)
        }

        async fn stored_traces(&self, db: &DatabaseConnection) -> Vec<flag_reveals::Model> {
            flag_reveals::Entity::find()
                .filter(flag_reveals::Column::WorkspaceId.eq(self.workspace.id))
                .all(db)
                .await
                .expect("the traces must load")
        }

        /// A trace of `user` reading the flag of `challenge`, as of `at`.
        async fn insert_trace(
            &self,
            db: &DatabaseConnection,
            challenge: Uuid,
            user: Uuid,
            at: DateTime<Utc>,
        ) -> Uuid {
            flag_reveals::ActiveModel {
                workspace_id: Set(self.workspace.id),
                challenge_id: Set(challenge),
                user_id: Set(Some(user)),
                ip_address: Set(Some(IpNetwork::from(fresh_ip()))),
                created_at: Set(at.into()),
                ..Default::default()
            }
            .insert(db)
            .await
            .expect("the trace must insert")
            .id
        }
    }

    /// One request through nginx, for which `X-Real-IP` speaks.
    async fn ask(
        app: &axum::Router,
        method: &str,
        uri: &str,
        user: Option<Uuid>,
        from: Option<IpAddr>,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(user) = user {
            request = request.header("cookie", cookie_for(user));
        }
        if let Some(from) = from {
            request = request.header("x-real-ip", from.to_string());
        }
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        let mut request = request
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .expect("the request must build");
        let proxy = SocketAddr::from(([10, 0, 0, 9], 4000));
        request.extensions_mut().insert(ConnectInfo(proxy));
        let response = app.clone().oneshot(request).await.expect("infallible");
        let (status, headers) = (response.status(), response.headers().clone());
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body must be readable");
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    fn json_of(text: &str) -> Value {
        serde_json::from_str(text).expect("JSON")
    }

    async fn behind_nginx(db: &DatabaseConnection) -> axum::Router {
        let mut config = config();
        config.behind_nginx = true;
        app_with_config(db, config).await
    }

    /// In with the solve, out with a reveal and with nothing else: no other
    /// answer has it, and no log line either.
    #[tokio::test]
    async fn a_flag_from_the_solve_to_its_erasure() {
        let db = db().await;
        let app = behind_nginx(&db).await;
        let w = world(&db).await;
        let from = fresh_ip();
        let logs = Logs::capture();
        let mut others = Vec::new();

        let body = json!({ "flag": "  CTF{f1rst \u{202e}x}\n" });
        let (status, _, answer) = ask(
            &app,
            "POST",
            &w.uri("/solve"),
            Some(w.member),
            None,
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let solved = json_of(&answer);
        assert_eq!(solved["status"], "solved");
        assert_eq!(solved["has_flag"], true);
        assert_eq!(solved["solved_by"]["user_id"], json!(w.member));
        others.push(answer);

        let reveal = w.uri("/flag/reveal");
        let (status, headers, answer) =
            ask(&app, "POST", &reveal, Some(w.other), Some(from), None).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(json_of(&answer), json!({ "flag": "CTF{f1rst \u{202e}x}" }));
        let traces = w.stored_traces(&db).await;
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].user_id, Some(w.other));
        assert_eq!(traces[0].challenge_id, w.challenge.id);
        assert_eq!(traces[0].ip_address, Some(IpNetwork::from(from)));

        // Refused for what it holds, and not said back.
        for (flag, code) in [
            ("f1rst".repeat(103), "flag_too_long"),
            ("f1rst\u{0}".to_owned(), "invalid_flag"),
        ] {
            let body = json!({ "flag": flag });
            let (status, _, answer) = ask(
                &app,
                "PATCH",
                &w.uri("/flag"),
                Some(w.member),
                None,
                Some(body),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(json_of(&answer), json!({ "error": code }));
        }

        let body = json!({ "flag": "CTF{f1rst again}" });
        let (status, _, answer) = ask(
            &app,
            "PATCH",
            &w.uri("/flag"),
            Some(w.member),
            None,
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(json_of(&answer)["solved_at"], solved["solved_at"]);
        others.push(answer);
        let (_, _, answer) = ask(&app, "POST", &reveal, Some(w.other), None, None).await;
        assert_eq!(json_of(&answer), json!({ "flag": "CTF{f1rst again}" }));
        others.push(
            ask(&app, "GET", &w.uri(""), Some(w.viewer), None, None)
                .await
                .2,
        );
        others.push(
            ask(&app, "GET", &w.traces(), Some(w.captain), None, None)
                .await
                .2,
        );

        // A body that forgot the field erases nothing.
        let (status, _, answer) = ask(
            &app,
            "PATCH",
            &w.uri("/flag"),
            Some(w.member),
            None,
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        let body = json!({ "flag": null });
        let (status, _, answer) = ask(
            &app,
            "PATCH",
            &w.uri("/flag"),
            Some(w.captain),
            None,
            Some(body),
        )
        .await;
        assert_eq!(
            (status, &json_of(&answer)["has_flag"]),
            (StatusCode::OK, &json!(false))
        );
        let (status, _, answer) = ask(&app, "POST", &reveal, Some(w.member), None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json_of(&answer), json!({ "error": "flag_not_set" }));

        let (status, _, answer) =
            ask(&app, "DELETE", &w.uri("/solve"), Some(w.member), None, None).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(json_of(&answer)["solved_by"], Value::Null);
        others.push(answer);

        for answer in others {
            assert!(!answer.contains("f1rst"), "{answer}");
        }
        // Only the reads that gave a flag left a trace.
        assert_eq!(w.stored_traces(&db).await.len(), 2);
        let logs = logs.text();
        assert!(logs.contains("flag"), "nothing was captured");
        assert!(!logs.contains("f1rst"), "{logs}");
    }

    /// Whatever the reveal answers, no cache may keep it.
    #[tokio::test]
    async fn no_answer_of_a_reveal_is_stored() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let reveal = w.uri("/flag/reveal");
        let unknown = reveal.replace(&w.challenge.slug, "nothing");
        let stranger = create_user(&db).await;
        // Sealed by nothing: the cipher refuses it.
        let spoilt = create_challenge(&db, w.workspace.id).await;
        let uri = reveal.replace(&w.challenge.slug, &spoilt.slug);
        challenges::ActiveModel {
            id: Set(spoilt.id),
            status: Set("solved".to_owned()),
            solved_by: Set(Some(w.member)),
            solved_at: Set(Some(Utc::now().into())),
            flag_encrypted: Set(Some(vec![7; 64])),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the flag must be written");
        let burst = format!("ratelimit:flag:reveal:burst:user:{}", w.other);
        set_window(&burst, "30").await;
        let broken = format!("ratelimit:flag:reveal:burst:user:{}", w.captain);
        set_window(&broken, "broken").await;

        for (method, uri, user, status) in [
            ("POST", &reveal, None, 401),
            ("POST", &reveal, Some(stranger), 404),
            ("POST", &reveal, Some(w.viewer), 403),
            ("POST", &reveal, Some(w.member), 404),
            ("POST", &unknown, Some(w.member), 404),
            ("POST", &uri, Some(w.member), 500),
            ("POST", &reveal, Some(w.other), 429),
            ("POST", &reveal, Some(w.captain), 503),
            ("GET", &reveal, Some(w.member), 405),
        ] {
            let (got, headers, answer) = ask(&app, method, uri, user, None, None).await;
            assert_eq!(got.as_u16(), status, "{method} {uri}: {answer}");
            assert_eq!(headers["cache-control"], "no-store", "{status}");
        }
        assert!(w.stored_traces(&db).await.is_empty(), "no flag was given");
    }

    /// Counted before the service, by the minute and by the hour; refused when
    /// nothing can count.
    #[tokio::test]
    async fn reveals_are_limited() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        let body = json!({ "flag": "CTF{x}" });
        ask(
            &app,
            "POST",
            &w.uri("/solve"),
            Some(w.member),
            None,
            Some(body),
        )
        .await;
        let key = |window: &str| format!("ratelimit:flag:reveal:{window}:user:{}", w.member);

        for (window, limit) in [("burst", 30), ("hourly", 200)] {
            set_window(&key("burst"), "0").await;
            set_window(&key(window), &(limit - 1).to_string()).await;
            for status in [StatusCode::OK, StatusCode::TOO_MANY_REQUESTS] {
                let reveal = w.uri("/flag/reveal");
                let (got, _, answer) = ask(&app, "POST", &reveal, Some(w.member), None, None).await;
                assert_eq!(got, status, "{window}: {answer}");
            }
        }
        assert_eq!(w.stored_traces(&db).await.len(), 2);
    }

    /// Fifty a page, the latest first; every trace once, those of one instant
    /// included.
    #[tokio::test]
    async fn the_traces_come_in_pages() {
        let db = db().await;
        let app = app(&db).await;
        let (w, elsewhere) = (world(&db).await, world(&db).await);
        let total = 2 * REVEALS_PER_PAGE + 10;
        let start = Utc::now() - chrono::Duration::hours(1);
        let mut inserted = BTreeSet::new();
        for n in 0..total {
            // Seventy at the same instant: more than a page.
            let at = start + chrono::Duration::seconds(n.saturating_sub(70) as i64);
            inserted.insert(w.insert_trace(&db, w.challenge.id, w.member, at).await);
        }
        let foreign = elsewhere
            .insert_trace(&db, elsewhere.challenge.id, elsewhere.member, start)
            .await;

        let mut uri = w.traces();
        let mut seen: Vec<(String, String)> = Vec::new();
        let mut sizes = Vec::new();
        loop {
            let (status, _, answer) = ask(&app, "GET", &uri, Some(w.captain), None, None).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            let page = json_of(&answer);
            let reveals = page["reveals"].as_array().expect("a list");
            sizes.push(reveals.len() as u64);
            for reveal in reveals {
                let text = |field: &str| reveal[field].as_str().expect("a text").to_owned();
                seen.push((text("revealed_at"), text("id")));
                assert_eq!(reveal["user"]["user_id"], json!(w.member));
                assert_eq!(reveal["challenge_id"], json!(w.challenge.id));
                assert_eq!(reveal["challenge"]["slug"], json!(w.challenge.slug));
            }
            match page["next_cursor"].as_str() {
                Some(cursor) => uri = format!("{}?cursor={cursor}", w.traces()),
                None => break,
            }
        }
        assert_eq!(sizes, [REVEALS_PER_PAGE, REVEALS_PER_PAGE, 10]);
        let ids: BTreeSet<Uuid> = seen
            .iter()
            .map(|(_, id)| id.parse().expect("an id"))
            .collect();
        assert_eq!(ids, inserted);
        assert!(!ids.contains(&foreign));
        let dates: Vec<DateTime<Utc>> = seen
            .iter()
            .map(|(at, _)| at.parse().expect("a date"))
            .collect();
        assert!(dates.is_sorted_by(|a, b| a >= b));

        // The cursor of another list only names a place in this one.
        let far = format!(
            "{}?cursor={}",
            elsewhere.traces(),
            &uri[uri.find('=').expect("one") + 1..]
        );
        let (status, _, answer) = ask(&app, "GET", &far, Some(elsewhere.captain), None, None).await;
        assert_eq!(status, StatusCode::OK);
        for id in inserted {
            assert!(!answer.contains(&id.to_string()));
        }
    }

    /// Neither the address, nor whose it was, once either is gone.
    #[tokio::test]
    async fn a_trace_shows_no_address_and_outlives_what_it_names() {
        let db = db().await;
        let app = behind_nginx(&db).await;
        let w = world(&db).await;
        let from = fresh_ip();
        let body = json!({ "flag": "CTF{x}" });
        ask(
            &app,
            "POST",
            &w.uri("/solve"),
            Some(w.member),
            None,
            Some(body),
        )
        .await;
        let reveal = w.uri("/flag/reveal");
        ask(&app, "POST", &reveal, Some(w.other), Some(from), None).await;
        let stored = w.stored_traces(&db).await;
        assert_eq!(stored[0].ip_address, Some(IpNetwork::from(from)));

        let (_, _, answer) = ask(&app, "GET", &w.traces(), Some(w.captain), None, None).await;
        assert!(!answer.contains(&from.to_string()), "{answer}");
        let page = json_of(&answer);
        let shown = page["reveals"][0].as_object().expect("a trace");
        let fields: Vec<&str> = shown.keys().map(String::as_str).collect();
        assert_eq!(
            fields,
            ["challenge", "challenge_id", "id", "revealed_at", "user"]
        );
        let named = json!({ "slug": w.challenge.slug, "name": w.challenge.name });
        assert_eq!(shown["challenge"], named);

        // As the purge of an account does first.
        flag_reveals::ActiveModel {
            id: Set(stored[0].id),
            ip_address: Set(None),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the address must go");
        users::Entity::delete_by_id(w.other)
            .exec(&db)
            .await
            .expect("the account must go");
        challenges::Entity::delete_by_id(w.challenge.id)
            .exec(&db)
            .await
            .expect("the challenge must go");
        let (status, _, answer) = ask(&app, "GET", &w.traces(), Some(w.captain), None, None).await;
        assert_eq!(status, StatusCode::OK);
        let page = json_of(&answer);
        assert_eq!(page["reveals"][0]["user"], Value::Null);
        assert_eq!(page["reveals"][0]["challenge"], Value::Null);
        assert_eq!(page["reveals"][0]["challenge_id"], json!(w.challenge.id));
    }

    #[tokio::test]
    async fn the_parameters_of_the_traces_are_checked() {
        let db = db().await;
        let app = app(&db).await;
        let w = world(&db).await;
        for (query, code) in [
            ("cursor=nonsense", "invalid_cursor"),
            ("cursor=", "invalid_cursor"),
            ("curser=x", "invalid_query"),
            ("limit=1000", "invalid_query"),
            ("cursor=a&cursor=b", "invalid_query"),
        ] {
            let uri = format!("{}?{query}", w.traces());
            let (status, _, answer) = ask(&app, "GET", &uri, Some(w.captain), None, None).await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{query}: {answer}"
            );
            assert_eq!(json_of(&answer), json!({ "error": code }), "{query}");
        }
        // The role comes first.
        let uri = format!("{}?curser=x", w.traces());
        let (status, ..) = ask(&app, "GET", &uri, Some(w.member), None, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

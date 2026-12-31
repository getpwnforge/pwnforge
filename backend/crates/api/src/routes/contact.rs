use axum::{
    Router,
    extract::{ConnectInfo, State},
    http::StatusCode,
    routing::post,
};
use domain::dto::{
    contact::ContactRequest,
    error_responses::{RateLimitedErrorResponse, SimpleErrorResponse, UnprocessableErrorResponse},
};
use services::contact_service;
use std::net::SocketAddr;
use validator::Validate;

use crate::{
    error::AppError,
    middleware::{address::require_mailbox, client_ip::ClientIp, json::JsonBody},
    state::AppState,
};

pub fn router() -> Router<AppState> {
    Router::new().route("/contact", post(submit))
}

/// Submits the public contact form.
///
/// Generates a ticket reference used as the subject of both the notification
/// and the confirmation mail, so replies stay in a single thread. An address
/// gets at most two confirmations a day; past that the message still reaches
/// the operator, and the answer is the same.
#[utoipa::path(
    post,
    path = "/api/v1/contact",
    tag = "Contact",
    request_body = ContactRequest,
    responses(
        (status = 204, description = "Contact request submitted"),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read; or turnstile_failed", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed or invalid_body; an address no mail can go to (a..b@example.test, a@[127.0.0.1]) is validation_failed, as a malformed one", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limit exceeded", body = RateLimitedErrorResponse),
        (status = 502, description = "email_send_failed: the mail service did not take the message (unreachable, down or refusing it); nothing was sent", body = SimpleErrorResponse),
        (status = 503, description = "service_unavailable: the rate limiter is unreachable, and the route fails closed", body = SimpleErrorResponse),
    )
)]
async fn submit(
    State(state): State<AppState>,
    ClientIp(client_ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    JsonBody(payload): JsonBody<ContactRequest>,
) -> Result<StatusCode, AppError> {
    payload.validate()?;
    // The notification's Reply-To.
    require_mailbox("email", &payload.email)?;

    let rate_limit_ip = client_ip.unwrap_or_else(|| remote.ip());

    contact_service::submit_contact(
        &state.db,
        &mut state.redis.clone(),
        &state.config,
        &state.background,
        rate_limit_ip,
        payload,
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::{Request, StatusCode};
    use serde_json::{Value, json};
    use services::config::Config;
    use services::invitation_service::MailOutcome;
    use services::token_service::hash_opaque_token;
    use services::{rate_limit_service, team_service};
    use std::net::SocketAddr;
    use std::time::Duration;
    use tower::ServiceExt;
    use uuid::Uuid;

    use crate::test_support::{
        MailSink, SentMail, app_with_config, create_team, create_user, db, fresh_ip,
    };

    async fn contact(config: Config, email: &str) -> (StatusCode, Value) {
        let app = app_with_config(&db().await, config).await;
        let body = json!({
            "name": "A visitor",
            "email": email,
            "category": "general",
            "message": "A message long enough to pass.",
            "turnstile_token": "",
        });
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/v1/contact")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request must build");
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(fresh_ip(), 0)));
        let response = app.oneshot(request).await.expect("router must answer");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body must be readable");
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).expect("the body must be JSON")
        };
        (status, body)
    }

    /// Control: the notification reaches the operator's address.
    #[tokio::test]
    async fn a_contact_reaches_the_operator() {
        let sink = MailSink::start().await;

        let (status, body) = contact(sink.config(), "visitor@example.test").await;

        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let mails = sink.wait_for(1).await;
        assert!(
            mails
                .iter()
                .any(|mail| mail.to == ["noreply@ctf.example.test"]),
            "{mails:?}"
        );
    }

    /// An address the request's validator takes and no mail can go to was a
    /// 500: the visitor's input, so refused as a malformed address, and
    /// nothing is sent.
    #[tokio::test]
    async fn an_address_no_mail_can_go_to_is_refused_as_malformed() {
        let sink = MailSink::start().await;

        for address in ["a..b@example.test", "a@[127.0.0.1]"] {
            let (status, body) = contact(sink.config(), address).await;

            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{address}: {body}"
            );
            assert_eq!(
                body,
                json!({ "error": "validation_failed", "fields": { "email": ["email"] } }),
                "{address}"
            );
        }
        assert!(sink.settle().await.is_empty(), "no mail went out");
    }

    /// A mail server that does not answer was a 500: the dependency's
    /// failure, so 502, as for the setup's test mail.
    #[tokio::test]
    async fn an_unreachable_mail_server_is_502_email_send_failed() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("a port must be free");
        let port = closed.local_addr().expect("an address").port();
        drop(closed);
        let mut config = MailSink::start().await.config();
        config.smtp_port = port;

        let (status, body) = contact(config, "visitor@example.test").await;

        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        assert_eq!(body, json!({ "error": "email_send_failed" }));
    }

    async fn redis() -> services::redis_link::RedisLink {
        let client =
            redis::Client::open(test_env::redis_url()).expect("the test Redis URL must be valid");
        services::redis_link::RedisLink::new(client)
            .await
            .expect("a Redis instance must be reachable")
    }

    /// Someone who never wrote to anyone, and whom no other test names.
    fn third_party() -> String {
        format!("v{}", Uuid::now_v7().simple())
    }

    /// The mails to the operator, and the others: the confirmations.
    fn split(mails: Vec<SentMail>) -> (Vec<SentMail>, Vec<SentMail>) {
        mails
            .into_iter()
            .partition(|mail| mail.to == ["noreply@ctf.example.test"])
    }

    /// Four messages in someone's name, from four clients: two confirmations,
    /// however the address is written, and nothing else changes. The operator
    /// gets all four, the answers are the same, and the invitations to that
    /// address are not what pays for them.
    #[tokio::test]
    async fn a_mailbox_gets_two_confirmations_a_day_and_keeps_its_invitations() {
        let sink = MailSink::start().await;
        let name = third_party();

        for address in [
            format!("{name}@example.test"),
            format!("{name}+one@example.test"),
            format!("{name}+two@example.test"),
            format!("{name}@Example.Test"),
        ] {
            let (status, body) = contact(sink.config(), &address).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{address}: {body}");
            assert_eq!(body, Value::Null);
        }

        let (notifications, confirmations) = split(sink.settle().await);
        assert_eq!(notifications.len(), 4, "the operator misses nothing");
        assert_eq!(
            confirmations
                .iter()
                .map(|mail| &mail.to)
                .collect::<Vec<_>>(),
            [
                &[format!("{name}@example.test")],
                &[format!("{name}+one@example.test")]
            ],
        );

        let db = db().await;
        let captain = create_user(&db).await;
        let team = create_team(&db, captain).await;
        let invitation = team_service::create_invitation(
            &db,
            &mut redis().await,
            &sink.config(),
            team,
            captain,
            serde_json::from_value(json!({
                "default_role": "member",
                "invited_email": format!("{name}@example.test"),
            }))
            .expect("an invitation"),
        )
        .await
        .expect("the invitation must be created");
        assert_eq!(invitation.mail, Some(MailOutcome::Sent));
    }

    /// The other way round: an address that got its share of invitations is
    /// still sent its confirmation.
    #[tokio::test]
    async fn a_mailbox_full_of_invitations_still_gets_its_confirmation() {
        let sink = MailSink::start().await;
        let address = format!("{}@example.test", third_party());
        let mut redis = redis().await;
        for _ in 0..4 {
            rate_limit_service::check_unsolicited_mail_to_address(&mut redis, &address)
                .await
                .expect("the limiter must answer while Redis is up");
        }

        let (status, _) = contact(sink.config(), &address).await;

        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, confirmations) = split(sink.wait_for(2).await);
        assert_eq!(confirmations.len(), 1);
    }

    /// The count of confirmations cannot be read: none is sent, and the
    /// message goes through all the same.
    #[tokio::test]
    async fn without_its_limiter_no_confirmation_goes_out() {
        let sink = MailSink::start().await;
        let address = format!("{}@example.test", third_party());
        let key = format!(
            "ratelimit:contact:confirmation:address:{}",
            hash_opaque_token(&address)
        );
        let mut redis = redis().await;
        // INCR refuses a key that holds something other than an integer.
        let _: () = redis::AsyncCommands::set(&mut redis, &key, "not-a-counter")
            .await
            .expect("SET");

        let (status, body) = contact(sink.config(), &address).await;

        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (notifications, confirmations) = split(sink.settle().await);
        let _: () = redis::AsyncCommands::del(&mut redis, &key)
            .await
            .expect("DEL");
        assert_eq!(notifications.len(), 1);
        assert!(confirmations.is_empty(), "{confirmations:?}");
    }

    /// The answer never waits for the confirmation, so it takes as long with
    /// one as without: on a slow mail server, only the notification has gone
    /// out when it comes.
    #[tokio::test]
    async fn the_answer_does_not_wait_for_the_confirmation() {
        let sink = MailSink::slow(Duration::from_millis(500)).await;
        let address = format!("{}@example.test", third_party());

        for (messages, mails_in_the_end) in [(1, 2), (2, 4), (3, 5)] {
            let before = sink.mails().len();
            let (status, _) = contact(sink.config(), &address).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert_eq!(
                sink.mails().len(),
                before + 1,
                "message {messages}: the notification alone"
            );
            assert_eq!(sink.settle().await.len(), mails_in_the_end);
        }
    }
}

// crates/api/src/routes/auth.rs
use crate::middleware::{
    address::require_mailbox, auth::AuthUser, client_ip::ClientIp, json::JsonBody, session_context,
};
use crate::{error::AppError, state::AppState};
use axum::{
    Json, Router, extract::ConnectInfo, extract::State, http::HeaderMap, http::StatusCode,
    routing::get, routing::post,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use domain::dto::auth::{
    EmailPreviewRequest, EmailPreviewResponse, EmailResendRequest, EmailVerifyRequest,
    LoginRequest, PasswordChangeRequest, PasswordForgotRequest, PasswordResetRequest,
    RegisterRequest, UserResponse,
};
use domain::dto::error_responses::{
    EmailNotVerifiedErrorResponse, RateLimitedErrorResponse, SimpleErrorResponse,
    UnprocessableErrorResponse,
};
use services::log_error::brief;
use services::{
    auth_service::{self, SignInOrigin},
    jwt_service, known_device,
    rate_limit_service::{self, RateLimitDecision},
};
use services::{config::Config, legal_service};
use std::net::{IpAddr, SocketAddr};
use time::Duration;
use validator::Validate;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/register", post(register))
        .route("/login", post(login))
        .route("/refresh", post(refresh))
        .route("/logout", post(logout))
        .route("/me", get(me))
        .route("/password/forgot", post(password_forgot))
        .route("/password/reset", post(password_reset))
        .route("/password/change", post(password_change))
        .route("/email/preview", post(email_preview))
        .route("/email/verify", post(email_verify))
        .route("/email/resend", post(email_resend))
}

/// Creates an account without opening a session.
///
/// Answers 202 with no body and no cookie, and creates the account, whether
/// or not another one holds the address: registration never says whether an
/// address has an account (see `auth_service::register`). The address gets
/// the mail: the verification link of the new account, or a notice to the
/// account that verified the address already.
#[utoipa::path(
    post,
    path = "/api/v1/auth/register",
    tag = "Auth",
    request_body = RegisterRequest,
    responses(
        (status = 202, description = "Accepted, with no body: the same answer whether the address was free or already had an account"),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read; or turnstile_failed", body = SimpleErrorResponse),
        (status = 403, description = "public_signup_disabled: public signup is disabled, or the instance is not set up yet", body = SimpleErrorResponse),
        (status = 409, description = "username_taken or username_reserved, checked before anything about the address", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed, invalid_body, invalid_email, email_domain_not_allowed or password_compromised; an address no mail can go to (a..b@example.test, a@[127.0.0.1]) is validation_failed, as a malformed one", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited", body = RateLimitedErrorResponse),
        (status = 503, description = "service_unavailable: too many passwords being hashed, or the rate limiter cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    ClientIp(client_ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    JsonBody(payload): JsonBody<RegisterRequest>,
) -> Result<StatusCode, AppError> {
    payload.validate()?;
    // On the form alone, before anything looks the address up: the answer
    // is the same whether an account holds it or not.
    require_mailbox("email", &payload.email)?;
    legal_service::validate_input(&payload.legal)?;

    // Same reasoning as login: a request without a client address must not
    // strip the IP that Turnstile verifies against, nor dodge the limit.
    let rate_limit_ip = client_ip.unwrap_or_else(|| remote.ip());

    // Checked after validation, like password/forgot: a mistyped form must not
    // burn one of the hourly attempts everyone behind this address shares.
    match rate_limit_service::check_register_attempt(&mut state.redis.clone(), rate_limit_ip).await
    {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        Ok(RateLimitDecision::Allowed) => {}
        Err(err) => {
            // Refuse rather than fail open, same rule as password/forgot: there
            // is no password or token underneath this route, and every request
            // that gets through mails an address the caller never proved they
            // own. An unlimited signup endpoint is a free mailer plus unbounded
            // account creation, so a missing limiter must close the door.
            tracing::error!(error = %brief(&err), "register rate limit unavailable, refusing");
            return Err(AppError::ServiceUnavailable);
        }
    }

    let ctx = session_context(&headers, client_ip);
    auth_service::register(
        &state.db,
        &state.redis,
        &state.config,
        &state.background,
        payload,
        ctx,
        rate_limit_ip,
    )
    .await?;
    Ok(StatusCode::ACCEPTED)
}

/// Signs in.
///
/// Besides the session, sets the `known_device` cookie: a browser that already
/// signed in to an account keeps ten attempts of its own on it, whatever others
/// fail on the same name. It signs nobody in.
#[utoipa::path(
    post,
    path = "/api/v1/auth/login",
    tag = "Auth",
    request_body = LoginRequest,
    responses(
        (status = 200, description = "Signed in", body = UserResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read; or turnstile_failed", body = SimpleErrorResponse),
        (status = 401, description = "Invalid credentials, the same answer whether the identifier has an account or not", body = SimpleErrorResponse),
        (status = 403, description = "Email not verified", body = EmailNotVerifiedErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "invalid_body: the body is JSON of the wrong shape; or validation_failed: an identifier past 254 characters or a password past 128", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: per IP, then per identifier from one network, then per identifier from anywhere", body = RateLimitedErrorResponse),
        (status = 503, description = "service_unavailable: too many passwords being checked, whether the account exists or not", body = SimpleErrorResponse),
    )
)]
async fn login(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    ClientIp(client_ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    JsonBody(payload): JsonBody<LoginRequest>,
) -> Result<(CookieJar, Json<UserResponse>), AppError> {
    payload.validate()?;

    let signed_in = auth_service::login(
        &state.db,
        &mut state.redis.clone(),
        &state.config,
        payload,
        &state.jwt_keys.encoding,
        SignInOrigin {
            session: session_context(&headers, client_ip),
            // Falls back to the raw TCP peer when nginx gave no usable client
            // address, so that such a request cannot dodge the rate limit.
            client_ip: client_ip.unwrap_or_else(|| remote.ip()),
            device_cookie: jar.get(KNOWN_DEVICE).map(|c| c.value().to_owned()),
        },
    )
    .await?;

    let session = signed_in.session;
    let jar = set_auth_cookies(
        jar,
        &state.config,
        &session.access_token,
        &session.refresh_token,
    );
    let jar = set_known_device(jar, &state.config, signed_in.device_cookie);
    Ok((jar, Json(UserResponse::new(session.user, session.email))))
}

/// Rotates the session and issues a fresh access token.
///
/// Consumes the `refresh_token` cookie and replaces it. The presented token
/// is revoked on every rotation, and presenting it again is treated as a
/// replay: every session of the account is then revoked, once.
#[utoipa::path(
    post,
    path = "/api/v1/auth/refresh",
    tag = "Auth",
    security(("refresh_token" = [])),
    responses(
        (status = 200, description = "Tokens refreshed", body = UserResponse),
        (status = 401, description = "Unauthorized: the session is over", body = SimpleErrorResponse),
        (status = 429, description = "Rate limited, per IP then per account. The refresh token is not spent and the session goes on: try again after the delay", body = RateLimitedErrorResponse),
    )
)]
async fn refresh(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    ClientIp(client_ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
) -> Result<(CookieJar, Json<UserResponse>), AppError> {
    let refresh_token = jar
        .get("refresh_token")
        .ok_or(AppError::Unauthorized)?
        .value()
        .to_owned();

    // Before the lookup it bounds. Fails open, like the login window: the
    // 256-bit token underneath is what stops a guess, and an outage of the
    // limiter must not sign everyone out.
    let mut redis = state.redis.clone();
    match rate_limit_service::check_refresh_ip(&mut redis, client_ip.unwrap_or_else(|| remote.ip()))
        .await
    {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        Ok(RateLimitDecision::Allowed) => {}
        Err(err) => {
            tracing::error!(error = %brief(&err), "refresh rate limit unavailable, allowing request");
        }
    }

    let ctx = session_context(&headers, client_ip);
    let refreshed = auth_service::refresh(
        &state.db,
        &mut redis,
        &state.jwt_keys.encoding,
        &refresh_token,
        ctx,
    )
    .await?;

    let jar = set_auth_cookies(
        jar,
        &state.config,
        &refreshed.access_token,
        &refreshed.refresh_token,
    );
    Ok((
        jar,
        Json(UserResponse::new(refreshed.user, refreshed.email)),
    ))
}

#[utoipa::path(
    post,
    path = "/api/v1/auth/logout",
    tag = "Auth",
    security(("refresh_token" = [])),
    responses(
        (status = 204, description = "Logged out: both cookies are cleared in every case, and the refresh token revoked when the server knows it"),
    )
)]
async fn logout(
    State(state): State<AppState>,
    jar: CookieJar,
) -> Result<(CookieJar, StatusCode), AppError> {
    // The cookies go whatever the revocation does: an error here used to
    // leave both in the browser, the access token usable for the rest of its
    // lifetime by whoever used that browser next. The revocation is best
    // effort, and a token the server no longer knows is already logged out.
    if let Some(token) = jar.get("refresh_token")
        && let Err(err) = auth_service::logout(&state.db, token.value()).await
    {
        tracing::warn!(error = %brief(&err), "logout could not revoke the refresh token");
    }

    Ok((
        clear_auth_cookies(jar, &state.config),
        StatusCode::NO_CONTENT,
    ))
}

#[utoipa::path(
    get,
    path = "/api/v1/auth/me",
    tag = "Auth",
    security(("access_token" = [])),
    responses(
        (status = 200, description = "Authenticated user", body = UserResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
    )
)]
async fn me(State(state): State<AppState>, user: AuthUser) -> Result<Json<UserResponse>, AppError> {
    let (model, email) = auth_service::fetch_user(&state.db, user.id).await?;
    Ok(Json(UserResponse::new(model, email)))
}

/// Sends a password reset link.
///
/// Always answers 202, whether or not the address belongs to an account:
/// a different answer would turn this route into a way to test which
/// addresses are registered.
#[utoipa::path(
    post,
    path = "/api/v1/auth/password/forgot",
    tag = "Auth",
    request_body = PasswordForgotRequest,
    responses(
        (status = 202, description = "Password reset email sent"),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read; or turnstile_failed", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed or invalid_body; an address no mail can go to (a..b@example.test, a@[127.0.0.1]) is validation_failed, as a malformed one", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: per IP first, then, past Turnstile, per address", body = RateLimitedErrorResponse),
        (status = 503, description = "service_unavailable: a rate limiter cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn password_forgot(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    JsonBody(payload): JsonBody<PasswordForgotRequest>,
) -> Result<StatusCode, AppError> {
    payload.validate()?;
    // On the form alone, as at registration.
    require_mailbox("email", &payload.email)?;

    let rate_limit_ip = ip.unwrap_or_else(|| remote.ip());
    let mut redis = state.redis.clone();

    // The IP window first; the address's comes after Turnstile, in the
    // service, so a failed challenge does not spend it.
    match rate_limit_service::check_password_forgot_ip(&mut redis, rate_limit_ip).await {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        Ok(RateLimitDecision::Allowed) => {}
        Err(err) => {
            // Refuse rather than fail open: unlike login there is no password
            // check underneath, so an unlimited endpoint here is a free mailer.
            tracing::error!(error = %brief(&err), "password reset rate limit unavailable, refusing");
            return Err(AppError::ServiceUnavailable);
        }
    }

    auth_service::password_forgot(
        &state.db,
        &mut redis,
        &state.config,
        &state.background,
        &payload.email,
        &payload.turnstile_token,
        rate_limit_ip,
    )
    .await?;

    // Always 202: the response must never depend on whether the account exists.
    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    post,
    path = "/api/v1/auth/password/reset",
    tag = "Auth",
    request_body = PasswordResetRequest,
    responses(
        (status = 204, description = "Password reset"),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed, invalid_body, password_compromised, token_invalid, token_expired or token_consumed", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited", body = RateLimitedErrorResponse),
        (status = 503, description = "service_unavailable: too many passwords being hashed; the token is still good", body = SimpleErrorResponse),
    )
)]
async fn password_reset(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    JsonBody(payload): JsonBody<PasswordResetRequest>,
) -> Result<(CookieJar, StatusCode), AppError> {
    payload.validate()?;

    let rate_limit_ip = ip.unwrap_or_else(|| remote.ip());

    match rate_limit_service::check_password_reset(&mut state.redis.clone(), rate_limit_ip).await {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        Ok(RateLimitDecision::Allowed) => {}
        Err(err) => {
            tracing::error!(error = %brief(&err), "password reset rate limit unavailable, allowing request");
        }
    }

    let ctx = session_context(&headers, ip);

    let device_cookie = auth_service::password_reset(
        &state.db,
        &state.config,
        &payload.token,
        payload.new_password,
        ctx,
    )
    .await?;

    Ok((
        set_known_device(jar, &state.config, device_cookie),
        StatusCode::NO_CONTENT,
    ))
}

#[utoipa::path(
    post,
    path = "/api/v1/auth/password/change",
    tag = "Auth",
    request_body = PasswordChangeRequest,
    security(("access_token" = [])),
    responses(
        (status = 204, description = "Password changed, and this browser a known device of the account (see login)"),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 401, description = "Unauthorized", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed, invalid_body, password_compromised or password_unchanged", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited: 10 attempts an hour per account", body = RateLimitedErrorResponse),
        (status = 503, description = "service_unavailable: too many passwords being hashed, or the rate limiter cannot be reached", body = SimpleErrorResponse),
    )
)]
async fn password_change(
    State(state): State<AppState>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    user: AuthUser,
    jar: CookieJar,
    JsonBody(payload): JsonBody<PasswordChangeRequest>,
) -> Result<(CookieJar, StatusCode), AppError> {
    payload.validate()?;

    // Per account, before the Argon2 verification it bounds. Fails closed,
    // as the avatar upload does: any account reaches this route, and nothing
    // else bounds the work.
    match rate_limit_service::check_password_change(&mut state.redis.clone(), user.id).await {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        Ok(RateLimitDecision::Allowed) => {}
        Err(err) => {
            tracing::error!(error = %brief(&err), "password change rate limit unavailable, refusing");
            return Err(AppError::ServiceUnavailable);
        }
    }

    // Absent is fine: without it every session is revoked, including this one.
    let refresh_token = jar.get("refresh_token").map(|c| c.value().to_owned());

    tracing::debug!(has_refresh = refresh_token.is_some(), "password change");

    let device_cookie = auth_service::password_change(
        &state.db,
        &state.config,
        user.id,
        refresh_token.as_deref(),
        payload.current_password,
        payload.new_password,
        session_context(&headers, ip),
    )
    .await?;

    Ok((
        set_known_device(jar, &state.config, device_cookie),
        StatusCode::NO_CONTENT,
    ))
}

/// Says which accounts a verification link can confirm, and confirms nothing.
///
/// Anyone can register with anyone's address: whoever opens the link has to
/// see for which account it was sent before confirming it. Answers for an
/// expired or used link too, which can still ask for another one, but never
/// for the handle a sign-in gives.
#[utoipa::path(
    post,
    path = "/api/v1/auth/email/preview",
    tag = "Auth",
    request_body = EmailPreviewRequest,
    responses(
        (status = 200, description = "The account the link was sent for, and the others waiting on the same address", body = EmailPreviewResponse),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 409, description = "email_already_confirmed: another account confirmed the address first", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed, invalid_body or token_invalid", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited", body = RateLimitedErrorResponse),
    )
)]
async fn email_preview(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    JsonBody(payload): JsonBody<EmailPreviewRequest>,
) -> Result<Json<EmailPreviewResponse>, AppError> {
    payload.validate()?;
    limit_email_link(&state, ip.unwrap_or_else(|| remote.ip())).await?;

    Ok(Json(
        auth_service::preview_email(&state.db, &payload.token).await?,
    ))
}

/// The window `email/preview` and `email/verify` share. Fails open, like
/// password/reset: the 256-bit token underneath is what stops a guess, this
/// only bounds the lookups.
async fn limit_email_link(state: &AppState, ip: IpAddr) -> Result<(), AppError> {
    match rate_limit_service::check_email_verify_ip(&mut state.redis.clone(), ip).await {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        Ok(RateLimitDecision::Allowed) => {}
        Err(err) => {
            tracing::error!(error = %brief(&err), "email verify rate limit unavailable, allowing request");
        }
    }

    Ok(())
}

/// Marks an email address as verified, for the account named: the one the
/// link was sent for, or another one waiting on the same address.
///
/// POST rather than GET: mail clients and spam scanners prefetch links, and a
/// GET would let them burn the token before the user clicks. The frontend
/// page reads the token from the URL, shows what `email/preview` answers, and
/// posts it with the username once someone chose to.
#[utoipa::path(
    post,
    path = "/api/v1/auth/email/verify",
    tag = "Auth",
    request_body = EmailVerifyRequest,
    responses(
        (status = 204, description = "Email verified"),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 409, description = "email_already_confirmed: another account confirmed the address first", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed, invalid_body, token_invalid (also for a username that does not hold the address), token_expired or token_consumed", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited", body = RateLimitedErrorResponse),
    )
)]
async fn email_verify(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    JsonBody(payload): JsonBody<EmailVerifyRequest>,
) -> Result<StatusCode, AppError> {
    payload.validate()?;

    limit_email_link(&state, ip.unwrap_or_else(|| remote.ip())).await?;

    auth_service::verify_email(&state.db, &payload.token, &payload.username).await?;

    Ok(StatusCode::NO_CONTENT)
}

/// Sends a new verification link, in the background.
///
/// Takes the handle returned alongside an `email_not_verified` failure, good
/// for one mail, or the token of an earlier verification link, expired or used
/// included. The latter was received at the address, so it can also name
/// another account waiting on it. The link goes to the address on file, and
/// the answer never says whether a mail went out.
#[utoipa::path(
    post,
    path = "/api/v1/auth/email/resend",
    tag = "Auth",
    request_body = EmailResendRequest,
    responses(
        (status = 202, description = "Accepted: a mail goes out unless the address had too many today"),
        (status = 400, description = "malformed_json or invalid_body: the body is not JSON, or could not be read", body = SimpleErrorResponse),
        (status = 413, description = "body_too_large: over 64 KiB", body = SimpleErrorResponse),
        (status = 415, description = "unsupported_media_type: Content-Type is not application/json", body = SimpleErrorResponse),
        (status = 422, description = "validation_failed, invalid_body, token_invalid, or, for a handle, token_expired or token_consumed", body = UnprocessableErrorResponse),
        (status = 429, description = "Rate limited", body = RateLimitedErrorResponse),
    )
)]
async fn email_resend(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    JsonBody(payload): JsonBody<EmailResendRequest>,
) -> Result<StatusCode, AppError> {
    payload.validate()?;
    let mut redis = state.redis.clone();
    // Per IP first: the windows of the account come once the token is known,
    // in the service.
    match rate_limit_service::check_email_resend_ip(&mut redis, ip.unwrap_or_else(|| remote.ip()))
        .await
    {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        Ok(RateLimitDecision::Allowed) => {}
        Err(err) => {
            tracing::error!(error = %brief(&err), "email resend rate limit unavailable, allowing request");
        }
    }

    auth_service::resend_verification(
        &state.db,
        &mut redis,
        &state.config,
        &state.background,
        &payload.token,
        payload.username.as_deref(),
    )
    .await?;

    Ok(StatusCode::ACCEPTED)
}

fn set_auth_cookies(jar: CookieJar, config: &Config, access: &str, refresh: &str) -> CookieJar {
    let access_cookie = Cookie::build(("access_token", access.to_owned()))
        .http_only(true)
        .secure(config.cookie_secure)
        .same_site(SameSite::Strict)
        .path("/")
        .max_age(Duration::seconds(jwt_service::ACCESS_TOKEN_TTL_SECS))
        .build();

    // Scoped to the refresh endpoint: it is never sent on ordinary requests.
    let refresh_cookie = Cookie::build(("refresh_token", refresh.to_owned()))
        .http_only(true)
        .secure(config.cookie_secure)
        .same_site(SameSite::Strict)
        .path("/api/v1/auth")
        .max_age(Duration::seconds(jwt_service::REFRESH_TOKEN_TTL_SECS))
        .build();

    jar.add(access_cookie).add(refresh_cookie)
}

/// The cookie of `services::known_device`.
const KNOWN_DEVICE: &str = "known_device";

/// Not cleared by a sign-out: it is for the sign-in that comes after. Scoped
/// to the auth routes, the only ones that read it.
fn set_known_device(jar: CookieJar, config: &Config, value: String) -> CookieJar {
    jar.add(
        Cookie::build((KNOWN_DEVICE, value))
            .http_only(true)
            .secure(config.cookie_secure)
            .same_site(SameSite::Strict)
            .path("/api/v1/auth")
            .max_age(Duration::seconds(known_device::TTL_SECS))
            .build(),
    )
}

fn clear_auth_cookies(jar: CookieJar, config: &Config) -> CookieJar {
    // Path must match the one used when setting: a cookie is identified by
    // name + domain + path.
    let access = Cookie::build(("access_token", ""))
        .path("/")
        .secure(config.cookie_secure)
        .http_only(true)
        .same_site(SameSite::Strict)
        .build();

    let refresh = Cookie::build(("refresh_token", ""))
        .path("/api/v1/auth")
        .secure(config.cookie_secure)
        .http_only(true)
        .same_site(SameSite::Strict)
        .build();

    jar.remove(access).remove(refresh)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::{HeaderMap, Request, StatusCode, header};
    use domain::entities::{auth_tokens, refresh_tokens, user_emails, users};
    use domain::types::TokenKind;
    use redis::AsyncCommands;
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set,
    };
    use serde_json::{Value, json};
    use services::auth_token_service;
    use services::token_service::hash_opaque_token;
    use std::net::{IpAddr, SocketAddr};
    use tower::ServiceExt;
    use uuid::Uuid;

    use crate::test_support::{
        app, app_with_config, config, cookie_for, db, fresh_ip, ip_bucket, request_as, unique,
    };

    const PASSWORD: &str = "a-long-test-password-1!";

    async fn redis() -> services::redis_link::RedisLink {
        let client =
            redis::Client::open(test_env::redis_url()).expect("the test Redis URL must be valid");
        services::redis_link::RedisLink::new(client)
            .await
            .expect("a Redis instance must be reachable")
    }

    /// An account with `PASSWORD`, signing in by its username, and its
    /// primary address, verified or not.
    async fn account(db: &DatabaseConnection, verified: bool) -> (Uuid, String, String) {
        let address = format!("{}@example.test", Uuid::now_v7().simple());
        let (id, username, _) = account_at(db, &address, verified).await;
        (id, username, address)
    }

    /// `account`, at an address of the caller's choice, which other accounts
    /// can hold too; answers the id of its address in place of the address.
    async fn account_at(
        db: &DatabaseConnection,
        address: &str,
        verified: bool,
    ) -> (Uuid, String, Uuid) {
        let id = Uuid::now_v7();
        let username = format!("u{}", &id.simple().to_string()[1..]);
        let hash = services::password_service::hash_password(PASSWORD.to_owned())
            .await
            .expect("the password must hash");
        users::ActiveModel {
            id: Set(id),
            username: Set(username.clone()),
            password_hash: Set(hash),
            locale: Set("en".to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the fixture user must insert");
        let email = user_emails::ActiveModel {
            id: Set(Uuid::now_v7()),
            user_id: Set(id),
            email: Set(address.to_owned()),
            is_primary: Set(true),
            verified_at: Set(verified.then(|| chrono::Utc::now().into())),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the fixture address must insert");
        (id, username, email.id)
    }

    /// An account, verified, holding `address`: one registered before an
    /// address had to make a mailbox.
    async fn account_holding(db: &DatabaseConnection, address: &str) -> Uuid {
        account_at(db, address, true).await.0
    }

    /// Two shapes of address the request's `email` rule takes and no mail
    /// can be addressed to, each made unique by `tag`: an empty atom, and a
    /// domain literal, which the mailbox parser refuses.
    fn undeliverable(tag: &str) -> [String; 2] {
        [
            format!("{tag}..b@example.test"),
            format!("{tag}@[127.0.0.1]"),
        ]
    }

    fn refused_as_malformed(field: &str) -> Value {
        let mut fields = serde_json::Map::new();
        fields.insert(field.to_owned(), json!(["email"]));
        json!({ "error": "validation_failed", "fields": fields })
    }

    async fn post(
        app: &axum::Router,
        uri: &str,
        body: Value,
        ip: IpAddr,
        cookie: Option<&str>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let mut request = request
            .body(Body::from(body.to_string()))
            .expect("request must build");
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 0)));

        let response = app
            .clone()
            .oneshot(request)
            .await
            .expect("router must answer");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body must be readable");
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).expect("the body must be JSON")
        };
        (status, headers, value)
    }

    /// `name=value` of a cookie the answer sets, as a browser sends it back.
    fn set_cookie(headers: &HeaderMap, name: &str) -> String {
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok()?.split(';').next())
            .find(|pair| pair.starts_with(&format!("{name}=")))
            .unwrap_or_else(|| panic!("the answer must set {name}"))
            .to_owned()
    }

    fn login_body(identifier: &str, password: &str, turnstile: &str) -> Value {
        json!({ "username_or_email": identifier, "password": password, "turnstile_token": turnstile })
    }

    /// The window of an identifier from anywhere.
    fn identifier_key(identifier: &str) -> String {
        format!(
            "ratelimit:login:identifier:{}",
            hash_opaque_token(&identifier.trim().to_lowercase())
        )
    }

    /// The window of an identifier from the network of `ip`.
    fn network_key(identifier: &str, ip: IpAddr) -> String {
        format!(
            "ratelimit:login:network:{}:{}",
            hash_opaque_token(&identifier.trim().to_lowercase()),
            ip_bucket(ip)
        )
    }

    async fn count(key: String) -> Option<i64> {
        redis().await.get(key).await.expect("GET")
    }

    /// Fills the window every network shares, as fifty failures would.
    async fn close(identifier: &str) {
        let _: () = redis()
            .await
            .set_ex(identifier_key(identifier), 50, 120)
            .await
            .expect("must seed");
    }

    async fn sign_in(
        app: &axum::Router,
        identifier: &str,
        password: &str,
        ip: IpAddr,
        cookie: Option<&str>,
    ) -> (StatusCode, HeaderMap) {
        let body = login_body(identifier, password, "");
        let (status, headers, _) = post(app, "/api/v1/auth/login", body, ip, cookie).await;
        (status, headers)
    }

    /// Signs in with `PASSWORD` and gives the known-device cookie back.
    async fn known_device(app: &axum::Router, identifier: &str) -> String {
        let (status, headers) = sign_in(app, identifier, PASSWORD, fresh_ip(), None).await;
        assert_eq!(status, StatusCode::OK);
        set_cookie(&headers, "known_device")
    }

    const WRONG: &str = "wrong-password-12";

    fn turnstile_on() -> services::config::Config {
        let mut config = config();
        config.turnstile_site_key = Some("test-site-key".to_owned());
        config.turnstile_secret_key = Some("test-secret-key-never-sent".to_owned());
        config
    }

    async fn verification_tokens(db: &DatabaseConnection, user: Uuid) -> Vec<auth_tokens::Model> {
        auth_tokens::Entity::find()
            .filter(auth_tokens::Column::UserId.eq(user))
            .filter(auth_tokens::Column::Kind.eq("email_verification"))
            .all(db)
            .await
            .expect("the lookup must succeed")
    }

    /// Signing in on an unverified address answers with a handle that asks
    /// for another verification mail and nothing else: it does not verify
    /// the address, so knowing the password is not knowing the mailbox.
    #[tokio::test]
    async fn the_handle_from_an_unverified_sign_in_resends_but_never_verifies() {
        let db = db().await;
        let app = app(&db).await;
        let (user, username, _) = account(&db, false).await;
        let ip = fresh_ip();

        let (status, _, body) = post(
            &app,
            "/api/v1/auth/login",
            login_body(&username, PASSWORD, ""),
            ip,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "email_not_verified");
        let handle = body["resend_token"].as_str().expect("a handle").to_owned();

        let (status, _, body) = post(
            &app,
            "/api/v1/auth/email/verify",
            json!({ "token": handle, "username": username }),
            ip,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["error"], "token_invalid");
        let address = user_emails::Entity::find()
            .filter(user_emails::Column::UserId.eq(user))
            .one(&db)
            .await
            .expect("the lookup must succeed")
            .expect("the address exists");
        assert!(
            address.verified_at.is_none(),
            "the address stays unverified"
        );

        assert!(verification_tokens(&db, user).await.is_empty());
        let (status, _, _) = post(
            &app,
            "/api/v1/auth/email/resend",
            json!({ "token": handle }),
            ip,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        // Issued by the task that sends the mail, after the answer.
        let mut issued = 0;
        for _ in 0..200 {
            issued = verification_tokens(&db, user).await.len();
            if issued > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(
            issued, 1,
            "the resend issued a verification link, for the mail alone"
        );
    }

    /// Logging out clears both cookies even when the refresh token cannot be
    /// revoked, here because the server does not know it.
    #[tokio::test]
    async fn logging_out_always_clears_the_cookies() {
        let db = db().await;
        let app = app(&db).await;

        let (status, headers, _) = post(
            &app,
            "/api/v1/auth/logout",
            Value::Null,
            fresh_ip(),
            Some("refresh_token=not-a-token-the-server-knows; access_token=whatever"),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cleared: Vec<String> = headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().expect("ascii").to_owned())
            .collect();
        for name in ["access_token=", "refresh_token="] {
            assert!(
                cleared
                    .iter()
                    .any(|cookie| cookie.starts_with(name) && cookie.contains("Max-Age=0")),
                "{name} must be cleared, got {cleared:?}"
            );
        }
    }

    /// A request Turnstile refuses costs its sender a share of the IP window,
    /// and the identifier it names nothing: anyone may name anyone.
    #[tokio::test]
    async fn a_sign_in_refused_by_turnstile_spends_no_window_of_its_identifier() {
        let db = db().await;
        let app = app_with_config(&db, turnstile_on()).await;
        let (_, username, _) = account(&db, true).await;
        let ip = fresh_ip();

        for _ in 0..12 {
            let (status, _, body) = post(
                &app,
                "/api/v1/auth/login",
                login_body(&username, WRONG, ""),
                ip,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "turnstile_failed");
        }
        assert_eq!(count(identifier_key(&username)).await, None);
        assert_eq!(count(network_key(&username, ip)).await, None);
        let by_ip = count(format!("ratelimit:login:ip:{}", ip_bucket(ip))).await;
        assert_eq!(by_ip, Some(12));
    }

    /// Ten failures on a name from one network, and a success gives back no
    /// more than itself: clearing the count would tell whoever fills it that
    /// the name's owner just signed in. Another network is not concerned.
    #[tokio::test]
    async fn one_network_has_ten_failures_a_success_does_not_clear() {
        let db = db().await;
        let app = app(&db).await;
        let (_, username, _) = account(&db, true).await;
        let ip = fresh_ip();

        for _ in 0..9 {
            let (status, _) = sign_in(&app, &username, WRONG, ip, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, _) = sign_in(&app, &username, PASSWORD, ip, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = sign_in(&app, &username, WRONG, ip, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "the tenth failure");

        let (status, headers) = sign_in(&app, &username, PASSWORD, ip, None).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(headers.contains_key(header::RETRY_AFTER));
        let (status, _) = sign_in(&app, &username, PASSWORD, fresh_ip(), None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn successes_spend_no_window_of_the_identifier() {
        let db = db().await;
        let app = app(&db).await;
        let (_, username, _) = account(&db, true).await;
        let ip = fresh_ip();
        for _ in 0..12 {
            let (status, _) = sign_in(&app, &username, PASSWORD, ip, None).await;
            assert_eq!(status, StatusCode::OK);
        }
        assert_eq!(count(network_key(&username, ip)).await, Some(0));
        assert_eq!(count(identifier_key(&username)).await, Some(0));
    }

    /// Fifty failures from fifty networks close a name to every browser but
    /// those that already signed in to its account, even behind an address
    /// that spent its own share.
    #[tokio::test]
    async fn failures_from_everywhere_do_not_keep_a_known_device_out() {
        let db = db().await;
        let app = app(&db).await;
        let mut redis = redis().await;
        let (_, username, _) = account(&db, true).await;
        let device = known_device(&app, &username).await;

        for _ in 0..50 {
            let (status, _) = sign_in(&app, &username, WRONG, fresh_ip(), None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let ip = fresh_ip();
        let (status, _) = sign_in(&app, &username, PASSWORD, ip, None).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "a new browser");
        let _: () = redis
            .set_ex(format!("ratelimit:login:ip:{}", ip_bucket(ip)), 60, 120)
            .await
            .expect("must seed");
        let (status, _) = sign_in(&app, &username, PASSWORD, ip, Some(&device)).await;
        assert_eq!(status, StatusCode::OK, "a known one");
    }

    /// Ten attempts, on the device's number: whoever stole one cookie does not
    /// close the owner's other devices, and signing in again does not open a
    /// new share.
    #[tokio::test]
    async fn a_known_device_has_ten_attempts_of_its_own() {
        let db = db().await;
        let app = app(&db).await;
        let (_, username, _) = account(&db, true).await;
        let stolen = known_device(&app, &username).await;
        let other = known_device(&app, &username).await;
        close(&username).await;

        for _ in 0..9 {
            let (status, _) = sign_in(&app, &username, WRONG, fresh_ip(), Some(&stolen)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, headers) = sign_in(&app, &username, PASSWORD, fresh_ip(), Some(&stolen)).await;
        assert_eq!(status, StatusCode::OK, "the tenth");
        let renewed = set_cookie(&headers, "known_device");
        for cookie in [&stolen, &renewed] {
            let (status, _) = sign_in(&app, &username, PASSWORD, fresh_ip(), Some(cookie)).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        }
        let (status, _) = sign_in(&app, &username, PASSWORD, fresh_ip(), Some(&other)).await;
        assert_eq!(status, StatusCode::OK, "another device of the account");
    }

    /// Whoever holds a cookie cannot find which identifiers are its account's:
    /// with every window closed, its own and another one's get the same
    /// answer, and each attempt leaves the same counts behind.
    #[tokio::test]
    async fn a_known_device_does_not_say_whose_it_is() {
        let db = db().await;
        let app = app(&db).await;
        let (_, own, own_address) = account(&db, true).await;
        let (_, other, _) = account(&db, true).await;
        let nobody = format!("{}@example.test", unique("nobody"));
        let device = known_device(&app, &own).await;

        for identifier in [&own, &own_address, &other, &nobody] {
            let ip = fresh_ip();
            let (status, _) = sign_in(&app, identifier, WRONG, ip, Some(&device)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(count(network_key(identifier, ip)).await, Some(1), "open");
            assert_eq!(count(identifier_key(identifier)).await, Some(1), "open");

            close(identifier).await;
            let (status, headers) = sign_in(&app, identifier, WRONG, ip, Some(&device)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "closed");
            assert!(!headers.contains_key(header::RETRY_AFTER));
            assert!(!headers.contains_key(header::SET_COOKIE));
        }
        let (status, _) = sign_in(&app, &other, PASSWORD, fresh_ip(), Some(&device)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "it opens no other account"
        );
        let (status, _) = sign_in(&app, &own, PASSWORD, fresh_ip(), Some(&device)).await;
        assert_eq!(status, StatusCode::OK, "it opens its own");
    }

    /// A cookie this instance did not sign with that key is no cookie: an
    /// access token, the same claims under `JWT_SECRET`, or anything else.
    #[tokio::test]
    async fn a_forged_device_goes_through_the_ordinary_windows() {
        let db = db().await;
        let app = app(&db).await;
        let (id, username, _) = account(&db, true).await;
        let own = known_device(&app, &username).await;
        let claims = own.split('.').nth(1).expect("a payload");
        let access = cookie_for(id).replace("access_token=", "");
        let head = access.split('.').next().expect("a header");
        close(&username).await;

        for forged in [
            format!("known_device={access}"),
            format!(
                "known_device={head}.{claims}.{}",
                access.rsplit('.').next().unwrap()
            ),
            "known_device=x".to_owned(),
        ] {
            let (status, _) = sign_in(&app, &username, PASSWORD, fresh_ip(), Some(&forged)).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        }
    }

    /// The cookie is no session, though it carries the claims of one.
    #[tokio::test]
    async fn a_known_device_is_not_signed_in() {
        let db = db().await;
        let app = app(&db).await;
        let (_, username, _) = account(&db, true).await;
        let device = known_device(&app, &username).await;
        let cookie = device.replace("known_device=", "access_token=");
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/auth/me")
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .expect("request must build"),
            )
            .await
            .expect("router must answer");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    /// A new password ends every known device but the browser that chose it,
    /// from the settings or from a mailed link, which is how an owner on a new
    /// browser gets in while their name is closed. An old cookie is answered as
    /// one naming another account is: never as limited.
    #[tokio::test]
    async fn a_new_password_leaves_one_known_device() {
        const NEXT: &str = "another-test-password-2!";
        const LAST: &str = "a-third-test-password-3!";
        let db = db().await;
        let app = app(&db).await;
        let (id, username, _) = account(&db, true).await;
        let before = known_device(&app, &username).await;
        close(&username).await;

        let (status, headers, _) = post(
            &app,
            "/api/v1/auth/password/change",
            json!({ "current_password": PASSWORD, "new_password": NEXT }),
            fresh_ip(),
            Some(&cookie_for(id)),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let changed = set_cookie(&headers, "known_device");
        let (status, _) = sign_in(&app, &username, NEXT, fresh_ip(), Some(&before)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "the old cookie");
        let (status, _) = sign_in(&app, &username, NEXT, fresh_ip(), Some(&changed)).await;
        assert_eq!(status, StatusCode::OK);

        let email = user_emails::Entity::find()
            .filter(user_emails::Column::UserId.eq(id))
            .one(&db)
            .await
            .expect("the lookup must succeed")
            .expect("the address exists");
        let link = services::auth_token_service::issue(
            &db,
            id,
            email.id,
            domain::types::TokenKind::PasswordReset,
        )
        .await
        .expect("a link");
        let (status, headers, _) = post(
            &app,
            "/api/v1/auth/password/reset",
            json!({ "token": link, "new_password": LAST }),
            fresh_ip(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let reset = set_cookie(&headers, "known_device");
        let (status, _) = sign_in(&app, &username, LAST, fresh_ip(), Some(&changed)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "the old cookie");
        let (status, _) = sign_in(&app, &username, LAST, fresh_ip(), Some(&reset)).await;
        assert_eq!(status, StatusCode::OK);
    }

    /// To PostgreSQL `İ` (U+0130) is an `i`, to the windows it is not. A name
    /// written with one is not a name, so it neither finds the account nor
    /// gives a second count on it.
    #[tokio::test]
    async fn another_spelling_of_a_name_is_nobody() {
        let db = db().await;
        let app = app(&db).await;
        let (id, username, _) = account(&db, true).await;
        let name = format!("i{}", &username[1..]);
        users::Entity::update_many()
            .col_expr(
                users::Column::Username,
                sea_orm::sea_query::Expr::value(name.clone()),
            )
            .filter(users::Column::Id.eq(id))
            .exec(&db)
            .await
            .expect("the name must be set");
        let (status, _) = sign_in(&app, &name, PASSWORD, fresh_ip(), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = sign_in(&app, &name.to_uppercase(), PASSWORD, fresh_ip(), None).await;
        assert_eq!(status, StatusCode::OK, "the case does not matter");
        for spelling in [name.replacen('i', "\u{130}", 1), format!("{name}\0")] {
            let (status, _) = sign_in(&app, &spelling, PASSWORD, fresh_ip(), None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{spelling:?}");
        }
    }

    /// GET /auth/me and the login answer carry the account's own names and
    /// avatar version, `null` until set, and never another account's.
    #[tokio::test]
    async fn the_session_answers_carry_the_callers_own_profile() {
        let db = db().await;
        let app = app(&db).await;
        let (named, username, _) = account(&db, true).await;
        let (blank, _, _) = account(&db, true).await;
        let avatar = Uuid::now_v7();
        users::ActiveModel {
            id: Set(named),
            first_name: Set(Some("Ada".to_owned())),
            last_name: Set(Some("Lovelace".to_owned())),
            avatar_version: Set(Some(avatar)),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the profile must be set");
        let profile = |body: &Value| {
            json!({
                "id": body["id"],
                "first_name": body["first_name"],
                "last_name": body["last_name"],
                "avatar_version": body["avatar_version"],
            })
        };

        let (status, me) = request_as(&app, "GET", "/api/v1/auth/me", Some(named), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            profile(&me),
            json!({ "id": named, "first_name": "Ada", "last_name": "Lovelace", "avatar_version": avatar })
        );

        let (status, me) = request_as(&app, "GET", "/api/v1/auth/me", Some(blank), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            profile(&me),
            json!({ "id": blank, "first_name": null, "last_name": null, "avatar_version": null })
        );

        let (status, _, logged_in) = post(
            &app,
            "/api/v1/auth/login",
            login_body(&username, PASSWORD, ""),
            fresh_ip(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{logged_in}");
        assert_eq!(
            profile(&logged_in),
            json!({ "id": named, "first_name": "Ada", "last_name": "Lovelace", "avatar_version": avatar })
        );
    }

    /// The IP window comes before anything else, Turnstile included, and lets
    /// sixty attempts through.
    #[tokio::test]
    async fn the_login_ip_window_comes_first() {
        let db = db().await;
        let app = app_with_config(&db, turnstile_on()).await;
        let mut redis = redis().await;
        let ip = fresh_ip();
        let key = format!("ratelimit:login:ip:{}", ip_bucket(ip));
        let _: () = redis.set_ex(&key, 59, 900).await.expect("SET");

        let mut answers = Vec::new();
        for _ in 0..2 {
            let (status, _, _) = post(
                &app,
                "/api/v1/auth/login",
                login_body("anyone", PASSWORD, ""),
                ip,
                None,
            )
            .await;
            answers.push(status);
        }
        let _: () = redis.del(&key).await.expect("DEL");
        assert_eq!(
            answers,
            [StatusCode::BAD_REQUEST, StatusCode::TOO_MANY_REQUESTS],
            "the sixtieth gets as far as Turnstile, the next one does not"
        );
    }

    /// The /64 is for counting only: the session keeps the client's address
    /// whole, as nginx gave it.
    #[tokio::test]
    async fn a_session_keeps_the_whole_address_and_the_limit_its_network() {
        let db = db().await;
        let mut behind_nginx = config();
        behind_nginx.behind_nginx = true;
        let app = app_with_config(&db, behind_nginx).await;
        let mut redis = redis().await;
        let (user, username, _) = account(&db, true).await;
        let client = fresh_ip();

        let mut request = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/login")
            .header("content-type", "application/json")
            .header("x-real-ip", client.to_string())
            .body(Body::from(login_body(&username, PASSWORD, "").to_string()))
            .expect("request must build");
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([172, 20, 0, 5], 0))));
        let response = app.oneshot(request).await.expect("router must answer");
        assert_eq!(response.status(), StatusCode::OK);

        let session = refresh_tokens::Entity::find()
            .filter(refresh_tokens::Column::UserId.eq(user))
            .one(&db)
            .await
            .expect("the lookup must succeed")
            .expect("signing in opens a session");
        assert_eq!(session.ip_address.map(|network| network.ip()), Some(client));
        assert_eq!(
            session.ip_address.map(|network| network.prefix()),
            Some(128)
        );

        let counted: Option<i64> = redis
            .get(format!("ratelimit:login:ip:{}", ip_bucket(client)))
            .await
            .expect("GET");
        assert_eq!(counted, Some(1));
    }

    /// A reset request refused by Turnstile counts against the IP, never
    /// against the address it names; past the challenge, the address window
    /// fails closed.
    #[tokio::test]
    async fn the_address_window_of_a_reset_request_comes_after_turnstile() {
        let db = db().await;
        let mut redis = redis().await;
        let address = format!("{}@example.test", Uuid::now_v7().simple());
        let email_key = format!(
            "ratelimit:forgot:email:{}",
            hash_opaque_token(&address.to_lowercase())
        );
        let ip = fresh_ip();

        let guarded = app_with_config(&db, turnstile_on()).await;
        for _ in 0..4 {
            let (status, _, _) = post(
                &guarded,
                "/api/v1/auth/password/forgot",
                json!({ "email": address, "turnstile_token": "" }),
                ip,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        let by_address: Option<i64> = redis.get(&email_key).await.expect("GET");
        assert_eq!(
            by_address, None,
            "a failed challenge spends nothing of the address"
        );
        let by_ip: Option<i64> = redis
            .get(format!("ratelimit:forgot:ip:{}", ip_bucket(ip)))
            .await
            .expect("GET");
        assert_eq!(by_ip, Some(4));

        let open = app(&db).await;
        let _: () = redis.set(&email_key, "not-a-counter").await.expect("SET");
        let (status, _, body) = post(
            &open,
            "/api/v1/auth/password/forgot",
            json!({ "email": address, "turnstile_token": "" }),
            fresh_ip(),
            None,
        )
        .await;
        let _: () = redis.del(&email_key).await.expect("DEL");
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    }

    /// A reset request for an address no mail can go to is refused on its
    /// form alone: the same answer whether an account holds it or not, and
    /// no link is issued.
    #[tokio::test]
    async fn a_reset_request_for_an_address_no_mail_can_go_to_is_refused_on_its_form() {
        let db = db().await;
        let app = app(&db).await;
        let held = undeliverable(&unique("held"));
        let free = undeliverable(&unique("free"));

        for (held, free) in held.iter().zip(&free) {
            let holder = account_holding(&db, held).await;
            let mut answers = Vec::new();
            for address in [held, free] {
                let (status, _, body) = post(
                    &app,
                    "/api/v1/auth/password/forgot",
                    json!({ "email": address, "turnstile_token": "" }),
                    fresh_ip(),
                    None,
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "{address}: {body}"
                );
                answers.push(body);
            }
            assert_eq!(answers[0], refused_as_malformed("email"), "{held}");
            assert_eq!(answers[0], answers[1], "the same answer, taken or free");
            let links = auth_tokens::Entity::find()
                .filter(auth_tokens::Column::UserId.eq(holder))
                .all(&db)
                .await
                .expect("the lookup must succeed");
            assert!(links.is_empty(), "no link is issued");
        }
    }

    /// A made-up reset token is refused before the breach check runs: a
    /// compromised password with an unknown token is answered `token_invalid`.
    #[tokio::test]
    async fn an_unknown_reset_token_is_refused_before_the_breach_check() {
        let db = db().await;
        let mut config = config();
        config.check_pwned_passwords = true;
        let app = app_with_config(&db, config).await;

        let (status, _, body) = post(
            &app,
            "/api/v1/auth/password/reset",
            json!({ "token": "no-such-reset-token", "new_password": "Password123!" }),
            fresh_ip(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"], "token_invalid");
    }

    /// Verification is limited per IP, to sixty attempts.
    #[tokio::test]
    async fn email_verification_is_limited_per_ip() {
        let db = db().await;
        let app = app(&db).await;
        let mut redis = redis().await;
        let ip = fresh_ip();
        let key = format!("ratelimit:verify:ip:{}", ip_bucket(ip));
        let _: () = redis.set_ex(&key, 59, 3600).await.expect("SET");

        let mut answers = Vec::new();
        for _ in 0..2 {
            let (status, _, _) = post(
                &app,
                "/api/v1/auth/email/verify",
                json!({ "token": "any-token", "username": "anyone" }),
                ip,
                None,
            )
            .await;
            answers.push(status);
        }
        let _: () = redis.del(&key).await.expect("DEL");
        assert_eq!(
            answers,
            [
                StatusCode::UNPROCESSABLE_ENTITY,
                StatusCode::TOO_MANY_REQUESTS
            ]
        );
    }

    /// The resend IP window comes first: a request it refuses spends neither
    /// the handle nor the windows of the account.
    #[tokio::test]
    async fn the_resend_ip_window_comes_before_everything_else() {
        let db = db().await;
        let app = app(&db).await;
        let mut redis = redis().await;
        let (user, _, email) =
            account_at(&db, &format!("{}@example.test", unique("resend")), false).await;
        let handle =
            auth_token_service::issue(&db, user, email, TokenKind::EmailVerificationResend)
                .await
                .expect("a handle");
        let ip = fresh_ip();
        let key = format!("ratelimit:resend:ip:{}", ip_bucket(ip));
        let _: () = redis.set_ex(&key, 20, 3600).await.expect("SET");

        let body = json!({ "token": handle });
        let uri = "/api/v1/auth/email/resend";
        let (status, _, _) = post(&app, uri, body.clone(), ip, None).await;
        let _: () = redis.del(&key).await.expect("DEL");
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

        let (status, _, _) = post(&app, uri, body, fresh_ip(), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    /// Password changes are limited per account, and the limit fails closed.
    #[tokio::test]
    async fn password_changes_are_limited_per_account_and_fail_closed() {
        let db = db().await;
        let app = app(&db).await;
        let mut redis = redis().await;
        let (user, _, _) = account(&db, true).await;
        let key = format!("ratelimit:password_change:user:{user}");
        let body =
            json!({ "current_password": "wrong-password-12", "new_password": "Another-pass-34!" });
        let cookie = cookie_for(user);

        let _: () = redis.set_ex(&key, 10, 3600).await.expect("SET");
        let (limited, _, _) = post(
            &app,
            "/api/v1/auth/password/change",
            body.clone(),
            fresh_ip(),
            Some(&cookie),
        )
        .await;
        let _: () = redis.set(&key, "not-a-counter").await.expect("SET");
        let (unavailable, _, _) = post(
            &app,
            "/api/v1/auth/password/change",
            body,
            fresh_ip(),
            Some(&cookie),
        )
        .await;
        let _: () = redis.del(&key).await.expect("DEL");

        assert_eq!(limited, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(unavailable, StatusCode::SERVICE_UNAVAILABLE);
    }

    /// With Turnstile on, a sign-in that carries no token is refused with
    /// 400 turnstile_failed. The refusal is local: the secret below is not a
    /// real key, and no call to Cloudflare is needed to reach the answer.
    #[tokio::test]
    async fn an_empty_turnstile_token_is_refused_when_turnstile_is_on() {
        let db = db().await;
        let mut config = config();
        config.turnstile_site_key = Some("test-site-key".to_owned());
        config.turnstile_secret_key = Some("test-secret-key-never-sent".to_owned());
        let app = app_with_config(&db, config).await;

        let body = serde_json::json!({
            "username_or_email": format!("nobody-{}", Uuid::now_v7().simple()),
            "password": "long-enough-password",
            "turnstile_token": "",
        });
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request must build");
        // The rate limiter reads the peer address; the router normally gets it
        // from the listener.
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))));

        let response = app.oneshot(request).await.expect("router must answer");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body must be readable");
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).expect("the body must be JSON");
        assert_eq!(value["error"], "turnstile_failed");
    }

    // ---- Registration ---------------------------------------------------

    /// Registration never says whether an address has an account: the same
    /// answer, the same work, the same timing and the same account created
    /// whether the address is free, held by a verified account or held by a
    /// registration nobody confirmed. Only the address learns which, by mail. Every test runs
    /// in a throwaway database: the shared one has not run its setup, and
    /// registration is closed until it has.
    mod registration {
        use super::*;
        use crate::error::AppError;
        use crate::test_support::{
            Logs, MailSink, SentMail, app_with_background, in_scratch_database,
        };
        use domain::legal::{CURRENT_PRIVACY_VERSION, CURRENT_TERMS_VERSION};
        use sea_orm::{ConnectionTrait, PaginatorTrait, TransactionTrait};
        use services::background::BackgroundTasks;
        use std::time::{Duration, Instant};

        fn unique_name() -> String {
            format!("r{}", &Uuid::now_v7().simple().to_string()[1..])
        }

        fn free_address() -> String {
            format!("{}@example.test", unique_name())
        }

        fn registration(username: &str, email: &str) -> Value {
            json!({
                "username": username,
                "email": email,
                "password": PASSWORD,
                "legal": {
                    "terms_version": CURRENT_TERMS_VERSION,
                    "privacy_version": CURRENT_PRIVACY_VERSION,
                },
                "turnstile_token": "",
            })
        }

        /// The whole answer to a registration, from an IP of its own: status,
        /// headers and the body as bytes.
        async fn register(app: &axum::Router, body: Value) -> (StatusCode, HeaderMap, Vec<u8>) {
            let mut request = Request::builder()
                .method("POST")
                .uri("/api/v1/auth/register")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request must build");
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(fresh_ip(), 0)));
            let response = app
                .clone()
                .oneshot(request)
                .await
                .expect("router must answer");
            let status = response.status();
            let headers = response.headers().clone();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("the body must be readable");
            (status, headers, body.to_vec())
        }

        /// Asks for a reset link, answered the same whatever the address.
        async fn forgot(app: &axum::Router, address: &str) -> StatusCode {
            let body = json!({ "email": address, "turnstile_token": "" });
            let uri = "/api/v1/auth/password/forgot";
            post(app, uri, body, fresh_ip(), None).await.0
        }

        /// The work left after an answer depends on who holds the address: it
        /// does not run beside the caller's next request (see
        /// `BackgroundTasks::spawn_apart`).
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn the_work_about_an_address_waits_a_random_while() {
            in_scratch_database(|db| async move {
                let background = BackgroundTasks::new();
                let app = app_with_background(&db, config(), background.clone()).await;
                let body = async |path: &str| match path {
                    "register" => registration(&unique_name(), &free_address()),
                    "email/resend" => {
                        let address = free_address();
                        let (user, _, row) = account_at(&db, &address, false).await;
                        let kind = TokenKind::EmailVerificationResend;
                        let handle = auth_token_service::issue(&db, user, row, kind)
                            .await
                            .expect("a handle");
                        json!({ "token": handle })
                    }
                    _ => json!({ "email": free_address(), "turnstile_token": "" }),
                };

                for path in ["register", "password/forgot", "email/resend"] {
                    let mut longest = Duration::ZERO;
                    for _ in 0..6 {
                        let uri = format!("/api/v1/auth/{path}");
                        let body = body(path).await;
                        let (status, _, body) = post(&app, &uri, body, fresh_ip(), None).await;
                        assert_eq!(status, StatusCode::ACCEPTED, "{path}: {body}");
                        let answered = tokio::time::Instant::now();
                        let left = background
                            .wait_until(answered + Duration::from_secs(10))
                            .await;
                        assert_eq!(left, 0);
                        longest = longest.max(answered.elapsed());
                    }
                    assert!(longest > Duration::from_millis(50), "{path}: {longest:?}");
                }
            })
            .await;
        }

        /// What clients typed never reaches the logs, at any level, failures
        /// included: a mail server that quotes the address it refuses, a
        /// database that quotes the row, a password sent as a number, a sign-in
        /// that names nobody, a reset for an unknown address.
        #[tokio::test]
        async fn the_logs_hold_nothing_a_client_typed() {
            in_scratch_database(|db| async move {
                let logs = Logs::capture();
                let sink = MailSink::refusing().await;
                let app = app_with_config(&db, sink.config()).await;
                let canary = |what: &str| format!("canary-{what}-{}", Uuid::now_v7().simple());

                // The mail server refuses each of these, quoting the address.
                let address = format!("{}@example.test", canary("address"));
                let name = unique_name();
                assert_eq!(
                    register(&app, registration(&name, &address)).await.0,
                    StatusCode::ACCEPTED
                );
                let (user, _, _) = account_at(&db, &address, true).await;
                assert_eq!(forgot(&app, &address).await, StatusCode::ACCEPTED);

                // PostgreSQL quotes the address when a second account confirms
                // it, whatever the service checks before.
                let other = account_at(&db, &address, false).await.0;
                let refused = user_emails::Entity::update_many()
                    .col_expr(
                        user_emails::Column::VerifiedAt,
                        sea_orm::sea_query::Expr::current_timestamp(),
                    )
                    .filter(user_emails::Column::UserId.eq(other))
                    .exec(&db)
                    .await
                    .expect_err("the index refuses a second holder");
                assert!(
                    format!("{refused:?}").contains(&address),
                    "what is left out"
                );
                let _ = axum::response::IntoResponse::into_response(AppError::Db(refused));

                let unknown = format!("{}@example.test", canary("unknown"));
                assert_eq!(forgot(&app, &unknown).await, StatusCode::ACCEPTED);
                let (status, _) = login_with(&app, &canary("name"), &canary("password")).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED);

                let number = 918_273_645_546_372_u64;
                let mut body = login_body("somebody", "", "");
                body["password"] = json!(number);
                let extra = canary("field");
                let mut unexpected = login_body("somebody", PASSWORD, "");
                unexpected[&extra] = json!(1);
                for body in [body, unexpected] {
                    let (status, _, _) =
                        post(&app, "/api/v1/auth/login", body, fresh_ip(), None).await;
                    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
                }
                sink.settle().await;

                let text = logs.text();
                for canary in ["canary-", &number.to_string()] {
                    let held: Vec<&str> = text.lines().filter(|l| l.contains(canary)).collect();
                    assert!(held.is_empty(), "{held:#?}");
                }
                // And they still say what happened, to whom.
                for told in [
                    "the mail server answered 550",
                    &user.to_string(),
                    "SQLSTATE 23505, constraint idx_unique_verified_email",
                    "address_pseudonym=",
                    "password, line 1 column",
                ] {
                    assert!(text.contains(told), "{told:?} is missing from:\n{text}");
                }
            })
            .await;
        }

        /// The upper bounds of a sign-in: past them the request is refused as
        /// it stands, whether the account exists or not. A password under the
        /// length of a new one is only a wrong password, and U+0000 names
        /// nobody.
        #[tokio::test]
        async fn a_sign_in_past_its_bounds_is_refused_whoever_it_names() {
            let db = db().await;
            let app = app(&db).await;
            let (_, username, _) = account(&db, true).await;

            for name in [username.as_str(), "nobody-by-that-name"] {
                let (status, body) = login_with(&app, name, &"p".repeat(129)).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
                assert_eq!(body["fields"], json!({ "password": ["length"] }));

                for password in ["short".to_owned(), "p".repeat(128)] {
                    let (status, _) = login_with(&app, name, &password).await;
                    assert_eq!(status, StatusCode::UNAUTHORIZED, "{password}");
                }
            }
            let (status, body) = login(&app, &"n".repeat(255)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(body["fields"], json!({ "username_or_email": ["length"] }));
            let (status, _) = login(&app, &format!("{username}\0")).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        /// A new name cannot read as the id of an account, in either case; one
        /// taken before that rule still signs in.
        #[tokio::test]
        async fn a_name_that_reads_as_an_account_id_is_refused() {
            in_scratch_database(|db| async move {
                let app = app(&db).await;
                let id = Uuid::now_v7().simple().to_string();
                for name in [id.clone(), id.to_uppercase()] {
                    let (status, _, body) =
                        register(&app, registration(&name, &free_address())).await;
                    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
                    let body = String::from_utf8_lossy(&body);
                    assert!(body.contains("username_reads_as_an_id"), "{body}");
                }
                assert_eq!(users::Entity::find().count(&db).await.expect("counts"), 0);

                let (user, _, _) = account(&db, true).await;
                users::ActiveModel {
                    id: Set(user),
                    username: Set(id.clone()),
                    ..Default::default()
                }
                .update(&db)
                .await
                .expect("an earlier name");
                let (status, _, body) = post(
                    &app,
                    "/api/v1/auth/login",
                    login_body(&id, PASSWORD, ""),
                    fresh_ip(),
                    None,
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{body}");
            })
            .await;
        }

        /// An address no mail can go to is refused on its form alone, before
        /// anything else runs: the same status, headers and body whether an
        /// account holds it or not, and no account, no mail.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn an_address_no_mail_can_go_to_is_refused_whether_taken_or_free() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let held = undeliverable(&unique_name());
                let free = undeliverable(&unique_name());

                for (held, free) in held.iter().zip(&free) {
                    account_holding(&db, held).await;
                    let mut answers = Vec::new();
                    for address in [held, free] {
                        let username = unique_name();
                        let (status, mut headers, body) =
                            register(&app, registration(&username, address)).await;
                        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{address}");
                        assert!(!exists(&db, &username).await, "{address}: no account");
                        headers.remove(header::DATE);
                        answers.push((headers, body));
                    }
                    let body: Value =
                        serde_json::from_slice(&answers[0].1).expect("the body must be JSON");
                    assert_eq!(body, refused_as_malformed("email"), "{held}");
                    assert_eq!(answers[0], answers[1], "the same answer, taken or free");
                    assert!(answers[0].0.get(header::SET_COOKIE).is_none(), "no cookie");
                }
                assert!(sink.settle().await.is_empty(), "no mail went out");
            })
            .await;
        }

        /// Not the password of the accounts `account` makes.
        const OTHER: &str = "another-test-password-2!";

        async fn login(app: &axum::Router, identifier: &str) -> (StatusCode, Value) {
            login_with(app, identifier, PASSWORD).await
        }

        async fn login_with(
            app: &axum::Router,
            identifier: &str,
            password: &str,
        ) -> (StatusCode, Value) {
            let body = login_body(identifier, password, "");
            let (status, _, body) = post(app, "/api/v1/auth/login", body, fresh_ip(), None).await;
            (status, body)
        }

        async fn exists(db: &DatabaseConnection, username: &str) -> bool {
            users::Entity::find()
                .filter(users::Column::Username.eq(username))
                .one(db)
                .await
                .expect("the lookup must succeed")
                .is_some()
        }

        fn to<'a>(mails: &'a [SentMail], address: &str) -> Vec<&'a SentMail> {
            mails
                .iter()
                .filter(|mail| mail.to.iter().any(|to| to == address))
                .collect()
        }

        /// The key the cap on sign-up mail counts an address under, written out
        /// here so that a drift in its name shows.
        fn cap_key(address: &str) -> String {
            format!(
                "ratelimit:mail:signup:{}",
                hash_opaque_token(&address.trim().to_lowercase())
            )
        }

        /// The same status, headers and body, and no cookie, whether the
        /// address is free, verified or pending. Nor does anything that can be
        /// tried afterwards tell: the username is taken, a sign-in with it
        /// asks to confirm the address, one with the address is refused.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn nothing_tells_a_free_address_from_a_taken_one() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let (_, _, verified) = account(&db, true).await;
                let (_, _, waiting) = account(&db, false).await;

                let mut answers = Vec::new();
                let mut usernames = Vec::new();
                let addresses = [free_address(), verified, waiting];
                for address in &addresses {
                    let username = unique_name();
                    let mut request = registration(&username, address);
                    request["password"] = json!(OTHER);
                    answers.push(register(&app, request).await);
                    usernames.push(username);
                }

                let (status, headers, body) = &answers[0];
                assert_eq!(*status, StatusCode::ACCEPTED);
                assert!(body.is_empty(), "no body");
                assert!(headers.get(header::SET_COOKIE).is_none(), "no cookie");
                for answer in &answers[1..] {
                    assert_eq!(answer, &answers[0], "the same answer whatever the address");
                }

                for (username, address) in usernames.iter().zip(&addresses) {
                    let (again, _, _) =
                        register(&app, registration(username, &free_address())).await;
                    assert_eq!(again, StatusCode::CONFLICT, "the username is taken");

                    let (by_name, mut body) = login_with(&app, username, OTHER).await;
                    assert_eq!(by_name, StatusCode::FORBIDDEN);
                    let handle = body["resend_token"].take();
                    assert!(handle.is_string(), "a way to ask for another mail");
                    assert_eq!(
                        body,
                        json!({ "error": "email_not_verified", "resend_token": null })
                    );

                    let (by_address, body) = login_with(&app, address, OTHER).await;
                    assert_eq!(by_address, StatusCode::UNAUTHORIZED);
                    assert_eq!(body, json!({ "error": "invalid_credentials" }));
                }

                sink.wait_for(3).await;
                db.close().await.ok();
            })
            .await;
        }

        /// An address nobody verified gets the verification link of the new
        /// account, another registration waiting on it or not; a verified one,
        /// the way back in, and no link that could confirm anything.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn each_address_gets_its_own_mail_and_nothing_else() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let (verified_id, _, verified) = account(&db, true).await;
                let (pending_id, _, pending) = account(&db, false).await;
                let free = free_address();

                for address in [&free, &verified, &pending] {
                    register(&app, registration(&unique_name(), address)).await;
                }
                sink.wait_for(3).await;
                let mails = sink.settle().await;
                assert_eq!(mails.len(), 3, "one mail per registration, got {mails:#?}");

                let [verification] = to(&mails, &free)[..] else {
                    panic!("one mail to the free address, got {mails:#?}");
                };
                assert_eq!(verification.subject, "Confirm your email address");
                assert!(
                    verification
                        .text
                        .contains("http://localhost/auth/email/verify#token=")
                );

                let [notice] = to(&mails, &verified)[..] else {
                    panic!("one mail to the verified address, got {mails:#?}");
                };
                assert_eq!(notice.subject, "Someone registered with your address");
                assert!(notice.text.contains("http://localhost/login"));
                assert!(notice.text.contains("http://localhost/forgot-password"));
                assert!(!notice.text.contains("token"), "no token: {}", notice.text);

                let [other] = to(&mails, &pending)[..] else {
                    panic!("one mail to the pending address, got {mails:#?}");
                };
                assert_eq!(other.subject, verification.subject);
                assert!(other.text.contains("/auth/email/verify#token="));

                // Nothing was issued that could confirm, or open, the accounts that
                // were there.
                for holder in [verified_id, pending_id] {
                    let issued = auth_tokens::Entity::find()
                        .filter(auth_tokens::Column::UserId.eq(holder))
                        .count(&db)
                        .await
                        .expect("the count must succeed");
                    assert_eq!(issued, 0, "no token for the holder of a taken address");
                }

                db.close().await.ok();
            })
            .await;
        }

        /// Every mail goes under a daily cap of its own on the address: past
        /// it, or with the limiter failing, the answer is the same, no mail goes out, and no
        /// link is issued that nobody would get.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn the_daily_cap_holds_the_notice_back_and_fails_closed() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let (_, _, capped) = account(&db, true).await;
                let (_, _, broken) = account(&db, true).await;
                let (_, _, control) = account(&db, true).await;
                let capped_free = free_address();
                let mut redis = super::redis().await;
                for address in [&capped, &capped_free] {
                    let _: () = redis
                        .set_ex(cap_key(address), 5, 3600)
                        .await
                        .expect("the cap must be filled");
                }
                // A value INCR refuses: the limiter answers with an error.
                let _: () = redis
                    .set_ex(cap_key(&broken), "not-a-number", 3600)
                    .await
                    .expect("the cap must be broken");

                for address in [&capped, &capped_free, &broken, &control] {
                    let (status, _, _) =
                        register(&app, registration(&unique_name(), address)).await;
                    assert_eq!(
                        status,
                        StatusCode::ACCEPTED,
                        "the same answer for {address}"
                    );
                }
                sink.wait_for(1).await;
                let mails = sink.settle().await;

                let recipients: Vec<&str> = mails
                    .iter()
                    .flat_map(|mail| mail.to.iter().map(String::as_str))
                    .collect();
                assert_eq!(
                    recipients,
                    [control.as_str()],
                    "only the address under the cap gets mail"
                );
                let issued = auth_tokens::Entity::find()
                    .count(&db)
                    .await
                    .expect("the count must succeed");
                assert_eq!(issued, 0, "no link for a mail that did not go out");

                db.close().await.ok();
            })
            .await;
        }

        /// A taken username is the one explicit refusal, and it comes first:
        /// the same `username_taken` whether its address is taken or free.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_taken_username_is_refused_whatever_the_address() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let (_, username, address) = account(&db, true).await;

                for email in [address, free_address()] {
                    let (status, _, body) = register(&app, registration(&username, &email)).await;
                    assert_eq!(status, StatusCode::CONFLICT, "for {email}");
                    let body: Value = serde_json::from_slice(&body).expect("the body must be JSON");
                    assert_eq!(body["error"], "username_taken", "for {email}");
                }
                assert!(
                    sink.settle().await.is_empty(),
                    "a refused registration mails nobody"
                );

                db.close().await.ok();
            })
            .await;
        }

        /// Two registrations racing for one free address: two accounts, the
        /// same answer to both, and a link for each.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn two_registrations_racing_for_an_address_get_the_same_answer() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let address = free_address();
                let (first, second) = (unique_name(), unique_name());

                let (a, b) = tokio::join!(
                    register(&app, registration(&first, &address)),
                    register(&app, registration(&second, &address)),
                );

                assert_eq!(a.0, StatusCode::ACCEPTED);
                assert_eq!(a, b, "the same answer to both");
                assert!(exists(&db, &first).await && exists(&db, &second).await);

                sink.wait_for(2).await;
                assert_eq!(to(&sink.settle().await, &address).len(), 2);
                db.close().await.ok();
            })
            .await;
        }

        async fn email_route(app: &axum::Router, route: &str, body: Value) -> (StatusCode, Value) {
            let uri = format!("/api/v1/auth/email/{route}");
            let (status, _, body) = post(app, &uri, body, fresh_ip(), None).await;
            (status, body)
        }

        async fn confirm(app: &axum::Router, link: &str, username: &str) -> (StatusCode, Value) {
            let body = json!({ "token": link, "username": username });
            email_route(app, "verify", body).await
        }

        async fn preview(app: &axum::Router, link: &str) -> (StatusCode, Value) {
            email_route(app, "preview", json!({ "token": link })).await
        }

        /// An unconfirmed account at `address` and a token of `kind` for it.
        async fn pending(
            db: &DatabaseConnection,
            address: &str,
            kind: TokenKind,
        ) -> (Uuid, String, String) {
            let (user, username, email) = account_at(db, address, false).await;
            let token = auth_token_service::issue(db, user, email, kind)
                .await
                .expect("a token");
            (user, username, token)
        }

        async fn age(db: &DatabaseConnection, token: &str, column: auth_tokens::Column) {
            auth_tokens::Entity::update_many()
                .col_expr(
                    column,
                    sea_orm::sea_query::Expr::cust("now() - interval '1 minute'"),
                )
                .filter(auth_tokens::Column::TokenHash.eq(hash_opaque_token(token)))
                .exec(db)
                .await
                .expect("the token must update");
        }

        fn refused(code: &str) -> (StatusCode, Value) {
            (StatusCode::UNPROCESSABLE_ENTITY, json!({ "error": code }))
        }

        /// The token of the last verification link `address` received.
        fn mailed_link(mails: &[SentMail], address: &str) -> String {
            to(mails, address)
                .last()
                .and_then(|mail| mail.text.split("/auth/email/verify#token=").nth(1))
                .and_then(|rest| rest.split_whitespace().next())
                .expect("a verification link")
                .to_owned()
        }

        /// The first of two accounts to confirm an address keeps it, even when
        /// both do at once. The other one learns why, from a link only the
        /// mailbox got, and otherwise looks like any unconfirmed account: it
        /// keeps its username and is still asked to confirm.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn one_account_confirms_an_address() {
            in_scratch_database(|db| async move {
                let app = app(&db).await;
                for _ in 0..5 {
                    let address = free_address();
                    let mut accounts = Vec::new();
                    for _ in 0..2 {
                        let (_, username, link) =
                            pending(&db, &address, TokenKind::EmailVerification).await;
                        accounts.push((username, link));
                    }

                    let (a, b) = tokio::join!(
                        confirm(&app, &accounts[0].1, &accounts[0].0),
                        confirm(&app, &accounts[1].1, &accounts[1].0)
                    );

                    let taken = (
                        StatusCode::CONFLICT,
                        json!({ "error": "email_already_confirmed" }),
                    );
                    let (winner, loser) = if a.0 == StatusCode::NO_CONTENT {
                        assert_eq!(b, taken);
                        (&accounts[0], &accounts[1])
                    } else {
                        assert_eq!((b.0, a), (StatusCode::NO_CONTENT, taken.clone()));
                        (&accounts[1], &accounts[0])
                    };
                    assert_eq!(
                        confirm(&app, &winner.1, &winner.0).await.0,
                        StatusCode::NO_CONTENT
                    );
                    assert_eq!(
                        confirm(&app, &loser.1, &loser.0).await,
                        taken,
                        "however often"
                    );
                    assert_eq!(login(&app, &winner.0).await.0, StatusCode::OK);
                    assert_eq!(login(&app, &loser.0).await.0, StatusCode::FORBIDDEN);
                    assert_eq!(
                        users::Entity::find()
                            .filter(users::Column::Username.eq(loser.0.clone()))
                            .count(&db)
                            .await
                            .expect("the count must succeed"),
                        1
                    );
                }
                db.close().await.ok();
            })
            .await;
        }

        /// Opening a link confirms nothing: it names the account it was sent
        /// for and the others waiting on the address, and nobody else's. The
        /// handle a sign-in gives opens nothing.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_link_says_what_it_would_confirm_and_confirms_nothing() {
            in_scratch_database(|db| async move {
                let app = app(&db).await;
                let address = free_address();
                let link = TokenKind::EmailVerification;
                let (_, mine, _) = pending(&db, &address, link).await;
                let (_, theirs, token) = pending(&db, &address, link).await;
                let (_, _, handle) =
                    pending(&db, &address, TokenKind::EmailVerificationResend).await;
                account(&db, false).await;

                for usable in [true, true, false] {
                    if !usable {
                        age(&db, &token, auth_tokens::Column::ExpiresAt).await;
                    }
                    let (status, body) = preview(&app, &token).await;
                    assert_eq!(status, StatusCode::OK);
                    assert_eq!(body["account"]["username"], theirs.as_str());
                    assert_eq!(body["confirmed"], false);
                    assert_eq!(body["usable"], usable, "opening it does not use it up");
                    assert_eq!(body["others"].as_array().map(Vec::len), Some(2));
                    assert_eq!(body["others"][1]["username"], mine.as_str(), "latest first");
                    assert_eq!(body["more"], false);
                }
                let confirmed = user_emails::Entity::find()
                    .filter(user_emails::Column::VerifiedAt.is_not_null())
                    .count(&db)
                    .await
                    .expect("the count must succeed");
                assert_eq!(confirmed, 0);

                for unknown in [handle.as_str(), "made-up"] {
                    assert_eq!(preview(&app, unknown).await, refused("token_invalid"));
                }
                db.close().await.ok();
            })
            .await;
        }

        /// The list is cut at twenty, and says so.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_crowded_address_lists_twenty_accounts() {
            in_scratch_database(|db| async move {
                let app = app(&db).await;
                let address = free_address();
                let (_, _, token) = pending(&db, &address, TokenKind::EmailVerification).await;
                for expected in [(20, false), (20, true)] {
                    let missing = if expected.1 { 1 } else { 20 };
                    for _ in 0..missing {
                        account_at(&db, &address, false).await;
                    }
                    let (_, body) = preview(&app, &token).await;
                    let listed = body["others"].as_array().expect("a list").len();
                    assert_eq!((listed, body["more"] == true), expected);
                }
                db.close().await.ok();
            })
            .await;
        }

        /// Of two accounts waiting on an address, a link confirms the one that
        /// is named, whichever it was sent for, and no account of another
        /// address. The other one is then refused, by its own link too.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_link_confirms_the_account_that_was_chosen() {
            in_scratch_database(|db| async move {
                let app = app(&db).await;
                let address = free_address();
                let link = TokenKind::EmailVerification;
                let (_, theirs, token) = pending(&db, &address, link).await;
                let (_, mine, _) = pending(&db, &address, link).await;
                let (_, elsewhere, _) = account(&db, false).await;

                let (status, _) = email_route(&app, "verify", json!({ "token": token })).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "an account is named"
                );
                for other in [elsewhere.as_str(), "nobody-at-all"] {
                    assert_eq!(confirm(&app, &token, other).await, refused("token_invalid"));
                }

                assert_eq!(confirm(&app, &token, &mine).await.0, StatusCode::NO_CONTENT);
                assert_eq!(login(&app, &mine).await.0, StatusCode::OK);
                assert_eq!(login(&app, &elsewhere).await.0, StatusCode::FORBIDDEN);
                assert_eq!(login(&app, &theirs).await.0, StatusCode::FORBIDDEN);
                let taken = (
                    StatusCode::CONFLICT,
                    json!({ "error": "email_already_confirmed" }),
                );
                assert_eq!(preview(&app, &token).await, taken);
                db.close().await.ok();
            })
            .await;
        }

        /// The owner of a mailbox who confirmed someone else's account by
        /// mistake takes it over with a reset: the sessions opened meanwhile
        /// end, and the password that opened them no longer works.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_reset_takes_back_an_account_confirmed_by_mistake() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let address = free_address();
                let intruder = unique_name();
                register(&app, registration(&intruder, &address)).await;
                let link = mailed_link(&sink.wait_for(1).await, &address);
                assert_eq!(
                    confirm(&app, &link, &intruder).await.0,
                    StatusCode::NO_CONTENT
                );

                let mut sessions = Vec::new();
                let mut device = String::new();
                for identifier in [&intruder, &address] {
                    let (status, headers) =
                        sign_in(&app, identifier, PASSWORD, fresh_ip(), None).await;
                    assert_eq!(status, StatusCode::OK);
                    sessions.push(set_cookie(&headers, "refresh_token"));
                    device = set_cookie(&headers, "known_device");
                }

                let forgot = json!({ "email": address, "turnstile_token": "" });
                let uri = "/api/v1/auth/password/forgot";
                post(&app, uri, forgot, fresh_ip(), None).await;
                let mails = sink.wait_for(2).await;
                let reset = mails[1].text.split("#token=").nth(1).expect("a reset link");
                let reset = reset.split_whitespace().next().expect("a token");
                let mine = "Mine-from-now-on-42!";
                let body = json!({ "token": reset, "new_password": mine });
                let uri = "/api/v1/auth/password/reset";
                let (status, _, _) = post(&app, uri, body, fresh_ip(), None).await;
                assert_eq!(status, StatusCode::NO_CONTENT);

                for session in &sessions {
                    let uri = "/api/v1/auth/refresh";
                    let (status, _, _) =
                        post(&app, uri, json!({}), fresh_ip(), Some(session)).await;
                    assert_eq!(status, StatusCode::UNAUTHORIZED, "every session ended");
                }
                let (theirs, _) =
                    sign_in(&app, &intruder, PASSWORD, fresh_ip(), Some(&device)).await;
                assert_eq!(theirs, StatusCode::UNAUTHORIZED);
                for identifier in [&intruder, &address] {
                    let (ours, _) = sign_in(&app, identifier, mine, fresh_ip(), None).await;
                    assert_eq!(ours, StatusCode::OK);
                }
                db.close().await.ok();
            })
            .await;
        }

        async fn resend(app: &axum::Router, body: Value) -> (StatusCode, Value) {
            email_route(app, "resend", body).await
        }

        /// A handle proves a password: it is worth one mail within its hour,
        /// for its own account.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_handle_is_worth_one_mail() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let address = free_address();
                let kind = TokenKind::EmailVerificationResend;
                let (_, _, handle) = pending(&db, &address, kind).await;
                let (_, other, expired) = pending(&db, &address, kind).await;
                age(&db, &expired, auth_tokens::Column::ExpiresAt).await;

                let naming = json!({ "token": handle, "username": other });
                assert_eq!(resend(&app, naming).await, refused("token_invalid"));
                let (status, _) = resend(&app, json!({ "token": handle })).await;
                assert_eq!(status, StatusCode::ACCEPTED);
                for (token, code) in [(&handle, "token_consumed"), (&expired, "token_expired")] {
                    assert_eq!(resend(&app, json!({ "token": token })).await, refused(code));
                }

                sink.wait_for(1).await;
                assert_eq!(sink.settle().await.len(), 1);
                db.close().await.ok();
            })
            .await;
        }

        /// Signing in again gives a new handle, not a new allowance: one mail
        /// a minute and five an hour for the account. A refused request leaves
        /// the handle good for later.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn an_account_gets_one_link_a_minute_and_five_an_hour() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let (user, username, _) = account(&db, false).await;
                let mut redis = super::redis().await;
                let burst = format!("ratelimit:resend:burst:user:{user}");

                for sent in 0..6 {
                    let (_, mut body) = login(&app, &username).await;
                    let handle = json!({ "token": body["resend_token"].take() });
                    let (status, _) = resend(&app, handle.clone()).await;
                    if sent == 5 {
                        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "the sixth");
                        break;
                    }
                    assert_eq!(status, StatusCode::ACCEPTED);

                    let (_, mut body) = login(&app, &username).await;
                    let again = json!({ "token": body["resend_token"].take() });
                    let (status, _) = resend(&app, again).await;
                    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "within the minute");
                    let _: () = redis.del(&burst).await.expect("DEL");
                }

                sink.wait_for(5).await;
                assert_eq!(sink.settle().await.len(), 5);
                db.close().await.ok();
            })
            .await;
        }

        /// Once others used up the day's mail to an address, a handle still
        /// answers `202`, and the link the mailbox already has still works:
        /// no new one was issued that nobody would get. That link also asks for
        /// more, for any account waiting on the address: it was received there.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn the_owner_of_a_flooded_mailbox_still_gets_in() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let address = free_address();
                let (user, _, received) =
                    pending(&db, &address, TokenKind::EmailVerification).await;
                let (_, mine, handle) =
                    pending(&db, &address, TokenKind::EmailVerificationResend).await;
                let _: () = super::redis()
                    .await
                    .set_ex(cap_key(&address), 5, 3600)
                    .await
                    .expect("the cap must be filled");

                let (status, _) = resend(&app, json!({ "token": handle })).await;
                assert_eq!(status, StatusCode::ACCEPTED);
                assert!(sink.settle().await.is_empty(), "past the cap");
                let links = verification_tokens(&db, user).await;
                assert!(links.iter().all(|link| link.used_at.is_none()));

                age(&db, &received, auth_tokens::Column::ExpiresAt).await;
                age(&db, &received, auth_tokens::Column::UsedAt).await;
                let mut redis = super::redis().await;
                let owner = users::Entity::find()
                    .filter(users::Column::Username.eq(mine.clone()))
                    .one(&db)
                    .await
                    .expect("the lookup must succeed")
                    .expect("the account");
                let burst = format!("ratelimit:resend:burst:user:{}", owner.id);
                let _: () = redis.del(burst).await.expect("DEL");
                let asked = json!({ "token": received, "username": mine });
                assert_eq!(resend(&app, asked).await.0, StatusCode::ACCEPTED);
                let mails = sink.wait_for(1).await;
                assert!(mails[0].text.contains(&mine), "names the account");
                let link = mailed_link(&mails, &address);
                assert_eq!(confirm(&app, &link, &mine).await.0, StatusCode::NO_CONTENT);
                db.close().await.ok();
            })
            .await;
        }

        /// Asked again for an address another account verified meanwhile, the
        /// answer is the same, and the holder gets the notice.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_resend_does_not_say_the_address_is_verified_elsewhere() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let (_, _, taken) = account(&db, true).await;
                let kind = TokenKind::EmailVerificationResend;

                let mut answers = Vec::new();
                for address in [&taken, &free_address()] {
                    let (_, _, handle) = pending(&db, address, kind).await;
                    answers.push(resend(&app, json!({ "token": handle })).await);
                }
                assert_eq!(answers[0].0, StatusCode::ACCEPTED);
                assert_eq!(answers[0], answers[1]);

                let mails = sink.wait_for(2).await;
                let notice = to(&mails, &taken);
                assert_eq!(notice.len(), 1);
                assert!(!notice[0].text.contains("token"), "{}", notice[0].text);
                db.close().await.ok();
            })
            .await;
        }

        /// The reset request never waits for the address to be looked up: the
        /// table is locked, and the answer comes back all the same.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_reset_request_is_answered_before_the_address_is_looked_up() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let (_, _, verified) = account(&db, true).await;
                let (_, _, waiting) = account(&db, false).await;
                let lock = db.begin().await.expect("a transaction");
                lock.execute_unprepared("LOCK TABLE user_emails IN ACCESS EXCLUSIVE MODE")
                    .await
                    .expect("the table must lock");

                for address in [&verified, &waiting, &free_address()] {
                    let (status, _, _) = tokio::time::timeout(
                        Duration::from_secs(3),
                        post(
                            &app,
                            "/api/v1/auth/password/forgot",
                            json!({ "email": address, "turnstile_token": "" }),
                            fresh_ip(),
                            None,
                        ),
                    )
                    .await
                    .expect("the answer must not wait for the address");
                    assert_eq!(status, StatusCode::ACCEPTED);
                }
                lock.commit().await.expect("the lock is released");

                sink.wait_for(1).await;
                let mails = sink.settle().await;
                assert_eq!(mails.len(), 1, "{mails:#?}");
                assert_eq!(to(&mails, &verified).len(), 1, "the verified address alone");
                db.close().await.ok();
            })
            .await;
        }

        /// The mail goes out in a task of its own in every case: a mail server
        /// that never answers holds no registration up.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn no_mail_holds_the_answer_up() {
            in_scratch_database(|db| async move {
                // Accepts the connection and never greets.
                let silent =
                    std::net::TcpListener::bind("127.0.0.1:0").expect("a port must be free");
                let mut config = MailSink::start().await.config();
                config.smtp_port = silent.local_addr().expect("an address").port();
                let app = app_with_config(&db, config).await;
                let (_, _, verified) = account(&db, true).await;
                let (_, _, waiting) = account(&db, false).await;

                for address in [free_address(), verified, waiting] {
                    let (status, _, _) = tokio::time::timeout(
                        Duration::from_secs(3),
                        register(&app, registration(&unique_name(), &address)),
                    )
                    .await
                    .expect("the answer must not wait for the mail");
                    assert_eq!(status, StatusCode::ACCEPTED);
                }
                let kind = TokenKind::EmailVerificationResend;
                let (_, _, handle) = pending(&db, &free_address(), kind).await;
                let (status, _) = tokio::time::timeout(
                    Duration::from_secs(3),
                    resend(&app, json!({ "token": handle })),
                )
                .await
                .expect("the answer must not wait for the mail");
                assert_eq!(status, StatusCode::ACCEPTED);

                drop(silent);
                db.close().await.ok();
            })
            .await;
        }

        /// The Argon2 hash runs whatever the address: an answer that came back
        /// faster for a taken one would say it was taken.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_taken_address_takes_as_long_to_answer() {
            in_scratch_database(|db| async move {
                let sink = MailSink::start().await;
                let app = app_with_config(&db, sink.config()).await;
                let (_, _, taken) = account(&db, true).await;

                let mut free_times = Vec::new();
                let mut taken_times = Vec::new();
                for _ in 0..3 {
                    let started = Instant::now();
                    register(&app, registration(&unique_name(), &free_address())).await;
                    free_times.push(started.elapsed());
                    let started = Instant::now();
                    register(&app, registration(&unique_name(), &taken)).await;
                    taken_times.push(started.elapsed());
                }
                free_times.sort();
                taken_times.sort();

                // Generous: the hash dominates both, and a taken address that
                // skipped it would answer several times faster.
                assert!(
                    taken_times[1] * 2 >= free_times[1],
                    "a taken address answered in {:?}, a free one in {:?}",
                    taken_times,
                    free_times
                );

                sink.wait_for(6).await;
                db.close().await.ok();
            })
            .await;
        }
    }

    /// The refresh limits: past either window the answer is a 429 with its
    /// delay, and the token is not spent, so the session goes on once the
    /// window has passed.
    #[tokio::test]
    async fn a_limited_refresh_keeps_the_session() {
        let db = db().await;
        let app = app(&db).await;
        let mut redis = redis().await;
        let (id, username, _) = account(&db, true).await;
        let (status, headers, _) = post(
            &app,
            "/api/v1/auth/login",
            login_body(&username, PASSWORD, ""),
            fresh_ip(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let cookie = set_cookie(&headers, "refresh_token");

        let ip = fresh_ip();
        for (key, limit) in [
            (format!("ratelimit:refresh:ip:{}", ip_bucket(ip)), 600),
            (format!("ratelimit:refresh:user:{id}"), 60),
        ] {
            let _: () = redis.set_ex(&key, limit, 120).await.expect("must seed");
            let (status, headers, body) =
                post(&app, "/api/v1/auth/refresh", json!({}), ip, Some(&cookie)).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{key}");
            assert_eq!(body["error"], "rate_limited");
            assert!(headers.contains_key(header::RETRY_AFTER));
            let _: () = redis.del(&key).await.expect("must clear");
        }

        let (status, _, _) = post(&app, "/api/v1/auth/refresh", json!({}), ip, Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK, "the token was not spent");
    }

    /// A made-up token spends the address's window alone: with no account
    /// behind it there is no other to count.
    #[tokio::test]
    async fn an_unknown_refresh_token_counts_against_its_address() {
        let app = app(&db().await).await;
        let ip = fresh_ip();
        let (status, _, _) = post(
            &app,
            "/api/v1/auth/refresh",
            json!({}),
            ip,
            Some("refresh_token=made-up"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let count: i64 = redis()
            .await
            .get(format!("ratelimit:refresh:ip:{}", ip_bucket(ip)))
            .await
            .expect("must read");
        assert_eq!(count, 1);
    }
}

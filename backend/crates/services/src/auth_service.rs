use std::net::IpAddr;

// crates/services/src/auth_service.rs
use super::{blocked_email_service, email_service, jwt_service, password_service, session_service};
use crate::account_password::{self, PasswordProof, PasswordWriteError};
use crate::background::BackgroundTasks;
use crate::blocked_email_service::BlockedEmailError;
use crate::config::Config;
use crate::rate_limit_service::{self, LoginAttempt, LoginReservation, RateLimitDecision};
use crate::session_service::SessionError;
use crate::turnstile_service::TurnstileAction;
use crate::{
    audit_service, auth_token_service, instance_service, known_device, legal_service,
    token_service, turnstile_service,
};
use chrono::Utc;
use domain::types::{RevokedReason, TokenKind};
use domain::{
    dto::auth::{
        EmailPreviewResponse, LoggedInUser, LoginIdentifier, LoginRequest, PendingAccount,
        RegisterRequest, SessionContext,
    },
    dto::legal::LegalAcceptanceInput,
    entities::{auth_tokens, reserved_usernames, user_emails, users},
};
use jsonwebtoken::EncodingKey;
use redis::aio::ConnectionManager;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionTrait, prelude::DateTimeWithTimeZone, sea_query::Expr,
};
use sea_orm::{DbErr, SqlErr};
use thiserror::Error;
use uuid::Uuid;

/// Whether `err` is a violation of the unique constraint `constraint`: the
/// real uniqueness guarantee, which the advisory checks before an insert
/// only anticipate.
pub(crate) fn violates(err: &DbErr, constraint: &str) -> bool {
    matches!(err.sql_err(), Some(SqlErr::UniqueConstraintViolation(detail)) if detail.contains(constraint))
}

/// The partial unique index over the verified addresses: only one account
/// ever confirms an address, any number can wait on it.
pub(crate) const VERIFIED_ADDRESS_INDEX: &str = "idx_unique_verified_email";

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("email domain is not allowed")]
    BlockedEmail(#[from] BlockedEmailError),

    /// A window of `rate_limit_service` checked inside the service, after
    /// Turnstile: the sign-ins of an identifier, the reset requests of an
    /// address.
    #[error("rate limit exceeded")]
    RateLimited { retry_after_secs: u64 },

    /// A window that fails closed could not be read.
    #[error("rate limiter unavailable")]
    LimiterUnavailable,

    #[error("public signup is disabled")]
    PublicSignupDisabled,

    #[error("username is already taken")]
    UsernameTaken,

    #[error("username is reserved")]
    UsernameReserved,

    #[error("email is invalid")]
    InvalidEmail,

    /// Another account confirmed the address first. Only told to whoever
    /// presents a link mailed to it.
    #[error("the address was confirmed by another account")]
    AddressAlreadyConfirmed,

    #[error("credentials are invalid")]
    InvalidCredentials,

    #[error("email is not verified")]
    EmailNotVerified { resend_token: String },

    #[error("account is suspended")]
    AccountSuspended {
        until: Option<DateTimeWithTimeZone>,
        reason: Option<String>,
    },

    #[error("account is pending deletion")]
    PendingDeletion,

    #[error(transparent)]
    Password(#[from] password_service::PasswordError),

    #[error("password appears in known breaches")]
    PasswordCompromised,

    #[error("new password must be different from the old one")]
    PasswordUnchanged,

    #[error("refresh token is invalid or expired")]
    InvalidRefreshToken,

    #[error(transparent)]
    Session(#[from] session_service::SessionError),

    #[error(transparent)]
    Email(#[from] email_service::EmailError),

    #[error(transparent)]
    AuthToken(#[from] auth_token_service::AuthTokenError),

    #[error(transparent)]
    Jwt(#[from] jwt_service::JwtError),

    #[error(transparent)]
    Instance(#[from] instance_service::InstanceError),

    #[error(transparent)]
    Audit(#[from] audit_service::AuditError),

    #[error(transparent)]
    Legal(#[from] legal_service::LegalError),

    #[error(transparent)]
    Turnstile(#[from] turnstile_service::TurnstileError),

    #[error(transparent)]
    Db(#[from] sea_orm::DbErr),
}

impl From<PasswordWriteError> for AuthError {
    fn from(err: PasswordWriteError) -> Self {
        match err {
            // The password the caller proved is no longer the account's.
            PasswordWriteError::Superseded => AuthError::InvalidCredentials,
            PasswordWriteError::Link(err) => err.into(),
            PasswordWriteError::Session(err) => err.into(),
            PasswordWriteError::Db(err) => err.into(),
        }
    }
}

/// Creates an account, whoever holds the address already: an address is
/// unique once verified, and any number of registrations can wait on it. So
/// nothing that follows says whether it has an account: not the answer, nor
/// the time it takes, nor whether the username is now taken, nor how a
/// sign-in with it is refused. Only the username, which is public, is an
/// explicit refusal.
///
/// Nothing here looks the address up. The mail goes out afterwards in a task
/// of its own, and only the mailbox learns which case it was (see
/// `deliver_signup_mail`).
pub async fn register(
    db: &DatabaseConnection,
    redis: &ConnectionManager,
    config: &Config,
    background: &BackgroundTasks,
    payload: RegisterRequest,
    ctx: SessionContext,
    client_ip: IpAddr,
) -> Result<(), AuthError> {
    // Check if public signup is allowed.
    let settings = instance_service::settings(db).await?;

    turnstile_service::verify(
        config,
        &payload.turnstile_token,
        TurnstileAction::Register,
        client_ip,
    )
    .await?;

    // Closed until the setup wizard has run, whatever `allow_public_signup`
    // says: it defaults to open, and an account registered first could take
    // the username or the address meant for the administrator.
    if settings.setup_completed_at.is_none() {
        return Err(AuthError::PublicSignupDisabled);
    }

    if !settings.allow_public_signup {
        return Err(AuthError::PublicSignupDisabled);
    }

    // Normalize inputs. Only the domain part of the email is lowercased:
    // the local part is case-sensitive per RFC 5321.
    let email = normalize_email(&payload.email);
    let username = payload.username.trim().to_owned();

    validate_new_account(db, config, &username, &email, &payload.password).await?;

    let password_hash = password_service::hash_password(payload.password).await?;

    let (user, email_row) = insert_account(
        db,
        username,
        password_hash,
        settings.default_locale,
        &email,
        &payload.legal,
        &ctx,
    )
    .await?;

    let db = db.clone();
    let mut redis = redis.clone();
    let config = config.clone();
    background.spawn_apart(async move {
        deliver_signup_mail(&db, &mut redis, &config, &user, &email_row, Asker::Anyone).await;
    });

    Ok(())
}

/// The account, its acceptance of the documents and its address, in one
/// transaction.
async fn insert_account(
    db: &DatabaseConnection,
    username: String,
    password_hash: String,
    locale: String,
    email: &str,
    legal: &LegalAcceptanceInput,
    ctx: &SessionContext,
) -> Result<(users::Model, user_emails::Model), AuthError> {
    let txn = db.begin().await?;

    let user = users::ActiveModel {
        id: Set(Uuid::now_v7()),
        username: Set(username),
        password_hash: Set(password_hash),
        locale: Set(locale),
        ..Default::default()
    }
    .insert(&txn)
    .await
    .map_err(|err| {
        if violates(&err, "users_username_key") {
            AuthError::UsernameTaken
        } else {
            AuthError::Db(err)
        }
    })?;

    legal_service::record_both(&txn, user.id, legal, ctx).await?;

    let email_row = user_emails::ActiveModel {
        id: Set(Uuid::now_v7()),
        user_id: Set(user.id),
        email: Set(email.to_owned()),
        is_primary: Set(true),
        ..Default::default()
    }
    .insert(&txn)
    .await?;

    txn.commit().await?;

    Ok((user, email_row))
}

/// The one address row that verified `email`, if any.
async fn verified_address<C: ConnectionTrait>(
    db: &C,
    email: &str,
) -> Result<Option<(user_emails::Model, users::Model)>, DbErr> {
    Ok(user_emails::Entity::find()
        .filter(user_emails::Column::Email.eq(email))
        .filter(user_emails::Column::VerifiedAt.is_not_null())
        .find_also_related(users::Entity)
        .one(db)
        .await?
        .and_then(|(address, user)| user.map(|user| (address, user))))
}

/// Who a sign-up mail is sent for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asker {
    /// Whoever typed the address, or knows the password of an account that
    /// did.
    Anyone,
    /// Someone holding a link that was mailed to the address.
    MailboxHolder,
}

/// Mails the address of an account waiting to be confirmed: a verification
/// link, or, when an account already verified that address, a notice to its
/// holder with the way back in. The account asking then waits for a link
/// nobody gets, until the cleanup deletes it.
///
/// Under a daily cap on the mailbox unless its holder asks: past it, or
/// without the limiter, no mail goes out. It is checked before a link is
/// issued, since a new link ends the previous one: a cap reached would
/// otherwise replace a link the mailbox has by one nobody gets. Every failure
/// is logged and swallowed: the caller answered long ago, and the same
/// whatever happens here.
async fn deliver_signup_mail(
    db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    config: &Config,
    user: &users::Model,
    email_row: &user_emails::Model,
    asker: Asker,
) {
    let holder = match verified_address(db, &email_row.email).await {
        Ok(holder) => holder,
        Err(err) => {
            tracing::error!(error = ?err, user_id = %user.id, "failed to look up the holder of an address");
            return;
        }
    };

    if asker == Asker::Anyone {
        match rate_limit_service::check_signup_mail_to_address(redis, &email_row.email).await {
            Ok(RateLimitDecision::Allowed) => {}
            Ok(RateLimitDecision::Limited { .. }) => {
                tracing::info!(user_id = %user.id, "sign-up mail not sent: the address reached its daily cap");
                return;
            }
            Err(err) => {
                tracing::error!(error = ?err, user_id = %user.id, "sign-up mail limiter unavailable, mail not sent");
                return;
            }
        }
    }

    let Some((address, holder)) = holder else {
        return deliver_verification_link(db, config, user, email_row).await;
    };
    if let Err(err) =
        email_service::send_signup_notice(config, &address.email, &holder.locale).await
    {
        tracing::error!(error = ?err, user_id = %holder.id, "failed to send the sign-up notice");
    }
}

/// Issues a verification link and mails it.
async fn deliver_verification_link(
    db: &DatabaseConnection,
    config: &Config,
    user: &users::Model,
    email_row: &user_emails::Model,
) {
    let token = match auth_token_service::issue(
        db,
        user.id,
        email_row.id,
        TokenKind::EmailVerification,
    )
    .await
    {
        Ok(token) => token,
        Err(err) => {
            tracing::error!(error = ?err, user_id = %user.id, "failed to issue verification token");
            return;
        }
    };

    if let Err(err) = email_service::send_email_verification(
        config,
        &email_row.email,
        &user.locale,
        &user.username,
        &token,
    )
    .await
    {
        tracing::error!(error = ?err, user_id = %user.id, "failed to send verification email");
    }
}

/// Where a sign-in comes from.
pub struct SignInOrigin {
    pub session: SessionContext,
    /// Who the windows count: `session.ip_address` is only what is recorded.
    pub client_ip: IpAddr,
    /// The known-device cookie as it was sent, unchecked.
    pub device_cookie: Option<String>,
}

pub struct SignedIn {
    pub session: LoggedInUser,
    /// The cookie that makes this browser a known device of the account.
    pub device_cookie: String,
}

/// Signs in.
///
/// Anyone can fail a sign-in on anyone's name, so counting failures alone lets
/// anyone keep an account's owner out. Every attempt is counted on its IP,
/// then on its identifier, both from its network and from everywhere (see
/// `rate_limit_service::reserve_login`). A refusal there stops any browser but
/// a known device of the account named (see `known_device`), which has ten
/// attempts of its own.
///
/// The cookie of a known device is only worth something for the account it was
/// given out for, and nothing says which one that is: it counts on the same
/// windows whatever it names, and when they refuse a name that is not its
/// account's, the answer is that of a wrong password, at the same cost. A
/// `429` there, or a window left untouched, would tell whoever stole the
/// cookie which identifiers are its account's.
///
/// Every window fails open, as the rate-limit table says: the password check
/// still stands underneath.
pub async fn login(
    db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    config: &Config,
    payload: LoginRequest,
    encoding_key: &EncodingKey,
    origin: SignInOrigin,
) -> Result<SignedIn, AuthError> {
    let SignInOrigin {
        session,
        client_ip,
        device_cookie,
    } = origin;

    // The signature, then the device's own window: nothing that costs a
    // query. Past that window the cookie is ignored, whatever is named.
    let device = match device_cookie.and_then(|cookie| known_device::read(config, &cookie)) {
        Some(device) if has_device_attempts(redis, device.id()).await => Some(device),
        _ => None,
    };
    let over_ip = over_login_ip_window(redis, client_ip).await;
    if let (None, Some(retry_after_secs)) = (&device, over_ip) {
        return Err(AuthError::RateLimited { retry_after_secs });
    }

    turnstile_service::verify(
        config,
        &payload.turnstile_token,
        TurnstileAction::Login,
        client_ip,
    )
    .await?;

    let account = find_login_account(db, &payload.username_or_email).await?;
    let recognised = device.as_ref().filter(|device| {
        account
            .as_ref()
            .is_some_and(|(user, _)| device.vouches_for(config, user))
    });

    let reserved = match over_ip {
        Some(retry_after_secs) => Err(retry_after_secs),
        None => reserve_attempt(redis, &payload.username_or_email, client_ip).await,
    };
    let (reservation, account) = match reserved {
        Ok(reservation) => (reservation, account),
        Err(_) if recognised.is_some() => (None, account),
        Err(_) if device.is_some() => (None, None),
        Err(retry_after_secs) => return Err(AuthError::RateLimited { retry_after_secs }),
    };

    let outcome = authenticate(db, account, payload.password, encoding_key, session).await;
    let failure = outcome.as_ref().err();
    if let Some(reservation) = reservation
        && !matches!(failure, Some(AuthError::InvalidCredentials))
    {
        note_release(rate_limit_service::release_login(redis, &reservation).await);
    }
    // The device's own count is kept on a success too (see
    // `rate_limit_service::check_login_device`).
    if let Some(device) = &device
        && matches!(failure, Some(AuthError::Password(_) | AuthError::Db(_)))
    {
        note_release(rate_limit_service::release_login_device(redis, device.id()).await);
    }

    let session = outcome?;
    let device_cookie = known_device::issue(
        config,
        session.user.id,
        &session.user.password_hash,
        recognised,
    )?;
    Ok(SignedIn {
        session,
        device_cookie,
    })
}

/// Whether a known device still has attempts of its own, counting this one.
async fn has_device_attempts(redis: &mut ConnectionManager, device: Uuid) -> bool {
    match rate_limit_service::check_login_device(redis, device).await {
        Ok(decision) => matches!(decision, RateLimitDecision::Allowed),
        Err(err) => {
            tracing::error!(error = ?err, "login device rate limit unavailable, allowing request");
            true
        }
    }
}

/// The delay to give when the address is over its share, counting this
/// attempt.
async fn over_login_ip_window(redis: &mut ConnectionManager, client_ip: IpAddr) -> Option<u64> {
    match rate_limit_service::check_login_ip(redis, client_ip).await {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => Some(retry_after_secs),
        Ok(RateLimitDecision::Allowed) => None,
        Err(err) => {
            tracing::error!(error = ?err, "login IP rate limit unavailable, allowing request");
            None
        }
    }
}

/// Counts an attempt on its identifier's windows, or gives the delay to wait.
/// Nothing is counted when the limiter is down.
async fn reserve_attempt(
    redis: &mut ConnectionManager,
    identifier: &str,
    client_ip: IpAddr,
) -> Result<Option<LoginReservation>, u64> {
    match rate_limit_service::reserve_login(redis, identifier, client_ip).await {
        Ok(LoginAttempt::Reserved(reservation)) => Ok(Some(reservation)),
        Ok(LoginAttempt::Limited { retry_after_secs }) => Err(retry_after_secs),
        Err(err) => {
            tracing::error!(error = ?err, "login identifier rate limit unavailable, allowing request");
            Ok(None)
        }
    }
}

fn note_release(released: Result<(), redis::RedisError>) {
    if let Err(err) = released {
        tracing::error!(error = ?err, "failed to give a sign-in attempt back");
    }
}

/// The account an identifier names, with the address it was named by. An
/// address names the account that verified it and no other: a registration
/// waiting on it would otherwise make a sign-in with that address and the
/// registration's password answer differently, and say whether someone else
/// verified it.
async fn find_login_account(
    db: &DatabaseConnection,
    submitted: &str,
) -> Result<Option<(users::Model, Option<user_emails::Model>)>, DbErr> {
    match LoginIdentifier::parse(submitted) {
        Some(LoginIdentifier::Address(address)) => {
            Ok(verified_address(db, &normalize_email(&address))
                .await?
                .map(|(email, user)| (user, Some(email))))
        }
        Some(LoginIdentifier::Username(username)) => Ok(users::Entity::find()
            .filter(users::Column::Username.eq(username))
            .one(db)
            .await?
            .map(|user| (user, None))),
        None => Ok(None),
    }
}

/// The credential half of `login`, after its gates.
async fn authenticate(
    db: &DatabaseConnection,
    account: Option<(users::Model, Option<user_emails::Model>)>,
    password: String,
    encoding_key: &EncodingKey,
    ctx: SessionContext,
) -> Result<LoggedInUser, AuthError> {
    // Run whether or not an account matched, so that neither the time nor a
    // refusal for lack of a slot says which.
    let hash = account.as_ref().map(|(user, _)| user.password_hash.clone());
    let valid_password = password_service::verify_password(password, hash).await?;

    let (user, login_email) = match (account, valid_password) {
        (Some(account), true) => account,
        _ => return Err(AuthError::InvalidCredentials),
    };

    // Account state checks (email verified, account disabled, etc.)
    if let Some(suspension) = check_account_suspended(&user) {
        return Err(suspension);
    }

    let email = match login_email {
        Some(email) => email,
        None => primary_email(db, user.id)
            .await?
            .ok_or(AuthError::InvalidCredentials)?,
    };

    // A handle to ask for another verification mail, not a verification
    // token: the caller has proven the password, not the mailbox, and a
    // token that verified would let anyone who registers an address they do
    // not hold verify it, then receive what is sent to it.
    //
    // Unconditional, and the purge of accounts that never verified an
    // address relies on it: relaxing it means disabling that purge too (see
    // `admin_service::purge_unverified_accounts`).
    if email.verified_at.is_none() {
        let resend_token =
            auth_token_service::issue(db, user.id, email.id, TokenKind::EmailVerificationResend)
                .await?;

        return Err(AuthError::EmailNotVerified { resend_token });
    }

    // Generate access and refresh tokens. The account is checked once more
    // as the session opens: a password that changed since, or a suspension,
    // is the same refusal as before the check.
    let access_token = jwt_service::generate_access_token(user.id, encoding_key)?;
    let refresh_token = match session_service::issue(db, &user, &ctx).await {
        Err(SessionError::AccountChanged) => return Err(AuthError::InvalidCredentials),
        issued => issued?,
    };

    // Article 23: continued use after the notice period counts as
    // acceptance. Recorded here rather than on the request path: at most one
    // write per user per revision, and a sign-in is the moment at which
    // continued use is actually observed. After the session, which may still
    // be refused.
    if let Err(err) = legal_service::apply_tacit_acceptance(
        db,
        user.id,
        user.legal_terms_version.as_deref(),
        user.legal_privacy_version.as_deref(),
        Utc::now(),
        &ctx,
    )
    .await
    {
        // Evidentiary only. Refusing a sign-in because a proof row could not
        // be written would be worse than the missing row.
        tracing::error!(error = ?err, user_id = %user.id, "failed to record tacit legal acceptance");
    }

    Ok(LoggedInUser {
        user,
        email,
        access_token,
        refresh_token: refresh_token.secret,
    })
}

/// Rotates a session. The route has counted the request against the IP
/// window; the account's comes here, once the token is known to be live and
/// before it is spent, so a refused refresh can be tried again. It fails
/// open: a limiter outage must not sign everyone out.
pub async fn refresh(
    db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    encoding_key: &EncodingKey,
    refresh_token: &str,
    ctx: SessionContext,
) -> Result<LoggedInUser, AuthError> {
    if let Some(user_id) = session_service::owner_of_live(db, refresh_token).await? {
        match rate_limit_service::check_refresh_user(redis, user_id).await {
            Ok(RateLimitDecision::Allowed) => {}
            Ok(RateLimitDecision::Limited { retry_after_secs }) => {
                return Err(AuthError::RateLimited { retry_after_secs });
            }
            Err(err) => {
                tracing::error!(error = ?err, "refresh account rate limit unavailable, allowing request");
            }
        }
    }

    let new_refresh_token = session_service::rotate(db, refresh_token, &ctx).await?;

    let user = users::Entity::find_by_id(new_refresh_token.user_id)
        .one(db)
        .await?
        .ok_or(AuthError::InvalidRefreshToken)?;

    if let Some(suspension) = check_account_suspended(&user) {
        return Err(suspension);
    }

    let email = primary_email(db, user.id)
        .await?
        .ok_or(AuthError::InvalidRefreshToken)?;

    let access_token = jwt_service::generate_access_token(user.id, encoding_key)?;

    // Article 23: continued use after the notice period counts as
    // acceptance. Recorded here rather than on the request path: at most one
    // write per user per revision, and a sign-in is the moment at which
    // continued use is actually observed.
    if let Err(err) = legal_service::apply_tacit_acceptance(
        db,
        user.id,
        user.legal_terms_version.as_deref(),
        user.legal_privacy_version.as_deref(),
        Utc::now(),
        &ctx,
    )
    .await
    {
        // Evidentiary only. Refusing a sign-in because a proof row could not
        // be written would be worse than the missing row.
        tracing::error!(error = ?err, user_id = %user.id, "failed to record tacit legal acceptance");
    }

    Ok(LoggedInUser {
        user,
        email,
        access_token,
        refresh_token: new_refresh_token.secret,
    })
}

pub async fn logout(db: &DatabaseConnection, refresh_token: &str) -> Result<(), AuthError> {
    session_service::revoke(db, refresh_token, RevokedReason::UserLogout).await?;

    Ok(())
}

pub async fn fetch_user(
    db: &DatabaseConnection,
    user_id: Uuid,
) -> Result<(users::Model, user_emails::Model), AuthError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    let email = primary_email(db, user_id)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    Ok((user, email))
}

/// Sends a reset link, answering the same whatever the address.
///
/// The route has counted the request against the IP window; Turnstile comes
/// next, then the address's window, so a request that fails the challenge
/// does not spend the share of the address it names. That window fails
/// closed, like the IP one: there is nothing to prove underneath.
///
/// Everything about the address happens in a task of its own, its lookup
/// included, so the answer comes back as fast for an address with an account
/// as for one without.
pub async fn password_forgot(
    db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    config: &Config,
    background: &BackgroundTasks,
    email: &str,
    turnstile_token: &str,
    client_ip: IpAddr,
) -> Result<(), AuthError> {
    turnstile_service::verify(
        config,
        turnstile_token,
        TurnstileAction::ForgotPassword,
        client_ip,
    )
    .await?;

    match rate_limit_service::check_password_forgot_email(redis, email).await {
        Ok(RateLimitDecision::Allowed) => {}
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AuthError::RateLimited { retry_after_secs });
        }
        Err(err) => {
            tracing::error!(error = ?err, "password reset address rate limit unavailable, refusing");
            return Err(AuthError::LimiterUnavailable);
        }
    }

    let db = db.clone();
    let config = config.clone();
    let email = normalize_email(email);
    background.spawn_apart(async move {
        deliver_reset_link(&db, &config, &email).await;
    });

    Ok(())
}

/// Issues and mails a reset link to the account that verified `email`, if
/// there is one and it can be used. Every failure is logged and swallowed: the
/// caller answered long ago, and the same whatever happens here.
async fn deliver_reset_link(db: &DatabaseConnection, config: &Config, email: &str) {
    let (email_row, user) = match verified_address(db, email).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            // Hashed, and normalised the same way `rate_limit_service`
            // keys its buckets: without the lowercasing, `Foo@x.com` and
            // `foo@x.com` produce different digests and the repeated-probe
            // pattern this line exists to surface would not correlate.
            //
            // Named `email_hash`, not `email`: a field called `email` holding
            // 64 hex characters reads as a bug to whoever next greps the logs,
            // and invites someone to "fix" it back to the plaintext.
            let email_hash = token_service::hash_opaque_token(&email.trim().to_lowercase());
            tracing::warn!(%email_hash, "password reset requested for an address nobody verified");
            return;
        }
        Err(err) => {
            tracing::error!(error = ?err, "failed to look up the address of a password reset");
            return;
        }
    };

    if check_account_suspended(&user).is_some() {
        tracing::warn!(user_id = %user.id, "password reset requested for suspended account");
        return;
    }

    let token = match auth_token_service::issue(db, user.id, email_row.id, TokenKind::PasswordReset)
        .await
    {
        Ok(token) => token,
        Err(err) => {
            tracing::error!(error = ?err, user_id = %user.id, "failed to issue reset token");
            return;
        }
    };

    if let Err(err) =
        email_service::send_password_reset(config, &email_row.email, &user.locale, &token).await
    {
        tracing::error!(error = ?err, user_id = %user.id, "failed to send password reset email");
    }
}

/// Applies a new password from a reset link.
///
/// The link is looked up first, without being spent, so a made-up one is
/// refused before the breach check: otherwise every guess cost an outbound
/// request to the breach database. It is spent last, inside the transaction
/// that writes the password (see `account_password::write`): a forced reset
/// landing meanwhile either waits and then overrides this one, or has already
/// spent the link.
///
/// Answers a known-device cookie: the link proved the mailbox, and this is the
/// way in for an owner on a new browser while others fail sign-ins on their
/// name.
pub async fn password_reset(
    db: &DatabaseConnection,
    config: &Config,
    secret: &str,
    new_password: String,
    ctx: SessionContext,
) -> Result<String, AuthError> {
    let token = auth_token_service::find(db, secret, TokenKind::PasswordReset).await?;
    auth_token_service::ensure_live(&token)?;

    // Check if the password is already compromised
    reject_if_compromised(config, &new_password).await?;

    let user = users::Entity::find_by_id(token.user_id)
        .one(db)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    // A token issued before the account was suspended stays technically valid.
    // Refuse it here rather than let the reset go through and be blocked at the
    // next sign-in, so no state changes for an account that cannot be used.
    if let Some(suspension) = check_account_suspended(&user) {
        return Err(suspension);
    }

    let email_row =
        user_emails::Entity::find_by_id(token.email_id.ok_or(AuthError::InvalidCredentials)?)
            .one(db)
            .await?
            .ok_or(AuthError::InvalidCredentials)?;

    let hashed_password = password_service::hash_password(new_password).await?;

    let txn = db.begin().await?;
    account_password::write(
        &txn,
        user.id,
        PasswordProof::ResetLink(secret),
        hashed_password.clone(),
        RevokedReason::PasswordReset,
        None,
    )
    .await?;
    txn.commit().await?;

    // Best effort: a mail failure must not undo a completed reset.
    if let Err(err) = email_service::send_security_alert(
        config,
        &email_row.email,
        &user.locale,
        email_service::AlertKind::PasswordReset,
        &Utc::now().format("%Y-%m-%d %H:%M UTC").to_string(),
        ctx.ip_address.map(|ip| ip.ip().to_string()).as_deref(),
        ctx.user_agent.as_deref(),
    )
    .await
    {
        tracing::error!(error = ?err, user_id = %user.id, "failed to send password reset alert");
    }

    Ok(known_device::issue(
        config,
        user.id,
        &hashed_password,
        None,
    )?)
}

/// Changes the password of a signed-in user, sparing the session behind
/// `current_refresh_token`, and answers the new known-device cookie of this
/// browser: the change ended the one it had, with every other. Refused if the
/// password was replaced while this one was being checked, by a forced reset
/// for instance.
pub async fn password_change(
    db: &DatabaseConnection,
    config: &Config,
    user_id: Uuid,
    current_refresh_token: Option<&str>,
    old_password: String,
    new_password: String,
    ctx: SessionContext,
) -> Result<String, AuthError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    let email = primary_email(db, user.id)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    if old_password == new_password {
        return Err(AuthError::PasswordUnchanged);
    }

    if !password_service::verify_password(old_password, Some(user.password_hash.clone())).await? {
        return Err(AuthError::InvalidCredentials);
    }

    // Check if the password is already compromised
    reject_if_compromised(config, &new_password).await?;

    let hashed_password = password_service::hash_password(new_password).await?;

    let txn = db.begin().await?;
    account_password::write(
        &txn,
        user.id,
        PasswordProof::CurrentHash(&user.password_hash),
        hashed_password.clone(),
        RevokedReason::PasswordChange,
        current_refresh_token,
    )
    .await?;
    txn.commit().await?;

    // Best effort: a mail failure must not undo a completed reset.
    if let Err(err) = email_service::send_security_alert(
        config,
        &email.email,
        &user.locale,
        email_service::AlertKind::PasswordChanged,
        &Utc::now().format("%Y-%m-%d %H:%M UTC").to_string(),
        ctx.ip_address.map(|ip| ip.ip().to_string()).as_deref(),
        ctx.user_agent.as_deref(),
    )
    .await
    {
        tracing::error!(error = ?err, user_id = %user.id, "failed to send password change alert");
    }

    Ok(known_device::issue(
        config,
        user.id,
        &hashed_password,
        None,
    )?)
}

/// How many other accounts waiting on an address a link's page lists.
const PREVIEW_OTHERS: u64 = 20;

/// What a verification link would confirm, without confirming it.
///
/// Anyone can register with anyone's address, so its owner can receive a link
/// for an account they know nothing about. The page names the account before
/// anything is confirmed, and lists the others waiting on the same address:
/// the link proves the mailbox, which is all any of them needs. That is also
/// the way in for an owner whose own link never came, because others used up
/// the daily cap on mail to the address.
///
/// Expired or used, the link still answers: it was received, and can ask for
/// another one. The handle a sign-in gives never does, since it proves a
/// password and not the mailbox.
pub async fn preview_email(
    db: &DatabaseConnection,
    secret: &str,
) -> Result<EmailPreviewResponse, AuthError> {
    let token = auth_token_service::find(db, secret, TokenKind::EmailVerification).await?;
    let (address, user) = account_of(db, &token).await?;

    let confirmed = address.verified_at.is_some();
    let mut others = Vec::new();
    if !confirmed {
        if verified_address(db, &address.email).await?.is_some() {
            return Err(AuthError::AddressAlreadyConfirmed);
        }
        others = user_emails::Entity::find()
            .filter(user_emails::Column::Email.eq(address.email))
            .filter(user_emails::Column::UserId.ne(user.id))
            .find_also_related(users::Entity)
            .order_by_desc(user_emails::Column::Id)
            .limit(PREVIEW_OTHERS + 1)
            .all(db)
            .await?;
    }
    let more = others.len() > PREVIEW_OTHERS as usize;

    Ok(EmailPreviewResponse {
        account: pending_account(user),
        confirmed,
        usable: token.used_at.is_none() && token.expires_at > Utc::now(),
        others: others
            .into_iter()
            .take(PREVIEW_OTHERS as usize)
            .filter_map(|(_, user)| user.map(pending_account))
            .collect(),
        more,
    })
}

fn pending_account(user: users::Model) -> PendingAccount {
    PendingAccount {
        username: user.username,
        created_at: user.created_at,
    }
}

/// The address and the account a token was issued for.
async fn account_of(
    db: &DatabaseConnection,
    token: &auth_tokens::Model,
) -> Result<(user_emails::Model, users::Model), AuthError> {
    let email_id = token.email_id.ok_or(AuthError::InvalidCredentials)?;
    let (address, user) = user_emails::Entity::find_by_id(email_id)
        .find_also_related(users::Entity)
        .one(db)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    Ok((address, user.ok_or(AuthError::InvalidCredentials)?))
}

/// The account a link mailed to `address` may act for under `username`: one
/// that holds the same address. Any other name is refused as a made-up link
/// is.
async fn account_at_address(
    db: &DatabaseConnection,
    address: &str,
    username: &str,
) -> Result<(user_emails::Model, users::Model), AuthError> {
    user_emails::Entity::find()
        .filter(user_emails::Column::Email.eq(address))
        .find_also_related(users::Entity)
        .filter(users::Column::Username.eq(username))
        .one(db)
        .await?
        .and_then(|(address, user)| user.map(|user| (address, user)))
        .ok_or_else(|| auth_token_service::AuthTokenError::NotFound.into())
}

/// Marks an address as verified, for the account named: the one the link was
/// sent for, or another one waiting on the same address (see
/// `preview_email`). The name is asked for so that nothing is confirmed that
/// was not shown first.
///
/// The first account to confirm an address keeps it:
/// `VERIFIED_ADDRESS_INDEX` decides between two confirming at once. The others
/// learn it here and nowhere else, and are left to the cleanup of unverified
/// accounts: deleting them now would free their usernames, which anyone can
/// see.
///
/// Runs under the lock of both accounts, like every write to their links (see
/// `session_service::lock_user`). A refusal undoes everything, the link's use
/// included.
pub async fn verify_email(
    db: &DatabaseConnection,
    secret: &str,
    username: &str,
) -> Result<(), AuthError> {
    let token = auth_token_service::find(db, secret, TokenKind::EmailVerification).await?;
    let (sent_to, _) = account_of(db, &token).await?;
    let (target, _) = account_at_address(db, &sent_to.email, username).await?;

    let txn = db.begin().await?;
    // In the order of their ids, as everywhere two accounts are locked.
    let mut accounts = [token.user_id, target.user_id];
    accounts.sort();
    for account in accounts {
        session_service::lock_user(&txn, account)
            .await?
            .ok_or(AuthError::InvalidCredentials)?;
    }
    let target = user_emails::Entity::find_by_id(target.id)
        .one(&txn)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    // Already verified: the goal state is reached, so this is a success
    // whatever became of the link. Refusing here would turn a double-click
    // into an error for no benefit.
    if target.verified_at.is_some() {
        return Ok(());
    }

    auth_token_service::consume(&txn, secret, TokenKind::EmailVerification).await?;

    // Only anticipates the index, which PostgreSQL logs an error for: a
    // refusal reaches it when two accounts confirm at the same moment.
    if verified_address(&txn, &target.email).await?.is_some() {
        return Err(AuthError::AddressAlreadyConfirmed);
    }

    // Nothing else happens here. An invitation addressed to this address
    // becomes visible to the account, and stays the account's to accept or
    // decline: no invitation is ever accepted on someone's behalf (see
    // `invitation_service::addressed_to`).
    user_emails::Entity::update_many()
        .col_expr(user_emails::Column::UpdatedAt, Expr::current_timestamp())
        .col_expr(user_emails::Column::VerifiedAt, Expr::current_timestamp())
        .filter(user_emails::Column::Id.eq(target.id))
        .exec(&txn)
        .await
        .map_err(|err| {
            if violates(&err, VERIFIED_ADDRESS_INDEX) {
                AuthError::AddressAlreadyConfirmed
            } else {
                err.into()
            }
        })?;
    txn.commit().await?;

    Ok(())
}

/// Sends another verification link to an account's address, in a task of its
/// own.
///
/// Takes either a token:
/// - the handle a sign-in on an unverified address answered with. It proves
///   the password, not the mailbox, so it is worth one mail, within its hour,
///   and that mail counts against the daily cap of the mailbox. The answer is
///   the same past the cap: it would tell what others sent there;
/// - the link of an earlier verification mail, expired or used included. It was
///   received, which proves the mailbox: it can name another account waiting
///   on the address, and no cap keeps the owner of a mailbox from their own
///   mail.
///
/// Both count against the windows of the account the link is for. They fail
/// open, like the IP one: a token sits underneath.
pub async fn resend_verification(
    db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    config: &Config,
    background: &BackgroundTasks,
    secret: &str,
    username: Option<&str>,
) -> Result<(), AuthError> {
    let token = auth_token_service::find_any(
        db,
        secret,
        &[
            TokenKind::EmailVerification,
            TokenKind::EmailVerificationResend,
        ],
    )
    .await?;
    let (mut email_row, mut user) = account_of(db, &token).await?;

    let asker = if token.kind == TokenKind::EmailVerification.as_str() {
        Asker::MailboxHolder
    } else {
        Asker::Anyone
    };
    match (asker, username) {
        (Asker::MailboxHolder, Some(username)) => {
            (email_row, user) = account_at_address(db, &email_row.email, username).await?;
        }
        (Asker::Anyone, Some(_)) => {
            return Err(auth_token_service::AuthTokenError::NotFound.into());
        }
        (_, None) => {}
    }

    // Before the windows, so that a dead handle does not spend them, and
    // claimed after, so that a refused request can be tried again.
    if asker == Asker::Anyone {
        auth_token_service::ensure_live(&token)?;
    }
    match rate_limit_service::check_email_resend(redis, user.id).await {
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            return Err(AuthError::RateLimited { retry_after_secs });
        }
        Ok(RateLimitDecision::Allowed) => {}
        Err(err) => {
            tracing::error!(error = ?err, "email resend rate limit unavailable, allowing request");
        }
    }
    if asker == Asker::Anyone {
        auth_token_service::consume(db, secret, TokenKind::EmailVerificationResend).await?;
    }

    if email_row.verified_at.is_some() {
        return Ok(());
    }

    let db = db.clone();
    let mut redis = redis.clone();
    let config = config.clone();
    background.spawn_apart(async move {
        deliver_signup_mail(&db, &mut redis, &config, &user, &email_row, asker).await;
    });

    Ok(())
}

pub fn suspension_error(
    suspended_at: Option<DateTimeWithTimeZone>,
    suspended_until: Option<DateTimeWithTimeZone>,
    reason: Option<String>,
    purge_scheduled_at: Option<DateTimeWithTimeZone>,
) -> Option<AuthError> {
    if purge_scheduled_at.is_some() {
        return Some(AuthError::PendingDeletion);
    }

    suspended_at?;

    match suspended_until {
        Some(until) if until <= Utc::now() => None,
        until => Some(AuthError::AccountSuspended { until, reason }),
    }
}

/// The rules of a new account: its names, then its password.
async fn validate_new_account(
    db: &DatabaseConnection,
    config: &Config,
    username: &str,
    email: &str,
    password: &str,
) -> Result<(), AuthError> {
    validate_new_names(db, config, username, email).await?;
    reject_if_compromised(config, password).await
}

/// Whether an account may be created under this username and at this address.
pub(crate) async fn validate_new_names<C: ConnectionTrait>(
    db: &C,
    config: &Config,
    username: &str,
    email: &str,
) -> Result<(), AuthError> {
    if is_reserved_username(db, username).await? {
        return Err(AuthError::UsernameReserved);
    }

    let domain = email
        .rsplit_once('@')
        .map(|(_, d)| d)
        .ok_or(AuthError::InvalidEmail)?;

    blocked_email_service::check_domain(db, domain, config.block_disposable_emails).await?;

    // Advisory only: the UNIQUE CITEXT constraint is the real guarantee and
    // also covers the window between this query and the insert. There is no
    // such check on the address: whether it has an account is never an
    // answer (see `register`).
    if username_exists(db, username).await? {
        return Err(AuthError::UsernameTaken);
    }

    Ok(())
}

async fn is_reserved_username<C: ConnectionTrait>(db: &C, username: &str) -> Result<bool, DbErr> {
    reserved_usernames::Entity::find_by_id(username)
        .one(db)
        .await
        .map(|found| found.is_some())
}

/// Lowercases the domain only: the local part is case-sensitive per RFC 5321.
pub fn normalize_email(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.rsplit_once('@') {
        Some((local, domain)) => format!("{local}@{}", domain.to_lowercase()),
        None => trimmed.to_owned(),
    }
}

async fn username_exists<C: ConnectionTrait>(db: &C, username: &str) -> Result<bool, DbErr> {
    users::Entity::find()
        .filter(users::Column::Username.eq(username))
        .one(db)
        .await
        .map(|found| found.is_some())
}

/// Resolves an email to its owning user, only when that address has been
/// verified. Used to auto-link an email-based team invitation to an existing
/// account: an unverified address is not proof of ownership, so it must not
/// gate acceptance of an invitation.
/// Resolves a username to its account id.
///
/// The comparison is case-insensitive without doing anything here: the column
/// is `CITEXT`, the same as `user_emails.email` and `teams.slug`. Lowercasing
/// in Rust first would be both redundant and subtly wrong, since it would not
/// use the collation the UNIQUE index enforces.
///
/// Unlike `find_verified_user_by_email` there is no verification filter: a
/// username is the account's public handle from the moment it is created, and
/// it is unique whether or not any address on the account has been confirmed.
pub async fn find_user_by_username(
    db: &DatabaseConnection,
    username: &str,
) -> Result<Option<Uuid>, DbErr> {
    let found = users::Entity::find()
        .filter(users::Column::Username.eq(username.trim()))
        .one(db)
        .await?;

    Ok(found.map(|user| user.id))
}

pub async fn find_verified_user_by_email(
    db: &DatabaseConnection,
    email: &str,
) -> Result<Option<Uuid>, DbErr> {
    let found = user_emails::Entity::find()
        .filter(user_emails::Column::Email.eq(email))
        .filter(user_emails::Column::VerifiedAt.is_not_null())
        .one(db)
        .await?;

    Ok(found.map(|e| e.user_id))
}

pub async fn primary_email(
    db: &DatabaseConnection,
    user_id: Uuid,
) -> Result<Option<user_emails::Model>, DbErr> {
    user_emails::Entity::find()
        .filter(user_emails::Column::UserId.eq(user_id))
        .filter(user_emails::Column::IsPrimary.eq(true))
        .one(db)
        .await
}

pub(crate) async fn reject_if_compromised(
    config: &Config,
    password: &str,
) -> Result<(), AuthError> {
    if !config.check_pwned_passwords {
        return Ok(());
    }

    match password_service::is_compromised(password).await {
        Ok(true) => Err(AuthError::PasswordCompromised),
        Ok(false) => Ok(()),
        Err(err) => {
            // Fail open: a network failure or a temporary API outage must not block the user from signing up or changing their password. The risk of a compromised password is real, but the risk of a failed signup is immediate and certain.
            tracing::warn!(error = ?err, "pwned password check unavailable");
            Ok(())
        }
    }
}

pub(crate) fn check_account_suspended(user: &users::Model) -> Option<AuthError> {
    suspension_error(
        user.suspended_at,
        user.suspended_until,
        user.suspended_reason.clone(),
        user.purge_scheduled_at,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{DatabaseBackend, MockDatabase};

    fn verified_email_row(user_id: Uuid) -> user_emails::Model {
        user_emails::Model {
            id: Uuid::now_v7(),
            user_id,
            email: "target@example.test".to_owned(),
            is_primary: true,
            created_at: Utc::now().into(),
            updated_at: Utc::now().into(),
            verified_at: Some(Utc::now().into()),
        }
    }

    #[tokio::test]
    async fn find_verified_user_by_email_resolves_an_existing_verified_account() {
        let user_id = Uuid::now_v7();
        let db = MockDatabase::new(DatabaseBackend::Postgres)
            .append_query_results([vec![verified_email_row(user_id)]])
            .into_connection();

        let resolved = find_verified_user_by_email(&db, "target@example.test")
            .await
            .expect("query must succeed");

        assert_eq!(resolved, Some(user_id));
    }

    #[tokio::test]
    async fn find_verified_user_by_email_returns_none_without_a_match() {
        // Covers both a genuinely unknown address and one that exists but is
        // not verified yet: the query itself filters on verified_at, so
        // either case reaches this function as an empty result set.
        let db = MockDatabase::new(DatabaseBackend::Postgres)
            .append_query_results([Vec::<user_emails::Model>::new()])
            .into_connection();

        let resolved = find_verified_user_by_email(&db, "nobody@example.test")
            .await
            .expect("query must succeed");

        assert_eq!(resolved, None);
    }
}

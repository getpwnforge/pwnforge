// domain/src/dto/auth.rs
use crate::{
    dto::legal::LegalAcceptanceInput,
    entities::{user_emails, users},
};
use regex::Regex;
use sea_orm::{
    entity::prelude::IpNetwork,
    prelude::{DateTimeUtc, DateTimeWithTimeZone},
};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use uuid::Uuid;
use validator::{Validate, ValidateEmail, ValidationError};

// Alphanumeric, underscore and dash. Must start with a letter or digit.
pub static USERNAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_-]*$").unwrap());

/// Whether a username reads as an account id: 32 hexadecimal digits, the one
/// form of a UUID that the characters and the length of a username allow.
pub fn reads_as_an_id(username: &str) -> bool {
    Uuid::parse_str(username).is_ok()
}

/// A new account cannot take a name that reads as the id of another: wherever
/// an operator names an account by either, the name would stand for both.
///
/// Applied where a name is chosen, never where one is given back: the names
/// taken before this rule are still valid.
pub(crate) fn username_is_no_id(username: &str) -> Result<(), ValidationError> {
    if reads_as_an_id(username) {
        Err(ValidationError::new("username_reads_as_an_id"))
    } else {
        Ok(())
    }
}

/// At least one digit and one non-alphanumeric character.
///
/// A function rather than a regex: the `regex` crate has no lookahead, so
/// `^(?=.*\d)(?=.*\W)` will not compile. "Special" is whatever
/// `char::is_alphanumeric` rejects, which is Unicode-aware — `é` counts as a
/// letter, not as a symbol.
///
/// Applied to every route that sets a password: register, reset, change and
/// the two setup requests. A rule enforced on one path only is not a rule.
pub(crate) fn password_composition(value: &str) -> Result<(), ValidationError> {
    let has_digit = value.chars().any(|c| c.is_ascii_digit());
    let has_special = value.chars().any(|c| !c.is_alphanumeric());

    if has_digit && has_special {
        Ok(())
    } else {
        Err(ValidationError::new("password_composition"))
    }
}

/// What a sign-in names an account by, once it is one an account could have.
///
/// Whatever could not be registered names nobody, and is never looked up. The
/// database compares these case-insensitively with rules of its own: to it,
/// `İ` (U+0130) is an `i`, while the count of failed attempts, kept outside of
/// it, sees two identifiers. Every `i` of a name was then a second count.
pub enum LoginIdentifier {
    Username(String),
    Address(String),
}

impl LoginIdentifier {
    pub fn parse(submitted: &str) -> Option<Self> {
        let identifier = submitted.trim();
        if identifier.contains('@') {
            (identifier.len() <= 254 && identifier.validate_email())
                .then(|| Self::Address(identifier.to_owned()))
        } else {
            ((3..=32).contains(&identifier.len()) && USERNAME_RE.is_match(identifier))
                .then(|| Self::Username(identifier.to_owned()))
        }
    }
}

pub struct LoggedInUser {
    pub user: users::Model,
    pub email: user_emails::Model,
    pub access_token: String,
    pub refresh_token: String,
}

pub struct SessionContext {
    pub user_agent: Option<String>,
    pub ip_address: Option<IpNetwork>,
}

pub struct IssuedSession {
    pub secret: String,
    pub session_id: Uuid,
}

pub struct RotatedSession {
    pub user_id: Uuid,
    pub secret: String,
    pub session_id: Uuid,
}

#[derive(Debug, Deserialize, Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RegisterRequest {
    #[validate(email, length(max = 254))]
    pub email: String,

    #[validate(
        length(min = 3, max = 32),
        regex(path = *USERNAME_RE),
        custom(function = username_is_no_id)
    )]
    pub username: String,

    #[validate(length(min = 12, max = 128), custom(function = password_composition))]
    pub password: String,

    #[validate(nested)]
    pub legal: LegalAcceptanceInput,

    pub turnstile_token: String,
}

/// The account holding the session, as the auth routes return it: only ever
/// built from the caller's own row, never from another account.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct UserResponse {
    pub id: Uuid,
    pub username: String,
    /// `null` until the account sets one.
    pub first_name: Option<String>,
    /// `null` until the account sets one.
    pub last_name: Option<String>,
    /// `null` when the account has no avatar. Same contract as
    /// `TeamResponse.avatar_version`, under
    /// `/api/v1/avatars/users/{id}/{avatar_version}/256.webp`.
    pub avatar_version: Option<Uuid>,
    pub email: String,
    pub email_verified: bool,
    #[schema(value_type = String, format = DateTime)]
    pub created_at: DateTimeUtc,
}

#[derive(Debug, Deserialize, Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    #[validate(length(max = 254))]
    pub username_or_email: String,

    // The upper bound only, and no composition rule, on purpose: an account
    // created before a rule existed must still be able to sign in. Tightening
    // this would lock those users out of the very flow that lets them change
    // their password. No password was ever accepted past 128.
    #[validate(length(max = 128))]
    pub password: String,

    pub turnstile_token: String,
}

impl UserResponse {
    pub fn new(user: users::Model, email: user_emails::Model) -> Self {
        Self {
            id: user.id,
            username: user.username,
            first_name: user.first_name,
            last_name: user.last_name,
            avatar_version: user.avatar_version,
            email: email.email,
            email_verified: email.verified_at.is_some(),
            created_at: user.created_at.into(),
        }
    }
}

#[derive(Deserialize, Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordForgotRequest {
    #[validate(email, length(max = 254))]
    pub email: String,

    pub turnstile_token: String,
}

#[derive(Deserialize, Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordResetRequest {
    #[validate(length(min = 1, max = 128))]
    pub token: String,

    #[validate(
        length(min = 12, max = 128),
        custom(function = password_composition)
    )]
    pub new_password: String,
}

#[derive(Deserialize, Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordChangeRequest {
    #[validate(length(max = 128))]
    pub current_password: String,

    #[validate(
        length(min = 12, max = 128),
        custom(function = password_composition)
    )]
    pub new_password: String,
}

/// Asks what a verification link would confirm.
#[derive(Deserialize, Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EmailPreviewRequest {
    /// The token of the link, usable or not.
    #[validate(length(min = 1, max = 128))]
    pub token: String,
}

/// An account waiting for its address to be confirmed.
#[derive(Serialize, utoipa::ToSchema)]
pub struct PendingAccount {
    pub username: String,
    #[schema(value_type = String, format = DateTime)]
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct EmailPreviewResponse {
    /// The account the link was sent for.
    pub account: PendingAccount,
    /// Whether that account has already confirmed the address.
    pub confirmed: bool,
    /// Whether the link can still confirm. Expired or used, it can only ask
    /// for another one.
    pub usable: bool,
    /// The other accounts waiting on the same address, the latest first, up
    /// to twenty.
    pub others: Vec<PendingAccount>,
    /// Whether there are more than `others` lists.
    pub more: bool,
}

#[derive(Deserialize, Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EmailVerifyRequest {
    #[validate(length(min = 1, max = 128))]
    pub token: String,
    /// The account to confirm: the one the link was sent for, or another one
    /// waiting on the same address.
    #[validate(length(min = 1, max = 32))]
    pub username: String,
}

#[derive(Deserialize, Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EmailResendRequest {
    #[validate(length(min = 1, max = 128))]
    pub token: String,
    /// The account to send a link for, when it is not the one the token was
    /// issued for. Only with the token of a verification link.
    #[validate(length(min = 1, max = 32))]
    pub username: Option<String>,
}

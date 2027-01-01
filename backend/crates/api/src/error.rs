// crates/api/src/error.rs
use axum::{
    Json,
    extract::rejection::JsonRejection,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use domain::flag::InvalidFlag;
use serde_json::json;
use services::log_error::brief;
use services::{
    alert_service::AlertError,
    attachment_service::AttachmentError,
    auth_service::AuthError,
    auth_token_service::AuthTokenError,
    avatar_service::AvatarError,
    blocked_email_service::BlockedEmailError,
    challenge_service::ChallengeError,
    contact_service::ContactError,
    email_service::EmailError,
    flag_service::RevealError,
    instance_service::InstanceError,
    legal_service::LegalError,
    note_service::NoteError,
    password_service::PasswordError,
    permissions_service::PermissionsError,
    revision::RevisionError,
    session_service::SessionError,
    setup_service::SetupError,
    slug_service,
    storage_service::StorageError,
    tag_service::{TagError, TagSetError},
    team_service::TeamError,
    transfer::TransferError,
    transfer_slots::TransferSlotError,
    workspace_invitation_service::WorkspaceInvitationError,
    workspace_service::WorkspaceError,
};
use std::collections::HashMap;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Validation(#[from] validator::ValidationErrors),

    #[error(transparent)]
    JsonBody(#[from] JsonRejection),

    /// 422: a parameter of the URL that is unknown, repeated or of the wrong
    /// kind.
    #[error("the query parameters could not be read")]
    InvalidQuery,

    #[error(transparent)]
    Auth(#[from] AuthError),

    #[error("rate limit exceeded")]
    RateLimited { retry_after_secs: u64 },

    #[error("unauthorized")]
    Unauthorized,

    /// The caller is authenticated and may act on this resource's kind, but
    /// not with the role they hold. Distinct from `NotFound`, which is what a
    /// caller with no access at all gets: see "A 404 hides existence, a 403
    /// admits it" in docs/security-invariants.md.
    #[error("forbidden")]
    Forbidden,

    /// Either the resource does not exist, or the caller must not learn that
    /// it does.
    #[error("not found")]
    NotFound,

    #[error("service temporarily unavailable")]
    ServiceUnavailable,

    #[error(transparent)]
    Email(#[from] EmailError),

    #[error(transparent)]
    Instance(#[from] InstanceError),

    #[error(transparent)]
    Setup(#[from] SetupError),

    #[error(transparent)]
    Alert(#[from] AlertError),

    #[error(transparent)]
    Legal(#[from] LegalError),

    #[error(transparent)]
    Contact(#[from] ContactError),

    #[error(transparent)]
    Team(#[from] TeamError),

    #[error(transparent)]
    Avatar(#[from] AvatarError),

    #[error(transparent)]
    Attachment(#[from] AttachmentError),

    #[error(transparent)]
    Challenge(#[from] ChallengeError),

    #[error(transparent)]
    Tag(#[from] TagError),

    #[error(transparent)]
    Note(#[from] NoteError),

    #[error(transparent)]
    Reveal(#[from] RevealError),

    #[error(transparent)]
    TransferSlot(#[from] TransferSlotError),

    /// No `Content-Length` on a route that has to know the size first.
    #[error("length required")]
    LengthRequired,

    /// A task of ours did not end, for a reason that is in the logs.
    #[error("internal error")]
    Internal,

    #[error(transparent)]
    Permissions(#[from] PermissionsError),

    #[error(transparent)]
    Workspace(#[from] WorkspaceError),

    #[error(transparent)]
    WorkspaceInvitation(#[from] WorkspaceInvitationError),

    #[error(transparent)]
    Db(#[from] sea_orm::DbErr),
}

/// PostgreSQL's `character_not_in_repertoire`: a text it cannot hold.
const UNSTORABLE_TEXT: &str = "22021";

/// Whether PostgreSQL refused a text under this error, whichever service it
/// came through.
///
/// Looks for the `RuntimeErr` rather than the `DbErr` around it: the variants
/// that wrap a `DbErr` are `#[error(transparent)]`, which leaves the wrapped
/// error itself out of the chain and goes on from its source.
fn is_unstorable_text(err: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(err), |err| err.source())
        .filter_map(|err| err.downcast_ref::<sea_orm::RuntimeErr>())
        .any(|err| match err {
            sea_orm::RuntimeErr::SqlxError(err) => {
                err.as_database_error()
                    .and_then(|err| err.code())
                    .as_deref()
                    == Some(UNSTORABLE_TEXT)
            }
            _ => false,
        })
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        // The client sent U+0000 in a field with no rule against it. Its
        // request, not a failure of ours: no 500, and nothing at `error`.
        if is_unstorable_text(&self) {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "error": "invalid_text" })),
            )
                .into_response();
        }

        match self {
            AppError::Validation(errors) => validation_response(&errors),
            AppError::JsonBody(err) => json_body_response(&err),
            // Inside the service, after Turnstile, so it comes back as an
            // `AuthError`; answered like every other limit, header included.
            AppError::Auth(AuthError::RateLimited { retry_after_secs }) => {
                rate_limited_response(retry_after_secs)
            }
            AppError::Auth(err) => auth_response(err),
            AppError::RateLimited { retry_after_secs } => rate_limited_response(retry_after_secs),

            AppError::InvalidQuery => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "error": "invalid_query" })),
            )
                .into_response(),

            AppError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized" })),
            )
                .into_response(),

            AppError::Forbidden => (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "insufficient_role" })),
            )
                .into_response(),

            AppError::NotFound => {
                (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response()
            }

            AppError::Avatar(err) => avatar_response(&err),
            AppError::Attachment(err) => attachment_response(err),
            AppError::Challenge(err) => challenge_response(err),
            AppError::Tag(err) => tag_response(err),
            AppError::Note(err) => note_response(err),
            AppError::Reveal(err) => reveal_response(err),

            // No Retry-After: it is the caller's own transfers that have to
            // end, which only they know about.
            AppError::TransferSlot(TransferSlotError::AccountFull) => (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "too_many_transfers" })),
            )
                .into_response(),
            AppError::TransferSlot(TransferSlotError::Busy(_)) => {
                AppError::ServiceUnavailable.into_response()
            }

            AppError::LengthRequired => (
                StatusCode::LENGTH_REQUIRED,
                Json(json!({ "error": "length_required" })),
            )
                .into_response(),

            AppError::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error" })),
            )
                .into_response(),

            AppError::Permissions(err) => {
                tracing::error!(error = %brief(&err), "permission resolution failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "internal_error" })),
                )
                    .into_response()
            }

            AppError::Db(err) => {
                tracing::error!(error = %brief(&err), "database error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "internal_error" })),
                )
                    .into_response()
            }

            AppError::ServiceUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "service_unavailable"})),
            )
                .into_response(),

            AppError::Setup(err) => setup_response(&err),
            AppError::Instance(err) => {
                tracing::error!(error = %brief(&err), "instance settings unavailable");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "internal_error" })),
                )
                    .into_response()
            }
            AppError::Email(err) => {
                tracing::error!(error = %brief(&err), "email send failed");
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "email_send_failed" })),
                )
                    .into_response()
            }

            AppError::Alert(err) => alert_response(&err),
            AppError::Legal(err) => legal_response(&err),
            AppError::Contact(err) => contact_response(&err),
            AppError::Team(err) => team_response(&err),
            AppError::Workspace(err) => workspace_response(err),
            AppError::WorkspaceInvitation(err) => workspace_invitation_response(err),
        }
    }
}

// One function per error family with a nested mapping, so `into_response`
// stays a flat dispatch whatever the families grow into.

fn validation_response(errors: &validator::ValidationErrors) -> Response {
    // field -> [codes], consumed by the frontend to place messages under inputs
    let fields: HashMap<_, Vec<_>> = errors
        .field_errors()
        .iter()
        .map(|(field, errs)| {
            (
                field.to_string(),
                errs.iter().map(|e| e.code.to_string()).collect(),
            )
        })
        .collect();

    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": "validation_failed", "fields": fields })),
    )
        .into_response()
}

fn rejection_kind(err: &JsonRejection) -> &'static str {
    match err {
        JsonRejection::JsonDataError(_) => "wrong shape",
        JsonRejection::JsonSyntaxError(_) => "not JSON",
        JsonRejection::MissingJsonContentType(_) => "content type",
        _ => "unreadable",
    }
}

/// The field a body was refused at and the position, out of axum's message:
/// `Failed to ...: <field>: <what is wrong> at line 1 column 12`.
///
/// Only a field of ours is named. An unknown one is the client's own text.
fn rejection_place(message: &str) -> String {
    let position = message
        .rfind(" at line ")
        .map(|at| &message[at + " at ".len()..])
        .filter(|end| {
            end.chars()
                .all(|c| c.is_ascii_digit() || " linecoum".contains(c))
        })
        .unwrap_or("position unknown");

    let (_, reason) = message.split_once(": ").unwrap_or(("", message));
    let field = reason
        .strip_prefix("missing field `")
        .and_then(|rest| rest.split('`').next())
        .or_else(|| {
            let (path, wrong) = reason.split_once(": ")?;
            (wrong.starts_with("invalid ") || wrong.starts_with("missing ")).then_some(path)
        })
        .filter(|field| {
            field.len() <= 64
                && field
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_.[]".contains(c))
        });

    match field {
        Some(field) => format!("{field}, {position}"),
        None => position.to_owned(),
    }
}

fn json_body_response(err: &JsonRejection) -> Response {
    // Logged, never returned: axum's message names the fields the
    // endpoint expects, which hands a client-side schema to
    // anyone probing the API. The log covers the only legitimate
    // need for that detail, which is debugging. Without the value it quotes,
    // which can be a password sent as a number.
    tracing::debug!(
        kind = rejection_kind(err),
        place = rejection_place(&err.body_text()),
        "request body rejected"
    );

    let (status, code) = match err {
        // Valid JSON, wrong shape: unknown field, wrong type,
        // missing required field. Same status as a validation
        // failure, since the request is well-formed but unusable.
        JsonRejection::JsonDataError(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_body"),
        // Not valid JSON at all.
        JsonRejection::JsonSyntaxError(_) => (StatusCode::BAD_REQUEST, "malformed_json"),
        JsonRejection::MissingJsonContentType(_) => {
            (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
        }
        // Past the route's `DefaultBodyLimit`.
        err if err.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            (StatusCode::PAYLOAD_TOO_LARGE, "body_too_large")
        }
        // JsonRejection is non_exhaustive: the rest of BytesRejection today,
        // whatever axum adds tomorrow.
        _ => (StatusCode::BAD_REQUEST, "invalid_body"),
    };

    (status, Json(json!({ "error": code }))).into_response()
}

fn auth_response(err: AuthError) -> Response {
    let (status, code) = match &err {
        AuthError::UsernameTaken => (StatusCode::CONFLICT, "username_taken"),
        AuthError::AddressAlreadyConfirmed => (StatusCode::CONFLICT, "email_already_confirmed"),
        AuthError::UsernameReserved => (StatusCode::CONFLICT, "username_reserved"),
        AuthError::InvalidEmail => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_email"),
        AuthError::BlockedEmail(BlockedEmailError::DomainNotAllowed) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "email_domain_not_allowed")
        }
        AuthError::PublicSignupDisabled => (StatusCode::FORBIDDEN, "public_signup_disabled"),
        AuthError::InvalidCredentials
        | AuthError::AccountSuspended { .. }
        | AuthError::PendingDeletion => (StatusCode::UNAUTHORIZED, "invalid_credentials"),
        AuthError::EmailNotVerified { .. } => (StatusCode::FORBIDDEN, "email_not_verified"),
        AuthError::InvalidRefreshToken => (StatusCode::UNAUTHORIZED, "invalid_refresh_token"),
        AuthError::Session(err) => match err {
            // Same code for all three: the client cannot act on the distinction, and
            // telling it apart would leak whether a token ever existed.
            SessionError::NotFound
            | SessionError::Expired
            | SessionError::Reused
            | SessionError::RecentlyRotated => (StatusCode::UNAUTHORIZED, "invalid_refresh_token"),
            SessionError::AccountChanged => (StatusCode::UNAUTHORIZED, "invalid_credentials"),
            SessionError::Db(_) | SessionError::Audit(_) => {
                tracing::error!(error = %brief(err), "session store failure");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        },
        AuthError::PasswordCompromised => {
            (StatusCode::UNPROCESSABLE_ENTITY, "password_compromised")
        }
        AuthError::PasswordUnchanged => (StatusCode::UNPROCESSABLE_ENTITY, "password_unchanged"),
        AuthError::AuthToken(err) => match err {
            AuthTokenError::NotFound => (StatusCode::UNPROCESSABLE_ENTITY, "token_invalid"),
            AuthTokenError::Expired => (StatusCode::UNPROCESSABLE_ENTITY, "token_expired"),
            AuthTokenError::Consumed => (StatusCode::UNPROCESSABLE_ENTITY, "token_consumed"),
            AuthTokenError::Db(_) => {
                tracing::error!(error = %brief(err), "auth token store failure");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        },
        AuthError::Legal(err) => {
            tracing::error!(error = %brief(err), "legal acceptance write failed during register");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
        AuthError::Turnstile(_) => (StatusCode::BAD_REQUEST, "turnstile_failed"),
        AuthError::LimiterUnavailable | AuthError::Password(PasswordError::Busy(_)) => {
            (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable")
        }
        // Answered before this match (see `into_response`).
        AuthError::RateLimited { .. } => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        // Internal failures: log the cause, return an opaque code.
        _ => {
            tracing::error!(error = %brief(&err), "unhandled auth error");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    };

    let body = match err {
        AuthError::EmailNotVerified { resend_token } => {
            json!({ "error": code, "resend_token": resend_token })
        }
        _ => json!({ "error": code }),
    };

    (status, Json(body)).into_response()
}

fn rate_limited_response(retry_after_secs: u64) -> Response {
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "error": "rate_limited", "retry_after_secs": retry_after_secs })),
    )
        .into_response();

    if let Ok(value) = axum::http::HeaderValue::from_str(&retry_after_secs.to_string()) {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, value);
    }

    response
}

fn avatar_response(err: &AvatarError) -> Response {
    let (status, code) = match err {
        // 404 rather than 403 or 204: to a client, an entity with
        // no avatar and an entity it may not see are the same
        // answer, and the route is a plain image fetch that has to
        // fail the way a missing image does.
        AvatarError::NotFound => (StatusCode::NOT_FOUND, "not_found"),

        AvatarError::TooLarge { .. } => (StatusCode::PAYLOAD_TOO_LARGE, "avatar_too_large"),

        // 415 rather than 422: the objection is to the media type
        // of the body, not to a field in it.
        AvatarError::SvgRejected => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "avatar_svg_rejected"),
        AvatarError::UnsupportedFormat => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "avatar_unsupported_format",
        ),

        // The bytes passed the magic-byte pre-filter and the
        // decoder still refused them. Either way the caller has to
        // send a different file; past the dimension limit, a
        // smaller copy of the same one will do.
        AvatarError::Undecodable => (StatusCode::UNPROCESSABLE_ENTITY, "avatar_undecodable"),
        AvatarError::DimensionsTooLarge { .. } => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "avatar_dimensions_too_large",
        ),

        // Ours, not the caller's. 503 rather than 500 for the timeout
        // and for a lack of slots: both are load conditions, and
        // retrying later is the right advice.
        AvatarError::RenderTimeout | AvatarError::Busy(_) => {
            (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable")
        }
        AvatarError::RenderPanicked | AvatarError::EncodeFailed => {
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }

        // The row named a version the bucket does not hold. Already logged as
        // an inconsistency by the service.
        AvatarError::Storage(StorageError::NotFound) => (StatusCode::NOT_FOUND, "not_found"),
        AvatarError::Storage(storage) => storage_failure(storage),

        AvatarError::Db(_) => {
            tracing::error!(error = %brief(err), "avatar store failure");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    };

    (status, Json(json!({ "error": code }))).into_response()
}

/// What a failure of the object store is to a client, logged for the operator.
fn storage_failure(err: &StorageError) -> (StatusCode, &'static str) {
    match err {
        // 507 rather than 503: the store is answering fine and retrying will
        // never help. Someone has to raise the quota or delete objects, and the
        // operator needs to be able to tell this apart from an outage at a
        // glance - which is the whole reason this is not folded into `Backend`.
        StorageError::QuotaExceeded { .. } => {
            tracing::error!(error = %brief(err), "object storage quota reached");
            (StatusCode::INSUFFICIENT_STORAGE, "storage_quota_exceeded")
        }

        // The provider refused our credential. The caller did nothing wrong and
        // can do nothing about it: this is our own grant or policy being
        // incomplete, so it is a 500 with a log line that names the likely
        // cause, not a 503 that suggests waiting.
        StorageError::AccessDenied { .. } => {
            tracing::error!(
                error = %brief(err),
                "object storage refused our credential; check the key's \
                 grants on both buckets"
            );
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }

        StorageError::BucketUnavailable { .. }
        | StorageError::Backend(_)
        | StorageError::Interrupted => {
            tracing::error!(error = %brief(err), "object storage unavailable");
            (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable")
        }

        // An object that is not what was stored, or a prefix our own code built
        // wrong, refused before any request went out. The services answer for
        // a missing object themselves.
        StorageError::NotFound
        | StorageError::TooLarge { .. }
        | StorageError::UnexpectedSize { .. }
        | StorageError::UnsafePrefix { .. } => {
            tracing::error!(error = %brief(err), "unexpected state of the object storage");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    }
}

fn attachment_response(err: AttachmentError) -> Response {
    let (status, code) = match err {
        AttachmentError::Challenge(err) => return challenge_response(err),
        AttachmentError::Account(err) => return auth_response(err),
        AttachmentError::Db(err) => return AppError::Db(err).into_response(),

        AttachmentError::AttachmentNotFound => (StatusCode::NOT_FOUND, "attachment_not_found"),
        AttachmentError::InvalidFilename(_) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_filename")
        }
        AttachmentError::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "attachment_too_large"),

        // Two families, as `storage_quota_exceeded`: a number of things of
        // one challenge is the client's to change, a disk is not.
        AttachmentError::LimitReached => {
            (StatusCode::UNPROCESSABLE_ENTITY, "attachment_limit_reached")
        }
        AttachmentError::WorkspaceFull => {
            (StatusCode::INSUFFICIENT_STORAGE, "workspace_quota_exceeded")
        }
        AttachmentError::InstanceFull => {
            (StatusCode::INSUFFICIENT_STORAGE, "instance_quota_exceeded")
        }

        AttachmentError::Transfer(err) => match err {
            // Nobody is left to read the answer to a client that went away.
            TransferError::SizeMismatch | TransferError::ClientGone => {
                (StatusCode::BAD_REQUEST, "size_mismatch")
            }
            TransferError::ClientStalled => (StatusCode::REQUEST_TIMEOUT, "upload_stalled"),
            TransferError::Store(err) => storage_failure(&err),
            TransferError::StoreStalled => {
                tracing::error!("the object storage stopped answering during a transfer");
                (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable")
            }
            TransferError::Altered => {
                tracing::error!(error = %brief(&err), "a stored attachment was altered");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        },

        AttachmentError::Expired => {
            tracing::error!(error = %brief(&err), "an upload lost its reservation");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
        // Logged by the service, with the id.
        AttachmentError::ObjectLost(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
    };
    (status, Json(json!({ "error": code }))).into_response()
}

// The four below name every variant, with no `_` arm: a new one does not
// compile until someone says what it answers, rather than becoming a 500.

fn challenge_response(err: ChallengeError) -> Response {
    let (status, code) = match err {
        ChallengeError::Db(err) => return AppError::Db(err).into_response(),
        ChallengeError::Workspace(err) => return workspace_response(err),
        ChallengeError::Permissions(err) => return AppError::Permissions(err).into_response(),
        ChallengeError::Tags(err) => return tag_set_response(err),

        ChallengeError::ChallengeNotFound => (StatusCode::NOT_FOUND, "challenge_not_found"),
        // Of the workspace, as in `workspace_response`.
        ChallengeError::AssigneeNotFound => (StatusCode::NOT_FOUND, "member_not_found"),

        ChallengeError::InsufficientRole => (StatusCode::FORBIDDEN, "insufficient_role"),
        ChallengeError::NotesOfOthers => (StatusCode::FORBIDDEN, "challenge_has_others_notes"),
        ChallengeError::AttachmentsOfOthers => {
            (StatusCode::FORBIDDEN, "challenge_has_others_attachments")
        }
        ChallengeError::SolvedByOther => (StatusCode::FORBIDDEN, "challenge_solved_by_other"),

        ChallengeError::Locked => (StatusCode::CONFLICT, "challenge_locked"),
        ChallengeError::AlreadySolved => (StatusCode::CONFLICT, "challenge_already_solved"),
        ChallengeError::NotSolved => (StatusCode::CONFLICT, "challenge_not_solved"),
        ChallengeError::SolvedStatusLocked => (StatusCode::CONFLICT, "solved_status_locked"),

        ChallengeError::Flag(InvalidFlag::TooLong) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "flag_too_long")
        }
        ChallengeError::Flag(InvalidFlag::Control) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_flag")
        }
        ChallengeError::Slug(slug_service::SlugError::Empty) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "challenge_name_not_sluggable",
        ),
        ChallengeError::Slug(slug_service::SlugError::Reserved) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "challenge_name_reserved")
        }
        ChallengeError::InvalidName => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_challenge_name"),
        ChallengeError::InvalidPoints => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_points"),
        ChallengeError::DescriptionTooLong => {
            (StatusCode::UNPROCESSABLE_ENTITY, "description_too_long")
        }
        ChallengeError::InvalidDescription => {
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_description")
        }
        ChallengeError::ConnectionInfoTooLong => {
            (StatusCode::UNPROCESSABLE_ENTITY, "connection_info_too_long")
        }
        ChallengeError::InvalidConnectionInfo => {
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_connection_info")
        }
        ChallengeError::InvalidExternalUrl => {
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_external_url")
        }
        ChallengeError::UnknownCategory => (StatusCode::UNPROCESSABLE_ENTITY, "unknown_category"),
        ChallengeError::InvalidCursor(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_cursor"),
        ChallengeError::QuotaReached => {
            (StatusCode::UNPROCESSABLE_ENTITY, "challenge_quota_reached")
        }
        ChallengeError::AssigneeReadOnly => {
            (StatusCode::UNPROCESSABLE_ENTITY, "assignee_read_only")
        }

        ChallengeError::SearchTimeout => {
            tracing::warn!("a search of challenges ran out of time");
            (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable")
        }
        ChallengeError::Slug(slug_service::SlugError::Exhausted) => {
            tracing::error!("no free slug was found for a challenge");
            (StatusCode::INTERNAL_SERVER_ERROR, "slug_generation_failed")
        }
        ChallengeError::Slug(slug_service::SlugError::Db(err)) => {
            return AppError::Db(err).into_response();
        }
        ChallengeError::Cipher(_)
        | ChallengeError::DataIntegrity(_)
        | ChallengeError::UnreadableActivity(_) => {
            tracing::error!(error = %brief(&err), "challenge operation failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    };
    (status, Json(json!({ "error": code }))).into_response()
}

/// The tags given to a challenge or to a note.
fn tag_set_response(err: TagSetError) -> Response {
    let code = match err {
        TagSetError::Db(err) => return AppError::Db(err).into_response(),
        TagSetError::UnknownTag => "unknown_tag",
        TagSetError::TooManyTags => "too_many_tags",
    };
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": code })),
    )
        .into_response()
}

fn tag_response(err: TagError) -> Response {
    let (status, code) = match err {
        TagError::Db(err) => return AppError::Db(err).into_response(),
        TagError::Workspace(err) => return workspace_response(err),
        TagError::InsufficientRole => (StatusCode::FORBIDDEN, "insufficient_role"),
        TagError::TagNotFound => (StatusCode::NOT_FOUND, "tag_not_found"),
        TagError::SystemTag => (StatusCode::CONFLICT, "system_tag"),
        TagError::TagExists => (StatusCode::CONFLICT, "tag_exists"),
        TagError::InvalidName => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_tag_name"),
        TagError::TagQuotaReached => (StatusCode::UNPROCESSABLE_ENTITY, "tag_quota_reached"),
    };
    (status, Json(json!({ "error": code }))).into_response()
}

fn note_response(err: NoteError) -> Response {
    let (status, code) = match err {
        NoteError::Db(err) => return AppError::Db(err).into_response(),
        NoteError::Challenge(err) => return challenge_response(err),
        NoteError::Tags(err) => return tag_set_response(err),
        // The current revision goes with it: the editor offers to load it.
        NoteError::Revision(RevisionError::Stale { current, .. }) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": "stale_revision", "current": current })),
            )
                .into_response();
        }
        NoteError::Revision(RevisionError::Exhausted) => {
            (StatusCode::CONFLICT, "revision_exhausted")
        }
        NoteError::NoteNotFound => (StatusCode::NOT_FOUND, "note_not_found"),
        NoteError::NotAuthor => (StatusCode::FORBIDDEN, "not_note_author"),
        NoteError::InvalidTitle => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_note_title"),
        NoteError::BodyTooLong => (StatusCode::UNPROCESSABLE_ENTITY, "note_body_too_long"),
        NoteError::InvalidBody => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_note_body"),
        NoteError::NoteQuotaReached => (StatusCode::UNPROCESSABLE_ENTITY, "note_quota_reached"),
        NoteError::InvalidCursor(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_cursor"),
        NoteError::DataIntegrity(_) => {
            tracing::error!(error = %brief(&err), "note operation failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    };
    (status, Json(json!({ "error": code }))).into_response()
}

fn reveal_response(err: RevealError) -> Response {
    let (status, code) = match err {
        RevealError::Db(err) => return AppError::Db(err).into_response(),
        RevealError::Challenge(err) => return challenge_response(err),
        RevealError::FlagNotSet => (StatusCode::NOT_FOUND, "flag_not_set"),
        RevealError::InvalidCursor(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_cursor"),
        // Logged by the service, with the challenge and the id of the key.
        RevealError::FlagUnreadable => (StatusCode::INTERNAL_SERVER_ERROR, "flag_unreadable"),
    };
    (status, Json(json!({ "error": code }))).into_response()
}

fn setup_response(err: &SetupError) -> Response {
    let (status, code) = match err {
        SetupError::AlreadyCompleted | SetupError::InvalidToken => {
            (StatusCode::NOT_FOUND, "not_found")
        }
        SetupError::InvalidTimezone => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_timezone"),
        SetupError::AdminEmailTaken => (StatusCode::CONFLICT, "admin_email_taken"),
        SetupError::Email(_) => {
            tracing::error!(error = %brief(err), "setup email send failed");
            (StatusCode::BAD_GATEWAY, "email_send_failed")
        }

        // Only the register rules that can actually fire here. The rest of
        // AuthError has no meaning during setup.
        SetupError::Auth(AuthError::UsernameTaken) => (StatusCode::CONFLICT, "username_taken"),
        SetupError::Auth(AuthError::UsernameReserved) => {
            (StatusCode::CONFLICT, "username_reserved")
        }
        SetupError::Auth(AuthError::PasswordCompromised) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "password_compromised")
        }
        SetupError::Auth(AuthError::BlockedEmail(_)) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "email_domain_not_allowed")
        }
        SetupError::Auth(AuthError::InvalidEmail) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_email")
        }
        SetupError::Password(PasswordError::Busy(_)) => {
            (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable")
        }

        _ => {
            tracing::error!(error = %brief(err), "setup failure");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    };

    (status, Json(json!({ "error": code }))).into_response()
}

fn alert_response(err: &AlertError) -> Response {
    let (status, code) = match err {
        AlertError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        AlertError::Audit(_) | AlertError::Db(_) => {
            tracing::error!(error = %brief(err), "alert store failure");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    };
    (status, Json(json!({ "error": code }))).into_response()
}

fn legal_response(err: &LegalError) -> Response {
    let (status, code) = match err {
        LegalError::VersionStale => (StatusCode::CONFLICT, "legal_version_stale"),
        LegalError::Db(_) => {
            tracing::error!(error = %brief(err), "legal acceptance store failure");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        }
    };

    let body = match err {
        // Carry the current versions so the client can re-prompt
        // without a second round trip, same idea as the
        // resend_token on EmailNotVerified.
        LegalError::VersionStale => json!({
            "error": code,
            "current_terms_version": domain::legal::CURRENT_TERMS_VERSION,
            "current_privacy_version": domain::legal::CURRENT_PRIVACY_VERSION,
        }),
        _ => json!({ "error": code }),
    };

    (status, Json(body)).into_response()
}

fn contact_response(err: &ContactError) -> Response {
    match err {
        // Same body and same Retry-After header as every other rate limit.
        ContactError::RateLimited { retry_after_secs } => rate_limited_response(*retry_after_secs),
        ContactError::Turnstile(_) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "turnstile_failed" })),
        )
            .into_response(),
        // The limiter is down. The route fails closed: nothing else bounds
        // it, and it sends mail. 503 rather than 500, because the request
        // was fine and retrying later is the right advice.
        ContactError::Redis(_) => {
            tracing::error!(error = %brief(err), "contact rate limiter unavailable, refusing");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "service_unavailable" })),
            )
                .into_response()
        }
        // The mail service did not take the notification: the request was
        // fine, and retrying later is the right advice.
        ContactError::Email(email) if email.is_delivery_failure() => {
            tracing::error!(error = %brief(err), "contact notification not delivered");
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": "email_send_failed" })),
            )
                .into_response()
        }
        // A message that could not be built: neither the visitor's address,
        // checked on the way in, nor the mail service.
        ContactError::Email(_) => {
            tracing::error!(error = %brief(err), "contact notification failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error" })),
            )
                .into_response()
        }
    }
}

fn team_response(err: &TeamError) -> Response {
    match err {
        TeamError::AlreadyInvited => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "already_invited" })),
        )
            .into_response(),
        TeamError::AlreadyMember => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "already_member" })),
        )
            .into_response(),
        TeamError::InvitationExpired => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "invitation_expired" })),
        )
            .into_response(),
        TeamError::InvitationExpiryTooFar => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "invitation_expiry_too_far" })),
        )
            .into_response(),
        TeamError::InvitationMaxUsesReached => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "invitation_max_uses_reached" })),
        )
            .into_response(),
        TeamError::InvitationNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "invitation_not_found" })),
        )
            .into_response(),
        TeamError::InsufficientRole => (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "insufficient_role" })),
        )
            .into_response(),
        // 409 for the four below: the caller may act on the team, it is the
        // team's state that refuses (who holds the role, who else is in it,
        // whose account is leaving), and a transfer or a deletion changes it.
        TeamError::CaptainMustTransfer => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "captain_must_transfer" })),
        )
            .into_response(),
        TeamError::CaptainMustDeleteTeam => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "captain_must_delete_team" })),
        )
            .into_response(),
        TeamError::TargetAlreadyCaptain => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "target_already_captain" })),
        )
            .into_response(),
        TeamError::TargetPendingDeletion => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "target_pending_deletion" })),
        )
            .into_response(),
        TeamError::MemberNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "member_not_found" })),
        )
            .into_response(),
        // Both map to 422 with a code the form can place under the
        // name field: the caller has to change the name, and the two
        // reasons are distinct enough to word differently.
        TeamError::Slug(slug_service::SlugError::Empty) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "team_name_not_sluggable" })),
        )
            .into_response(),
        TeamError::Slug(slug_service::SlugError::Reserved) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "team_name_reserved" })),
        )
            .into_response(),
        // Every candidate drawn was taken. Not the caller's fault and
        // not something a different name would fix, so it is a 500
        // rather than the 422 the two validation variants above get.
        TeamError::Slug(slug_service::SlugError::Exhausted) | TeamError::SlugGenerationFailed => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "slug_generation_failed" })),
        )
            .into_response(),
        TeamError::TeamNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "team_not_found" })),
        )
            .into_response(),
        // Generic 404: the caller named a username that matches no
        // account. This does confirm the name is unclaimed, which is
        // already what registration says with `username_taken`, so it
        // reveals nothing the signup form does not.
        TeamError::InvitedUserNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "invited_user_not_found" })),
        )
            .into_response(),
        // 422 rather than 429: the caller is not going too fast, they
        // are at a hard ceiling that only deleting a team clears, so
        // there is no delay worth handing back.
        TeamError::TeamQuotaReached => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "team_quota_reached" })),
        )
            .into_response(),
        // Everything with no client-facing meaning, `TeamError::Db`
        // chief among them. Logged whole rather than summarised: the
        // `Debug` of a `DbErr` carries the driver's own message, which
        // is the only place the violated constraint is named.
        // `sql_err()` classifies unique and foreign-key violations
        // only, and reports None for a CHECK.
        _ => {
            tracing::error!(error = %brief(err), "team operation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error" })),
            )
                .into_response()
        }
    }
}

fn workspace_response(err: WorkspaceError) -> Response {
    match err {
        WorkspaceError::WorkspaceNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "workspace_not_found" })),
        )
            .into_response(),
        WorkspaceError::Team(inner) => AppError::Team(inner).into_response(),
        WorkspaceError::Permissions(inner) => AppError::Permissions(inner).into_response(),
        WorkspaceError::Db(db_err) => {
            tracing::error!(error = %brief(&db_err), "workspace operation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error" })),
            )
                .into_response()
        }
        WorkspaceError::Slug(slug_service::SlugError::Empty) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "workspace_name_not_sluggable" })),
        )
            .into_response(),
        WorkspaceError::Slug(slug_service::SlugError::Reserved) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "workspace_name_reserved" })),
        )
            .into_response(),
        WorkspaceError::Slug(slug_service::SlugError::Exhausted) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "slug_generation_failed" })),
        )
            .into_response(),
        WorkspaceError::Slug(slug_service::SlugError::Db(db_err)) => {
            tracing::error!(error = %brief(&db_err), "workspace slug generation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error" })),
            )
                .into_response()
        }
        // 422 like `team_quota_reached`. `workspace_quota_exceeded` is the disk
        // space of a workspace.
        WorkspaceError::LimitReached => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "workspace_limit_reached" })),
        )
            .into_response(),
        WorkspaceError::InvalidOwnership => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "invalid_ownership" })),
        )
            .into_response(),
        WorkspaceError::TargetNotInTeam => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "target_not_in_team" })),
        )
            .into_response(),
        WorkspaceError::TargetAlreadyInTeam => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "target_already_in_team" })),
        )
            .into_response(),
        // 409 like an archived workspace: the caller may act on it, it is
        // what the workspace is that refuses. A solo workspace is strictly
        // private, so it has no members to change.
        WorkspaceError::SoloWorkspace => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "workspace_is_solo" })),
        )
            .into_response(),
        // Same body as for an unknown account: this says the account is not
        // on the workspace, never whether it exists.
        WorkspaceError::MemberNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "member_not_found" })),
        )
            .into_response(),
        WorkspaceError::InsufficientRole => (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "insufficient_role" })),
        )
            .into_response(),
        WorkspaceError::TargetIsSelf => (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "target_is_self" })),
        )
            .into_response(),
        WorkspaceError::TargetIsCaptain => (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "target_is_captain" })),
        )
            .into_response(),
        WorkspaceError::GuestRoleAboveMember => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "guest_role_above_member" })),
        )
            .into_response(),
        // 409 rather than 403: the caller holds the role, it is the state of
        // the workspace that refuses the write, and unarchiving lifts it.
        WorkspaceError::Archived => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "workspace_archived" })),
        )
            .into_response(),
        // The code the team routes give a Captain trying to leave: the same
        // way out, transferring the team first.
        WorkspaceError::CaptainMustTransfer => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "captain_must_transfer" })),
        )
            .into_response(),
        WorkspaceError::InvalidDateRange => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "ends_before_start" })),
        )
            .into_response(),
        WorkspaceError::InvalidEventUrl => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "invalid_event_url" })),
        )
            .into_response(),
        WorkspaceError::PlatformRequired => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "platform_required" })),
        )
            .into_response(),
        WorkspaceError::DataIntegrity(workspace_id) => {
            tracing::error!(%workspace_id, "workspace data is inconsistent");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error" })),
            )
                .into_response()
        }
    }
}

fn workspace_invitation_response(err: WorkspaceInvitationError) -> Response {
    let (status, code) = match err {
        WorkspaceInvitationError::Workspace(inner) => return workspace_response(inner),
        WorkspaceInvitationError::Db(db_err) => {
            tracing::error!(error = %brief(&db_err), "workspace invitation operation failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal_error" })),
            )
                .into_response();
        }
        // As for a team invitation: the name is unclaimed, which the signup
        // form already says.
        WorkspaceInvitationError::InvitedUserNotFound => {
            (StatusCode::NOT_FOUND, "invited_user_not_found")
        }
        // 409 for the four below: the workspace or the invitation is in a
        // state that refuses the request, not the caller's role.
        WorkspaceInvitationError::AlreadyMember => (StatusCode::CONFLICT, "already_member"),
        WorkspaceInvitationError::InviteeExcluded => (StatusCode::CONFLICT, "invitee_excluded"),
        WorkspaceInvitationError::AlreadyPending => {
            (StatusCode::CONFLICT, "invitation_already_pending")
        }
        WorkspaceInvitationError::NotPending => (StatusCode::CONFLICT, "invitation_not_pending"),
        // One body for an unknown invitation and one the caller may not see,
        // so neither says which it is.
        WorkspaceInvitationError::InvitationNotFound => {
            (StatusCode::NOT_FOUND, "invitation_not_found")
        }
        // Only ever to the invitee: anyone else gets `invitation_not_found`
        // before the date is looked at. 422 as for a team invitation.
        WorkspaceInvitationError::InvitationExpired => {
            (StatusCode::UNPROCESSABLE_ENTITY, "invitation_expired")
        }
    };

    (status, Json(json!({ "error": code }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use services::page_cursor::InvalidCursor;

    async fn body_of(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body must be readable");
        serde_json::from_slice(&bytes).expect("the body must be JSON")
    }

    /// What each refusal of the challenge services answers. The variants that
    /// wrap another service's error answer as it does, and are not here.
    #[tokio::test]
    async fn the_refusals_of_a_challenge_keep_their_codes() {
        use slug_service::SlugError;
        let id = uuid::Uuid::nil();
        let of = |errors: Vec<(AppError, u16, &'static str)>| errors;
        for (error, status, code) in of(vec![
            (
                ChallengeError::SearchTimeout.into(),
                503,
                "service_unavailable",
            ),
            (
                ChallengeError::ChallengeNotFound.into(),
                404,
                "challenge_not_found",
            ),
            (
                ChallengeError::AssigneeNotFound.into(),
                404,
                "member_not_found",
            ),
            (
                ChallengeError::InsufficientRole.into(),
                403,
                "insufficient_role",
            ),
            (
                ChallengeError::NotesOfOthers.into(),
                403,
                "challenge_has_others_notes",
            ),
            (
                ChallengeError::AttachmentsOfOthers.into(),
                403,
                "challenge_has_others_attachments",
            ),
            (
                ChallengeError::SolvedByOther.into(),
                403,
                "challenge_solved_by_other",
            ),
            (ChallengeError::Locked.into(), 409, "challenge_locked"),
            (
                ChallengeError::AlreadySolved.into(),
                409,
                "challenge_already_solved",
            ),
            (
                ChallengeError::NotSolved.into(),
                409,
                "challenge_not_solved",
            ),
            (
                ChallengeError::SolvedStatusLocked.into(),
                409,
                "solved_status_locked",
            ),
            (
                ChallengeError::Flag(InvalidFlag::TooLong).into(),
                422,
                "flag_too_long",
            ),
            (
                ChallengeError::Flag(InvalidFlag::Control).into(),
                422,
                "invalid_flag",
            ),
            (
                ChallengeError::Slug(SlugError::Empty).into(),
                422,
                "challenge_name_not_sluggable",
            ),
            (
                ChallengeError::Slug(SlugError::Reserved).into(),
                422,
                "challenge_name_reserved",
            ),
            (
                ChallengeError::Slug(SlugError::Exhausted).into(),
                500,
                "slug_generation_failed",
            ),
            (
                ChallengeError::InvalidName.into(),
                422,
                "invalid_challenge_name",
            ),
            (ChallengeError::InvalidPoints.into(), 422, "invalid_points"),
            (
                ChallengeError::DescriptionTooLong.into(),
                422,
                "description_too_long",
            ),
            (
                ChallengeError::InvalidDescription.into(),
                422,
                "invalid_description",
            ),
            (
                ChallengeError::ConnectionInfoTooLong.into(),
                422,
                "connection_info_too_long",
            ),
            (
                ChallengeError::InvalidConnectionInfo.into(),
                422,
                "invalid_connection_info",
            ),
            (
                ChallengeError::InvalidExternalUrl.into(),
                422,
                "invalid_external_url",
            ),
            (
                ChallengeError::UnknownCategory.into(),
                422,
                "unknown_category",
            ),
            (
                ChallengeError::QuotaReached.into(),
                422,
                "challenge_quota_reached",
            ),
            (
                ChallengeError::AssigneeReadOnly.into(),
                422,
                "assignee_read_only",
            ),
            (
                ChallengeError::DataIntegrity(id).into(),
                500,
                "internal_error",
            ),
            (
                ChallengeError::Tags(TagSetError::UnknownTag).into(),
                422,
                "unknown_tag",
            ),
            (
                NoteError::Tags(TagSetError::TooManyTags).into(),
                422,
                "too_many_tags",
            ),
            (TagError::InsufficientRole.into(), 403, "insufficient_role"),
            (TagError::TagNotFound.into(), 404, "tag_not_found"),
            (TagError::SystemTag.into(), 409, "system_tag"),
            (TagError::TagExists.into(), 409, "tag_exists"),
            (TagError::InvalidName.into(), 422, "invalid_tag_name"),
            (TagError::TagQuotaReached.into(), 422, "tag_quota_reached"),
            (NoteError::NoteNotFound.into(), 404, "note_not_found"),
            (NoteError::NotAuthor.into(), 403, "not_note_author"),
            (
                NoteError::Revision(RevisionError::Exhausted).into(),
                409,
                "revision_exhausted",
            ),
            (NoteError::InvalidTitle.into(), 422, "invalid_note_title"),
            (NoteError::BodyTooLong.into(), 422, "note_body_too_long"),
            (NoteError::InvalidBody.into(), 422, "invalid_note_body"),
            (
                NoteError::NoteQuotaReached.into(),
                422,
                "note_quota_reached",
            ),
            (NoteError::DataIntegrity(id).into(), 500, "internal_error"),
            (RevealError::FlagNotSet.into(), 404, "flag_not_set"),
            (
                RevealError::InvalidCursor(InvalidCursor).into(),
                422,
                "invalid_cursor",
            ),
            (
                ChallengeError::InvalidCursor(InvalidCursor).into(),
                422,
                "invalid_cursor",
            ),
            (
                NoteError::InvalidCursor(InvalidCursor).into(),
                422,
                "invalid_cursor",
            ),
            (RevealError::FlagUnreadable.into(), 500, "flag_unreadable"),
        ]) {
            let response = error.into_response();
            assert_eq!(response.status().as_u16(), status, "{code}");
            assert_eq!(body_of(response).await, json!({ "error": code }));
        }

        let stale = RevisionError::Stale {
            expected: 2,
            current: 7,
        };
        let response = AppError::from(NoteError::Revision(stale)).into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            body_of(response).await,
            json!({ "error": "stale_revision", "current": 7 })
        );
    }

    /// Every code above has its sentence in the frontend: one it does not know
    /// is shown as "something went wrong". Its own tests hold each code to a
    /// translation.
    #[test]
    fn the_frontend_knows_every_code() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("readable");
        let known = read("../../../frontend/src/lib/api-error.ts");
        let source = read("src/error.rs");
        let source = source.split("#[cfg(test)]").next().unwrap_or_default();

        let is_code = |text: &&str| {
            text.contains('_') && text.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        };
        // Between two quotes: every second piece. The names of JSON fields are
        // the only other words written so.
        let fields = [
            "resend_token",
            "retry_after_secs",
            "current_terms_version",
            "current_privacy_version",
        ];
        let codes: std::collections::BTreeSet<&str> = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.split('"').skip(1).step_by(2))
            .filter(is_code)
            .filter(|code| !fields.contains(code))
            .collect();
        assert!(codes.len() > 100, "only {} codes were found", codes.len());
        for code in codes {
            assert!(known.contains(&format!("\"{code}\",")), "{code}");
        }
    }

    /// The contact limiter being down is a refusal, not a crash: the route
    /// fails closed with 503, which tells the client to retry later.
    #[tokio::test]
    async fn an_unreachable_contact_limiter_is_503_service_unavailable() {
        let redis_down = redis::RedisError::from(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "redis is down",
        ));

        let response = AppError::Contact(ContactError::Redis(redis_down)).into_response();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body_of(response).await["error"], "service_unavailable");
    }

    /// No slot for the Argon2 or the image work is a load condition: 503 on
    /// every route that does some, never the 500 of a failure.
    #[tokio::test]
    async fn a_lack_of_slots_is_503_service_unavailable() {
        use services::work_slots::Busy;

        for error in [
            AppError::Auth(AuthError::Password(PasswordError::Busy(Busy))),
            AppError::Setup(SetupError::Password(PasswordError::Busy(Busy))),
            AppError::Avatar(AvatarError::Busy(Busy)),
        ] {
            let name = error.to_string();
            let response = error.into_response();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{name}");
            assert_eq!(body_of(response).await["error"], "service_unavailable");
        }
    }

    /// Told apart from a file that cannot be read: a smaller copy will do.
    #[tokio::test]
    async fn an_image_with_too_many_pixels_has_its_own_code() {
        let error = AppError::Avatar(AvatarError::DimensionsTooLarge { limit: 4096 });
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_of(response).await["error"],
            "avatar_dimensions_too_large"
        );
    }

    /// A notification the mail provider refuses is the provider's answer,
    /// not a crash: 502, as for the setup's test mail.
    #[tokio::test]
    async fn a_refused_contact_mail_is_502_email_send_failed() {
        let rejected = services::email_service::EmailError::Rejected {
            status: 422,
            answer: "refused".to_owned(),
        };

        let response = AppError::Contact(ContactError::Email(rejected)).into_response();

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(body_of(response).await["error"], "email_send_failed");
    }

    /// The contact form's 429 carries the same Retry-After header as every
    /// other rate limit, with the delay also in the body.
    #[tokio::test]
    async fn the_contact_rate_limit_carries_retry_after() {
        let response = AppError::Contact(ContactError::RateLimited {
            retry_after_secs: 42,
        })
        .into_response();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .map(|value| value.to_str().unwrap()),
            Some("42")
        );

        let body = body_of(response).await;
        assert_eq!(body["error"], "rate_limited");
        assert_eq!(body["retry_after_secs"], 42);
    }

    /// U+0000 in a query is the client's text, not a failure of ours, and is
    /// recognised under every family that wraps a database error. Any other
    /// refusal by the database stays a 500.
    #[tokio::test]
    async fn a_text_the_database_cannot_hold_is_422_whatever_wraps_it() {
        use domain::entities::users;
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, sea_query::Expr};

        let db = crate::test_support::db().await;
        let refused = async || {
            users::Entity::find()
                .filter(users::Column::Username.eq("a\0b"))
                .one(&db)
                .await
                .expect_err("PostgreSQL refuses it")
        };
        for err in [
            AppError::Db(refused().await),
            AppError::Auth(AuthError::Db(refused().await)),
            AppError::Setup(SetupError::Db(refused().await)),
            AppError::Team(TeamError::Db(refused().await)),
            AppError::Team(TeamError::Slug(slug_service::SlugError::Db(
                refused().await,
            ))),
            AppError::Workspace(WorkspaceError::Db(refused().await)),
            AppError::Workspace(WorkspaceError::Team(TeamError::Db(refused().await))),
            AppError::WorkspaceInvitation(WorkspaceInvitationError::Db(refused().await)),
            AppError::Permissions(PermissionsError::Db(refused().await)),
        ] {
            let what = format!("{err:?}");
            let response = err.into_response();
            assert_eq!(
                response.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{what}"
            );
            assert_eq!(body_of(response).await["error"], "invalid_text", "{what}");
        }

        let other = users::Entity::find()
            .filter(Expr::cust("1 / 0 = 1"))
            .one(&db)
            .await
            .expect_err("a division by zero");
        let response = AppError::Db(other).into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// A refused body is logged by our field and the position. Neither the
    /// value nor a field the client made up is in the line.
    #[test]
    fn a_refused_body_is_placed_without_its_content() {
        use domain::dto::auth::LoginRequest;

        for (body, place) in [
            (
                r#"{"username_or_email":"ada","password":123456789012}"#,
                "password, line 1 column 50",
            ),
            (
                r#"{"username_or_email":"ada"}"#,
                "password, line 1 column 27",
            ),
            (r#"{"hunter2":1}"#, "line 1 column 10"),
            (r#"{"username_or_email":hunter2}"#, "line 1 column 22"),
        ] {
            let refused = Json::<LoginRequest>::from_bytes(body.as_bytes())
                .err()
                .expect("the body is refused");
            assert_eq!(rejection_place(&refused.body_text()), place, "{body}");
        }
        assert_eq!(rejection_place("said otherwise"), "position unknown");
    }

    /// Whatever a client sends in place of a flag, neither the log nor the
    /// answer repeats it: a number, a list, a field named after it, a body cut
    /// short.
    #[tokio::test]
    async fn a_refused_flag_is_neither_logged_nor_answered() {
        use domain::dto::challenge::{SetFlagInput, SolveInput};

        for (body, place) in [
            (r#"{"flag":918273645}"#, "flag, line 1 column 17"),
            (r#"{"flag":["CTF{918273645}"]}"#, "flag, line 1 column 8"),
            (r#"{"CTF{918273645}":1}"#, "line 1 column 17"),
            (r#"{"flag":"CTF{918273645}"#, "line 1 column 23"),
        ] {
            let refusals = [
                Json::<SolveInput>::from_bytes(body.as_bytes()).err(),
                Json::<SetFlagInput>::from_bytes(body.as_bytes()).err(),
            ];
            for refused in refusals {
                let refused = refused.expect("the body is refused");
                assert_eq!(rejection_place(&refused.body_text()), place, "{body}");
                let answer = body_of(json_body_response(&refused)).await.to_string();
                assert!(!answer.contains("918273645"), "{answer}");
            }
        }
    }
}

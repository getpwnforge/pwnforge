pub mod alerts;
pub mod attachments;
pub mod auth;
pub mod avatars;
pub mod challenges;
pub mod contact;
pub mod flags;
pub mod health;
pub mod instance;
pub mod legal;
pub mod notes;
pub mod setup;
pub mod tags;
pub mod teams;
pub mod workspace_invitations;
pub mod workspace_members;
pub mod workspaces;

use services::log_error::brief;
use services::rate_limit_service::RateLimitDecision;

use crate::error::AppError;

/// An invitation limiter's answer as the route's. Fails closed, as
/// `enforce_limit` does: a session on any team is all an invitation route asks
/// for, and each invitation may send a mail, so unmetered they are a mailer
/// (see docs/security-invariants.md).
pub(crate) fn enforce_invitation_limit<E: std::error::Error + 'static>(
    decision: Result<RateLimitDecision, E>,
) -> Result<(), AppError> {
    enforce_limit("invitation", decision)
}

/// A limiter's answer as the route's: 429 past a window, and 503 when the
/// limiter cannot answer. `limiter` names it in the log line.
pub(crate) fn enforce_limit<E: std::error::Error + 'static>(
    limiter: &'static str,
    decision: Result<RateLimitDecision, E>,
) -> Result<(), AppError> {
    match decision {
        Ok(RateLimitDecision::Allowed) => Ok(()),
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            Err(AppError::RateLimited { retry_after_secs })
        }
        Err(error) => {
            tracing::error!(limiter, error = %brief(&error), "rate limiter unavailable");
            Err(AppError::ServiceUnavailable)
        }
    }
}

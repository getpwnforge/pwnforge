// crates/api/src/middleware/setup.rs
use crate::{error::AppError, state::AppState};
use axum::{extract::FromRequestParts, http::request::Parts};
use services::{instance_service, setup_service::SetupError};

/// Proof that the wizard still has to run and that the caller holds the boot
/// token.
///
/// The database is asked first, whatever the token: it is what knows when
/// another instance ran the wizard. As the first extractor of a route it answers
/// before the body is read, so once the setup is done every request gets the
/// same 404, and none learns from it which username or address has an account.
///
/// An extractor rather than a layer, same reasoning as AuthUser: the
/// requirement is visible in the handler signature and cannot be forgotten
/// when a route is added.
pub struct SetupToken;

impl FromRequestParts<AppState> for SetupToken {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if instance_service::is_setup_completed(&state.db).await? {
            state.setup_token.forget();
            return Err(SetupError::AlreadyCompleted.into());
        }

        // A header rather than the body, so GET routes are covered by the
        // same check.
        let presented = parts
            .headers
            .get("x-setup-token")
            .and_then(|v| v.to_str().ok())
            .ok_or(SetupError::InvalidToken)?;

        state.setup_token.verify(presented)?;

        Ok(SetupToken)
    }
}

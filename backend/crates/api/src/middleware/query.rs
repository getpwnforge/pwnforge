// crates/api/src/middleware/query.rs
use axum::extract::{FromRequestParts, Query};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;
use services::log_error::brief;

use crate::error::AppError;

/// Drop-in replacement for `Query<T>`, for the reason `JsonBody` exists: axum
/// answers in plain text what it could not read.
///
/// `T` denies unknown fields: a filter with a typo in its name would otherwise
/// be dropped, and the whole list taken for the filtered one.
pub struct QueryParams<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for QueryParams<T> {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(params)) => Ok(Self(params)),
            Err(rejection) => {
                tracing::debug!(error = %brief(&rejection), "query parameters refused");
                Err(AppError::InvalidQuery)
            }
        }
    }
}

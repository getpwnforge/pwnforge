use std::net::IpAddr;

use domain::dto::contact::ContactRequest;
use rand::RngExt;
use redis::aio::ConnectionManager;
use sea_orm::DatabaseConnection;
use thiserror::Error;

use crate::background::BackgroundTasks;
use crate::config::Config;
use crate::email_service::{self, EmailError};
use crate::log_error::brief;
use crate::rate_limit_service::{self, RateLimitDecision};
use crate::turnstile_service::{self, TurnstileAction, TurnstileError};

#[derive(Debug, Error)]
pub enum ContactError {
    #[error("too many requests, try again in {retry_after_secs}s")]
    RateLimited { retry_after_secs: u64 },

    #[error(transparent)]
    Turnstile(#[from] TurnstileError),

    #[error(transparent)]
    Email(#[from] EmailError),

    #[error(transparent)]
    Redis(#[from] redis::RedisError),
}

const REFERENCE_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn generate_ticket_reference() -> String {
    let mut rng = rand::rng();
    let code: String = (0..7)
        .map(|_| {
            let idx = rng.random_range(0..REFERENCE_ALPHABET.len());
            REFERENCE_ALPHABET[idx] as char
        })
        .collect();
    format!("PF{code}")
}

/// Sends the message to the operator, then a confirmation to the visitor.
///
/// Only the first is waited for: the visitor is told if it fails. The
/// confirmation goes out after the answer, whether it is sent or held back by
/// its cap, so that neither the answer nor its timing says how many the
/// address already got.
pub async fn submit_contact(
    _db: &DatabaseConnection,
    redis: &mut ConnectionManager,
    config: &Config,
    background: &BackgroundTasks,
    client_ip: IpAddr,
    request: ContactRequest,
) -> Result<(), ContactError> {
    if let RateLimitDecision::Limited { retry_after_secs } =
        rate_limit_service::check_contact_attempt(redis, client_ip).await?
    {
        return Err(ContactError::RateLimited { retry_after_secs });
    }

    turnstile_service::verify(
        config,
        &request.turnstile_token,
        TurnstileAction::Contact,
        client_ip,
    )
    .await?;

    let reference = generate_ticket_reference();

    email_service::send_contact_notification(config, &request, &reference).await?;

    let mut redis = redis.clone();
    let config = config.clone();
    background.spawn(async move {
        confirm_to_visitor(&mut redis, &config, &request, &reference).await;
    });

    Ok(())
}

/// Mails the confirmation, under the cap on confirmations to one address:
/// nothing proves the visitor owns the one they typed. Past it, or without the
/// limiter, no mail goes out. Every failure is logged and swallowed: the
/// visitor has their answer, and the operator the message.
async fn confirm_to_visitor(
    redis: &mut ConnectionManager,
    config: &Config,
    request: &ContactRequest,
    reference: &str,
) {
    match rate_limit_service::check_contact_confirmation_to_address(redis, &request.email).await {
        Ok(RateLimitDecision::Allowed) => {}
        Ok(RateLimitDecision::Limited { .. }) => {
            tracing::info!(%reference, "contact confirmation not sent: the address reached its daily cap");
            return;
        }
        Err(err) => {
            tracing::error!(error = %brief(&err), %reference, "contact confirmation limiter unavailable, mail not sent");
            return;
        }
    }

    if let Err(err) = email_service::send_contact_confirmation(config, request, reference).await {
        tracing::warn!(error = %brief(&err), %reference, "failed to send contact confirmation mail");
    }
}

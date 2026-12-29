// crates/services/src/known_device.rs
//! The cookie a browser keeps once it signed in to an account, so that the
//! failed attempts of others cannot keep its owner out (see
//! `auth_service::login`).
//!
//! It signs nobody in and replaces no password: stolen, it is worth its own
//! share of attempts on that one account, and nothing else.
//!
//! No table, two checks. The signature needs no query, so a forged cookie
//! costs none. What ties it to the account's password is checked afterwards,
//! once the account the caller named has been read: a new password ends every
//! known device.
use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, crypto};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{config::Config, jwt_service::JwtError};
use domain::entities::users;

pub const TTL_SECS: i64 = 90 * 24 * 60 * 60;

/// Each derives a key of its own from `JWT_SECRET`. The access token's key
/// would not do: its claims are among these, and unknown ones are ignored, so
/// this cookie would then be a session.
const COOKIE_KEY: &str = "pwnforge known device: cookie";
const PASSWORD_KEY: &str = "pwnforge known device: password";

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: Uuid,
    /// The device's number, random, which its attempts are counted on.
    jti: Uuid,
    /// A keyed digest of the password's hash. See `password_message`.
    pwd: String,
    iat: i64,
    exp: i64,
}

/// A cookie this instance signed, not expired. Whether it is worth anything
/// for an account is `vouches_for`'s to say.
pub struct KnownDevice {
    claims: Claims,
}

impl KnownDevice {
    pub fn id(&self) -> Uuid {
        self.claims.jti
    }

    /// Whether it was given out for this account, under its current password.
    pub fn vouches_for(&self, config: &Config, account: &users::Model) -> bool {
        self.claims.sub == account.id
            && derive_key(config, PASSWORD_KEY)
                .and_then(|key| {
                    crypto::verify(
                        &self.claims.pwd,
                        &password_message(self.claims.jti, &account.password_hash),
                        &DecodingKey::from_secret(key.as_bytes()),
                        Algorithm::HS256,
                    )
                })
                .unwrap_or(false)
    }
}

/// Reads a cookie, without any query. `None` for whatever is not one of ours.
pub fn read(config: &Config, cookie: &str) -> Option<KnownDevice> {
    let key = derive_key(config, COOKIE_KEY).ok()?;
    jsonwebtoken::decode::<Claims>(
        cookie,
        &DecodingKey::from_secret(key.as_bytes()),
        &Validation::new(Algorithm::HS256),
    )
    .ok()
    .map(|token| KnownDevice {
        claims: token.claims,
    })
}

/// The cookie for a browser that just proved it holds the account, by its
/// password or by its mailbox. `known` is the device it already was for this
/// account, whose number it keeps: a new one would be a new share of attempts
/// at every sign-in.
pub fn issue(
    config: &Config,
    account_id: Uuid,
    password_hash: &str,
    known: Option<&KnownDevice>,
) -> Result<String, JwtError> {
    let now = Utc::now().timestamp();
    let jti = known.map_or_else(Uuid::new_v4, KnownDevice::id);
    let claims = Claims {
        sub: account_id,
        jti,
        pwd: crypto::sign(
            &password_message(jti, password_hash),
            &EncodingKey::from_secret(derive_key(config, PASSWORD_KEY)?.as_bytes()),
            Algorithm::HS256,
        )?,
        iat: now,
        exp: now + TTL_SECS,
    };
    let key = derive_key(config, COOKIE_KEY)?;
    Ok(jsonwebtoken::encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(key.as_bytes()),
    )?)
}

fn password_message(jti: Uuid, password_hash: &str) -> Vec<u8> {
    format!("{jti} {password_hash}").into_bytes()
}

/// HMAC-SHA-256 of the label under `JWT_SECRET`. No access token is ever a
/// signature of a label: what those sign has a dot in it, and no label does.
fn derive_key(config: &Config, label: &str) -> Result<String, jsonwebtoken::errors::Error> {
    crypto::sign(
        label.as_bytes(),
        &EncodingKey::from_secret(config.jwt_secret.as_bytes()),
        Algorithm::HS256,
    )
}

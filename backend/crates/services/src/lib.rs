mod account_password;
pub mod activity_service;
pub mod admin_service;
pub mod alert_service;
pub mod attachment_service;
pub mod audit_service;
pub mod auth_service;
pub mod auth_token_service;
pub mod avatar_service;
pub mod background;
pub mod blocked_email_service;
pub mod challenge_history;
pub mod challenge_list;
pub mod challenge_service;
pub mod config;
pub mod contact_service;
mod departure_service;
pub mod email_service;
pub mod flag_cipher;
pub mod flag_service;
pub mod instance_service;
pub mod invitation_service;
pub mod jwt_service;
pub mod known_device;
pub mod legal_service;
pub mod log_error;
pub mod note_service;
pub mod object_purge_service;
pub mod orphan_service;
pub mod page_cursor;
pub mod password_service;
mod people;
pub mod permissions_service;
pub mod quotas;
pub mod rate_limit_service;
pub mod redis_link;
pub mod revision;
pub mod search_text;
pub mod session_service;
pub mod setup_service;
pub mod slug_service;
pub mod stats_service;
pub mod storage_service;
pub mod suspension_cache;
pub mod tag_service;
pub mod team_service;
pub mod token_service;
pub mod transfer;
pub mod transfer_slots;
pub mod turnstile_service;
mod url;
pub mod work_slots;
pub mod workspace_invitation_service;
pub mod workspace_service;

use std::time::Duration;

use config::Config;
use redis_link::RedisLink;
use sea_orm::{ConnectOptions, Database, DatabaseConnection};

rust_i18n::i18n!("locales", fallback = "en");

/// The prepared statements a connection keeps, there and on the server.
///
/// PostgreSQL holds the parsed text and the plan of each, about 100 KiB, for as
/// long as the connection has it. A query that takes a list is another
/// statement at each length, so a caller who varies their filters fills any
/// cache: sqlx's own default, 100, on every connection of the pool, is more
/// than the 256 MiB the bundled database has once its buffers are full.
///
/// Never 0: sqlx then prepares every query under a name and closes none.
const PREPARED_STATEMENTS: usize = 16;

/// Opens the SeaORM connection pool from `config.database_url`.
///
/// The pool is sized explicitly rather than left to SeaORM's default of 100.
/// That default is both larger than the bundled Postgres container can serve
/// comfortably (its own `max_connections` is 100, shared with migrations, the
/// admin CLI and any operator session) and invisible, which makes it useless
/// as the reference point for sizing anything downstream, and the API's
/// concurrency limit is derived from this number.
pub async fn connect_db(config: &Config) -> anyhow::Result<DatabaseConnection> {
    let options = pool_options(&config.database_url, config.database_max_connections);
    Ok(Database::connect(options).await?)
}

fn pool_options(url: &str, connections: u32) -> ConnectOptions {
    let mut options = ConnectOptions::new(url);
    options
        .max_connections(connections)
        // One warm connection is enough: a cold instance should not hold open
        // connections it is not using, and the pool grows on demand.
        .min_connections(1)
        // Bounded rather than infinite: a caller waiting forever on a pool
        // permit ties up a request handler with no way to shed it. Kept below
        // the API request timeout so the pool gives up first and the failure
        // is attributed to the database rather than to the request as a whole.
        .acquire_timeout(Duration::from_secs(10))
        .map_sqlx_postgres_opts(|postgres| postgres.statement_cache_capacity(PREPARED_STATEMENTS))
        .sqlx_logging(false);
    options
}

/// How long Redis may take to be there when the process starts. In Compose the
/// backend waits for a healthy Redis; anywhere else, both may start together.
const REDIS_STARTUP: Duration = Duration::from_secs(15);

/// Opens the link to Redis from `config.redis_url`.
pub async fn connect_redis(config: &Config) -> anyhow::Result<RedisLink> {
    let client = redis::Client::open(config.redis_url.as_str())?;
    RedisLink::within(&client, REDIS_STARTUP)
        .await
        .map_err(|error| anyhow::anyhow!(redis_link::cause(&error)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    /// Whatever the number of queries, and whatever the URL asks for.
    #[tokio::test]
    async fn a_connection_keeps_few_prepared_statements() {
        let url = test_env::database_url();
        let separator = if url.contains('?') { '&' } else { '?' };
        let url = format!("{url}{separator}statement-cache-capacity=500");
        let db = Database::connect(pool_options(&url, 1))
            .await
            .expect("the test database must be reachable");
        let kept = async |sql: String| -> i64 {
            db.query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
                .await
                .expect("the query must succeed")
                .expect("one row")
                .try_get_by_index(0)
                .expect("a number")
        };
        for n in 0..3 * PREPARED_STATEMENTS {
            kept(format!("SELECT {n}::bigint")).await;
        }
        let count = kept("SELECT count(*) FROM pg_prepared_statements".to_owned()).await;
        // The one that counts is made before the oldest is closed.
        let most = PREPARED_STATEMENTS as i64 + 1;
        assert!((2..=most).contains(&count), "{count}");
    }
}

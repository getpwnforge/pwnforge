// crates/api/src/main.rs
mod app;
#[cfg(test)]
mod content_matrix;
mod error;
mod healthcheck;
mod large_text;
mod middleware;
mod openapi;
#[cfg(test)]
mod redis_outage;
mod routes;
mod shutdown;
#[cfg(test)]
mod spec_walk;
mod state;
mod tasks;
#[cfg(test)]
mod test_support;

use migration::MigratorTrait;
use services::config::Config;
use state::AppState;
use std::sync::Arc;
use std::time::Duration;

use services::avatar_service;
use services::background::{BackgroundTasks, Shutdown};
use services::flag_service;
use services::setup_service::{self, BootToken};
use services::storage_service::{ObjectStore, S3Store};
use services::transfer_slots;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // The container healthcheck: probes the running server, before anything
    // below loads configuration or opens a connection.
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        std::process::exit(healthcheck::run().await);
    }

    dotenvy::dotenv().ok();

    // Initialize logging
    middleware::tracing::init_tracing();

    let mut config = Config::from_env()?;
    let port = config.port;

    // warn! rather than a refusal: a local instance runs on plain HTTP.
    if !config.public_url_is_https() {
        tracing::warn!(
            public_url = %config.public_url,
            "PUBLIC_URL is not https. Fine for local development; anywhere else, serve \
             the instance behind a TLS-terminating reverse proxy: without it the setup \
             token, every password and the session cookies cross the network in clear, \
             and browsers drop the session cookies while COOKIE_SECURE is on"
        );
    }

    let db = services::connect_db(&config).await?;
    let redis = services::connect_redis(&config).await?;

    let encoding = jsonwebtoken::EncodingKey::from_secret(config.jwt_secret.as_bytes());
    let decoding = jsonwebtoken::DecodingKey::from_secret(config.jwt_secret.as_bytes());

    // Run database migrations
    migration::Migrator::up(&db, None).await?;

    // Before anything can write a flag: with another key than the one the
    // database is encrypted with, none opens. The message says what to do.
    flag_service::check_keys(&db, &config.flag_keys).await?;

    // Run database seeding
    seed::run(&db).await?;

    // HeadBucket on both buckets before the listener opens. An instance whose
    // buckets are missing, misnamed, or unreachable fails here with a sentence
    // naming the bucket, rather than on the first user who uploads an avatar.
    //
    // Note there is deliberately no `depends_on: garage` in docker-compose.yml.
    // Since Compose 2.20 a dependency re-enables its own profile, so declaring
    // one would start the bundled object store for an operator running against
    // AWS. Readiness is this check's job instead.
    let storage = ObjectStore::S3(S3Store::new(&config.storage));

    storage.health().await.map_err(|error| {
        anyhow::anyhow!(
            "object storage is not usable: {error}. \
             Check PWNFORGE_S3_* and, for the bundled object store, that the \
             garage-init container has run (COMPOSE_PROFILES=garage)."
        )
    })?;

    // Taken out of the configuration: `BootToken` forgets its own once the
    // wizard has run, and must hold the only copy.
    let setup_token = match setup_service::issue_boot_token(&db, config.setup_token.take()).await? {
        Some((token, notice)) => {
            // warn! rather than info!: the operator must not miss it, and
            // it is the one line that matters on a first boot.
            tracing::warn!("{notice}");
            token
        }
        None => BootToken::default(),
    };

    let flag_keys = config.flag_keys.clone();
    let grace = Duration::from_secs(config.shutdown_grace_secs);
    // Installed before anything listens: as PID 1 in its container, the
    // server drops a signal it has no handler for.
    let stop = shutdown::signal_received()?;

    let background = BackgroundTasks::new();
    let (trigger, stopping) = Shutdown::channel();

    let state = AppState {
        db: db.clone(),
        redis,
        config: Arc::new(config),
        jwt_keys: Arc::new(state::JwtKeys { encoding, decoding }),
        setup_token,
        storage: Arc::new(storage),
        avatar_uploads: &avatar_service::UPLOADS,
        uploads: &transfer_slots::UPLOADS,
        downloads: &transfer_slots::DOWNLOADS,
        large_texts: &transfer_slots::LARGE_TEXTS,
        searches: &transfer_slots::SEARCHES,
        uncounted_writes: Arc::default(),
        background: background.clone(),
    };

    // Background cleanup: runs hourly until the shutdown, which waits for
    // the pass under way.
    background.spawn(tasks::cleanup::run(
        db,
        state.storage.clone(),
        flag_keys,
        stopping,
    ));

    let app = app::build_router(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    ::tracing::info!("listening on {}", listener.local_addr()?);
    shutdown::serve(listener, app, &background, trigger, stop, grace).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::test_support::in_scratch_database;
    use domain::entities::categories;
    use sea_orm::sea_query::Expr;
    use sea_orm::{
        ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    };

    /// What the boot seed must leave in `categories`, in display order.
    const EXPECTED: [(&str, &str, i32); 6] = [
        ("web", "blue", 10),
        ("pwn", "rose", 20),
        ("crypto", "violet", 30),
        ("rev", "teal", 40),
        ("forensic", "amber", 50),
        ("misc", "ember", 60),
    ];

    async fn stored(db: &DatabaseConnection) -> Vec<(String, String, i32)> {
        categories::Entity::find()
            .select_only()
            .columns([
                categories::Column::Slug,
                categories::Column::Color,
                categories::Column::DisplayOrder,
            ])
            .order_by_asc(categories::Column::DisplayOrder)
            .into_tuple()
            .all(db)
            .await
            .expect("the categories must be readable")
    }

    fn expected() -> Vec<(String, String, i32)> {
        EXPECTED
            .map(|(slug, color, order)| (slug.to_owned(), color.to_owned(), order))
            .to_vec()
    }

    /// The seed run at every boot writes the six system categories, runs a
    /// second time without error or duplicate, and puts back a colour and an
    /// order changed since: an upsert, not an insert that skips what exists.
    #[tokio::test]
    async fn the_boot_seed_upserts_the_system_categories() {
        in_scratch_database(|db| async move {
            seed::run(&db).await.expect("the first seed must succeed");
            assert_eq!(stored(&db).await, expected());

            seed::run(&db)
                .await
                .expect("a second seed must succeed too");
            assert_eq!(
                stored(&db).await,
                expected(),
                "the second run changes nothing"
            );

            categories::Entity::update_many()
                .col_expr(categories::Column::Color, Expr::value("rose"))
                .col_expr(categories::Column::DisplayOrder, Expr::value(99))
                .filter(categories::Column::Slug.eq("web"))
                .exec(&db)
                .await
                .expect("a category can be changed by hand");
            assert_ne!(stored(&db).await, expected());

            seed::run(&db)
                .await
                .expect("the seed must succeed over the change");
            assert_eq!(
                stored(&db).await,
                expected(),
                "the seed puts the colour and the order back"
            );

            db.close().await.ok();
        })
        .await;
    }
}

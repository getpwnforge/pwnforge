// crates/api/src/state.rs
use jsonwebtoken::{DecodingKey, EncodingKey};
use sea_orm::DatabaseConnection;
use services::background::BackgroundTasks;
use services::config::Config;
use services::redis_link::RedisLink;
use services::setup_service::BootToken;
use services::storage_service::ObjectStore;
use services::transfer_slots::TransferSlots;
use services::work_slots::WorkSlots;
use std::sync::Arc;

use crate::middleware::workspace::UncountedWrites;

#[derive(Clone)]
pub struct AppState {
    pub db: DatabaseConnection,
    pub redis: RedisLink,
    pub config: Arc<Config>,
    pub jwt_keys: Arc<JwtKeys>,
    pub setup_token: BootToken,
    /// Built once at boot and shared. The S3 client holds its own connection
    /// pool, so rebuilding it per request would throw that away.
    pub storage: Arc<ObjectStore>,
    /// The avatar uploads whose body may be in memory at once. One bound for
    /// the process, `avatar_service::UPLOADS`; here so that a test can fill
    /// one of its own.
    pub avatar_uploads: &'static WorkSlots,
    /// The files on their way in, and out: `transfer_slots::UPLOADS` and
    /// `DOWNLOADS`, here for the same reason.
    pub uploads: &'static TransferSlots,
    pub downloads: &'static TransferSlots,
    /// The texts of 64 KiB or more that may be in memory at once, on their way
    /// in or out: `transfer_slots::LARGE_TEXTS`, here for the same reason.
    pub large_texts: &'static TransferSlots,
    /// The searches among challenges that may run at once:
    /// `transfer_slots::SEARCHES`, here for the same reason.
    pub searches: &'static TransferSlots,
    /// The writes that went through while Redis could not count them.
    pub uncounted_writes: Arc<UncountedWrites>,
    /// The work a request leaves running after its answer, tracked so that a
    /// shutdown waits for it (see `shutdown`).
    pub background: BackgroundTasks,
}

pub struct JwtKeys {
    pub encoding: EncodingKey,
    pub decoding: DecodingKey,
}

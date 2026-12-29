//! The object store of the tests, as the configuration the services take. The
//! store comes from `test_env`.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use services::config::StorageConfig;

pub fn storage_config() -> StorageConfig {
    let test = test_env::object_storage();
    StorageConfig {
        endpoint: Some(test.endpoint),
        region: test.region,
        access_key_id: test.access_key_id,
        secret_access_key: test.secret_access_key,
        force_path_style: true,
        bucket_attachments: test.bucket_attachments,
        bucket_avatars: test.bucket_avatars,
        key_prefix: None,
        public_base_url: None,
    }
}

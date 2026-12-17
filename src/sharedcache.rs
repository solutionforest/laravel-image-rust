//! Optional shared derivative tier backed by a `laravel-rust` cache store (for example Redis).
//!
//! Lookup order on the dynamic route is: in-process memory, this shared store, the cache disk,
//! then generate. Only small encoded derivatives and alias records are kept here (bounded by
//! `IMAGE_CACHE_STORE_MAX_BYTES` and `IMAGE_CACHE_STORE_TTL`); larger images stay on the disk.
//! Every failure is swallowed so an unreachable store only degrades to the disk path.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use laravel::storage::Bytes;
use laravel::time::ToSpan;

use crate::ImageConfig;

const KEY_PREFIX: &str = "laravel-image:";

/// Returns the configured store name when the shared tier is enabled.
fn store_name(config: &ImageConfig) -> Option<&str> {
    config
        .cache_store
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// Reads a derivative or alias from the shared store.
pub(crate) async fn get(config: &ImageConfig, key: &str) -> Option<Bytes> {
    let store = laravel::cache::store(store_name(config)?).ok()?;
    let encoded: String = store
        .get(&format!("{KEY_PREFIX}{key}"))
        .await
        .ok()
        .flatten()?;
    BASE64.decode(encoded).ok().map(Bytes::from)
}

/// Writes a derivative or alias to the shared store (no-op when disabled or over the size cap).
pub(crate) async fn put(config: &ImageConfig, key: &str, data: &Bytes) {
    let Some(name) = store_name(config) else {
        return;
    };
    if data.len() as u64 > config.cache_store_max_bytes {
        return;
    }
    let Ok(store) = laravel::cache::store(name) else {
        return;
    };
    let ttl = i64::from(config.cache_store_ttl.max(1));
    let _ = store
        .put(
            &format!("{KEY_PREFIX}{key}"),
            BASE64.encode(data),
            ttl.seconds(),
        )
        .await;
}

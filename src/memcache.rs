//! Optional in-memory LRU for encoded derivatives, plus a short-TTL source metadata cache.
//!
//! Each cache hit on the dynamic route otherwise costs 2–3 storage round-trips (source metadata,
//! cache-disk `get`), which is slow on S3. When `IMAGE_MEMORY_CACHE_BYTES` is set, a warm
//! derivative is served straight from memory.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use laravel::storage::Bytes;

/// How long a cached source `(size, last-modified)` pair stays valid.
const META_TTL: Duration = Duration::from_secs(2);
/// Hard cap on distinct metadata entries so a flood of paths cannot grow the map unbounded.
const META_MAX_ENTRIES: usize = 4096;

static CACHE: OnceLock<Mutex<MemCache>> = OnceLock::new();

struct MetaEntry {
    size: u64,
    modified: u64,
    expires: Instant,
}

#[derive(Default)]
struct MemCache {
    limit: usize,
    size: usize,
    tick: u64,
    items: HashMap<String, (Bytes, u64)>,
    meta: HashMap<String, MetaEntry>,
}

impl MemCache {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            size: 0,
            tick: 0,
            items: HashMap::new(),
            meta: HashMap::new(),
        }
    }

    const fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get(&mut self, key: &str) -> Option<Bytes> {
        let tick = self.next_tick();
        let (data, last) = self.items.get_mut(key)?;
        *last = tick;
        Some(data.clone())
    }

    fn put(&mut self, key: &str, data: Bytes) {
        if data.len() > self.limit {
            return;
        }
        let len = data.len();
        let tick = self.next_tick();
        if let Some((old, _)) = self.items.insert(key.to_owned(), (data, tick)) {
            self.size = self.size.saturating_sub(old.len());
        }
        self.size += len;
        while self.size > self.limit {
            let Some(victim) = self
                .items
                .iter()
                .min_by_key(|(_, (_, last))| *last)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((old, _)) = self.items.remove(&victim) {
                self.size = self.size.saturating_sub(old.len());
            }
        }
    }

    fn get_meta(&self, key: &str) -> Option<(u64, u64)> {
        let entry = self.meta.get(key)?;
        if Instant::now() > entry.expires {
            return None;
        }
        Some((entry.size, entry.modified))
    }

    fn put_meta(&mut self, key: &str, size: u64, modified: u64) {
        if self.meta.len() > META_MAX_ENTRIES {
            self.meta.clear();
        }
        self.meta.insert(
            key.to_owned(),
            MetaEntry {
                size,
                modified,
                expires: Instant::now() + META_TTL,
            },
        );
    }
}

fn cache(limit: u64) -> Option<&'static Mutex<MemCache>> {
    if limit == 0 {
        return None;
    }
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    Some(CACHE.get_or_init(|| Mutex::new(MemCache::new(limit))))
}

/// Returns a cached derivative for `key`, or `None` when disabled/missing.
pub(crate) fn get(limit: u64, key: &str) -> Option<Bytes> {
    let cache = cache(limit)?;
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get(key)
}

/// Stores an encoded derivative under `key` (no-op when disabled or oversized).
pub(crate) fn put(limit: u64, key: &str, data: Bytes) {
    let Some(cache) = cache(limit) else {
        return;
    };
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.put(key, data);
}

/// Empties the in-memory derivative and metadata caches (used by `image:clear`).
pub(crate) fn clear() {
    if let Some(cache) = CACHE.get() {
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.items.clear();
        guard.meta.clear();
        guard.size = 0;
    }
}

/// Returns cached `(size, last-modified)` for a source path, or `None` when disabled/expired.
pub(crate) fn get_meta(limit: u64, key: &str) -> Option<(u64, u64)> {
    let cache = cache(limit)?;
    let guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get_meta(key)
}

/// Caches `(size, last-modified)` for a source path (no-op when disabled).
pub(crate) fn put_meta(limit: u64, key: &str, size: u64, modified: u64) {
    let Some(cache) = cache(limit) else {
        return;
    };
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.put_meta(key, size, modified);
}

#[cfg(test)]
mod tests {
    use super::MemCache;

    #[test]
    fn evicts_least_recently_used_by_bytes() {
        let mut cache = MemCache::new(10);
        cache.put("a", vec![0_u8; 4].into());
        cache.put("b", vec![0_u8; 4].into());
        cache.put("c", vec![0_u8; 4].into()); // 12 > 10 -> evict "a"
        assert!(cache.get("a").is_none());
        assert!(cache.get("b").is_some());
        assert!(cache.get("c").is_some());
    }

    #[test]
    fn get_refreshes_recency() {
        let mut cache = MemCache::new(10);
        cache.put("a", vec![0_u8; 4].into());
        cache.put("b", vec![0_u8; 4].into());
        let _ = cache.get("a");
        cache.put("c", vec![0_u8; 4].into()); // evict "b"
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());
    }
}

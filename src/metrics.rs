//! Process-wide, lock-free counters for the signed dynamic image route.

use std::sync::atomic::{AtomicU64, Ordering};

static REQUESTS: AtomicU64 = AtomicU64::new(0);
static CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
static TRANSFORMS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static BYTES_SERVED: AtomicU64 = AtomicU64::new(0);

/// Snapshot of the process-wide image route counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageMetrics {
    /// Total signed route requests handled.
    pub requests: u64,
    /// Derivative cache hits (memory or disk, including 304 lookups).
    pub cache_hits: u64,
    /// Derivative cache misses that require a source fetch/transform.
    pub cache_misses: u64,
    /// Successful pixel transforms (decode -> transform -> encode).
    pub transforms: u64,
    /// Route requests that returned an error response.
    pub errors: u64,
    /// Encoded image body bytes returned by the route.
    pub bytes_served: u64,
}

/// Returns a consistent-enough snapshot of the route counters.
#[must_use]
pub fn metrics() -> ImageMetrics {
    ImageMetrics {
        requests: REQUESTS.load(Ordering::Relaxed),
        cache_hits: CACHE_HITS.load(Ordering::Relaxed),
        cache_misses: CACHE_MISSES.load(Ordering::Relaxed),
        transforms: TRANSFORMS.load(Ordering::Relaxed),
        errors: ERRORS.load(Ordering::Relaxed),
        bytes_served: BYTES_SERVED.load(Ordering::Relaxed),
    }
}

/// Resets all route counters to zero (useful in tests and after metrics collection).
pub fn reset_metrics() {
    for counter in [
        &REQUESTS,
        &CACHE_HITS,
        &CACHE_MISSES,
        &TRANSFORMS,
        &ERRORS,
        &BYTES_SERVED,
    ] {
        counter.store(0, Ordering::Relaxed);
    }
}

pub(crate) fn record_request() {
    REQUESTS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_cache_hit() {
    CACHE_HITS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_cache_miss() {
    CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_transform() {
    TRANSFORMS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_error() {
    ERRORS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_bytes(bytes: usize) {
    BYTES_SERVED.fetch_add(bytes as u64, Ordering::Relaxed);
}

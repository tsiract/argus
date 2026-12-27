//! Lock-free process metrics for `argus-api`.
//!
//! These counters are the node's *runtime* health, as distinct from the index
//! contents `/stats` reports: how many requests arrived, how many the rate
//! limiter shed, how many searches actually ran, and how many upstream faults
//! were hit. Every counter is a monotonic [`AtomicU64`], so bumping one on the
//! request path is cheap and never blocks a handler.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde::Serialize;

/// Process-wide counters, incremented from the request path.
pub(crate) struct Metrics {
    /// When the process began serving, for the uptime gauge.
    started: Instant,
    /// Every request seen, before any shedding.
    requests_total: AtomicU64,
    /// Requests shed with `429` by the rate limiter.
    rate_limited_total: AtomicU64,
    /// `/search` requests that reached the handler.
    searches_total: AtomicU64,
    /// Upstream/target faults observed (a fetch or index failure).
    faults_total: AtomicU64,
}

/// A read-only snapshot of [`Metrics`], taken when `/metrics` is served.
#[derive(Debug, Serialize)]
pub(crate) struct MetricsSnapshot {
    /// Every HTTP request seen since start (before shedding).
    pub(crate) requests_total: u64,
    /// Requests shed with `429` by the rate limiter.
    pub(crate) rate_limited_total: u64,
    /// `/search` requests that reached the handler.
    pub(crate) searches_total: u64,
    /// Upstream/target faults observed (fetch or index failures).
    pub(crate) faults_total: u64,
    /// Seconds since the process started serving.
    pub(crate) uptime_secs: u64,
}

impl Metrics {
    /// Create a zeroed registry, starting the uptime clock now.
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            requests_total: AtomicU64::new(0),
            rate_limited_total: AtomicU64::new(0),
            searches_total: AtomicU64::new(0),
            faults_total: AtomicU64::new(0),
        }
    }

    /// Record an inbound request.
    pub(crate) fn on_request(&self) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a request shed by the rate limiter.
    pub(crate) fn on_rate_limited(&self) {
        self.rate_limited_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a search that reached the engine.
    pub(crate) fn on_search(&self) {
        self.searches_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Record an upstream/target fault.
    pub(crate) fn on_fault(&self) {
        self.faults_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Take a snapshot for the `/metrics` response.
    pub(crate) fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            requests_total: self.requests_total.load(Ordering::Relaxed),
            rate_limited_total: self.rate_limited_total.load(Ordering::Relaxed),
            searches_total: self.searches_total.load(Ordering::Relaxed),
            faults_total: self.faults_total.load(Ordering::Relaxed),
            uptime_secs: self.started.elapsed().as_secs(),
        }
    }
}

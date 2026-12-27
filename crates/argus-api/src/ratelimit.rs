//! Per-client request rate limiting — the API's DoS surface.
//!
//! A public search endpoint is an invitation to flood it. This module gives the
//! API a cheap, allocation-bounded answer: a **fixed-window** counter per client
//! address. Each client may make at most `max` requests per `window`; the
//! `max + 1`-th is refused with `429 Too Many Requests` and a `Retry-After` hint.
//!
//! Design choices that matter for a DoS control:
//! - **Bounded state.** Tracked clients are swept on a timer, so a flood from
//!   many spoofed source addresses cannot grow the map without limit — the
//!   limiter must not become the amplifier it exists to stop.
//! - **Time is injected.** Every check takes the current [`Instant`], so the
//!   logic is a pure function of its inputs and is tested deterministically.
//! - **`0` disables.** A `max` of zero means "no limit", so operators can turn
//!   the guard off without a separate switch.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// The outcome of a rate-limit check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The request is within budget; it may proceed.
    Allow,
    /// The client is over budget; `retry_after` is how long until the window
    /// resets and requests are accepted again.
    Deny {
        /// Time until the current window ends.
        retry_after: Duration,
    },
}

/// A per-client fixed-window rate limiter.
///
/// Not `Clone`: it is intended to live behind a single `Mutex`, shared by the
/// request handlers.
pub struct RateLimiter {
    max: u32,
    window: Duration,
    /// client → (start of its current window, requests seen in it).
    buckets: HashMap<IpAddr, (Instant, u32)>,
    /// When the last sweep of stale buckets ran.
    last_sweep: Instant,
}

impl RateLimiter {
    /// Create a limiter allowing `max` requests per `window`, per client.
    ///
    /// `max == 0` disables limiting entirely. `window` is clamped to at least
    /// one second so a zero/silly window cannot make the limiter a no-op with
    /// surprising arithmetic.
    #[must_use]
    pub fn new(max: u32, window: Duration, now: Instant) -> Self {
        Self {
            max,
            window: window.max(Duration::from_secs(1)),
            buckets: HashMap::new(),
            last_sweep: now,
        }
    }

    /// Whether limiting is active.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.max > 0
    }

    /// Record a request from `client` at time `now` and return the verdict.
    pub fn check(&mut self, client: IpAddr, now: Instant) -> Decision {
        if self.max == 0 {
            return Decision::Allow;
        }
        self.sweep(now);

        let window = self.window;
        let bucket = self.buckets.entry(client).or_insert((now, 0));
        // A clock that has reached the end of the window starts a fresh one.
        if now.duration_since(bucket.0) >= window {
            *bucket = (now, 1);
            return Decision::Allow;
        }
        if bucket.1 < self.max {
            bucket.1 += 1;
            Decision::Allow
        } else {
            Decision::Deny {
                retry_after: window.saturating_sub(now.duration_since(bucket.0)),
            }
        }
    }

    /// Drop buckets whose window has fully elapsed, bounding memory.
    ///
    /// Runs at most once per window, so the sweep cost is amortized rather than
    /// paid on every request.
    fn sweep(&mut self, now: Instant) {
        if now.duration_since(self.last_sweep) < self.window {
            return;
        }
        let window = self.window;
        self.buckets
            .retain(|_, (start, _)| now.duration_since(*start) < window);
        self.last_sweep = now;
    }

    /// Number of clients currently tracked — a test hook proving the map stays
    /// bounded.
    #[cfg(test)]
    pub fn tracked_clients(&self) -> usize {
        self.buckets.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, last])
    }

    #[test]
    fn allows_up_to_max_then_denies() {
        let t0 = Instant::now();
        let mut limiter = RateLimiter::new(3, Duration::from_secs(60), t0);
        for _ in 0..3 {
            assert_eq!(limiter.check(ip(1), t0), Decision::Allow);
        }
        assert!(matches!(
            limiter.check(ip(1), t0),
            Decision::Deny { retry_after } if retry_after == Duration::from_secs(60)
        ));
    }

    #[test]
    fn window_resets_after_it_elapses() {
        let t0 = Instant::now();
        let mut limiter = RateLimiter::new(1, Duration::from_secs(10), t0);
        assert_eq!(limiter.check(ip(1), t0), Decision::Allow);
        assert_eq!(
            limiter.check(ip(1), t0 + Duration::from_secs(1)),
            Decision::Deny {
                retry_after: Duration::from_secs(9)
            }
        );
        // Once the window passes, the client is served again.
        assert_eq!(
            limiter.check(ip(1), t0 + Duration::from_secs(10)),
            Decision::Allow
        );
    }

    #[test]
    fn clients_are_isolated() {
        let t0 = Instant::now();
        let mut limiter = RateLimiter::new(1, Duration::from_secs(60), t0);
        assert_eq!(limiter.check(ip(1), t0), Decision::Allow);
        assert_eq!(limiter.check(ip(2), t0), Decision::Allow);
        assert!(matches!(limiter.check(ip(1), t0), Decision::Deny { .. }));
        assert!(matches!(limiter.check(ip(2), t0), Decision::Deny { .. }));
    }

    #[test]
    fn zero_max_disables_limiting() {
        let t0 = Instant::now();
        let mut limiter = RateLimiter::new(0, Duration::from_secs(60), t0);
        assert!(!limiter.enabled());
        for _ in 0..1_000 {
            assert_eq!(limiter.check(ip(1), t0), Decision::Allow);
        }
        assert_eq!(limiter.tracked_clients(), 0);
    }

    #[test]
    fn stale_buckets_are_swept_to_bound_memory() {
        let t0 = Instant::now();
        let mut limiter = RateLimiter::new(5, Duration::from_secs(60), t0);
        for last in 0..200u8 {
            limiter.check(ip(last), t0);
        }
        assert_eq!(limiter.tracked_clients(), 200);
        // A full window later, a new request triggers the sweep and the old
        // clients are forgotten — the map cannot grow without bound.
        limiter.check(ip(250), t0 + Duration::from_secs(61));
        assert_eq!(limiter.tracked_clients(), 1);
    }
}

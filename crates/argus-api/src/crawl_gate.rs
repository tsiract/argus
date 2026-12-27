//! `robots.txt` compliance for outbound fetches.
//!
//! The parser lives in [`argus_crawler::RobotsTxt`]; this is the *policy* half —
//! a per-host cache of a site's `robots.txt` (fetched at most once an hour) plus
//! the politeness clock that enforces its `Crawl-delay`. A URL is fetched only
//! after [`CrawlGate::permit`] says yes and [`CrawlGate::respect_delay`] has
//! waited out the host's minimum interval.
//!
//! Everything is best-effort and permissive *for a single fetch*: a `robots.txt`
//! that is missing is treated as "no restrictions". But a *transient* failure
//! (network error, `5xx`) is never cached as an allow — only a real file or a
//! definitive `404` is — so a momentary hiccup cannot blind the crawler to a
//! real policy for the next hour.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use argus_crawler::RobotsTxt;

/// How long a fetched `robots.txt` is trusted before it is re-fetched.
const TTL: Duration = Duration::from_secs(3600);

/// The longest `Crawl-delay` we will actually wait for. A larger value is
/// clamped, so a hostile `robots.txt` cannot wedge a request for hours.
const MAX_DELAY: Duration = Duration::from_secs(5);

/// The host + path a URL resolves to, for robots matching.
struct Target {
    /// Cache key: `host[:port]`, lowercased.
    host: String,
    /// Request path including any query string.
    path: String,
    /// URL scheme, for rebuilding the `robots.txt` URL.
    scheme: String,
}

impl Target {
    /// Split `url` into a host, path, and scheme; `None` if it is not an
    /// absolute http(s)-style URL with a host.
    fn parse(url: &str) -> Option<Self> {
        let parsed = reqwest::Url::parse(url).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        let host = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host,
        };
        let path = match parsed.query() {
            Some(query) => format!("{}?{}", parsed.path(), query),
            None => parsed.path().to_owned(),
        };
        Some(Self {
            host,
            path,
            scheme: parsed.scheme().to_owned(),
        })
    }

    /// The `robots.txt` URL for this target.
    fn robots_url(&self) -> String {
        format!("{}://{}/robots.txt", self.scheme, self.host)
    }
}

/// One host's cached `robots.txt`.
struct Entry {
    /// Parsed rules, or `None` when the host has no reachable `robots.txt`.
    robots: Option<RobotsTxt>,
    /// When it was fetched (for the TTL).
    fetched_at: Instant,
}

/// Mutable state behind the gate's lock.
#[derive(Default)]
struct Inner {
    /// Host → its cached `robots.txt`.
    cache: HashMap<String, Entry>,
    /// Host → the time of the last reserved fetch (the politeness clock).
    last_fetch: HashMap<String, Instant>,
}

impl Inner {
    /// A cached decision for `path`, or `None` if the entry is missing/stale.
    fn lookup(&self, host: &str, agent: &str, path: &str, now: Instant) -> Option<bool> {
        let entry = self.cache.get(host)?;
        if now.duration_since(entry.fetched_at) >= TTL {
            return None;
        }
        Some(
            entry
                .robots
                .as_ref()
                .is_none_or(|r| r.is_allowed(agent, path)),
        )
    }

    /// Cache the result of fetching a host's `robots.txt`.
    fn store(&mut self, host: &str, robots: Option<RobotsTxt>, now: Instant) {
        self.cache.insert(
            host.to_owned(),
            Entry {
                robots,
                fetched_at: now,
            },
        );
    }

    /// The decision from an already-cached entry (no freshness check).
    fn allowed(&self, host: &str, agent: &str, path: &str) -> bool {
        self.cache
            .get(host)
            .and_then(|e| e.robots.as_ref())
            .is_none_or(|r| r.is_allowed(agent, path))
    }

    /// The host's `Crawl-delay`, if it set one.
    fn delay(&self, host: &str, agent: &str) -> Option<Duration> {
        self.cache
            .get(host)
            .and_then(|e| e.robots.as_ref())
            .and_then(|r| r.crawl_delay(agent))
    }

    /// Reserve the next allowed fetch slot for `host`, returning how long the
    /// caller must wait before fetching.
    fn reserve_slot(&mut self, host: &str, delay: Duration, now: Instant) -> Duration {
        let earliest = match self.last_fetch.get(host) {
            Some(last) => *last + delay,
            None => now,
        };
        let start = now.max(earliest);
        self.last_fetch.insert(host.to_owned(), start);
        start.saturating_duration_since(now)
    }
}

/// The per-host `robots.txt` gate and politeness clock.
#[derive(Default)]
pub struct CrawlGate {
    inner: Mutex<Inner>,
}

impl CrawlGate {
    /// Create an empty gate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `url` may be fetched now, fetching and caching the host's
    /// `robots.txt` first if it is not already known.
    pub async fn permit(&self, http: &reqwest::Client, url: &str, agent: &str) -> bool {
        let Some(target) = Target::parse(url) else {
            return true; // not a fetchable URL — let the fetch itself fail
        };
        let now = Instant::now();
        if let Some(allowed) =
            self.inner
                .lock()
                .unwrap()
                .lookup(&target.host, agent, &target.path, now)
        {
            return allowed;
        }
        let outcome = fetch_robots(http, &target.robots_url()).await;
        let mut inner = self.inner.lock().unwrap();
        match outcome {
            // A real file, or a definitive "no robots.txt": cache both.
            RobotsFetch::Found(robots) => inner.store(&target.host, Some(robots), now),
            RobotsFetch::Absent => inner.store(&target.host, None, now),
            // A transient failure: allow this fetch, but do not cache, so the
            // next request tries again rather than trusting a stale "allow".
            RobotsFetch::Unknown => {}
        }
        inner.allowed(&target.host, agent, &target.path)
    }

    /// Wait out any `Crawl-delay` the host set before the next fetch.
    pub async fn respect_delay(&self, url: &str, agent: &str) {
        let Some(target) = Target::parse(url) else {
            return;
        };
        let delay = self.inner.lock().unwrap().delay(&target.host, agent);
        let Some(delay) = delay else {
            return;
        };
        let delay = delay.min(MAX_DELAY);
        let wait = self
            .inner
            .lock()
            .unwrap()
            .reserve_slot(&target.host, delay, Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// What fetching a host's `robots.txt` produced.
enum RobotsFetch {
    /// A file was served and parsed.
    Found(RobotsTxt),
    /// The host answered definitively that there is no `robots.txt` (a `4xx`).
    Absent,
    /// A transient failure (network error or `5xx`): unknown, must not be cached.
    Unknown,
}

/// Fetch and parse a host's `robots.txt`.
///
/// The distinction matters: a `404` means "no restrictions" and is cached; a
/// network error or `5xx` is transient and must **not** be cached as "allow",
/// or a momentary hiccup would let a crawler ignore a real policy for an hour.
async fn fetch_robots(http: &reqwest::Client, robots_url: &str) -> RobotsFetch {
    match http.get(robots_url).send().await {
        Ok(response) if response.status().is_success() => match response.text().await {
            Ok(body) => RobotsFetch::Found(RobotsTxt::parse(&body)),
            Err(_) => RobotsFetch::Unknown,
        },
        Ok(response) if response.status().is_client_error() => RobotsFetch::Absent,
        _ => RobotsFetch::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_splits_host_path_and_query() {
        let target = Target::parse("https://Example.com:8443/a/b?x=1").unwrap();
        assert_eq!(target.host, "example.com:8443");
        assert_eq!(target.path, "/a/b?x=1");
        assert_eq!(target.robots_url(), "https://example.com:8443/robots.txt");
    }

    #[test]
    fn target_rejects_hostless_urls() {
        assert!(Target::parse("mailto:someone@example.com").is_none());
        assert!(Target::parse("not a url").is_none());
    }

    #[test]
    fn missing_robots_allows_everything() {
        let mut inner = Inner::default();
        inner.store("e.com", None, Instant::now());
        assert!(inner.allowed("e.com", "argus-api", "/anything"));
    }

    #[test]
    fn cached_decisions_apply_until_stale() {
        let mut inner = Inner::default();
        let robots = RobotsTxt::parse("User-agent: *\nDisallow: /private\n");
        let now = Instant::now();
        inner.store("e.com", Some(robots), now);
        assert!(!inner.allowed("e.com", "argus-api", "/private/x"));
        assert!(inner.allowed("e.com", "argus-api", "/public"));
        assert_eq!(
            inner.lookup("e.com", "argus-api", "/private", now),
            Some(false)
        );
        // once past the TTL the entry is stale and must be re-fetched
        let stale = now + TTL + Duration::from_secs(1);
        assert_eq!(inner.lookup("e.com", "argus-api", "/private", stale), None);
    }

    #[test]
    fn crawl_delay_is_read_from_the_cache() {
        let mut inner = Inner::default();
        let robots = RobotsTxt::parse("User-agent: *\nDisallow:\nCrawl-delay: 3\n");
        inner.store("e.com", Some(robots), Instant::now());
        assert_eq!(
            inner.delay("e.com", "argus-api"),
            Some(Duration::from_secs(3))
        );
    }

    #[test]
    fn reserve_slot_enforces_the_gap_between_fetches() {
        let mut inner = Inner::default();
        let now = Instant::now();
        let delay = Duration::from_secs(2);
        assert_eq!(inner.reserve_slot("e.com", delay, now), Duration::ZERO);
        // a second fetch requested immediately must wait one full delay
        assert_eq!(inner.reserve_slot("e.com", delay, now), delay);
        // long after the last fetch, no wait is needed
        let far = now + Duration::from_secs(60);
        assert_eq!(inner.reserve_slot("e.com", delay, far), Duration::ZERO);
    }
}

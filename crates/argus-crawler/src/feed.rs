//! Syndication feeds: parsing and per-site following.
//!
//! Feeds are the cheapest, highest-signal way to follow a site: instead of
//! re-crawling every page on a schedule, a hoster subscribes to the site's
//! advertised feed (discovered by [`crate::meta::PageMeta`]) and only ingests
//! *new* items. That is what "follow RSS accordingly per site" means here:
//!
//! - [`parse_feed`] understands **RSS 2.0**, **Atom**, and **JSON Feed**, and
//!   tolerates real-world malformation (the web is messy).
//! - [`FeedSubscription`] remembers the per-site poll state (interval, ETag,
//!   Last-Modified, newest item seen) so polls are *conditional* and
//!   *incremental* — never a full re-read.
//! - [`FeedScheduler`] holds the subscription set and answers "which feeds are
//!   due right now?" under a [`FollowPolicy`] that caps politeness.
//!
//! Dates are normalized to Unix seconds by a small RFC-3339 / RFC-2822 parser,
//! so an item's recency is comparable regardless of the feed flavor.

use argus_core::{ArgusError, Result};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, BytesText, Event};
use serde::Deserialize;

use crate::meta::FeedKindHint;

/// The concrete feed flavor that was parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedKind {
    /// RSS 2.0 (`<rss><channel>…`).
    Rss,
    /// Atom (`<feed xmlns="…Atom">`).
    Atom,
    /// JSON Feed.
    Json,
}

impl FeedKind {
    /// Lower-case label.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rss => "rss",
            Self::Atom => "atom",
            Self::Json => "json",
        }
    }

    /// Map a head-declared hint to a concrete kind (used when a site advertises
    /// a flavor before we have fetched the body).
    #[must_use]
    pub fn from_hint(hint: FeedKindHint) -> Self {
        match hint {
            FeedKindHint::Rss => Self::Rss,
            FeedKindHint::Atom => Self::Atom,
            FeedKindHint::Json => Self::Json,
        }
    }
}

/// A single feed item — one syndicated entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeedItem {
    /// Stable item id (`<guid>` in RSS, `<id>` in Atom, `id` in JSON Feed).
    pub id: Option<String>,
    /// Item title.
    pub title: Option<String>,
    /// Canonical link to the item's page.
    pub link: Option<String>,
    /// Publication time, Unix seconds.
    pub published_unix: Option<i64>,
    /// Last-updated time, Unix seconds.
    pub updated_unix: Option<i64>,
    /// Short summary/excerpt.
    pub summary: Option<String>,
    /// Full content, when the feed carries it.
    pub content: Option<String>,
    /// Author name, when present.
    pub author: Option<String>,
}

impl FeedItem {
    /// Best available timestamp (published, else updated).
    #[must_use]
    pub fn timestamp(&self) -> Option<i64> {
        self.published_unix.or(self.updated_unix)
    }

    /// The text that should be indexed for this item.
    #[must_use]
    pub fn indexable_text(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if let Some(t) = &self.title {
            parts.push(t);
        }
        if let Some(s) = &self.summary {
            parts.push(s);
        }
        if let Some(c) = &self.content {
            parts.push(c);
        }
        parts.join(" ")
    }
}

/// A parsed feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feed {
    /// The flavor that was detected.
    pub kind: FeedKind,
    /// Feed/channel title.
    pub title: Option<String>,
    /// The site's home page.
    pub home: Option<String>,
    /// Feed/channel description (RSS `description` / Atom `subtitle`).
    pub description: Option<String>,
    /// Items, in document order.
    pub items: Vec<FeedItem>,
}

impl Feed {
    /// Sort items newest-first by [`FeedItem::timestamp`]; undated items sink.
    pub fn sort_newest_first(&mut self) {
        self.items
            .sort_by_key(|i| std::cmp::Reverse(i.timestamp().unwrap_or(i64::MIN)));
    }

    /// The item links, in order, skipping items without one.
    #[must_use]
    pub fn item_links(&self) -> Vec<&str> {
        self.items
            .iter()
            .filter_map(|i| i.link.as_deref())
            .collect()
    }
}

/// Parse a feed from raw bytes, auto-detecting RSS 2.0, Atom, or JSON Feed.
///
/// # Errors
/// [`ArgusError::Codec`] if the bytes are neither valid XML nor valid JSON.
pub fn parse_feed(bytes: &[u8]) -> Result<Feed> {
    let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if trimmed.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
        parse_json_feed(trimmed)
    } else {
        parse_xml_feed(trimmed)
    }
}

fn parse_xml_feed(bytes: &[u8]) -> Result<Feed> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut xml = XmlParser::default();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => xml.on_start(&e, false),
            Ok(Event::Empty(e)) => xml.on_start(&e, true),
            Ok(Event::End(e)) => xml.on_end(&local_name_bytes(e.name().as_ref())),
            Ok(Event::Text(e)) => {
                let text = decode_text(&e);
                xml.on_text(&text);
            }
            Ok(Event::CData(e)) => {
                let text = String::from_utf8_lossy(&e.into_inner()).into_owned();
                xml.on_text(&text);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(err) => return Err(ArgusError::Codec(format!("feed xml: {err}"))),
        }
        buf.clear();
    }

    Ok(xml.finish())
}

/// Streaming state for the XML (RSS/Atom) parser.
#[derive(Default)]
struct XmlParser {
    kind: Option<FeedKind>,
    title: Option<String>,
    home: Option<String>,
    description: Option<String>,
    items: Vec<FeedItem>,
    cur: Option<FeedItem>,
    stack: Vec<String>,
    in_author: bool,
}

impl XmlParser {
    fn on_start(&mut self, e: &BytesStart<'_>, empty: bool) {
        let name = local_name_bytes(e.name().as_ref());
        if self.stack.is_empty() {
            self.kind = Some(match name.as_str() {
                "feed" => FeedKind::Atom,
                _ => FeedKind::Rss,
            });
        }

        match name.as_str() {
            "item" | "entry" => self.cur = Some(FeedItem::default()),
            "author" => self.in_author = true,
            "link" => self.on_link(e),
            _ => {}
        }

        if !empty {
            self.stack.push(name);
        }
    }

    /// Handle `<link>`: RSS carries the URL as text; Atom as an `href` attribute.
    fn on_link(&mut self, e: &BytesStart<'_>) {
        let Some(href) = attribute(e, "href") else {
            return; // RSS text link — captured by `on_text`.
        };
        let rel = attribute(e, "rel").unwrap_or_else(|| "alternate".to_owned());
        let typ = attribute(e, "type").unwrap_or_default();
        if let Some(cur) = self.cur.as_mut() {
            if rel == "alternate" && (typ.is_empty() || typ.contains("html")) && cur.link.is_none()
            {
                cur.link = Some(href);
            }
        } else if (rel == "alternate" || rel.is_empty()) && self.home.is_none() {
            self.home = Some(href);
        }
    }

    fn on_end(&mut self, name: &str) {
        match name {
            "item" | "entry" => {
                if let Some(item) = self.cur.take() {
                    self.items.push(item);
                }
            }
            "author" => self.in_author = false,
            _ => {}
        }
        self.stack.pop();
    }

    fn on_text(&mut self, raw: &str) {
        let text = raw.trim();
        if text.is_empty() {
            return;
        }
        let Some(tag) = self.stack.last().cloned() else {
            return;
        };
        let tag = tag.as_str();

        if self.in_author && tag == "name" {
            if let Some(cur) = self.cur.as_mut() {
                if cur.author.is_none() {
                    cur.author = Some(text.to_owned());
                }
            }
            return;
        }

        if self.cur.is_some() {
            self.item_text(tag, text);
        } else {
            self.feed_text(tag, text);
        }
    }

    fn feed_text(&mut self, tag: &str, text: &str) {
        match tag {
            "title" => set_str(&mut self.title, text),
            "subtitle" | "description" => set_str(&mut self.description, text),
            "link" => set_str(&mut self.home, text),
            _ => {}
        }
    }

    fn item_text(&mut self, tag: &str, text: &str) {
        let Some(cur) = self.cur.as_mut() else {
            return;
        };
        match tag {
            "title" => set_str(&mut cur.title, text),
            "link" => set_str(&mut cur.link, text),
            "guid" | "id" => set_str(&mut cur.id, text),
            "description" | "summary" => set_str(&mut cur.summary, text),
            "content" | "encoded" => set_str(&mut cur.content, text),
            "pubdate" | "published" | "date" => {
                if let Some(ts) = parse_date(text) {
                    set_num(&mut cur.published_unix, ts);
                }
            }
            "updated" | "modified" => {
                if let Some(ts) = parse_date(text) {
                    set_num(&mut cur.updated_unix, ts);
                }
            }
            _ => {}
        }
    }

    fn finish(self) -> Feed {
        Feed {
            kind: self.kind.unwrap_or(FeedKind::Rss),
            title: self.title,
            home: self.home,
            description: self.description,
            items: self.items,
        }
    }
}

fn set_str(slot: &mut Option<String>, value: &str) {
    if slot.is_none() {
        *slot = Some(value.to_owned());
    }
}

fn set_num(slot: &mut Option<i64>, value: i64) {
    if slot.is_none() {
        *slot = Some(value);
    }
}

fn decode_text(e: &BytesText<'_>) -> String {
    match e.unescape() {
        Ok(cow) => cow.into_owned(),
        Err(_) => String::from_utf8_lossy(e).into_owned(),
    }
}

/// The local name of a (possibly namespaced) element/attribute, lowercased.
fn local_name_bytes(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    s.rsplit(':').next().unwrap_or(&s).to_ascii_lowercase()
}

/// Fetch an attribute by local name (namespace prefix ignored).
fn attribute(e: &BytesStart<'_>, want: &str) -> Option<String> {
    for attr in e.attributes() {
        let Ok(attr) = attr else { continue };
        if local_name_bytes(attr.key.as_ref()) == want {
            return attr.unescape_value().ok().map(|c| c.into_owned());
        }
    }
    None
}

#[derive(Deserialize)]
struct JsonFeedDoc {
    title: Option<String>,
    home_page_url: Option<String>,
    description: Option<String>,
    #[serde(default)]
    items: Vec<JsonFeedItem>,
}

#[derive(Deserialize)]
struct JsonFeedItem {
    #[serde(default)]
    id: Option<serde_json::Value>,
    title: Option<String>,
    url: Option<String>,
    external_url: Option<String>,
    summary: Option<String>,
    content_text: Option<String>,
    content_html: Option<String>,
    date_published: Option<String>,
    date_modified: Option<String>,
    author: Option<JsonFeedAuthor>,
}

#[derive(Deserialize)]
struct JsonFeedAuthor {
    name: Option<String>,
}

fn parse_json_feed(bytes: &[u8]) -> Result<Feed> {
    let doc: JsonFeedDoc =
        serde_json::from_slice(bytes).map_err(|e| ArgusError::Codec(format!("json feed: {e}")))?;
    let items = doc
        .items
        .into_iter()
        .map(|item| FeedItem {
            id: item.id.as_ref().and_then(json_id),
            title: item.title,
            link: item.url.or(item.external_url),
            published_unix: item.date_published.as_deref().and_then(parse_date),
            updated_unix: item.date_modified.as_deref().and_then(parse_date),
            summary: item.summary,
            content: item.content_text.or(item.content_html),
            author: item.author.and_then(|a| a.name),
        })
        .collect();
    Ok(Feed {
        kind: FeedKind::Json,
        title: doc.title,
        home: doc.home_page_url,
        description: doc.description,
        items,
    })
}

fn json_id(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Parse an RSS (`RFC-2822`) or Atom (`RFC-3339`) date into Unix seconds.
#[must_use]
pub fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    rfc3339(s).or_else(|| rfc2822(s))
}

fn rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    let offset = parse_offset(&s[19..])?;
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second - offset)
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn rfc2822(s: &str) -> Option<i64> {
    let rest = match s.find(',') {
        Some(i) => s[i + 1..].trim(),
        None => s.trim(),
    };
    let mut parts = rest.split_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month_name = parts.next()?;
    let month = MONTHS
        .iter()
        .position(|m| m.eq_ignore_ascii_case(month_name))? as u32
        + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let time = parts.next()?;
    let hour: i64 = time.get(0..2)?.parse().ok()?;
    let minute: i64 = time.get(3..5)?.parse().ok()?;
    let second: i64 = time.get(6..8).and_then(|x| x.parse().ok()).unwrap_or(0);
    let offset = parts.next().and_then(parse_offset).unwrap_or(0);
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second - offset)
}

/// Parse a timezone offset (`Z`, `+hh:mm`, `-hhmm`, `GMT`, …) into seconds.
fn parse_offset(rest: &str) -> Option<i64> {
    let rest = match rest.strip_prefix('.') {
        Some(frac) => {
            let keep = frac
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(frac.len());
            &frac[keep..]
        }
        None => rest,
    };
    let rest = rest.trim();
    if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        return Some(0);
    }
    let sign = match rest.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return Some(0), // named zones (GMT, UTC) are offset 0
    };
    let hours: i64 = rest.get(1..3)?.parse().ok()?;
    let minutes: i64 = if rest.as_bytes().get(3) == Some(&b':') {
        rest.get(4..6).and_then(|m| m.parse().ok()).unwrap_or(0)
    } else {
        rest.get(3..5).and_then(|m| m.parse().ok()).unwrap_or(0)
    };
    Some(sign * (hours * 3_600 + minutes * 60))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`). Kept dependency-free so the crawler stays light.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// How aggressively to poll a site's feed. One policy applies to all
/// subscriptions unless an operator overrides it per site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FollowPolicy {
    /// Minimum seconds between two polls of the same feed.
    pub min_interval_secs: u64,
    /// Cap on items ingested per poll (protects against feed floods).
    pub max_items_per_poll: usize,
    /// Whether to fetch each item's linked page (true) or only index the item
    /// summary the feed provides (false).
    pub fetch_item_pages: bool,
}

impl Default for FollowPolicy {
    fn default() -> Self {
        Self {
            min_interval_secs: 900,
            max_items_per_poll: 25,
            fetch_item_pages: true,
        }
    }
}

/// Per-site poll state for one feed, persisted so polls stay conditional and
/// incremental.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedSubscription {
    /// The site origin this feed belongs to.
    pub site: String,
    /// Absolute feed URL.
    pub feed_url: String,
    /// Flavor the site advertised (a hint; the body is authoritative).
    pub kind: FeedKindHint,
    /// Last seen `ETag`, echoed back via `If-None-Match`.
    pub etag: Option<String>,
    /// Last seen `Last-Modified`, echoed back via `If-Modified-Since`.
    pub last_modified: Option<String>,
    /// When this feed was last polled (Unix seconds).
    pub last_polled_unix: Option<i64>,
    /// Id of the newest item already ingested.
    pub last_item_id: Option<String>,
}

impl FeedSubscription {
    /// Create a fresh subscription.
    #[must_use]
    pub fn new(site: impl Into<String>, feed_url: impl Into<String>, kind: FeedKindHint) -> Self {
        Self {
            site: site.into(),
            feed_url: feed_url.into(),
            kind,
            etag: None,
            last_modified: None,
            last_polled_unix: None,
            last_item_id: None,
        }
    }

    /// Whether this feed is due for a poll given the current time and policy.
    #[must_use]
    pub fn is_due(&self, now_unix: i64, policy: &FollowPolicy) -> bool {
        match self.last_polled_unix {
            None => true,
            Some(last) => now_unix.saturating_sub(last) >= policy.min_interval_secs as i64,
        }
    }

    /// Conditional-request headers `(name, value)` for an incremental poll.
    #[must_use]
    pub fn conditional_headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = Vec::new();
        if let Some(etag) = &self.etag {
            headers.push(("if-none-match", etag.clone()));
        }
        if let Some(lm) = &self.last_modified {
            headers.push(("if-modified-since", lm.clone()));
        }
        headers
    }

    /// Record a completed poll, refreshing validators when the server sent new
    /// ones (a `None` keeps the previous validator).
    pub fn mark_polled(
        &mut self,
        now_unix: i64,
        etag: Option<String>,
        last_modified: Option<String>,
    ) {
        self.last_polled_unix = Some(now_unix);
        if etag.is_some() {
            self.etag = etag;
        }
        if last_modified.is_some() {
            self.last_modified = last_modified;
        }
    }
}

/// Holds the per-site subscription set and decides what is due.
#[derive(Clone, Debug, Default)]
pub struct FeedScheduler {
    subscriptions: Vec<FeedSubscription>,
    policy: FollowPolicy,
}

impl FeedScheduler {
    /// Create a scheduler with the given policy.
    #[must_use]
    pub fn new(policy: FollowPolicy) -> Self {
        Self {
            subscriptions: Vec::new(),
            policy,
        }
    }

    /// The active policy.
    #[must_use]
    pub fn policy(&self) -> &FollowPolicy {
        &self.policy
    }

    /// Register a subscription, or refresh an existing one's metadata while
    /// preserving its poll history. Returns `true` when newly added.
    pub fn subscribe(&mut self, sub: FeedSubscription) -> bool {
        if let Some(existing) = self
            .subscriptions
            .iter_mut()
            .find(|s| s.feed_url == sub.feed_url)
        {
            existing.site = sub.site;
            existing.kind = sub.kind;
            false
        } else {
            self.subscriptions.push(sub);
            true
        }
    }

    /// All subscriptions.
    #[must_use]
    pub fn subscriptions(&self) -> &[FeedSubscription] {
        &self.subscriptions
    }

    /// The subscriptions due for a poll at `now_unix`.
    #[must_use]
    pub fn due(&self, now_unix: i64) -> Vec<FeedSubscription> {
        self.subscriptions
            .iter()
            .filter(|s| s.is_due(now_unix, &self.policy))
            .cloned()
            .collect()
    }

    /// Mutable access to a subscription by feed URL (to record a poll outcome).
    pub fn get_mut(&mut self, feed_url: &str) -> Option<&mut FeedSubscription> {
        self.subscriptions
            .iter_mut()
            .find(|s| s.feed_url == feed_url)
    }

    /// Number of subscriptions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.subscriptions.len()
    }

    /// Whether there are no subscriptions.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.subscriptions.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RSS: &str = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
  <channel>
    <title>Argus Blog</title>
    <link>https://blog.argus.example</link>
    <description>Postings from the network</description>
    <item>
      <title>Verifiable search &amp; more</title>
      <link>https://blog.argus.example/post-1</link>
      <guid>https://blog.argus.example/post-1</guid>
      <pubDate>Tue, 02 Jan 2024 15:04:05 +0000</pubDate>
      <description>How proofs keep hosters honest.</description>
      <content:encoded><![CDATA[<p>Full body</p>]]></content:encoded>
    </item>
  </channel>
</rss>"#;

    const ATOM: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Argus Atom</title>
  <subtitle>Atom feed</subtitle>
  <link rel="alternate" type="text/html" href="https://atom.argus.example"/>
  <entry>
    <title>Sharded indexes</title>
    <link rel="alternate" type="text/html" href="https://atom.argus.example/entry-1"/>
    <id>urn:uuid:1</id>
    <updated>2024-03-04T05:06:07Z</updated>
    <published>2024-03-04T05:06:07+02:00</published>
    <summary>Terms map to shards.</summary>
    <author><name>Ada</name></author>
  </entry>
</feed>"#;

    #[test]
    fn parses_rss() {
        let feed = parse_feed(RSS.as_bytes()).unwrap();
        assert_eq!(feed.kind, FeedKind::Rss);
        assert_eq!(feed.title.as_deref(), Some("Argus Blog"));
        assert_eq!(feed.home.as_deref(), Some("https://blog.argus.example"));
        assert_eq!(feed.items.len(), 1);
        let item = &feed.items[0];
        assert_eq!(item.title.as_deref(), Some("Verifiable search & more"));
        assert_eq!(
            item.link.as_deref(),
            Some("https://blog.argus.example/post-1")
        );
        assert_eq!(
            item.id.as_deref(),
            Some("https://blog.argus.example/post-1")
        );
        assert_eq!(item.published_unix, Some(1_704_207_845));
        assert_eq!(item.content.as_deref(), Some("<p>Full body</p>"));
    }

    #[test]
    fn parses_atom() {
        let feed = parse_feed(ATOM.as_bytes()).unwrap();
        assert_eq!(feed.kind, FeedKind::Atom);
        assert_eq!(feed.title.as_deref(), Some("Argus Atom"));
        assert_eq!(feed.home.as_deref(), Some("https://atom.argus.example"));
        let item = &feed.items[0];
        assert_eq!(
            item.link.as_deref(),
            Some("https://atom.argus.example/entry-1")
        );
        assert_eq!(item.id.as_deref(), Some("urn:uuid:1"));
        assert_eq!(item.author.as_deref(), Some("Ada"));
        assert_eq!(item.summary.as_deref(), Some("Terms map to shards."));
        // published carries +02:00, so it is two hours earlier in UTC than updated.
        assert_eq!(item.published_unix, Some(1_709_521_567));
        assert_eq!(item.updated_unix, Some(1_709_528_767));
    }

    #[test]
    fn parses_json_feed() {
        let body = r#"{
          "version": "https://jsonfeed.org/version/1.1",
          "title": "JSON Feed",
          "home_page_url": "https://json.example",
          "items": [
            {"id": 7, "title": "Hello", "url": "https://json.example/7",
             "date_published": "2024-01-01T00:00:00Z", "content_text": "hi there"}
          ]
        }"#;
        let feed = parse_feed(body.as_bytes()).unwrap();
        assert_eq!(feed.kind, FeedKind::Json);
        assert_eq!(feed.items[0].id.as_deref(), Some("7"));
        assert_eq!(feed.items[0].published_unix, Some(1_704_067_200));
        assert_eq!(feed.items[0].content.as_deref(), Some("hi there"));
    }

    #[test]
    fn dates_normalize_across_formats() {
        assert_eq!(parse_date("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_date("1970-01-01T00:00:00.500Z"), Some(0));
        assert_eq!(parse_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse_date("garbage"), None);
    }

    #[test]
    fn scheduler_respects_policy_and_history() {
        use crate::meta::FeedKindHint;
        let mut sched = FeedScheduler::new(FollowPolicy::default());
        assert!(sched.subscribe(FeedSubscription::new(
            "https://a.example",
            "https://a.example/feed.xml",
            FeedKindHint::Rss,
        )));
        assert!(!sched.subscribe(FeedSubscription::new(
            "https://a.example",
            "https://a.example/feed.xml",
            FeedKindHint::Atom,
        )));
        assert_eq!(sched.len(), 1);
        assert_eq!(sched.due(1_000_000).len(), 1);

        sched
            .get_mut("https://a.example/feed.xml")
            .unwrap()
            .mark_polled(1_000_000, Some("W/\"abc\"".into()), None);
        assert!(sched.due(1_000_100).is_empty());
        assert_eq!(sched.due(1_000_000 + 900).len(), 1);

        let sub = &sched.subscriptions()[0];
        assert_eq!(sub.etag.as_deref(), Some("W/\"abc\""));
        assert_eq!(
            sub.conditional_headers(),
            vec![("if-none-match", "W/\"abc\"".to_owned())]
        );
    }

    #[test]
    fn tolerates_empty_and_minimal_input() {
        let blank = parse_feed(b"   ").unwrap();
        assert!(blank.items.is_empty());
        assert_eq!(blank.kind, FeedKind::Rss);

        let minimal = parse_feed(b"<rss version=\"2.0\"><channel></channel></rss>").unwrap();
        assert!(minimal.items.is_empty());
    }
}

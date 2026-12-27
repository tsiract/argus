//! Page metadata extraction, following the signals an indexer actually cares about.
//!
//! This mirrors the *documented* signals Google uses to characterize a page:
//! `<title>`, `<meta name="description">`, `<meta name="robots">` (and
//! `googlebot`), `<link rel="canonical">`, `<link rel="alternate" hreflang>`,
//! `<meta name="viewport">`, the declared charset, `<html lang>`, Open Graph
//! (`og:*`), Twitter cards (`twitter:*`), JSON-LD structured data,
//! `<link rel="alternate" type="application/rss+xml">` feed discovery, and the
//! outbound `<a href>` links that anchor the content-addressed link graph.
//!
//! Why parse at all? Because the index is built from these signals, and the
//! ranking/display layer needs a stable, deterministic view of them. The parser
//! is intentionally a **focused, tolerant tag scanner** rather than a full HTML5
//! tree builder: we only need `<head>`-ish tags and their attributes, and we
//! must never panic on malformed markup (the web is malformed). It is
//! deliberately dependency-free and thoroughly tested.

use std::fmt;

/// Feed flavor advertised by a `<link rel="alternate">` in the page head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedKindHint {
    /// RSS 2.0 (`application/rss+xml`).
    Rss,
    /// Atom (`application/atom+xml`).
    Atom,
    /// JSON Feed (`application/feed+json`).
    Json,
}

impl FeedKindHint {
    /// Lower-case label.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rss => "rss",
            Self::Atom => "atom",
            Self::Json => "json",
        }
    }
}

/// A discovered syndication feed link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedLink {
    /// Absolute or relative URL of the feed.
    pub href: String,
    /// Optional human title from the `<link title>` attribute.
    pub title: Option<String>,
    /// Advertised feed flavor.
    pub kind: FeedKindHint,
}

/// Parsed `robots` directives (`none` expands to `noindex,nofollow`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Robots {
    /// Page should not be indexed.
    pub noindex: bool,
    /// Links on the page should not be followed.
    pub nofollow: bool,
    /// Do not offer an archived copy.
    pub noarchive: bool,
    /// Do not show a snippet.
    pub nosnippet: bool,
}

impl Robots {
    fn from_directives(directives: &[String]) -> Self {
        let mut r = Self::default();
        for d in directives {
            for part in d.split(',') {
                match part.trim().to_ascii_lowercase().as_str() {
                    "noindex" => r.noindex = true,
                    "nofollow" => r.nofollow = true,
                    "noarchive" => r.noarchive = true,
                    "nosnippet" => r.nosnippet = true,
                    "none" => {
                        r.noindex = true;
                        r.nofollow = true;
                    }
                    _ => {}
                }
            }
        }
        r
    }
}

/// Open Graph (`og:*`) properties.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenGraph {
    /// `og:title`.
    pub title: Option<String>,
    /// `og:description`.
    pub description: Option<String>,
    /// `og:image`.
    pub image: Option<String>,
    /// `og:url`.
    pub url: Option<String>,
    /// `og:type`.
    pub og_type: Option<String>,
    /// `og:site_name`.
    pub site_name: Option<String>,
}

/// Twitter card (`twitter:*`) properties.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TwitterCard {
    /// `twitter:card`.
    pub card: Option<String>,
    /// `twitter:title`.
    pub title: Option<String>,
    /// `twitter:description`.
    pub description: Option<String>,
    /// `twitter:image`.
    pub image: Option<String>,
}

/// The full metadata profile of a fetched page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageMeta {
    /// `<title>` text.
    pub title: Option<String>,
    /// `<meta name="description">`.
    pub description: Option<String>,
    /// `<meta name="keywords">`, split on commas.
    pub keywords: Vec<String>,
    /// `<link rel="canonical">`.
    pub canonical: Option<String>,
    /// Parsed `robots` directives.
    pub robots: Robots,
    /// `<html lang>`.
    pub lang: Option<String>,
    /// Declared charset (from `<meta charset>` or `http-equiv` content-type).
    pub charset: Option<String>,
    /// `<meta name="viewport">`.
    pub viewport: Option<String>,
    /// Open Graph properties.
    pub og: OpenGraph,
    /// Twitter card properties.
    pub twitter: TwitterCard,
    /// `<link rel="alternate" hreflang>` pairs as `(lang, href)`.
    pub hreflang: Vec<(String, String)>,
    /// Discovered feeds.
    pub feeds: Vec<FeedLink>,
    /// Raw JSON-LD (`<script type="application/ld+json">`) blocks.
    pub json_ld: Vec<String>,
    /// Outbound `<a href>` targets, in document order (absolute or relative).
    /// These anchor the content-addressed link graph used by ranking.
    pub links: Vec<String>,
}

impl PageMeta {
    /// Parse metadata out of an HTML document.
    #[must_use]
    pub fn parse(html: &str) -> Self {
        let tags = scan_tags(html);
        let mut meta = Self::default();
        let mut robots_directives: Vec<String> = Vec::new();

        for tag in &tags {
            match tag.name.as_str() {
                "html" => {
                    if let Some(lang) = get(&tag.attrs, "lang") {
                        if !lang.is_empty() {
                            meta.lang = Some(lang.to_owned());
                        }
                    }
                }
                "title" => {
                    if let Some(text) = inner_text(html, tag.end, "title") {
                        let t = collapse_ws(&decode_entities(&text));
                        if !t.is_empty() {
                            meta.title = Some(t);
                        }
                    }
                }
                "meta" => {
                    apply_meta(tag, &mut meta, &mut robots_directives);
                }
                "link" => {
                    apply_link(tag, &mut meta);
                }
                "a" => {
                    if let Some(href) = get(&tag.attrs, "href") {
                        let href = href.trim();
                        if !href.is_empty() {
                            meta.links.push(href.to_owned());
                        }
                    }
                }
                "script" => {
                    let is_ld = get(&tag.attrs, "type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("application/ld+json"));
                    if is_ld {
                        if let Some(text) = inner_text(html, tag.end, "script") {
                            let t = text.trim();
                            if !t.is_empty() {
                                meta.json_ld.push(t.to_owned());
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        meta.robots = Robots::from_directives(&robots_directives);
        meta
    }

    /// Whether the page may be indexed (no `noindex`).
    #[must_use]
    pub fn indexable(&self) -> bool {
        !self.robots.noindex
    }

    /// Whether the crawler should follow links from this page.
    #[must_use]
    pub fn followable(&self) -> bool {
        !self.robots.nofollow
    }

    /// Best available title: Open Graph, then Twitter, then `<title>`.
    #[must_use]
    pub fn effective_title(&self) -> Option<&str> {
        self.og
            .title
            .as_deref()
            .or(self.twitter.title.as_deref())
            .or(self.title.as_deref())
    }

    /// Best available description: `<meta description>`, then Open Graph, then Twitter.
    #[must_use]
    pub fn effective_description(&self) -> Option<&str> {
        self.description
            .as_deref()
            .or(self.og.description.as_deref())
            .or(self.twitter.description.as_deref())
    }

    /// The preferred feed link (first RSS/Atom/JSON found).
    #[must_use]
    pub fn primary_feed(&self) -> Option<&FeedLink> {
        self.feeds.first()
    }

    /// A single string suitable for indexing the page's descriptive fields.
    #[must_use]
    pub fn indexable_text(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if let Some(t) = self.effective_title() {
            parts.push(t);
        }
        if let Some(d) = self.effective_description() {
            parts.push(d);
        }
        let kw = self.keywords.join(" ");
        if !kw.is_empty() {
            parts.push(&kw);
        }
        parts.join(" ")
    }
}

/// A raw `<tag attr="value">` with its byte span.
#[derive(Debug)]
struct RawTag {
    name: String,
    attrs: Vec<(String, String)>,
    /// Byte index just past this tag's closing `>`.
    end: usize,
}

fn apply_meta(tag: &RawTag, meta: &mut PageMeta, robots: &mut Vec<String>) {
    if let Some(cs) = get(&tag.attrs, "charset") {
        if !cs.is_empty() {
            meta.charset = Some(cs.to_owned());
        }
    }
    if let Some(he) = get(&tag.attrs, "http-equiv") {
        if he.eq_ignore_ascii_case("content-type") {
            if let Some(ct) = get(&tag.attrs, "content") {
                if let Some(cs) = charset_from_content_type(ct) {
                    meta.charset = Some(cs);
                }
            }
        }
    }

    let key = get(&tag.attrs, "name")
        .or_else(|| get(&tag.attrs, "property"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let content = get(&tag.attrs, "content").unwrap_or_default();

    match key.as_str() {
        "description" => set_if_nonempty(&mut meta.description, content),
        "keywords" => {
            meta.keywords = content
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
        }
        "viewport" => {
            if !content.is_empty() {
                meta.viewport = Some(content.to_owned());
            }
        }
        "robots" | "googlebot" => robots.push(content.to_owned()),
        k if k.starts_with("og:") => apply_og(&mut meta.og, k, content),
        k if k.starts_with("twitter:") => apply_twitter(&mut meta.twitter, k, content),
        _ => {}
    }
}

fn apply_og(og: &mut OpenGraph, key: &str, content: &str) {
    match key {
        "og:title" => og.title = Some(content.to_owned()),
        "og:description" => og.description = Some(content.to_owned()),
        "og:image" => og.image = Some(content.to_owned()),
        "og:url" => og.url = Some(content.to_owned()),
        "og:type" => og.og_type = Some(content.to_owned()),
        "og:site_name" => og.site_name = Some(content.to_owned()),
        _ => {}
    }
}

fn apply_twitter(card: &mut TwitterCard, key: &str, content: &str) {
    match key {
        "twitter:card" => card.card = Some(content.to_owned()),
        "twitter:title" => card.title = Some(content.to_owned()),
        "twitter:description" => card.description = Some(content.to_owned()),
        "twitter:image" => card.image = Some(content.to_owned()),
        _ => {}
    }
}

fn apply_link(tag: &RawTag, meta: &mut PageMeta) {
    let rel = get(&tag.attrs, "rel")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let rels: Vec<&str> = rel.split_whitespace().collect();
    let href = get(&tag.attrs, "href").unwrap_or_default();
    if href.is_empty() {
        return;
    }
    let type_ = get(&tag.attrs, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();

    if rels.contains(&"canonical") {
        meta.canonical = Some(href.to_owned());
    }
    if rels.contains(&"alternate") {
        if let Some(hl) = get(&tag.attrs, "hreflang") {
            if !hl.is_empty() {
                meta.hreflang.push((hl.to_owned(), href.to_owned()));
            }
        }
        let kind = if type_.contains("rss") {
            Some(FeedKindHint::Rss)
        } else if type_.contains("atom") {
            Some(FeedKindHint::Atom)
        } else if type_.contains("feed+json") {
            Some(FeedKindHint::Json)
        } else {
            None
        };
        if let Some(kind) = kind {
            meta.feeds.push(FeedLink {
                href: href.to_owned(),
                title: get(&tag.attrs, "title").map(str::to_owned),
                kind,
            });
        }
    }
}

/// Extract the charset from a `content-type` header value (`text/html; charset=utf-8`).
fn charset_from_content_type(value: &str) -> Option<String> {
    value.split(';').find_map(|part| {
        let part = part.trim();
        part.to_ascii_lowercase()
            .strip_prefix("charset=")
            .map(|_| part["charset=".len()..].trim().to_owned())
            .filter(|s| !s.is_empty())
    })
}

fn set_if_nonempty(slot: &mut Option<String>, value: &str) {
    if !value.is_empty() {
        *slot = Some(value.to_owned());
    }
}

fn get<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Scan all opening/self-closing tags, skipping comments, doctype and PIs.
fn scan_tags(html: &str) -> Vec<RawTag> {
    let bytes = html.as_bytes();
    let mut tags = Vec::new();
    let mut i = 0usize;

    while let Some(rel) = html[i..].find('<') {
        let lt = i + rel;
        let rest = &html[lt..];

        if rest.starts_with("<!--") {
            match rest.find("-->") {
                Some(rel_end) => {
                    i = lt + rel_end + 3;
                    continue;
                }
                None => break,
            }
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            match rest.find('>') {
                Some(rel_end) => {
                    i = lt + rel_end + 1;
                    continue;
                }
                None => break,
            }
        }

        let closing = rest.starts_with("</");
        let name_start = lt + if closing { 2 } else { 1 };
        let mut j = name_start;
        while j < bytes.len() && !is_name_end(bytes[j]) {
            j += 1;
        }
        let name = html[name_start..j].to_ascii_lowercase();

        let mut attrs: Vec<(String, String)> = Vec::new();
        loop {
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= bytes.len() || bytes[j] == b'>' {
                j += usize::from(j < bytes.len());
                break;
            }
            if bytes[j] == b'/' {
                j += 1;
                continue;
            }
            let an_start = j;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && bytes[j] != b'='
                && bytes[j] != b'>'
                && bytes[j] != b'/'
            {
                j += 1;
            }
            let an = html[an_start..j].to_ascii_lowercase();

            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut av = String::new();
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    j += 1;
                    let v_start = j;
                    while j < bytes.len() && bytes[j] != quote {
                        j += 1;
                    }
                    av = html[v_start..j].to_owned();
                    j += usize::from(j < bytes.len());
                } else {
                    let v_start = j;
                    while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                        j += 1;
                    }
                    av = html[v_start..j].to_owned();
                }
            }
            if !an.is_empty() {
                attrs.push((an, decode_entities(&av)));
            }
        }

        if !closing && !name.is_empty() {
            tags.push(RawTag {
                name,
                attrs,
                end: j.min(bytes.len()),
            });
        }
        i = j;
        if i >= bytes.len() {
            break;
        }
    }

    tags
}

fn is_name_end(b: u8) -> bool {
    b.is_ascii_whitespace() || b == b'>' || b == b'/'
}

/// Text between `from` and the first case-insensitive `</tag`.
fn inner_text(html: &str, from: usize, tag: &str) -> Option<String> {
    let hay = html.get(from..)?;
    let needle = format!("</{tag}");
    let lower = hay.to_ascii_lowercase();
    let pos = lower.find(&needle)?;
    Some(hay[..pos].to_owned())
}

pub(crate) fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decode the small set of HTML entities that matter for metadata.
pub(crate) fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < s.len() {
        let ch = s[i..].chars().next().expect("char boundary");
        if ch == '&' {
            if let Some(semi) = s[i..].find(';') {
                if let Some(decoded) = decode_entity(&s[i + 1..i + semi]) {
                    out.push(decoded);
                    i += semi + 1;
                    continue;
                }
            }
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" | "39" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                None
            }
        }
    }
}

impl fmt::Display for PageMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.effective_title().unwrap_or("(untitled)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
<!doctype html>
<html lang="en-US">
<head>
  <meta charset="utf-8">
  <title>Argus — P2P Search</title>
  <meta name="description" content="A verifiable search network &amp; more.">
  <meta name="keywords" content="search, p2p, crypto">
  <meta name="robots" content="noindex, nofollow">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="canonical" href="https://argus.example/page">
  <link rel="alternate" hreflang="fr" href="https://argus.example/fr">
  <link rel="alternate" type="application/rss+xml" title="Blog" href="/feed.xml">
  <meta property="og:title" content="OG Title">
  <meta property="og:description" content="OG desc">
  <meta property="og:image" content="https://argus.example/x.png">
  <meta name="twitter:card" content="summary_large_image">
  <script type="application/ld+json">{ "@type": "Article" }</script>
</head>
<body><h1>Hi</h1></body>
</html>
"#;

    #[test]
    fn parses_core_signals() {
        let m = PageMeta::parse(SAMPLE);
        assert_eq!(m.title.as_deref(), Some("Argus — P2P Search"));
        assert_eq!(
            m.description.as_deref(),
            Some("A verifiable search network & more.")
        );
        assert_eq!(m.keywords, vec!["search", "p2p", "crypto"]);
        assert_eq!(m.lang.as_deref(), Some("en-US"));
        assert_eq!(m.charset.as_deref(), Some("utf-8"));
        assert_eq!(m.canonical.as_deref(), Some("https://argus.example/page"));
        assert_eq!(
            m.viewport.as_deref(),
            Some("width=device-width, initial-scale=1")
        );
        assert!(m.robots.noindex);
        assert!(m.robots.nofollow);
        assert!(!m.indexable());
        assert!(!m.followable());
    }

    #[test]
    fn parses_social_and_feeds() {
        let m = PageMeta::parse(SAMPLE);
        assert_eq!(m.og.title.as_deref(), Some("OG Title"));
        assert_eq!(m.twitter.card.as_deref(), Some("summary_large_image"));
        assert_eq!(m.effective_title(), Some("OG Title"));
        assert_eq!(
            m.effective_description(),
            Some("A verifiable search network & more.")
        );
        assert_eq!(
            m.hreflang,
            vec![("fr".to_owned(), "https://argus.example/fr".to_owned())]
        );
        assert_eq!(m.feeds.len(), 1);
        let feed = m.primary_feed().unwrap();
        assert_eq!(feed.kind, FeedKindHint::Rss);
        assert_eq!(feed.href, "/feed.xml");
        assert_eq!(feed.title.as_deref(), Some("Blog"));
        assert_eq!(m.json_ld.len(), 1);
    }

    #[test]
    fn tolerates_malformed_and_missing() {
        let m = PageMeta::parse("<title>Only title<img src=x></title><p>body");
        assert_eq!(m.title.as_deref(), Some("Only title<img src=x>"));
        assert!(m.indexable());
        assert!(m.followable());

        let empty = PageMeta::parse("no tags at all");
        assert!(empty.title.is_none());
        assert_eq!(empty.effective_title(), None);
        assert!(empty.feeds.is_empty());
    }

    #[test]
    fn robots_none_expands() {
        let r = Robots::from_directives(&["none".to_owned()]);
        assert!(r.noindex && r.nofollow);
    }

    #[test]
    fn indexable_text_combines_fields() {
        let m = PageMeta::parse(SAMPLE);
        let text = m.indexable_text();
        assert!(text.contains("OG Title"));
        assert!(text.contains("search p2p crypto"));
    }

    #[test]
    fn extracts_outbound_links() {
        let html = "<html><body><a href=\"https://a.example/x\">one</a>\
                    <a href='/local'>two</a><a>three</a><a href=\"\">four</a>\
                    <a href=\"/y?x=1&amp;z=2\">five</a></body></html>";
        let m = PageMeta::parse(html);
        assert_eq!(
            m.links,
            vec![
                "https://a.example/x".to_owned(),
                "/local".to_owned(),
                "/y?x=1&z=2".to_owned(),
            ]
        );
    }
}

//! Site optimization: the measurable *engineering quality* of a page.
//!
//! Relevance (BM25) answers "does this page match the query?". Ranking that only
//! uses relevance is trivially gamed and often surfaces thin, broken, or spammy
//! pages that merely repeat the query. Real engines add a second axis: how
//! well-built the page is. Argus makes that axis **explicit, deterministic, and
//! inspectable** rather than a black box.
//!
//! Every input here is a Google-signature signal that any client can re-derive
//! from the page bytes — title, description, canonical, viewport, structured
//! data, Open Graph, feeds, HTTPS, content depth, and so on. Nothing is
//! proprietary, and nothing requires trust: give two clients the same page and
//! they compute the same score. This is the same reason BM25 is a pure function
//! of the proven postings.
//!
//! The score has two halves:
//!
//! - a **weighted mean of hygiene components**, each in `[0, 1]` — presence and
//!   quality of the signals a well-engineered page exposes; and
//! - a **multiplicative demotion** for spam-shaped signals (keyword stuffing),
//!   which pushes a page down without letting any single signal dominate.
//!
//! [`score`] returns the total plus its full [`QualityScore::components`] so the
//! ranking is auditable — the UI can show exactly why a result moved up or down.

use std::collections::BTreeMap;

/// Verifiable, on-page optimization features.
///
/// A neutral feature bag: it carries no markup and no crawler types, so callers
/// (the crawler-backed engine, a network hoster, an agent) can each fill it in
/// from whatever they parsed.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SiteSignals {
    /// Byte length of the title (0 when absent).
    pub title_len: usize,
    /// Byte length of the meta description (0 when absent).
    pub description_len: usize,
    /// A `<link rel="canonical">` is present.
    pub canonical: bool,
    /// The canonical points at this same URL/host (as opposed to cross-domain).
    pub self_canonical: bool,
    /// A responsive `<meta name="viewport">` is present.
    pub viewport: bool,
    /// `<html lang>` is declared.
    pub lang: bool,
    /// A charset is declared.
    pub charset: bool,
    /// JSON-LD structured data is present.
    pub structured_data: bool,
    /// Open Graph (`og:*`) tags are present.
    pub open_graph: bool,
    /// Twitter card tags are present.
    pub twitter_card: bool,
    /// `<link rel="alternate" hreflang>` alternates are present.
    pub hreflang: bool,
    /// The page advertises a syndication feed.
    pub feed: bool,
    /// Served over HTTPS.
    pub https: bool,
    /// Number of headings (`<h1>`/`<h2>`) found.
    pub headings: u32,
    /// Indexed token count of the page body.
    pub content_tokens: u32,
    /// Number of outbound links.
    pub outbound_links: u32,
    /// Frequency of the most common term divided by total tokens (`0..1`).
    pub dominant_term_ratio: f32,
}

/// Tuning knobs for [`score`]. Weights are relative, not absolute: the hygiene
/// half is normalized by their sum, so only ratios matter.
#[derive(Clone, Copy, Debug)]
pub struct OptimizationConfig {
    /// Weight of the title signal.
    pub title_weight: f32,
    /// Weight of the description signal.
    pub description_weight: f32,
    /// Weight of the canonical signal.
    pub canonical_weight: f32,
    /// Weight of the responsive-viewport signal.
    pub viewport_weight: f32,
    /// Weight of the `lang` signal.
    pub lang_weight: f32,
    /// Weight of the charset signal.
    pub charset_weight: f32,
    /// Weight of the structured-data signal.
    pub structured_weight: f32,
    /// Weight of the Open Graph signal.
    pub og_weight: f32,
    /// Weight of the Twitter card signal.
    pub twitter_weight: f32,
    /// Weight of the hreflang signal.
    pub hreflang_weight: f32,
    /// Weight of the feed signal.
    pub feed_weight: f32,
    /// Weight of the HTTPS signal.
    pub https_weight: f32,
    /// Weight of the headings signal.
    pub heading_weight: f32,
    /// Weight of the content-depth signal.
    pub depth_weight: f32,
    /// Weight of the outbound-link signal.
    pub link_weight: f32,
    /// Title length treated as ideal at or above this.
    pub title_min: f32,
    /// Title length above which the title signal tapers off.
    pub title_max: f32,
    /// Description length treated as ideal at or above this.
    pub description_min: f32,
    /// Description length above which the description signal tapers off.
    pub description_max: f32,
    /// Token count at which content depth reaches full credit.
    pub depth_target: f32,
    /// Outbound-link count at which the link signal reaches full credit.
    pub link_target: f32,
    /// Dominant-term ratio below which no stuffing demotion applies.
    pub stuffing_threshold: f32,
    /// Width of the ratio band over which stuffing demotion ramps to full.
    pub stuffing_span: f32,
    /// Maximum demotion factor for keyword stuffing.
    pub stuffing_weight: f32,
}

impl Default for OptimizationConfig {
    fn default() -> Self {
        Self {
            title_weight: 1.0,
            description_weight: 1.0,
            canonical_weight: 0.6,
            viewport_weight: 0.8,
            lang_weight: 0.4,
            charset_weight: 0.3,
            structured_weight: 0.9,
            og_weight: 0.7,
            twitter_weight: 0.6,
            hreflang_weight: 0.4,
            feed_weight: 0.5,
            https_weight: 1.0,
            heading_weight: 0.6,
            depth_weight: 1.0,
            link_weight: 0.4,
            title_min: 10.0,
            title_max: 70.0,
            description_min: 50.0,
            description_max: 165.0,
            depth_target: 300.0,
            link_target: 3.0,
            stuffing_threshold: 0.06,
            stuffing_span: 0.14,
            stuffing_weight: 0.6,
        }
    }
}

/// One named contribution to a quality score.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Component {
    /// Signal name (stable, for display).
    pub name: &'static str,
    /// Relative weight within the hygiene half.
    pub weight: f32,
    /// Sub-score in `[0, 1]`.
    pub value: f32,
}

impl Component {
    /// Construct a component contribution.
    #[must_use]
    pub const fn new(name: &'static str, weight: f32, value: f32) -> Self {
        Self {
            name,
            weight,
            value,
        }
    }
}

/// A page's optimization score and the reasoning behind it.
#[derive(Clone, Debug)]
pub struct QualityScore {
    /// Final score in `[0, 1]` (`hygiene * (1 - demotion)`).
    pub total: f32,
    /// Weighted mean of the hygiene components, before demotion.
    pub hygiene: f32,
    /// Total demotion applied (`0..0.9`).
    pub demotion: f32,
    /// Positive hygiene components.
    pub components: Vec<Component>,
    /// Demotion components (spam signals).
    pub penalties: Vec<Component>,
}

/// Score a page's on-page optimization.
#[must_use]
pub fn score(signals: &SiteSignals, config: &OptimizationConfig) -> QualityScore {
    let s = signals;
    let c = config;

    let components = vec![
        Component::new(
            "title",
            c.title_weight,
            band(s.title_len as f32, c.title_min, c.title_max),
        ),
        Component::new(
            "description",
            c.description_weight,
            band(
                s.description_len as f32,
                c.description_min,
                c.description_max,
            ),
        ),
        Component::new(
            "canonical",
            c.canonical_weight,
            if s.canonical {
                if s.self_canonical { 1.0 } else { 0.6 }
            } else {
                0.0
            },
        ),
        Component::new("viewport", c.viewport_weight, bool01(s.viewport)),
        Component::new("lang", c.lang_weight, bool01(s.lang)),
        Component::new("charset", c.charset_weight, bool01(s.charset)),
        Component::new(
            "structured_data",
            c.structured_weight,
            bool01(s.structured_data),
        ),
        Component::new("open_graph", c.og_weight, bool01(s.open_graph)),
        Component::new("twitter_card", c.twitter_weight, bool01(s.twitter_card)),
        Component::new("hreflang", c.hreflang_weight, bool01(s.hreflang)),
        Component::new("feed", c.feed_weight, bool01(s.feed)),
        Component::new("https", c.https_weight, bool01(s.https)),
        Component::new("headings", c.heading_weight, ramp(s.headings as f32, 1.0)),
        Component::new(
            "content_depth",
            c.depth_weight,
            ramp(s.content_tokens as f32, c.depth_target),
        ),
        Component::new(
            "outbound_links",
            c.link_weight,
            ramp(s.outbound_links as f32, c.link_target),
        ),
    ];

    let weight_sum: f32 = components.iter().map(|component| component.weight).sum();
    let hygiene = if weight_sum > 0.0 {
        components
            .iter()
            .map(|component| component.weight * component.value)
            .sum::<f32>()
            / weight_sum
    } else {
        0.0
    };

    let stuffing = clamp(
        (s.dominant_term_ratio - c.stuffing_threshold) / c.stuffing_span.max(f32::EPSILON),
        0.0,
        1.0,
    ) * c.stuffing_weight;
    let penalties = vec![Component::new(
        "keyword_stuffing",
        c.stuffing_weight,
        stuffing,
    )];
    let demotion = penalties
        .iter()
        .map(|penalty| penalty.value)
        .sum::<f32>()
        .clamp(0.0, 0.9);

    QualityScore {
        total: (hygiene * (1.0 - demotion)).clamp(0.0, 1.0),
        hygiene,
        demotion,
        components,
        penalties,
    }
}

/// How much a single page's score leans on its own quality versus the whole
/// site's: `0.65` page, `0.35` site. Rewards sites that are consistently
/// well-built instead of one lucky landing page.
pub const PAGE_WEIGHT: f32 = 0.65;

/// Blend a page's own optimization with its site's average.
#[must_use]
pub fn effective_quality(page_quality: f32, site_mean: f32) -> f32 {
    (PAGE_WEIGHT * page_quality + (1.0 - PAGE_WEIGHT) * site_mean).clamp(0.0, 1.0)
}

/// A site's aggregate optimization across every page Argus has indexed.
#[derive(Clone, Debug, Default)]
pub struct SiteProfile {
    /// Site origin (`scheme://host`).
    pub site: String,
    /// Pages observed.
    pub pages: u32,
    /// Sum of per-page quality scores.
    pub quality_sum: f32,
    /// The site advertises at least one feed.
    pub has_feed: bool,
    /// The site is served over HTTPS.
    pub https: bool,
}

impl SiteProfile {
    /// Create a profile for a site origin.
    #[must_use]
    pub fn new(site: impl Into<String>) -> Self {
        Self {
            site: site.into(),
            ..Self::default()
        }
    }

    /// Fold one more page into the aggregate.
    pub fn observe(&mut self, quality: f32, has_feed: bool, https: bool) {
        self.pages += 1;
        self.quality_sum += quality;
        self.has_feed |= has_feed;
        self.https |= https;
    }

    /// Drop a page from the aggregate (e.g. on re-index / eviction).
    pub fn retire(&mut self, quality: f32) {
        self.pages = self.pages.saturating_sub(1);
        self.quality_sum = (self.quality_sum - quality).max(0.0);
    }

    /// Mean per-page quality (`0` when no pages remain).
    #[must_use]
    pub fn mean_quality(&self) -> f32 {
        if self.pages == 0 {
            0.0
        } else {
            (self.quality_sum / self.pages as f32).clamp(0.0, 1.0)
        }
    }
}

/// The set of site profiles a node tracks.
#[derive(Clone, Debug, Default)]
pub struct SiteBook {
    profiles: BTreeMap<String, SiteProfile>,
}

impl SiteBook {
    /// A new, empty book.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a page observation under its site origin.
    pub fn observe(&mut self, site: &str, quality: f32, has_feed: bool, https: bool) {
        self.profiles
            .entry(site.to_owned())
            .or_insert_with(|| SiteProfile::new(site))
            .observe(quality, has_feed, https);
    }

    /// Remove a page observation from its site origin.
    pub fn retire(&mut self, site: &str, quality: f32) {
        if let Some(profile) = self.profiles.get_mut(site) {
            profile.retire(quality);
            if profile.pages == 0 {
                self.profiles.remove(site);
            }
        }
    }

    /// The profile for a site origin, if any.
    #[must_use]
    pub fn get(&self, site: &str) -> Option<&SiteProfile> {
        self.profiles.get(site)
    }

    /// Number of distinct sites tracked.
    #[must_use]
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    /// Whether no sites are tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
}

/// `1.0` inside `[lo, hi]`, tapering linearly to `0` on both sides.
fn band(x: f32, lo: f32, hi: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x < lo {
        (x / lo.max(f32::EPSILON)).clamp(0.0, 1.0)
    } else if x > hi {
        (1.0 - (x - hi) / hi.max(f32::EPSILON)).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Linear ramp to `1.0` at `target`.
fn ramp(x: f32, target: f32) -> f32 {
    if target <= 0.0 {
        return f32::from(u8::from(x > 0.0));
    }
    (x / target).clamp(0.0, 1.0)
}

fn bool01(value: bool) -> f32 {
    f32::from(u8::from(value))
}

fn clamp(x: f32, lo: f32, hi: f32) -> f32 {
    x.max(lo).min(hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn well_built() -> SiteSignals {
        SiteSignals {
            title_len: 42,
            description_len: 120,
            canonical: true,
            self_canonical: true,
            viewport: true,
            lang: true,
            charset: true,
            structured_data: true,
            open_graph: true,
            twitter_card: true,
            hreflang: true,
            feed: true,
            https: true,
            headings: 3,
            content_tokens: 900,
            outbound_links: 8,
            dominant_term_ratio: 0.02,
        }
    }

    #[test]
    fn optimized_page_beats_bare_page() {
        let config = OptimizationConfig::default();
        let good = score(&well_built(), &config);
        let bare = score(&SiteSignals::default(), &config);
        assert!(good.total > 0.9, "good = {}", good.total);
        assert!(bare.total < 0.05, "bare = {}", bare.total);
    }

    #[test]
    fn keyword_stuffing_demotes() {
        let config = OptimizationConfig::default();
        let clean = score(&well_built(), &config);
        let mut stuffed = well_built();
        stuffed.dominant_term_ratio = 0.5;
        let stuffed = score(&stuffed, &config);
        assert!(stuffed.demotion > 0.0);
        assert!(stuffed.total < clean.total);
    }

    #[test]
    fn title_band_tapers() {
        // Too short, ideal, and too long.
        assert!(band(4.0, 10.0, 70.0) < 0.5);
        assert_eq!(band(40.0, 10.0, 70.0), 1.0);
        assert!(band(200.0, 10.0, 70.0) < 0.5);
    }

    #[test]
    fn effective_quality_blends_page_and_site() {
        // A great page on a weak site lands between the two.
        let blended = effective_quality(1.0, 0.0);
        assert!((blended - PAGE_WEIGHT).abs() < f32::EPSILON);
        assert_eq!(effective_quality(0.8, 0.8), 0.8);
    }

    #[test]
    fn site_profile_tracks_mean() {
        let mut book = SiteBook::new();
        book.observe("https://a.example", 0.9, true, true);
        book.observe("https://a.example", 0.7, false, true);
        let profile = book.get("https://a.example").unwrap();
        assert_eq!(profile.pages, 2);
        assert!(profile.has_feed);
        assert!((profile.mean_quality() - 0.8).abs() < 1e-6);

        book.retire("https://a.example", 0.7);
        assert!((book.get("https://a.example").unwrap().mean_quality() - 0.9).abs() < 1e-6);

        book.retire("https://a.example", 0.9);
        assert!(book.is_empty());
    }
}

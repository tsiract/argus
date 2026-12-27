//! Ranking: a transparent baseline plus untrusted-score hardening.
//!
//! Argus does **not** trust hoster scores. It uses them only as a hint, then
//! re-computes the final ordering on the client from three verifiable terms:
//! - **BM25** over the verified postings (text relevance),
//! - a **link-graph trust** term (PageRank-like authority), computed over links
//!   that point at content hashes and therefore cannot be fabricated cheaply, and
//! - a **site-optimization** term ([`crate::site`]): the measurable engineering
//!   quality of the page (title, description, canonical, viewport, structured
//!   data, HTTPS, content depth …), which demotes thin and spam-shaped pages.
//!
//! This split is the anti-manipulation answer: even a colluding committee can
//! only influence the ranking within the bounds of the *verifiable* text, link,
//! and on-page-quality features.

/// Tuning knobs for the combined scorer.
#[derive(Clone, Copy, Debug)]
pub struct RankConfig {
    /// BM25 term-frequency saturation.
    pub k1: f32,
    /// BM25 length-normalization.
    pub b: f32,
    /// Weight of the text (BM25) term.
    pub text_weight: f32,
    /// Weight of the link-graph trust term.
    pub trust_weight: f32,
    /// Weight of the site-optimization term.
    pub quality_weight: f32,
}

impl Default for RankConfig {
    fn default() -> Self {
        Self {
            k1: 1.2,
            b: 0.75,
            text_weight: 1.0,
            trust_weight: 0.5,
            quality_weight: 0.6,
        }
    }
}

/// Classic BM25 for a single term.
///
/// `tf` is term frequency; `doc_len` the document length; `avg_len` the corpus
/// average; `df` the document frequency; `n` the document count.
#[must_use]
pub fn bm25(config: &RankConfig, tf: f32, doc_len: f32, avg_len: f32, df: f32, n: f32) -> f32 {
    let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
    let denom = tf + config.k1 * (1.0 - config.b + config.b * (doc_len / avg_len.max(1.0)));
    idf * (tf * (config.k1 + 1.0)) / denom.max(f32::EPSILON)
}

/// Combine the three scored axes into a final ordering score.
///
/// Every input is expected to be **normalized to `[0, 1]`** by the caller — raw
/// BM25 is unbounded, so the query path divides it by the best candidate score
/// before calling this. Keeping the inputs on a common scale is what lets the
/// weights be read as a plain priority ordering.
#[must_use]
pub fn combined_score(config: &RankConfig, text: f32, trust: f32, quality: f32) -> f32 {
    config.text_weight * text + config.trust_weight * trust + config.quality_weight * quality
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn higher_tf_scores_higher() {
        let cfg = RankConfig::default();
        let low = bm25(&cfg, 1.0, 100.0, 100.0, 10.0, 1000.0);
        let high = bm25(&cfg, 5.0, 100.0, 100.0, 10.0, 1000.0);
        assert!(high > low);
    }

    #[test]
    fn rarer_terms_score_higher() {
        let cfg = RankConfig::default();
        let common = bm25(&cfg, 3.0, 100.0, 100.0, 900.0, 1000.0);
        let rare = bm25(&cfg, 3.0, 100.0, 100.0, 5.0, 1000.0);
        assert!(rare > common);
    }

    #[test]
    fn quality_breaks_ties_on_equal_relevance() {
        let cfg = RankConfig::default();
        // Same relevance, better-optimized site wins.
        let weak = combined_score(&cfg, 1.0, 0.0, 0.2);
        let strong = combined_score(&cfg, 1.0, 0.0, 0.9);
        assert!(strong > weak);
        // Relevance still dominates a quality gap.
        let relevant = combined_score(&cfg, 1.0, 0.0, 0.0);
        let irrelevant = combined_score(&cfg, 0.1, 0.0, 1.0);
        assert!(relevant > irrelevant);
    }
}

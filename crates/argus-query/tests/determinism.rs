//! Cross-node determinism of the client-side ranking.
//!
//! Two nodes that see the same verified postings must re-rank them into the
//! **same order**. BM25 goes through `ln` and the selection key through `powf`,
//! which are libm-dependent (not bit-identical across platforms), so the
//! contract these tests lock is the *ordering* — the thing a user actually
//! perceives — plus the exact arithmetic of the pure-multiply combined score.

use argus_query::{RankConfig, bm25, combined_score};

/// A document described by the three normalized axes the ranker blends.
struct Doc {
    id: &'static str,
    text: f32,
    trust: f32,
    quality: f32,
}

/// A fixed candidate set where relevance, trust, and on-page quality disagree,
/// so the blend genuinely decides the order.
fn docs() -> Vec<Doc> {
    vec![
        Doc {
            id: "d0",
            text: 0.9,
            trust: 0.1,
            quality: 0.2,
        },
        Doc {
            id: "d1",
            text: 0.5,
            trust: 0.9,
            quality: 0.5,
        },
        Doc {
            id: "d2",
            text: 0.2,
            trust: 0.2,
            quality: 0.9,
        },
        Doc {
            id: "d3",
            text: 0.7,
            trust: 0.4,
            quality: 0.3,
        },
        Doc {
            id: "d4",
            text: 0.6,
            trust: 0.6,
            quality: 0.6,
        },
    ]
}

/// Rank a set of docs, breaking ties by id so the order is total and stable.
fn ranked_ids(config: &RankConfig, docs: &[Doc]) -> Vec<&'static str> {
    let mut scored: Vec<(f32, &'static str)> = docs
        .iter()
        .map(|d| (combined_score(config, d.text, d.trust, d.quality), d.id))
        .collect();
    // Descending score; equal scores fall back to the id — deterministic.
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().map(|(_, id)| id).collect()
}

#[test]
fn combined_rank_is_identical_across_nodes() {
    let config = RankConfig::default();
    // Node A and node B each rank their own copy of the candidate set.
    let a = ranked_ids(&config, &docs());
    let b = ranked_ids(&config, &docs());
    assert_eq!(a, b, "two independently-built nodes disagreed on the order");
    assert_eq!(
        a,
        ["d4", "d1", "d3", "d0", "d2"],
        "the blended ranking drifted from the frozen vector"
    );
}

#[test]
fn combined_score_arithmetic_is_exact() {
    // The combined score is pure multiply-add, so it *is* bit-reproducible
    // everywhere. Pin the operation order and the weights.
    let config = RankConfig::default();
    let got = combined_score(&config, 0.5, 0.25, 0.125);
    let want = 1.0_f32 * 0.5 + 0.5_f32 * 0.25 + 0.6_f32 * 0.125;
    assert_eq!(got, want, "combined_score arithmetic is not order-stable");
}

#[test]
fn bm25_ordering_is_stable() {
    // Same corpus, two independent evaluations: the BM25 ordering must match,
    // and rank the rarer, more frequent term higher — even though the raw `ln`
    // values are only stable to a tolerance across platforms.
    let config = RankConfig::default();
    let evaluate = || {
        let mut scored = vec![
            ("a", bm25(&config, 5.0, 100.0, 100.0, 5.0, 1000.0)),
            ("b", bm25(&config, 1.0, 100.0, 100.0, 5.0, 1000.0)),
            ("c", bm25(&config, 3.0, 100.0, 100.0, 900.0, 1000.0)),
        ];
        scored.sort_by(|x, y| y.1.total_cmp(&x.1).then_with(|| x.0.cmp(y.0)));
        scored.into_iter().map(|(id, _)| id).collect::<Vec<_>>()
    };
    assert_eq!(evaluate(), evaluate());
    assert_eq!(evaluate(), ["a", "b", "c"]);
}

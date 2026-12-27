//! Term normalization — the single source of truth for the term space.

/// A compact English stopword list. Empty terms and single characters are
/// always dropped.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "he", "in", "is", "it",
    "its", "of", "on", "that", "the", "to", "was", "were", "will", "with",
];

/// Normalize a raw text body into deduplicated, position-ordered terms.
///
/// Returns `(term, positions)` pairs, where `term` is the lowercased, stripped,
/// stopword-filtered token and `positions` are its token offsets. Positions are
/// kept so the index can later support phrase queries.
#[must_use]
pub fn normalize_terms(text: &str) -> Vec<(String, Vec<u32>)> {
    let mut order: Vec<String> = Vec::new();
    let mut index: std::collections::BTreeMap<String, Vec<u32>> = std::collections::BTreeMap::new();

    for (pos, raw) in tokenize(text).enumerate() {
        if raw.len() < 2 || STOPWORDS.contains(&raw.as_str()) {
            continue;
        }
        if !index.contains_key(&raw) {
            order.push(raw.clone());
        }
        index.entry(raw).or_default().push(pos as u32);
    }

    order
        .into_iter()
        .filter_map(|t| index.remove_entry(&t))
        .collect()
}

/// Split text into lowercased alphanumeric tokens.
fn tokenize(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_stopwords_and_records_positions() {
        let terms = normalize_terms("The Rust rust programming language");
        // "the" dropped; "rust" appears twice with two positions.
        let rust = terms.iter().find(|(t, _)| t == "rust").unwrap();
        assert_eq!(rust.1.len(), 2);
        assert!(terms.iter().all(|(t, _)| t != "the"));
    }
}

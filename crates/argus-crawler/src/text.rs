//! Visible-text extraction.
//!
//! The indexer needs the *human-readable* text of a page, not its markup.
//! [`visible_text`] is a deliberately small tag stripper: it drops the contents
//! of non-content elements (`<script>`, `<style>`, `<noscript>`, `<head>`,
//! `<template>`, `<svg>`, `<iframe>`), removes every remaining tag, decodes the
//! common HTML entities, then collapses whitespace.
//!
//! It is *not* a layout engine and does not try to be. It is deterministic,
//! panic-free on malformed input (the web is malformed), and good enough to
//! build postings from — which is all the index needs.

use crate::meta::{collapse_ws, decode_entities};

/// Elements whose text content must never reach the index.
const SKIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "iframe", "head",
];

/// Extract the collapsible, entity-decoded visible text of an HTML document.
#[must_use]
pub fn visible_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;

    while i < html.len() {
        let Some(rel) = html[i..].find('<') else {
            push_run(&mut out, &html[i..]);
            break;
        };
        let lt = i + rel;
        push_run(&mut out, &html[i..lt]);
        let rest = &html[lt..];

        // Comments and declarations are dropped wholesale.
        if rest.starts_with("<!--") {
            i = rest.find("-->").map_or(html.len(), |e| lt + e + 3);
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            i = rest.find('>').map_or(html.len(), |e| lt + e + 1);
            continue;
        }

        let closing = rest.starts_with("</");
        let name_start = lt + if closing { 2 } else { 1 };
        let bytes = html.as_bytes();
        let mut j = name_start;
        while j < bytes.len()
            && !bytes[j].is_ascii_whitespace()
            && bytes[j] != b'>'
            && bytes[j] != b'/'
        {
            j += 1;
        }
        let name = html[name_start..j].to_ascii_lowercase();
        let end = rest.find('>').map_or(html.len(), |e| lt + e + 1);

        if !closing && SKIP_TAGS.contains(&name.as_str()) {
            i = skip_to_close(html, end, &name);
        } else {
            i = end;
        }
    }

    collapse_ws(&decode_entities(&out))
}

/// Byte index just past the `>` of the matching `</tag>`, or end-of-input.
fn skip_to_close(html: &str, from: usize, tag: &str) -> usize {
    let hay = &html[from..];
    let needle = format!("</{tag}");
    let lower = hay.to_ascii_lowercase();
    match lower.find(&needle) {
        Some(rel) => {
            let s = from + rel;
            html[s..].find('>').map_or(html.len(), |e| s + e + 1)
        }
        None => html.len(),
    }
}

/// Append a text run, inserting a space boundary so adjacent runs never merge.
fn push_run(out: &mut String, s: &str) {
    if s.trim().is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
    out.push_str(s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_and_scripts() {
        let html = "<html><head><title>T</title><style>p{}</style></head>\
                    <body><h1>Hello</h1><p>World &amp; friends</p>\
                    <script>var x = 1 < 2;</script></body></html>";
        let text = visible_text(html);
        assert_eq!(text, "Hello World & friends");
        assert!(!text.contains("var x"));
        assert!(!text.contains("T"));
    }

    #[test]
    fn tolerates_malformed_markup() {
        assert_eq!(visible_text("plain text"), "plain text");
        assert_eq!(visible_text("<p>unclosed <b>bold"), "unclosed bold");
        assert_eq!(visible_text("<script>never closed"), "");
    }
}

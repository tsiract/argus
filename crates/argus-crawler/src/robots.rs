//! `robots.txt`: a crawler's politeness contract.
//!
//! A well-behaved crawler reads `robots.txt` **before** it fetches, and obeys
//! two things it can find there: which paths it may not request, and how long to
//! wait between requests (`Crawl-delay`). This module is that reader — a
//! dependency-free, total parser plus a matcher that follows the de-facto
//! (Google) interpretation:
//!
//! - a group is one or more `User-agent:` lines followed by `Allow:`/`Disallow:`
//!   rules and an optional `Crawl-delay:`;
//! - the crawler's agent is matched against a group by **longest product-token
//!   prefix** (`argus-api` matches `User-agent: argus-api`), else the `*` group;
//! - within the chosen group the **longest matching rule wins**, and `Allow`
//!   beats `Disallow` on a tie;
//! - `*` is any run of characters and a trailing `$` anchors the end;
//! - a path with no matching rule is allowed.
//!
//! It never errors: a malformed or partial file degrades to "allow", because a
//! crawler that crashes on odd input is worse than one that is merely lenient.

use std::time::Duration;

/// One `Allow:`/`Disallow:` line: an `allow` flag and a path pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    allow: bool,
    path: String,
}

/// A `User-agent:` group: the agents it names and the rules that apply to them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Group {
    agents: Vec<String>,
    rules: Vec<Rule>,
    crawl_delay: Option<Duration>,
}

/// A parsed `robots.txt`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RobotsTxt {
    groups: Vec<Group>,
    sitemaps: Vec<String>,
}

impl RobotsTxt {
    /// Parse a `robots.txt` body.
    ///
    /// Unknown directives and stray text are ignored, comments (`#`) are
    /// stripped, and directives are case-insensitive — the lenient reading every
    /// major crawler uses.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut groups: Vec<Group> = Vec::new();
        let mut sitemaps: Vec<String> = Vec::new();
        let mut group = Group::default();

        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((field, value)) = line.split_once(':') else {
                continue; // not a `field: value` line — ignore
            };
            let field = field.trim().to_ascii_lowercase();
            let value = value.trim();
            match field.as_str() {
                "user-agent" => {
                    // A new `User-agent` after rules starts a new group. Two
                    // `User-agent` lines in a row share the rules that follow.
                    if (!group.rules.is_empty() || group.crawl_delay.is_some())
                        && !group.agents.is_empty()
                    {
                        groups.push(std::mem::take(&mut group));
                    }
                    if !value.is_empty() {
                        group.agents.push(value.to_ascii_lowercase());
                    }
                }
                "allow" | "disallow" => {
                    // Rules outside any group, and empty values (which mean
                    // "allow everything"), carry no information.
                    if group.agents.is_empty() || value.is_empty() {
                        continue;
                    }
                    group.rules.push(Rule {
                        allow: field == "allow",
                        path: value.to_owned(),
                    });
                }
                "crawl-delay" => {
                    if group.agents.is_empty() {
                        continue;
                    }
                    if let Ok(secs) = value.parse::<f64>() {
                        if secs.is_finite() && secs >= 0.0 {
                            group.crawl_delay = Some(Duration::from_secs_f64(secs));
                        }
                    }
                }
                "sitemap" => {
                    // `Sitemap` is global, not group-scoped.
                    if !value.is_empty() {
                        sitemaps.push(value.to_owned());
                    }
                }
                _ => {}
            }
        }
        if !group.agents.is_empty() {
            groups.push(group);
        }
        Self { groups, sitemaps }
    }

    /// Whether `user_agent` may request `path`.
    ///
    /// `path` should include the leading `/` and the query string as sent.
    #[must_use]
    pub fn is_allowed(&self, user_agent: &str, path: &str) -> bool {
        let Some(group) = self.group_for(user_agent) else {
            return true; // no applicable group ⇒ nothing is disallowed
        };
        let mut best: Option<&Rule> = None;
        for rule in &group.rules {
            if !rule_matches(&rule.path, path) {
                continue;
            }
            match best {
                Some(current) if rule.path.len() < current.path.len() => {}
                Some(current) if rule.path.len() == current.path.len() && current.allow => {}
                _ => best = Some(rule),
            }
        }
        best.is_none_or(|rule| rule.allow)
    }

    /// The `Crawl-delay` for `user_agent`, if the site set one.
    #[must_use]
    pub fn crawl_delay(&self, user_agent: &str) -> Option<Duration> {
        self.group_for(user_agent).and_then(|g| g.crawl_delay)
    }

    /// `Sitemap:` URLs the site advertises.
    #[must_use]
    pub fn sitemaps(&self) -> &[String] {
        &self.sitemaps
    }

    /// The group governing `user_agent`: the longest agent-token prefix match,
    /// otherwise the `*` group.
    fn group_for(&self, user_agent: &str) -> Option<&Group> {
        let agent = user_agent.to_ascii_lowercase();
        let mut best: Option<(&Group, usize)> = None;
        for group in &self.groups {
            for token in &group.agents {
                if token == "*" {
                    if best.is_none() {
                        best = Some((group, 0));
                    }
                } else if agent.starts_with(token.as_str()) {
                    let len = token.len();
                    let better = match best {
                        Some((_, best_len)) => len > best_len,
                        None => true,
                    };
                    if better {
                        best = Some((group, len));
                    }
                }
            }
        }
        best.map(|(group, _)| group)
    }
}

/// Whether a `robots.txt` path pattern matches a request path.
///
/// A pattern without a trailing `$` matches any path it is a **prefix** of;
/// with `$` it must match the path exactly through the end. `*` matches any run
/// of characters within the pattern.
fn rule_matches(pattern: &str, path: &str) -> bool {
    let (body, anchored) = match pattern.strip_suffix('$') {
        Some(body) => (body, true),
        None => (pattern, false),
    };
    // A non-anchored pattern is a prefix rule, i.e. equivalent to `body*`.
    let full = if anchored {
        body.to_owned()
    } else {
        let mut s = String::with_capacity(body.len() + 1);
        s.push_str(body);
        s.push('*');
        s
    };
    wildcard_match(full.as_bytes(), path.as_bytes())
}

/// Full-string glob match where `*` matches any run of characters.
fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: &str = "argus-api";

    #[test]
    fn empty_file_allows_everything() {
        let r = RobotsTxt::parse("");
        assert!(r.is_allowed(AGENT, "/anything"));
        assert_eq!(r.crawl_delay(AGENT), None);
    }

    #[test]
    fn disallow_all_blocks_a_path() {
        let r = RobotsTxt::parse("User-agent: *\nDisallow: /\n");
        assert!(!r.is_allowed(AGENT, "/"));
        assert!(!r.is_allowed(AGENT, "/deep/path"));
    }

    #[test]
    fn empty_disallow_means_allow_all() {
        let r = RobotsTxt::parse("User-agent: *\nDisallow:\n");
        assert!(r.is_allowed(AGENT, "/anything"));
    }

    #[test]
    fn a_specific_agent_overrides_the_wildcard() {
        let r =
            RobotsTxt::parse("User-agent: *\nDisallow: /\n\nUser-agent: argus-api\nDisallow:\n");
        // The wildcard forbids everyone...
        assert!(!r.is_allowed("other-bot", "/"));
        // ...but our named group is allowed.
        assert!(r.is_allowed(AGENT, "/"));
    }

    #[test]
    fn prefix_rules_match_only_their_subtree() {
        let r = RobotsTxt::parse("User-agent: *\nDisallow: /private\n");
        assert!(!r.is_allowed(AGENT, "/private"));
        assert!(!r.is_allowed(AGENT, "/private/page"));
        assert!(r.is_allowed(AGENT, "/public"));
    }

    #[test]
    fn longest_match_wins_and_allow_breaks_ties() {
        let r = RobotsTxt::parse("User-agent: *\nDisallow: /a\nAllow: /a/b\n");
        assert!(!r.is_allowed(AGENT, "/a/x"));
        assert!(r.is_allowed(AGENT, "/a/b/c"));
    }

    #[test]
    fn wildcard_and_anchor_are_honored() {
        let r = RobotsTxt::parse("User-agent: *\nDisallow: /*.pdf$\n");
        assert!(!r.is_allowed(AGENT, "/doc.pdf"));
        assert!(r.is_allowed(AGENT, "/doc.pdfx"));
        assert!(r.is_allowed(AGENT, "/doc.pdf/preview"));
    }

    #[test]
    fn crawl_delay_is_parsed_per_group() {
        let r = RobotsTxt::parse("User-agent: *\nDisallow:\nCrawl-delay: 2.5\n");
        assert_eq!(r.crawl_delay(AGENT), Some(Duration::from_millis(2500)));
    }

    #[test]
    fn sitemaps_are_collected_globally() {
        let r = RobotsTxt::parse(
            "Sitemap: https://e.com/a.xml\nUser-agent: *\nDisallow: /x\nSitemap: https://e.com/b.xml\n",
        );
        assert_eq!(
            r.sitemaps(),
            &[
                "https://e.com/a.xml".to_owned(),
                "https://e.com/b.xml".to_owned()
            ]
        );
    }

    #[test]
    fn comments_case_and_whitespace_are_tolerated() {
        let r = RobotsTxt::parse("  # comment\nUSER-AGENT: Argus-API\n  Disallow: /secret  # no\n");
        assert!(!r.is_allowed(AGENT, "/secret"));
        assert!(r.is_allowed(AGENT, "/open"));
    }
}

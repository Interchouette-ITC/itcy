// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! Twitter search query pool for daily digest (committed TOML).
//!
//! Every configured keyword runs daily, ranked by weight, without OR-batching.
//! Rust-ish queries get
//! shared `exclude` terms (gaming noise) appended as `-term`.

use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use thiserror::Error;

const DEFAULT_REL: &str = "twitter_queries.toml";
/// Max individual X searches for standalone search calls (not daily digests).
pub const MAX_SEARCHES_PER_RUN: usize = 20;

/// One search string the digest may run via `TwitterTool`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TwitterQuery {
    pub q: String,
    #[serde(default = "default_weight")]
    pub weight: i32,
}

const fn default_weight() -> i32 {
    8
}

#[derive(Debug, Deserialize)]
struct TwitterQueriesFile {
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    query: Vec<TwitterQuery>,
}

/// Load / resolve errors for the Twitter query pool.
#[derive(Debug, Error)]
pub enum TwitterQueriesError {
    #[error("twitter_queries: {0}")]
    Io(#[from] std::io::Error),
    #[error("twitter_queries parse: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("twitter_queries: {0}")]
    Other(String),
}

/// Candidate paths (cwd when `make run` is `backend/`, then product root).
#[must_use]
pub fn twitter_queries_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        out.push(cwd.join(DEFAULT_REL));
        out.push(cwd.join("backend").join(DEFAULT_REL));
        out.push(cwd.join("../backend").join(DEFAULT_REL));
    }
    out.push(crate::paths::product_join("backend/twitter_queries.toml"));
    out
}

/// First existing path among [`twitter_queries_candidates`].
#[must_use]
pub fn resolve_twitter_queries_path() -> Option<PathBuf> {
    twitter_queries_candidates()
        .into_iter()
        .find(|p| p.is_file())
}

/// Loaded pool plus optional shared excludes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TwitterQueryPool {
    pub queries: Vec<TwitterQuery>,
    pub excludes: Vec<String>,
}

/// Loads queries + excludes from disk (or defaults).
///
/// # Errors
///
/// Returns [`TwitterQueriesError`] when the file exists but cannot be read or parsed.
pub fn load_twitter_query_pool() -> Result<TwitterQueryPool, TwitterQueriesError> {
    let Some(path) = resolve_twitter_queries_path() else {
        return Ok(TwitterQueryPool {
            queries: default_twitter_queries(),
            excludes: default_excludes(),
        });
    };
    load_twitter_query_pool_from(&path)
}

/// Loads queries + excludes from an explicit path (tests).
///
/// # Errors
///
/// Returns [`TwitterQueriesError`] on IO or TOML parse failure.
pub fn load_twitter_query_pool_from(path: &Path) -> Result<TwitterQueryPool, TwitterQueriesError> {
    let text = std::fs::read_to_string(path)?;
    let file: TwitterQueriesFile = toml::from_str(&text)?;
    let excludes: Vec<String> = file
        .exclude
        .into_iter()
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .collect();
    let mut out = Vec::new();
    for q in file.query {
        let t = q.q.trim();
        if t.is_empty() {
            continue;
        }
        out.push(TwitterQuery {
            q: t.to_string(),
            weight: q.weight,
        });
    }
    if out.is_empty() {
        return Ok(TwitterQueryPool {
            queries: default_twitter_queries(),
            excludes: if excludes.is_empty() {
                default_excludes()
            } else {
                excludes
            },
        });
    }
    Ok(TwitterQueryPool {
        queries: out,
        excludes: if excludes.is_empty() {
            default_excludes()
        } else {
            excludes
        },
    })
}

/// One planned X search (query text after excludes + weight).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSearch {
    pub q: String,
    pub weight: i32,
}

/// Daily plan: every distinct configured query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TwitterSearchPlan {
    /// Individual X searches for this run (no OR packing).
    pub searches: Vec<PlannedSearch>,
}

/// Plan from a loaded [`TwitterQueryPool`].
#[must_use]
pub fn plan_twitter_searches_from_pool(pool: &TwitterQueryPool) -> TwitterSearchPlan {
    plan_twitter_searches_with_excludes(&pool.queries, &pool.excludes)
}

/// Build a complete daily plan with explicit excludes.
#[must_use]
pub fn plan_twitter_searches_with_excludes(
    pool: &[TwitterQuery],
    excludes: &[String],
) -> TwitterSearchPlan {
    let mut ranked = pool.to_vec();
    ranked.sort_by(|a, b| b.weight.cmp(&a.weight).then_with(|| a.q.cmp(&b.q)));
    let mut seen = HashSet::new();
    TwitterSearchPlan {
        searches: ranked
            .into_iter()
            .map(|q| PlannedSearch {
                q: apply_excludes_if_rustish(&q.q, excludes),
                weight: q.weight,
            })
            .filter(|s| seen.insert(s.q.to_ascii_lowercase()))
            .collect(),
    }
}

/// Append `-term` excludes to rust-ish queries (idempotent).
#[must_use]
pub fn apply_excludes_if_rustish(query: &str, excludes: &[String]) -> String {
    let q = query.trim();
    if q.is_empty() || excludes.is_empty() || !is_rustish_query(q) {
        return q.to_string();
    }
    let mut out = q.to_string();
    let lower = out.to_ascii_lowercase();
    for raw in excludes {
        let term = raw.trim().trim_start_matches('-');
        if term.is_empty() {
            continue;
        }
        let minus = format!("-{term}");
        if lower.contains(&minus.to_ascii_lowercase())
            || lower.contains(&format!(" -{term}").to_ascii_lowercase())
        {
            continue;
        }
        out.push(' ');
        out.push_str(&minus);
    }
    out
}

pub(crate) fn is_rustish_query(q: &str) -> bool {
    q.split_whitespace()
        .filter(|term| !term.starts_with('-'))
        .any(|term| {
            let lower = term.to_ascii_lowercase();
            lower.contains("rust") || lower.contains("ratatui")
        })
}

fn default_excludes() -> Vec<String> {
    vec!["RustGame".into(), "RustClips".into(), "GamingYT".into()]
}

/// Positive search surface for logs (drops `-excludes` and `lang:en`).
#[must_use]
pub fn query_for_log(q: &str) -> String {
    q.split_whitespace()
        .filter(|t| {
            let t = *t;
            !t.is_empty() && !t.starts_with('-') && !t.eq_ignore_ascii_case("lang:en")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn default_twitter_queries() -> Vec<TwitterQuery> {
    vec![
        TwitterQuery {
            q: "#rustlang".into(),
            weight: 8,
        },
        TwitterQuery {
            q: "casper blockchain".into(),
            weight: 9,
        },
        TwitterQuery {
            q: "casper x402".into(),
            weight: 10,
        },
        TwitterQuery {
            q: "open source rust".into(),
            weight: 7,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_seed_file_when_present() {
        let Some(path) = resolve_twitter_queries_path() else {
            return;
        };
        let pool = load_twitter_query_pool_from(&path).expect("parse");
        assert!(pool.queries.iter().any(|q| q.q.contains("rustlang")));
        assert!(pool.queries.iter().any(|q| q.q.contains("x402")));
        assert!(
            pool.queries.len() >= 20,
            "keyword pool must include the curated search topics"
        );
        assert!(pool.excludes.iter().any(|e| e.contains("RustGame")));
    }

    #[test]
    fn small_pool_runs_all() {
        let pool = default_twitter_queries();
        let plan = plan_twitter_searches_with_excludes(&pool, &default_excludes());
        assert_eq!(plan.searches.len(), pool.len());
        assert!(!plan.searches.iter().any(|s| s.q.contains(" OR ")));
    }

    #[test]
    fn daily_plan_runs_every_keyword_once_without_rotation() {
        let mut pool: Vec<TwitterQuery> = (0..40)
            .map(|i| TwitterQuery {
                q: format!("rust term{i}"),
                weight: 5,
            })
            .collect();
        pool.push(TwitterQuery {
            q: "casper network".into(),
            weight: 8,
        });
        pool.push(pool[0].clone());
        let plan = plan_twitter_searches_with_excludes(&pool, &default_excludes());
        assert_eq!(plan.searches.len(), 41);
        for query in &pool {
            assert_eq!(
                plan.searches
                    .iter()
                    .filter(|search| search.q
                        == apply_excludes_if_rustish(&query.q, &default_excludes()))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn rustish_gets_gaming_excludes() {
        let q = apply_excludes_if_rustish("#rust", &default_excludes());
        assert!(q.contains("-RustGame"));
        assert!(q.contains("-RustClips"));
        assert!(q.contains("-GamingYT"));
        assert!(!q.contains("-#RustGame"));
        let again = apply_excludes_if_rustish(&q, &default_excludes());
        assert_eq!(again.matches("-RustGame").count(), 1);
    }

    #[test]
    fn query_for_log_strips_minus_and_lang() {
        let raw = apply_excludes_if_rustish("#rust lang:en", &default_excludes());
        let surface = query_for_log(&raw);
        assert_eq!(surface, "#rust");
        assert!(!surface.contains("RustGame"));
        assert!(!surface.contains("lang:en"));
    }

    #[test]
    fn non_rust_skips_excludes() {
        let q = apply_excludes_if_rustish("casper x402", &default_excludes());
        assert_eq!(q, "casper x402");
    }
}

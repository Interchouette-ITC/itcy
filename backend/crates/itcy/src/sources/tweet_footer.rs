// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! Tweet IDs (`TWEET-YYYYMMDD-NNNNNN`) and Slack cite footer.

use crate::sources::url_hygiene::{
    X_PUBLIC_HANDLE, extract_https_urls, filter_tweet_cite_urls, is_allowed_tweet_cite,
    is_junk_or_search_url, is_x_status_url, url_in_allowlist, x_status_id,
};
use crate::sqlite::open_configured;
use chrono::Local;
use rusqlite::params;
use std::fmt::Write;
use std::path::Path;
use thiserror::Error;

const CODE_SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS tweet_code_seq (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    next_ord INTEGER NOT NULL
);
INSERT OR IGNORE INTO tweet_code_seq (id, next_ord) VALUES (1, 0);
";

#[derive(Debug, Error)]
pub enum TweetFooterError {
    #[error("tweet code store: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("tweet code: {0}")]
    Other(String),
}

/// Allocate next tweet id: `TWEET-YYYYMMDD-NNNNNN` (monotonic; never wraps).
///
/// # Errors
///
/// Returns [`TweetFooterError::Db`] on `SQLite` failure, or [`TweetFooterError::Other`] for path/IO failures.
pub fn next_tweet_id(db_path: &Path) -> Result<String, TweetFooterError> {
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| TweetFooterError::Other(format!("create parent: {e}")))?;
    }
    let conn = open_configured(db_path)?;
    conn.execute_batch(CODE_SCHEMA)?;
    let ord: i64 = conn.query_row(
        "SELECT next_ord FROM tweet_code_seq WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    let next = ord.saturating_add(1);
    conn.execute(
        "UPDATE tweet_code_seq SET next_ord = ?1 WHERE id = 1",
        params![next],
    )?;
    let day = Local::now().format("%Y%m%d");
    Ok(format!("TWEET-{day}-{next:06}"))
}

/// Up to [`crate::sources::publisher_url::LINK_OPTIONS_CAP`] pack cites (publisher **and** X status).
#[must_use]
pub fn pick_tweet_cite_options(pack_urls: &[String], body: &str) -> Vec<String> {
    use crate::sources::publisher_url::LINK_OPTIONS_CAP;
    use crate::sources::url_hygiene::{same_publisher_domain, scrub_https_url};

    let pack = filter_tweet_cite_urls(pack_urls);
    let body_urls: Vec<String> = extract_https_urls(body)
        .into_iter()
        .filter(|u| {
            !is_junk_or_search_url(u) && is_allowed_tweet_cite(u) && url_in_allowlist(u, &pack)
        })
        .collect();
    let mut out: Vec<String> = Vec::new();
    for u in body_urls.iter().chain(pack.iter()) {
        let scrubbed = scrub_https_url(u);
        if !is_allowed_tweet_cite(&scrubbed) {
            continue;
        }
        if out.iter().any(|x| same_publisher_domain(x, &scrubbed)) {
            continue;
        }
        out.push(scrubbed);
        if out.len() == LINK_OPTIONS_CAP {
            break;
        }
    }
    out
}

/// First https for the in-tweet link (publisher **or** X status). Same rule for both.
#[must_use]
pub fn in_tweet_publisher_url(cites: &[String]) -> Option<&str> {
    cites
        .iter()
        .map(String::as_str)
        .find(|u| is_allowed_tweet_cite(u))
}

/// Set or clear the single in-tweet https line (publisher or X status).
#[must_use]
pub fn ensure_tweet_cite_line(body: &str, in_tweet_url: Option<&str>) -> String {
    // Drop stray status lines first; `set_single_in_post_url` writes the chosen URL.
    let body = strip_bare_x_status_lines(body);
    crate::sources::draft_url::set_single_in_post_url(&body, in_tweet_url.unwrap_or(""))
}

/// Distinct allowed https URLs from operator brief / rework instructions (order preserved).
#[must_use]
pub fn operator_https_urls(text: &str) -> Vec<String> {
    use crate::sources::url_hygiene::{same_publisher_url, scrub_https_url};
    let mut out: Vec<String> = Vec::new();
    for u in extract_https_urls(text) {
        if !is_allowed_tweet_cite(&u) {
            continue;
        }
        let scrubbed = scrub_https_url(&u);
        if scrubbed.is_empty() {
            continue;
        }
        if out.iter().any(|x| same_publisher_url(x, &scrubbed)) {
            continue;
        }
        out.push(scrubbed);
    }
    out
}

/// Ensure every operator-required https is a bare line; `primary` is last (Link cite).
///
/// When `required` is empty, behaves like [`ensure_tweet_cite_line`] with `primary`.
#[must_use]
pub fn ensure_operator_https_lines(
    body: &str,
    required: &[String],
    primary: Option<&str>,
) -> String {
    use crate::sources::url_hygiene::{same_publisher_url, scrub_https_url};

    let mut ordered: Vec<String> = Vec::new();
    for u in required {
        let scrubbed = scrub_https_url(u);
        if scrubbed.is_empty() || !is_allowed_tweet_cite(&scrubbed) {
            continue;
        }
        if ordered.iter().any(|x| same_publisher_url(x, &scrubbed)) {
            continue;
        }
        ordered.push(scrubbed);
    }
    if let Some(p) = primary {
        let scrubbed = scrub_https_url(p);
        if !scrubbed.is_empty() && is_allowed_tweet_cite(&scrubbed) {
            if let Some(i) = ordered
                .iter()
                .position(|x| same_publisher_url(x, &scrubbed))
            {
                let u = ordered.remove(i);
                ordered.push(u);
            } else {
                ordered.push(scrubbed);
            }
        }
    }
    if ordered.len() <= 1 {
        return ensure_tweet_cite_line(body, ordered.first().map(String::as_str));
    }
    // Keep required X status lines; do not strip them before multi-write.
    let body = strip_own_x_handle(body);
    let body = strip_brand_org_at_handles(&body);
    crate::sources::draft_url::set_in_post_https_lines(&body, &ordered)
}

/// Drop LinkedIn/GitHub-org slug `@interchouette-itc` fakes on X (not a product URL).
#[must_use]
pub fn strip_brand_org_at_handles(text: &str) -> String {
    let needle = "@interchouette-itc";
    let lower = text.to_ascii_lowercase();
    let mut rebuilt = String::with_capacity(text.len());
    let mut rest = text;
    let mut lower_rest = lower.as_str();
    while let Some(i) = lower_rest.find(needle) {
        rebuilt.push_str(&rest[..i]);
        rebuilt.push_str("Interchouette");
        let end = i + needle.len();
        rest = &rest[end..];
        lower_rest = &lower_rest[end..];
    }
    rebuilt.push_str(rest);
    rebuilt
}

/// Ensure `url` is in `options` (max 3) without dropping other entries when possible.
pub fn ensure_option(options: &mut Vec<String>, url: &str) {
    let url = url.trim();
    if url.is_empty() || options.iter().any(|u| same_https(u, url)) {
        return;
    }
    if options.len() < 3 {
        options.push(url.to_string());
    } else {
        crate::sources::draft_url::promote_link_option(options, url);
    }
}

fn same_https(a: &str, b: &str) -> bool {
    crate::sources::url_hygiene::same_publisher_url(a, b)
}

fn link_index(options: &[String], url: &str) -> Option<usize> {
    options
        .iter()
        .position(|u| same_https(u, url))
        .map(|i| i + 1)
}

/// Convert malformed hashtag mentions into hashtags without touching URL fragments.
#[must_use]
pub fn normalize_malformed_hashtags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut token_start = true;
    while let Some(c) = chars.next() {
        if c == '#' && token_start && chars.peek() == Some(&'@') {
            let mut lookahead = chars.clone();
            lookahead.next();
            if lookahead
                .peek()
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                chars.next();
            }
        }
        out.push(c);
        token_start = c.is_whitespace() || matches!(c, '(' | '[' | '{');
    }
    out
}

/// Tweet ID, body, `Link: N` / `0`, then options `1`/`2`/`3`.
#[must_use]
pub fn compose_tweet_message(body: &str, tweet_id: &str, cites: &[String]) -> String {
    let body = crate::sources::draft_url::strip_sources_section(body);
    let body = crate::llm::prose::normalize_publication_prose(&body);
    let body = normalize_malformed_hashtags(&body);
    let in_tweet = crate::sources::draft_url::extract_in_post_url(&body);
    let mut out = format!("Tweet ID: {tweet_id}\n\n");
    out.push_str(body.trim());
    out.push_str("\n\n");
    match (
        &in_tweet,
        in_tweet.as_deref().and_then(|u| link_index(cites, u)),
    ) {
        (Some(_), Some(n)) => {
            let _ = writeln!(out, "Link: {n}");
        }
        (Some(url), None) => {
            let _ = writeln!(out, "Link: {url}");
        }
        (None, _) => {
            let _ = writeln!(out, "Link: 0");
        }
    }
    let _ = writeln!(out, "0 = no link. /change_url {tweet_id} <0|1|2|3|4|5|url>");
    for (i, u) in cites.iter().enumerate() {
        let _ = writeln!(out, "{}. {u}", i + 1);
    }
    out.trim_end().to_string()
}

/// Simplified tweet message for self-introduction commands: Tweet ID + body only, no link picker.
///
/// The URL is already baked into the tweet body by the self-intro writer.
#[must_use]
pub fn compose_self_intro_tweet_message(body: &str, tweet_id: &str) -> String {
    let body = crate::sources::draft_url::strip_sources_section(body);
    let body = crate::llm::prose::normalize_publication_prose(&body);
    format!("Tweet ID: {tweet_id}\n\n{}", body.trim())
}

/// Apply `/change_url` on a tweet: chosen URL becomes option **1** and the https line.
///
/// `0` clears the https line (options list unchanged). No special-case lecture.
///
/// # Errors
///
/// Returns an operator-facing message when the choice is invalid.
pub fn apply_change_tweet_url(
    tweet_id: &str,
    body: &str,
    link_options: &[String],
    choice: &str,
) -> Result<(String, Vec<String>), String> {
    let mut options = link_options.to_vec();
    let picked = crate::sources::draft_url::resolve_url_choice(choice, &options)?;
    let mut head = body.to_string();
    if let Some(i) = crate::sources::draft_url::footer_start(&head) {
        head = head[..i].to_string();
    }
    if head.starts_with("Tweet ID:")
        && let Some((_, rest)) = head.split_once('\n')
    {
        head = rest.trim_start().to_string();
    }
    let head = head.trim();
    match picked {
        crate::sources::draft_url::UrlChoice::Clear => {
            let body = ensure_tweet_cite_line(head, None);
            crate::publish::tweet_texts_for_api(&body).map_err(|e| e.to_string())?;
            Ok((compose_tweet_message(&body, tweet_id, &options), options))
        }
        crate::sources::draft_url::UrlChoice::Url(new_url) => {
            if !is_allowed_tweet_cite(&new_url) {
                return Err("use 0, 1, 2, 3, or an https URL".into());
            }
            crate::sources::draft_url::promote_link_option(&mut options, &new_url);
            // Operator pick is the in-tweet link (publisher or X status). One https line.
            let body = ensure_tweet_cite_line(head, Some(new_url.as_str()));
            crate::publish::tweet_texts_for_api(&body).map_err(|e| e.to_string())?;
            Ok((compose_tweet_message(&body, tweet_id, &options), options))
        }
    }
}

/// X status id for quote ship (any X status in `cites`).
#[must_use]
pub fn quote_tweet_id_from_cites(cites: &[String]) -> Option<String> {
    cites.iter().find_map(|u| x_status_id(u))
}

/// First publisher in the list, else first entry.
#[must_use]
pub fn primary_cite(cites: &[String]) -> Option<&str> {
    in_tweet_publisher_url(cites).or_else(|| cites.first().map(String::as_str))
}

/// Drop own-handle spam (`@Interchouette`). The account posts as itself; never @-mentions itself.
#[must_use]
pub fn strip_own_x_handle(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if is_own_handle_mention(t) {
            continue;
        }
        let cleaned = strip_leading_own_handle(t);
        if cleaned.is_empty() {
            if t.is_empty() {
                lines.push(String::new());
            }
            continue;
        }
        lines.push(cleaned);
    }
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn is_own_handle_mention(token: &str) -> bool {
    token
        .strip_prefix('@')
        .is_some_and(|h| h.eq_ignore_ascii_case(X_PUBLIC_HANDLE))
}

fn strip_leading_own_handle(line: &str) -> String {
    let Some(after_at) = line.strip_prefix('@') else {
        return line.to_string();
    };
    // `get` returns None mid-UTF-8 (e.g. `@Cloudflare: 🦉…` where byte 13 sits inside the emoji).
    // Never `split_at(Interchouette.len())` on an unrelated @handle + emoji line.
    let Some(handle) = after_at.get(..X_PUBLIC_HANDLE.len()) else {
        return line.to_string();
    };
    if handle.eq_ignore_ascii_case(X_PUBLIC_HANDLE) {
        let rest = after_at[X_PUBLIC_HANDLE.len()..].trim_start();
        return rest
            .strip_prefix(':')
            .map_or(rest, str::trim_start)
            .to_string();
    }
    line.to_string()
}

/// Strip bare X/Twitter status URL lines from tweet text (quote ship carries the cite).
#[must_use]
pub fn strip_bare_x_status_lines(body: &str) -> String {
    let split_at = crate::sources::draft_url::footer_start(body).unwrap_or(body.len());
    let (head, tail) = body.split_at(split_at);
    let mut lines: Vec<&str> = Vec::new();
    for line in head.lines() {
        if line.split_whitespace().count() == 1 && is_x_status_url(line.trim()) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let mut out = lines.join("\n");
    if !tail.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(tail);
    }
    out
}

/// Slack reply when `/draft_about` or `/tweet_about` has no reliable https source.
pub const NO_SOURCE_FOUND_SLACK: &str = "no source found, add `, cite https://…`";

/// Cite URL from the operator brief.
///
/// A URL in `/tweet_about` / `/draft_about` text **is** the cite; no keyword is required.
/// When the brief mentions several URLs, the one right after `cite` / `source` / `via` /
/// `quote` wins (`on https://crates.io/ ... cite https://x.com/...`, TWEET-20261218-000321);
/// otherwise the first. `http://` and leftover Slack `<https://…|…>` markup are ignored.
#[must_use]
pub fn extract_brief_cite(brief: &str) -> Option<String> {
    if brief_has_unusable_operator_url(brief) {
        return None;
    }
    let urls: Vec<String> = extract_https_urls(brief)
        .into_iter()
        .filter(|u| is_allowed_tweet_cite(u))
        .collect();
    if urls.len() > 1
        && let Some(u) = urls.iter().find(|u| url_marked_as_cite(brief, u))
    {
        return Some(u.clone());
    }
    urls.into_iter().next()
}

/// Operator cite if reliable, otherwise the first allowed fallback URL.
#[must_use]
pub fn reliable_operator_or_fallback_url(brief: &str, fallback: &[String]) -> Option<String> {
    extract_brief_cite(brief)
        .or_else(|| fallback.iter().find(|u| is_allowed_tweet_cite(u)).cloned())
}

/// True when `/draft_about` or `/tweet_about` must refuse instead of inventing a SERP cite.
///
/// Unusable operator URLs (`http://`, leftover Slack markup, junk hosts with no other
/// allowed https) block fallback. A brief with no URL at all may still use SERP.
#[must_use]
pub fn draft_about_missing_operator_source(brief: &str) -> bool {
    brief_has_unusable_operator_url(brief)
}

/// Like [`draft_about_missing_operator_source`] for `LinkedIn` drafts, which also accept
/// `LinkedIn` post URLs (`/posts/…`, `/feed/update/…`) as an operator cite.
#[must_use]
pub fn linkedin_draft_missing_operator_source(brief: &str) -> bool {
    let lower = brief.to_ascii_lowercase();
    if lower.contains("<https://") || lower.contains("<http://") {
        return true;
    }
    let https = extract_https_urls(brief);
    let has_allowed_https = https
        .iter()
        .any(|u| crate::sources::url_hygiene::is_allowed_draft_cite(u));
    if lower.contains("http://") {
        return !has_allowed_https;
    }
    !https.is_empty() && !has_allowed_https
}

/// Like [`extract_brief_cite`] for `LinkedIn` drafts (also accepts `LinkedIn` post URLs).
#[must_use]
pub fn extract_draft_brief_cite(brief: &str) -> Option<String> {
    if linkedin_draft_missing_operator_source(brief) {
        return None;
    }
    let urls: Vec<String> = extract_https_urls(brief)
        .into_iter()
        .filter(|u| crate::sources::url_hygiene::is_allowed_draft_cite(u))
        .collect();
    if urls.len() > 1
        && let Some(u) = urls.iter().find(|u| url_marked_as_cite(brief, u))
    {
        return Some(u.clone());
    }
    urls.into_iter().next()
}

fn brief_has_unusable_operator_url(brief: &str) -> bool {
    let lower = brief.to_ascii_lowercase();
    if lower.contains("<https://") || lower.contains("<http://") {
        return true;
    }
    let https = extract_https_urls(brief);
    let has_allowed_https = https.iter().any(|u| is_allowed_tweet_cite(u));
    if lower.contains("http://") {
        return !has_allowed_https;
    }
    !https.is_empty() && !has_allowed_https
}

/// True when none of `urls` is an allowed publisher or X status cite.
#[must_use]
pub fn urls_lack_reliable_source(urls: &[String]) -> bool {
    reliable_operator_or_fallback_url("", urls).is_none()
}

fn url_marked_as_cite(brief: &str, url: &str) -> bool {
    brief.match_indices(url).any(|(at, _)| {
        let word = brief[..at]
            .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '-' | '<' | '('))
            .rsplit(|c: char| !c.is_alphanumeric())
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        matches!(
            word.as_str(),
            "cite" | "cites" | "citing" | "source" | "src" | "via" | "quote"
        )
    })
}

/// Keywords from the operator subject (first comma clause; drop URLs and filler).
///
/// Ranked by salience (capitalization / digits, then length), not left-to-right order, so
/// X search and entity checks prefer real topic tokens over leading prose filler.
#[must_use]
pub fn search_keywords(brief: &str) -> Vec<String> {
    let mut s = brief.to_string();
    for u in extract_https_urls(brief) {
        s = s.replace(&u, " ");
    }
    let clause = s.split(',').next().unwrap_or(&s);
    let mut out: Vec<String> = Vec::new();
    for raw in clause.split(|c: char| !(c.is_ascii_alphanumeric() || c == '#' || c == '$')) {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        let low = t.to_ascii_lowercase();
        if SEARCH_STOP.contains(&low.as_str()) {
            continue;
        }
        if t.len() < 2 && !t.bytes().any(|b| b.is_ascii_digit()) {
            continue;
        }
        if out.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            continue;
        }
        out.push(t.to_string());
    }
    out.sort_by_key(|a| std::cmp::Reverse(keyword_salience(a)));
    out.truncate(6);
    out
}

fn keyword_salience(token: &str) -> (u8, usize) {
    let boost = u8::from(
        token.bytes().any(|b| b.is_ascii_digit()) || token.chars().any(|c| c.is_ascii_uppercase()),
    );
    (boost, token.chars().count())
}

const SEARCH_STOP: &[&str] = &[
    "a", "an", "the", "and", "or", "vs", "versus", "of", "for", "to", "in", "on", "with", "this",
    "that", "quote", "comment", "please", "keep", "short", "about", "find", "news", "article",
];

/// Writer / LOAD brief: `subject` plus optional `instructions` (Slack comma in prose only).
#[must_use]
pub fn operator_brief(subject: &str, instructions: &str) -> String {
    let s = subject.trim();
    let i = instructions.trim();
    if i.is_empty() {
        s.to_string()
    } else {
        format!("{s}, {i}")
    }
}

/// SERP query: full searchable text (space-join subject + instructions; not Slack comma).
///
/// `/propose_draft` / `/propose_tweet` instructions are long boilerplate + corpus grounding.
/// Dumping them into `DuckDuckGo` turns the query into a wall of prompt text and yields junk
/// EXTRACTED links (`http://`, `https://`). Use the subject angle only for those proposes.
#[must_use]
pub fn web_search_query(subject: &str, instructions: &str) -> String {
    let s = subject.trim();
    let i = instructions.trim();
    let i = if instructions_are_corpus_propose(i) {
        ""
    } else {
        i
    };
    let mut q = if i.is_empty() {
        s.to_string()
    } else {
        format!("{s} {i}")
    };
    for u in extract_https_urls(&q) {
        q = q.replace(&u, " ");
    }
    let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
    if q.is_empty() { "technology".into() } else { q }
}

fn instructions_are_corpus_propose(instructions: &str) -> bool {
    let t = instructions.trim();
    t.contains("Corpus grounding:")
        || t.starts_with("Propose one company-page")
        || t.starts_with("Propose one company X")
}

/// X query: first keyword AND (OR of the rest), e.g. `Alpha (Beta OR Gamma)`.
#[must_use]
pub fn x_search_query(brief: &str) -> String {
    let k = search_keywords(brief);
    match k.as_slice() {
        [] => "technology".into(),
        [one] => one.clone(),
        [head, rest @ ..] => format!("{head} ({})", rest.join(" OR ")),
    }
}

/// True when the writer dumped a FAQ / `ResearchPack` essay instead of an X tweet.
#[must_use]
pub fn tweet_body_exploded(raw: &str) -> bool {
    let text = crate::publish::tweet_text_for_api(raw);
    if crate::sources::tweet_thread::x_weighted_len(&text)
        > 2 * crate::sources::tweet_thread::X_CHAR_LIMIT + 2
    {
        return true;
    }
    let nonempty = text.lines().filter(|l| !l.trim().is_empty()).count();
    if nonempty > 8 {
        return true;
    }
    let l = text.to_ascii_lowercase();
    l.contains("based on the information provided")
        || l.contains("based on the provided information")
        || l.contains("what should you do next")
        || l.contains("curated researchpack")
        || l.contains("recommended reading order")
        || text.contains("\n## ")
        || text.starts_with("## ")
        || text.contains("\n### ")
        || text.starts_with("### ")
}

/// Remove essay chrome only if all remaining commentary fits complete tweets.
///
/// # Errors
///
/// Returns an actionable rewrite error instead of clipping prose or inventing a stub.
pub fn coerce_tweet_body(raw: &str, _subject: &str) -> Result<String, String> {
    let scrubbed = strip_essay_chrome(raw);
    let aerated = aerate_tweet_commentary(&scrubbed);
    crate::sources::tweet_thread::layout_x_thread(&aerated).map_err(|e| e.to_string())?;
    Ok(aerated)
}

fn strip_essay_chrome(raw: &str) -> String {
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            out.push(String::new());
            continue;
        }
        if t.starts_with("## ") || t.starts_with("### ") || t == "##" || t == "###" {
            continue;
        }
        let low = t.to_ascii_lowercase();
        if low.contains("based on the information provided")
            || low.contains("based on the provided information")
            || low.contains("what should you do next")
            || low.contains("curated researchpack")
            || low.contains("recommended reading order")
            || low.starts_with("researchpack")
        {
            continue;
        }
        out.push(t.to_string());
    }
    // Collapse runs of blank lines.
    let mut cleaned = Vec::new();
    let mut blank = false;
    for line in out {
        if line.is_empty() {
            if !cleaned.is_empty() && !blank {
                cleaned.push(String::new());
                blank = true;
            }
            continue;
        }
        blank = false;
        cleaned.push(line);
    }
    cleaned.join("\n")
}

/// Blank line between sentence beats when the writer returned one dense line.
#[must_use]
pub fn aerate_tweet_commentary(text: &str) -> String {
    let text = crate::llm::prose::normalize_publication_prose(text);
    let text = join_soft_wrap_lines(text.trim());
    if text.is_empty() || text.contains('\n') {
        return text;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut buf = String::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        buf.push(ch);
        let end_sent = matches!(ch, '.' | '!' | '?');
        let ellipsis = end_sent && chars.get(i + 1) == Some(&'.');
        if end_sent && !ellipsis && chars.get(i + 1) == Some(&' ') {
            let next = chars.get(i + 2).copied();
            if next.is_some_and(|c| c.is_uppercase() || !c.is_ascii()) {
                let beat = buf.trim();
                if !beat.is_empty() {
                    if !out.is_empty() {
                        out.push_str("\n\n");
                    }
                    out.push_str(beat);
                }
                buf.clear();
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    let rest = buf.trim();
    if !rest.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(rest);
    }
    if out.is_empty() { text } else { out }
}

/// Join writer soft wraps (comma / lowercase continuation) on one line; keep real `\n\n` beats.
#[must_use]
pub fn join_soft_wrap_lines(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() || !text.contains('\n') {
        return text.to_owned();
    }
    if text.contains("\n\n") {
        return text
            .split("\n\n")
            .map(join_soft_wrap_single_newlines)
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    join_soft_wrap_single_newlines(text)
}

fn join_soft_wrap_single_newlines(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() <= 1 {
        return lines.first().copied().unwrap_or("").to_string();
    }
    let mut out = String::new();
    for line in lines {
        if !out.is_empty() {
            if soft_wrap_continues_previous(&out, line) {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            } else {
                out.push_str("\n\n");
            }
        }
        out.push_str(line);
    }
    out
}

fn soft_wrap_continues_previous(prev: &str, next: &str) -> bool {
    let prev_trim = prev.trim_end();
    if prev_trim.is_empty() {
        return false;
    }
    let last = prev_trim.chars().last().unwrap();
    if matches!(last, '.' | '!' | '?') {
        return false;
    }
    if matches!(last, ',' | ';' | ':') {
        return true;
    }
    let next_first = next.chars().find(|c| !c.is_whitespace());
    if !next_first.is_some_and(|c| c.is_ascii_lowercase()) {
        return false;
    }
    let prev_word = prev_trim
        .split_whitespace()
        .next_back()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    matches!(
        prev_word.as_str(),
        "a" | "an"
            | "and"
            | "as"
            | "at"
            | "before"
            | "after"
            | "between"
            | "by"
            | "during"
            | "for"
            | "from"
            | "in"
            | "into"
            | "of"
            | "on"
            | "or"
            | "over"
            | "that"
            | "the"
            | "through"
            | "to"
            | "under"
            | "when"
            | "where"
            | "which"
            | "while"
            | "with"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn tweet_ids_monotonic_and_shaped() {
        let dir = TempDir::new().expect("temp");
        let path = dir.path().join("s.db");
        let a = next_tweet_id(&path).expect("a");
        let b = next_tweet_id(&path).expect("b");
        assert!(a.starts_with("TWEET-"));
        assert!(a.contains(&Local::now().format("%Y%m%d").to_string()));
        assert!(a.ends_with("-000001"));
        assert!(b.ends_with("-000002"));
        assert_ne!(a, b);
    }

    #[test]
    fn compose_lists_all_three_including_x() {
        let body = ensure_tweet_cite_line(
            "Builders: the owl spotted a merge.\n",
            Some("https://hotpath.rs/blog/profiling-rust-guide"),
        );
        let cites = vec![
            "https://x.com/ayushagarwal027/status/2087899096606761217".into(),
            "https://hotpath.rs/blog/profiling-rust-guide".into(),
            "https://hotpath.rs/blog/rust-performance-profiling".into(),
        ];
        let out = compose_tweet_message(&body, "TWEET-20260814-000016", &cites);
        assert!(out.contains("Link: 2"), "{out}");
        assert!(out.contains("1. https://x.com/ayushagarwal027/status/2087899096606761217"));
        assert!(out.contains("2. https://hotpath.rs/blog/profiling-rust-guide"));
        assert!(out.contains("3. https://hotpath.rs/blog/rust-performance-profiling"));
        assert!(!out.contains("Cite"));
        assert!(!out.contains("\nX:"));
        assert_eq!(
            quote_tweet_id_from_cites(&cites).as_deref(),
            Some("2087899096606761217")
        );
    }

    #[test]
    fn compose_keeps_one_body_ship_splits_when_over_280() {
        let body = "\
🦉 GitHub Models' retirement feels like a quiet end to a promising experiment.
Sad to see such a tool fade-especially when free alternatives are scarce.

Microsoft Foundry and Copilot?
Not exactly the open-source dream we hoped for.

Builders, keep an eye on migration paths.
The future of AI tools is still in flux.

#AI #GitHub #ModelRetirement

https://blog.dante.company/en/articles/github-models-retirement-migration-2026-07-02";
        let cite =
            "https://blog.dante.company/en/articles/github-models-retirement-migration-2026-07-02";
        let out = compose_tweet_message(body, "TWEET-20260814-000010", &[cite.into()]);
        assert!(!out.contains("1/2"));
        assert!(!out.contains("2/2"));
        assert!(out.contains("Link: 1"));
        let texts = crate::publish::tweet_texts_for_api(&out).expect("valid complete tweets");
        assert_eq!(texts.len(), 2);
        assert!(crate::sources::tweet_thread::fits_x_limit(&texts[0]));
        assert!(crate::sources::tweet_thread::fits_x_limit(&texts[1]));
        assert!(!texts[0].contains("blog.dante.company"));
        assert!(texts[1].contains("#AI"));
        assert!(texts[1].contains(cite));
    }

    #[test]
    fn compose_agentpay_forward_word_split_for_ship() {
        let body = "\
📜 CSPR AgentPay Guard is the firewall before an AI agent pays, HTTP 402 rules, allowlists, and replay protection all in one. 🚀

It's not just about spending limits, it's about securing the whole flow: budget, expiry, audit trails, and even mock local tests with real Casper Testnet proof. 🐚

MVP, not production custody. But if you're building on Casper, this is your guardrail. 🔐

#CSPR #AgentPay #OnChain #AI";
        let cite = "https://alsaecas.dev/projects/cspr-agentpay-guard";
        let out = compose_tweet_message(body, "TWEET-20260822-000062", &[cite.into()]);
        assert!(
            crate::publish::tweet_texts_for_api(&out).is_err(),
            "an impossible complete-sentence partition must require rework"
        );
        assert!(out.contains("alsaecas.dev"), "cite listed in footer: {out}");
    }

    #[test]
    fn ensure_publisher_inserts_link_strips_status() {
        let body = "Hello\n\nhttps://x.com/a/status/1\n\nSources: none";
        let out = ensure_tweet_cite_line(body, Some("https://labs.sogeti.com/a"));
        assert!(out.contains("https://labs.sogeti.com/a"));
        assert!(
            !out.split("Sources:")
                .next()
                .unwrap()
                .contains("x.com/a/status")
        );
        let quoted = ensure_tweet_cite_line(body, None);
        assert!(
            !quoted
                .split("Sources:")
                .next()
                .unwrap()
                .contains("https://x.com")
        );
    }

    #[test]
    fn quote_plus_publisher_first_option_is_body_link() {
        let body = "Crab game looks fun.\n\nhttps://x.com/haipingfu/status/1\n";
        let cites = vec![
            "https://x.com/haipingfu/status/1".into(),
            "https://store.steampowered.com/app/1182480".into(),
        ];
        let out = ensure_tweet_cite_line(body, in_tweet_publisher_url(&cites));
        let head = out.split("Sources:").next().unwrap_or(out.as_str());
        assert!(head.contains("x.com/haipingfu"));
        assert!(!head.contains("https://store.steampowered.com/app/1182480"));
        let composed = compose_tweet_message(&out, "TWEET-20260814-000015", &cites);
        assert!(composed.contains("Link: 1"));
        assert!(composed.contains("1. https://x.com/haipingfu/status/1"));
        assert!(composed.contains("2. https://store.steampowered.com/app/1182480"));
        assert!(!composed.contains("Cite"));
        assert!(crate::publish::tweet_text_for_api(&composed).contains("x.com/haipingfu"));
    }

    #[test]
    fn ensure_replaces_existing_publisher_url() {
        let body = "ITCy is a Linux owl.\n\nhttps://interchouette.net/\n";
        let out =
            ensure_tweet_cite_line(body, Some("https://github.com/Interchouette-ITC/itcy-tui"));
        let head = out.split("Link:").next().unwrap_or(out.as_str());
        assert!(head.contains("https://github.com/Interchouette-ITC/itcy-tui"));
        assert!(!head.contains("https://interchouette.net/"));
        assert_eq!(
            head.lines()
                .filter(|l| l.trim().starts_with("https://"))
                .count(),
            1
        );
    }

    #[test]
    fn ensure_clear_removes_publisher_url() {
        let body = "Hello\n\nhttps://interchouette.net/\n";
        let out = ensure_tweet_cite_line(body, None);
        assert!(!out.contains("https://"));
        assert!(out.contains("Hello"));
    }

    #[test]
    fn change_path_body_matches_link_one() {
        let body = "Builders.\n\nhttps://interchouette.net/";
        let new_url = "https://github.com/Interchouette-ITC/itcy-tui";
        let mut opts = vec![
            "https://interchouette.net/".into(),
            "https://interchouette.net/CV/".into(),
            new_url.into(),
        ];
        crate::sources::draft_url::promote_link_option(&mut opts, new_url);
        let rewritten = ensure_tweet_cite_line(body, Some(new_url));
        let composed = compose_tweet_message(&rewritten, "TWEET-20260813-000002", &opts);
        let api = crate::publish::tweet_text_for_api(&composed);
        assert!(
            api.contains(new_url),
            "shipped text must carry new link: {api}"
        );
        assert!(
            !api.contains("https://interchouette.net/"),
            "old link must leave body: {api}"
        );
        assert!(composed.contains(&format!("1. {new_url}")));
        assert!(composed.contains("Link: 1"));
    }

    #[test]
    fn apply_x_status_url_puts_x_in_tweet_as_link_one() {
        let body = "\
Tweet ID: TWEET-20260814-000016

Optimizer magic.

https://hotpath.rs/blog/profiling-rust-guide

Link: 2
0 = no link. /change_url TWEET-20260814-000016 <0|1|2|3|4|5|url>
1. https://x.com/ayushagarwal027/status/2087899096606761217
2. https://hotpath.rs/blog/profiling-rust-guide
3. https://hotpath.rs/blog/rust-performance-profiling";
        let opts = vec![
            "https://x.com/ayushagarwal027/status/2087899096606761217".into(),
            "https://hotpath.rs/blog/profiling-rust-guide".into(),
            "https://hotpath.rs/blog/rust-performance-profiling".into(),
        ];
        let x = "https://x.com/ayushagarwal027/status/2087899096606761217";
        let (out, options) =
            apply_change_tweet_url("TWEET-20260814-000016", body, &opts, x).expect("apply");
        assert!(out.contains(&format!("1. {x}")));
        assert!(out.contains("2. https://hotpath.rs/blog/profiling-rust-guide"));
        assert!(out.contains("3. https://hotpath.rs/blog/rust-performance-profiling"));
        assert!(out.contains("Link: 1"));
        assert_eq!(options[0], x);
        assert!(crate::publish::tweet_text_for_api(&out).contains(x));
        assert!(!crate::publish::tweet_text_for_api(&out).contains("hotpath.rs"));
        assert_eq!(
            quote_tweet_id_from_cites(&options).as_deref(),
            Some("2087899096606761217")
        );
    }

    #[test]
    fn apply_index_promotes_choice_to_link_one() {
        let body = "Hello\n\nhttps://hotpath.rs/blog/profiling-rust-guide\n";
        let opts = vec![
            "https://x.com/a/status/1".into(),
            "https://hotpath.rs/blog/profiling-rust-guide".into(),
            "https://hotpath.rs/blog/rust-performance-profiling".into(),
        ];
        let (out, options) = apply_change_tweet_url("TWEET-1", body, &opts, "3").expect("apply");
        assert!(out.contains("Link: 1"));
        assert_eq!(
            options[0],
            "https://hotpath.rs/blog/rust-performance-profiling"
        );
        assert!(out.contains("1. https://hotpath.rs/blog/rust-performance-profiling"));
        assert!(
            crate::publish::tweet_text_for_api(&out)
                .contains("https://hotpath.rs/blog/rust-performance-profiling")
        );
    }

    #[test]
    fn apply_zero_clears_link_keeps_all_options() {
        let body = "Hello\n\nhttps://hotpath.rs/blog/a\n";
        let opts = vec![
            "https://x.com/a/status/9".into(),
            "https://hotpath.rs/blog/a".into(),
            "https://hotpath.rs/blog/b".into(),
        ];
        let (out, options) = apply_change_tweet_url("TWEET-1", body, &opts, "0").expect("clear");
        assert!(out.contains("Link: 0"));
        assert!(out.contains("1. https://x.com/a/status/9"));
        assert!(out.contains("2. https://hotpath.rs/blog/a"));
        assert_eq!(options, opts);
        assert!(!crate::publish::tweet_text_for_api(&out).contains("https://"));
    }

    #[test]
    fn apply_custom_https_sets_cite_and_footer_command() {
        let body = "Hello\n\nhttps://mcp.interchouette.net\n";
        let opts = vec!["https://mcp.interchouette.net".into()];
        let url = "https://www.spronta.com/blog/state-of-webmcp-july-2026";
        let (out, options) = apply_change_tweet_url("TWEET-1", body, &opts, url).expect("apply");
        assert_eq!(options[0], url);
        assert!(out.contains(url));
        assert!(out.contains("/change_url TWEET-1"));
        assert!(!out.contains("/change_tweet_url"));
    }

    #[test]
    fn apply_index_one_puts_x_in_body() {
        let body = "Hello\n\nhttps://hotpath.rs/blog/a\n";
        let opts = vec![
            "https://x.com/a/status/9".into(),
            "https://hotpath.rs/blog/a".into(),
        ];
        let (out, options) = apply_change_tweet_url("TWEET-1", body, &opts, "1").expect("x");
        assert!(out.contains("Link: 1"));
        assert_eq!(options[0], "https://x.com/a/status/9");
        assert!(crate::publish::tweet_text_for_api(&out).contains("x.com/a/status/9"));
        assert!(!crate::publish::tweet_text_for_api(&out).contains("hotpath.rs"));
    }

    #[test]
    fn two_urls_cite_keyword_wins_over_bare_https() {
        let brief = "see https://labs.sogeti.com/other-article and cite https://x.com/jayzhoupro/status/2133413662752948541";
        assert_eq!(
            extract_brief_cite(brief).as_deref(),
            Some("https://x.com/jayzhoupro/status/2133413662752948541"),
            "cite URL must win when a bare https appears first"
        );
        let (s, i) = crate::slack::commands::parse_draft_about_args(brief);
        let composed = crate::slack::commands::compose_operator_brief(&s, &i);
        assert_eq!(
            extract_brief_cite(&composed).as_deref(),
            Some("https://x.com/jayzhoupro/status/2133413662752948541"),
            "parsed brief must keep the cite URL, not the earlier bare https: {composed}"
        );
    }

    #[test]
    fn http_cite_is_rejected() {
        assert_eq!(
            extract_brief_cite("owl merge, cite http://labs.sogeti.com/hidden-cost"),
            None,
            "http:// must not become a cite"
        );
        assert!(draft_about_missing_operator_source(
            "owl merge, cite http://labs.sogeti.com/hidden-cost"
        ));
    }

    #[test]
    fn leftover_slack_markup_is_not_a_cite() {
        assert_eq!(
            extract_brief_cite("owl <https://labs.sogeti.com/hidden-cost|sogeti>"),
            None,
            "unparsed Slack markup must not be treated as a cite"
        );
    }

    #[test]
    fn junk_only_https_is_missing_operator_source() {
        assert!(
            draft_about_missing_operator_source("rtk-ai CEO https://spreadprivacy.com/"),
            "junk-only https must refuse rather than SERP-invent a cite"
        );
        assert!(
            draft_about_missing_operator_source("owl <http://labs.sogeti.com/hidden-cost|sogeti>"),
            "leftover http Slack markup must refuse"
        );
        assert!(
            !draft_about_missing_operator_source(
                "owl merge, cite http://old.example http:// keep https://labs.sogeti.com/hidden-cost"
            ),
            "an allowed https cite must still win when a stray http:// is also present"
        );
        assert!(
            !draft_about_missing_operator_source("rtk-ai CEO, find news"),
            "a brief with no URL may still use SERP"
        );
    }

    #[test]
    fn urls_lack_reliable_source_rejects_empty_and_junk() {
        assert!(
            urls_lack_reliable_source(&[]),
            "no links means no reliable source"
        );
        assert!(urls_lack_reliable_source(&[
            "https://spreadprivacy.com/".into()
        ]));
        assert!(!urls_lack_reliable_source(&[
            "https://labs.sogeti.com/hidden-cost".into()
        ]));
        assert_eq!(
            reliable_operator_or_fallback_url(
                "owl merge, cite https://labs.sogeti.com/hidden-cost",
                &["https://spreadprivacy.com/".into()]
            )
            .as_deref(),
            Some("https://labs.sogeti.com/hidden-cost"),
            "operator cite must beat a junk fallback"
        );
    }

    #[test]
    fn fallback_spreadprivacy_is_rejected() {
        assert_eq!(
            reliable_operator_or_fallback_url(
                "rtk-ai CEO, find news",
                &["https://spreadprivacy.com/".into()]
            ),
            None,
            "DuckDuckGo spreadprivacy.com must not become the draft source"
        );
        assert_eq!(
            reliable_operator_or_fallback_url(
                "rtk-ai CEO, find news",
                &[
                    "https://spreadprivacy.com/".into(),
                    "https://labs.sogeti.com/hidden-cost".into()
                ]
            )
            .as_deref(),
            Some("https://labs.sogeti.com/hidden-cost")
        );
    }

    #[test]
    fn extract_brief_cite_prefers_marked_cite_over_earlier_url() {
        let brief = "the `anthropic` crate on https://crates.io/ was a community SDK until today. \
            0.0.9 is marked deprecated the name transferred, cite https://x.com/jayzhoupro/status/2133413662752948541";
        assert_eq!(
            extract_brief_cite(brief).as_deref(),
            Some("https://x.com/jayzhoupro/status/2133413662752948541")
        );
        let marked_second = "see https://www.theverge.com/news/1/a and source: https://www.infoworld.com/article/2/b.html";
        assert_eq!(
            extract_brief_cite(marked_second).as_deref(),
            Some("https://www.infoworld.com/article/2/b.html")
        );
    }

    #[test]
    fn extract_brief_cite_from_instructions_url() {
        let u = extract_brief_cite(
            "Casper vs RWA and x402 payments, quote this and comment https://x.com/Casper_Network/status/2088223231035551912",
        );
        assert_eq!(
            u.as_deref(),
            Some("https://x.com/Casper_Network/status/2088223231035551912")
        );
        let still = extract_brief_cite(
            "Casper vs RWA, quote this Prefer cite: https://x.com/Casper_Network/status/2088223231035551912",
        );
        assert_eq!(
            still.as_deref(),
            Some("https://x.com/Casper_Network/status/2088223231035551912")
        );
        assert_eq!(
            search_keywords(
                "Casper vs RWA and x402 payments, quote this and comment https://x.com/a/status/1"
            ),
            vec!["Casper", "x402", "RWA", "payments"]
        );
        assert_eq!(
            web_search_query(
                "Casper vs RWA and x402 payments, quote this and comment",
                "https://x.com/a/status/1"
            ),
            "Casper vs RWA and x402 payments, quote this and comment"
        );
        let scylla = "ScyllaDB Rustlang driver for ScyllaDB Alternator that achieves ~58% higher throughput than the AWS SDK driver";
        assert_eq!(web_search_query(scylla, ""), scylla);
        assert_ne!(web_search_query(scylla, ""), "ScyllaDB");
        let (s, i) = crate::slack::commands::parse_draft_about_args(scylla);
        assert_eq!(i.len(), 0);
        assert_eq!(web_search_query(&s, &i), scylla);
        let (s2, i2) = crate::slack::commands::parse_draft_about_args("rtk-ai CEO, find news");
        assert_eq!(web_search_query(&s2, &i2), "rtk-ai CEO find news");
        assert_eq!(
            x_search_query(
                "Casper vs RWA and x402 payments, quote this and comment https://x.com/a/status/1"
            ),
            "Casper (x402 OR RWA OR payments)"
        );
        // Marketing lede: capitalized topic wins over leading filler (item 36 failure mode).
        let lede_keys = search_keywords(
            "A clear-headed look at what's still missing from Rust error handling, and a crate exploring a solution.",
        );
        assert_eq!(
            lede_keys.first().map(String::as_str),
            Some("Rust"),
            "salient topic first, not clear/headed/look: {lede_keys:?}"
        );
        assert_eq!(
            x_search_query(
                "A clear-headed look at what's still missing from Rust error handling, and a crate exploring a solution."
            )
            .split_whitespace()
            .next(),
            Some("Rust")
        );
        // DRAFT-20260831-000137: propose boilerplate must not pollute SERP.
        let propose = "Propose one company-page LinkedIn post from corpus memory on this subject. \
Stay on this subject. Do not invent a different story. \
Use corpus_search for voice/history. Use web_search / browse_url only to support this subject \
and find an on-topic publisher cite when useful.\n\n\
Corpus grounding:\ncontext quality: with the right context, agents retry less.";
        assert_eq!(
            web_search_query("agentic coding 2026 practical guide big", propose),
            "agentic coding 2026 practical guide big"
        );
        assert!(
            !web_search_query("agentic coding 2026 practical guide big", propose)
                .contains("Propose")
        );
    }

    #[test]
    fn exploded_researchpack_dump_is_rejected() {
        assert!(tweet_body_exploded(
            "Based on the provided information, here’s a **curated ResearchPack** focusing on x402.\n\n\
### ResearchPack: x402\n\n\
#### 1. Protocol\n\n\
Recommended reading order next.\n"
        ));
        assert!(!tweet_body_exploded(
            "Agents still cannot pay. Casper’s x402 bet is the part worth quoting.\n"
        ));
    }

    #[test]
    fn tweet_body_exploded_by_length_and_line_count() {
        let long = "word ".repeat(120);
        assert!(tweet_body_exploded(&long), "over 500 chars");
        let many_lines = (0..10)
            .map(|i| format!("beat {i} here"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(tweet_body_exploded(&many_lines), "over 8 nonempty lines");
        let short = "Hook beat. 🤖\n\nAngle beat. 🦉\n\nWink beat. 🦀\n\n#AI #Rust";
        assert!(!tweet_body_exploded(short));
    }

    #[test]
    fn coerce_tweet_body_strips_faq_and_keeps_short_beats() {
        let essay = "Based on the information provided, here is a guide.\n\n\
## ResearchPack\n\n\
Amp by Sourcegraph runs on your repo. 🤖\n\n\
It is more agent than autocomplete. 🦉\n\n\
Builders should watch the independence move. 🚀\n\n\
What should you do next? Read more.";
        let out = coerce_tweet_body(essay, "Amp Sourcegraph agent").expect("short complete prose");
        assert!(!out.to_ascii_lowercase().contains("researchpack"), "{out}");
        assert!(
            !out.to_ascii_lowercase().contains("what should you do next"),
            "{out}"
        );
        assert!(!tweet_body_exploded(&out), "{out}");
        assert!(
            out.contains("Amp") || out.contains("Sourcegraph") || out.contains("agent"),
            "{out}"
        );
    }

    #[test]
    fn coerce_tweet_body_refuses_empty_instead_of_inventing_stub() {
        let out = coerce_tweet_body(
            "## Only a heading\n\nBased on the information provided",
            "Amp by Sourcegraph",
        );
        assert!(out.is_err());
    }

    #[test]
    fn join_soft_wrap_merges_comma_continuation() {
        let raw = "It adds support for GitHub Flavored Markdown,\nsmart punctuation, and more.\n\n🦀 Built in Rust.";
        let out = join_soft_wrap_lines(raw);
        assert!(
            out.contains("GitHub Flavored Markdown, smart punctuation"),
            "{out}"
        );
        assert!(!out.contains("Markdown,\nsmart"), "{out}");
        assert!(out.contains("\n\n🦀"), "{out}");
    }

    #[test]
    fn aerates_dense_one_liner_into_blank_separated_beats() {
        let out = aerate_tweet_commentary("Hello! I’m ITCy. Let’s build something fun.");
        assert_eq!(out, "Hello!\n\nI’m ITCy.\n\nLet’s build something fun.");
        let already = "Hello!\n\nI’m ITCy.";
        assert_eq!(aerate_tweet_commentary(already), already);
    }

    #[test]
    fn aerate_tweet_commentary_never_emits_emoji_dot_glue() {
        let out = aerate_tweet_commentary(
            "Hello! I’m ITCy. Rust ships fast. Builders notice when compile graphs shrink.",
        );
        assert!(
            !out.contains("🦀.") && !out.contains("🦉."),
            "tweet aeration must not inject emoji-before-period glue: {out:?}"
        );
    }

    #[test]
    fn strip_own_handle_keeps_other_handle_then_emoji() {
        // Regression: `@Cloudflare: 🦉…` : byte 13 sits inside the owl emoji when naively
        // splitting at `Interchouette`.len() (13). Must not panic; must keep the line.
        let raw = "@Cloudflare: 🦉 Obscura is 70MB and stealthy.";
        let out = strip_own_x_handle(raw);
        assert!(out.contains("@Cloudflare"), "{out}");
        assert!(out.contains("🦉"), "{out}");
        assert!(out.contains("Obscura"), "{out}");
        let own = strip_own_x_handle("@Interchouette: keep the rest 🦀");
        assert_eq!(own, "keep the rest 🦀");
    }

    #[test]
    fn operator_https_urls_dedupes_and_keeps_order() {
        let brief = "cite https://x.com/a/status/1 and promote https://github.com/Interchouette-ITC/evaluator also https://x.com/a/status/1";
        let urls = operator_https_urls(brief);
        assert_eq!(urls.len(), 2);
        assert!(urls[0].contains("x.com/a/status/1"));
        assert!(urls[1].contains("github.com/Interchouette-ITC/evaluator"));
    }

    #[test]
    fn ensure_operator_https_injects_missing_github_keeps_x() {
        let body = "Magecart still lives.\n\n#Security\n\nhttps://x.com/arnaudmerigeau/status/2090774291897786849\n";
        let x = "https://x.com/arnaudmerigeau/status/2090774291897786849";
        let gh = "https://github.com/Interchouette-ITC/evaluator";
        let out = ensure_operator_https_lines(body, &[x.into(), gh.into()], Some(x));
        assert!(out.contains(gh), "{out}");
        assert!(out.contains(x), "{out}");
        let https: Vec<_> = out
            .lines()
            .filter(|l| l.trim().starts_with("https://"))
            .map(str::trim)
            .collect();
        assert_eq!(https.last().copied(), Some(x));
    }

    #[test]
    fn strip_brand_org_at_handles_replaces_slug() {
        let out = strip_brand_org_at_handles("Evaluator from @Interchouette-ITC helps.");
        assert!(!out.contains("@Interchouette-ITC"));
        assert!(out.contains("Interchouette"));
    }

    #[test]
    fn malformed_hashtags_are_fixed_without_changing_urls_or_mentions() {
        let text = "Hello @opencode\n\n#Rust #@opencode (#@other)\nhttps://example.com/#@anchor";
        let expected = "Hello @opencode\n\n#Rust #opencode (#other)\nhttps://example.com/#@anchor";
        assert_eq!(normalize_malformed_hashtags(text), expected);
        let composed = compose_tweet_message(text, "TWEET-1", &[]);
        assert!(composed.contains(expected), "{composed}");
    }
}

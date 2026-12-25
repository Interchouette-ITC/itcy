// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! Social media handle registry loaded from `backend/handles.toml`.
//!
//! The index is loaded once at startup and queried via the `lookup_handles`
//! LLM tool. The full file is never injected into a prompt; only matching
//! rows are returned to the model as a tool result.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use thiserror::Error;

const DEFAULT_REL: &str = "handles.toml";

/// One known entity with its social handles.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HandleEntry {
    /// Canonical entity name used for lookup.
    pub name: String,
    /// `LinkedIn` company/profile handle (e.g. `@interchouette-itc`). Optional.
    #[serde(default)]
    pub linkedin: String,
    /// X / Twitter handle (e.g. `@Interchouette`). Optional.
    #[serde(default)]
    pub x: String,
    /// Canonical `LinkedIn` URL for this entry (clickable in `handles.toml`).
    #[serde(default)]
    pub linkedin_url: String,
    /// Canonical X URL for this entry (clickable in `handles.toml`).
    #[serde(default)]
    pub x_url: String,
}

#[derive(Debug, Deserialize)]
struct HandlesFile {
    #[serde(default)]
    handle: Vec<HandleEntry>,
}

/// Load / resolve errors for the handles file.
#[derive(Debug, Error)]
pub enum HandlesError {
    #[error("handles: {0}")]
    Io(#[from] std::io::Error),
    #[error("handles parse: {0}")]
    Parse(#[from] toml::de::Error),
}

/// In-memory handle registry. Searched by case-insensitive substring on `name`.
#[derive(Debug, Clone, Default)]
pub struct HandlesIndex {
    entries: Vec<HandleEntry>,
}

impl HandlesIndex {
    /// Search by case-insensitive substring match on `name`. Returns up to 5 matches.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&HandleEntry> {
        let q = query.to_lowercase();
        self.entries
            .iter()
            .filter(|e| e.name.to_lowercase().contains(q.as_str()))
            .take(5)
            .collect()
    }

    /// Number of entries in the index.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when the index is empty (file missing or empty).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Best registry hit for an operator brief (name, profile URL, or `@handle`).
    ///
    /// Deterministic, not model-dependent. Order: profile URLs, bare `@` tokens, plain
    /// names in the brief, then article publisher host. Names beat publisher host so a
    /// subject about Cursor on an `InfoWorld` URL resolves to Cursor, not the publisher.
    #[must_use]
    pub fn primary_from_brief(&self, brief: &str) -> Option<&HandleEntry> {
        if brief.trim().is_empty() || self.entries.is_empty() {
            return None;
        }
        if let Some(hit) = self.hit_from_urls(brief) {
            return Some(hit);
        }
        if let Some(hit) = self.hit_from_at_handles(brief) {
            return Some(hit);
        }
        if let Some(hit) = self.hit_from_names(brief) {
            return Some(hit);
        }
        self.hit_from_publisher_host(brief)
    }

    fn hit_from_urls(&self, brief: &str) -> Option<&HandleEntry> {
        for url in crate::sources::url_hygiene::extract_https_urls(brief) {
            let norm = normalize_profile_url(&url);
            for entry in &self.entries {
                if !entry.linkedin_url.is_empty()
                    && normalize_profile_url(&entry.linkedin_url) == norm
                {
                    return Some(entry);
                }
                if !entry.x_url.is_empty() && normalize_profile_url(&entry.x_url) == norm {
                    return Some(entry);
                }
            }
            if let Some(slug) = linkedin_slug_from_url(&url) {
                let needle = format!("@{slug}");
                for entry in &self.entries {
                    if entry.linkedin.eq_ignore_ascii_case(&needle) {
                        return Some(entry);
                    }
                }
            }
            if let Some(slug) = x_slug_from_url(&url) {
                let needle = format!("@{slug}");
                for entry in &self.entries {
                    if entry.x.eq_ignore_ascii_case(&needle) {
                        return Some(entry);
                    }
                }
            }
        }
        None
    }

    fn hit_from_publisher_host(&self, brief: &str) -> Option<&HandleEntry> {
        for url in crate::sources::url_hygiene::extract_https_urls(brief) {
            let Some(host_label) = publisher_host_label(&url) else {
                continue;
            };
            for entry in &self.entries {
                if publisher_name_matches_host(&entry.name, &host_label) {
                    return Some(entry);
                }
            }
        }
        None
    }

    fn hit_from_at_handles(&self, brief: &str) -> Option<&HandleEntry> {
        for at in extract_at_handles(brief) {
            for entry in &self.entries {
                if (!entry.linkedin.is_empty() && entry.linkedin.eq_ignore_ascii_case(&at))
                    || (!entry.x.is_empty() && entry.x.eq_ignore_ascii_case(&at))
                {
                    return Some(entry);
                }
            }
        }
        None
    }

    fn hit_from_names(&self, brief: &str) -> Option<&HandleEntry> {
        // Longer names win; same length → earlier mention in the brief (topic before aside).
        let mut best: Option<(&HandleEntry, usize, usize)> = None;
        for entry in &self.entries {
            let name = entry.name.trim();
            if name.len() < 3 {
                continue;
            }
            let Some((start, _)) = find_phrase_outside_url(brief, name) else {
                continue;
            };
            let score = name.len();
            let better = match best {
                None => true,
                Some((_, s, pos)) => score > s || (score == s && start < pos),
            };
            if better {
                best = Some((entry, score, start));
            }
        }
        best.map(|(e, _, _)| e)
    }
}

/// Candidate paths searched in order (mirrors `live_sites.rs` pattern).
#[must_use]
pub fn handles_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        out.push(cwd.join(DEFAULT_REL));
        out.push(cwd.join("backend").join(DEFAULT_REL));
        out.push(cwd.join("../backend").join(DEFAULT_REL));
    }
    out.push(crate::paths::product_join("backend/handles.toml"));
    out
}

/// First existing path among [`handles_candidates`].
#[must_use]
pub fn resolve_handles_path() -> Option<PathBuf> {
    handles_candidates().into_iter().find(|p| p.is_file())
}

/// Load the handle registry. Returns an empty index when the file is not found.
///
/// Prefer passing [`ItcyTools::handles_index`] at runtime when tools are wired
/// (includes `/handle_add` hot reload without restart).
///
/// # Errors
///
/// Returns [`HandlesError`] when the file exists but cannot be read or parsed.
pub fn load_handles() -> Result<HandlesIndex, HandlesError> {
    let Some(path) = resolve_handles_path() else {
        return Ok(HandlesIndex::default());
    };
    load_handles_from(&path)
}

/// Load from an explicit path (tests).
///
/// # Errors
///
/// Returns [`HandlesError`] on IO or TOML parse failure.
pub fn load_handles_from(path: &Path) -> Result<HandlesIndex, HandlesError> {
    let text = std::fs::read_to_string(path)?;
    let parsed: HandlesFile = toml::from_str(&text)?;
    let entries = parsed
        .handle
        .into_iter()
        .filter(|e| !e.name.trim().is_empty())
        .map(|e| HandleEntry {
            name: e.name.trim().to_string(),
            linkedin: e.linkedin.trim().to_string(),
            x: e.x.trim().to_string(),
            linkedin_url: e.linkedin_url.trim().to_string(),
            x_url: e.x_url.trim().to_string(),
        })
        .collect();
    Ok(HandlesIndex { entries })
}

/// Result of `/handle_add` after parse + optional file append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleAddOutcome {
    /// New row appended to `handles.toml` and memory.
    Added(HandleEntry),
    /// Same name or profile URL already in the registry (no duplicate append).
    AlreadyPresent(HandleEntry),
    /// Same **name** already in the registry and explicit values differed: the
    /// stored row was corrected in `handles.toml` and memory.
    Updated {
        /// Row before the correction.
        before: HandleEntry,
        /// Row after the correction.
        after: HandleEntry,
    },
}

impl HandlesIndex {
    /// Append or replace by identity (name / `LinkedIn` URL / X URL).
    pub fn upsert_entry(&mut self, entry: HandleEntry) {
        if let Some(i) = self.duplicate_index(&entry) {
            merge_missing_fields(&mut self.entries[i], &entry);
            return;
        }
        self.entries.push(entry);
    }

    fn duplicate_index(&self, entry: &HandleEntry) -> Option<usize> {
        self.entries.iter().position(|e| entries_match(e, entry))
    }

    /// Existing row that matches name or profile URL, if any.
    #[must_use]
    pub fn find_duplicate(&self, entry: &HandleEntry) -> Option<&HandleEntry> {
        self.duplicate_index(entry).map(|i| &self.entries[i])
    }
}

fn entries_match(a: &HandleEntry, b: &HandleEntry) -> bool {
    if !a.name.is_empty() && !b.name.is_empty() && a.name.eq_ignore_ascii_case(&b.name) {
        return true;
    }
    if !a.linkedin_url.is_empty()
        && !b.linkedin_url.is_empty()
        && normalize_profile_url(&a.linkedin_url) == normalize_profile_url(&b.linkedin_url)
    {
        return true;
    }
    if !a.x_url.is_empty()
        && !b.x_url.is_empty()
        && normalize_profile_url(&a.x_url) == normalize_profile_url(&b.x_url)
    {
        return true;
    }
    false
}

fn merge_missing_fields(dst: &mut HandleEntry, src: &HandleEntry) {
    if dst.linkedin.is_empty() && !src.linkedin.is_empty() {
        dst.linkedin.clone_from(&src.linkedin);
    }
    if dst.x.is_empty() && !src.x.is_empty() {
        dst.x.clone_from(&src.x);
    }
    if dst.linkedin_url.is_empty() && !src.linkedin_url.is_empty() {
        dst.linkedin_url.clone_from(&src.linkedin_url);
    }
    if dst.x_url.is_empty() && !src.x_url.is_empty() {
        dst.x_url.clone_from(&src.x_url);
    }
}

fn normalize_profile_url(url: &str) -> String {
    let u = crate::sources::url_hygiene::scrub_https_url(url).to_ascii_lowercase();
    u.trim_end_matches('/').to_string()
}

/// First label of a publisher article host (`infoworld.com` -> `infoworld`).
/// Skips social/profile hosts handled by [`HandlesIndex::hit_from_urls`].
fn publisher_host_label(url: &str) -> Option<String> {
    let low = url.trim().to_ascii_lowercase();
    let rest = low
        .strip_prefix("https://")
        .or_else(|| low.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.split('@').next_back().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host);
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host.contains("linkedin.com")
        || host.contains("lnkd.in")
        || host == "x.com"
        || host == "twitter.com"
        || host == "t.co"
    {
        return None;
    }
    let label = host.split('.').next()?.trim();
    if label.len() < 3 {
        return None;
    }
    Some(label.to_string())
}

fn normalized_publisher_name_key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn publisher_name_matches_host(name: &str, host_label: &str) -> bool {
    let name_key = normalized_publisher_name_key(name);
    if name_key.len() < 3 {
        return false;
    }
    name_key == host_label || name_key.starts_with(host_label) || host_label.starts_with(&name_key)
}

fn linkedin_url_is_personal(url: &str) -> bool {
    url.to_ascii_lowercase().contains("/in/")
}

fn linkedin_slug_from_url(url: &str) -> Option<String> {
    let low = url.to_ascii_lowercase();
    for marker in ["/in/", "/company/"] {
        if let Some(i) = low.find(marker) {
            let rest = &url[i + marker.len()..];
            let slug = rest.split(['/', '?', '#', '&']).next().unwrap_or("").trim();
            if !slug.is_empty() {
                return Some(slug.to_ascii_lowercase());
            }
        }
    }
    None
}

fn x_slug_from_url(url: &str) -> Option<String> {
    let low = url.to_ascii_lowercase();
    for host in [
        "https://x.com/",
        "https://twitter.com/",
        "http://x.com/",
        "http://twitter.com/",
    ] {
        if let Some(rest) = low.strip_prefix(host) {
            let slug = rest.split(['/', '?', '#', '&']).next().unwrap_or("").trim();
            if !slug.is_empty()
                && !matches!(
                    slug,
                    "i" | "home" | "explore" | "search" | "intent" | "share" | "hashtag"
                )
            {
                return Some(slug.to_string());
            }
        }
    }
    None
}

fn extract_at_handles(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            if i > start + 1 {
                let at = trim_glued_site_suffix(&text[start..i]);
                if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&at)) {
                    out.push(at);
                }
            }
            continue;
        }
        i += 1;
    }
    out
}

/// `@nikomatsakislinkedin` (glued before `.com`) → `@nikomatsakis`.
fn trim_glued_site_suffix(at: &str) -> String {
    let body = at.trim_start_matches('@');
    let lower = body.to_ascii_lowercase();
    for suffix in ["linkedin", "twitter"] {
        if let Some(prefix) = lower.strip_suffix(suffix)
            && prefix.len() >= 2
        {
            return format!("@{}", &body[..prefix.len()]);
        }
    }
    at.to_string()
}

/// Parse operator free text into a [`HandleEntry`] (name + URLs / `@handles`).
///
/// Requires the **last two** whitespace tokens to each start with `@` or `https://`.
/// Bare slug pairs (e.g. `rust-bytes-weekly rustaceans_rs`) are a noop error.
///
/// # Errors
///
/// Returns a short operator message when nothing usable is present or the gate fails.
pub fn parse_handle_add(raw: &str) -> Result<HandleEntry, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("usage: /handle_add <name> <@linkedin|url> <@x|url>".into());
    }
    refuse_unless_last_two_are_handles(raw)?;
    let urls = crate::sources::url_hygiene::extract_https_urls(raw);
    let ats = extract_at_handles(raw);
    let mut linkedin = String::new();
    let mut linkedin_url = String::new();
    let mut x = String::new();
    let mut x_url = String::new();
    for url in &urls {
        let scrubbed = crate::sources::url_hygiene::scrub_https_url(url);
        if linkedin_slug_from_url(&scrubbed).is_some() {
            if let Some(slug) = linkedin_slug_from_url(&scrubbed) {
                linkedin = format!("@{slug}");
                linkedin_url = scrubbed;
            }
            continue;
        }
        if let Some(slug) = x_slug_from_url(&scrubbed) {
            x = format!("@{slug}");
            x_url = scrubbed;
        }
    }
    for at in &ats {
        let at_norm = if at.starts_with('@') {
            at.clone()
        } else {
            format!("@{at}")
        };
        if !linkedin.is_empty() && !linkedin.eq_ignore_ascii_case(&at_norm) && x.is_empty() {
            x = at_norm;
            x_url = format!("https://x.com/{}", x.trim_start_matches('@'));
            continue;
        }
        if linkedin.is_empty() && x.is_empty() {
            x = at_norm;
            x_url = format!("https://x.com/{}", x.trim_start_matches('@'));
            continue;
        }
        if linkedin.is_empty() {
            linkedin = at_norm;
            linkedin_url = format!(
                "https://www.linkedin.com/company/{}/",
                linkedin.trim_start_matches('@')
            );
        }
    }
    // Prefer last two @handles as LinkedIn then X when both are bare @handles.
    let tokens = trailing_handle_tokens(raw);
    if tokens.len() >= 2 {
        let a = &tokens[tokens.len() - 2];
        let b = &tokens[tokens.len() - 1];
        if a.starts_with('@') && b.starts_with('@') {
            linkedin.clone_from(a);
            linkedin_url = format!(
                "https://www.linkedin.com/company/{}/",
                a.trim_start_matches('@')
            );
            x.clone_from(b);
            x_url = format!("https://x.com/{}", b.trim_start_matches('@'));
        }
    }
    let name = strip_urls_and_ats(raw).trim().to_string();
    let name = if name.is_empty() {
        humanize_from_entry(&linkedin, &x, &linkedin_url)
    } else {
        name
    };
    if name.is_empty() && linkedin.is_empty() && x.is_empty() {
        return Err("usage: /handle_add <name> <@linkedin|url> <@x|url>".into());
    }
    if name.is_empty() {
        return Err("could not derive a display name; pass a name before the URL/@".into());
    }
    Ok(sanitize_handle_entry(HandleEntry {
        name,
        linkedin,
        x,
        linkedin_url,
        x_url,
    }))
}

/// Strip Slack markdown `*` from names and handle slugs (operator typo on `/handle_add`).
fn sanitize_handle_entry(mut entry: HandleEntry) -> HandleEntry {
    entry.name = strip_markdown_stars(&entry.name);
    entry.linkedin = normalize_at_handle(&entry.linkedin);
    entry.x = normalize_at_handle(&entry.x);
    if !entry.linkedin_url.is_empty() {
        entry.linkedin_url = sanitize_profile_url(&entry.linkedin_url);
    }
    if !entry.x_url.is_empty() {
        entry.x_url = sanitize_profile_url(&entry.x_url);
    }
    if entry.linkedin.is_empty()
        && let Some(slug) = linkedin_slug_from_url(&entry.linkedin_url)
    {
        entry.linkedin = format!("@{slug}");
    }
    if entry.x.is_empty()
        && let Some(slug) = x_slug_from_url(&entry.x_url)
    {
        entry.x = format!("@{slug}");
    }
    entry
}

fn strip_markdown_stars(s: &str) -> String {
    s.split_whitespace()
        .map(|w| w.trim_matches('*'))
        .filter(|w| !w.is_empty() && !w.starts_with('@'))
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_at_handle(raw: &str) -> String {
    let body = raw.trim().trim_start_matches('@').trim_matches('*').trim();
    if body.is_empty() {
        return String::new();
    }
    format!("@{body}")
}

fn sanitize_profile_url(url: &str) -> String {
    let scrubbed = crate::sources::url_hygiene::scrub_https_url(url);
    if let Some(slug) = linkedin_slug_from_url(&scrubbed) {
        let slug = slug.trim_matches('*');
        // Keep personal profiles on `/in/`; only bare `@handles` default to `/company/`.
        let kind = if linkedin_url_is_personal(&scrubbed) {
            "in"
        } else {
            "company"
        };
        return format!("https://www.linkedin.com/{kind}/{slug}/");
    }
    if let Some(slug) = x_slug_from_url(&scrubbed) {
        let slug = slug.trim_matches('*');
        return format!("https://x.com/{slug}");
    }
    scrubbed.replace('*', "")
}

/// Last two tokens must each be `@handle` or `https://…` (else noop).
fn refuse_unless_last_two_are_handles(raw: &str) -> Result<(), String> {
    let tokens = trailing_handle_tokens(raw);
    if tokens.len() < 2 {
        return Err("noop: need two trailing @handles or https URLs \
(usage: /handle_add <name> <@linkedin|url> <@x|url>)"
            .into());
    }
    let a = &tokens[tokens.len() - 2];
    let b = &tokens[tokens.len() - 1];
    if !token_is_handle_spec(a) || !token_is_handle_spec(b) {
        return Err("noop: last two words must be @handles or https:// URLs \
(got bare slugs — not added)"
            .into());
    }
    Ok(())
}

fn trailing_handle_tokens(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .map(|t| t.trim_matches(|c| matches!(c, '*' | '_' | '`' | ',' | ';')))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn token_is_handle_spec(tok: &str) -> bool {
    let t = tok.trim();
    t.starts_with('@') || t.starts_with("https://") || t.starts_with("http://")
}

fn strip_urls_and_ats(raw: &str) -> String {
    let mut s = raw.to_string();
    for url in crate::sources::url_hygiene::extract_https_urls(raw) {
        s = s.replace(&url, " ");
        let with_slash = format!("{url}/");
        s = s.replace(&with_slash, " ");
    }
    for at in extract_at_handles(raw) {
        s = s.replace(&at, " ");
    }
    s.split_whitespace()
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .collect::<Vec<_>>()
        .join(" ")
}

fn humanize_from_entry(linkedin: &str, x: &str, linkedin_url: &str) -> String {
    if let Some(slug) = linkedin_slug_from_url(linkedin_url) {
        return humanize_slug(&slug);
    }
    let from_li = linkedin.trim_start_matches('@');
    if !from_li.is_empty() {
        return humanize_slug(from_li);
    }
    let from_x = x.trim_start_matches('@');
    if !from_x.is_empty() {
        return humanize_slug(from_x);
    }
    String::new()
}

fn humanize_slug(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|p| !p.is_empty() && !p.chars().all(|c| c.is_ascii_digit()))
        .map(|p| {
            let mut chars = p.chars();
            chars.next().map_or_else(String::new, |c| {
                let mut out = c.to_uppercase().collect::<String>();
                out.push_str(&chars.as_str().to_ascii_lowercase());
                out
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Append one `[[handle]]` block to `handles.toml`.
///
/// # Errors
///
/// Returns [`HandlesError`] on IO failure.
pub fn append_handle_toml(path: &Path, entry: &HandleEntry) -> Result<(), HandlesError> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(path)?;
    let block = format_handle_toml_block(entry);
    f.write_all(block.as_bytes())?;
    Ok(())
}

#[must_use]
pub fn format_handle_toml_block(entry: &HandleEntry) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("\n[[handle]]\n");
    let _ = writeln!(out, "name = \"{}\"", toml_escape(&entry.name));
    if !entry.linkedin.is_empty() {
        let _ = writeln!(out, "linkedin = \"{}\"", toml_escape(&entry.linkedin));
    }
    if !entry.x.is_empty() {
        let _ = writeln!(out, "x = \"{}\"", toml_escape(&entry.x));
    }
    if !entry.linkedin_url.is_empty() {
        let _ = writeln!(
            out,
            "linkedin_url = \"{}\"",
            toml_escape(&entry.linkedin_url)
        );
    }
    if !entry.x_url.is_empty() {
        let _ = writeln!(out, "x_url = \"{}\"", toml_escape(&entry.x_url));
    }
    out
}

fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Parse, detect duplicate, append file when new, always upsert memory.
///
/// When a row with the **same name** already exists, explicit values that differ
/// replace the stored ones (in `handles.toml` and memory) so a wrong handle can be
/// corrected by re-running `/handle_add`. A duplicate matched only by profile URL
/// (different name) keeps the old behaviour: fill empty fields in memory only.
///
/// # Errors
///
/// Parse errors as `String`; file IO as [`HandlesError`] mapped by caller.
pub fn apply_handle_add(
    index: &mut HandlesIndex,
    path: &Path,
    raw: &str,
) -> Result<HandleAddOutcome, String> {
    let entry = parse_handle_add(raw)?;
    if let Some(i) = index.name_index(&entry.name) {
        let before = index.entries[i].clone();
        let explicit_linkedin_url = supplies_linkedin_url(raw);
        let after = corrected_entry(&before, &entry, explicit_linkedin_url);
        if after == before {
            return Ok(HandleAddOutcome::AlreadyPresent(before));
        }
        if let Some(other) = other_row_with_url(&index.entries, i, &after) {
            return Err(format!(
                "{:?} already uses this profile URL; not correcting {:?} to avoid two rows sharing one URL",
                other.name, before.name
            ));
        }
        replace_handle_toml_block(path, &before, &after).map_err(|e| e.to_string())?;
        index.entries[i] = after.clone();
        return Ok(HandleAddOutcome::Updated { before, after });
    }
    if let Some(existing) = index.find_duplicate(&entry).cloned() {
        index.upsert_entry(entry);
        let after = index.find_duplicate(&existing).cloned().unwrap_or(existing);
        return Ok(HandleAddOutcome::AlreadyPresent(after));
    }
    append_handle_toml(path, &entry).map_err(|e| e.to_string())?;
    index.upsert_entry(entry.clone());
    Ok(HandleAddOutcome::Added(entry))
}

impl HandlesIndex {
    /// Index of the row whose name equals `name` (case-insensitive, trimmed).
    fn name_index(&self, name: &str) -> Option<usize> {
        let name = name.trim();
        self.entries
            .iter()
            .position(|e| !name.is_empty() && e.name.trim().eq_ignore_ascii_case(name))
    }
}

/// True when the operator typed a `LinkedIn` URL (rather than a bare `@handle`).
fn supplies_linkedin_url(raw: &str) -> bool {
    crate::sources::url_hygiene::extract_https_urls(raw)
        .iter()
        .any(|u| linkedin_slug_from_url(&crate::sources::url_hygiene::scrub_https_url(u)).is_some())
}

/// Another row (not index `i`) whose `LinkedIn` or X URL equals one of `after`'s.
fn other_row_with_url<'a>(
    entries: &'a [HandleEntry],
    i: usize,
    after: &HandleEntry,
) -> Option<&'a HandleEntry> {
    let same = |a: &str, b: &str| {
        !a.is_empty() && !b.is_empty() && normalize_profile_url(a) == normalize_profile_url(b)
    };
    entries.iter().enumerate().find_map(|(j, e)| {
        (j != i && (same(&e.linkedin_url, &after.linkedin_url) || same(&e.x_url, &after.x_url)))
            .then_some(e)
    })
}

/// Apply explicit (non-empty) `LinkedIn` / X values from `src` over `before`.
///
/// A bare `@linkedin` (stored as a `/company/` URL) never turns an existing personal
/// `/in/` profile into a company page with the same slug.
/// An explicit `linkedin.com/company/` URL is applied even when the slug matches.
fn corrected_entry(
    before: &HandleEntry,
    src: &HandleEntry,
    explicit_linkedin_url: bool,
) -> HandleEntry {
    let mut out = before.clone();
    if !src.linkedin.is_empty() {
        out.linkedin.clone_from(&src.linkedin);
        if !src.linkedin_url.is_empty() {
            let downgrades_personal = !explicit_linkedin_url
                && linkedin_url_is_personal(&before.linkedin_url)
                && !linkedin_url_is_personal(&src.linkedin_url)
                && linkedin_slug_from_url(&before.linkedin_url)
                    == linkedin_slug_from_url(&src.linkedin_url);
            if !downgrades_personal {
                out.linkedin_url.clone_from(&src.linkedin_url);
            }
        }
    }
    if !src.x.is_empty() {
        out.x.clone_from(&src.x);
        if !src.x_url.is_empty() {
            out.x_url.clone_from(&src.x_url);
        }
    }
    out
}

/// One `[[handle]]` table in `handles.toml`, located by the TOML parser.
struct HandleBlock {
    /// Line index of the `[[handle]]` header.
    header: usize,
    /// Line index just past the block: the next table header of any kind, or EOF.
    end: usize,
    name: String,
    linkedin_url: String,
    x_url: String,
}

#[derive(Deserialize)]
struct SpannedHandlesFile {
    #[serde(default)]
    handle: Vec<toml::Spanned<toml::Table>>,
}

fn table_str(table: &toml::Table, key: &str) -> String {
    table
        .get(key)
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Byte offset of the first `[` of a table header on `line`, when the line is one.
///
/// Only called for lines that start outside a multi-line string.
fn table_header_offset(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('[') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = if trimmed.starts_with("[[") { 2 } else { 1 };
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(b'"') if b == b'\\' => i += 1,
            Some(q) if b == q => quote = None,
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b']' => break,
            Some(_) | None => {}
        }
        i += 1;
    }
    let close = if trimmed.starts_with("[[") { "]]" } else { "]" };
    let rest = trimmed.get(i..)?.strip_prefix(close)?.trim_start();
    (rest.is_empty() || rest.starts_with('#')).then(|| line.len() - trimmed.len())
}

/// Advance the multi-line-string state across one line.
///
/// `state` is `None` outside multi-line strings, else the delimiter (`"""` / `'''`).
fn track_multiline(line: &str, state: &mut Option<&'static str>) {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if let Some(delim) = *state {
            let d = delim.as_bytes()[0];
            if delim.starts_with('"') && b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] == d {
                let mut run = 0;
                while i + run < b.len() && b[i + run] == d {
                    run += 1;
                }
                if run >= 3 {
                    *state = None;
                }
                i += run.max(1);
                continue;
            }
            i += 1;
            continue;
        }
        match b[i] {
            b'#' => return,
            b'"' | b'\'' => {
                let q = b[i];
                if b[i..].starts_with(&[q, q, q]) {
                    *state = Some(if q == b'"' { r#""""# } else { "'''" });
                    i += 3;
                    continue;
                }
                i += 1;
                while i < b.len() {
                    if q == b'"' && b[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b[i] == q {
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
}

/// Locate every `[[handle]]` table: headers come from the TOML parser spans, and
/// each block ends at the next table header of any kind.
fn handle_blocks(text: &str, lines: &[&str]) -> Result<Vec<HandleBlock>, HandlesError> {
    let parsed: SpannedHandlesFile = toml::from_str(text)?;
    let mut line_starts = Vec::with_capacity(lines.len());
    let mut off = 0;
    for l in lines {
        line_starts.push(off);
        off += l.len() + 1;
    }
    let header_lines: Vec<usize> = parsed
        .handle
        .iter()
        .map(|t| {
            let start = t.span().start;
            line_starts.iter().rposition(|&s| s <= start).unwrap_or(0)
        })
        .collect();
    // Lines that open a table header, ignoring `[` lines inside multi-line strings.
    let mut headers = Vec::new();
    let mut state = None;
    for (i, l) in lines.iter().enumerate() {
        if state.is_none() && table_header_offset(l).is_some() {
            headers.push(i);
        }
        track_multiline(l, &mut state);
    }
    Ok(parsed
        .handle
        .iter()
        .zip(header_lines)
        .map(|(t, header)| HandleBlock {
            header,
            end: headers
                .iter()
                .copied()
                .find(|&h| h > header)
                .unwrap_or(lines.len()),
            name: table_str(t.get_ref(), "name"),
            linkedin_url: table_str(t.get_ref(), "linkedin_url"),
            x_url: table_str(t.get_ref(), "x_url"),
        })
        .collect())
}

/// A `key = value` assignment inside a block; the value may span several lines.
struct Assignment {
    key: String,
    /// Line of the `key =` part.
    line: usize,
    /// Last line of the value.
    end_line: usize,
    /// Byte offset of the value on `line`.
    value_start: usize,
    /// Byte offset just past the value on `end_line`.
    value_end: usize,
}

/// Key and `=` of a `key = ...` line: `(key, offset just past '=')`.
fn toml_line_key_head(line: &str) -> Option<(String, usize)> {
    let b = line.as_bytes();
    let mut i = line.len() - line.trim_start().len();
    if i >= b.len() || b[i] == b'#' {
        return None;
    }
    let key;
    if b[i] == b'"' || b[i] == b'\'' {
        let q = b[i];
        let start = i + 1;
        let mut j = start;
        while j < b.len() && b[j] != q {
            if q == b'"' && b[j] == b'\\' {
                j += 1;
            }
            j += 1;
        }
        let raw = line.get(start..j)?;
        key = if q == b'"' {
            raw.replace("\\\"", "\"").replace("\\\\", "\\")
        } else {
            raw.to_string()
        };
        i = j + 1;
    } else {
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'-') {
            i += 1;
        }
        if i == start {
            return None;
        }
        key = line[start..i].to_string();
    }
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    if i >= b.len() || b[i] != b'=' {
        return None;
    }
    i += 1;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    Some((key, i))
}

/// Find the closing delimiter of a multi-line string opened before (`line`, `from`).
///
/// Returns `(line, offset just past the closing delimiter)`.
fn multiline_close(body: &[String], line: usize, from: usize, delim: u8) -> Option<(usize, usize)> {
    let mut l = line;
    let mut i = from;
    loop {
        let b = body.get(l)?.as_bytes();
        while i < b.len() {
            if delim == b'"' && b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] == delim {
                let mut run = 0;
                while i + run < b.len() && b[i + run] == delim {
                    run += 1;
                }
                if run >= 3 {
                    // Up to two extra quotes may belong to the content.
                    return Some((l, i + run.min(5)));
                }
                i += run.max(1);
                continue;
            }
            i += 1;
        }
        l += 1;
        i = 0;
    }
}

/// All assignments of a block, skipping lines inside multi-line string values.
fn block_assignments(body: &[String]) -> Vec<Assignment> {
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < body.len() {
        let line = &body[idx];
        let Some((key, vs)) = toml_line_key_head(line) else {
            idx += 1;
            continue;
        };
        let bytes = line.as_bytes();
        let mut item = Assignment {
            key,
            line: idx,
            end_line: idx,
            value_start: vs,
            value_end: line.trim_end().len(),
        };
        if vs < bytes.len() && (bytes[vs] == b'"' || bytes[vs] == b'\'') {
            let quote = bytes[vs];
            if bytes[vs..].starts_with(&[quote, quote, quote]) {
                if let Some((el, ve)) = multiline_close(body, idx, vs + 3, quote) {
                    item.end_line = el;
                    item.value_end = ve;
                } else {
                    item.end_line = body.len() - 1;
                    item.value_end = body[body.len() - 1].len();
                }
            } else {
                let mut pos = vs + 1;
                while pos < bytes.len() && bytes[pos] != quote {
                    if quote == b'"' && bytes[pos] == b'\\' {
                        pos += 1;
                    }
                    pos += 1;
                }
                item.value_end = (pos + 1).min(bytes.len());
            }
        } else {
            let mut pos = vs;
            while pos < bytes.len()
                && bytes[pos] != b'#'
                && bytes[pos] != b' '
                && bytes[pos] != b'\t'
                && bytes[pos] != b'\r'
            {
                pos += 1;
            }
            item.value_end = pos;
        }
        idx = item.end_line + 1;
        out.push(item);
    }
    out
}

/// Apply the fields of `after` to the lines of one block, changing only the
/// assignments whose values differ and keeping every other line.
fn rewrite_block_fields(body: &mut Vec<String>, after: &HandleEntry) {
    let fields = [
        ("name", &after.name),
        ("linkedin", &after.linkedin),
        ("x", &after.x),
        ("linkedin_url", &after.linkedin_url),
        ("x_url", &after.x_url),
    ];
    let assignments = block_assignments(body);
    // Edits are applied bottom-up so earlier line indices stay valid.
    let mut edits: Vec<(usize, usize, Option<String>)> = Vec::new();
    let mut inserts: Vec<String> = Vec::new();
    for (key, value) in fields {
        let found = assignments.iter().find(|a| a.key == key);
        match found {
            Some(a) => {
                let current: Option<String> =
                    toml::from_str::<toml::Table>(&body[a.line..=a.end_line].join("\n"))
                        .ok()
                        .and_then(|t| t.get(key).and_then(toml::Value::as_str).map(str::to_string));
                if current.as_deref().map(str::trim) == Some(value.as_str()) {
                    continue;
                }
                if value.is_empty() {
                    edits.push((a.line, a.end_line, None));
                    continue;
                }
                let quoted = format!("\"{}\"", toml_escape(value));
                let line = format!(
                    "{}{}{}",
                    &body[a.line][..a.value_start],
                    quoted,
                    &body[a.end_line][a.value_end..]
                );
                edits.push((a.line, a.end_line, Some(line)));
            }
            None if !value.is_empty() => {
                inserts.push(format!("{key} = \"{}\"", toml_escape(value)));
            }
            None => {}
        }
    }
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    for (from, to, line) in edits {
        match line {
            Some(l) => {
                body.splice(from..=to, [l]);
            }
            None => {
                body.drain(from..=to);
            }
        }
    }
    if !inserts.is_empty() {
        let at = block_assignments(body)
            .iter()
            .map(|a| a.end_line + 1)
            .max()
            .unwrap_or(0);
        body.splice(at..at, inserts);
    }
}

/// Rewrite the `[[handle]]` block of `before` in `handles.toml` with `after`.
///
/// The block is located by its parsed `name` (case-insensitive). Only the key
/// lines whose values changed are rewritten; comments, unknown keys and every
/// other line of the block are kept. When no block has that name, the corrected
/// nothing is written and an error is returned, whether or not another block
/// carries its profile URL under a different name.
/// The file is replaced atomically (temp file + rename).
///
/// # Errors
///
/// Returns [`HandlesError`] on IO or TOML parse failure, or when the block
/// cannot be located safely.
pub fn replace_handle_toml_block(
    path: &Path,
    before: &HandleEntry,
    after: &HandleEntry,
) -> Result<(), HandlesError> {
    let text = std::fs::read_to_string(path)?;
    let lines: Vec<&str> = text.lines().collect();
    let blocks = handle_blocks(&text, &lines)?;
    let by_name = blocks.iter().position(|b| {
        !before.name.trim().is_empty() && b.name.eq_ignore_ascii_case(before.name.trim())
    });
    let Some(bi) = by_name else {
        let url_taken = blocks.iter().any(|b| {
            (!before.linkedin_url.is_empty()
                && !b.linkedin_url.is_empty()
                && normalize_profile_url(&b.linkedin_url)
                    == normalize_profile_url(&before.linkedin_url))
                || (!before.x_url.is_empty()
                    && !b.x_url.is_empty()
                    && normalize_profile_url(&b.x_url) == normalize_profile_url(&before.x_url))
        });
        if url_taken {
            return Err(HandlesError::Io(std::io::Error::other(format!(
                "handles.toml has a block with the profile URL of {:?} under another name; refusing to overwrite it",
                before.name
            ))));
        }
        return Err(HandlesError::Io(std::io::Error::other(format!(
            "handles.toml has no block named {:?}; refusing to append a duplicate row",
            before.name
        ))));
    };
    let block = &blocks[bi];
    let start = block.header;
    // Keep the blank lines that separate this block from the next one.
    let mut body_end = block.end;
    while body_end > start + 1 && lines[body_end - 1].trim().is_empty() {
        body_end -= 1;
    }
    let mut body: Vec<String> = lines[start + 1..body_end]
        .iter()
        .map(|l| (*l).to_string())
        .collect();
    rewrite_block_fields(&mut body, after);
    let mut out_lines: Vec<String> = lines[..=start].iter().map(|l| (*l).to_string()).collect();
    out_lines.extend(body);
    out_lines.extend(lines[body_end..].iter().map(|l| (*l).to_string()));
    let mut out = out_lines.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Slack reply lines for a successful `/handle_add`.
#[must_use]
pub fn format_handle_add_reply(outcome: &HandleAddOutcome) -> String {
    if let HandleAddOutcome::Updated { before, after } = outcome {
        let mut lines = vec!["*Handle updated*".to_string()];
        lines.extend(handle_entry_lines(after));
        lines.push("• was:".to_string());
        lines.extend(
            handle_entry_lines(before)
                .into_iter()
                .map(|l| format!("  {l}")),
        );
        return lines.join("\n");
    }
    let (title, e) = match outcome {
        HandleAddOutcome::Added(e) => ("*Handle added*", e),
        HandleAddOutcome::AlreadyPresent(e) => ("*Handle already present*", e),
        HandleAddOutcome::Updated { after, .. } => ("*Handle updated*", after),
    };
    let mut lines = vec![title.to_string()];
    lines.extend(handle_entry_lines(e));
    lines.join("\n")
}

fn handle_entry_lines(e: &HandleEntry) -> Vec<String> {
    let li = if e.linkedin.is_empty() {
        "(none)".to_string()
    } else {
        e.linkedin.clone()
    };
    let x = if e.x.is_empty() {
        "(none)".to_string()
    } else {
        e.x.clone()
    };
    let mut lines = vec![
        format!("• name: {}", e.name),
        format!("• linkedin: {li}"),
        format!("• x: {x}"),
    ];
    if !e.linkedin_url.is_empty() {
        lines.push(format!("• {}", e.linkedin_url));
    }
    if !e.x_url.is_empty() {
        lines.push(format!("• {}", e.x_url));
    }
    lines
}

const BRAND: &str = "Interchouette";
const BRAND_ITC: &str = "Interchouette ITC";
const LINKEDIN_BRAND_HANDLE: &str = "@interchouette-itc";

/// When the post already names Interchouette, use `@interchouette-itc` as the mention.
///
/// Replaces the brand name (does not invent a mention). Collapses verbose
/// `Interchouette ITC (@interchouette-itc)` forms to the bare handle.
#[must_use]
pub fn ensure_linkedin_brand_mention(body: &str) -> String {
    const VERBOSE_ITC: &str = "Interchouette ITC (@interchouette-itc)";
    const VERBOSE: &str = "Interchouette (@interchouette-itc)";
    if let Some((start, end)) = find_phrase_outside_url(body, VERBOSE_ITC) {
        return replace_range(body, start, end, LINKEDIN_BRAND_HANDLE);
    }
    if let Some((start, end)) = find_phrase_outside_url(body, VERBOSE) {
        return replace_range(body, start, end, LINKEDIN_BRAND_HANDLE);
    }
    if body.to_ascii_lowercase().contains(LINKEDIN_BRAND_HANDLE) {
        return body.to_string();
    }
    if let Some((start, end)) = find_phrase_outside_url(body, BRAND_ITC) {
        return replace_range(body, start, end, LINKEDIN_BRAND_HANDLE);
    }
    if let Some((start, end)) = find_phrase_outside_url(body, BRAND) {
        return replace_range(body, start, end, LINKEDIN_BRAND_HANDLE);
    }
    body.to_string()
}

/// Deterministic `handles:` from the operator brief (name / profile URL / `@`), like cite URLs.
///
/// Overwrites a model-written `handles:` line when the registry matches the brief.
pub fn ensure_pack_handles_from_brief(pack: &mut String, brief: &str, index: &HandlesIndex) {
    let Some(entry) = index.primary_from_brief(brief) else {
        return;
    };
    let Some(line) = format_handles_line(&entry.linkedin, &entry.x) else {
        return;
    };
    *pack = upsert_handles_line(pack, &line);
}

/// Put the `LinkedIn` brand handle in the `ResearchPack` when the operator named Interchouette.
pub fn ensure_pack_linkedin_brand_handle(pack: &mut String, brief: &str) {
    if find_phrase_outside_url(brief, BRAND).is_none() {
        return;
    }
    if pack
        .to_ascii_lowercase()
        .contains("linkedin=@interchouette-itc")
    {
        return;
    }
    *pack = upsert_handles_line(pack, "handles: linkedin=@interchouette-itc");
}

/// Apply brief registry handles, then brand Interchouette when named.
pub fn apply_brief_handles_to_pack(pack: &mut String, brief: &str, index: &HandlesIndex) {
    ensure_pack_handles_from_brief(pack, brief, index);
    ensure_pack_linkedin_brand_handle(pack, brief);
}

/// Put the pack's `LinkedIn` `@handle` in the body (name to handle, or lead line).
///
/// Skips the Interchouette brand handle (see [`ensure_linkedin_brand_mention`]).
/// When the pack only has `x=` (partial registry at draft time), still resolve the
/// entry's `LinkedIn` handle from that X handle so cite inject works after the
/// registry gains a `LinkedIn` field.
#[must_use]
pub fn ensure_linkedin_handle_from_pack(body: &str, pack: &str, index: &HandlesIndex) -> String {
    let Some(handle) = linkedin_handle_for_pack(pack, index) else {
        return body.to_string();
    };
    if handle.eq_ignore_ascii_case(LINKEDIN_BRAND_HANDLE) {
        return body.to_string();
    }
    ensure_named_handle_in_body(body, &handle, index, HandleMatch::LinkedIn, pack)
}

/// Put the pack's X `@handle` in the tweet body when the entity name is already present.
///
/// Skips the own account handle (`@Interchouette`). Never injects a `LinkedIn` handle on X.
/// Does **not** invent a leading `@Handle:` when the name is absent (avoids wrong entity + UTF-8 panics).
#[must_use]
pub fn ensure_x_handle_from_pack(body: &str, pack: &str, index: &HandlesIndex) -> String {
    let Some(handle) = handle_from_pack(pack, "x=") else {
        return body.to_string();
    };
    if handle.eq_ignore_ascii_case(&format!(
        "@{}",
        crate::sources::url_hygiene::X_PUBLIC_HANDLE
    )) {
        return body.to_string();
    }
    ensure_named_handle_in_body(body, &handle, index, HandleMatch::X, pack)
}

#[derive(Clone, Copy)]
enum HandleMatch {
    LinkedIn,
    X,
}

fn ensure_named_handle_in_body(
    body: &str,
    handle: &str,
    index: &HandlesIndex,
    kind: HandleMatch,
    pack: &str,
) -> String {
    if body
        .to_ascii_lowercase()
        .contains(&handle.to_ascii_lowercase())
    {
        return body.to_string();
    }
    let entry = index.entries.iter().find(|e| match kind {
        HandleMatch::LinkedIn => e.linkedin.eq_ignore_ascii_case(handle),
        HandleMatch::X => e.x.eq_ignore_ascii_case(handle),
    });
    if let Some(entry) = entry {
        // Press publishers are cited by name + URL; never turn "InfoQ covered it"
        // into "@infoq covered it" (DRAFT-20261225-000411).
        if !entry_is_cited_publisher(entry, pack, body) {
            for label in name_labels_for_body_match(&entry.name) {
                if let Some((start, end)) = find_phrase_outside_url(body, &label) {
                    return replace_range(body, start, end, handle);
                }
            }
        }
    }
    let trimmed = body.trim_start();
    if trimmed.is_empty() {
        return handle.to_string();
    }
    match kind {
        HandleMatch::LinkedIn => {
            if entry.is_some_and(use_publisher_name_lead) {
                // Publishers: cite via URL in prose; no `From @handle.` or `Name:` lead line.
                return body.to_string();
            }
            let lead = format!("From {handle}.");
            format!("{lead}\n\n{trimmed}")
        }
        HandleMatch::X => body.to_string(),
    }
}

/// True when `entry` is the press outlet that published a cited article: its name
/// matches the host of an article URL in the `ResearchPack` or the body.
fn entry_is_cited_publisher(entry: &HandleEntry, pack: &str, body: &str) -> bool {
    [pack, body].iter().any(|text| {
        crate::sources::url_hygiene::extract_https_urls(text)
            .iter()
            .filter_map(|u| publisher_host_label(u))
            .any(|host| publisher_name_matches_host(&entry.name, &host))
    })
}

fn name_labels_for_body_match(name: &str) -> Vec<String> {
    let name = name.trim();
    let mut out = vec![name.to_string()];
    if let Some(first) = name.split_whitespace().next()
        && first != name
        && first.len() >= 5
    {
        out.push(first.to_string());
    }
    out
}

fn use_publisher_name_lead(entry: &HandleEntry) -> bool {
    if entry.linkedin_url.contains("/company/") {
        return true;
    }
    !entry.name.contains(' ')
        && entry
            .name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
}

fn handle_from_pack(pack: &str, key: &str) -> Option<String> {
    for line in pack.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("handles:") else {
            continue;
        };
        for part in rest.split_whitespace() {
            if let Some(h) = part.strip_prefix(key) {
                let h = h.trim();
                if h.starts_with('@') {
                    return Some(h.to_string());
                }
            }
        }
    }
    None
}

/// `LinkedIn` `@` for the pack: prefer `linkedin=`, else the registry row matched by `x=`.
fn linkedin_handle_for_pack(pack: &str, index: &HandlesIndex) -> Option<String> {
    if let Some(h) = handle_from_pack(pack, "linkedin=") {
        return Some(h);
    }
    let x = handle_from_pack(pack, "x=")?;
    index.entries.iter().find_map(|e| {
        if e.x.eq_ignore_ascii_case(&x) && !e.linkedin.is_empty() {
            Some(e.linkedin.clone())
        } else {
            None
        }
    })
}

fn format_handles_line(linkedin: &str, x: &str) -> Option<String> {
    let mut parts = Vec::new();
    if !linkedin.trim().is_empty() {
        parts.push(format!("linkedin={}", linkedin.trim()));
    }
    if !x.trim().is_empty() {
        parts.push(format!("x={}", x.trim()));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("handles: {}", parts.join(" ")))
    }
}

fn replace_range(body: &str, start: usize, end: usize, with: &str) -> String {
    format!("{}{}{}", &body[..start], with, &body[end..])
}

fn upsert_handles_line(pack: &str, line: &str) -> String {
    let mut out = String::new();
    let mut inserted = false;
    let mut saw_subject = false;
    for raw in pack.lines() {
        let t = raw.trim_start();
        if t.starts_with("handles:") {
            continue;
        }
        out.push_str(raw);
        out.push('\n');
        if !inserted && raw.starts_with("subject:") {
            saw_subject = true;
            out.push_str(line);
            out.push('\n');
            inserted = true;
        }
    }
    if !inserted {
        if saw_subject {
            out.push_str(line);
            out.push('\n');
        } else {
            out.insert_str(0, &format!("{line}\n"));
        }
    }
    out
}

fn find_phrase_outside_url(hay: &str, phrase: &str) -> Option<(usize, usize)> {
    let hay_l = hay.to_ascii_lowercase();
    let needle = phrase.to_ascii_lowercase();
    if needle.len() < 5 && !needle.contains(' ') {
        return None;
    }
    let mut from = 0usize;
    while from < hay_l.len() {
        let Some(rel) = hay_l.get(from..).and_then(|s| s.find(needle.as_str())) else {
            break;
        };
        let start = from + rel;
        let end = start + needle.len();
        if end > hay.len() {
            break;
        }
        if word_boundary(hay, start, end)
            && !skip_host_or_url(hay, start, end)
            && entity_name_case_ok(hay, start, end, phrase)
        {
            return Some((start, end));
        }
        from = start.saturating_add(1);
    }
    None
}

/// Single-token Title Case registry names must match that casing in prose.
///
/// Stops `Simple` / `Open` from tagging ordinary lowercase words (`a simple dashboard`).
/// Multi-word names stay case-insensitive (`Isaac Sacolick`).
fn entity_name_case_ok(hay: &str, start: usize, end: usize, phrase: &str) -> bool {
    if phrase.contains(' ') {
        return true;
    }
    let Some(first) = phrase.chars().next() else {
        return false;
    };
    if !first.is_uppercase() {
        return true;
    }
    hay.get(start..end) == Some(phrase)
}

fn word_boundary(hay: &str, start: usize, end: usize) -> bool {
    let before_ok = start == 0
        || hay
            .get(..start)
            .and_then(|s| s.chars().next_back())
            .is_none_or(|c| !c.is_alphanumeric());
    let after_ok = end >= hay.len()
        || hay
            .get(end..)
            .and_then(|s| s.chars().next())
            .is_none_or(|c| !c.is_alphanumeric());
    before_ok && after_ok
}

fn skip_host_or_url(hay: &str, start: usize, end: usize) -> bool {
    if inside_url(hay, start) {
        return true;
    }
    let before = hay.get(..start).and_then(|s| s.chars().next_back());
    let after = hay.get(end..).and_then(|s| s.chars().next());
    matches!(before, Some('.' | '/' | ':' | '@' | '#')) || matches!(after, Some('.' | '/'))
}

fn inside_url(hay: &str, idx: usize) -> bool {
    let prefix = hay.get(..idx).unwrap_or("");
    let start = prefix.rfind(char::is_whitespace).map_or(0, |i| i + 1);
    hay.get(start..idx).is_some_and(|s| s.contains("://"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_seed_file_when_present() {
        let Some(path) = resolve_handles_path() else {
            return;
        };
        let idx = load_handles_from(&path).expect("parse");
        assert!(idx.len() >= 2);
        assert_ne!(idx.search("Interchouette").len(), 0);
    }

    #[test]
    fn search_case_insensitive() {
        let idx = HandlesIndex {
            entries: vec![HandleEntry {
                name: "Rust Foundation".into(),
                linkedin: "@rust-foundation".into(),
                x: "@rustlang".into(),
                linkedin_url: "https://www.linkedin.com/company/rust-foundation/".into(),
                x_url: "https://x.com/rustlang".into(),
            }],
        };
        assert_ne!(idx.search("rust").len(), 0);
        assert_ne!(idx.search("RUST").len(), 0);
        assert_eq!(idx.search("anthropic").len(), 0);
    }

    #[test]
    fn empty_index_when_file_missing() {
        let result = load_handles_from(std::path::Path::new("/nonexistent/handles.toml"));
        assert!(result.is_err());
        let idx = load_handles();
        // Either loaded from disk or empty - both are valid.
        let _ = idx;
    }

    #[test]
    fn linkedin_replaces_brand_with_company_handle() {
        let out = ensure_linkedin_brand_mention("Interchouette ITC shipped WebMCP on the site.");
        assert_eq!(out, "@interchouette-itc shipped WebMCP on the site.");
    }

    #[test]
    fn linkedin_replaces_bare_brand_name() {
        let out = ensure_linkedin_brand_mention("Interchouette shipped WebMCP.");
        assert_eq!(out, "@interchouette-itc shipped WebMCP.");
    }

    #[test]
    fn linkedin_collapses_verbose_handle_form() {
        let src = "Interchouette ITC (@interchouette-itc) shipped WebMCP.";
        assert_eq!(
            ensure_linkedin_brand_mention(src),
            "@interchouette-itc shipped WebMCP."
        );
    }

    #[test]
    fn linkedin_does_not_double_handle() {
        let src = "@interchouette-itc shipped WebMCP.";
        assert_eq!(ensure_linkedin_brand_mention(src), src);
    }

    #[test]
    fn linkedin_skips_handle_inside_site_url() {
        let src = "See https://mcp.interchouette.net for the tools.";
        assert_eq!(ensure_linkedin_brand_mention(src), src);
    }

    #[test]
    fn pack_gets_linkedin_handle_when_brief_names_brand() {
        let mut pack = String::from("## ResearchPack\nsubject: WebMCP\nsummary: spec\n");
        ensure_pack_linkedin_brand_handle(
            &mut pack,
            "WebMCP, Interchouette has integrated it at https://mcp.interchouette.net",
        );
        assert!(pack.contains("handles: linkedin=@interchouette-itc"));
        assert!(pack.contains("subject: WebMCP"));
    }

    fn isaac_index() -> HandlesIndex {
        HandlesIndex {
            entries: vec![HandleEntry {
                name: "Isaac Sacolick".into(),
                linkedin: "@isaacsacolick".into(),
                x: "@nyike".into(),
                linkedin_url: "https://www.linkedin.com/in/isaacsacolick".into(),
                x_url: "https://x.com/nyike".into(),
            }],
        }
    }

    #[test]
    fn brief_name_injects_handles_like_cite_url() {
        let idx = isaac_index();
        let mut pack = String::from(
            "## ResearchPack\nsubject: DX principles\nhandles: linkedin=@interchouette-itc x=@interchouette\nsummary: noise\n",
        );
        let brief = "10 principles for creating a great developer experience, from Isaac Sacolick cite https://www.infoworld.com/article/2337290/10-principles-for-creating-great-developer-experiences.html";
        apply_brief_handles_to_pack(&mut pack, brief, &idx);
        assert!(pack.contains("handles: linkedin=@isaacsacolick x=@nyike"));
        assert!(!pack.contains("@interchouette-itc"));
        assert_eq!(pack.matches("handles:").count(), 1);
    }

    #[test]
    fn brief_linkedin_url_resolves_registry_row() {
        let idx = isaac_index();
        let hit = idx
            .primary_from_brief("cite https://www.linkedin.com/in/isaacsacolick/")
            .expect("url hit");
        assert_eq!(hit.x, "@nyike");
    }

    #[test]
    fn brief_x_handle_resolves_registry_row() {
        let idx = isaac_index();
        let hit = idx
            .primary_from_brief("quote @nyike on DX")
            .expect("at hit");
        assert_eq!(hit.linkedin, "@isaacsacolick");
    }

    #[test]
    fn body_gets_pack_linkedin_handle_when_missing() {
        let idx = isaac_index();
        let pack = "subject: DX\nhandles: linkedin=@isaacsacolick x=@nyike\n";
        let body = "Great developer experience needs less friction in the toolchain.";
        let out = ensure_linkedin_handle_from_pack(body, pack, &idx);
        assert!(out.starts_with("From @isaacsacolick."));
        assert!(out.contains("Great developer experience"));
        let named = ensure_linkedin_handle_from_pack(
            "Isaac Sacolick lists ten DX principles worth reading.",
            pack,
            &idx,
        );
        assert!(named.starts_with("@isaacsacolick lists"));
        assert!(!named.contains("Isaac Sacolick"));
    }

    #[test]
    fn short_handle_names_do_not_match_inside_common_phrases() {
        let mut idx = HandlesIndex::default();
        idx.upsert_entry(HandleEntry {
            name: "code".into(),
            linkedin: String::new(),
            x: "@code".into(),
            linkedin_url: String::new(),
            x_url: "https://x.com/code".into(),
        });
        let pack = "handles: x=@code\n";
        let body = "25k code reviews weekly on the platform.";
        let out = ensure_x_handle_from_pack(body, pack, &idx);
        assert!(
            !out.contains("@code"),
            "short name 'code' must not tag inside 'code reviews': {out}"
        );
    }

    #[test]
    fn title_case_single_token_does_not_tag_lowercase_prose() {
        // DRAFT-20260903-000148: registry "Simple" → `@simple` inside "a simple dashboard".
        let mut idx = HandlesIndex::default();
        idx.upsert_entry(HandleEntry {
            name: "Simple".into(),
            linkedin: "@simple".into(),
            x: String::new(),
            linkedin_url: "https://www.linkedin.com/company/simple/".into(),
            x_url: String::new(),
        });
        let brief =
            "Autumn: Rust Web Framework, building a simple dashboard with starter templates";
        assert!(
            idx.primary_from_brief(brief).is_none(),
            "lowercase 'simple' must not resolve registry Simple"
        );
        let pack = "subject: Autumn\nhandles: linkedin=@simple\n";
        let body =
            "Whether you're building a simple dashboard or a full-scale SaaS app, Autumn helps.";
        let out = ensure_linkedin_handle_from_pack(body, pack, &idx);
        assert!(
            !out.contains("@simple"),
            "must not rewrite lowercase simple: {out}"
        );
        assert!(out.contains("a simple dashboard"), "{out}");
        let branded =
            ensure_linkedin_handle_from_pack("Simple shipped a new banking app.", pack, &idx);
        assert!(
            branded.contains("@simple"),
            "Title Case Simple still becomes handle: {branded}"
        );
    }

    #[test]
    fn vs_code_handle_does_not_tag_code_reviews() {
        let mut idx = HandlesIndex::default();
        idx.upsert_entry(HandleEntry {
            name: "VS Code".into(),
            linkedin: String::new(),
            x: "@code".into(),
            linkedin_url: String::new(),
            x_url: "https://x.com/code".into(),
        });
        idx.upsert_entry(HandleEntry {
            name: "DoorDash @DoorDash".into(),
            linkedin: "@doordash".into(),
            x: "@DoorDash".into(),
            linkedin_url: "https://www.linkedin.com/company/doordash/".into(),
            x_url: "https://x.com/DoorDash".into(),
        });
        let pack = "subject: DoorDash Flux\nhandles: x=@DoorDash\n";
        let body = "🚀 DoorDash shifted 130k tasks. 25k code reviews weekly.";
        let out = ensure_x_handle_from_pack(body, pack, &idx);
        assert!(out.contains("@DoorDash"), "{out}");
        assert!(!out.contains("@code"), "{out}");
    }

    #[test]
    fn tweet_body_gets_x_handle_not_linkedin() {
        let idx = isaac_index();
        let pack = "subject: DX\nhandles: linkedin=@isaacsacolick x=@nyike\n";
        let body = "Isaac Sacolick’s 10 principles are the wrench you need.";
        let out = ensure_x_handle_from_pack(body, pack, &idx);
        assert!(out.contains("@nyike"));
        assert!(!out.contains("Isaac Sacolick"));
        assert!(!out.contains("@isaacsacolick"));
        let missing = ensure_x_handle_from_pack("DX that sticks.", pack, &idx);
        assert_eq!(
            missing, "DX that sticks.",
            "X must not invent a leading @handle when the name is absent"
        );
    }

    #[test]
    fn x_handle_injection_skips_hashtags_and_tags_prose() {
        let mut idx = HandlesIndex::default();
        idx.upsert_entry(HandleEntry {
            name: "opencode".into(),
            linkedin: String::new(),
            x: "@opencode".into(),
            linkedin_url: String::new(),
            x_url: "https://x.com/opencode".into(),
        });
        let pack = "handles: x=@opencode\n";
        assert_eq!(
            ensure_x_handle_from_pack("#opencode", pack, &idx),
            "#opencode"
        );
        assert_eq!(
            ensure_x_handle_from_pack("#opencode and opencode ship.", pack, &idx),
            "#opencode and @opencode ship."
        );
    }

    #[test]
    fn parse_niko_style_linkedin_url_and_x_at() {
        let e = parse_handle_add(
            "Niko Matsakis https://www.linkedin.com/in/nicholas-matsakis-615614/ @nikomatsakis",
        )
        .expect("parse");
        assert_eq!(e.name, "Niko Matsakis");
        assert_eq!(e.linkedin, "@nicholas-matsakis-615614");
        assert_eq!(e.x, "@nikomatsakis");
        assert!(e.linkedin_url.contains("nicholas-matsakis-615614"));
        assert_eq!(e.x_url, "https://x.com/nikomatsakis");
    }

    #[test]
    fn parse_linkedin_url_only_humanizes_name() {
        let e = parse_handle_add(
            "Niko https://www.linkedin.com/in/nicholas-matsakis-615614/ @nikomatsakis",
        )
        .expect("parse");
        assert_eq!(e.linkedin, "@nicholas-matsakis-615614");
        assert!(e.name.contains("Niko"));
        assert_eq!(e.x, "@nikomatsakis");
    }

    #[test]
    fn parse_x_url_only() {
        let e = parse_handle_add("Wasmer https://x.com/wasmerio @wasmerio").expect("parse");
        assert_eq!(e.name, "Wasmer");
        assert_eq!(e.x, "@wasmerio");
    }

    #[test]
    fn handle_add_noop_when_last_two_tokens_lack_at() {
        let err = parse_handle_add("Rust Bytes rust-bytes-weekly rustaceans_rs")
            .expect_err("bare slugs must noop");
        assert!(err.contains("noop"), "{err}");
    }

    #[test]
    fn handle_add_accepts_name_plus_two_ats() {
        let e = parse_handle_add("Rust Bytes @rust-bytes @rustaceans_rs").expect("parse");
        assert_eq!(e.name, "Rust Bytes");
        assert_eq!(e.linkedin, "@rust-bytes");
        assert_eq!(e.x, "@rustaceans_rs");
    }

    #[test]
    fn handle_add_strips_slack_markdown_stars() {
        let e = parse_handle_add("*SeggWat @*seggwat @seggwat").expect("parse");
        assert_eq!(e.name, "SeggWat");
        assert_eq!(e.linkedin, "@seggwat");
        assert_eq!(e.x, "@seggwat");
        assert_eq!(e.linkedin_url, "https://www.linkedin.com/company/seggwat/");
        assert_eq!(e.x_url, "https://x.com/seggwat");
    }

    #[test]
    fn handle_add_accepts_linkedin_url_and_x_at() {
        let e = parse_handle_add(
            "Niko Matsakis https://www.linkedin.com/in/nicholas-matsakis-615614/ @nikomatsakis",
        )
        .expect("parse");
        assert_eq!(e.name, "Niko Matsakis");
        assert!(e.linkedin_url.contains("nicholas-matsakis"));
        assert_eq!(e.x, "@nikomatsakis");
    }

    #[test]
    fn format_handle_add_reply_recaps_linkedin_and_x() {
        let e = HandleEntry {
            name: "Rust Bytes".into(),
            linkedin: "@rust-bytes".into(),
            x: String::new(),
            linkedin_url: "https://www.linkedin.com/company/rust-bytes/".into(),
            x_url: String::new(),
        };
        let reply = format_handle_add_reply(&HandleAddOutcome::Added(e));
        assert!(reply.contains("linkedin: @rust-bytes"), "{reply}");
        assert!(reply.contains("x: (none)"), "{reply}");
    }

    #[test]
    fn parse_truncates_junk_after_at() {
        let e = parse_handle_add(
            "Niko https://www.linkedin.com/in/nicholas-matsakis-615614/ @nikomatsakislinkedin.com",
        )
        .expect("parse");
        assert_eq!(e.x, "@nikomatsakis");
    }

    #[test]
    fn apply_handle_add_skips_duplicate_linkedin_url() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("handles.toml");
        std::fs::write(&path, "# seed\n").expect("write");
        let mut idx = HandlesIndex::default();
        let first = apply_handle_add(
            &mut idx,
            &path,
            "Niko Matsakis https://www.linkedin.com/in/nicholas-matsakis-615614/ @nikomatsakis",
        )
        .expect("first");
        assert!(matches!(first, HandleAddOutcome::Added(_)));
        let second = apply_handle_add(
            &mut idx,
            &path,
            "Other Name https://www.linkedin.com/in/nicholas-matsakis-615614/ @other",
        )
        .expect("second");
        assert!(matches!(second, HandleAddOutcome::AlreadyPresent(_)));
        let text = std::fs::read_to_string(&path).expect("read");
        assert_eq!(text.matches("[[handle]]").count(), 1);
    }

    fn infoworld_index() -> HandlesIndex {
        HandlesIndex {
            entries: vec![HandleEntry {
                name: "InfoWorld".into(),
                linkedin: "@infoworld".into(),
                x: "@InfoWorld".into(),
                linkedin_url: "https://www.linkedin.com/company/infoworld/".into(),
                x_url: "https://x.com/InfoWorld".into(),
            }],
        }
    }

    #[test]
    fn cited_publisher_name_is_not_replaced_by_handle() {
        let idx = infoworld_index();
        let pack = "subject: Opus
handles: linkedin=@infoworld x=@InfoWorld
sources:
https://www.infoworld.com/article/4211958/x.html
";
        let body = "Anthropic shipped Opus. InfoWorld covered it on December 23.";
        let out = ensure_linkedin_handle_from_pack(body, pack, &idx);
        assert_eq!(out, body, "cited publisher must stay a name: {out}");
        let out_x = ensure_x_handle_from_pack(body, pack, &idx);
        assert_eq!(
            out_x, body,
            "cited publisher must stay a name on X: {out_x}"
        );
    }

    #[test]
    fn publisher_skips_lead_line_when_name_absent() {
        let idx = infoworld_index();
        let pack = "subject: Opus\nhandles: linkedin=@infoworld x=@InfoWorld\n";
        let body = "Anthropic Opus corrections are costing enterprise teams.";
        let out = ensure_linkedin_handle_from_pack(body, pack, &idx);
        assert_eq!(out, body);
        assert!(!out.contains("From @infoworld"));
        assert!(!out.starts_with("InfoWorld:"));
    }

    #[test]
    fn publisher_host_infoq_resolves() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../handles.toml");
        let idx = load_handles_from(&path).expect("handles");
        let hit = idx
            .primary_from_brief(
                "cite https://www.infoq.com/news/2026/08/aws-bench-agent-evaluation",
            )
            .expect("infoq publisher hit");
        assert_eq!(hit.name, "InfoQ");
        assert_eq!(hit.linkedin, "@infoq");
    }

    #[test]
    fn publisher_host_infoworld_resolves() {
        let idx = infoworld_index();
        let brief = "anthropic opus cite https://www.infoworld.com/article/4211958/anthropics-opus-language-problems.html";
        let hit = idx.primary_from_brief(brief).expect("publisher host hit");
        assert_eq!(hit.linkedin, "@infoworld");
    }

    #[test]
    fn pack_handles_line_from_publisher_cite() {
        let idx = infoworld_index();
        let mut pack = String::from("## ResearchPack\nsubject: Opus\nsummary: cost\n");
        let brief =
            "cite https://www.infoworld.com/article/4211958/anthropics-opus-language-problems.html";
        apply_brief_handles_to_pack(&mut pack, brief, &idx);
        assert!(pack.contains("handles: linkedin=@infoworld x=@InfoWorld"));
    }

    #[test]
    fn body_infoworld_to_at_handle() {
        use crate::sources::digest_propose_fixtures::FIXTURE_D_BAD_BODY;
        let idx = infoworld_index();
        let pack = "subject: Opus\nhandles: linkedin=@infoworld x=@InfoWorld\n";
        let out = ensure_linkedin_handle_from_pack(FIXTURE_D_BAD_BODY, pack, &idx);
        assert!(out.contains("@infoworld"));
        assert!(!out.contains("InfoWorld"));
    }

    #[test]
    fn anthropic_subject_keeps_infoworld_publisher_handle() {
        // Anthropic is not in this index, so publisher host is the only hit.
        let idx = infoworld_index();
        let brief = "Anthropic Opus language problems hidden cost https://www.infoworld.com/article/4211958/x.html";
        let hit = idx
            .primary_from_brief(brief)
            .expect("publisher when subject name is unregistered");
        assert_eq!(hit.name, "InfoWorld");
    }

    // Cite target is not the article publisher. Same rule for LinkedIn and X packs/bodies.
    fn cite_vs_publisher_index() -> HandlesIndex {
        HandlesIndex {
            entries: vec![
                HandleEntry {
                    name: "GitHub".into(),
                    linkedin: "@github".into(),
                    x: "@github".into(),
                    linkedin_url: "https://www.linkedin.com/company/github/".into(),
                    x_url: "https://x.com/github".into(),
                },
                HandleEntry {
                    name: "Cursor".into(),
                    linkedin: "@cursorai".into(),
                    x: "@cursor_ai".into(),
                    linkedin_url: "https://www.linkedin.com/company/cursorai/".into(),
                    x_url: "https://x.com/cursor_ai".into(),
                },
                HandleEntry {
                    name: "InfoWorld".into(),
                    linkedin: "@infoworld".into(),
                    x: "@InfoWorld".into(),
                    linkedin_url: "https://www.linkedin.com/company/infoworld/".into(),
                    x_url: "https://x.com/InfoWorld".into(),
                },
                HandleEntry {
                    name: "InfoQ".into(),
                    linkedin: "@infoq".into(),
                    x: "@InfoQ".into(),
                    linkedin_url: "https://www.linkedin.com/company/infoq/".into(),
                    x_url: "https://x.com/InfoQ".into(),
                },
            ],
        }
    }

    #[test]
    fn named_cite_beats_article_publisher_on_x() {
        let idx = cite_vs_publisher_index();
        // Curly apostrophe matches live tweet prose (U+2019).
        let brief = "Cursor\u{2019}s AI-native approach could simplify enterprise coding, but GitHub remains safer https://www.infoworld.com/article/4211505/decoding-origin.html";
        let hit = idx.primary_from_brief(brief).expect("named entity");
        assert_eq!(hit.name, "Cursor");
        assert_eq!(hit.x, "@cursor_ai");

        let mut pack = String::from("## ResearchPack\nsubject: Cursor Origin\nsummary: ship\n");
        apply_brief_handles_to_pack(&mut pack, brief, &idx);
        assert!(
            pack.contains("x=@cursor_ai"),
            "pack must carry Cursor, not InfoWorld: {pack}"
        );
        assert!(
            !pack.to_ascii_lowercase().contains("infoworld"),
            "publisher must not win the cite: {pack}"
        );

        let body = "📜 Cursor\u{2019}s AI-native approach is rewriting code.\n\n#AI #Cursor";
        let out = ensure_x_handle_from_pack(body, &pack, &idx);
        assert!(out.contains("@cursor_ai"), "body must tag Cursor: {out}");
        assert!(
            !out.contains("Cursor\u{2019}s"),
            "plain name must become handle: {out}"
        );
        assert!(
            out.contains("#Cursor"),
            "hashtag must stay plain name: {out}"
        );
    }

    #[test]
    fn named_cite_beats_article_publisher_on_linkedin() {
        let idx = cite_vs_publisher_index();
        // Named company first; InfoWorld is only the article host.
        let brief = "GitHub remains the safer system of record https://www.infoworld.com/article/4211505/x.html";
        let hit = idx.primary_from_brief(brief).expect("named cite");
        assert_eq!(hit.name, "GitHub");
        assert_eq!(hit.linkedin, "@github");

        let mut pack = String::from("## ResearchPack\nsubject: GitHub record\nsummary: ship\n");
        apply_brief_handles_to_pack(&mut pack, brief, &idx);
        assert!(
            pack.contains("linkedin=@github"),
            "LinkedIn pack must cite GitHub: {pack}"
        );
        assert!(
            !pack.to_ascii_lowercase().contains("infoworld"),
            "publisher must not win the cite: {pack}"
        );

        let body = "GitHub remains the safer system of record for builders.";
        let out = ensure_linkedin_handle_from_pack(body, &pack, &idx);
        assert!(
            out.contains("@github"),
            "LinkedIn body must tag cite: {out}"
        );
        assert!(
            !out.contains("GitHub remains"),
            "plain cite name must become handle: {out}"
        );
    }

    #[test]
    fn bare_publisher_url_still_resolves_when_no_named_cite() {
        let idx = cite_vs_publisher_index();
        let info_world = idx
            .primary_from_brief(
                "cite https://www.infoworld.com/article/4211958/anthropics-opus-language-problems.html",
            )
            .expect("InfoWorld host");
        assert_eq!(info_world.name, "InfoWorld");
        let info_q = idx
            .primary_from_brief(
                "cite https://www.infoq.com/news/2026/08/aws-bench-agent-evaluation",
            )
            .expect("InfoQ host - second publisher, not InfoWorld-hardcoded");
        assert_eq!(info_q.name, "InfoQ");
    }

    #[test]
    fn seed_handles_tweet074_cursor_not_publisher() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../handles.toml");
        let idx = load_handles_from(&path).expect("seed handles.toml");
        let brief = "Cursor\u{2019}s AI-native approach could simplify software development, but gaps in enterprise controls, security and ecosystem depth mean GitHub remains the safer system of record for now, analysts say. https://www.infoworld.com/article/4211505/decoding-origin-cursors-github-rival-that-was-launched-during-the-latters-outage.html";
        let hit = idx.primary_from_brief(brief).expect("Cursor from seed");
        assert_eq!(hit.name, "Cursor");
        assert_eq!(hit.x, "@cursor_ai");
        assert_eq!(hit.linkedin, "@cursorai");
        assert!(
            !hit.x.eq_ignore_ascii_case("@InfoWorld"),
            "must not fall back to article publisher"
        );

        let mut pack = String::from("## ResearchPack\nsubject: Cursor Origin\nsummary: ship\n");
        apply_brief_handles_to_pack(&mut pack, brief, &idx);
        assert!(pack.contains("x=@cursor_ai"), "seed pack: {pack}");
        assert!(
            pack.contains("linkedin=@cursorai"),
            "seed LinkedIn pack: {pack}"
        );
        assert!(!pack.to_ascii_lowercase().contains("infoworld"));

        let body = "📜 Cursor\u{2019}s AI-native approach is rewriting code, but 🔐 enterprise security gaps still make GitHub the safer ship. 🦀\n#AI #DevTools #GitHub #Cursor";
        let out = ensure_x_handle_from_pack(body, &pack, &idx);
        assert!(out.contains("@cursor_ai"), "tweet074 body: {out}");
    }

    #[test]
    fn draft098_cursor_linkedin_cite_not_publisher() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../handles.toml");
        let idx = load_handles_from(&path).expect("seed handles.toml");
        let brief = "Cursor\u{2019}s AI-native approach is a bold move https://www.infoworld.com/article/4211505/decoding-origin-cursors-github-rival-that-was-launched-during-the-latters-outage.html";
        let mut pack = String::from("## ResearchPack\nsubject: Cursor Origin\nsummary: ship\n");
        apply_brief_handles_to_pack(&mut pack, brief, &idx);
        assert!(
            pack.contains("linkedin=@cursorai"),
            "LinkedIn pack must cite Cursor: {pack}"
        );
        assert!(!pack.to_ascii_lowercase().contains("infoworld"));

        let body = "Cursor\u{2019}s AI-native approach is a bold move, shifting from a plugin-based model.\n\nGitHub remains the safer bet.";
        let out = ensure_linkedin_handle_from_pack(body, &pack, &idx);
        assert!(
            out.contains("@cursorai"),
            "LinkedIn body must tag Cursor: {out}"
        );
        assert!(
            !out.starts_with("Cursor"),
            "plain Cursor name must become handle: {out}"
        );
    }

    #[test]
    fn draft102_sourcegraph_linkedin_cite_from_seed() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../handles.toml");
        let idx = load_handles_from(&path).expect("seed handles.toml");
        let brief =
            "Amp AI coding agent by Sourcegraph https://sourcegraph.com/blog/agentic-coding";
        let hit = idx
            .primary_from_brief(brief)
            .expect("Sourcegraph from seed");
        assert_eq!(hit.name, "Sourcegraph");
        assert_eq!(hit.x, "@Sourcegraph");
        assert_eq!(hit.linkedin, "@sourcegraph");

        let mut pack =
            String::from("## ResearchPack\nsubject: Amp by Sourcegraph\nsummary: ship\n");
        apply_brief_handles_to_pack(&mut pack, brief, &idx);
        assert!(
            pack.contains("linkedin=@sourcegraph"),
            "LinkedIn pack must cite Sourcegraph: {pack}"
        );
        assert!(pack.contains("x=@Sourcegraph"), "X pack: {pack}");

        let body = "Sourcegraph\u{2019}s Amp isn\u{2019}t just another autocomplete tool.";
        let out = ensure_linkedin_handle_from_pack(body, &pack, &idx);
        assert!(
            out.contains("@sourcegraph"),
            "LinkedIn body must tag Sourcegraph: {out}"
        );
        assert!(
            !out.starts_with("Sourcegraph"),
            "plain Sourcegraph name must become handle: {out}"
        );
    }

    #[test]
    fn sourcegraph_beats_publisher_host_when_both_present() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../handles.toml");
        let idx = load_handles_from(&path).expect("seed handles.toml");
        let brief = "Amp by Sourcegraph on agentic coding https://www.infoworld.com/article/4211505/decoding-origin.html";
        let hit = idx.primary_from_brief(brief).expect("named cite");
        assert_eq!(hit.name, "Sourcegraph");
        assert_ne!(hit.linkedin.to_ascii_lowercase(), "@infoworld");
        let mut pack = String::from("## ResearchPack\nsubject: Amp\nsummary: ship\n");
        apply_brief_handles_to_pack(&mut pack, brief, &idx);
        assert!(
            pack.contains("linkedin=@sourcegraph"),
            "must not fall to InfoWorld publisher: {pack}"
        );
        assert!(!pack.to_ascii_lowercase().contains("infoworld"));
    }

    #[test]
    fn sourcegraph_linkedin_from_x_only_pack() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../handles.toml");
        let idx = load_handles_from(&path).expect("seed handles.toml");
        let pack = "subject: Amp\nhandles: x=@Sourcegraph\n";
        let body = "Sourcegraph\u{2019}s Amp is agent-first.";
        let out = ensure_linkedin_handle_from_pack(body, pack, &idx);
        assert!(
            out.contains("@sourcegraph"),
            "x-only pack must still resolve LinkedIn via registry: {out}"
        );
    }

    #[test]
    fn seed_localstack_linkedin_and_x_from_handles_toml() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../handles.toml");
        let idx = load_handles_from(&path).expect("seed handles.toml");
        let hit = idx
            .primary_from_brief("LocalStack local AWS cloud for builders")
            .expect("LocalStack from seed");
        assert_eq!(hit.name, "LocalStack");
        assert_eq!(hit.linkedin, "@localstack-cloud");
        assert_eq!(hit.x, "@localstack");
        assert_ne!(hit.linkedin_url.len(), 0);
        assert_ne!(hit.x_url.len(), 0);
    }

    #[test]
    fn equal_length_names_prefer_earlier_brief_mention() {
        let idx = HandlesIndex {
            entries: vec![
                HandleEntry {
                    name: "Cursor".into(),
                    linkedin: "@cursorai".into(),
                    x: "@cursor_ai".into(),
                    linkedin_url: String::new(),
                    x_url: String::new(),
                },
                HandleEntry {
                    name: "GitHub".into(),
                    linkedin: "@github".into(),
                    x: "@github".into(),
                    linkedin_url: String::new(),
                    x_url: String::new(),
                },
            ],
        };
        assert_eq!(
            idx.primary_from_brief("GitHub vs Cursor shipping AI coding")
                .expect("hit")
                .name,
            "GitHub"
        );
        assert_eq!(
            idx.primary_from_brief("Cursor vs GitHub shipping AI coding")
                .expect("hit")
                .name,
            "Cursor"
        );
    }

    #[test]
    fn linkedin_inject_from_x_only_pack_when_registry_has_linkedin() {
        let idx = cite_vs_publisher_index();
        // Stale pack from when Cursor had X only (real DRAFT-098 shape).
        let pack = "subject: Cursor\nhandles: x=@cursor_ai\n";
        let body = "Cursor\u{2019}s AI-native approach is a bold move.";
        let out = ensure_linkedin_handle_from_pack(body, pack, &idx);
        assert!(
            out.contains("@cursorai"),
            "x-only pack must still resolve LinkedIn via registry: {out}"
        );
    }

    #[test]
    fn mock_item_15_opus_with_infoworld_handle() {
        use crate::sources::digest_propose_fixtures::{FIXTURE_D_BAD_BODY, fixture_d_brief};
        let idx = infoworld_index();
        let mut pack = String::from("## ResearchPack\nsubject: Opus\nsummary: cost\n");
        apply_brief_handles_to_pack(&mut pack, &fixture_d_brief(), &idx);
        let out = ensure_linkedin_handle_from_pack(FIXTURE_D_BAD_BODY, &pack, &idx);
        assert!(out.contains("@infoworld"));
        assert!(out.to_ascii_lowercase().contains("opus"));
    }

    #[test]
    fn body_already_has_handle_unchanged() {
        let idx = infoworld_index();
        let pack = "handles: linkedin=@infoworld x=@InfoWorld\n";
        let body = "From @infoworld. Anthropic Opus costs are rising for builders.";
        let out = ensure_linkedin_handle_from_pack(body, pack, &idx);
        assert_eq!(out.matches("@infoworld").count(), 1);
    }

    #[test]
    fn publisher_host_label_skips_x_status_urls() {
        assert!(
            publisher_host_label("https://x.com/ayushagarwal027/status/2090736100025504071")
                .is_none()
        );
        assert_eq!(
            publisher_host_label(
                "https://www.infoworld.com/article/4211958/anthropics-opus-language-problems.html"
            ),
            Some("infoworld".into())
        );
    }
    fn seeded_handles(text: &str) -> (tempfile::TempDir, std::path::PathBuf, HandlesIndex) {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("handles.toml");
        std::fs::write(&path, text).expect("write");
        let idx = load_handles_from(&path).expect("load");
        (dir, path, idx)
    }

    const WRONG_TAYLOR: &str = "# seed\n\n[[handle]]\nname = \"Rust Foundation\"\nlinkedin = \"@rust-foundation\"\nx = \"@rustlang\"\nlinkedin_url = \"https://www.linkedin.com/company/rust-foundation/\"\nx_url = \"https://x.com/rustlang\"\n\n[[handle]]\nname = \"Taylor Otwell\"\nlinkedin = \"@taylorotwell\"\nx = \"@taylorotwell\"\nlinkedin_url = \"https://www.linkedin.com/company/taylorotwell/\"\nx_url = \"https://x.com/taylorotwell\"\n\n[[handle]]\nname = \"QuixiAI\"\nlinkedin = \"@QuixiAI\"\nx = \"@QuixiAI\"\nlinkedin_url = \"https://www.linkedin.com/company/quixiai/\"\nx_url = \"https://x.com/quixiai\"\n";

    #[test]
    fn handle_add_corrects_existing_name_in_file_and_memory() {
        let (_dir, path, mut idx) = seeded_handles(WRONG_TAYLOR);
        let out = apply_handle_add(
            &mut idx,
            &path,
            "Taylor Otwell https://www.linkedin.com/in/taylorotwell/ @taylorotwell",
        )
        .expect("update");
        let HandleAddOutcome::Updated { before, after } = out else {
            panic!("expected Updated, got {out:?}");
        };
        assert_eq!(
            before.linkedin_url,
            "https://www.linkedin.com/company/taylorotwell/"
        );
        assert_eq!(
            after.linkedin_url,
            "https://www.linkedin.com/in/taylorotwell/"
        );
        assert_eq!(after.x, "@taylorotwell");
        let text = std::fs::read_to_string(&path).expect("read");
        assert_eq!(text.matches("[[handle]]").count(), 3, "{text}");
        assert!(text.contains("linkedin_url = \"https://www.linkedin.com/in/taylorotwell/\""));
        assert!(!text.contains("linkedin.com/company/taylorotwell"));
        // Neighbour blocks untouched and order kept.
        assert!(text.find("Rust Foundation") < text.find("Taylor Otwell"));
        assert!(text.find("Taylor Otwell") < text.find("QuixiAI"));
        assert!(text.starts_with("# seed\n"));
        let reloaded = load_handles_from(&path).expect("reload");
        assert_eq!(reloaded.len(), idx.len());
        let hit = idx.find_duplicate(&after).expect("memory updated");
        assert_eq!(
            hit.linkedin_url,
            "https://www.linkedin.com/in/taylorotwell/"
        );
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn handle_add_same_values_stays_already_present() {
        let (_dir, path, mut idx) = seeded_handles(WRONG_TAYLOR);
        let before = std::fs::read_to_string(&path).expect("read");
        let out = apply_handle_add(&mut idx, &path, "taylor otwell @taylorotwell @taylorotwell")
            .expect("noop");
        assert!(
            matches!(out, HandleAddOutcome::AlreadyPresent(_)),
            "{out:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
    }

    #[test]
    fn handle_add_bare_at_keeps_existing_personal_profile_url() {
        let seed = "[[handle]]\nname = \"Pieter Wuille\"\nlinkedin = \"@pieterwuille\"\nx = \"@pwuille\"\nlinkedin_url = \"https://www.linkedin.com/in/pieterwuille/\"\nx_url = \"https://x.com/pwuille\"\n";
        let (_dir, path, mut idx) = seeded_handles(seed);
        let out =
            apply_handle_add(&mut idx, &path, "Pieter Wuille @pieterwuille @pwuille").expect("run");
        assert!(
            matches!(out, HandleAddOutcome::AlreadyPresent(_)),
            "{out:?}"
        );
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(
            text.contains("https://www.linkedin.com/in/pieterwuille/"),
            "{text}"
        );
    }

    #[test]
    fn handle_add_corrects_x_handle_of_existing_name() {
        let (_dir, path, mut idx) = seeded_handles(WRONG_TAYLOR);
        let out = apply_handle_add(&mut idx, &path, "QuixiAI @quixiai @quixi_ai").expect("run");
        assert!(matches!(out, HandleAddOutcome::Updated { .. }), "{out:?}");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("x = \"@quixi_ai\""), "{text}");
        assert!(
            text.contains("x_url = \"https://x.com/quixi_ai\""),
            "{text}"
        );
        assert_eq!(text.matches("[[handle]]").count(), 3);
    }

    #[test]
    fn parse_keeps_personal_linkedin_in_url() {
        let e = parse_handle_add(
            "Niko Matsakis https://www.linkedin.com/in/nicholas-matsakis-615614/ @nikomatsakis",
        )
        .expect("parse");
        assert_eq!(
            e.linkedin_url,
            "https://www.linkedin.com/in/nicholas-matsakis-615614/"
        );
    }

    #[test]
    fn format_handle_updated_reply_shows_before_and_after() {
        let before = HandleEntry {
            name: "Taylor Otwell".into(),
            linkedin: "@taylorotwell".into(),
            x: "@taylorotwell".into(),
            linkedin_url: "https://www.linkedin.com/company/taylorotwell/".into(),
            x_url: "https://x.com/taylorotwell".into(),
        };
        let mut after = before.clone();
        after.linkedin_url = "https://www.linkedin.com/in/taylorotwell/".into();
        let reply = format_handle_add_reply(&HandleAddOutcome::Updated { before, after });
        assert!(reply.starts_with("*Handle updated*"), "{reply}");
        assert!(reply.contains("• was:"), "{reply}");
        assert!(reply.contains("company/taylorotwell"), "{reply}");
    }

    #[test]
    fn seed_handles_have_corrected_linkedin_profiles() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../handles.toml");
        let text = std::fs::read_to_string(&path).expect("seed handles.toml");
        for url in [
            "https://www.linkedin.com/company/laravel/",
            "https://www.linkedin.com/in/taylorotwell/",
            "https://www.linkedin.com/company/elastic-co/",
            "https://www.linkedin.com/in/pieterwuille/",
            "https://www.linkedin.com/in/matthew-corallo-45a8367a/",
        ] {
            assert!(text.contains(url), "missing {url}");
        }
    }

    #[test]
    fn handle_add_explicit_company_url_replaces_personal_url_with_same_slug() {
        let seed = "[[handle]]\nname = \"Example\"\nlinkedin = \"@example\"\nx = \"@samex\"\nlinkedin_url = \"https://www.linkedin.com/in/example/\"\nx_url = \"https://x.com/samex\"\n";
        let (_dir, path, mut idx) = seeded_handles(seed);
        let out = apply_handle_add(
            &mut idx,
            &path,
            "Example https://www.linkedin.com/company/example/ @samex",
        )
        .expect("run");
        assert!(matches!(out, HandleAddOutcome::Updated { .. }), "{out:?}");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(
            text.contains("linkedin_url = \"https://www.linkedin.com/company/example/\""),
            "{text}"
        );
        // A bare @handle still keeps the personal profile.
        let (_dir2, path2, mut idx2) = seeded_handles(&text);
        let out = apply_handle_add(&mut idx2, &path2, "Example @example @samex").expect("run");
        assert!(matches!(
            out,
            HandleAddOutcome::Updated { .. } | HandleAddOutcome::AlreadyPresent(_)
        ));
        let text2 = std::fs::read_to_string(&path2).expect("read");
        assert!(text2.contains("company/example/"), "{text2}");
    }

    #[test]
    fn handle_add_finds_row_written_with_literal_strings_and_odd_headers() {
        let seed = "[[handle]]\nname = 'Example'\nx = \"@oldx\"\n\n[[ handle ]] # Beta\nname = \"Beta\"\nx = \"@beta\"\n\n[[\"handle\"]]\nname = \"Gamma\"\n";
        let (_dir, path, mut idx) = seeded_handles(seed);
        let out = apply_handle_add(&mut idx, &path, "Example @example @newx").expect("run");
        assert!(matches!(out, HandleAddOutcome::Updated { .. }), "{out:?}");
        let text = std::fs::read_to_string(&path).expect("read");
        let reloaded = load_handles_from(&path).expect("reload");
        assert_eq!(reloaded.len(), 3, "{text}");
        assert_eq!(reloaded.entries[0].x, "@newx", "{text}");
        assert_eq!(reloaded.entries[1].name, "Beta", "{text}");
        assert_eq!(reloaded.entries[2].name, "Gamma", "{text}");
        assert!(text.contains("[[ handle ]] # Beta"), "{text}");
    }

    #[test]
    fn handle_add_header_with_comment_does_not_swallow_next_block() {
        let seed = "[[handle]]\nname = \"Alpha\"\nx = \"@alpha\"\n\n[[handle]] # Beta\nname = \"Beta\"\nx = \"@beta\"\n";
        let (_dir, path, mut idx) = seeded_handles(seed);
        let out = apply_handle_add(&mut idx, &path, "Alpha @alpha @zeta").expect("run");
        assert!(matches!(out, HandleAddOutcome::Updated { .. }), "{out:?}");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("name = \"Beta\""), "{text}");
        assert!(text.contains("x = \"@zeta\""), "{text}");
        assert_eq!(load_handles_from(&path).expect("reload").len(), 2, "{text}");
    }

    #[test]
    fn handle_add_keeps_comments_and_unknown_keys_in_block() {
        let seed = "[[handle]]\nname = \"Alpha\"\n# keep me\nx = \"@alpha\"\nnote = \"extra\"\n\n# comment before Beta\n[[handle]]\nname = \"Beta\"\nx = \"@beta\"\n";
        let (_dir, path, mut idx) = seeded_handles(seed);
        let out = apply_handle_add(&mut idx, &path, "Alpha @alpha @zeta").expect("run");
        assert!(matches!(out, HandleAddOutcome::Updated { .. }), "{out:?}");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("# keep me"), "{text}");
        assert!(text.contains("note = \"extra\""), "{text}");
        assert!(text.contains("# comment before Beta"), "{text}");
        assert!(text.contains("x = \"@zeta\""), "{text}");
        assert!(text.contains("name = \"Alpha\""), "{text}");
    }

    #[test]
    fn handle_add_rejects_correction_reusing_another_rows_url() {
        let seed = "[[handle]]\nname = \"Alpha\"\nx = \"@alpha\"\nx_url = \"https://x.com/alpha\"\n\n[[handle]]\nname = \"Beta\"\nx = \"@beta\"\nx_url = \"https://x.com/beta\"\n";
        let (_dir, path, mut idx) = seeded_handles(seed);
        let before = std::fs::read_to_string(&path).expect("read");
        let err = apply_handle_add(&mut idx, &path, "Alpha @alpha @beta").expect_err("conflict");
        assert!(err.contains("Beta"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
        assert_eq!(idx.entries[0].x, "@alpha");
    }

    #[test]
    fn replace_block_refuses_url_match_under_another_name() {
        let seed =
            "[[handle]]\nname = \"Renamed\"\nx = \"@alpha\"\nx_url = \"https://x.com/alpha\"\n";
        let (_dir, path, _idx) = seeded_handles(seed);
        let before = HandleEntry {
            name: "Alpha".into(),
            linkedin: String::new(),
            x: "@alpha".into(),
            linkedin_url: String::new(),
            x_url: "https://x.com/alpha".into(),
        };
        let mut after = before.clone();
        after.x = "@zeta".into();
        after.x_url = "https://x.com/alpha2".into();
        let err = replace_handle_toml_block(&path, &before, &after).expect_err("refuse");
        assert!(err.to_string().contains("another name"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), seed);
    }

    #[test]
    fn handle_add_rewrites_multiline_string_name_in_place() {
        for (open, seed_name) in [
            ("\"\"\"", "name = \"\"\"Example\"\"\""),
            ("'''", "name = '''Example'''"),
            ("multi", "name = \"\"\"\\nExample\"\"\""),
        ] {
            let seed = format!(
                "[[handle]]\n{seed_name}\nx = \"@oldx\"\n\n[[handle]]\nname = \"Beta\"\nx = \"@beta\"\n"
            );
            let (_dir, path, mut idx) = seeded_handles(&seed);
            let out = apply_handle_add(&mut idx, &path, "Example @example @newx").expect(open);
            assert!(
                matches!(out, HandleAddOutcome::Updated { .. }),
                "{open}: {out:?}"
            );
            let text = std::fs::read_to_string(&path).expect("read");
            let reloaded =
                load_handles_from(&path).unwrap_or_else(|e| panic!("{open}: {e}\n{text}"));
            assert_eq!(reloaded.len(), 2, "{text}");
            assert_eq!(reloaded.entries[0].name, "Example", "{text}");
            assert_eq!(reloaded.entries[0].x, "@newx", "{text}");
            assert_eq!(reloaded.entries[1].name, "Beta", "{text}");
            assert_eq!(text.matches("name =").count(), 2, "{text}");
        }
    }

    #[test]
    fn handle_add_ignores_key_like_lines_inside_multiline_unknown_values() {
        let seed = "[[handle]]\nname = \"Alpha\"\nnote = \"\"\"\nx = \"@inside\"\n\"\"\"\nx = \"@alpha\"\nx_url = \"https://x.com/alpha\"\n";
        let (_dir, path, mut idx) = seeded_handles(seed);
        let out = apply_handle_add(&mut idx, &path, "Alpha @alpha @zeta").expect("run");
        assert!(matches!(out, HandleAddOutcome::Updated { .. }), "{out:?}");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("x = \"@inside\""), "{text}");
        let reloaded = load_handles_from(&path).expect("reload");
        assert_eq!(reloaded.entries[0].x, "@zeta", "{text}");
        assert!(
            text.contains("note = \"\"\"\nx = \"@inside\"\n\"\"\""),
            "{text}"
        );
    }

    #[test]
    fn replace_block_errors_when_named_block_is_missing() {
        let seed = "[[handle]]\nname = \"Beta\"\nx = \"@beta\"\nx_url = \"https://x.com/beta\"\n";
        let (_dir, path, _idx) = seeded_handles(seed);
        let before = HandleEntry {
            name: "Alpha".into(),
            linkedin: String::new(),
            x: "@alpha".into(),
            linkedin_url: String::new(),
            x_url: "https://x.com/alpha".into(),
        };
        let mut after = before.clone();
        after.x = "@zeta".into();
        let err = replace_handle_toml_block(&path, &before, &after).expect_err("missing");
        assert!(err.to_string().contains("no block named"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), seed);
    }
}

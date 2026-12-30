// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! Deterministic in-post URL swap for `/change_url`.
//!
//! Drafts keep **at most one** bare `https://` line. Tweets keep one by default; when the
//! operator listed multiple https URLs, each required URL is a bare line (primary last).
//! Markdown links are stripped. There is no Sources list.

use crate::sources::url_hygiene::{is_linkedin_host, is_linkedin_post_url};

/// True for a body line that is an allowed `https://` in-post URL (publisher or `LinkedIn` post).
#[must_use]
pub fn is_in_post_https_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("https://")
        && (!is_linkedin_host(t) || is_linkedin_post_url(t))
        && crate::sources::url_hygiene::publisher_host(t).is_some()
}

/// True when a line is only a bare https URL (drop on normalize).
#[must_use]
fn is_url_only_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    t.split_whitespace().count() == 1 && is_in_post_https_line(t)
}

/// Byte index of the operator footer (`Link options` / disclosure), if any.
#[must_use]
pub fn footer_start(body: &str) -> Option<usize> {
    let markers = [
        "\nLink options",
        "\nIn-post URL",
        "\nLink:",
        "\nX:",
        "\nCite =",
        "\nCite:",
        "\n0 = no link",
        "\n0 = no cite",
        "\nSources:",
        "\nSources used:",
        "\nWritten by AI",
    ];
    let mut best = None;
    for m in markers {
        if let Some(i) = body.find(m) {
            best = Some(best.map_or(i, |b: usize| b.min(i)));
        }
    }
    best
}

/// Drop a model-emitted `Sources:` / `Sources used:` block. Drafts and tweets have none.
#[must_use]
pub fn strip_sources_section(raw: &str) -> String {
    let markers = ["\nSources:", "\nSources used:"];
    let mut cut = raw.len();
    for m in markers {
        if let Some(i) = raw.find(m) {
            cut = cut.min(i);
        }
    }
    let head = raw[..cut].trim();
    for prefix in ["Sources:", "Sources used:"] {
        if let Some(rest) = head.strip_prefix(prefix) {
            return rest
                .lines()
                .skip_while(|l| {
                    let t = l.trim();
                    t.is_empty() || t.starts_with('-') || t.starts_with("http")
                })
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string();
        }
    }
    head.to_string()
}

/// Current in-post publisher URL (bare line preferred; else markdown href), before footer.
#[must_use]
pub fn extract_in_post_url(body: &str) -> Option<String> {
    let split_at = footer_start(body).unwrap_or(body.len());
    let head = &body[..split_at];
    for line in head.lines().rev() {
        if is_in_post_https_line(line) {
            return Some(line.trim().to_string());
        }
    }
    for line in head.lines().rev() {
        if let Some(u) = markdown_href(line)
            && u.starts_with("https://")
            && (!is_linkedin_host(&u) || is_linkedin_post_url(&u))
        {
            return Some(u);
        }
    }
    None
}

/// `LinkedIn` drafts must never default to an X/Twitter status URL.
///
/// When the source is an X post, the article it links (expanded / unwound URL, already in
/// the pack) is the right `LinkedIn` cite. Moves X status URLs after every publisher URL,
/// and when a kept publisher is a bare host root, swaps in a deeper path on the same host
/// from `pool` (e.g. `https://example.com` -> `https://example.com/blog/article`).
/// X status URLs stay listed as non-default options.
pub fn demote_x_status_links_for_linkedin(options: &mut Vec<String>, pool: &[String]) {
    use crate::sources::url_hygiene::{is_x_status_url, same_publisher_domain, scrub_https_url};
    let publishers_in_pool: Vec<String> = pool
        .iter()
        .map(|u| scrub_https_url(u))
        .filter(|u| {
            u.starts_with("https://")
                && !is_x_status_url(u)
                && !crate::sources::url_hygiene::is_junk_or_search_url(u)
        })
        .collect();
    let has_publisher =
        options.iter().any(|u| !is_x_status_url(u)) || !publishers_in_pool.is_empty();
    if !has_publisher {
        return;
    }
    if !options.iter().any(|u| !is_x_status_url(u)) {
        // Only X statuses listed: bring the first publisher from the pool to the front.
        if let Some(p) = publishers_in_pool.first() {
            options.insert(0, p.clone());
        }
    }
    for opt in options.iter_mut() {
        if is_x_status_url(opt) || !is_bare_host_root(opt) {
            continue;
        }
        if let Some(deeper) = publishers_in_pool
            .iter()
            .find(|p| same_publisher_domain(p, opt) && !is_bare_host_root(p))
        {
            *opt = deeper.clone();
        }
    }
    let (publishers, statuses): (Vec<String>, Vec<String>) =
        options.drain(..).partition(|u| !is_x_status_url(u));
    options.extend(publishers);
    options.extend(statuses);
    options.truncate(crate::sources::publisher_url::LINK_OPTIONS_CAP);
}

fn is_bare_host_root(url: &str) -> bool {
    url.split_once("//")
        .map(|(_, rest)| rest.trim_end_matches('/'))
        .is_some_and(|rest| !rest.contains('/'))
}

/// Move `url` to index 0 of `options` (insert if missing). Caps at [`LINK_OPTIONS_CAP`].
pub fn promote_link_option(options: &mut Vec<String>, url: &str) {
    let url = crate::sources::url_hygiene::scrub_https_url(url);
    if url.is_empty() || crate::sources::url_hygiene::publisher_host(&url).is_none() {
        return;
    }
    options.retain(|u| {
        !crate::sources::url_hygiene::same_publisher_url(u, &url)
            && !crate::sources::url_hygiene::same_publisher_domain(u, &url)
    });
    options.insert(0, url);
    options.truncate(crate::sources::publisher_url::LINK_OPTIONS_CAP);
}

/// Replace / normalize so the commentary head has **exactly one** bare https URL line.
/// Empty `new_url` clears all in-post https lines (no cite).
#[must_use]
pub fn set_single_in_post_url(body: &str, new_url: &str) -> String {
    let urls = if new_url.trim().is_empty() {
        Vec::new()
    } else {
        let scrubbed = crate::sources::url_hygiene::scrub_https_url(new_url);
        if crate::sources::url_hygiene::publisher_host(&scrubbed).is_none() {
            Vec::new()
        } else {
            vec![scrubbed]
        }
    };
    set_in_post_https_lines(body, &urls)
}

/// Write zero or more bare https lines after commentary (primary / Link cite last).
///
/// Drops prior URL-only lines and bare `https://` tokens glued onto prose (model often
/// ends a paragraph with the cite URL). Then appends each URL on its own line.
#[must_use]
pub fn set_in_post_https_lines(body: &str, urls: &[String]) -> String {
    let split_at = footer_start(body).unwrap_or(body.len());
    let (head, tail) = body.split_at(split_at);
    let mut lines: Vec<String> = Vec::new();
    for line in head.lines() {
        if is_url_only_line(line) {
            continue;
        }
        // Keep blank lines (paragraph aeration). Only drop lines that had content but
        // became empty after stripping an inline cite URL.
        if line.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let cleaned = strip_bare_https_tokens(&strip_inline_markdown_links(line));
        if cleaned.trim().is_empty() {
            continue;
        }
        // `🦀 https://…` → after cite strip only `🦀` remains: weave onto prior prose,
        // never leave a mascot-only paragraph above the URL (DRAFT-20260911-000165).
        if is_emoji_or_punct_only(cleaned.trim()) {
            if let Some(prev) = lines.iter_mut().rev().find(|l| !l.trim().is_empty()) {
                if !prev.ends_with(' ') {
                    prev.push(' ');
                }
                prev.push_str(cleaned.trim());
            }
            continue;
        }
        lines.push(cleaned);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let mut seen: Vec<String> = Vec::new();
    for u in urls {
        let scrubbed = crate::sources::url_hygiene::scrub_https_url(u);
        if scrubbed.is_empty() {
            continue;
        }
        if seen
            .iter()
            .any(|x| crate::sources::url_hygiene::same_publisher_url(x, &scrubbed))
        {
            continue;
        }
        seen.push(scrubbed);
    }
    if !seen.is_empty() {
        lines.push(String::new());
        for (i, u) in seen.iter().enumerate() {
            if i > 0 {
                lines.push(String::new());
            }
            lines.push(u.clone());
        }
    }
    let mut out = lines.join("\n");
    if !tail.is_empty() {
        out.push_str("\n\n");
        out.push_str(tail.trim_start());
    }
    out
}

/// True when a line has no letters (emoji / punctuation only) after cite URL strip.
fn is_emoji_or_punct_only(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && !t.chars().any(char::is_alphabetic)
}

/// Outcome of `/change_url` choice parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlChoice {
    /// Operator asked to remove the in-post / cite URL (`0`).
    Clear,
    /// Set this publisher or X status URL.
    Url(String),
}

/// Resolve change-url arg: `0` clears, `1`..=`5` index into `link_options`, or raw https.
///
/// # Errors
///
/// Returns `Err(String)` with an operator-facing message when validation or lookup fails.
pub fn resolve_url_choice(arg: &str, link_options: &[String]) -> Result<UrlChoice, String> {
    use crate::sources::publisher_url::LINK_OPTIONS_CAP;
    let t = arg.trim();
    if t.is_empty() {
        return Err("need 0 (no link), link index 1-5, or an https URL".into());
    }
    if t == "0" {
        return Ok(UrlChoice::Clear);
    }
    if let Ok(n) = t.parse::<usize>() {
        if (1..=LINK_OPTIONS_CAP).contains(&n) {
            return link_options
                .get(n - 1)
                .cloned()
                .map(UrlChoice::Url)
                .ok_or_else(|| format!("no link option {n} on this draft"));
        }
        return Err("link index must be 0 (clear), or 1-5".into());
    }
    if t.starts_with("https://") {
        let scrubbed = crate::sources::url_hygiene::scrub_https_url(t);
        if crate::sources::url_hygiene::publisher_host(&scrubbed).is_none() {
            return Err("https URL needs a host (not bare https://)".into());
        }
        return Ok(UrlChoice::Url(scrubbed));
    }
    Err("expected 0, 1-5, or an https:// URL".into())
}

fn markdown_href(line: &str) -> Option<String> {
    let start = line.find("](https://")?;
    let rest = &line[start + 2..];
    let end = rest.find(')')?;
    let u = rest[..end].trim();
    let scrubbed = crate::sources::url_hygiene::scrub_https_url(u);
    if crate::sources::url_hygiene::publisher_host(&scrubbed).is_some() {
        Some(scrubbed)
    } else {
        None
    }
}

fn strip_inline_markdown_links(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        // Keep the label as prose; the selected URL is appended separately.
        if let Some(mid) = after.find("](") {
            let label = &after[1..mid];
            let href_start = mid + 2;
            if let Some(close_rel) = after[href_start..].find(')') {
                let after_token = &after[href_start + close_rel + 1..];
                out.push_str(label);
                rest = after_token;
                continue;
            }
        }
        out.push('[');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

/// Drop bare `https://…` tokens from a commentary line (keeps surrounding prose).
///
/// Removes the raw token as written. `extract_https_urls` returns scrubbed URLs
/// (trailing `/`, query and fragment dropped), so replacing those left the
/// dropped tail behind: a pasted URL ending in `/` glued after an emoji became
/// `🦉 /` (DRAFT-20261225-000411 / 000412).
fn strip_bare_https_tokens(line: &str) -> String {
    if !line.contains("https://") {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let mut removed = false;
    while let Some(i) = rest.find("https://") {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '|' | ')' | ']' | '<' | '`' | '"' | '\'' | '*')
            })
            .unwrap_or(tail.len());
        let candidate = &tail[..end];
        let scrubbed = crate::sources::url_hygiene::scrub_https_url(candidate);
        let is_url = scrubbed.starts_with("https://")
            && crate::sources::url_hygiene::publisher_host(&scrubbed).is_some();
        if is_url {
            removed = true;
            // Sentence punctuation after the URL is prose; a trailing / is part of the URL.
            let core = candidate.trim_end_matches(|c: char| {
                matches!(
                    c,
                    '.' | ',' | ';' | ')' | ']' | '>' | '`' | '"' | '\'' | '*'
                )
            });
            out.push_str(&candidate[core.len()..]);
            rest = &tail[end..];
        } else {
            out.push_str("https://");
            rest = &tail["https://".len()..];
        }
    }
    out.push_str(rest);
    if !removed {
        return line.to_string();
    }
    while out.contains("  ") {
        out = out.replace("  ", " ");
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_sources_keeps_commentary_and_link() {
        let body = "Hello builders.\n\nhttps://labs.sogeti.com/a\n\nSources:\n- https://x.com/a/status/1\n";
        let out = strip_sources_section(body);
        assert!(out.contains("Hello builders."));
        assert!(out.contains("https://labs.sogeti.com/a"));
        assert!(!out.contains("Sources"));
        assert!(!out.contains("x.com/a/status"));
    }

    #[test]
    fn swaps_primary_https() {
        let body = "Draft ID: X\n\nHello\n\nhttps://old.example/a\n\nLink options:\n1. https://old.example/a\n";
        let out = set_single_in_post_url(body, "https://new.example/b");
        assert!(out.contains("https://new.example/b"));
        assert!(
            !out.split("Link options")
                .next()
                .unwrap()
                .contains("https://old.example/a")
        );
        assert!(out.contains("Link options"));
    }

    #[test]
    fn set_single_does_not_leave_orphan_crab_above_url() {
        // DRAFT-20260911-000165: writer put `🦀\n\nhttps://…`; cite strip left a lone crab.
        let body = "\
Strand-Rust-Coder-14B is fine-tuned for Rust builders who want idiomatic help. \
The pack names Fortytwo and GGUF weights for local Ollama.

🦀

https://huggingface.co/Fortytwo-Network/Strand-Rust-Coder-14B-v1-GGUF
";
        let url = "https://huggingface.co/Fortytwo-Network/Strand-Rust-Coder-14B-v1-GGUF";
        let out = set_single_in_post_url(body, url);
        assert!(
            !out.split("\n\n").any(|p| p.trim() == "🦀"),
            "must not leave lone crab paragraph: {out:?}"
        );
        assert!(out.contains('🦀'), "crab must stay woven: {out}");
        assert!(out.contains(url), "{out}");
    }

    #[test]
    fn strips_trailing_inline_https_keeps_one_bare() {
        let cite = "https://x.com/mmalisper/status/2091925981363941499";
        let body = format!(
            "And if you're using Postgres, it's worth a closer look. {cite}\n\n{cite}\n\nLink: 1\n"
        );
        let out = set_single_in_post_url(&body, cite);
        let head = out.split("\nLink:").next().unwrap();
        assert_eq!(
            head.matches(cite).count(),
            1,
            "prose+bare duplicate must collapse: {head}"
        );
        assert!(
            head.lines().any(|l| l.trim() == cite),
            "cite must be its own line: {head}"
        );
        assert!(head.contains("closer look"), "prose must survive: {head}");
        assert!(
            !head.contains("look. http"),
            "must not leave glue before URL: {head}"
        );
    }

    #[test]
    fn preserves_paragraph_blank_lines_when_normalizing_cite() {
        let cite =
            "https://malisper.me/how-we-made-postgres-hundreds-of-times-faster-the-query-engine";
        let body = format!(
            "Para one with a win.\n\nPara two about rhythm.\n\nPara three closer look. {cite}\n\nLink: 1\n"
        );
        let out = set_single_in_post_url(&body, cite);
        let head = out.split("\nLink:").next().unwrap();
        assert!(
            head.contains(
                "Para one with a win.\n\nPara two about rhythm.\n\nPara three closer look."
            ),
            "aeration must survive cite normalize: {head:?}"
        );
        assert_eq!(head.matches(cite).count(), 1);
    }

    #[test]
    fn set_in_post_https_lines_preserves_internal_blank_lines() {
        let body = "Para one.\n\nPara two.\n\nhttps://old.example/a\n";
        let out = set_in_post_https_lines(
            body,
            &[
                "https://github.com/Interchouette-ITC/evaluator".into(),
                "https://x.com/a/status/1".into(),
            ],
        );
        let head = out.split("Link:").next().unwrap_or(&out);
        assert!(
            head.contains("Para one.\n\nPara two."),
            "internal blank lines must survive multi-URL normalize: {head:?}"
        );
        let https_count = head
            .lines()
            .filter(|l| l.trim().starts_with("https://"))
            .count();
        assert_eq!(https_count, 2);
    }

    #[test]
    fn inline_and_bare_same_host_collapse_once() {
        let cite = "https://sourcegraph.com/blog/agentic-coding";
        let body = format!(
            "Amp ships agentic coding. See {cite} for the write-up.\n\n{cite}\n\nLink: 1\n"
        );
        let out = set_single_in_post_url(&body, cite);
        let head = out.split("\nLink:").next().unwrap();
        assert_eq!(
            head.matches(cite).count(),
            1,
            "inline+bare same URL must collapse once: {head}"
        );
        assert!(
            head.lines().any(|l| l.trim() == cite),
            "cite must be its own line: {head}"
        );
        assert!(head.contains("Amp ships"), "prose must survive: {head}");
    }

    #[test]
    fn strips_markdown_and_keeps_one_bare_url() {
        let body = "Hello\n\n[https://old.example/a](https://old.example/a)\nhttps://old.example/a\n\nSources:\n- x\n";
        let out = set_single_in_post_url(body, "https://new.example/b");
        let head = out.split("Sources:").next().unwrap();
        assert_eq!(
            head.lines()
                .filter(|l| l.trim().starts_with("https://"))
                .count(),
            1
        );
        assert!(head.contains("https://new.example/b"));
        assert!(!head.contains("old.example"));
        assert!(!head.contains("]("));
    }

    #[test]
    fn empty_markdown_keeps_label_and_one_bare_url() {
        let cite = "https://github.com/Interchouette-ITC/rangular";
        let body =
            format!("The project, [rangular](), is a tiny experiment.\n\n{cite}\n\nLink: 1\n");
        let out = set_single_in_post_url(&body, cite);
        let head = out.split("\nLink:").next().unwrap();
        assert!(head.contains("rangular"));
        assert!(!head.contains("[rangular]"));
        assert!(!head.contains("]()"));
        assert!(!head.contains("]("));
        assert_eq!(
            head.lines()
                .filter(|l| l.trim().starts_with("https://"))
                .count(),
            1
        );
        assert!(head.contains(cite));
    }

    #[test]
    fn non_https_markdown_keeps_label() {
        let out = strip_inline_markdown_links("see [docs](relative/path) now");
        assert_eq!(out, "see docs now");
    }

    #[test]
    fn citation_cleanup_preserves_linked_opening_and_url_leading_prose() {
        let cite = "https://x.com/opencode/status/2126433856370638952";
        let body = format!(
            "[OpenCode Rune chooses a](https://example.com/rune) native framework 🦉 over Electron.\n\n{cite} More context follows."
        );
        let out = set_single_in_post_url(&body, cite);
        assert!(
            out.contains("OpenCode Rune chooses a native framework"),
            "{out}"
        );
        assert!(out.contains("More context follows."), "{out}");
        assert_eq!(out.matches(cite).count(), 1, "{out}");
    }

    #[test]
    fn citation_cleanup_preserves_standalone_linked_prose() {
        let out = set_single_in_post_url(
            "[OpenCode Rune is here.](https://example.com/rune)",
            "https://example.com/rune",
        );
        assert!(out.contains("OpenCode Rune is here."), "{out}");
    }

    #[test]
    fn promote_moves_to_front() {
        let mut opts = vec![
            "https://a.example/1".into(),
            "https://b.example/2".into(),
            "https://c.example/3".into(),
        ];
        promote_link_option(&mut opts, "https://c.example/3");
        assert_eq!(opts[0], "https://c.example/3");
        assert_eq!(opts.len(), 3);
    }

    #[test]
    fn promote_replaces_same_domain_and_keeps_three_unique() {
        let digest = "https://decrypt.co/376271/chatgpt-web-ai-written-pew";
        let mut opts = vec![
            "https://decrypt.co/old-path".into(),
            "https://www.pewresearch.org/data-labs/2026/08/20/how-much-of-the-internet-is-written-with-ai/"
                .into(),
            "https://techcrunch.com/2026/08/20/a-third-of-webpages-published-since-chatgpts-launch-show-signs-of-ai-authorship-study-finds/"
                .into(),
        ];
        promote_link_option(&mut opts, digest);
        assert_eq!(opts.len(), 3, "{opts:?}");
        assert_eq!(opts[0], digest);
        assert_eq!(opts.iter().filter(|u| u.contains("decrypt.co")).count(), 1);
        let hosts: std::collections::HashSet<_> = opts
            .iter()
            .filter_map(|u| crate::sources::url_hygiene::publisher_host(u))
            .collect();
        assert_eq!(hosts.len(), 3, "{opts:?}");
    }

    #[test]
    fn promote_inserts_forced_cite_when_missing_from_options() {
        let digest = "https://decrypt.co/376271/chatgpt-web-ai-written-pew";
        let mut opts = vec![
            "https://www.pewresearch.org/data-labs/2026/08/20/how-much-of-the-internet-is-written-with-ai/"
                .into(),
            "https://techcrunch.com/2026/08/20/a-third-of-webpages-published-since-chatgpts-launch-show-signs-of-ai-authorship-study-finds/"
                .into(),
        ];
        promote_link_option(&mut opts, digest);
        assert_eq!(opts[0], digest);
        assert_eq!(opts.len(), 3, "{opts:?}");
    }

    #[test]
    fn resolve_index_and_url() {
        let opts = vec!["https://a.example/1".into(), "https://b.example/2".into()];
        assert_eq!(
            resolve_url_choice("2", &opts).unwrap(),
            UrlChoice::Url("https://b.example/2".into())
        );
        assert_eq!(
            resolve_url_choice("https://c.example/x", &opts).unwrap(),
            UrlChoice::Url("https://c.example/x".into())
        );
        assert_eq!(resolve_url_choice("0", &opts).unwrap(), UrlChoice::Clear);
        assert!(resolve_url_choice("9", &opts).is_err());
    }

    #[test]
    fn clear_strips_in_post_url() {
        let body = "Hello\n\nhttps://old.example/a\n\nSources:\n- x\n";
        let out = set_single_in_post_url(body, "");
        let head = out.split("Sources:").next().unwrap();
        assert!(!head.contains("https://"));
        assert!(head.contains("Hello"));
    }

    #[test]
    fn multi_https_lines_primary_last() {
        let body = "Beats\n\nhttps://x.com/a/status/1\n";
        let out = set_in_post_https_lines(
            body,
            &[
                "https://github.com/Interchouette-ITC/evaluator".into(),
                "https://x.com/a/status/1".into(),
            ],
        );
        let head = out.split("Link:").next().unwrap_or(&out);
        let https: Vec<_> = head
            .lines()
            .filter(|l| l.trim().starts_with("https://"))
            .map(str::trim)
            .collect();
        assert_eq!(https.len(), 2);
        assert_eq!(https[0], "https://github.com/Interchouette-ITC/evaluator");
        assert_eq!(https[1], "https://x.com/a/status/1");
    }

    #[test]
    fn inline_cite_url_with_trailing_slash_leaves_no_stray_slash() {
        // DRAFT-20261225-000411: rework use-text paste whose Slack link was
        // flattened onto the emoji line by the arg splitter.
        let cite = "https://www.infoq.com/news/2026/12/exact-cross-platform-apps";
        let body = "Linux is still in progress. \u{1F989} https://www.infoq.com/news/2026/12/exact-cross-platform-apps/";
        let out = set_single_in_post_url(body, cite);
        assert!(
            out.starts_with("Linux is still in progress. \u{1F989}\n"),
            "trailing slash of the pasted URL must not survive: {out:?}"
        );
        assert_eq!(out.matches(cite).count(), 1, "{out:?}");
    }

    #[test]
    fn inline_cite_url_with_query_is_removed_whole() {
        let cite = "https://example.com/story";
        let out = set_single_in_post_url(
            "Read more \u{1F980} https://example.com/story/?utm_source=slack",
            cite,
        );
        assert!(out.starts_with("Read more \u{1F980}\n"), "{out:?}");
        assert!(!out.contains("utm_source"), "{out:?}");
    }

    #[test]
    fn inline_cite_url_keeps_sentence_period() {
        let cite = "https://example.com/story";
        let out = set_single_in_post_url("See https://example.com/story. Next point.", cite);
        assert!(
            out.contains("See. Next point.") || out.contains("See . Next point."),
            "{out:?}"
        );
    }

    #[test]
    fn linkedin_links_demote_x_status_and_prefer_article_over_host_root() {
        // DRAFT-20261228-000422: Link 1 was the X status, Link 2 the bare publisher host.
        let mut opts = vec![
            "https://x.com/forloop/status/2137470283334451468".to_string(),
            "https://forloop.co.uk".to_string(),
        ];
        let pool = vec![
            "https://x.com/forloop/status/2137470283334451468".to_string(),
            "https://forloop.co.uk".to_string(),
            "https://forloop.co.uk/blog/writing-dotnet-clr-profilers-in-rust".to_string(),
        ];
        demote_x_status_links_for_linkedin(&mut opts, &pool);
        assert_eq!(
            opts,
            vec![
                "https://forloop.co.uk/blog/writing-dotnet-clr-profilers-in-rust".to_string(),
                "https://x.com/forloop/status/2137470283334451468".to_string(),
            ]
        );
    }

    #[test]
    fn linkedin_links_pull_publisher_from_pool_when_only_x_statuses() {
        let mut opts = vec!["https://twitter.com/someone/status/2137470283334451468".to_string()];
        let pool = vec![
            "https://twitter.com/someone/status/2137470283334451468".to_string(),
            "https://forloop.co.uk/blog/post".to_string(),
        ];
        demote_x_status_links_for_linkedin(&mut opts, &pool);
        assert_eq!(opts[0], "https://forloop.co.uk/blog/post");
        assert_eq!(
            opts[1],
            "https://twitter.com/someone/status/2137470283334451468"
        );
    }

    #[test]
    fn linkedin_links_keep_x_status_when_no_publisher_exists() {
        let mut opts = vec!["https://x.com/someone/status/1".to_string()];
        demote_x_status_links_for_linkedin(&mut opts, &[]);
        assert_eq!(opts, vec!["https://x.com/someone/status/1".to_string()]);
    }

    #[test]
    fn linkedin_links_unchanged_without_x_status_first() {
        let mut opts = vec![
            "https://forloop.co.uk/blog/post".to_string(),
            "https://rust-lang.org/a".to_string(),
        ];
        let before = opts.clone();
        demote_x_status_links_for_linkedin(&mut opts, &[]);
        assert_eq!(opts, before);
    }

    #[test]
    fn extract_in_post_url_recognizes_linkedin_post_url() {
        let li = "https://www.linkedin.com/posts/rust-bytes-weekly_arbor-activity-7543835912183390208-ISYe";
        let body = format!("Draft ID: DRAFT-1\n\nStrong Rust tool.\n\n{li}\n\nLink: 1");
        assert_eq!(extract_in_post_url(&body).as_deref(), Some(li));
        let profile = "Draft ID: DRAFT-1\n\nHi.\n\nhttps://www.linkedin.com/in/someone";
        assert_eq!(extract_in_post_url(profile), None);
    }
}

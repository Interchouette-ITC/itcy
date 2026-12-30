// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! HTTP reachability probe for publisher cites (reject 404 / soft-not-found).

use crate::sources::draft_footer::ensure_primary_link_line;
use crate::sources::draft_url::{extract_in_post_url, set_single_in_post_url};
use crate::sources::url_hygiene::{
    is_allowed_tweet_cite, is_junk_or_search_url, is_x_non_status_url, is_x_status_url,
    same_publisher_domain, scrub_https_url,
};
use std::sync::OnceLock;
use std::time::Duration;
use tracing::{info, warn};

const PROBE_BODY_CAP: usize = 256_000;

/// Soft target: refill until at least this many reachable Link options (when the pool allows).
/// Not a user-facing refuse threshold; see [`LINK_OPTIONS_USER_FLOOR`].
pub const LINK_OPTIONS_MIN: usize = 3;
/// User refuse floor: drafts/tweets need at least one reachable Link (refuse `Link:0` only).
pub const LINK_OPTIONS_USER_FLOOR: usize = 1;
/// Ceiling: operator may keep up to this many Link slots (3 is the soft target, not the cap).
pub const LINK_OPTIONS_CAP: usize = 5;

/// Cap a URL list to `cap`, preferring **one URL per publisher host** (order preserved).
///
/// First pass: distinct hosts. Second pass: fill remaining slots with leftover URLs.
/// Used before probe so cite-page nav on one host cannot crowd out SERP publishers.
#[must_use]
pub fn cap_publisher_urls_by_domain(
    urls: impl IntoIterator<Item = String>,
    cap: usize,
) -> Vec<String> {
    if cap == 0 {
        return Vec::new();
    }
    let urls: Vec<String> = urls.into_iter().collect();
    let mut out: Vec<String> = Vec::new();
    for u in &urls {
        if out.len() >= cap {
            break;
        }
        let scrubbed = scrub_https_url(u);
        if scrubbed.is_empty() || crate::sources::url_hygiene::is_social_share_url(&scrubbed) {
            continue;
        }
        if out
            .iter()
            .any(|x| same_publisher_domain(x, &scrubbed) || x == &scrubbed)
        {
            continue;
        }
        out.push(scrubbed);
    }
    for u in urls {
        if out.len() >= cap {
            break;
        }
        let scrubbed = scrub_https_url(&u);
        if scrubbed.is_empty() || crate::sources::url_hygiene::is_social_share_url(&scrubbed) {
            continue;
        }
        if out.iter().any(|x| x == &scrubbed) {
            continue;
        }
        out.push(scrubbed);
    }
    out
}

const NOT_FOUND_HTML_MARKERS: &[&str] = &[
    "404 - file or directory not found",
    "this page doesn't exist",
    "this page does not exist",
    "sorry, we couldn't find that page",
    "sorry, we could not find that page",
    "page not found",
];

/// True when HTML/title text looks like a not-found page (not an article about 404s).
///
/// Next.js / RSC shells often embed a "Page not found" route payload in the same
/// document as a live page. When `<title>` / `og:title` looks like a real page,
/// ignore body-wide soft-404 markers buried in that payload.
#[must_use]
pub fn html_page_looks_like_not_found(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if let Some(title) = document_title_for_soft_404(&lower) {
        if title_looks_like_not_found(&title) {
            return true;
        }
        return false;
    }
    NOT_FOUND_HTML_MARKERS.iter().any(|m| lower.contains(m))
}

fn title_looks_like_not_found(title: &str) -> bool {
    title.contains("404")
        || title.contains("not found")
        || title.contains("page doesn't exist")
        || title.contains("page does not exist")
}

fn document_title_for_soft_404(lower_html: &str) -> Option<String> {
    if let Some(t) = extract_html_title(lower_html)
        && !t.is_empty()
    {
        return Some(t);
    }
    extract_og_title(lower_html).filter(|t| !t.is_empty())
}

fn extract_html_title(lower_html: &str) -> Option<String> {
    let start = lower_html.find("<title")?;
    let after = &lower_html[start..];
    let gt = after.find('>')? + 1;
    let rest = &after[gt..];
    let end = rest.find("</title>")?;
    Some(rest[..end].trim().to_string())
}

fn extract_og_title(lower_html: &str) -> Option<String> {
    let key = "property=\"og:title\"";
    let start = lower_html.find(key)?;
    let after = &lower_html[start..];
    let content = after.find("content=\"")?;
    let rest = &after[content + "content=\"".len()..];
    let end = rest.find('"')?;
    Some(rest[..end].trim().to_string())
}

/// Evaluate HTTP status + HTML without network (unit tests).
///
/// Reachability only: HTTP success and soft-404 markers. Product landing pages,
/// SPA shells, and marketing homes (e.g. cranelift.dev) are valid operator cites;
/// do **not** require an "article body" extract.
///
/// # Errors
///
/// Returns a short reason when the URL must not ship as a publisher cite.
pub fn evaluate_publisher_probe(status: u16, body: &str) -> Result<(), String> {
    if status == 404 || status == 410 {
        return Err(format!("HTTP {status}"));
    }
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    if html_page_looks_like_not_found(body) {
        return Err("page looks like not found".into());
    }
    Ok(())
}

fn skip_publisher_url_probe(url: &str) -> bool {
    // X status and LinkedIn post cites hit bot/login walls on raw GET; skip HTTP probe.
    if is_x_status_url(url) || crate::sources::url_hygiene::is_linkedin_post_url(url) {
        return true;
    }
    // Unit-test fixture hosts (never live DNS); keep Link floor tests offline.
    cfg!(test) && url.to_ascii_lowercase().contains(".itcy.test/")
}

fn is_loopback_probe_url(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    u.starts_with("http://127.")
        || u.starts_with("http://localhost")
        || u.starts_with("http://[::1]")
}

/// Automated fetch cannot pass these walls; draft/tweet LOAD continues, `/ingest` still fails.
#[must_use]
pub fn cite_probe_soft_fail(reason: &str) -> bool {
    let r = reason.to_ascii_lowercase();
    r.contains("http 403")
        || r.contains("http 401")
        || r.contains("http 429")
        || r.contains("cloudflare")
}

/// GET probe: reject dead publisher URLs before they land in Link options or ship.
///
/// Plain HTTP only (reqwest). Does **not** launch Brave/Playwright; that is `/ingest` only.
///
/// # Errors
///
/// Returns a short reason (HTTP code, soft 404).
pub async fn probe_publisher_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("not an https URL".into());
    }
    let loopback_test = cfg!(test) && is_loopback_probe_url(url);
    if !url.starts_with("https://") && !loopback_test {
        return Err("not an https URL".into());
    }
    if skip_publisher_url_probe(url) {
        return Ok(());
    }
    let client = probe_http_client();
    let res = client.get(url).send().await.map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    let mut body = res.text().await.map_err(|e| e.to_string())?;
    truncate_utf8_bytes(&mut body, PROBE_BODY_CAP);
    evaluate_publisher_probe(status, &body)
}

fn probe_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent("ITCy/0.1 (+https://interchouette.net; publisher URL probe)")
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Cap HTTP body by bytes without slicing mid-UTF-8 (panic on `String::truncate`).
fn truncate_utf8_bytes(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

/// Keep only publisher URLs that respond OK (not 404 / soft-not-found).
#[must_use]
pub async fn filter_reachable_publisher_urls(urls: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for u in urls {
        // Never probe prose tokens / SERP chrome (`https://SUBJECT`, Brave search, …).
        // Unit tests use `http://127.0.0.1` fixtures (same exception as refill).
        let loopback_test = cfg!(test) && is_loopback_probe_url(&u);
        if !is_x_status_url(&u)
            && !crate::sources::url_hygiene::is_allowed_draft_cite(&u)
            && !loopback_test
        {
            warn!(url = %u, "publisher_url: dropped non-cite before probe");
            continue;
        }
        if is_x_non_status_url(&u) {
            warn!(url = %u, "publisher_url: dropped x non-status before probe");
            continue;
        }
        if skip_publisher_url_probe(&u) {
            out.push(u);
            continue;
        }
        match probe_publisher_url(&u).await {
            Ok(()) => {
                info!(url = %u, "publisher_url: kept after probe");
                out.push(u);
            }
            Err(e) => warn!(url = %u, error = %e, "publisher_url: dropped unreachable"),
        }
    }
    out
}

/// Drop dead Link options, refill from `pool` up to [`LINK_OPTIONS_MIN`], sync in-post cite.
#[must_use]
pub async fn finalize_reachable_link_options(
    body: &str,
    link_options: Vec<String>,
) -> (String, Vec<String>) {
    finalize_reachable_link_options_from_pool(body, link_options, &[]).await
}

/// Like [`finalize_reachable_link_options`], then probe `pool` until [`LINK_OPTIONS_MIN`] fills.
/// Keeps up to [`LINK_OPTIONS_CAP`] reachable options when the pack already has more.
#[must_use]
pub async fn finalize_reachable_link_options_from_pool(
    body: &str,
    link_options: Vec<String>,
    pool: &[String],
) -> (String, Vec<String>) {
    let mut options = filter_reachable_publisher_urls(link_options).await;
    if options.len() > LINK_OPTIONS_CAP {
        options.truncate(LINK_OPTIONS_CAP);
    }
    if options.len() < LINK_OPTIONS_CAP && !pool.is_empty() {
        let before = options.len();
        refill_link_options_from_pool(&mut options, pool).await;
        if options.len() > before {
            info!(
                before,
                after = options.len(),
                "publisher_url: refilled Link options from SERP pool"
            );
        }
    }
    if options.len() < LINK_OPTIONS_MIN {
        warn!(
            n = options.len(),
            min = LINK_OPTIONS_MIN,
            "publisher_url: fewer than 3 reachable Link options after probe+refill"
        );
    }
    let primary = options.first().map(String::as_str);
    let mut prose = set_single_in_post_url(body, primary.unwrap_or(""));
    prose = ensure_primary_link_line(&prose, primary);
    (prose, options)
}

async fn refill_link_options_from_pool(options: &mut Vec<String>, pool: &[String]) {
    for raw in pool {
        if options.len() >= LINK_OPTIONS_CAP {
            break;
        }
        let scrubbed = scrub_https_url(raw);
        let loopback_test = cfg!(test) && is_loopback_probe_url(&scrubbed);
        if scrubbed.is_empty() {
            continue;
        }
        if is_junk_or_search_url(&scrubbed) && !loopback_test {
            continue;
        }
        if !is_allowed_tweet_cite(&scrubbed) && !is_x_status_url(&scrubbed) && !loopback_test {
            continue;
        }
        if options
            .iter()
            .any(|u| same_publisher_domain(u, &scrubbed) || u == &scrubbed)
        {
            continue;
        }
        if skip_publisher_url_probe(&scrubbed) {
            options.push(scrubbed);
            continue;
        }
        match probe_publisher_url(&scrubbed).await {
            Ok(()) => options.push(scrubbed),
            Err(e) => warn!(url = %scrubbed, error = %e, "publisher_url: pool candidate dropped"),
        }
    }
}

/// Gate BAT `/accept`: a ship cite must exist, without probing the operator-selected URL.
///
/// # Errors
///
/// Returns operator-facing text when there is no in-post / Link:1 URL.
pub fn require_ship_cite(body: &str, link_options: &[String]) -> Result<(), String> {
    let url = extract_in_post_url(body)
        .or_else(|| link_options.first().cloned())
        .filter(|u| !u.trim().is_empty());
    if url.is_none() {
        return Err(
            "No publisher Link to ship. Pick Link:1 with `/change_url`, or `/rework` with a cite."
                .into(),
        );
    }
    Ok(())
}

/// Refuse drafts/tweets with no reachable publisher Link (`Link:0`).
///
/// [`LINK_OPTIONS_MIN`] (3) is a refill soft target only; 1 or 2 Links still ship.
/// Soft-warn alone let DRAFT-20260831-000137 save with `Link: 0` after scheme-only SERP junk.
///
/// # Errors
///
/// Returns operator-facing text when there is no usable Link option.
pub fn require_link_options_floor(link_options: &[String]) -> Result<(), String> {
    require_link_options_floor_min(LINK_OPTIONS_USER_FLOOR, link_options)
}

/// Same user refuse floor as [`require_link_options_floor`] (tweets included).
///
/// # Errors
///
/// Returns operator-facing text when there is no usable Link option.
pub fn require_tweet_link_options_floor(
    brief: &str,
    link_options: &[String],
) -> Result<(), String> {
    let _ = brief;
    require_link_options_floor(link_options)
}

fn require_link_options_floor_min(min: usize, link_options: &[String]) -> Result<(), String> {
    if link_options.len() < min {
        return Err(format!(
            "Need at least one reachable publisher Link (got {}). \
Refuse draft/tweet with Link:0. Retry with a live publisher URL, or `/draft_about` / `/tweet_about` with a cite.",
            link_options.len()
        ));
    }
    if link_options
        .iter()
        .any(|u| !crate::sources::url_hygiene::host_looks_like_dns(u))
    {
        return Err(
            "Link options contain scheme-only or non-DNS junk (e.g. `http://`). Refuse ship."
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use std::net::SocketAddr;

    #[test]
    fn cite_probe_soft_fail_bot_wall_and_cloudflare() {
        assert!(cite_probe_soft_fail("HTTP 403"));
        assert!(cite_probe_soft_fail(
            "Cloudflare bot check page (ingest blocked)"
        ));
        assert!(!cite_probe_soft_fail("HTTP 404"));
    }

    #[test]
    fn cap_by_domain_keeps_serp_publishers_over_cite_nav_junk() {
        // TWEET-20260911-000122: first-N truncate kept five cryptobreaking.com nav URLs
        // and dropped KuCoin / Gate; domain dedupe then left Link:1 and the floor failed.
        let candidates = vec![
            "https://www.cryptobreaking.com/arya-ag-to-store-grain".into(),
            "https://www.cryptobreaking.com".into(),
            "https://www.cryptobreaking.com/category/news".into(),
            "https://www.cryptobreaking.com/advertise".into(),
            "https://www.cryptobreaking.com/shop".into(),
            "https://www.cryptobreaking.com/login".into(),
            "https://www.kucoin.com/news/flash/indian-agri-lending-firm-arya-ag-tests-tokenized-grain-warehouse-receipts-on-avalanche".into(),
            "https://www.gate.com/news/detail/AVAX/indias-aryaag-partners-with-avalanche-to-pilot-tokenization-of-grain-24184746".into(),
            "https://ct.com/news/arya-ag-tests-tokenized-grain-receipts-avalanche".into(),
            "https://panews.io/articles/01a08adf-1d98-7682-b0e5-82484a7bf40a".into(),
        ];
        let capped = cap_publisher_urls_by_domain(candidates, LINK_OPTIONS_CAP);
        assert_eq!(capped.len(), LINK_OPTIONS_CAP, "{capped:?}");
        assert!(
            capped[0].contains("cryptobreaking.com/arya-ag"),
            "subject article first: {capped:?}"
        );
        assert!(
            capped.iter().any(|u| u.contains("kucoin.com")),
            "SERP publisher must survive cap: {capped:?}"
        );
        assert!(
            capped.iter().any(|u| u.contains("gate.com")),
            "second SERP host must survive: {capped:?}"
        );
        let hosts: Vec<_> = capped
            .iter()
            .filter_map(|u| crate::sources::url_hygiene::publisher_host(u))
            .collect();
        let mut unique = hosts.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            hosts.len(),
            "cap first pass must be one host each: {capped:?}"
        );
    }

    #[test]
    fn evaluate_rejects_http_404() {
        let err = evaluate_publisher_probe(404, "").expect_err("404");
        assert!(err.contains("404"), "{err}");
    }

    #[test]
    fn evaluate_rejects_soft_not_found_title() {
        let html = "<html><head><title>404: This page could not be found</title></head>\
            <body><h1>Not found</h1></body></html>";
        let err = evaluate_publisher_probe(200, html).expect_err("soft 404");
        assert!(err.contains("not found") || err.contains("404"), "{err}");
    }

    #[test]
    fn evaluate_accepts_next_rsc_payload_with_buried_page_not_found() {
        // DRAFT-20260921-000185: live LowLevelCraft track returned HTTP 200 with a real
        // title, but Next.js Flight JSON also embeds a "Page not found" route — old
        // body-wide marker scan false-rejected the cite after a successful /ingest.
        let html = r#"<!DOCTYPE html><html><head>
<title>Rust for Systems Programming — Language Foundations — LowLevelCraft</title>
<meta property="og:title" content="Rust for Systems Programming — Language Foundations — LowLevelCraft"/>
</head><body><h1>Rust for Systems Programming</h1>
<script>self.__next_f.push([1,"children\":\"Page not found\"}])</script>
<p>The page you're looking for doesn't exist or has moved.</p>
</body></html>"#;
        evaluate_publisher_probe(200, html)
            .expect("real title must win over RSC-buried soft-404 chrome");
    }

    #[test]
    fn evaluate_accepts_article_html() {
        let body = "word ".repeat(120);
        let html = format!(
            "<html><head><title>News</title></head><body><article>{body}</article></body></html>"
        );
        evaluate_publisher_probe(200, &html).expect("ok article");
    }

    #[test]
    fn evaluate_accepts_product_landing_without_article_body_gate() {
        // cranelift.dev / SPA shells: HTTP 200 is enough. Article-body extract was a false reject.
        let html = r#"<!DOCTYPE html><html><head><title>Cranelift</title></head>
<body><nav>nav</nav><main class="page-content"><h1>Cranelift</h1>
<p>A Bytecode Alliance project</p></main></body></html>"#;
        evaluate_publisher_probe(200, html).expect("product landing must pass cite probe");
        let spa = r#"<!doctype html><html><head><title>App</title></head>
<body><div id="root">nav word nav word</div></body></html>"#;
        evaluate_publisher_probe(200, spa).expect("SPA shell with HTTP 200 must pass cite probe");
    }

    #[test]
    fn vercel_ai_sdk_security_slug_would_fail_probe() {
        let err = evaluate_publisher_probe(404, "<html><body>404</body></html>")
            .expect_err("broken vercel slug pattern");
        assert!(err.contains("404"), "{err}");
    }

    #[test]
    fn truncate_utf8_bytes_does_not_panic_mid_multibyte() {
        // DRAFT-20260831-000135: probe body.truncate(cap) panicked on is_char_boundary
        // when a multi-byte glyph straddled PROBE_BODY_CAP.
        let emoji = "🦀"; // 4 bytes
        assert_eq!(emoji.len(), 4);
        let mut s = "a".repeat(10);
        s.push_str(emoji);
        s.push_str(&"b".repeat(10));
        // Cap lands inside the emoji (byte 11 of "a"*10 + first byte of 🦀).
        truncate_utf8_bytes(&mut s, 11);
        assert_eq!(s, "aaaaaaaaaa");
        assert!(s.is_char_boundary(s.len()));
    }

    #[tokio::test]
    async fn filter_drops_x_hashtag_without_probe() {
        let out = filter_reachable_publisher_urls(vec![
            "https://x.com/hashtag/RustLang".into(),
            "https://x.com/rust4bio/status/2094894437818368170".into(),
        ])
        .await;
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("/status/"));
    }

    #[tokio::test]
    async fn filter_drops_unreachable_localhost_url() {
        let app = Router::new().route(
            "/dead",
            get(|| async { (axum::http::StatusCode::NOT_FOUND, "gone") }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr: SocketAddr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        let dead = format!("http://{addr}/dead");
        let out = filter_reachable_publisher_urls(vec![dead]).await;
        assert_eq!(out.len(), 0, "404 must not survive filter");
    }

    #[tokio::test]
    async fn filter_keeps_reachable_localhost_url() {
        let body = "word ".repeat(120);
        let app = Router::new().route(
            "/ok",
            get(move || {
                let b = body.clone();
                async move {
                    (
                        axum::http::StatusCode::OK,
                        format!("<html><body><article>{b}</article></body></html>"),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr: SocketAddr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        let ok = format!("http://{addr}/ok");
        let out = filter_reachable_publisher_urls(vec![ok.clone()]).await;
        assert_eq!(out, vec![ok]);
    }

    #[tokio::test]
    async fn finalize_clears_in_post_when_all_links_dead() {
        let app = Router::new().route(
            "/dead",
            get(|| async { (axum::http::StatusCode::NOT_FOUND, "gone") }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr: SocketAddr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        let dead = format!("http://{addr}/dead");
        let body = format!("Post prose.\n\n{dead}\n");
        let (_prose, opts) = finalize_reachable_link_options(&body, vec![dead.clone()]).await;
        assert_eq!(opts.len(), 0, "dead link must not remain in Link options");
    }

    #[tokio::test]
    async fn finalize_keeps_http_200_landing_and_refills_from_pool() {
        // Product landing / SPA shells are valid cites (no article-body gate).
        let body_ok = "word ".repeat(120);
        let app = Router::new()
            .route(
                "/shell",
                get(|| async {
                    (
                        axum::http::StatusCode::OK,
                        "<html><body><div id=\"root\">nav only</div></body></html>".to_string(),
                    )
                }),
            )
            .route(
                "/ok",
                get(move || {
                    let b = body_ok.clone();
                    async move {
                        (
                            axum::http::StatusCode::OK,
                            format!("<html><body><article>{b}</article></body></html>"),
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr: SocketAddr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        let shell = format!("http://{addr}/shell");
        let ok = format!("http://{addr}/ok");
        let (_prose, opts) = finalize_reachable_link_options_from_pool(
            "Post.\n",
            vec![shell.clone()],
            std::slice::from_ref(&ok),
        )
        .await;
        assert!(
            opts.iter().any(|u| u == &shell),
            "HTTP 200 landing must stay: {opts:?}"
        );
        assert_eq!(opts.first().map(String::as_str), Some(shell.as_str()));
    }

    #[test]
    fn require_link_options_floor_rejects_empty_and_scheme_only() {
        // DRAFT-20260831-000137: soft-warn alone saved Link:0 after http:// / https:// SERP junk.
        assert!(require_link_options_floor(&[]).is_err());
        assert!(
            require_link_options_floor(&["http://".into(), "https://".into(), "https://".into(),])
                .is_err()
        );
        let three = vec![
            "https://labs.sogeti.com/a".into(),
            "https://decrypt.co/1".into(),
            "https://techcrunch.com/c".into(),
        ];
        assert!(require_link_options_floor(&three).is_ok());
        // Soft target is 3; user refuse floor is 1 (1 or 2 Links still ship).
        assert!(require_link_options_floor(&three[..2]).is_ok());
        assert!(require_link_options_floor(&three[..1]).is_ok());
    }

    #[test]
    fn tweet_and_draft_link_floor_allow_one_publisher() {
        let x = "https://x.com/nineshoot/status/2094567713113059575";
        let brief = format!("Obscura Rust browser, Short punchy take, Link cite {x}");
        let one = vec![x.to_string()];
        assert!(require_tweet_link_options_floor(&brief, &one).is_ok());
        assert!(require_link_options_floor(&one).is_ok());
        let publisher_brief = "Obscura Rust browser, cite https://labs.sogeti.com/obscura";
        let one_pub = vec!["https://labs.sogeti.com/obscura".into()];
        assert!(require_tweet_link_options_floor(publisher_brief, &one_pub).is_ok());
    }

    #[test]
    fn propose_serp_junk_cannot_satisfy_link_floor() {
        let propose = "Propose one company-page LinkedIn post from corpus memory on this subject.\n\n\
Corpus grounding:\ncontext quality mush";
        let q = crate::sources::tweet_footer::web_search_query(
            "agentic coding 2026 practical guide big",
            propose,
        );
        assert_eq!(q, "agentic coding 2026 practical guide big");
        let extracted = crate::sources::url_hygiene::filter_publisher_urls(&[
            "http://".into(),
            "https://".into(),
        ]);
        assert!(
            extracted.is_empty(),
            "scheme-only EXTRACTED must not enter pack: {extracted:?}"
        );
        assert!(require_link_options_floor(&extracted).is_err());
    }

    #[test]
    fn require_ship_cite_rejects_empty_link_options() {
        let err =
            require_ship_cite("Prose only.\n", &[]).expect_err("empty options must fail accept");
        assert!(
            err.contains("No publisher Link") || err.contains("Link options"),
            "{err}"
        );
        assert!(require_ship_cite("Prose only.\n", &["  ".into()]).is_err());
    }

    #[test]
    fn accept_ship_one_x_link_option_without_three_in_pool() {
        let x = "https://x.com/nineshoot/status/2094567713113059575";
        let body = format!("Commentary beats.\n\n#Rust\n\n{x}\n");
        let opts = vec![x.to_string()];
        require_ship_cite(&body, &opts).expect("accept only checks ship cite, not link count");
    }

    #[test]
    fn require_ship_cite_accepts_operator_medium_url_without_link_options() {
        let url = "https://medium.com/%40andrelgcclaudino/rust-onnx-zero-copy-inference-shipping-models-without-the-c-c-tax-04642dabdbd4";
        let body = format!("Rust ONNX commentary.\n\n{url}\n");
        require_ship_cite(&body, &[]).expect("operator cite must not require HTTP access");
    }

    #[tokio::test]
    async fn require_ship_cite_does_not_probe_blocked_or_unreachable_links() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let requests = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&requests);
        let app = Router::new().route(
            "/blocked",
            get(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                async { axum::http::StatusCode::FORBIDDEN }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        let url = format!("http://{addr}/blocked");
        require_ship_cite("Commentary.\n", std::slice::from_ref(&url))
            .expect("HTTP 403 must not veto acceptance");
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        server.abort();
        server.await.expect_err("server aborted");
        require_ship_cite("Commentary.\n", &[url])
            .expect("an unreachable cite must not veto acceptance");
    }
}

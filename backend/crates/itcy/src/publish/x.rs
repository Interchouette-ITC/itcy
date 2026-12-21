// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! X/Twitter publisher after tweet BAT (playground soft ship; production via Brave).
//!
//! Paid X API user-context is available behind `ITCY_X_SHIP_VIA=api`.

use crate::publish::{
    PublishAuditStore, PublishAuditWrite, PublishError, PublishMode, PublishRequest, PublishResult,
};
use crate::sources::twitter::{TwitterCreds, load_twitter_creds};
use crate::sources::url_hygiene::{TWITTER_API_V2_BASE, X_PUBLIC_HANDLE, x_status_public_url};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tracing::{info, warn};

/// Request for one X post (text + optional quote tweet or threaded reply).
#[derive(Debug, Clone)]
pub struct XPublishRequest {
    pub tweet_id: Option<String>,
    pub pubs_pr_number: Option<u64>,
    pub body: String,
    pub quote_tweet_id: Option<String>,
    /// When set, ship as a threaded reply under this status (not a new root / quote).
    pub in_reply_to_tweet_id: Option<String>,
}

/// Resolves X ship mode: `ITCY_X_PUBLISH_MODE` → `[x].publish_mode` → `fallback`.
///
/// # Errors
///
/// Returns [`PublishError::Config`] when the mode string is unknown.
pub fn resolve_x_publish_mode(fallback: &str) -> Result<PublishMode, PublishError> {
    if let Ok(raw) = std::env::var("ITCY_X_PUBLISH_MODE") {
        let raw = raw.trim();
        if !raw.is_empty() {
            return PublishMode::parse(raw);
        }
    }
    if let Some(from_disk) = crate::publish::read_section_publish_mode_from_config_toml("x") {
        return PublishMode::parse(&from_disk);
    }
    PublishMode::parse(fallback)
}

/// Ships a tweet after BAT. Playground by default; production uses Brave (API via env later).
///
/// # Errors
///
/// Returns [`PublishError`] when mode, credentials, Brave, or the X HTTP call fail.
pub async fn ship_x_post(
    state_db_path: impl AsRef<Path>,
    mode_fallback: &str,
    mut request: XPublishRequest,
    mode_override: Option<PublishMode>,
) -> Result<PublishResult, PublishError> {
    let mode = match mode_override {
        Some(m) => m,
        None => resolve_x_publish_mode(mode_fallback)?,
    };
    prepare_x_publish_request(&mut request);
    info!(
        mode = mode.as_str(),
        tweet_id = request.tweet_id.as_deref().unwrap_or(""),
        quote = request.quote_tweet_id.as_deref().unwrap_or(""),
        in_reply_to = request.in_reply_to_tweet_id.as_deref().unwrap_or(""),
        "publish: x ship starting"
    );
    let audit = PublishAuditStore::open(state_db_path.as_ref())
        .map_err(|e| PublishError::Other(e.to_string()))?;
    if mode == PublishMode::Production
        && let Some(id) = request.tweet_id.as_deref()
    {
        let post_id = crate::bat::pack::tweet_id_to_xpost_id(id).unwrap_or_else(|| id.to_string());
        let tweet_id = crate::bat::pack::xpost_id_to_tweet_id(id).unwrap_or_else(|| id.to_string());
        let unresolved = if trim_opt_id(request.in_reply_to_tweet_id.as_deref()).is_some() {
            audit.unresolved_x_reply(id)
        } else {
            audit.unresolved_x_partial(&post_id, &tweet_id)
        }
        .map_err(|e| PublishError::Other(e.to_string()))?;
        if let Some(previous) = unresolved {
            return Err(PublishError::Other(format!(
                "refusing to repost an unresolved {}; verify and recover the existing post first: {previous}",
                if trim_opt_id(request.in_reply_to_tweet_id.as_deref()).is_some() {
                    "X reply submission"
                } else {
                    "partial X thread"
                }
            )));
        }
        if let Some(previous) = audit
            .latest_x_success(&post_id, &tweet_id)
            .map_err(|e| PublishError::Other(e.to_string()))?
        {
            return Ok(PublishResult {
                mode,
                linkedin_urn: previous.linkedin_urn,
                linkedin_url: previous.linkedin_url,
                detail: previous.detail,
            });
        }
    }
    let linkedin_req = PublishRequest {
        draft_id: request.tweet_id.clone(),
        pubs_pr_number: request.pubs_pr_number,
        body: request.body.clone(),
    };
    match ship_x_inner(mode, &request).await {
        Ok(result) => {
            if let Err(e) = audit.insert(&PublishAuditWrite::from_ok(&linkedin_req, &result)) {
                warn!(error = %e, "publish: x audit insert failed after ok ship");
            }
            info!(detail = %result.detail, "publish: x ship ok");
            Ok(result)
        }
        Err(err) => {
            if let Err(e) = audit.insert(&PublishAuditWrite::from_err(&linkedin_req, mode, &err)) {
                warn!(error = %e, "publish: x audit insert failed after ship error");
            }
            Err(err)
        }
    }
}

async fn ship_x_inner(
    mode: PublishMode,
    request: &XPublishRequest,
) -> Result<PublishResult, PublishError> {
    let (_, reply) = ship_request_texts(request)?;
    let parent = trim_opt_id(request.in_reply_to_tweet_id.as_deref());
    reject_quote_with_in_reply(request.quote_tweet_id.as_deref(), parent)?;
    reject_overflow_with_in_reply(parent, reply.is_some())?;
    match mode {
        PublishMode::Playground => playground_x_post(request),
        PublishMode::Production => production_x_post(request).await,
    }
}

fn playground_x_post(request: &XPublishRequest) -> Result<PublishResult, PublishError> {
    let slug = request
        .tweet_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .or(request.in_reply_to_tweet_id.as_deref())
        .filter(|s| !s.is_empty())
        .map_or_else(|| "unknown".into(), |s| s.replace(['/', ' '], "-"));
    let status_id = format!("playground-{slug}");
    let url = x_status_public_url(&status_id);
    let (_, overflow) = ship_request_texts(request)?;
    let reply = overflow.map(|_| format!("{url}-2"));
    let mut detail = x_ship_detail(
        Some(&url),
        request.quote_tweet_id.as_deref(),
        reply.as_deref(),
    );
    detail = append_in_reply_detail(detail, trim_opt_id(request.in_reply_to_tweet_id.as_deref()));
    Ok(PublishResult {
        mode: PublishMode::Playground,
        linkedin_urn: Some(status_id),
        linkedin_url: Some(url),
        detail,
    })
}

async fn production_x_post(request: &XPublishRequest) -> Result<PublishResult, PublishError> {
    let via = std::env::var("ITCY_X_SHIP_VIA")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if via == "api" {
        return api_x_post(request).await;
    }
    brave_x_post(request).await
}

async fn brave_x_post(request: &XPublishRequest) -> Result<PublishResult, PublishError> {
    let in_reply_to = trim_opt_id(request.in_reply_to_tweet_id.as_deref());
    reject_quote_with_in_reply(request.quote_tweet_id.as_deref(), in_reply_to)?;
    let (text, reply) = ship_request_texts(request)?;
    reject_overflow_with_in_reply(in_reply_to, reply.is_some())?;
    let script = resolve_post_twitter_cmd().ok_or_else(|| {
        PublishError::Other("scripts/post-twitter.sh not found (Brave X ship)".into())
    })?;
    let (tmp_path, reply_path) = write_brave_text_files(&text, reply.as_deref())?;
    let mut cmd = Command::new(&script);
    cmd.arg(&tmp_path);
    if let Some(qid) = trim_opt_id(request.quote_tweet_id.as_deref()) {
        cmd.arg(qid);
    }
    if let Some(path) = reply_path.as_ref() {
        cmd.env("ITCY_TWITTER_REPLY_TEXT_FILE", path);
    }
    if let Some(parent) = in_reply_to {
        cmd.env("ITCY_TWITTER_IN_REPLY_TO_STATUS_ID", parent);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    info!(script = %script.display(), "publish: x Brave ship starting");
    let out = cmd
        .output()
        .await
        .map_err(|e| PublishError::Other(format!("Brave post spawn: {e}")))?;
    let _ = std::fs::remove_file(&tmp_path);
    if let Some(path) = reply_path.as_ref() {
        let _ = std::fs::remove_file(path);
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        return Err(PublishError::Other(format!(
            "Brave X post failed (exit {:?}): {stderr} {stdout}",
            out.status.code()
        )));
    }
    brave_result_from_stdout(&stdout, &stderr, request, in_reply_to)
}

fn trim_opt_id(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn reject_quote_with_in_reply(
    quote: Option<&str>,
    in_reply_to: Option<&str>,
) -> Result<(), PublishError> {
    if in_reply_to.is_some() && trim_opt_id(quote).is_some() {
        return Err(PublishError::Other(
            "X ship cannot set both quote_tweet_id and in_reply_to_tweet_id".into(),
        ));
    }
    Ok(())
}

fn reject_overflow_with_in_reply(
    in_reply_to: Option<&str>,
    has_overflow_reply: bool,
) -> Result<(), PublishError> {
    if in_reply_to.is_some() && has_overflow_reply {
        return Err(PublishError::Other(
            "threaded reply ship expects a single tweet body (no overflow self-reply file)".into(),
        ));
    }
    Ok(())
}

fn write_brave_text_files(
    text: &str,
    reply: Option<&str>,
) -> Result<(PathBuf, Option<PathBuf>), PublishError> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_path = std::env::temp_dir().join(format!("itcy-x-post-{stamp}.txt"));
    let reply_path = reply.map(|_| std::env::temp_dir().join(format!("itcy-x-reply-{stamp}.txt")));
    std::fs::write(&tmp_path, text.as_bytes())
        .map_err(|e| PublishError::Other(format!("write tweet file: {e}")))?;
    if let (Some(path), Some(body)) = (reply_path.as_ref(), reply) {
        std::fs::write(path, body.as_bytes())
            .map_err(|e| PublishError::Other(format!("write reply file: {e}")))?;
    }
    Ok((tmp_path, reply_path))
}

fn append_in_reply_detail(mut detail: String, parent: Option<&str>) -> String {
    if let Some(parent) = parent {
        detail = format!("{detail}; reply to https://x.com/i/status/{parent}");
    }
    detail
}

fn brave_result_from_stdout(
    stdout: &str,
    stderr: &str,
    request: &XPublishRequest,
    in_reply_to: Option<&str>,
) -> Result<PublishResult, PublishError> {
    let parsed: serde_json::Value = serde_json::from_str(stdout).map_err(|e| {
        PublishError::Other(format!(
            "partial X thread: root=unresolved; Brave returned invalid post confirmation: {e}; stdout={stdout}; stderr={stderr}; verify before retrying"
        ))
    })?;
    if parsed.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        let detail = parsed
            .get("detail")
            .and_then(|v| v.as_str())
            .unwrap_or(stdout);
        return Err(PublishError::Other(format!(
            "Brave X post refused: {detail}"
        )));
    }
    let quote_id = trim_opt_id(request.quote_tweet_id.as_deref());
    let (id, public) = posted_status_from_brave(&parsed, quote_id).ok_or_else(|| {
        PublishError::Other(
            "partial X thread: root=unresolved; Brave reported success without a valid posted status; verify before retrying".into()
        )
    })?;
    let reply_url = parsed
        .get("reply_url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if ship_request_texts(request)?.1.is_some() {
        let reply_id = parsed
            .get("reply_status_id")
            .and_then(serde_json::Value::as_str);
        if !reply_id.is_some_and(|rid| {
            !rid.is_empty()
                && rid != id
                && rid.bytes().all(|b| b.is_ascii_digit())
                && reply_url
                    .and_then(crate::sources::url_hygiene::x_status_id)
                    .as_deref()
                    == Some(rid)
        }) {
            return Err(PublishError::Other(format!(
                "partial X thread: root={id} url={public}; Brave did not confirm the expected reply; verify before recovery, do not repost root"
            )));
        }
    }
    let detail = append_in_reply_detail(
        x_ship_detail(Some(&public), quote_id, reply_url),
        in_reply_to,
    );
    Ok(PublishResult {
        mode: PublishMode::Production,
        linkedin_urn: Some(id),
        linkedin_url: Some(public),
        detail,
    })
}

/// When the ship body already has an X status URL (operator Link), clear
/// `quote_tweet_id`. X will quote from that URL in the text. A separate quote
/// composer would strip the same URL and fight the Link choice.
fn prepare_x_publish_request(request: &mut XPublishRequest) {
    if ship_body_has_x_status_url(&request.body) {
        request.quote_tweet_id = None;
    }
}

fn ship_body_has_x_status_url(body: &str) -> bool {
    tweet_text_for_api(body)
        .lines()
        .any(|l| crate::sources::url_hygiene::is_x_status_url(l.trim()))
}

#[cfg(test)]
fn ship_texts(body: &str) -> Result<(String, Option<String>), PublishError> {
    ship_texts_for_surface(body, false)
}

fn ship_texts_for_surface(
    body: &str,
    is_reply: bool,
) -> Result<(String, Option<String>), PublishError> {
    let mut iter = checked_tweet_texts(body, !is_reply)?
        .into_iter()
        .filter(|s| !s.trim().is_empty());
    let first = iter
        .next()
        .ok_or_else(|| PublishError::Other("empty tweet text after footer strip".into()))?;
    if !crate::sources::tweet_thread::fits_x_limit(&first) {
        return Err(PublishError::Other(format!(
            "refusing to ship: root tweet is {} weighted chars (X limit {})",
            crate::sources::tweet_thread::x_weighted_len(&first),
            crate::sources::tweet_thread::X_CHAR_LIMIT
        )));
    }
    let reply = iter.next();
    if iter.next().is_some() {
        return Err(PublishError::Other(
            "refusing to ship more than two tweets".into(),
        ));
    }
    if let Some(ref r) = reply
        && !crate::sources::tweet_thread::fits_x_limit(r)
    {
        return Err(PublishError::Other(format!(
            "refusing to ship: reply tweet is {} weighted chars (X limit {})",
            crate::sources::tweet_thread::x_weighted_len(r),
            crate::sources::tweet_thread::X_CHAR_LIMIT
        )));
    }
    let own_at = format!("@{X_PUBLIC_HANDLE}");
    let own_at_lower = own_at.to_ascii_lowercase();
    if std::iter::once(&first)
        .chain(reply.iter())
        .any(|part| part.to_ascii_lowercase().contains(&own_at_lower))
    {
        return Err(PublishError::Other(format!(
            "refusing to ship: tweet text still contains {own_at} (own-handle spam)"
        )));
    }
    Ok((first, reply))
}

fn ship_request_texts(request: &XPublishRequest) -> Result<(String, Option<String>), PublishError> {
    if trim_opt_id(request.in_reply_to_tweet_id.as_deref()).is_none() {
        return ship_texts_for_surface(&request.body, false);
    }
    let disclosure = request.body.lines().last().unwrap_or("").trim();
    let rest = disclosure
        .strip_prefix(crate::llm::disclosure::DISCLOSURE_PREFIX)
        .ok_or_else(|| {
            PublishError::Other("X reply is missing its AI model and token disclosure".into())
        })?;
    let (model, counts) = rest
        .rsplit_once(" - tokens in:")
        .ok_or_else(|| PublishError::Other("X reply has an invalid AI disclosure".into()))?;
    let (input, output) = counts
        .split_once(" out:")
        .ok_or_else(|| PublishError::Other("X reply has an invalid AI disclosure".into()))?;
    if model.trim().is_empty()
        || input.is_empty()
        || output.is_empty()
        || !input.bytes().all(|c| c.is_ascii_digit())
        || !output.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(PublishError::Other(
            "X reply has an invalid AI disclosure".into(),
        ));
    }
    let text = request
        .body
        .trim()
        .strip_suffix(disclosure)
        .and_then(|prefix| prefix.strip_suffix("\n\n"))
        .ok_or_else(|| {
            PublishError::Other(
                "X reply disclosure must follow the reply in a separate paragraph".into(),
            )
        })?;
    if text.trim().is_empty() {
        return Err(PublishError::Other("empty X reply text".into()));
    }
    if crate::sources::tweet_footer::normalize_malformed_hashtags(text) != text {
        return Err(PublishError::Other(
            "tweet contains a malformed #@ hashtag; /rework before approval or publishing".into(),
        ));
    }
    if !crate::sources::tweet::tweet_has_commentary_beats(text) {
        return Err(PublishError::Other(
            "tweet has no commentary beyond hashtags, mentions, or links; /rework before approval or publishing".into(),
        ));
    }
    if crate::llm::sanitize_itcy_text(text) != text {
        return Err(PublishError::Other(
            "tweet requires text hygiene rework before publishing; approved text was not changed"
                .into(),
        ));
    }
    if text
        .to_ascii_lowercase()
        .contains(&format!("@{X_PUBLIC_HANDLE}").to_ascii_lowercase())
    {
        return Err(PublishError::Other(format!(
            "refusing to ship: tweet text still contains @{X_PUBLIC_HANDLE} (own-handle spam)"
        )));
    }
    if text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || matches!(c, '\u{fffe}' | '\u{feff}' | '\u{ffff}')
    }) {
        return Err(PublishError::Other(
            "tweet contains invalid control characters".into(),
        ));
    }
    let full = request.body.trim();
    if !crate::sources::tweet_thread::fits_x_limit(full) {
        return Err(PublishError::Other(format!(
            "refusing to ship: reply including AI disclosure is {} weighted chars (X limit {}); shorten the reply",
            crate::sources::tweet_thread::x_weighted_len(full),
            crate::sources::tweet_thread::X_CHAR_LIMIT
        )));
    }
    Ok((full.to_string(), None))
}

pub fn validate_x_reply_payload(body: &str) -> Result<(), PublishError> {
    let request = XPublishRequest {
        tweet_id: None,
        pubs_pr_number: None,
        body: body.to_string(),
        quote_tweet_id: None,
        in_reply_to_tweet_id: Some("validation".into()),
    };
    ship_request_texts(&request)?;
    Ok(())
}

fn resolve_post_twitter_cmd() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("ITCY_TWITTER_POST_CMD") {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    [
        PathBuf::from("scripts/post-twitter.sh"),
        PathBuf::from("../scripts/post-twitter.sh"),
        crate::paths::product_join("scripts/post-twitter.sh"),
    ]
    .into_iter()
    .find(|c| c.is_file())
}

async fn api_x_post(request: &XPublishRequest) -> Result<PublishResult, PublishError> {
    let creds = load_twitter_creds().map_err(|e| PublishError::Credentials(e.to_string()))?;
    if creds.has_bearer() && !creds.has_user_context() {
        return Err(PublishError::Credentials(
            "app-only TWITTER_BEARER cannot tweet; set TWITTER_API_KEY / TWITTER_API_SECRET / TWITTER_ACCESS_TOKEN / TWITTER_ACCESS_TOKEN_SECRET in .twitter (or omit ITCY_X_SHIP_VIA=api to use Brave)"
                .into(),
        ));
    }
    if !creds.has_user_context() {
        return Err(PublishError::Credentials(
            "X API ship needs user-context secrets in .twitter (or omit ITCY_X_SHIP_VIA=api to use Brave)"
                .into(),
        ));
    }
    let in_reply_to = trim_opt_id(request.in_reply_to_tweet_id.as_deref());
    reject_quote_with_in_reply(request.quote_tweet_id.as_deref(), in_reply_to)?;
    let (text, reply) = ship_request_texts(request)?;
    reject_overflow_with_in_reply(in_reply_to, reply.is_some())?;
    let mut payload = serde_json::json!({ "text": text });
    if let Some(qid) = trim_opt_id(request.quote_tweet_id.as_deref()) {
        payload["quote_tweet_id"] = serde_json::Value::String(qid.to_string());
    }
    if let Some(parent) = in_reply_to {
        payload["reply"] = serde_json::json!({ "in_reply_to_tweet_id": parent });
    }
    let url = format!("{TWITTER_API_V2_BASE}/tweets");
    let auth = oauth1_header("POST", &url, &creds)?;
    let http = reqwest::Client::new();
    let resp = http
        .post(&url)
        .header("Authorization", auth)
        .header("Content-Type", "application/json")
        .json(&payload)
        .send()
        .await
        .map_err(|e| PublishError::Http(e.to_string()))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(PublishError::Http(format!("X tweets API {status}: {body}")));
    }
    let id = parse_created_tweet_id(&body).ok_or_else(|| PublishError::Other(
        "partial X thread: root=unresolved; X accepted the root but returned no status id; verify the account before recovery, do not repost root".into()
    ))?;
    let public = x_status_public_url(&id);
    let reply_url = if let Some(reply_text) = reply {
        let rid = api_reply_tweet(&http, &creds, &id, &reply_text)
            .await
            .map_err(|e| PublishError::Other(format!(
                "partial X thread: root={id} url={public}; reply failed: {e}; do not repost root, recover the reply explicitly"
            )))?;
        Some(x_status_public_url(&rid))
    } else {
        None
    };
    let detail = append_in_reply_detail(
        x_ship_detail(
            Some(&public),
            request.quote_tweet_id.as_deref(),
            reply_url.as_deref(),
        ),
        in_reply_to,
    );
    Ok(PublishResult {
        mode: PublishMode::Production,
        linkedin_urn: Some(id),
        linkedin_url: Some(public),
        detail,
    })
}

async fn api_reply_tweet(
    http: &reqwest::Client,
    creds: &TwitterCreds,
    parent_id: &str,
    text: &str,
) -> Result<String, PublishError> {
    let payload = serde_json::json!({
        "text": text,
        "reply": { "in_reply_to_tweet_id": parent_id }
    });
    let url = format!("{TWITTER_API_V2_BASE}/tweets");
    let auth = oauth1_header("POST", &url, creds)?;
    let resp = http
        .post(&url)
        .header("Authorization", auth)
        .header("Content-Type", "application/json")
        .json(&payload)
        .send()
        .await
        .map_err(|e| PublishError::Http(e.to_string()))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(PublishError::Http(format!("X reply API {status}: {body}")));
    }
    parse_created_tweet_id(&body).ok_or_else(|| {
        PublishError::Other(
            "X accepted reply but returned no status id; verify before retrying".into(),
        )
    })
}

/// Drop Slack footer / ID header; keep tweet text (+ publisher / X status URL).
/// Operator Link:1 stays in the body. Quote is a separate field (`quote_tweet_id`).
#[must_use]
pub fn tweet_text_for_api(body: &str) -> String {
    crate::llm::sanitize_itcy_text(&tweet_text_without_chrome(body))
}

fn tweet_text_without_chrome(body: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        if is_tweet_operator_chrome(t) {
            if is_tweet_footer_break(t) {
                break;
            }
            continue;
        }
        lines.push(line);
    }
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let joined = lines.join("\n").trim().to_string();
    let joined = crate::sources::tweet_footer::join_soft_wrap_lines(&joined);
    crate::sources::tweet_footer::strip_own_x_handle(&joined)
}

fn is_tweet_operator_chrome(t: &str) -> bool {
    t.starts_with("Tweet ID:")
        || t.starts_with("XPOST ID:")
        || t.starts_with("Cite")
        || t.starts_with("Link:")
        || t.starts_with("X:")
        || t.starts_with("Quote")
        || t.starts_with("Swap:")
        || t.starts_with("Numbered URLs after")
        || t.starts_with("0 = no cite")
        || t.starts_with("0 = no link")
        || t.starts_with("Written by AI")
        || t.starts_with("Sources")
        || crate::sources::tweet_thread::is_thread_chrome_line(t)
        || (t.chars().next().is_some_and(|c| c.is_ascii_digit()) && t.contains("http"))
}

fn is_tweet_footer_break(t: &str) -> bool {
    t.starts_with("Cite")
        || t.starts_with("Link:")
        || t.starts_with("X:")
        || t.starts_with("Quote")
        || t.starts_with("Swap:")
        || t.starts_with("Numbered URLs after")
        || t.starts_with("0 = no cite")
        || t.starts_with("0 = no link")
        || t.starts_with("Written by AI")
        || t.starts_with("Sources")
}

/// Root tweet first; optional reply second (tags + publisher URL when over 280).
///
/// # Errors
///
/// Rejects invalid approved prose or content without a complete two-tweet layout.
pub fn tweet_texts_for_api(body: &str) -> Result<Vec<String>, PublishError> {
    checked_tweet_texts(body, true)
}

fn checked_tweet_texts(body: &str, enforce_prose_style: bool) -> Result<Vec<String>, PublishError> {
    let text = tweet_text_without_chrome(body);
    if crate::sources::tweet_footer::normalize_malformed_hashtags(&text) != text {
        return Err(PublishError::Other(
            "tweet contains a malformed #@ hashtag; /rework before approval or publishing".into(),
        ));
    }
    if !crate::sources::tweet::tweet_has_commentary_beats(&text) {
        return Err(PublishError::Other(
            "tweet has no commentary beyond hashtags, mentions, or links; /rework before approval or publishing".into(),
        ));
    }
    if enforce_prose_style && crate::llm::prose::normalize_publication_prose(&text) != text {
        return Err(PublishError::Other(
            "tweet has invalid punctuation or paragraph boundaries around closing emoji; /rework before approval or publishing".into()
        ));
    }
    if crate::llm::sanitize_itcy_text(&text) != text {
        return Err(PublishError::Other(
            "tweet requires text hygiene rework before publishing; approved text was not changed"
                .into(),
        ));
    }
    crate::sources::tweet_thread::layout_x_thread(&text)
        .map_err(|e| PublishError::Other(e.to_string()))
}

/// Display the exact checked layout without adding preview chrome to stored/public prose.
///
/// # Errors
///
/// Returns the same validation errors as publishing.
pub fn tweet_preview_for_operator(body: &str) -> Result<String, PublishError> {
    let parts = tweet_texts_for_api(body)?;
    Ok(parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            format!(
                "Tweet {}/{} ({} / 280 weighted)\n```\n{part}\n```",
                i + 1,
                parts.len(),
                crate::sources::tweet_thread::x_weighted_len(part)
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n"))
}

fn posted_status_from_brave(
    parsed: &serde_json::Value,
    quote_id: Option<&str>,
) -> Option<(String, String)> {
    let id = parsed
        .get("status_id")
        .and_then(serde_json::Value::as_str)?;
    let id = id.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let public = parsed
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| x_status_public_url(id), ToOwned::to_owned);
    if is_quote_source_url(id, &public, quote_id) {
        return None;
    }
    Some((id.to_string(), public))
}

fn is_quote_source_url(id: &str, url: &str, quote_id: Option<&str>) -> bool {
    let Some(qid) = quote_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    id == qid || crate::sources::url_hygiene::x_status_id(url).as_deref() == Some(qid)
}

fn x_ship_detail(
    posted_url: Option<&str>,
    quote_id: Option<&str>,
    reply_url: Option<&str>,
) -> String {
    let posted = posted_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Posted (tweet URL unresolved)");
    let mut lines = vec![posted.to_string()];
    if let Some(reply) = reply_url.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("Reply {reply}"));
    }
    if let Some(qid) = quote_id.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("Quote of https://x.com/i/status/{qid}"));
    }
    lines.join("\n")
}

fn parse_created_tweet_id(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v.get("data")?
        .get("id")?
        .as_str()
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        .map(ToString::to_string)
}

fn oauth1_header(method: &str, url: &str, creds: &TwitterCreds) -> Result<String, PublishError> {
    let ck = creds.api_key.as_deref().unwrap_or("");
    let cs = creds.api_secret.as_deref().unwrap_or("");
    let token = creds.access_token.as_deref().unwrap_or("");
    let ts = creds.access_token_secret.as_deref().unwrap_or("");
    let nonce = format!("{}{}", unix_secs(), std::process::id());
    let timestamp = unix_secs().to_string();
    let mut params = vec![
        ("oauth_consumer_key", ck.to_string()),
        ("oauth_nonce", nonce),
        ("oauth_signature_method", "HMAC-SHA1".into()),
        ("oauth_timestamp", timestamp),
        ("oauth_token", token.to_string()),
        ("oauth_version", "1.0".into()),
    ];
    params.sort_by(|a, b| a.0.cmp(b.0));
    let param_str = params
        .iter()
        .map(|(k, v)| format!("{}={}", pct(k), pct(v)))
        .collect::<Vec<_>>()
        .join("&");
    let base = format!("{}&{}&{}", pct(method), pct(url), pct(&param_str));
    let signing_key = format!("{}&{}", pct(cs), pct(ts));
    let mut mac = Hmac::<Sha1>::new_from_slice(signing_key.as_bytes())
        .map_err(|e| PublishError::Other(format!("hmac: {e}")))?;
    mac.update(base.as_bytes());
    let sig = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    params.push(("oauth_signature", sig));
    let mut header = String::from("OAuth ");
    for (i, (k, v)) in params.iter().enumerate() {
        if i > 0 {
            header.push_str(", ");
        }
        let _ = write!(header, "{k}=\"{}\"", pct(v));
    }
    Ok(header)
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn pct(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if matches!(
            b,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~'
        ) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_hashtag_in_stored_tweet_blocks_preview_and_publish() {
        let body = "Tweet ID: TWEET-1\n\nRune is fast. 🦉\n\n#Rust #@opencode\n\nLink: 0";
        let error = tweet_texts_for_api(body).unwrap_err().to_string();
        assert!(error.contains("malformed #@ hashtag"), "{error}");
        assert!(tweet_preview_for_operator(body).is_err());
    }

    #[test]
    fn repaired_rune_draft_preserves_complete_text_and_cite() {
        let text = "OpenCode Rune chooses a native framework 🦉 over Electron for snappy runs, so this Rust rewrite really feels like a breath of fresh air. 🦀\n\nBuilders who need raw speed can now try the early Rune build before it hits wide release. 🚀\n\n#Rust #Desktop #opencode\n\nhttps://x.com/opencode/status/2126433856370638952";
        let body = format!("Tweet ID: TWEET-20261202-000279\n\n{text}\n\nLink: 1");
        let parts = tweet_texts_for_api(&body).expect("repaired tweet must be publishable");
        assert_eq!(
            parts,
            [
                "OpenCode Rune chooses a native framework 🦉 over Electron for snappy runs, so this Rust rewrite really feels like a breath of fresh air. 🦀",
                "Builders who need raw speed can now try the early Rune build before it hits wide release. 🚀\n\n#Rust #Desktop #opencode\n\nhttps://x.com/opencode/status/2126433856370638952"
            ]
        );
        assert_eq!(
            parts.join("\n\n").split_whitespace().collect::<Vec<_>>(),
            text.split_whitespace().collect::<Vec<_>>()
        );
        assert!(
            parts
                .iter()
                .all(|part| crate::sources::tweet_thread::fits_x_limit(part))
        );
    }

    #[tokio::test]
    async fn partial_thread_audit_blocks_production_retry() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("publish.db");
        let request = XPublishRequest {
            tweet_id: Some("TWEET-20261125-000263".into()),
            pubs_pr_number: None,
            body: "x".repeat(600),
            quote_tweet_id: None,
            in_reply_to_tweet_id: None,
        };
        let audit = PublishAuditStore::open(&db_path).unwrap();
        audit
            .insert(&PublishAuditWrite::from_err(
                &PublishRequest {
                    draft_id: request.tweet_id.clone(),
                    pubs_pr_number: None,
                    body: request.body.clone(),
                },
                PublishMode::Production,
                &PublishError::Other("partial X thread: root=123; reply failed".into()),
            ))
            .unwrap();
        let error = ship_x_post(
            &db_path,
            "production",
            request,
            Some(PublishMode::Production),
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("refusing to repost an unresolved partial X thread")
        );
        assert!(error.to_string().contains("root=123"));
    }

    #[tokio::test]
    async fn unresolved_reply_submission_blocks_retry_and_success_is_reused() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("publish.db");
        let audit = PublishAuditStore::open(&db_path).unwrap();
        let request = XPublishRequest {
            tweet_id: Some("XREPLY-1".into()),
            pubs_pr_number: None,
            body: "invalid text".into(),
            quote_tweet_id: None,
            in_reply_to_tweet_id: Some("2129323336455077978".into()),
        };
        let audit_request = PublishRequest {
            draft_id: request.tweet_id.clone(),
            pubs_pr_number: None,
            body: request.body.clone(),
        };
        for error in [
            "reply posted but could not resolve status under 2129323336455077978",
            "X reply submission outcome unknown; verify before retrying",
            "reply 123 could not be confirmed under parent 456",
            "partial X thread: root=unresolved; Brave reported success without a valid posted status",
        ] {
            audit
                .insert(&PublishAuditWrite::from_err(
                    &audit_request,
                    PublishMode::Production,
                    &PublishError::Other(error.into()),
                ))
                .unwrap();
            let result = ship_x_post(
                &db_path,
                "production",
                request.clone(),
                Some(PublishMode::Production),
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(
                result.contains("refusing to repost an unresolved X reply"),
                "{result}"
            );
        }
        let previous = PublishResult {
            mode: PublishMode::Production,
            linkedin_urn: Some("2129575769030697016".into()),
            linkedin_url: Some("https://x.com/Interchouette/status/2129575769030697016".into()),
            detail: "verified reply".into(),
        };
        audit
            .insert(&PublishAuditWrite::from_ok(&audit_request, &previous))
            .unwrap();
        let result = ship_x_post(
            &db_path,
            "production",
            request,
            Some(PublishMode::Production),
        )
        .await
        .unwrap();
        assert_eq!(result.linkedin_url, previous.linkedin_url);
    }

    #[tokio::test]
    async fn successful_x_ship_is_reused_on_retry() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("publish.db");
        let audit = PublishAuditStore::open(&db_path).unwrap();
        let previous = PublishResult {
            mode: PublishMode::Production,
            linkedin_urn: Some("123".into()),
            linkedin_url: Some("https://x.com/Interchouette/status/123".into()),
            detail: "existing thread".into(),
        };
        audit
            .insert(&PublishAuditWrite::from_ok(
                &PublishRequest {
                    draft_id: Some("XPOST-20261202-000279".into()),
                    pubs_pr_number: Some(262),
                    body: "approved".into(),
                },
                &previous,
            ))
            .unwrap();
        let result = ship_x_post(
            &db_path,
            "production",
            XPublishRequest {
                tweet_id: Some("TWEET-20261202-000279".into()),
                pubs_pr_number: Some(262),
                body: "x".repeat(600),
                quote_tweet_id: None,
                in_reply_to_tweet_id: None,
            },
            Some(PublishMode::Production),
        )
        .await
        .unwrap();
        assert_eq!(result.linkedin_urn, previous.linkedin_urn);
        assert_eq!(result.detail, previous.detail);
    }

    fn ship_text_has_x_status(body: &str) -> bool {
        tweet_text_for_api(body)
            .lines()
            .any(|l| crate::sources::url_hygiene::is_x_status_url(l.trim()))
    }

    #[test]
    fn playground_records_quote_vs_link() {
        let link = playground_x_post(&XPublishRequest {
            tweet_id: Some("TWEET-20260813-000001".into()),
            pubs_pr_number: Some(1),
            body: "hi".into(),
            quote_tweet_id: None,
            in_reply_to_tweet_id: None,
        })
        .unwrap();
        assert!(link.linkedin_url.unwrap().contains("Interchouette"));
        assert!(link.detail.contains("https://x.com/Interchouette/status/"));
        assert!(!link.detail.contains("Quote of"));
        let quote = playground_x_post(&XPublishRequest {
            tweet_id: Some("TWEET-20260813-000001".into()),
            pubs_pr_number: Some(1),
            body: "hi".into(),
            quote_tweet_id: Some("99".into()),
            in_reply_to_tweet_id: None,
        })
        .unwrap();
        assert!(quote.linkedin_url.unwrap().contains("Interchouette"));
        assert!(quote.detail.contains("https://x.com/Interchouette/status/"));
        assert!(quote.detail.contains("Quote of https://x.com/i/status/99"));
        assert!(!quote.detail.contains("x.com/someone"));
        let threaded = playground_x_post(&XPublishRequest {
            tweet_id: None,
            pubs_pr_number: None,
            body: "owl reply\n\nWritten by AI - ITCy - model ollama/llama3.1:8b - tokens in:284 out:37".into(),
            quote_tweet_id: None,
            in_reply_to_tweet_id: Some("2092338421779796069".into()),
        })
        .unwrap();
        assert!(
            threaded
                .detail
                .contains("reply to https://x.com/i/status/2092338421779796069")
        );
    }

    #[test]
    fn x_reply_ship_payload_keeps_disclosure_and_counts_its_weight() {
        let footer = "Written by AI - ITCy - model ollama/llama3.1:8b - tokens in:284 out:37";
        let mut request = XPublishRequest {
            tweet_id: Some("XREPLY-1".into()),
            pubs_pr_number: None,
            body: format!("Thanks for the introduction. 🦉\n\n{footer}"),
            quote_tweet_id: None,
            in_reply_to_tweet_id: Some("123".into()),
        };
        let (text, overflow) = ship_request_texts(&request).unwrap();
        assert_eq!(text, request.body);
        assert!(overflow.is_none());
        request.body = "Thanks for the introduction. 🦉".into();
        assert!(
            ship_request_texts(&request)
                .unwrap_err()
                .to_string()
                .contains("missing")
        );
        request.body = format!("{}.\n\n{footer}", "a".repeat(220));
        assert!(
            ship_request_texts(&request)
                .unwrap_err()
                .to_string()
                .contains("including AI disclosure")
        );
        request.in_reply_to_tweet_id = None;
        request.body = format!("Normal root post.\n\n{footer}");
        assert_eq!(ship_request_texts(&request).unwrap().0, "Normal root post.");
    }

    #[test]
    fn x_reply_preserves_prose_that_tweet_chrome_would_modify() {
        let footer = "Written by AI - ITCy - model fixture/model - tokens in:12 out:8";
        for prose in [
            "La technologie change les métiers.\nLes gens restent essentiels. 🦉",
            "Citer les chiffres ne suffit pas. 🦉",
            "Sources utiles pour éclairer le débat. 🦉",
            "1. https://example.com/a\nLes preuves comptent. 🦉",
        ] {
            let body = format!("{prose}\n\n{footer}");
            let request = XPublishRequest {
                tweet_id: None,
                pubs_pr_number: None,
                body: body.clone(),
                quote_tweet_id: None,
                in_reply_to_tweet_id: Some("123".into()),
            };
            assert_eq!(ship_request_texts(&request).unwrap().0, body);
            assert!(validate_x_reply_payload(&body).is_ok());
        }
    }

    #[test]
    fn brave_json_ignores_quote_source_as_posted() {
        let v = serde_json::json!({
            "ok": true,
            "status_id": "111",
            "url": "https://x.com/someone/status/111"
        });
        assert!(posted_status_from_brave(&v, Some("111")).is_none());
        let own = serde_json::json!({
            "ok": true,
            "status_id": "222",
            "url": "https://x.com/Interchouette/status/222"
        });
        let (id, url) = posted_status_from_brave(&own, Some("111")).expect("own status");
        assert_eq!(id, "222");
        assert!(url.contains("Interchouette/status/222"));
        assert!(x_ship_detail(None, Some("111"), None).contains("URL unresolved"));
        assert!(
            x_ship_detail(Some(&url), Some("111"), None)
                .contains("Quote of https://x.com/i/status/111")
        );
        assert!(
            x_ship_detail(
                Some(&url),
                None,
                Some("https://x.com/Interchouette/status/333")
            )
            .contains("Reply https://x.com/Interchouette/status/333")
        );
    }

    #[test]
    fn brave_success_requires_confirmed_root_and_expected_reply() {
        let request = XPublishRequest {
            tweet_id: None,
            pubs_pr_number: None,
            body: format!("{}.\n\n{}.", "a".repeat(200), "b".repeat(200)),
            quote_tweet_id: None,
            in_reply_to_tweet_id: None,
        };
        for value in [
            serde_json::json!({"ok": true}),
            serde_json::json!({"ok": true, "status_id": "unknown"}),
            serde_json::json!({"ok": true, "status_id": "123"}),
            serde_json::json!({"ok": true, "status_id": "123", "reply_status_id": "123", "reply_url": "https://x.com/Interchouette/status/123"}),
        ] {
            let err = brave_result_from_stdout(&value.to_string(), "", &request, None).unwrap_err();
            assert!(err.to_string().contains("partial X thread:"));
        }
        let confirmed = serde_json::json!({
            "ok": true,
            "status_id": "123",
            "reply_status_id": "456",
            "reply_url": "https://x.com/Interchouette/status/456"
        });
        assert!(brave_result_from_stdout(&confirmed.to_string(), "", &request, None).is_ok());
        for body in [
            "{}",
            r#"{"data":{"id":"unknown"}}"#,
            r#"{"data":{"id":""}}"#,
        ] {
            assert!(parse_created_tweet_id(body).is_none());
        }
        assert_eq!(
            parse_created_tweet_id(r#"{"data":{"id":"123"}}"#).as_deref(),
            Some("123")
        );
    }

    #[test]
    fn playground_splits_overlong_publisher_body() {
        let body = "\
🦉 GitHub Models' retirement feels like a quiet end to a promising experiment.
Sad to see such a tool fade-especially when free alternatives are scarce.

Microsoft Foundry and Copilot?
Not exactly the open-source dream we hoped for.

Builders, keep an eye on migration paths.
The future of AI tools is still in flux.

#AI #GitHub #ModelRetirement

https://blog.dante.company/en/articles/github-models-retirement-migration-2026-07-02";
        let r = playground_x_post(&XPublishRequest {
            tweet_id: Some("XPOST-20260814-000010".into()),
            pubs_pr_number: Some(18),
            body: body.into(),
            quote_tweet_id: None,
            in_reply_to_tweet_id: None,
        })
        .unwrap();
        assert!(r.detail.contains("-2"), "{}", r.detail);
        let texts = tweet_texts_for_api(body).unwrap();
        assert_eq!(texts.len(), 2);
        assert!(
            texts[0].contains("GitHub Models"),
            "root is the start: {}",
            texts[0]
        );
        assert!(
            texts[1].contains("https://blog.dante.company"),
            "reply carries the link: {}",
            texts[1]
        );
    }

    #[test]
    fn tinyboot_style_body_keeps_x_url_when_no_quote() {
        let body = "\
Tweet ID: TWEET-1

@Interchouette
⚡ tinyboot is a clever Rust bootloader that fits in just 1920 bytes-perfect for microcontrollers with tight memory.

It leaves every byte of user flash free, which means more room for your app.

That’s the kind of smart engineering that makes embedded systems easier to build.

#Rust #Embedded #OpenSource

https://x.com/AstraKernel/status/2088224406187413962

Link: 1
0 = no link. /change_url TWEET-1 <0|1|2|3|4|5|url>
1. https://x.com/AstraKernel/status/2088224406187413962";
        let texts = tweet_texts_for_api(body).unwrap();
        assert_eq!(texts.len(), 2, "tags+URL push a reply: {texts:?}");
        assert!(texts[0].contains("tinyboot"));
        assert!(
            !texts
                .join("\n")
                .to_ascii_lowercase()
                .contains("@interchouette")
        );
        assert!(
            texts[1].contains("x.com/AstraKernel"),
            "reply carries the X URL: {}",
            texts[1]
        );
        assert!(
            texts[1].contains("#Rust") && texts[1].contains("#Embedded"),
            "tags on the reply: {}",
            texts[1]
        );
        assert!(
            !texts[0].contains('#'),
            "root stays commentary: {}",
            texts[0]
        );
        assert!(
            !texts[0].trim_end().ends_with("easier"),
            "must not mid-cut: {}",
            texts[0]
        );
        assert!(ship_text_has_x_status(body));
    }

    #[test]
    fn x_url_in_body_clears_quote_and_keeps_link_on_overflow_reply() {
        // Link:1 X status in body → clear quote_tweet_id (no second quote composer).
        // Over 280 → root commentary, reply = tags + URL.
        let body = "\
Tweet ID: TWEET-20260820-000046

📜 @github’s 2026 outage crisis is real, 257 incidents, 48 major outages, and a 50% repo download error rate. 🚀 The root? Autoscaling fails + VS Code retry storms. 🦀 But they’re not just fixing it, they’re shipping fixes and new features like stacked PRs. #CloudOps #DevTools #GitHub #OutageFixes

https://x.com/acolombiadev/status/2089811385899160055

Link: 1
0 = no link. /change_url TWEET-20260820-000046 <0|1|2|3|4|5|url>
1. https://x.com/acolombiadev/status/2089811385899160055
2. https://x.com/ashnichrist/status/2090551150214836367

Written by AI - ITCy - model ollama/qwen3:8b - tokens in:6146 out:123";
        let mut req = XPublishRequest {
            tweet_id: Some("XPOST-20260820-000046".into()),
            pubs_pr_number: Some(45),
            body: crate::sources::tweet_footer::aerate_tweet_commentary(body),
            quote_tweet_id: Some("2089811385899160055".into()),
            in_reply_to_tweet_id: None,
        };
        prepare_x_publish_request(&mut req);
        assert!(
            req.quote_tweet_id.is_none(),
            "X URL already in body: clear quote so Brave does not strip the Link"
        );
        assert!(
            ship_text_has_x_status(&req.body),
            "operator Link:1 X URL must stay in the body"
        );
        let (text, reply) = ship_texts(&req.body).expect("ship texts");
        let reply = reply.expect("URL+tags force a reply so root fits");
        assert!(crate::sources::tweet_thread::fits_x_limit(&text), "{text}");
        assert!(
            crate::sources::tweet_thread::fits_x_limit(&reply),
            "{reply}"
        );
        assert!(text.contains("outage crisis"), "{text}");
        assert!(
            reply.contains("acolombiadev") || reply.contains("2089811385899160055"),
            "reply keeps the cite URL: {reply}"
        );
        assert!(
            reply.contains("#CloudOps"),
            "tags on reply when split: {reply}"
        );
        assert!(!text.contains('#'), "root is commentary only: {text}");
    }

    #[test]
    fn agentpay_ship_texts_refuses_required_mid_sentence_split() {
        let body = "\
Tweet ID: TWEET-20260822-000062

📜 CSPR AgentPay Guard is the firewall before an AI agent pays, HTTP 402 rules, allowlists, and replay protection all in one. 🚀

It's not just about spending limits, it's about securing the whole flow: budget, expiry, audit trails, and even mock local tests with real Casper Testnet proof. 🐚

MVP, not production custody. But if you're building on Casper, this is your guardrail. 🔐

#CSPR #AgentPay #OnChain #AI

https://alsaecas.dev/projects/cspr-agentpay-guard

Link: 1
0 = no link. /change_url TWEET-20260822-000062 <0|1|2|3|4|5|url>
1. https://alsaecas.dev/projects/cspr-agentpay-guard

Written by AI - ITCy - model ollama/qwen3:8b - tokens in:6146 out:123";
        assert!(
            ship_texts(body)
                .unwrap_err()
                .to_string()
                .contains("two complete tweets")
        );
    }

    #[test]
    fn agentpay_tweet_texts_for_api_matches_ship_texts() {
        let body = "\
Tweet ID: TWEET-20260822-000062

📜 CSPR AgentPay Guard is the firewall before an AI agent pays, HTTP 402 rules, allowlists, and replay protection all in one. 🚀

It's not just about spending limits, it's about securing the whole flow: budget, expiry, audit trails, and even mock local tests with real Casper Testnet proof. 🐚

MVP, not production custody. But if you're building on Casper, this is your guardrail. 🔐

#CSPR #AgentPay #OnChain #AI

https://alsaecas.dev/projects/cspr-agentpay-guard

Link: 1
0 = no link. /change_url TWEET-20260822-000062 <0|1|2|3|4|5|url>
1. https://alsaecas.dev/projects/cspr-agentpay-guard

Written by AI - ITCy - model ollama/qwen3:8b - tokens in:6146 out:123";
        assert_eq!(
            tweet_texts_for_api(body).unwrap_err().to_string(),
            ship_texts(body).unwrap_err().to_string()
        );
    }

    #[test]
    fn dump_ship_texts_from_env_file() {
        let Ok(path) = std::env::var("ITCY_DUMP_SHIP_BODY") else {
            return;
        };
        let body = std::fs::read_to_string(&path).expect("read body");
        let (text, reply) = ship_texts(&body).expect("ship texts");
        let root_path = std::env::temp_dir().join("itcy-x-root.txt");
        std::fs::write(&root_path, text.as_bytes()).expect("write root");
        eprintln!("ROOT_FILE={}", root_path.display());
        eprintln!("ROOT_LEN={}", text.len());
        eprintln!("ROOT=\n{text}\n---");
        if let Some(r) = reply {
            let reply_path = std::env::temp_dir().join("itcy-x-reply.txt");
            std::fs::write(&reply_path, r.as_bytes()).expect("write reply");
            eprintln!("REPLY_FILE={}", reply_path.display());
            eprintln!("REPLY=\n{r}\n---");
        } else {
            eprintln!("REPLY_FILE=");
        }
    }

    #[test]
    fn apache_iggy_overflow_ships_root_plus_reply_with_tags_and_url() {
        // XPOST-20260829-000094: root landed without tags/URL; reply never sent.
        // Layout must force root + reply (tags + Link URL on the reply).
        let body = "\
XPOST ID: XPOST-20260829-000094

📜 Apache Iggy just shipped its big move, from incubator to top-level project in just 1.5 years. 🚀

Rust devs are already building faster, safer pipelines with this one.

🦀 It’s a win for speed, security, and the whole ecosystem, no more waiting.

#Rust #Apache #Streaming #DevTools

https://x.com/rustaceans_rs/status/2093377764128633214

Link: 1
0 = no link. /change_url TWEET-20260829-000094 <0|1|2|3|4|5|url>
1. https://x.com/rustaceans_rs/status/2093377764128633214

Written by AI - ITCy - model ollama/qwen3:8b - tokens in:6146 out:106";
        let (root, reply) = ship_texts(body).expect("ship texts");
        let reply = reply.expect("overflow must ship a reply with tags+URL");
        assert!(
            crate::sources::tweet_thread::fits_x_limit(&root),
            "root len={}",
            crate::sources::tweet_thread::x_weighted_len(&root)
        );
        assert!(
            crate::sources::tweet_thread::fits_x_limit(&reply),
            "reply len={}",
            crate::sources::tweet_thread::x_weighted_len(&reply)
        );
        assert!(root.contains("Apache Iggy"), "{root}");
        assert!(
            !root.contains("#Rust") && !root.contains("rustaceans_rs"),
            "tags+URL must not stay on root alone: {root}"
        );
        assert!(
            reply.contains("#Rust") && reply.contains("2093377764128633214"),
            "reply must carry tags+URL: {reply}"
        );
    }

    #[test]
    fn openai_cursor_overflow_ships_root_plus_reply_first_pass() {
        // XPOST-20260829-000095: first Brave pass must get root+reply (tags+URL).
        let body = "\
XPOST ID: XPOST-20260829-000095

🤖 @OpenAI’s partnership with Cursor is ending, and it’s not a soft goodbye.

The direct access to models will shut down by Nov 12.

Developers who rely on this tool will feel the ripple.

We care, but the move feels like a pivot, not a pause.

#AI #OpenSource #Cursor #ModelAccess

https://x.com/OpenAI/status/2093515564786540695

Link: 1
0 = no link. /change_url TWEET-20260829-000095 <0|1|2|3|4|5|url>
1. https://x.com/OpenAI/status/2093515564786540695

Written by AI - ITCy - model ollama/qwen3:8b - tokens in:6146 out:110";
        let (root, reply) = ship_texts(body).expect("ship texts");
        let reply = reply.expect("overflow must ship a reply");
        assert!(
            crate::sources::tweet_thread::fits_x_limit(&root),
            "root len={}",
            crate::sources::tweet_thread::x_weighted_len(&root)
        );
        assert!(
            crate::sources::tweet_thread::fits_x_limit(&reply),
            "reply len={}",
            crate::sources::tweet_thread::x_weighted_len(&reply)
        );
        assert!(root.contains("OpenAI"), "{root}");
        assert!(
            !root.contains("#AI") && !root.contains("2093515564786540695"),
            "tags+URL on reply only: {root}"
        );
        assert!(
            reply.contains("#AI") && reply.contains("2093515564786540695"),
            "reply must carry tags+URL: {reply}"
        );
    }

    #[test]
    fn gpui_quote_body_ships_as_single_tweet() {
        // TWEET-20260821-000047 style: commentary + tags + same X URL as quote.
        // Fits 280 weighted → one Brave post, no reply file.
        let body = "\
Tweet ID: TWEET-20260821-000047

📜 Rust GUI just got a GPU-powered upgrade.
🦀 GPUI brings 60+ solid components, huge-data tables, and a smooth 200K-line code editor, no more wrestling with Qt.
🦉 Native feel, dock layouts, themes… all in one.

#Rust #GUI #OpenSource

https://x.com/milonspace/status/2089661151529574481

Link: 1
0 = no link. /change_url TWEET-20260821-000047 <0|1|2|3|4|5|url>
1. https://x.com/milonspace/status/2089661151529574481
2. https://x.com/huacnlee/status/2090424183683797119

Written by AI - ITCy - model ollama/qwen3:8b - tokens in:6146 out:98";
        let (text, reply) = ship_texts(body).expect("ship texts");
        assert!(reply.is_none(), "must be one tweet, got reply: {reply:?}");
        assert!(crate::sources::tweet_thread::fits_x_limit(&text), "{text}");
        assert!(text.contains("Rust GUI"), "{text}");
        assert!(
            text.contains("2089661151529574481"),
            "operator link URL stays in body for API; Brave strips when quoting: {text}"
        );
    }

    #[test]
    fn ship_texts_refuses_inline_own_handle() {
        let err = ship_texts("Builders ping @Interchouette for help").unwrap_err();
        assert!(err.to_string().contains("@Interchouette"), "{err}");
        let (text, reply) = ship_texts("@Interchouette\n\nHello builders.").expect("scrub");
        assert_eq!(text, "Hello builders.");
        assert!(reply.is_none());
    }

    #[test]
    fn tweet_text_strips_link_footer() {
        let text = tweet_text_for_api(
            "Tweet ID: TWEET-1\n\nHello builders\n\nhttps://labs.sogeti.com/a\n\nLink: 1\n0 = no link. /change_url TWEET-1 <0|1|2|3|4|5|url>\n1. https://labs.sogeti.com/a\n",
        );
        assert!(text.contains("Hello builders"));
        assert!(text.contains("https://labs.sogeti.com/a"));
        assert!(!text.contains("Tweet ID:"));
        assert!(!text.contains("Link:"));
        assert!(!text.contains("0 = no link"));
    }

    #[test]
    fn tweet_text_expands_emoji_shortcodes() {
        let text = tweet_text_for_api("Hello! :owl: :computer:\n");
        assert!(text.contains('🦉'));
        assert!(text.contains('💻'));
        assert!(!text.contains(':'));
    }

    #[test]
    fn tweet_text_expands_operator_intro_shortcodes() {
        let text = tweet_text_for_api(
            "Tweet ID: TWEET-1\n\nHello! :feet: I’m ITCy. Let’s build something fun. :owl::computer:\n\nCite = option 1\n",
        );
        assert!(text.contains('🦉'));
        assert!(text.contains('💻'));
        assert!(text.contains('👣'));
        assert!(!text.contains(":owl:"));
        assert!(!text.contains("Tweet ID:"));
    }
}

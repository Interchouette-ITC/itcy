// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! LOAD pack then tweet writer. Does not overload the `LinkedIn` writer.

use crate::llm::agent::ToolProvider;
use crate::llm::client::{CompletionTrace, LlmMessage};
use crate::llm::clock::today_context_line;
use crate::llm::disclosure::with_disclosure;
use crate::llm::router::{FailoverRouter, TaskKind};
use crate::prompts::{
    AI_CMO, CREATIVE_X, FORM_CRAFT_X, TWEET_SYSTEM_CORE, WHO_IS_WHO, tweet_pack_note,
    tweet_user_message,
};
use crate::sources::embed::EmbedClient;
use crate::sources::rag::{
    GroundedDraft, RagError, begin_load_session_dir, checkpoint_building_pack,
    end_session_best_effort, resolve_session_draft_id, run_load_phase,
};
use crate::sources::tweet_footer::{
    aerate_tweet_commentary, compose_tweet_message, ensure_tweet_cite_line, extract_brief_cite,
    in_tweet_publisher_url, operator_https_urls, pick_tweet_cite_options, search_keywords,
    strip_brand_org_at_handles, tweet_body_exploded,
};
use crate::sources::tweet_load::run_short_cite_load;
use crate::sources::url_hygiene::is_x_status_url;
use crate::tools::ItcyTools;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

const TWEET_SCRUB_RETRY_NOTE: &str = "HARD REWRITE: Write only from ResearchPack. Name entities and numbers from the cite. \
Do not paste the brief opening. Forbidden: not-just / not-about contrast lines \
(\"It's not just X, it's Y\"). 3-4 aerated beats with 2-3 unique emoji.";

fn tweet_system_prompt() -> String {
    format!(
        "{}\n\n{}\n\n{}\n\n{}\n\n{}\n\n{}",
        today_context_line(),
        WHO_IS_WHO,
        AI_CMO,
        CREATIVE_X,
        FORM_CRAFT_X,
        TWEET_SYSTEM_CORE
    )
}

/// Load phase then tweet writer. Same pack as `LinkedIn` drafts; different prompt and footer.
///
/// # Errors
///
/// Returns a [`RagError`] variant for load/writer/LLM/store failure.
pub async fn build_grounded_tweet(
    router: &FailoverRouter,
    db_path: &Path,
    _embed: &dyn EmbedClient,
    subject: &str,
    tools: Option<&ItcyTools>,
) -> Result<GroundedDraft, RagError> {
    let session_dir = begin_load_session_dir(tools, db_path, subject).await;
    let tools_dyn: Option<&dyn ToolProvider> = tools.map(|t| t as &dyn ToolProvider);
    let prefer = extract_brief_cite(subject);
    let subject_https = prefer.is_some();

    let (mut research_pack, pack_urls, load_trace) = if let Some(url) = prefer.as_deref() {
        run_short_cite_load(subject, url, tools, false).await?
    } else {
        run_load_phase(router, subject, "", tools, tools_dyn, session_dir.as_ref()).await?
    };
    crate::sources::rag::apply_pack_handles(tools, subject, &mut research_pack);

    checkpoint_building_pack(db_path, tools, subject, &research_pack, &pack_urls).await;

    if let Some(t) = tools {
        if subject_https {
            t.set_subject_https_writer_policy().await;
        } else {
            t.set_draft_policy(&pack_urls).await;
        }
    }

    // Choose the final cite pool before validating/retrying the writer's full payload.
    let refill_pool = crate::sources::rag::draft_link_refill_pool(tools, &pack_urls).await;
    let pack_for_links = crate::sources::publisher_url::cap_publisher_urls_by_domain(
        pack_urls
            .iter()
            .chain(refill_pool.iter())
            .chain(operator_https_urls(subject).iter())
            .cloned(),
        crate::sources::publisher_url::LINK_OPTIONS_CAP,
    );
    let (tweet_body, tweet_trace) = run_tweet_phase(
        router,
        subject,
        &research_pack,
        &pack_for_links,
        subject_https,
        session_dir.as_ref(),
        tools,
    )
    .await?;

    info!(
        tweet_model = %tweet_trace.model_label(),
        "load_tweet: writer done"
    );

    let tweet_id = resolve_session_draft_id(tools, db_path).await;
    end_session_best_effort(
        tools,
        session_dir.as_ref(),
        &session_dir.as_ref().map_or_else(
            || "session_dir: (none)".into(),
            |d| format!("session_dir: {}", d.display()),
        ),
    )
    .await;

    let model = format!(
        "load={} | tweet={}",
        load_trace.model_label(),
        tweet_trace.model_label()
    );
    let tweet_body = ensure_tweet_handles_from_pack(tools, &tweet_body, &research_pack);
    let (body, link_options) = attach_tweet_cites(&tweet_body, &pack_for_links, &tweet_id, subject);
    crate::publish::tweet_texts_for_api(&body).map_err(|e| RagError::Store(e.to_string()))?;
    crate::sources::publisher_url::require_tweet_link_options_floor(subject, &link_options)
        .map_err(RagError::Store)?;
    info!(
        tweet_id = %tweet_id,
        cites = link_options.len(),
        "load_tweet: tweet id + cites attached"
    );
    Ok(GroundedDraft {
        subject: subject.to_string(),
        body: with_disclosure(&body, &tweet_trace),
        draft_id: tweet_id,
        model,
        tokens_in: load_trace
            .prompt_tokens
            .saturating_add(tweet_trace.prompt_tokens),
        tokens_out: load_trace
            .completion_tokens
            .saturating_add(tweet_trace.completion_tokens),
        source_labels: if pack_urls.is_empty() {
            vec!["load+tweet (no verified cite)".into()]
        } else {
            pack_urls
        },
        link_options,
        research_pack,
    })
}

/// Writer-only tweet with a pre-filled Interchouette `ResearchPack` (skips LOAD / SERP).
///
/// # Errors
///
/// Returns a [`RagError`] variant for writer/LLM failure.
pub async fn build_grounded_tweet_from_pack(
    router: &FailoverRouter,
    db_path: &Path,
    subject: &str,
    research_pack: &str,
    pack_urls: &[String],
    tools: Option<&ItcyTools>,
) -> Result<GroundedDraft, RagError> {
    let session_dir = begin_load_session_dir(tools, db_path, subject).await;
    let urls: Vec<String> = pack_urls.to_vec();
    let mut research_pack = research_pack.to_string();
    crate::sources::rag::apply_pack_handles(tools, subject, &mut research_pack);
    checkpoint_building_pack(db_path, tools, subject, &research_pack, &urls).await;
    let prefer = extract_brief_cite(subject);
    let subject_https = prefer.is_some();
    if let Some(t) = tools {
        if subject_https {
            t.set_subject_https_writer_policy().await;
        } else {
            t.set_draft_policy(&urls).await;
        }
    }
    let (tweet_body, tweet_trace) = run_tweet_phase(
        router,
        subject,
        &research_pack,
        &urls,
        subject_https,
        session_dir.as_ref(),
        tools,
    )
    .await?;
    let tweet_id = resolve_session_draft_id(tools, db_path).await;
    end_session_best_effort(
        tools,
        session_dir.as_ref(),
        &session_dir.as_ref().map_or_else(
            || "session_dir: (none)".into(),
            |d| format!("session_dir: {}", d.display()),
        ),
    )
    .await;
    let tweet_body = ensure_tweet_handles_from_pack(tools, &tweet_body, &research_pack);
    let (body, link_options) = attach_tweet_cites(&tweet_body, &urls, &tweet_id, subject);
    crate::publish::tweet_texts_for_api(&body).map_err(|e| RagError::Store(e.to_string()))?;
    crate::sources::publisher_url::require_tweet_link_options_floor(subject, &link_options)
        .map_err(RagError::Store)?;
    Ok(GroundedDraft {
        subject: subject.to_string(),
        body: with_disclosure(&body, &tweet_trace),
        draft_id: tweet_id,
        model: format!("itc-pack | tweet={}", tweet_trace.model_label()),
        tokens_in: tweet_trace.prompt_tokens,
        tokens_out: tweet_trace.completion_tokens,
        source_labels: if urls.is_empty() {
            vec!["itc pack (no cite)".into()]
        } else {
            urls
        },
        link_options,
        research_pack,
    })
}

struct TweetWriterCtx<'a> {
    router: &'a FailoverRouter,
    subject: &'a str,
    research_pack: &'a str,
    pack_urls: &'a [String],
    subject_https: bool,
    session_dir: Option<&'a PathBuf>,
    tools: Option<&'a ItcyTools>,
    extra_pack_note: Option<&'a str>,
}

async fn run_tweet_phase(
    router: &FailoverRouter,
    subject: &str,
    research_pack: &str,
    pack_urls: &[String],
    subject_https: bool,
    session_dir: Option<&PathBuf>,
    tools: Option<&ItcyTools>,
) -> Result<(String, CompletionTrace), RagError> {
    crate::sources::rag::log_pipeline_banner("TWEET (writer)");
    let (content, mut trace) = {
        let ctx = TweetWriterCtx {
            router,
            subject,
            research_pack,
            pack_urls,
            subject_https,
            session_dir,
            tools,
            extra_pack_note: None,
        };
        complete_tweet_writer(&ctx).await?
    };
    let mut result = {
        let ctx = TweetWriterCtx {
            router,
            subject,
            research_pack,
            pack_urls,
            subject_https,
            session_dir,
            tools,
            extra_pack_note: None,
        };
        finalize_or_fit_tweet(&content, &ctx)
    };
    for attempt in 2..=TWEET_WRITER_ATTEMPTS {
        let Err(err) = &result else { break };
        warn!(error = %err, attempt, "load_tweet: writer output rejected; retrying writer");
        let retry_note = format!(
            "{TWEET_SCRUB_RETRY_NOTE}\nPrevious attempt rejected: {err}. Rewrite shorter complete sentences. Maximum two tweets of 280 weighted characters each, including handles, hashtags and URLs. Never clip a sentence."
        );
        let retry_ctx = TweetWriterCtx {
            router,
            subject,
            research_pack,
            pack_urls,
            subject_https,
            session_dir,
            tools,
            extra_pack_note: Some(&retry_note),
        };
        let (retry_content, retry_trace) = complete_tweet_writer(&retry_ctx).await?;
        trace = trace.clone().accumulate(&retry_trace);
        result = finalize_or_fit_tweet(&retry_content, &retry_ctx);
    }
    let mut body = result?;
    let ctx = TweetWriterCtx {
        router,
        subject,
        research_pack,
        pack_urls,
        subject_https,
        session_dir,
        tools,
        extra_pack_note: None,
    };
    body = enforce_required_quotes_on_tweet(&ctx, subject, body, &mut trace).await?;
    body = finalize_or_fit_tweet(&body, &ctx)?;
    Ok((body, trace))
}

const TWEET_WRITER_ATTEMPTS: usize = 3;

fn finalize_tweet_candidate(content: &str, ctx: &TweetWriterCtx<'_>) -> Result<String, RagError> {
    let body = finalize_tweet_writer_body(content, ctx.subject)?;
    let body = ensure_tweet_handles_from_pack(ctx.tools, &body, ctx.research_pack);
    let (assembled, _) = attach_tweet_cites(&body, ctx.pack_urls, "TWEET-validation", ctx.subject);
    crate::publish::tweet_texts_for_api(&assembled).map_err(|e| RagError::Store(e.to_string()))?;
    Ok(body)
}

/// Valid writer prose that only overflows the two-post layout keeps its own words: whole
/// commentary sentences are dropped until it fits (TWEET-20261218-000323, 499 weighted).
fn finalize_or_fit_tweet(content: &str, ctx: &TweetWriterCtx<'_>) -> Result<String, RagError> {
    let err = match finalize_tweet_candidate(content, ctx) {
        Ok(body) => return Ok(body),
        Err(e) => e,
    };
    if !err.to_string().contains("cannot fit") {
        return Err(err);
    }
    let Ok(scrubbed) = finalize_tweet_writer_body(content, ctx.subject) else {
        return Err(err);
    };
    let Some(fitted) =
        fit_tweet_by_dropping_sentences(&scrubbed, |c| finalize_tweet_candidate(c, ctx).is_ok())
    else {
        return Err(err);
    };
    info!(
        before = scrubbed.chars().count(),
        after = fitted.chars().count(),
        "load_tweet: dropped whole sentences to fit two posts"
    );
    finalize_tweet_candidate(&fitted, ctx)
}

/// Drops whole sentences (never clips one) until `fits`. The opening sentence, hashtag lines
/// and URL lines stay. Prefers the smallest single removal that fits, else drops the longest.
fn fit_tweet_by_dropping_sentences(body: &str, fits: impl Fn(&str) -> bool) -> Option<String> {
    let mut current = body.to_string();
    loop {
        if fits(&current) {
            return Some(current);
        }
        let spans = droppable_sentence_spans(&current);
        if spans.is_empty() {
            return None;
        }
        let candidates: Vec<(usize, String)> = spans
            .iter()
            .map(|&(s, e)| (e - s, remove_span_tidy(&current, s, e)))
            .collect();
        if let Some((_, fitted)) = candidates
            .iter()
            .filter(|(_, c)| fits(c))
            .min_by_key(|(len, _)| *len)
        {
            return Some(fitted.clone());
        }
        let (_, longest) = candidates.into_iter().max_by_key(|(len, _)| *len)?;
        current = longest;
    }
}

fn droppable_sentence_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut prev = 0;
    for end in crate::llm::prose::sentence_ends(text) {
        let start = prev + (text[prev..end].len() - text[prev..end].trim_start().len());
        prev = end;
        let sentence = text[start..end].trim();
        if start == 0
            || text[..start].trim().is_empty()
            || sentence.is_empty()
            || sentence.starts_with('#')
            || sentence.starts_with("https://")
        {
            continue;
        }
        spans.push((start, end));
    }
    spans
}

fn remove_span_tidy(text: &str, start: usize, end: usize) -> String {
    let joined = format!("{}{}", &text[..start], &text[end..]);
    let mut paragraphs: Vec<String> = Vec::new();
    for para in joined.split("\n\n") {
        let lines: Vec<String> = para
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|l| !l.is_empty())
            .collect();
        if !lines.is_empty() {
            paragraphs.push(lines.join("\n"));
        }
    }
    paragraphs.join("\n\n")
}

async fn enforce_required_quotes_on_tweet(
    base: &TweetWriterCtx<'_>,
    subject: &str,
    body: String,
    trace: &mut CompletionTrace,
) -> Result<String, RagError> {
    use crate::sources::draft_footer::{
        louder_required_quotes_note, missing_quotes_operator_error, missing_required_quoted_spans,
        rework_required_quoted_spans,
    };
    let required = rework_required_quoted_spans(subject);
    if required.is_empty() {
        return Ok(body);
    }
    let missing = missing_required_quoted_spans(&body, &required);
    if missing.is_empty() {
        return Ok(body);
    }
    let note = louder_required_quotes_note(&missing);
    warn!(
        missing = ?missing,
        "load_tweet: required quotes missing; retrying writer once"
    );
    let retry_ctx = TweetWriterCtx {
        extra_pack_note: Some(note.as_str()),
        ..*base
    };
    let (retry_content, retry_trace) = complete_tweet_writer(&retry_ctx).await?;
    *trace = trace.clone().accumulate(&retry_trace);
    let retry_body = finalize_tweet_writer_body(&retry_content, subject)?;
    let still = missing_required_quoted_spans(&retry_body, &required);
    if still.is_empty() {
        return Ok(retry_body);
    }
    Err(RagError::Store(missing_quotes_operator_error(&still)))
}

async fn complete_tweet_writer(
    ctx: &TweetWriterCtx<'_>,
) -> Result<(String, CompletionTrace), RagError> {
    let mut pack_note = tweet_pack_note(ctx.pack_urls.is_empty(), ctx.subject_https).to_string();
    if let Some(qnote) = crate::sources::draft_footer::operator_quote_pack_note(ctx.subject) {
        pack_note.push_str("\n\n");
        pack_note.push_str(&qnote);
    }
    if let Some(note) = ctx.extra_pack_note {
        pack_note.push_str("\n\n");
        pack_note.push_str(note);
    }
    let user = tweet_user_message(ctx.research_pack, &pack_note, ctx.subject);
    let messages = vec![
        LlmMessage::system(tweet_system_prompt()),
        LlmMessage::user(user),
    ];
    match ctx
        .router
        .complete_with_tools(TaskKind::Draft, &messages, None, 0)
        .await
    {
        Ok((response, trace)) => {
            if let Some(dir) = ctx.session_dir
                && let Err(e) = append_tweet_writer_response(
                    dir,
                    &trace,
                    &response.finish_reason,
                    &response.message.content,
                )
            {
                warn!(error = %e, dir = %dir.display(), "load_tweet: could not record writer response");
            }
            Ok((response.message.content, trace))
        }
        Err(e) => {
            end_session_best_effort(
                ctx.tools,
                ctx.session_dir,
                &format!("tweet writer failed: {e}"),
            )
            .await;
            Err(e.into())
        }
    }
}

fn append_tweet_writer_response(
    dir: &Path,
    trace: &CompletionTrace,
    finish_reason: &str,
    content: &str,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("tweet_writer_responses.txt"))?;
    writeln!(
        file,
        "=== model={} finish_reason={} ===\n{}\n",
        trace.model_label(),
        finish_reason,
        content
    )
}

fn finalize_tweet_writer_body(content: &str, subject: &str) -> Result<String, RagError> {
    let body = scrub_and_validate_tweet_body(content)?;
    if tweet_body_exploded(&body) {
        return Err(RagError::Store(
            "writer returned an essay; rewrite shorter complete tweets without clipping".into(),
        ));
    }
    if !tweet_names_subject_entity(&body, subject) {
        return Err(RagError::Store(
            "writer dropped the subject entity name from the tweet".into(),
        ));
    }
    Ok(body)
}

/// True when commentary still names at least one subject keyword (len>=4) from the brief.
#[must_use]
pub(crate) fn tweet_names_subject_entity(body: &str, subject: &str) -> bool {
    let keys: Vec<String> = search_keywords(subject)
        .into_iter()
        .filter(|k| k.chars().count() >= 4)
        .collect();
    if keys.is_empty() {
        return true;
    }
    let bl = body.to_ascii_lowercase();
    keys.iter().any(|k| bl.contains(&k.to_ascii_lowercase()))
}

pub(crate) fn tweet_has_commentary_beats(body: &str) -> bool {
    body.split_whitespace().any(|token| {
        let token = token.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | '.'));
        !token.starts_with('#')
            && !token.starts_with('@')
            && !token.starts_with("https://")
            && !token.starts_with("http://")
            && token.chars().any(char::is_alphabetic)
    })
}

pub(crate) fn attach_tweet_cites(
    body: &str,
    pack_urls: &[String],
    tweet_id: &str,
    brief: &str,
) -> (String, Vec<String>) {
    let prefer = extract_brief_cite(brief);
    let operator_urls = operator_https_urls(brief);
    let body = crate::sources::draft_url::strip_sources_section(&aerate_tweet_commentary(body));
    let body = crate::sources::tweet_footer::strip_own_x_handle(&body);
    let has_non_x_operator = operator_urls.iter().any(|u| !is_x_status_url(u));
    let body = if has_non_x_operator {
        strip_brand_org_at_handles(&body)
    } else {
        body
    };
    let mut link_options = pick_tweet_cite_options(
        &crate::sources::corpus_propose::filter_pack_urls_for_subject(pack_urls, brief),
        &body,
    );
    for u in &operator_urls {
        crate::sources::tweet_footer::ensure_option(&mut link_options, u);
    }
    if let Some(cite) = prefer.as_deref() {
        crate::sources::draft_url::promote_link_option(&mut link_options, cite);
        // One in-post cite only. Extra pack / brief URLs stay in Link options, not the body.
        let body = ensure_tweet_cite_line(&body, Some(cite));
        return (
            compose_tweet_message(&body, tweet_id, &link_options),
            link_options,
        );
    }
    let primary = in_tweet_publisher_url(&link_options).map(str::to_string);
    let body = ensure_tweet_cite_line(&body, primary.as_deref());
    (
        compose_tweet_message(&body, tweet_id, &link_options),
        link_options,
    )
}

/// Sanitize tweet writer output and drop banned slogan-mush beats (salvage-only).
#[must_use]
pub(crate) fn scrub_tweet_body(raw: &str) -> String {
    let raw = crate::llm::sanitize_itcy_text(raw);
    let raw = crate::sources::draft_url::strip_sources_section(&raw);
    let raw = crate::sources::draft_footer::strip_leading_cite_instruction(&raw);
    let raw = crate::sources::tweet_footer::strip_own_x_handle(&raw);
    if crate::sources::corpus_propose::body_has_slogan_mush(&raw) {
        let stripped = crate::sources::corpus_propose::strip_slogan_mush_sentences(&raw);
        if !stripped.trim().is_empty() {
            warn!("load_tweet: slogan mush stripped from writer body");
            return stripped;
        }
    }
    raw
}

/// Writer path: sanitize, salvage mush, hard-fail when mush or empty body remains.
pub(crate) fn scrub_and_validate_tweet_body(raw: &str) -> Result<String, RagError> {
    let body = scrub_tweet_body(raw);
    if body.trim().is_empty() {
        return Err(RagError::Store(
            "writer returned empty tweet after scrub".into(),
        ));
    }
    if let Some(reason) = crate::sources::rag::writer_incomplete_cite_hole_reason(&body) {
        warn!(
            reason,
            "load_tweet: writer left an incomplete cite hole; refusing"
        );
        return Err(RagError::Store(
            "writer left an incomplete cite hole (empty URL / empty parentheses)".into(),
        ));
    }
    if crate::sources::corpus_propose::body_has_slogan_mush(&body) {
        return Err(RagError::Store(
            "writer kept banned X slogan mush after salvage".into(),
        ));
    }
    if !tweet_has_commentary_beats(&body) {
        return Err(RagError::Store(
            "writer left no commentary beats after scrub".into(),
        ));
    }
    Ok(body)
}

fn ensure_tweet_handles_from_pack(tools: Option<&ItcyTools>, body: &str, pack: &str) -> String {
    if let Some(t) = tools {
        let idx = t.handles_index();
        return crate::sources::handles::ensure_x_handle_from_pack(body, pack, &idx);
    }
    let owned = crate::sources::handles::load_handles().unwrap_or_default();
    crate::sources::handles::ensure_x_handle_from_pack(body, pack, &owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{ChainCandidate, LlmClient, LlmError, LlmResponse, LlmToolDef, TaskChains};
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Arc, Mutex};

    struct SequenceWriter(Mutex<VecDeque<String>>);

    #[test]
    fn tweet_writer_response_log_preserves_each_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let trace = CompletionTrace {
            provider: "fixture".into(),
            model: "model".into(),
            prompt_tokens: 1,
            completion_tokens: 2,
        };
        append_tweet_writer_response(dir.path(), &trace, "stop", "first").unwrap();
        append_tweet_writer_response(dir.path(), &trace, "length", "second").unwrap();
        let log = std::fs::read_to_string(dir.path().join("tweet_writer_responses.txt")).unwrap();
        assert!(log.contains("finish_reason=stop ===\nfirst\n"), "{log}");
        assert!(log.contains("finish_reason=length ===\nsecond\n"), "{log}");
    }

    #[test]
    fn rune_linked_opening_survives_tweet_citation_pipeline() {
        let cite = "https://x.com/opencode/status/2126433856370638952";
        let raw = "[OpenCode Rune chooses a](https://example.com/rune) native framework 🦉 over Electron for snappy runs. 🦀\n\nBuilders can try Rune. 🚀\n\n#Rust #Desktop #opencode";
        let scrubbed =
            finalize_tweet_writer_body(raw, "Rune from OpenCode replaced Electron with Rust")
                .unwrap();
        let (body, _) = attach_tweet_cites(&scrubbed, &[cite.into()], "TWEET-test", cite);
        let parts = crate::publish::tweet_texts_for_api(&body).unwrap();
        let public = parts.join("\n\n");
        assert!(
            public.contains("OpenCode Rune chooses a native framework"),
            "{public}"
        );
        assert!(public.contains("Builders can try Rune."), "{public}");
        assert_eq!(public.matches(cite).count(), 1, "{public}");
    }

    #[async_trait::async_trait]
    impl LlmClient for SequenceWriter {
        fn provider_id(&self) -> &'static str {
            "fixture"
        }

        async fn chat(
            &self,
            _: &[LlmMessage],
            _: &str,
            _: Option<&[LlmToolDef]>,
        ) -> Result<LlmResponse, LlmError> {
            let content = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("bounded writer calls");
            Ok(LlmResponse {
                message: LlmMessage::assistant(content),
                finish_reason: "stop".into(),
                usage: None,
            })
        }
    }

    #[tokio::test]
    async fn invalid_generated_tweet_is_retried_and_never_clipped() {
        for recover in [true, false] {
            let long = "Rust tooling with no complete sentence ".repeat(20);
            let short =
                "Rust makes builds predictable. 🦀\n\nBuilders inspect the change. 🦉\n\n#Rust";
            let replies = if recover {
                vec![long, short.to_string()]
            } else {
                vec![long; TWEET_WRITER_ATTEMPTS]
            };
            let client = Arc::new(SequenceWriter(Mutex::new(VecDeque::from(replies))));
            let clients: HashMap<String, Arc<dyn LlmClient>> =
                HashMap::from([("fixture".to_string(), client.clone() as Arc<dyn LlmClient>)]);
            let router = FailoverRouter::new(
                clients,
                TaskChains::new().with_chain(
                    TaskKind::Draft,
                    vec![ChainCandidate::new("fixture", "fixture")],
                ),
            );
            let result =
                run_tweet_phase(&router, "Rust", "Rust tooling", &[], false, None, None).await;
            if recover {
                assert_eq!(result.unwrap().0, short);
            } else {
                assert!(result.is_err());
            }
            assert!(
                client.0.lock().unwrap().is_empty(),
                "bounded writer attempts"
            );
        }
    }

    #[tokio::test]
    async fn tweet_writer_records_raw_responses_across_retry() {
        let invalid = "Rust tooling with no complete sentence ".repeat(20);
        let valid = "Rust makes builds predictable. 🦀\n\n#Rust";
        let client = Arc::new(SequenceWriter(Mutex::new(VecDeque::from([
            invalid.clone(),
            valid.to_string(),
        ]))));
        let clients: HashMap<String, Arc<dyn LlmClient>> =
            HashMap::from([("fixture".to_string(), client as Arc<dyn LlmClient>)]);
        let router = FailoverRouter::new(
            clients,
            TaskChains::new().with_chain(
                TaskKind::Draft,
                vec![ChainCandidate::new("fixture", "fixture")],
            ),
        );
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().to_path_buf();
        run_tweet_phase(
            &router,
            "Rust",
            "Rust tooling",
            &[],
            false,
            Some(&session),
            None,
        )
        .await
        .unwrap();
        let log = std::fs::read_to_string(session.join("tweet_writer_responses.txt")).unwrap();
        assert!(log.contains(&invalid), "{log}");
        assert!(log.contains(valid), "{log}");
        assert_eq!(log.matches("finish_reason=stop").count(), 2);
    }

    #[tokio::test]
    async fn titania_hashtag_only_writer_retries_and_never_saves_empty_commentary() {
        let invalid = "#AI #Chips #Titania\nhttps://ioplus.nl/en/posts/axelera-ai-in-talks-to-raise-400-million-more-";
        let valid = "Titania is Axelera AI's inference chip. 🦉\n\n#AI #Chips #Titania";
        for recover in [true, false] {
            let replies = if recover {
                vec![invalid.to_string(), valid.to_string()]
            } else {
                vec![invalid.to_string(); TWEET_WRITER_ATTEMPTS]
            };
            let client = Arc::new(SequenceWriter(Mutex::new(VecDeque::from(replies))));
            let clients: HashMap<String, Arc<dyn LlmClient>> =
                HashMap::from([("fixture".to_string(), client.clone() as Arc<dyn LlmClient>)]);
            let router = FailoverRouter::new(
                clients,
                TaskChains::new().with_chain(
                    TaskKind::Draft,
                    vec![ChainCandidate::new("fixture", "fixture")],
                ),
            );
            let result = run_tweet_phase(
                &router,
                "Titania from Axelera AI, cite https://ioplus.nl/en/posts/axelera-ai-in-talks-to-raise-400-million-more-",
                "Titania is Axelera AI's inference chip.",
                &[],
                true,
                None,
                None,
            )
            .await;
            if recover {
                assert!(result.unwrap().0.contains("Titania is Axelera"));
            } else {
                assert!(result.is_err());
            }
            assert!(client.0.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn ace_overlong_writer_drops_whole_sentences_instead_of_failing() {
        // TWEET-20261218-000323: entity retry, then 499 weighted chars → build failed.
        let cite =
            "https://bannedsocials.com/en/news/appeals-centre-europe-report-account-suspensions";
        let subject = format!(
            "key figures from ACE's latest transparency report 65000+ disputes received since \
November 2024 43000 disputes between October 2025 and September 2026, cite {cite}"
        );
        let dropped_entity = "Appeals Centre Europe’s third transparency report 📜 shows a 74% overturn rate where reviews were possible, up from 59%. \n\nYet Meta still claims fewer suspensions than before while denying content in most cases for non-public material reasons. Users remain stuck waiting on platforms they can't access meaningfully. 😅\n\n#DSA #AccountSuspended #SocialMedia";
        let overlong = "Appeals Centre Europe dropped 65,000+ disputes in its latest transparency report 📜. That includes a hefty 43,000 filed between October 2025 and September 2026 just for account suspensions.\n\nMeta actually shares more content than before, but the body says this remains an area where users often struggle to get meaningful outcomes 😅. For every 10 reviews they could access, platforms provided content in only some cases—leaving many appeals hanging. 🤷‍♂️\n\n#DSA #OpenSource";
        let pack = vec![cite.to_string()];
        let (raw_assembled, _) = attach_tweet_cites(overlong, &pack, "TWEET-x", &subject);
        assert!(
            crate::publish::tweet_texts_for_api(&raw_assembled).is_err(),
            "fixture must reproduce the layout failure"
        );
        let client = Arc::new(SequenceWriter(Mutex::new(VecDeque::from([
            dropped_entity.to_string(),
            overlong.to_string(),
        ]))));
        let clients: HashMap<String, Arc<dyn LlmClient>> =
            HashMap::from([("fixture".to_string(), client.clone() as Arc<dyn LlmClient>)]);
        let router = FailoverRouter::new(
            clients,
            TaskChains::new().with_chain(
                TaskKind::Draft,
                vec![ChainCandidate::new("fixture", "fixture")],
            ),
        );
        let (body, _) = run_tweet_phase(&router, &subject, "ACE report", &pack, true, None, None)
            .await
            .unwrap();
        assert!(
            client.0.lock().unwrap().is_empty(),
            "no third writer call needed"
        );
        let (assembled, _) = attach_tweet_cites(&body, &pack, "TWEET-x", &subject);
        let parts = crate::publish::tweet_texts_for_api(&assembled).unwrap();
        assert!(parts.join(" ").contains(cite), "{parts:?}");
        assert_eq!(
            body,
            "Appeals Centre Europe dropped 65,000+ disputes in its latest transparency report. 📜 That includes a hefty 43,000 filed between October 2025 and September 2026 just for account suspensions.\n\nMeta actually shares more content than before, but the body says this remains an area where users often struggle to get meaningful outcomes. 😅\n\n#DSA #OpenSource",
            "only the whole 'For every 10 reviews…' sentence is dropped"
        );
    }

    #[test]
    fn fit_drops_nothing_when_no_droppable_sentence_exists() {
        let one = "Only one sentence here about ACE disputes. 📜\n\n#DSA";
        assert_eq!(fit_tweet_by_dropping_sentences(one, |_| false), None);
        assert_eq!(
            fit_tweet_by_dropping_sentences(one, |_| true).as_deref(),
            Some(one)
        );
    }

    #[test]
    fn titania_social_sharing_links_never_fill_citation_slots() {
        let article = "https://ioplus.nl/en/posts/axelera-ai-in-talks-to-raise-400-million-more-";
        let actual_source = "https://another.itcy.test/titania";
        let urls: Vec<String> = [
            article,
            "https://bsky.app/intent/compose",
            "https://mastodon.social/share",
            "https://www.threads.net/intent/post",
            "https://wa.me",
            actual_source,
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let pool = crate::sources::publisher_url::cap_publisher_urls_by_domain(urls, 5);
        let (_, options) = attach_tweet_cites(
            "Titania is Axelera AI's inference chip.\n\n#AI #Chips #Titania",
            &pool,
            "TWEET-20261129-000274",
            &format!("Titania from Axelera AI, cite {article}"),
        );
        assert_eq!(options, vec![article, actual_source]);
    }

    #[test]
    fn scrub_and_validate_refuses_empty_paren_cite_hole() {
        let raw = "🚀 Finally, an OpenVMM sandbox that's lighter than a whisper! 🦉 \
MSR/AzSRG just open-sourced nvx (), a uVM so stripped down, it's a minimalist AI dream.\n\n\
✨ And yes, it's @github-ready. Let's build the future.\n\n\
#OpenSource #AI\n\nhttps://github.com/microsoft/nvx";
        let err = scrub_and_validate_tweet_body(raw).expect_err("nvx () must refuse");
        assert!(err.to_string().contains("incomplete cite hole"), "{err}");
    }

    #[test]
    fn scrub_tweet_body_strips_emoji_dot_glue() {
        let raw = "📜 Rust got a new playground. 🦀. 🚀.\n\n#Rust #Android";
        let out = scrub_tweet_body(raw);
        assert!(
            !out.contains("🦀.") && !out.contains("🚀."),
            "tweet scrub must strip emoji-dot: {out:?}"
        );
        assert!(out.contains('🦀') && out.contains('🚀'), "{out}");
    }

    #[test]
    fn scrub_and_validate_rejects_not_just_speed_one_liner() {
        let raw = "Pydantic Monty is a minimal interpreter in Rust, built for AI, not just speed.\n\n\
#Rust #AI #Security #Python";
        let err = scrub_and_validate_tweet_body(raw).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("slogan mush") || msg.contains("commentary beats"),
            "must refuse not-just-speed sludge: {msg}"
        );
    }

    #[test]
    fn tweet_names_subject_entity_requires_product_word() {
        let subject = "pydantic monty A minimal, secure Python interpreter";
        assert!(tweet_names_subject_entity(
            "🦀 Monty runs untrusted AI Python in under 1ms.\n\n#Rust",
            subject
        ));
        assert!(
            !tweet_names_subject_entity(
                "🦀 It’s like a Rust-powered Python sandbox, but with fewer toys and more safety.\n\n#Rust",
                subject
            ),
            "funny vague tweet without Monty/Pydantic must fail"
        );
    }

    #[test]
    fn tweet_names_subject_entity_accepts_topic_on_marketing_lede() {
        let subject = "A clear-headed look at what's still missing from Rust error handling, and a crate exploring a solution.";
        assert!(
            tweet_names_subject_entity(
                "🦉 eros composes Rust error sets without a new enum at every call site.\n\n#Rust",
                subject
            ),
            "must accept a tweet that names Rust / error, not require clear/headed/look"
        );
    }

    #[test]
    fn scrub_tweet_body_strips_not_just_mush_keeps_other_beats() {
        let raw = "\
🚀 @DoorDash shifted 130k tasks to Flux, no more laptop clutter.

🤖 Firecracker microVMs + MCP gateways? Scoped access beats laptop sprawl.

🦉 25k code reviews weekly. It's not just automation, it's control.

#DevOps #CloudNative #AIInfra";
        let out = scrub_tweet_body(raw);
        assert!(
            out.contains("130k tasks"),
            "concrete hook beat must survive: {out}"
        );
        assert!(
            out.contains("Firecracker"),
            "angle beat must survive: {out}"
        );
        assert!(
            !out.contains("not just automation"),
            "mush beat must drop: {out}"
        );
        assert!(out.contains("#DevOps"), "hashtag line must survive: {out}");
    }

    #[test]
    fn scrub_and_validate_tweet_body_fails_when_only_mush_remains() {
        let raw = "It's not just automation, it's control.\n\n#DevOps";
        let err = scrub_and_validate_tweet_body(raw).unwrap_err();
        assert!(
            err.to_string().contains("commentary beats"),
            "expected empty-commentary failure: {err}"
        );
    }

    #[test]
    fn locked_x_cite_puts_x_url_in_body_no_sources() {
        let raw = "\
tinyboot fits in 1920 bytes.

https://neowin.net/news/windows-rootkit-now-included-with-coolclient-backdoor-targeting-governments

Sources: 
- https://x.com/AstraKernel/status/2088224406187413962
";
        let pack = vec![
            "https://x.com/AstraKernel/status/2088224406187413962".into(),
            "https://neowin.net/news/windows-rootkit-now-included-with-coolclient-backdoor-targeting-governments".into(),
        ];
        let prefer = "https://x.com/AstraKernel/status/2088224406187413962";
        let brief = format!("tinyboot, cite {prefer}");
        let (out, opts) = attach_tweet_cites(raw, &pack, "TWEET-1", &brief);
        assert!(!out.contains("Sources:"));
        assert_eq!(opts[0], prefer);
        assert!(
            opts.iter().any(|u| u.contains("neowin.net")),
            "publisher from pack must stay in Link options: {opts:?}"
        );
        assert!(opts.len() >= 2, "X cite + publisher: {opts:?}");
        let api = crate::publish::tweet_text_for_api(&out);
        assert!(api.contains(prefer));
        assert!(
            !api.contains("neowin"),
            "publisher not in tweet body: {api}"
        );
        assert!(api.contains("tinyboot"));
    }

    #[test]
    fn locked_x_status_cite_passes_link_floor_with_one_option() {
        let x = "https://x.com/nineshoot/status/2094567713113059575";
        let brief = format!("Obscura Rust browser, cite {x}");
        let pack = vec![x.to_string()];
        let (_out, opts) = attach_tweet_cites(
            "🚀 Obscura ships Rust + V8 + CDP.\n\n#Rust #Browser\n",
            &pack,
            "TWEET-098",
            &brief,
        );
        crate::sources::publisher_url::require_tweet_link_options_floor(&brief, &opts)
            .expect("locked X cite with one Link option");
        assert_eq!(opts.len(), 1);
        assert_eq!(opts[0], x);
    }

    #[test]
    fn x_status_cite_keeps_at_least_three_link_options_from_pack() {
        let x = "https://x.com/a/status/1";
        let p1 = "https://labs.sogeti.com/article-one";
        let p2 = "https://decrypt.co/999/some-post";
        let brief = format!("topic, cite {x}");
        let pack = vec![x.into(), p1.into(), p2.into()];
        let (_out, opts) =
            attach_tweet_cites("One line beat.\n\n#Rust\n", &pack, "TWEET-3", &brief);
        assert!(
            opts.len() >= crate::sources::publisher_url::LINK_OPTIONS_MIN,
            "tweet Link options must meet floor of 3: {opts:?}"
        );
        assert_eq!(opts[0], x);
        assert!(opts.iter().any(|u| u == p1));
        assert!(opts.iter().any(|u| u == p2));
    }

    #[test]
    fn arya_ag_cite_nav_junk_still_yields_three_link_options() {
        // TWEET-20260911-000122: draft Link:1..5 had diverse hosts; tweet pack truncate
        // kept only cryptobreaking.com and failed require_tweet_link_options_floor (got 1).
        let article = "https://www.cryptobreaking.com/arya-ag-to-store-grain";
        let nav_junk = [
            "https://www.cryptobreaking.com",
            "https://www.cryptobreaking.com/category/news",
            "https://www.cryptobreaking.com/advertise",
            "https://www.cryptobreaking.com/shop",
        ];
        let serp = [
            "https://www.kucoin.com/news/flash/indian-agri-lending-firm-arya-ag-tests-tokenized-grain-warehouse-receipts-on-avalanche",
            "https://ct.com/news/arya-ag-tests-tokenized-grain-receipts-avalanche",
            "https://panews.io/articles/01a08adf-1d98-7682-b0e5-82484a7bf40a",
            "https://en.coinqm.com/news/311925.html",
        ];
        let mut candidates = vec![article.to_string()];
        candidates.extend(nav_junk.iter().map(|s| (*s).to_string()));
        candidates.extend(serp.iter().map(|s| (*s).to_string()));
        let pack = crate::sources::publisher_url::cap_publisher_urls_by_domain(
            candidates,
            crate::sources::publisher_url::LINK_OPTIONS_CAP,
        );
        let brief = format!("Indian agricultural warehousing Arya.ag tokenization, cite {article}");
        let (_out, opts) = attach_tweet_cites(
            "Arya.ag is piloting tokenized warehouse receipts on Avalanche.\n\n#Avalanche #RWA\n",
            &pack,
            "TWEET-20260911-000122",
            &brief,
        );
        crate::sources::publisher_url::require_tweet_link_options_floor(&brief, &opts)
            .expect("diverse pack must pass tweet Link floor");
        assert!(
            opts.len() >= crate::sources::publisher_url::LINK_OPTIONS_MIN,
            "got {opts:?}"
        );
        assert!(
            opts.iter()
                .any(|u| u.contains("kucoin") || u.contains("ct.com") || u.contains("panews")),
            "SERP hosts in Link options: {opts:?}"
        );
    }

    #[test]
    fn attach_tweet_cites_one_body_cite_extras_in_link_options() {
        // New contract (same as LinkedIn draft): one https in body; extras in Link options.
        let raw = "\
Magecart still lives.

Evaluator from @Interchouette-ITC helps.

#Security

https://x.com/arnaudmerigeau/status/2090774291897786849
";
        let x = "https://x.com/arnaudmerigeau/status/2090774291897786849";
        let gh = "https://github.com/Interchouette-ITC/evaluator";
        let brief = format!("Magecart, cite {x} and promote Evaluator at {gh}");
        let pack = vec![x.into(), gh.into()];
        let (out, opts) = attach_tweet_cites(raw, &pack, "TWEET-2", &brief);
        let api = crate::publish::tweet_text_for_api(&out);
        assert!(api.contains(x), "primary cite in body: {api}");
        assert!(
            !api.contains(gh),
            "extra brief URL must not spam the tweet body: {api}"
        );
        assert!(!api.contains("@Interchouette-ITC"));
        assert!(opts.iter().any(|u| u == gh), "extra URL in Link options");
        assert_eq!(opts[0], x);
        assert_eq!(
            api.lines()
                .filter(|l| l.trim().starts_with("https://"))
                .count(),
            1,
            "one in-post cite only: {api}"
        );
    }

    #[test]
    fn casper_digest_brief_three_urls_one_in_tweet_body() {
        // Regression TWEET-085: payouts + status + thepaypers all landed in the body.
        let payouts = "https://payouts.com";
        let status = "https://x.com/Casper_Network/status/2092237696139698529";
        let article = "https://thepaypers.com/payments/news/payoutscom-casper-association-partner-on-ai-agent-payments";
        let brief = format!("Payouts.com has picked Casper.\n\n{payouts}\n\n{status}\n\n{article}");
        let raw = format!(
            "Payouts.com is letting AI agents spend without human keys.\n\
Casper settles every tiny payment, no extra cost.\n\
Thousands of transactions, zero friction.\n\n\
#AI #Payments #Casper\n\n\
{article}\n"
        );
        let pack = vec![
            article.into(),
            status.into(),
            "https://finance.yahoo.com/technology/ai/articles/ode-anthropic-acquires-casper-studios-150000200.html"
                .into(),
        ];
        let (out, opts) = attach_tweet_cites(&raw, &pack, "TWEET-085", &brief);
        let api = crate::publish::tweet_text_for_api(&out);
        assert_eq!(
            api.lines()
                .filter(|l| l.trim().starts_with("https://"))
                .count(),
            1,
            "one cite in body like LinkedIn draft: {api}"
        );
        assert!(api.contains(payouts), "Link:1 from first brief cite: {api}");
        assert!(opts.iter().any(|u| u == article));
        assert!(opts.iter().any(|u| u == status));
        assert!(out.contains("Link: 1"));
    }
}

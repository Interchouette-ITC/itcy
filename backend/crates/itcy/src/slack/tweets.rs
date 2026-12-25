// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! Slack replies for the tweet BAT loop (`/tweet_about` twin of `/draft_about`).

use crate::bat::store::{
    DraftPayload, DraftStore, status, stored_building_stub, stored_from_payload,
};
use crate::bat::submit::{accept_tweet, ensure_open_for_edit};
use crate::slack::commands::compose_operator_brief;
use crate::slack::handler::SlackRuntime;
use crate::sources::draft_url::extract_in_post_url;
use crate::sources::rag::RagError;
use crate::sources::rework::rework_stored_tweet;
use crate::sources::tweet::build_grounded_tweet;
use crate::sources::tweet_farce::build_farce_tweet;
use crate::sources::tweet_footer::apply_change_tweet_url;
use tracing::{error, info, warn};

fn open_tweet_next(id: &str) -> String {
    crate::slack::saved::next_slash_hints(id, status::OPEN)
}

fn slack_tweet_body(body: &str) -> String {
    crate::sources::draft_footer::slack_paste_safe_tweet_message(body)
}

impl SlackRuntime {
    pub(crate) async fn tweet_farce_reply(&self, theme: &str) -> String {
        let theme = theme.trim();
        let subject = if theme.is_empty() { "farce" } else { theme };
        let tweet_id = crate::sources::tweet_footer::next_tweet_id(&self.config.state_db_path)
            .unwrap_or_else(|e| {
                warn!(error = %e, "slack: tweet id allocate failed; using fallback");
                format!("TWEET-{}-UNKNOWN", chrono::Local::now().format("%Y%m%d"))
            });
        if let Err(e) = DraftStore::open(&self.config.state_db_path)
            .and_then(|s| s.upsert(&stored_building_stub(&tweet_id, subject)))
        {
            warn!(error = %e, tweet_id = %tweet_id, "slack: farce building stub persist failed");
        }
        match self.tools.begin_research_session(subject, &tweet_id).await {
            Ok(dir) => {
                crate::logging::append_session_log_note(&format!(
                    "slack: /tweet_farce\ntweet_id: {tweet_id}\ntheme: {theme}\nsession: {}\n",
                    dir.display()
                ));
                info!(
                    dir = %dir.display(),
                    tweet_id = %tweet_id,
                    "slack: farce tweet session"
                );
            }
            Err(e) => warn!(error = %e, "slack: could not start farce session log"),
        }
        match build_farce_tweet(
            &self.llm,
            &self.config.state_db_path,
            theme,
            Some(self.tools.as_ref()),
        )
        .await
        {
            Ok(draft) => {
                if let Err(e) = self.persist_grounded_draft(&tweet_id, &draft) {
                    error!(error = %e, "slack farce tweet store failed");
                    return e;
                }
                format!(
                    "{body}\n\n\
:floppy_disk: Saved as open tweet. Ref `{id}`.\n\n\
{next}",
                    body = slack_tweet_body(&draft.body),
                    id = draft.draft_id,
                    next = open_tweet_next(&draft.draft_id)
                )
            }
            Err(RagError::FarceMissingMentions) => {
                let _ = DraftStore::open(&self.config.state_db_path)
                    .ok()
                    .and_then(|st| {
                        st.mark_status_from(&tweet_id, status::BUILDING, status::FAILED)
                            .ok()
                    });
                format!(
                    "ITCy farce writer missed @grok / @cursor_ai / @elonmusk. Tweet `{tweet_id}` marked failed. Try `/tweet_farce` again."
                )
            }
            Err(RagError::NotATweet) => {
                let _ = DraftStore::open(&self.config.state_db_path)
                    .ok()
                    .and_then(|st| {
                        st.mark_status_from(&tweet_id, status::BUILDING, status::FAILED)
                            .ok()
                    });
                format!(
                    "ITCy farce writer dumped an essay instead of a tweet. Tweet `{tweet_id}` marked failed. Try `/tweet_farce` again."
                )
            }
            Err(e) => {
                let _ = DraftStore::open(&self.config.state_db_path)
                    .ok()
                    .and_then(|st| {
                        st.mark_status_from(&tweet_id, status::BUILDING, status::FAILED)
                            .ok()
                    });
                error!(error = %e, "slack farce tweet failed");
                format!(
                    "ITCy could not build a farce tweet ({e}). Tweet `{tweet_id}` marked failed."
                )
            }
        }
    }

    pub(crate) async fn draft_tweet_about_itc_reply(
        &self,
        topic: &str,
        instructions: &str,
    ) -> String {
        use crate::sources::itc_digest::{build_itc_research_pack, default_itc_subject};
        use crate::sources::tweet::build_grounded_tweet_from_pack;

        let subject = if topic.trim().is_empty() {
            match default_itc_subject().await {
                Ok(s) => s,
                Err(e) => return format!("`/draft_tweet_about_itc` failed: {e}"),
            }
        } else {
            topic.trim().to_string()
        };
        let operator_brief = compose_operator_brief(&subject, instructions);
        let (pack, urls) = match build_itc_research_pack(&operator_brief).await {
            Ok(v) => v,
            Err(e) => return format!("`/draft_tweet_about_itc` failed: {e}"),
        };

        let tweet_id = crate::sources::tweet_footer::next_tweet_id(&self.config.state_db_path)
            .unwrap_or_else(|e| {
                warn!(error = %e, "slack: tweet id allocate failed; using fallback");
                format!("TWEET-{}-UNKNOWN", chrono::Local::now().format("%Y%m%d"))
            });
        if let Err(e) = DraftStore::open(&self.config.state_db_path)
            .and_then(|s| s.upsert(&stored_building_stub(&tweet_id, subject.trim())))
        {
            warn!(error = %e, tweet_id = %tweet_id, "slack: tweet building stub persist failed");
        }
        match self
            .tools
            .begin_research_session(&operator_brief, &tweet_id)
            .await
        {
            Ok(dir) => {
                crate::logging::append_session_log_note(&format!(
                    "slack: /draft_tweet_about_itc\ntweet_id: {tweet_id}\ntopic: {subject}\ninstructions: {instructions}\nsession: {}\n",
                    dir.display()
                ));
                info!(
                    dir = %dir.display(),
                    tweet_id = %tweet_id,
                    "slack: itc tweet research session"
                );
            }
            Err(e) => warn!(error = %e, "slack: could not start tweet research session log"),
        }
        match build_grounded_tweet_from_pack(
            &self.llm,
            &self.config.state_db_path,
            &operator_brief,
            &pack,
            &urls,
            Some(self.tools.as_ref()),
        )
        .await
        {
            Ok(mut draft) => {
                draft.subject = subject;
                if let Err(e) = self.persist_grounded_draft(&tweet_id, &draft) {
                    error!(error = %e, "slack tweet store failed");
                    return e;
                }
                format!(
                    "{body}\n\n\
:floppy_disk: Saved as open tweet. Ref `{id}`.\n\n\
{next}",
                    body = slack_tweet_body(&draft.body),
                    id = draft.draft_id,
                    next = open_tweet_next(&draft.draft_id)
                )
            }
            Err(e) => {
                let _ = DraftStore::open(&self.config.state_db_path)
                    .ok()
                    .and_then(|st| {
                        st.mark_status_from(&tweet_id, status::BUILDING, status::FAILED)
                            .ok()
                    });
                error!(error = %e, "slack itc grounded tweet failed");
                format!(
                    "ITCy could not build an Interchouette tweet ({e}). Tweet `{tweet_id}` marked failed."
                )
            }
        }
    }

    pub(crate) async fn tweet_about_itcy_reply(&self, instructions: &str) -> String {
        use crate::sources::self_intro::build_itcy_self_tweet;

        let subject = "ITCy self-introduction";
        let tweet_id = crate::sources::tweet_footer::next_tweet_id(&self.config.state_db_path)
            .unwrap_or_else(|e| {
                warn!(error = %e, "slack: tweet id allocate failed; using fallback");
                format!("TWEET-{}-UNKNOWN", chrono::Local::now().format("%Y%m%d"))
            });
        if let Err(e) = DraftStore::open(&self.config.state_db_path)
            .and_then(|s| s.upsert(&stored_building_stub(&tweet_id, subject)))
        {
            warn!(error = %e, tweet_id = %tweet_id, "slack: self-intro tweet building stub persist failed");
        }
        match self.tools.begin_research_session(subject, &tweet_id).await {
            Ok(dir) => {
                crate::logging::append_session_log_note(&format!(
                    "slack: /tweet_about_itcy\ntweet_id: {tweet_id}\ninstructions: {instructions}\nsession: {}\n",
                    dir.display()
                ));
                info!(
                    dir = %dir.display(),
                    tweet_id = %tweet_id,
                    "slack: itcy self-intro tweet session"
                );
            }
            Err(e) => warn!(error = %e, "slack: could not start self-intro tweet session log"),
        }
        match build_itcy_self_tweet(
            &self.llm,
            &self.config.state_db_path,
            instructions,
            Some(self.tools.as_ref()),
        )
        .await
        {
            Ok(mut draft) => {
                draft.subject = subject.to_string();
                if let Err(e) = self.persist_grounded_draft(&tweet_id, &draft) {
                    error!(error = %e, "slack self-intro tweet store failed");
                    return e;
                }
                format!(
                    "{body}\n\n\
:floppy_disk: Saved as open tweet. Ref `{id}`.\n\n\
{next}",
                    body = slack_tweet_body(&draft.body),
                    id = draft.draft_id,
                    next = open_tweet_next(&draft.draft_id)
                )
            }
            Err(RagError::NotATweet) => {
                let _ = DraftStore::open(&self.config.state_db_path)
                    .ok()
                    .and_then(|st| {
                        st.mark_status_from(&tweet_id, status::BUILDING, status::FAILED)
                            .ok()
                    });
                format!(
                    "ITCy self-intro writer dumped an essay instead of a tweet. Tweet `{tweet_id}` marked failed. Try `/tweet_about_itcy` again."
                )
            }
            Err(e) => {
                let _ = DraftStore::open(&self.config.state_db_path)
                    .ok()
                    .and_then(|st| {
                        st.mark_status_from(&tweet_id, status::BUILDING, status::FAILED)
                            .ok()
                    });
                error!(error = %e, "slack itcy self-intro tweet failed");
                format!(
                    "ITCy could not build a self-introduction tweet ({e}). Tweet `{tweet_id}` marked failed."
                )
            }
        }
    }

    pub(crate) async fn corpus_propose_tweet_reply(&self) -> String {
        use crate::sources::corpus_propose::{ProposeSurface, resolve_corpus_propose_brief};
        let (subject, instructions) =
            match resolve_corpus_propose_brief(&self.config.state_db_path, ProposeSurface::Tweet) {
                Ok(v) => v,
                Err(e) => return e,
            };
        match self
            .corpus_propose_tweet_attempt(&subject, &instructions)
            .await
        {
            Ok(msg) => msg,
            Err(first_err) => format!(
                "Bare `/propose_tweet` could not stay on corpus subject `{subject}`.\n\
{first_err}\n\
Try `/tweet_about` with an explicit topic, or `/propose_tweet N` from the digest."
            ),
        }
    }

    async fn corpus_propose_tweet_attempt(
        &self,
        topic: &str,
        instructions: &str,
    ) -> Result<String, String> {
        use crate::sources::corpus_propose::body_abandons_subject;
        let operator_brief = compose_operator_brief(topic, instructions);
        let tweet_id = crate::sources::tweet_footer::next_tweet_id(&self.config.state_db_path)
            .unwrap_or_else(|e| {
                warn!(error = %e, "slack: tweet id allocate failed; using fallback");
                format!("TWEET-{}-UNKNOWN", chrono::Local::now().format("%Y%m%d"))
            });
        if let Err(e) = DraftStore::open(&self.config.state_db_path)
            .and_then(|s| s.upsert(&stored_building_stub(&tweet_id, topic.trim())))
        {
            warn!(error = %e, tweet_id = %tweet_id, "slack: tweet building stub persist failed");
        }
        let _ = self
            .tools
            .begin_research_session(&operator_brief, &tweet_id)
            .await;
        match build_grounded_tweet(
            &self.llm,
            &self.config.state_db_path,
            self.embed.as_ref(),
            &operator_brief,
            Some(self.tools.as_ref()),
        )
        .await
        {
            Ok(mut draft) => {
                draft.subject = topic.trim().to_string();
                if body_abandons_subject(&draft.body, topic) {
                    let _ = DraftStore::open(&self.config.state_db_path)
                        .ok()
                        .and_then(|st| st.delete(&tweet_id).ok());
                    return Err(format!(
                        "Writer abandoned corpus subject `{topic}` (tweet `{tweet_id}` discarded)."
                    ));
                }
                if let Err(e) = self.persist_grounded_draft(&tweet_id, &draft) {
                    error!(error = %e, "slack tweet store failed");
                    return Err(e);
                }
                Ok(format!(
                    "{body}\n\n\
:floppy_disk: Saved as open tweet. Ref `{id}`.\n\n\
{next}",
                    body = slack_tweet_body(&draft.body),
                    id = draft.draft_id,
                    next = open_tweet_next(&draft.draft_id)
                ))
            }
            Err(e) => {
                let _ = DraftStore::open(&self.config.state_db_path)
                    .ok()
                    .and_then(|st| {
                        st.mark_status_from(&tweet_id, status::BUILDING, status::FAILED)
                            .ok()
                    });
                Err(format!(
                    "Build failed ({e}). Tweet `{tweet_id}` marked failed."
                ))
            }
        }
    }

    pub(crate) async fn tweet_reply(&self, topic: &str, instructions: &str) -> String {
        let operator_brief = compose_operator_brief(topic, instructions);
        if crate::sources::tweet_footer::draft_about_missing_operator_source(&operator_brief) {
            return crate::sources::tweet_footer::NO_SOURCE_FOUND_SLACK.to_string();
        }
        let tweet_id = self.alloc_building_tweet(topic);
        self.start_tweet_research_session(&operator_brief, &tweet_id, topic, instructions)
            .await;
        let built = build_grounded_tweet(
            &self.llm,
            &self.config.state_db_path,
            self.embed.as_ref(),
            &operator_brief,
            Some(self.tools.as_ref()),
        )
        .await;
        self.finish_tweet_reply(topic, &operator_brief, &tweet_id, built)
    }

    fn alloc_building_tweet(&self, topic: &str) -> String {
        let tweet_id = crate::sources::tweet_footer::next_tweet_id(&self.config.state_db_path)
            .unwrap_or_else(|e| {
                warn!(error = %e, "slack: tweet id allocate failed; using fallback");
                format!("TWEET-{}-UNKNOWN", chrono::Local::now().format("%Y%m%d"))
            });
        if let Err(e) = DraftStore::open(&self.config.state_db_path)
            .and_then(|s| s.upsert(&stored_building_stub(&tweet_id, topic.trim())))
        {
            warn!(error = %e, tweet_id = %tweet_id, "slack: tweet building stub persist failed");
        }
        tweet_id
    }

    async fn start_tweet_research_session(
        &self,
        operator_brief: &str,
        tweet_id: &str,
        topic: &str,
        instructions: &str,
    ) {
        match self
            .tools
            .begin_research_session(operator_brief, tweet_id)
            .await
        {
            Ok(dir) => {
                crate::logging::append_session_log_note(&format!(
                    "slack: /tweet_about\ntweet_id: {tweet_id}\ntopic: {topic}\ninstructions: {instructions}\nsession: {}\n",
                    dir.display()
                ));
                info!(
                    dir = %dir.display(),
                    tweet_id = %tweet_id,
                    "slack: tweet research session"
                );
            }
            Err(e) => warn!(error = %e, "slack: could not start tweet research session log"),
        }
    }

    fn finish_tweet_reply(
        &self,
        topic: &str,
        operator_brief: &str,
        tweet_id: &str,
        built: Result<crate::sources::rag::GroundedDraft, RagError>,
    ) -> String {
        match built {
            Ok(mut draft) => {
                if crate::slack::handler::draft_about_serp_without_cite(None, operator_brief)
                    && crate::sources::tweet_footer::urls_lack_reliable_source(&draft.link_options)
                {
                    return crate::slack::handler::refuse_invented_source_reply(
                        &self.config.state_db_path,
                        tweet_id,
                    );
                }
                draft.subject = topic.trim().to_string();
                if let Err(e) = self.persist_grounded_draft(tweet_id, &draft) {
                    error!(error = %e, "slack tweet store failed");
                    return e;
                }
                format!(
                    "{body}\n\n\
:floppy_disk: Saved as open tweet. Ref `{id}`.\n\n\
{next}",
                    body = slack_tweet_body(&draft.body),
                    id = draft.draft_id,
                    next = open_tweet_next(&draft.draft_id)
                )
            }
            Err(RagError::NoSources(s)) => {
                if crate::slack::handler::draft_about_serp_without_cite(None, operator_brief) {
                    return crate::slack::handler::refuse_invented_source_reply(
                        &self.config.state_db_path,
                        tweet_id,
                    );
                }
                self.mark_tweet_failed(tweet_id);
                format!(
                    "No corpus hits yet for `{s}`, and the model could not ground a tweet.\n\n\
Try /tweet_about again.\n\n\
Tweet `{tweet_id}` marked failed"
                )
            }
            Err(RagError::NotATweet) => {
                self.mark_tweet_failed(tweet_id);
                format!(
                    "Tweet writer failed (essay instead of a tweet).\n\n\
Tweet `{tweet_id}` marked failed."
                )
            }
            Err(e) => {
                if crate::slack::handler::draft_about_serp_without_cite(None, operator_brief)
                    && crate::slack::handler::rag_error_is_missing_publisher(&e)
                {
                    return crate::slack::handler::refuse_invented_source_reply(
                        &self.config.state_db_path,
                        tweet_id,
                    );
                }
                self.mark_tweet_failed(tweet_id);
                error!(error = %e, "slack grounded tweet failed");
                format!(
                    "ITCy could not build a grounded tweet ({e}). Tweet `{tweet_id}` marked failed."
                )
            }
        }
    }

    fn mark_tweet_failed(&self, tweet_id: &str) {
        let _ = DraftStore::open(&self.config.state_db_path)
            .ok()
            .and_then(|st| {
                st.mark_status_from(tweet_id, status::BUILDING, status::FAILED)
                    .ok()
            });
    }

    pub(crate) async fn propose_tweet_reply(
        &self,
        digest_id: Option<&str>,
        indices: &[i32],
    ) -> String {
        match self.propose_tweet_batch(digest_id, indices).await {
            Ok(batch) => batch.summary,
            Err(e) => e,
        }
    }

    pub(crate) async fn propose_tweet_batch(
        &self,
        digest_id: Option<&str>,
        indices: &[i32],
    ) -> Result<crate::slack::propose::ProposeBatch, String> {
        let db = self.config.state_db_path.as_path();
        let (rec, picked) =
            crate::sources::digest::load_digest_pick(db, digest_id, indices, "/propose_tweet")?;
        let header = format!(
            "From `{digest}`: starting {n} tweet(s):",
            digest = rec.digest_id,
            n = picked.len()
        );
        let mut items = Vec::with_capacity(picked.len());
        for it in &picked {
            let (subject, instructions) = crate::sources::digest::digest_propose_brief(it);
            let reply = self.tweet_reply(&subject, &instructions).await;
            items.push(format!("--- item {} ---\n{reply}", it.idx));
        }
        Ok(crate::slack::propose::ProposeBatch::new(header, items))
    }

    pub(crate) async fn accept_tweet_reply(&self, tweet_id: &str) -> String {
        match accept_tweet(&self.config.state_db_path, tweet_id).await {
            Ok(r) => {
                if let Some(p) = r.promoted {
                    return format!(
                        "Approve was already on GitHub (webhook had been missed): **XPOST published**:\n\
• tweet: `{draft}`\n\
• xpost: `{post}`\n\
• fork PR: #{pr} → merged\n\
• {detail}\n\
Status: **published**.",
                        draft = p.draft_id,
                        post = p.post_id,
                        pr = p.pr_number,
                        detail = p.detail
                    );
                }
                let x_mode = crate::publish::resolve_x_publish_mode("playground")
                    .map_or_else(|_| "playground".into(), |m| m.as_str().to_string());
                let host = if x_mode == "production" {
                    "org Interchouette-ITC"
                } else {
                    "fork Interchouette"
                };
                let action = if r.updated_existing {
                    format!("Tweet PR **updated** (**{x_mode}**, {host}, base `tweets`)")
                } else {
                    format!("Tweet PR **opened** (**{x_mode}**, {host}, base `tweets`)")
                };
                let next = crate::slack::saved::next_slash_hints(&r.draft_id, status::ACCEPTED);
                format!(
                    ":white_check_mark: {action}:\n\
• tweet: `{id}`\n\
• branch: `{branch}`\n\
• PR: {url}\n\
:hourglass_flowing_sand: Status: **accepted**. Waiting **gRoussac** Approve = BAT → XPOST.\n\n\
{next}",
                    id = r.draft_id,
                    branch = r.branch,
                    url = r.pr_url,
                    next = next,
                )
            }
            Err(e) => format!("Could not accept Tweet: {e}"),
        }
    }

    pub(crate) async fn rework_tweet_reply(&self, tweet_id: &str, instructions: &str) -> String {
        if tweet_id.starts_with("DRAFT-") {
            return "use `/rework` with a DRAFT- id".into();
        }
        let stored = match ensure_open_for_edit(&self.config.state_db_path, tweet_id) {
            Ok(d) => d,
            Err(e) => return format!("Could not edit tweet: {e}"),
        };
        let store = match DraftStore::open(&self.config.state_db_path) {
            Ok(s) => s,
            Err(e) => return format!("Could not open draft store: {e}"),
        };
        match rework_stored_tweet(
            &self.llm,
            &stored,
            instructions,
            Some(self.tools.as_ref()),
            &self.tools.handles_index(),
        )
        .await
        {
            Ok(rew) => {
                let mut row = stored_from_payload(DraftPayload {
                    draft_id: rew.draft_id.clone(),
                    subject: rew.subject.clone(),
                    body: rew.body.clone(),
                    model: rew.model.clone(),
                    tokens_in: rew.tokens_in,
                    tokens_out: rew.tokens_out,
                    sources: rew.sources,
                    link_options: rew.link_options,
                    research_pack: rew.research_pack,
                });
                row.fork_pr_number = stored.fork_pr_number;
                row.fork_pr_url.clone_from(&stored.fork_pr_url);
                row.created_at.clone_from(&stored.created_at);
                if let Err(e) = store.upsert(&row) {
                    return format!(
                        "Rework produced a body but store failed: {e}\n\n{}",
                        rew.body
                    );
                }
                format!(
                    "{body}\n\n\
:arrows_counterclockwise: Reworked tweet `{id}` saved (**open**).\n\n\
{next}",
                    body = slack_tweet_body(&rew.body),
                    id = rew.draft_id,
                    next = open_tweet_next(&rew.draft_id)
                )
            }
            Err(e) => format!("Could not rework tweet: {e}"),
        }
    }

    pub(crate) fn change_tweet_url_reply(&self, tweet_id: &str, choice: &str) -> String {
        if tweet_id.starts_with("DRAFT-") {
            return "use `/change_url` with a DRAFT- id".into();
        }
        let mut stored = match ensure_open_for_edit(&self.config.state_db_path, tweet_id) {
            Ok(d) => d,
            Err(e) => return format!("Could not edit tweet: {e}"),
        };
        let store = match DraftStore::open(&self.config.state_db_path) {
            Ok(s) => s,
            Err(e) => return format!("Could not open draft store: {e}"),
        };
        let prior = extract_in_post_url(&stored.body);
        let (body, options) =
            match apply_change_tweet_url(tweet_id, &stored.body, &stored.link_options, choice) {
                Ok(v) => v,
                Err(e) => return e,
            };
        info!(
            tweet_id = %tweet_id,
            choice = %choice,
            from = ?prior,
            "change_tweet_url: applied"
        );
        stored.body = crate::llm::disclosure::ensure_stored_disclosure(
            &body,
            &stored.model,
            stored.tokens_in,
            stored.tokens_out,
        );
        stored.link_options = options;
        stored.status = status::OPEN.into();
        stored.updated_at = chrono::Local::now().to_rfc3339();
        if let Err(e) = store.upsert(&stored) {
            return format!("Link change failed to save: {e}");
        }
        format!(
            "{body}\n\n\
:link: Link updated.\n\n\
{next}",
            body = slack_tweet_body(&stored.body),
            next = open_tweet_next(tweet_id),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bat::store::DraftStore;
    use crate::llm::client::{LlmClient, LlmError, LlmMessage, LlmResponse, LlmRole, LlmToolDef};
    use crate::llm::router::{ChainCandidate, FailoverRouter, TaskChains, TaskKind};
    use crate::slack::handler::SlackRuntimeConfig;
    use crate::sources::embed::MockEmbedClient;
    use crate::sources::rag::RagError;
    use crate::sources::tweet_footer::NO_SOURCE_FOUND_SLACK;
    use crate::tools::ItcyTools;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    struct IdleLlm;

    #[async_trait]
    impl LlmClient for IdleLlm {
        fn provider_id(&self) -> &'static str {
            "test"
        }

        async fn chat(
            &self,
            _messages: &[LlmMessage],
            _model: &str,
            _tools: Option<&[LlmToolDef]>,
        ) -> Result<LlmResponse, LlmError> {
            Ok(LlmResponse {
                message: LlmMessage {
                    role: LlmRole::Assistant,
                    content: "unused".into(),
                    tool_calls: None,
                    tool_call_id: None,
                },
                finish_reason: "stop".into(),
                usage: None,
            })
        }
    }

    fn restore_twitter_pulse_cmd(prev: Option<String>) {
        // SAFETY: tests restore the pulse override they installed.
        unsafe {
            match prev {
                Some(v) => std::env::set_var("ITCY_TWITTER_PULSE_CMD", v),
                None => std::env::remove_var("ITCY_TWITTER_PULSE_CMD"),
            }
        }
    }

    fn tweet_test_runtime() -> SlackRuntime {
        let dir = std::env::temp_dir().join(format!(
            "itcy-tweet-refuse-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::create_dir_all(&dir);
        let db = dir.join("runtime.db");
        let export = dir.join("linkedin-export");
        let _ = std::fs::create_dir_all(&export);
        let embed: Arc<dyn crate::sources::embed::EmbedClient> = Arc::new(MockEmbedClient);
        let tools = Arc::new(ItcyTools::new(
            db.clone(),
            Arc::clone(&embed),
            PathBuf::from("/bin/false"),
        ));
        let mut clients = HashMap::new();
        clients.insert("test".into(), Arc::new(IdleLlm) as Arc<dyn LlmClient>);
        let chains = TaskChains::new()
            .with_chain(
                TaskKind::Freeform,
                vec![ChainCandidate::new("test", "mock")],
            )
            .with_chain(TaskKind::Load, vec![ChainCandidate::new("test", "mock")])
            .with_chain(TaskKind::Draft, vec![ChainCandidate::new("test", "mock")]);
        let router = Arc::new(FailoverRouter::new(clients, chains));
        let cfg = SlackRuntimeConfig {
            bot_token: "xoxb-test".into(),
            app_token: "xapp-test".into(),
            channel_id: "C_TEST".into(),
            daily_digest_channel_id: String::new(),
            bind: "127.0.0.1:0".into(),
            max_context_messages: 8,
            state_db_path: db,
            linkedin_export_dir: export,
        };
        SlackRuntime::new(cfg, router, embed, tools).expect("runtime")
    }

    fn grounded(id: &str, links: Vec<String>) -> crate::sources::GroundedDraft {
        crate::sources::GroundedDraft {
            draft_id: id.into(),
            subject: "owl merge".into(),
            body: "A tweet body.".into(),
            model: "test".into(),
            tokens_in: 1,
            tokens_out: 1,
            source_labels: Vec::new(),
            link_options: links,
            research_pack: String::new(),
        }
    }

    #[tokio::test]
    async fn tweet_reply_with_https_cite_runs_load_then_finish() {
        let prev = std::env::var("ITCY_TWITTER_PULSE_CMD").ok();
        // SAFETY: this test stubs pulse so LOAD does not scrape live X.
        unsafe {
            std::env::set_var("ITCY_TWITTER_PULSE_CMD", "/bin/true");
        }
        let rt = tweet_test_runtime();
        let reply = rt
            .tweet_reply("owl merge", "cite https://labs.sogeti.com/hidden-cost")
            .await;
        restore_twitter_pulse_cmd(prev);
        restore_twitter_pulse_cmd(Some("/bin/true".into()));
        restore_twitter_pulse_cmd(None);
        assert!(
            !reply.is_empty(),
            "cited tweet_reply must return a Slack body or failure: {reply}"
        );
        drop(rt);
    }

    #[tokio::test]
    async fn tweet_about_http_cite_refuses_before_stub() {
        let rt = tweet_test_runtime();
        let reply = rt
            .tweet_reply("owl merge", "cite http://labs.sogeti.com/hidden-cost")
            .await;
        assert_eq!(reply, NO_SOURCE_FOUND_SLACK);
        assert!(
            DraftStore::open(&rt.config.state_db_path)
                .unwrap()
                .list_by_id_prefix("TWEET-", 50)
                .unwrap()
                .is_empty(),
            "http cite must not allocate a building tweet"
        );
        drop(rt);
    }

    #[tokio::test]
    async fn finish_tweet_reply_refuses_junk_serp_without_leaving_open_row() {
        let rt = tweet_test_runtime();
        let id = rt.alloc_building_tweet("owl merge");
        let refused = rt.finish_tweet_reply(
            "owl merge",
            "owl merge, find news",
            &id,
            Ok(grounded(&id, vec!["https://spreadprivacy.com/".into()])),
        );
        assert_eq!(refused, NO_SOURCE_FOUND_SLACK);
        assert!(
            DraftStore::open(&rt.config.state_db_path)
                .unwrap()
                .get(&id)
                .unwrap()
                .is_none()
        );

        let id2 = rt.alloc_building_tweet("owl merge");
        assert_eq!(
            rt.finish_tweet_reply(
                "owl merge",
                "owl merge, find news",
                &id2,
                Err(RagError::NoSources("owl merge".into())),
            ),
            NO_SOURCE_FOUND_SLACK
        );

        let id3 = rt.alloc_building_tweet("owl merge");
        assert_eq!(
            rt.finish_tweet_reply(
                "owl merge",
                "owl merge, find news",
                &id3,
                Err(RagError::Store("Link options empty".into())),
            ),
            NO_SOURCE_FOUND_SLACK
        );

        let id4 = rt.alloc_building_tweet("owl merge");
        let saved = rt.finish_tweet_reply(
            "owl merge",
            "owl merge, find news",
            &id4,
            Ok(grounded(
                &id4,
                vec!["https://labs.sogeti.com/hidden-cost".into()],
            )),
        );
        assert!(saved.contains("Saved as open tweet"), "{saved}");

        let id5 = rt.alloc_building_tweet("owl merge");
        let cited_miss = rt.finish_tweet_reply(
            "owl merge",
            "owl merge, cite https://labs.sogeti.com/hidden-cost",
            &id5,
            Err(RagError::NoSources("owl merge".into())),
        );
        assert!(cited_miss.contains("marked failed"), "{cited_miss}");

        let id6 = rt.alloc_building_tweet("owl merge");
        let essay = rt.finish_tweet_reply(
            "owl merge",
            "owl merge, cite https://labs.sogeti.com/hidden-cost",
            &id6,
            Err(RagError::NotATweet),
        );
        assert!(essay.contains("essay instead of a tweet"), "{essay}");

        let id7 = rt.alloc_building_tweet("owl merge");
        let embed_fail = rt.finish_tweet_reply(
            "owl merge",
            "owl merge, find news",
            &id7,
            Err(RagError::Embed("offline".into())),
        );
        assert!(
            embed_fail.contains("could not build a grounded tweet"),
            "{embed_fail}"
        );

        let id8 = rt.alloc_building_tweet("owl merge");
        let mismatch = rt.finish_tweet_reply(
            "owl merge",
            "owl merge, cite https://labs.sogeti.com/hidden-cost",
            &id8,
            Ok(grounded("TWEET-OTHER", Vec::new())),
        );
        assert!(mismatch.contains("Could not save"), "{mismatch}");
        drop(rt);
    }

    #[tokio::test]
    async fn tweet_research_session_starts_and_bad_db_uses_fallback_id() {
        let rt = tweet_test_runtime();
        rt.start_tweet_research_session("owl merge", "TWEET-20261224-000099", "owl merge", "")
            .await;
        drop(rt);
        let mut broken = tweet_test_runtime();
        broken.config.state_db_path = broken
            .config
            .state_db_path
            .parent()
            .expect("temp dir")
            .to_path_buf();
        let id = broken.alloc_building_tweet("owl merge");
        assert!(
            id.contains("UNKNOWN"),
            "unreadable state db must use fallback id: {id}"
        );
        broken.mark_tweet_failed(&id);
        drop(broken);
    }
}

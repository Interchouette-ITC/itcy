// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

//! Sources ingest, `LinkedIn` export import, subject RAG, and Slack intents.

pub mod corpus_propose;
pub mod digest;
pub mod digest_propose_fixtures;
pub mod draft_footer;
pub mod draft_url;
pub mod embed;
pub mod enrich;
pub mod export;
pub mod handles;
pub mod html;
pub mod ingest;
pub mod intent;
pub mod itc_catalog;
pub mod itc_digest;
pub mod linkedin_comment;
pub mod linkedin_extract;
pub mod live_sites;
pub mod portability;
pub mod publisher_url;
pub mod rag;
pub mod reply_comment;
pub mod rework;
pub mod scrape_cache;
pub mod self_intro;
pub mod store;
pub mod tor_status;
pub mod tweet;
pub mod tweet_farce;
pub mod tweet_footer;
pub mod tweet_load;
pub mod tweet_thread;
pub mod twitter;
pub mod twitter_queries;
pub mod twitter_vault;
pub mod url_hygiene;
pub mod x_reply;

pub use digest::{
    DigestError, DigestItem, DigestRecord, DigestSlackPost, build_daily_digest,
    clarify_bat_or_ship_error, digest_slack_messages, digest_slack_post, format_bat_fail,
    format_digest_slack, format_org_draft_pr_notice, format_playground_linkedin_ship_notice,
    format_ship_fail, format_ship_notice, get_digest, latest_open_digest, pick_items,
    shorten_ship_error,
};
pub use embed::{EmbedClient, MockEmbedClient, build_embed_client, default_embed_model};
pub use enrich::{
    DEFAULT_TOR_CONTROL, DEFAULT_TOR_SOCKS, EnrichError, EnrichManualResult, EnrichManualVia,
    EnrichSideSignals, EnrichStep, PidLock, TorPageFetcher, TorSocksFetcher, default_probe_url,
    drip_delay, enrich_linkedin_url_at, enrich_one, is_link_stub, is_linkedin_enrich_url,
    is_transient_tor_fetch, prepare_enrich_db, probe_tor_linkedin, process_alive,
    read_enrich_side_signals, tor_newnym, validate_linkedin_enrich_url,
};
pub use export::{ImportStats, import_linkedin_export, resolve_export_path};
pub use handles::{HandleEntry, HandlesIndex, load_handles};
pub use ingest::{
    HttpThenPublicPlaywright, IngestFetchPath, IngestReport, MIN_STORE_CHARS, PageFetcher,
    THIN_TRIGGER_CHARS, ingest_url, resolve_public_fetch_cmd,
};
pub use intent::{Intent, detect_intent};
pub use live_sites::{LiveSite, LiveSitesError, load_live_sites};
pub use portability::{
    HttpPortabilityClient, import_portability_corpus, resolve_linkedin_access_token,
};
pub use rag::{GroundedDraft, build_grounded_draft, build_grounded_draft_from_pack};
pub use scrape_cache::{
    DEFAULT_SCRAPE_CACHE_DB, ScrapeCache, ScrapeCacheError, ScrapePage, resolve_scrape_cache_path,
};
pub use store::{
    ActivityCount, EnrichStatusCounts, InsertSource, SourceDb, SourceListFilter, SourceListItem,
    SourceRecord,
};
pub use tor_status::{
    TorListenStatus, log_tor_listen_status, probe_tor_listen, run_tor_listen_watch_loop,
};
pub use tweet::{build_grounded_tweet, build_grounded_tweet_from_pack};
pub use tweet_farce::{
    build_farce_tweet, ensure_farce_mentions, farce_has_required_mentions, stored_is_farce,
};
pub use tweet_footer::{compose_tweet_message, next_tweet_id};
pub use twitter::{TwitterCreds, TwitterHit, TwitterTool, TwitterToolError, load_twitter_creds};
pub use twitter_queries::{
    MAX_SEARCHES_PER_RUN, PlannedSearch, TwitterQueriesError, TwitterQuery, TwitterQueryPool,
    TwitterSearchPlan, load_twitter_query_pool, plan_twitter_searches_from_pool, query_for_log,
};
pub use twitter_vault::{
    TwitterVaultStatus, log_twitter_vault_status, probe_twitter_vault, resolve_twitter_gold_dir,
};

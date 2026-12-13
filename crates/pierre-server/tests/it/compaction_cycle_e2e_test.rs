// SPDX-License-Identifier: MIT OR Apache-2.0
// ABOUTME: E2E test for the full Tier-1 compaction cycle — a long thread is summarized into a persisted
// ABOUTME: CompactionBlock reconstructed into a later prompt, and an emergency slide persists its cut as omitted turns.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_core::models::{TurnOrigin, UsageAttribution};
use pierre_core::transport::TransportPolicy;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use std::slice::from_ref;
use std::time::Duration;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use futures_util::stream;

use pierre_core::config::CompactionConfig;
use pierre_core::constants::oauth_providers::GARMIN;
use pierre_core::errors::AppError;
use pierre_core::models::{AddMessageParams, ConversationTurnId, Tenant, TenantId, User};
use pierre_database::backends::factory::Database;
use pierre_database::repositories::InsertCompactionBlockParams;
use pierre_llm::call_record::LlmCallRecorder;
use pierre_llm::prompts::CONVERSATION_SUMMARY_PROMPT;
use pierre_llm::stage::LlmStage;
use pierre_llm::{
    ChatMessage, ChatProvider, ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider,
    MessageRole, StreamChunk, TokenUsage,
};
use pierre_services::llm_usage_recorder::{LlmUsageSink, UsageRepoCallRecorder};
use pierre_test_support::db::create_test_db;
use tokio::time::sleep;
use uuid::Uuid;

use pierre_chat_pipeline::stages::prompt_builder::{
    build_llm_messages, build_llm_messages_with_blocks,
};
use pierre_services::conversation_compaction::{
    estimate_messages_tokens, CompactionContext, CompactionOutcome, ConversationCompactor,
    COMPACTION_MARKER, REPLAYED_SUMMARY_PREFIX,
};

/// Fixed summary the stubbed summarizer always returns, so the test can assert
/// the exact string flowed from the LLM call through persistence and back into
/// the reconstructed prompt.
const STUB_SUMMARY: &str = "SUMMARY: earlier turns covered the user's training week.";

/// What [`mark_for_prompt`] puts ahead of a summary it is handed.
const FOR_PROMPT_MARK: &str = "[for prompt] ";

/// A `summary_for_prompt` whose work is visible in the spliced message.
fn mark_for_prompt(summary: &str) -> String {
    format!("{FOR_PROMPT_MARK}{summary}")
}

/// Number of messages seeded into the conversation — over the default 40-message
/// cap so compaction routes through the summarize path.
const MESSAGE_COUNT: usize = 50;

/// LLM provider stub that returns a fixed summary from `complete`.
///
/// Mirrors the `MockProvider` shape in `llm_chain_guard_test.rs`: it implements
/// the full `pierre_llm::LlmProvider` surface (`name`, `display_name`,
/// `capabilities`, `default_model`, `available_models`, `complete`,
/// `complete_stream`, `health_check`). Only `complete` is meaningful for the
/// compactor (it calls `LlmProvider::complete` to summarize); the others return
/// trivial values so the trait is satisfied without exercising real model I/O.
#[derive(Default)]
struct StubSummarizer {
    /// System message of the last summary request, so the cycle test can
    /// assert the call carried the catalogue's instructions.
    seen_system_prompt: Arc<Mutex<Option<String>>>,
}

#[async_trait]
impl LlmProvider for StubSummarizer {
    fn name(&self) -> &'static str {
        "stub-summarizer"
    }

    fn display_name(&self) -> &'static str {
        "stub-summarizer"
    }

    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::SYSTEM_MESSAGES
    }

    fn default_model(&self) -> &str {
        const NAME: &str = "stub-model";
        NAME
    }

    fn available_models(&self) -> &[String] {
        &[]
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        *self.seen_system_prompt.lock().expect("system prompt lock") = request
            .messages
            .iter()
            .find(|m| m.role == MessageRole::System)
            .map(|m| m.content.clone());
        Ok(ChatResponse {
            replay_blocks: None,
            content: STUB_SUMMARY.to_owned(),
            usage: Some(TokenUsage::new(1, 1, 2)),
            model: "stub-model".to_owned(),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
        let s = stream::iter(vec![Ok(StreamChunk {
            delta: STUB_SUMMARY.to_owned(),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        })]);
        Ok(Pin::from(Box::new(s)))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// Seed a real user + tenant so the FK constraints on `chat_conversations`
/// (`user_id -> users(id)`, `tenant_id -> tenants(id)`) are satisfied. The
/// migrated test DB enforces foreign keys, so the conversation needs real
/// parent rows. Mirrors the canonical fixture in `messaging_repository_test.rs`.
/// Returns `(user_id_string, tenant_id)`.
async fn seed_user_and_tenant(db: &Database) -> (String, TenantId) {
    let email = format!("user-{}@test.local", Uuid::new_v4());
    let user = User::new(
        email,
        "hash_not_verified_in_tests".to_owned(),
        Some("Test User".to_owned()),
    );
    let user_id = user.id;
    db.repositories().users.create(&user).await.unwrap();

    let tenant_id = TenantId::generate();
    let now = Timestamp::now();
    let tenant = Tenant {
        id: tenant_id,
        name: format!("Test Tenant {tenant_id}"),
        slug: tenant_id.to_string(),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: user_id,
        created_at: now,
        updated_at: now,
    };
    db.repositories().tenants.create(&tenant).await.unwrap();

    (user_id.to_string(), tenant_id)
}

/// Proves the full Tier-1 compaction cycle end-to-end against a real DB and a
/// stubbed summarizer:
///
/// 1. A 50-message conversation exceeds the default `max_messages` cap (40) while
///    staying well under the token thresholds, forcing the over-message →
///    Summarize path.
/// 2. `compact_if_needed` summarizes the oldest `summarize_oldest_n` turns via
///    the LLM, persists a `CompactionBlock`, and replaces those turns in the
///    outgoing message vector with a single User summary message.
/// 3. The persisted block carries the stub's fixed summary and is anchored to the
///    first/last of those oldest real history rows.
/// 4. On a later turn, `build_llm_messages_with_blocks` reconstructs that block:
///    the covered rows are replaced by exactly one User message carrying the
///    summary (no UI marker), with rows after the window rendering normally —
///    versus `build_llm_messages` (no blocks), which keeps all 51 entries.
///
/// Every count is read from `CompactionConfig::default()` rather than written
/// out. It used to spell "6" and "-5" in eight places, so retuning
/// `summarize_oldest_n` meant editing assertions that were only ever restating
/// the config back to itself.
#[tokio::test]
async fn compaction_cycle_summarizes_persists_and_reconstructs() {
    let db = create_test_db().await.expect("test db should initialize");
    // Repository access goes through the backend-agnostic registry, so the test
    // exercises whichever backend `DATABASE_URL` selects.
    let repos = db.repositories();

    // Seed real parent rows so the conversation's FK constraints hold.
    let (user_id, tenant_id) = seed_user_and_tenant(&db).await;
    let user_id = user_id.as_str();

    // --- Arrange: a conversation with 50 short messages. 50 > max_messages (40)
    //     but each message is tiny, so the thread is over the message cap yet far
    //     under the warn/emergency token bands → over_messages → Summarize. ---
    let conversation = repos
        .chat
        .create_conversation(
            user_id,
            tenant_id,
            "compaction cycle e2e",
            "stub-model",
            None,
            None,
        )
        .await
        .expect("conversation should be created");

    for i in 0..MESSAGE_COUNT {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        let content = format!("msg-{i:02} short coaching turn about the training week");
        repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conversation.id,
                user_id,
                role,
                content: &content,
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: Some("stub-model"),
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .expect("message should be added");
    }

    // Fetch the persisted history back as the pipeline would.
    let history = repos
        .chat
        .get_messages(&conversation.id, user_id, tenant_id)
        .await
        .expect("messages should load");
    assert_eq!(
        history.len(),
        MESSAGE_COUNT,
        "all {MESSAGE_COUNT} messages should round-trip"
    );

    // Build the index-aligned prompt vectors (system prompt + history).
    let system_prompt = "system prompt";
    let (mut llm_messages, source_ids) = build_llm_messages(Some(system_prompt), &history);
    assert_eq!(
        llm_messages.len(),
        MESSAGE_COUNT + 1,
        "prompt = system prompt + all {MESSAGE_COUNT} history rows"
    );
    assert_eq!(
        source_ids.len(),
        llm_messages.len(),
        "source_ids must stay index-aligned with llm_messages"
    );

    let summarizer = StubSummarizer::default();
    let seen_system_prompt = Arc::clone(&summarizer.seen_system_prompt);
    let provider = ChatProvider::Custom(Arc::new(summarizer));
    // The summary call is billed like any other the turn makes.
    let summary_turn = ConversationTurnId::new();
    let recorder: Arc<dyn LlmCallRecorder> = Arc::new(UsageRepoCallRecorder::new(
        LlmUsageSink::new(Arc::clone(&repos.llm_usage)),
        tenant_id.to_string(),
        user_id.to_owned(),
        Some(conversation.id.clone()),
        summary_turn,
        LlmStage::CompactionSummary.call_type(),
        UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
    ));

    // --- Act: run the compactor over the assembled prompt. ---
    let ctx = CompactionContext {
        repo: repos.memory.as_ref(),
        provider: &provider,
        summary_prompt: CONVERSATION_SUMMARY_PROMPT,
        recorder: Some(&recorder),
        tenant_id,
        conversation_id: &conversation.id,
        source_ids: &source_ids,
        source_consents: &vec![Vec::new(); source_ids.len()],
        llm_messages: &mut llm_messages,
        summary_for_prompt: mark_for_prompt,
    };

    let outcome = ConversationCompactor::new(CompactionConfig::default())
        .compact_if_needed(ctx)
        .await
        .expect("compaction should succeed");

    // --- Assert (1): the over-message thread was summarized, not slid. ---
    assert!(
        matches!(outcome, CompactionOutcome::Summarized { .. }),
        "an over-message under-token thread must summarize, got: {outcome:?}"
    );

    // --- Assert (1b): the summary call ran under the instructions it was
    //     handed — the catalogue's `conversation_summary` prompt — rather than
    //     under text compiled into the compactor. ---
    assert_eq!(
        seen_system_prompt
            .lock()
            .expect("system prompt lock")
            .as_deref(),
        Some(CONVERSATION_SUMMARY_PROMPT)
    );

    // --- Assert (1c): the summary call wrote its own usage row, typed apart
    //     from the reply's. The recorder's write is spawned, so wait for it. ---
    let mut usage_rows = Vec::new();
    for _ in 0..100 {
        usage_rows = repos
            .llm_usage
            .find_llm_usage_by_turn_id(summary_turn)
            .await
            .expect("usage rows should load");
        if !usage_rows.is_empty() {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        usage_rows.len(),
        1,
        "one summary call, one row: {usage_rows:?}"
    );
    // A persisted value: the type the cost dashboards group these rows by.
    // The stub reports its usage, so the type carries no `_estimated`.
    assert_eq!(usage_rows[0].call_type, "compaction_summary");
    assert_eq!(
        usage_rows[0].conversation_id.as_deref(),
        Some(conversation.id.as_str())
    );

    // How many rows a block covers, and the net shrink when they collapse into
    // one summary message. Read, not written.
    let covered = CompactionConfig::default().summarize_oldest_n;
    let net_shrink = covered - 1;

    // --- Assert (2): exactly one block persisted, carrying the stub's summary,
    //     anchored to the oldest real history rows the window covers. ---
    let blocks = repos
        .memory
        .list_compaction_blocks(&conversation.id, tenant_id)
        .await
        .expect("blocks should load");
    assert_eq!(
        blocks.len(),
        1,
        "exactly one compaction block should persist"
    );
    let block = blocks[0].clone();
    assert_eq!(
        block.summary, STUB_SUMMARY,
        "persisted summary must be the stub's fixed string"
    );
    assert_eq!(
        block.first_message_id, history[0].id,
        "block first_message_id must anchor to the oldest summarized row"
    );
    assert_eq!(
        block.last_message_id,
        history[covered - 1].id,
        "block last_message_id must anchor to the last summarized row \
         (summarize_oldest_n = {covered})"
    );

    // --- Assert: the in-flight prompt vector shrank — the oldest turns
    //     collapsed into a single User summary message carrying the shared
    //     framing prefix. (System would be dropped by the live provider, which
    //     keeps only the first system message.) ---
    assert_eq!(
        llm_messages.len(),
        (MESSAGE_COUNT + 1) - net_shrink,
        "{covered} oldest turns collapse to one summary message: net -{net_shrink}"
    );
    let summary_msgs: Vec<&ChatMessage> = llm_messages
        .iter()
        .filter(|m| m.content.contains(STUB_SUMMARY))
        .collect();
    assert_eq!(
        summary_msgs.len(),
        1,
        "exactly one message should carry the summary in the compacted prompt"
    );
    assert!(
        matches!(summary_msgs[0].role, MessageRole::User),
        "the spliced summary must be a User message — a mid-list System message \
         never reaches the model on the live provider"
    );
    assert!(
        summary_msgs[0].content.starts_with(REPLAYED_SUMMARY_PREFIX),
        "the spliced summary must be framed as recovered history"
    );
    // The turn that writes the summary sends it through the replay's
    // treatment too: left raw, a platform framing the summariser was talked
    // into writing reached the model as the platform's on that one turn.
    assert!(
        summary_msgs[0]
            .content
            .contains(&format!("{FOR_PROMPT_MARK}{STUB_SUMMARY}")),
        "the spliced summary must go through summary_for_prompt: {}",
        summary_msgs[0].content
    );
    assert!(
        !summary_msgs[0].content.contains(COMPACTION_MARKER),
        "the UI-only compaction marker must never reach the model"
    );

    // --- Assert (3): read-side reconstruction on a later turn. Rebuilding the
    //     prompt from the SAME raw history plus the persisted block must re-inject
    //     the summary in place of the covered rows. ---
    let (reconstructed, recon_source_ids) =
        build_llm_messages_with_blocks(Some(system_prompt), &history, from_ref(&block));

    // The covered raw rows must be absent.
    for row in history.iter().take(covered) {
        assert!(
            !recon_source_ids.contains(&Some(row.id.clone())),
            "covered row {} must be absent from the reconstructed prompt",
            row.id
        );
    }
    // Exactly one User message carries the block summary, framed as recovered
    // history, and it does NOT carry the UI-only compaction marker.
    let recon_summary_msgs: Vec<&ChatMessage> = reconstructed
        .iter()
        .filter(|m| m.content.ends_with(&block.summary))
        .collect();
    assert_eq!(
        recon_summary_msgs.len(),
        1,
        "reconstruction must inject exactly one summary message"
    );
    assert!(
        matches!(recon_summary_msgs[0].role, MessageRole::User),
        "the reconstructed summary must be a User message"
    );
    assert!(
        recon_summary_msgs[0]
            .content
            .starts_with(REPLAYED_SUMMARY_PREFIX),
        "the reconstructed summary must carry the same framing as the splice"
    );
    assert!(
        !recon_summary_msgs[0].content.contains(COMPACTION_MARKER),
        "the reconstructed summary must omit the UI-only compaction marker"
    );

    // Rows after the compaction window (history[6..]) must still render normally.
    for after in history.iter().skip(covered) {
        assert!(
            recon_source_ids.contains(&Some(after.id.clone())),
            "row {} after the window must render raw in the reconstructed prompt",
            after.id
        );
    }

    // Reconstruction collapses the covered rows into one summary.
    assert_eq!(
        reconstructed.len(),
        (MESSAGE_COUNT + 1) - net_shrink,
        "reconstruction collapses {covered} covered rows into one summary \
         message: net -{net_shrink}"
    );

    // --- Contrast: with NO blocks, the rebuild keeps every raw row (51 total),
    //     proving the block is what re-injects the otherwise-lost old turns. ---
    let (raw_rebuild, _raw_source_ids) = build_llm_messages(Some(system_prompt), &history);
    assert_eq!(
        raw_rebuild.len(),
        MESSAGE_COUNT + 1,
        "without a block, the rebuild keeps the system prompt + all {MESSAGE_COUNT} raw rows"
    );
}

/// The shape that jammed in production, reproduced.
///
/// The history window is `max_messages * 4` rows and it slides, so the oldest
/// blocks fall out of it before the rows they cover do. Under the old rules a
/// block whose `first_message_id` had scrolled out was dropped whole, its
/// surviving rows rendered raw at the head, and the *next* accepted block's
/// summary — carrying `source_id = None` — landed inside the first
/// `summarize_oldest_n` slots. `pick_range`'s contiguity guard aborted on that
/// `None`, `try_summarize` returned `NoOp`, and the `over_messages` backstop
/// raw-dropped the history with no block written.
///
/// The head reads `[None(system), Some x 4, None(summary), Some…]` — and it
/// never stops reading that way, because the block that produced it is not
/// coming back into the window. Compaction succeeded once per conversation and
/// then jammed for good: live conversation `c2af0dcb-…`, 2026-08-13 →
/// 2026-09-02, 27 sliding-window fallbacks and **zero** successful compactions.
/// ~51 of 91 messages were dropped every turn and rebuilt from raw history the
/// next, so the athlete's corrections fell out of the window a few turns after
/// he made them and he corrected the same facts four times before leaving
/// (registre#198).
#[tokio::test]
async fn the_jammed_shape_summarizes_instead_of_raw_dropping() {
    let db = create_test_db().await.expect("test db should initialize");
    let repos = db.repositories();
    let (user_id, tenant_id) = seed_user_and_tenant(&db).await;
    let user_id = user_id.as_str();

    let conversation = repos
        .chat
        .create_conversation(
            user_id,
            tenant_id,
            "jammed compaction shape",
            "stub-model",
            None,
            None,
        )
        .await
        .expect("conversation should be created");

    for i in 0..MESSAGE_COUNT {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conversation.id,
                user_id,
                role,
                content: &format!("msg-{i:02} short coaching turn about the training week"),
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: Some("stub-model"),
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .expect("message should be added");
    }
    let history = repos
        .chat
        .get_messages(&conversation.id, user_id, tenant_id)
        .await
        .expect("messages should load");

    // Block A: the older block, whose first row is about to scroll out.
    // Block B: still fully inside the window, so it is accepted and contributes
    // the `None` that used to sit inside the guard's range.
    for (first, last) in [(0usize, 3usize), (6usize, 11usize)] {
        repos
            .memory
            .insert_compaction_block(&InsertCompactionBlockParams {
                tenant_id,
                conversation_id: &conversation.id,
                summary: STUB_SUMMARY,
                summary_tokens: 12,
                original_tokens: 40,
                first_message_id: &history[first].id,
                last_message_id: &history[last].id,
                transport_policy: TransportPolicy::AnyTransport,
                about_user_id: None,
                ai_consent_sources: &[],
            })
            .await
            .expect("block should insert");
    }
    let blocks = repos
        .memory
        .list_compaction_blocks(&conversation.id, tenant_id)
        .await
        .expect("blocks should load");
    assert_eq!(blocks.len(), 2);

    // The window has advanced past history[0], so block A straddles its edge —
    // the state the sliding window reaches on its own every time.
    let window = &history[1..];
    let system_prompt = "system prompt";
    let (mut llm_messages, source_ids) =
        build_llm_messages_with_blocks(Some(system_prompt), window, &blocks);

    let provider = ChatProvider::Custom(Arc::new(StubSummarizer::default()));
    let outcome = ConversationCompactor::new(CompactionConfig::default())
        .compact_if_needed(CompactionContext {
            repo: repos.memory.as_ref(),
            provider: &provider,
            summary_prompt: CONVERSATION_SUMMARY_PROMPT,
            recorder: None,
            tenant_id,
            conversation_id: &conversation.id,
            source_ids: &source_ids,
            source_consents: &vec![Vec::new(); source_ids.len()],
            llm_messages: &mut llm_messages,
            summary_for_prompt: str::to_owned,
        })
        .await
        .expect("compaction should succeed");

    assert!(
        matches!(outcome, CompactionOutcome::Summarized { .. }),
        "a thread carrying a straddling block must still summarize. A \
         SlidingWindow outcome here IS the production jam: history dropped with \
         nothing written to recover it. Got: {outcome:?}"
    );

    let after = repos
        .memory
        .list_compaction_blocks(&conversation.id, tenant_id)
        .await
        .expect("blocks should load");
    assert_eq!(
        after.len(),
        3,
        "the turn must persist its own block; with only the two we seeded, the \
         history this turn removed is deleted rather than summarized"
    );
}

/// A block whose first row has scrolled out of the history window is clamped to
/// the window, not discarded.
///
/// The window is `max_messages * 4` rows and slides, so a block always leaves it
/// before the rows it covers do. Discarding such a block re-expanded
/// already-summarized history back into the prompt on every turn and stranded a
/// `None` in the head — the jam's other half.
#[tokio::test]
async fn a_block_whose_first_row_scrolled_out_is_clamped_not_dropped() {
    let db = create_test_db().await.expect("test db should initialize");
    let repos = db.repositories();
    let (user_id, tenant_id) = seed_user_and_tenant(&db).await;
    let user_id = user_id.as_str();

    let conversation = repos
        .chat
        .create_conversation(
            user_id,
            tenant_id,
            "scrolled-out block",
            "stub-model",
            None,
            None,
        )
        .await
        .expect("conversation should be created");

    for i in 0..10 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conversation.id,
                user_id,
                role,
                content: &format!("msg-{i:02}"),
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: Some("stub-model"),
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .expect("message should be added");
    }
    let history = repos
        .chat
        .get_messages(&conversation.id, user_id, tenant_id)
        .await
        .expect("messages should load");

    // A block covering rows 0..=3, then a window that has already scrolled past
    // row 0 — exactly what the sliding history window produces.
    repos
        .memory
        .insert_compaction_block(&InsertCompactionBlockParams {
            tenant_id,
            conversation_id: &conversation.id,
            summary: STUB_SUMMARY,
            summary_tokens: 12,
            original_tokens: 40,
            first_message_id: &history[0].id,
            last_message_id: &history[3].id,
            transport_policy: TransportPolicy::AnyTransport,
            about_user_id: None,
            ai_consent_sources: &[],
        })
        .await
        .expect("block should insert");
    let blocks = repos
        .memory
        .list_compaction_blocks(&conversation.id, tenant_id)
        .await
        .expect("blocks should load");

    let window = &history[1..];
    let (messages, source_ids) = build_llm_messages_with_blocks(Some("system"), window, &blocks);

    assert!(
        messages.iter().any(|m| m.content.contains(STUB_SUMMARY)),
        "the block still describes rows 1..=3, so its summary must be spliced \
         rather than dropped: {messages:?}"
    );
    for covered in &history[1..=3] {
        assert!(
            !source_ids.contains(&Some(covered.id.clone())),
            "row {} is covered by the clamped block and must not also render \
             raw — re-expanding summarized history is what filled the prompt \
             and jammed the compactor",
            covered.id
        );
    }
    assert!(
        source_ids.contains(&Some(history[4].id.clone())),
        "the first row after the block must still render raw"
    );
}

/// What a Garmin-derived row of the persisted-cut tests says: content no
/// omitted-turns block may carry (carnet#1158).
const GARMIN_ROW_FIGURE: &str = "187 km";

/// A compaction config whose bands a few dozen short rows reach: warn at
/// 1,000 tokens, emergency at 3,000, the message cap left at its default so
/// only the token bands route.
fn small_window() -> CompactionConfig {
    CompactionConfig {
        window_tokens: 10_000,
        warn_threshold: 0.1,
        emergency_threshold: 0.3,
        ..CompactionConfig::default()
    }
}

/// Add one row per `(content, consent sources)` to the conversation,
/// alternating user and assistant from a user row.
async fn add_rows(
    db: &Database,
    tenant_id: TenantId,
    conversation_id: &str,
    user_id: &str,
    rows: &[(String, Vec<String>)],
) {
    for (i, (content, sources)) in rows.iter().enumerate() {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        db.repositories()
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id,
                user_id,
                role,
                content,
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: Some("stub-model"),
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: sources,
            })
            .await
            .expect("message should be added");
    }
}

/// The prompt a turn assembles: every row and every persisted block, spliced
/// as the pipeline splices them, with the consent keys of each emitted row.
async fn load_prompt(
    db: &Database,
    tenant_id: TenantId,
    conversation_id: &str,
    user_id: &str,
) -> (Vec<ChatMessage>, Vec<Option<String>>, Vec<Vec<String>>) {
    let repos = db.repositories();
    let history = repos
        .chat
        .get_messages(conversation_id, user_id, tenant_id)
        .await
        .expect("messages should load");
    let blocks = repos
        .memory
        .list_compaction_blocks(conversation_id, tenant_id)
        .await
        .expect("blocks should load");
    let (messages, source_ids) =
        build_llm_messages_with_blocks(Some("system prompt"), &history, &blocks);
    let consents = source_ids
        .iter()
        .map(|id| {
            history
                .iter()
                .find(|row| Some(&row.id) == id.as_ref())
                .map_or_else(Vec::new, |row| row.ai_consent_sources.clone())
        })
        .collect();
    (messages, source_ids, consents)
}

/// Run the compactor over the prompt the next turn assembles, returning its
/// outcome and the prompt as the compactor left it.
async fn compact_next_turn(
    db: &Database,
    tenant_id: TenantId,
    conversation_id: &str,
    user_id: &str,
) -> (CompactionOutcome, Vec<ChatMessage>) {
    let (mut llm_messages, source_ids, source_consents) =
        load_prompt(db, tenant_id, conversation_id, user_id).await;
    let provider = ChatProvider::Custom(Arc::new(StubSummarizer::default()));
    let outcome = ConversationCompactor::new(small_window())
        .compact_if_needed(CompactionContext {
            repo: db.repositories().memory.as_ref(),
            provider: &provider,
            summary_prompt: CONVERSATION_SUMMARY_PROMPT,
            recorder: None,
            tenant_id,
            conversation_id,
            source_ids: &source_ids,
            source_consents: &source_consents,
            llm_messages: &mut llm_messages,
            summary_for_prompt: str::to_owned,
        })
        .await
        .expect("compaction should succeed");
    (outcome, llm_messages)
}

/// The role and text of each message, for comparing two prompts.
fn shape(messages: &[ChatMessage]) -> Vec<(MessageRole, &str)> {
    messages
        .iter()
        .map(|message| (message.role, message.content.as_str()))
        .collect()
}

/// A thread whose oldest run is all kept out of summaries persists its cut.
///
/// Nothing in that run may be summarized (carnet#1158), so the turn slides.
/// A slide that wrote nothing would leave every later turn to reload the
/// dropped rows, cross the emergency line and slide again with a moving
/// history start, as one athlete's ~136k-token prompt did (carnet#2083). The
/// cut is an omitted-turns block carrying none of the rows' content and
/// naming no consent, and the next turn's prompt sits under the warn line.
#[tokio::test]
async fn a_kept_out_oldest_run_persists_its_cut_and_the_next_load_fits() {
    let db = create_test_db().await.expect("test db should initialize");
    let (user_id, tenant_id) = seed_user_and_tenant(&db).await;
    let user_id = user_id.as_str();
    let conversation = db
        .repositories()
        .chat
        .create_conversation(user_id, tenant_id, "kept-out cut", "stub-model", None, None)
        .await
        .expect("conversation should be created");
    let config = small_window();
    let padding = "steady aerobic work on the bike this week ".repeat(5);
    // 30 rows of ~54 tokens: over warn, under emergency and the message cap,
    // so the turn summarizes, and the oldest `summarize_oldest_n` rows quote
    // Garmin.
    let rows: Vec<(String, Vec<String>)> = (0..30)
        .map(|i| {
            if i < config.summarize_oldest_n {
                (
                    format!("row-{i:02} Ta sortie Garmin de {GARMIN_ROW_FIGURE}. {padding}"),
                    vec![GARMIN.to_owned()],
                )
            } else {
                (format!("row-{i:02} {padding}"), Vec::new())
            }
        })
        .collect();
    add_rows(&db, tenant_id, &conversation.id, user_id, &rows).await;
    let history = db
        .repositories()
        .chat
        .get_messages(&conversation.id, user_id, tenant_id)
        .await
        .expect("messages should load");
    let (before, _, _) = load_prompt(&db, tenant_id, &conversation.id, user_id).await;
    let before = estimate_messages_tokens(&before);
    assert!(
        before >= config.warn_tokens() && before < config.emergency_tokens(),
        "premise: the thread sits in the summarize band, got {before}"
    );

    let (outcome, _) = compact_next_turn(&db, tenant_id, &conversation.id, user_id).await;

    let CompactionOutcome::SlidingWindow {
        dropped, omitted, ..
    } = outcome
    else {
        panic!("premise: a kept-out oldest run slides, got {outcome:?}");
    };
    assert!(
        dropped >= config.summarize_oldest_n,
        "the slide drops at least the kept-out run, dropped {dropped}"
    );
    assert_eq!(
        omitted.len(),
        1,
        "one contiguous run, one omitted-turns block"
    );
    let stored = db
        .repositories()
        .memory
        .list_compaction_blocks(&conversation.id, tenant_id)
        .await
        .expect("blocks should load");
    assert_eq!(stored.len(), 1, "the cut is persisted");
    let marker = &stored[0];
    assert_eq!(
        marker.first_message_id, history[0].id,
        "bug: the block does not start at the oldest dropped row"
    );
    assert_eq!(
        marker.last_message_id,
        history[dropped - 1].id,
        "bug: the block does not end at the newest dropped row"
    );
    assert!(
        !marker.summary.contains(GARMIN_ROW_FIGURE) && !marker.summary.contains("row-"),
        "the block carries nothing from the rows it covers: {}",
        marker.summary
    );
    assert!(
        marker.ai_consent_sources.is_empty(),
        "the block names no consent, so no consent filter withholds it and \
         re-expands the rows: {:?}",
        marker.ai_consent_sources
    );

    let (next, source_ids, _) = load_prompt(&db, tenant_id, &conversation.id, user_id).await;
    let next_tokens = estimate_messages_tokens(&next);
    assert!(
        next_tokens < config.warn_tokens(),
        "the next turn loads only what follows the cut: {next_tokens} tokens"
    );
    for covered in &history[..dropped] {
        assert!(
            !source_ids.contains(&Some(covered.id.clone())),
            "row {} is behind the cut and must not reload",
            covered.id
        );
    }
    assert!(
        next.iter()
            .all(|message| !message.content.contains(GARMIN_ROW_FIGURE)),
        "no Garmin row reaches the next prompt"
    );
    assert!(
        next.iter()
            .any(|message| message.content.contains(&marker.summary)),
        "the next prompt says earlier turns were omitted"
    );
}

/// A slide at the token cliff persists its cut, and the next turn does not
/// slide again.
///
/// The dropped head holds a summary spliced from an earlier block, so the cut
/// is persisted as one block per run of rows on either side of it: a single
/// block across both would overlap the earlier one, which the read side keeps,
/// skipping the new block and reloading every row it was meant to cut.
#[tokio::test]
async fn a_token_cliff_slide_persists_its_cut_and_the_next_turn_does_not_slide() {
    let db = create_test_db().await.expect("test db should initialize");
    let (user_id, tenant_id) = seed_user_and_tenant(&db).await;
    let user_id = user_id.as_str();
    let conversation = db
        .repositories()
        .chat
        .create_conversation(
            user_id,
            tenant_id,
            "token cliff cut",
            "stub-model",
            None,
            None,
        )
        .await
        .expect("conversation should be created");
    let config = small_window();
    let padding = "steady aerobic work on the bike this week ".repeat(13);
    // 30 rows of ~138 tokens: over the emergency line, under the message cap.
    let rows: Vec<(String, Vec<String>)> = (0..30)
        .map(|i| (format!("row-{i:02} {padding}"), Vec::new()))
        .collect();
    add_rows(&db, tenant_id, &conversation.id, user_id, &rows).await;
    let history = db
        .repositories()
        .chat
        .get_messages(&conversation.id, user_id, tenant_id)
        .await
        .expect("messages should load");
    db.repositories()
        .memory
        .insert_compaction_block(&InsertCompactionBlockParams {
            tenant_id,
            conversation_id: &conversation.id,
            summary: STUB_SUMMARY,
            summary_tokens: 12,
            original_tokens: 400,
            first_message_id: &history[4].id,
            last_message_id: &history[7].id,
            transport_policy: TransportPolicy::AnyTransport,
            about_user_id: None,
            ai_consent_sources: &[],
        })
        .await
        .expect("block should insert");
    let (before, _, _) = load_prompt(&db, tenant_id, &conversation.id, user_id).await;
    let before = estimate_messages_tokens(&before);
    assert!(
        before >= config.emergency_tokens(),
        "premise: the thread is over the emergency line, got {before}"
    );

    let (outcome, slid) = compact_next_turn(&db, tenant_id, &conversation.id, user_id).await;

    let CompactionOutcome::SlidingWindow { omitted, .. } = outcome else {
        panic!("premise: the token cliff slides, got {outcome:?}");
    };
    // The slide turn's prompt is the one the next turn replays: each cut run
    // reads as its omitted-turns note, and the summary inside the cut stays.
    let (replayed, _, _) = load_prompt(&db, tenant_id, &conversation.id, user_id).await;
    assert_eq!(
        shape(&slid),
        shape(&replayed),
        "the slide turn's prompt must read as the next turn's replay of it"
    );
    assert_eq!(
        omitted.len(),
        2,
        "one omitted-turns block per run of rows around the spliced summary"
    );
    assert_eq!(
        omitted[0].first_message_id, history[0].id,
        "bug: the first run does not start at the oldest row"
    );
    assert_eq!(
        omitted[0].last_message_id, history[3].id,
        "bug: the first run does not stop before the spliced summary"
    );
    assert_eq!(
        omitted[1].first_message_id, history[8].id,
        "bug: the second run does not start after the spliced summary"
    );

    // The athlete's next exchange.
    let next_rows = vec![
        ("row-30 how did the week go?".to_owned(), Vec::new()),
        ("row-31 it went well".to_owned(), Vec::new()),
    ];
    add_rows(&db, tenant_id, &conversation.id, user_id, &next_rows).await;
    let (next, source_ids, _) = load_prompt(&db, tenant_id, &conversation.id, user_id).await;
    let next_tokens = estimate_messages_tokens(&next);
    assert!(
        next_tokens < config.warn_tokens(),
        "the next turn loads only what follows the cut: {next_tokens} tokens"
    );
    assert!(
        !source_ids.contains(&Some(history[0].id.clone()))
            && !source_ids.contains(&Some(history[8].id.clone())),
        "rows behind the cut do not reload"
    );

    let (next_outcome, _) = compact_next_turn(&db, tenant_id, &conversation.id, user_id).await;
    assert!(
        matches!(next_outcome, CompactionOutcome::NoOp { .. }),
        "the turn after a persisted cut does not slide again: {next_outcome:?}"
    );
}

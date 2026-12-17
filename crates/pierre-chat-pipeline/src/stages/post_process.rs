// ABOUTME: Post-LLM content processing stage (stages 15-18) — canary scan, guardrails, verification, hook
// ABOUTME: Produces the final assistant content and any pending claim verdicts awaiting the message id
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::{AgentRuntimeContext, TurnOrigin, UnitSystem, SUPPORTED_LOCALES};
use pierre_database::database::ConversationRecord;
use pierre_providers::ai_scope;
use pierre_services::prompt_leak;
use tracing::warn;
use uuid::Uuid;

use crate::envelope::VerdictChip;
use crate::hooks::PipelineHooks;
use crate::next_steps::ModelOffers;
use crate::recorders::{turn_call_recorder, PERSONA_REWRITE_CALL_TYPE};
use crate::routine_card::{card_for_reply, closing, CardStage};
use crate::surface_profile::SurfaceProfile;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

use dravr_colleur::{
    apply_isolation_redaction, check_reply_conformance, enforce_conformance, PersonaStyle,
    RosterScope, StyleContract, StyleEditor, TextModel,
};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_EMPTY_REPLY, KEY_GUARDRAIL_BLOCKED_TOPIC,
    KEY_PERSONA_ISOLATION_REDACTED, KEY_REPLY_WITHHELD, KEY_VERIFICATION_BLOCK_FALLBACK,
};
use pierre_core::narration::{
    scrub_internal_narration, scrub_ungrounded_data_appeals, IdentityLeakMatch,
};
use pierre_llm::claim_judge::RecordedJudge;
use pierre_llm::provider_stop::ProviderStop;

use super::provider_stop;

use super::acronym_expansion::expand_acronyms_first_use;
use super::envelope_notice::{envelope_notice_block, notice_only_blocks, notice_reader};
use super::guardrails::apply_text_guardrails;
use super::parked_requests::{lift_parked_requests, ParkedRequests};
use super::plan_block::{append_block, plan_block_for_turn};
use super::prompt_assembly::resolve_user_persona;
use super::quick_replies::{lift_quick_replies, QuickReplies};
use super::roster_reads::coach_roster_scope;
use super::routine_draft::{lift_routine_block, LiftedRoutine};
#[cfg(feature = "tools-verification")]
use super::verification::{
    apply_claim_verification, ClaimVerificationOutcome, ClaimVerificationParams,
};
use super::{viz_blocks, viz_route};
#[cfg(feature = "tools-verification")]
use pierre_llm::stage::LlmStage;
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::envelope_notices::NoticeDay;

/// Aggregates the outputs of [`post_process_assistant_reply`] so the
/// caller can persist the assistant message first and then link any
/// claim verdicts to the resulting `message_id`.
///
/// The `pending_verdicts` field is compiled out when
/// `tools-verification` is disabled to keep the struct free of
/// `dravr_colleur` types.
pub(crate) struct PostProcessedReply {
    /// Final assistant content ready to be persisted and returned.
    pub content: String,
    /// Verdicts waiting for their assistant `message_id`. Always empty
    /// when the verification feature is disabled.
    #[cfg(feature = "tools-verification")]
    pub pending_verdicts: Vec<(dravr_colleur::ExtractedClaim, dravr_colleur::VerdictOutcome)>,
    /// Ordered visual blocks lifted out of the reply's prose, JSON-encoded,
    /// plus the plan card on a turn that saved a plan.
    /// `Some` only when at least one fenced `dravr-viz` block validated; the
    /// reply text then carries a positional marker where each block sat.
    pub content_blocks: Option<String>,
    /// `true` when the LLM reply was withheld and replaced with a canned
    /// localized string (canary hit, or the narration scrub emptied it).
    /// Downstream consumers of the reply text — Tier 2 fact extraction and
    /// playbook advice capture — must skip the turn: a canned string holds
    /// nothing to learn, and the withheld original must never be ingested.
    pub leak_replaced: bool,
    /// `true` when the platform wrote `content` in the model's place without
    /// withholding anything: a Guardian denial, a reconnect message, a blocked
    /// topic, the claim check's fallback. The athlete has their answer from
    /// the platform, so it is no reply of the agent's to count (carnet#1062).
    pub platform_written: bool,
    /// `Some` when the reply was withheld specifically because it identified
    /// as the underlying model/provider (a persona break), as opposed to a
    /// canary hit or an emptied scrub. Threaded onto
    /// [`crate::TurnTelemetry`] so the messaging surface can emit the
    /// `messaging.identity_leak` notify event with the matched pattern's
    /// class/locale labels.
    pub identity_leak: Option<IdentityLeakMatch>,
    /// Flagged claims to attach to the reply as chips. Non-empty only when the
    /// surface renders chips, which is exactly when the verification stage left
    /// the caveat banner out of `content`.
    pub verdict_chips: Vec<VerdictChip>,
    /// What the model offered beyond its prose: its quick replies (Stage
    /// 15.54, carnet#1486) and the card of the routine it proposed (Stage
    /// 18.5, carnet#1793). Empty on a reply the platform withheld or wrote
    /// itself.
    pub offers: ModelOffers,
    /// What the reply's `dravr-parked` fences name: the requests the athlete
    /// made that a guided walk defers to its end (Stage 15.54a,
    /// carnet#1938). Only a walk's probe turn keeps them. Empty on a reply
    /// the platform withheld or wrote itself.
    pub parked_requests: Vec<String>,
    /// How the provider stopped generating `content`, when `content` is still
    /// the model's reply. [`ProviderStop::Complete`] whenever it is platform
    /// text instead — a withheld reply, an emptied scrub, a deterministic
    /// short-circuit — since a provider's truncation says nothing about a
    /// string the platform wrote.
    pub provider_stop: ProviderStop,
}

/// Borrowed inputs to [`post_process_assistant_reply`], bundled to stay within
/// the argument-count lint. `raw_content` (owned/consumed) and `hooks` stay
/// separate arguments.
pub(crate) struct PostProcessInputs<'a> {
    pub ctx: &'a ChatPipelineContext,
    pub input: &'a TurnInput,
    pub conv: &'a ConversationRecord,
    /// Whose data the turn reads: a route map's track is read on it.
    pub seat: TurnSeat,
    pub agent_ctx: Option<&'a AgentRuntimeContext>,
    pub prompt_guard: &'a prompt_leak::PromptGuard,
    /// What the turn's surface can render, plus its resolved locale. Read for
    /// the plan-card capability that gates the plan block, the transport
    /// character ceiling the guardrails stage enforces, and the locale every
    /// canned reply renders in.
    pub profile: &'a SurfaceProfile,
    /// Names of the tools that actually ran this turn. A visual block claiming
    /// a `source_tool` outside this set is rejected, which is what makes the
    /// attribution verified rather than asserted.
    pub tools_called: &'a [String],
    /// The sessions this turn's writes reported. Those found outside their
    /// family's evidence envelope are the platform-written notice the reply
    /// carries; a plan day stored clean shows nothing.
    pub envelope_days: &'a [NoticeDay],
    /// The units the reply's reader reads, which the notice writes a pace in
    /// (`stages::units::reader_units`).
    pub notice_units: UnitSystem,
    /// Whether this turn stands on evidence gathered for it — a tool ran, or
    /// the prefetch injected an activity block.
    ///
    /// `false` means the reply was produced from conversation history alone, and
    /// the appeal scrub applies: the agent may still answer, it just cannot cite
    /// a lookup it did not perform (registre#202).
    pub turn_was_grounded: bool,
    /// Whether a coached athlete's data reached this turn — a roster tool ran,
    /// or a group room's member cards were in the prompt. Only then can a data
    /// block in the reply be someone else's, which is when the persona's
    /// athlete-attribution rule binds.
    pub roster_data_read: bool,
    /// The model this turn actually ran on.
    ///
    /// Needed because the persona repair re-prompts the SAME provider. Without
    /// it the repair sends no model, `resolve_model(None)` falls back to the
    /// env default, and on a provider that pins a model per subprocess — the
    /// ACP pool does — a mismatch discards the warm subprocess and pays a cold
    /// spawn on every repair turn.
    pub active_model: &'a str,
    /// How the provider stopped generating the reply handed in —
    /// [`ProviderStop::Complete`] when recovery already replaced it. Passed
    /// through to [`PostProcessedReply::provider_stop`] while the reply stays
    /// the model's, and dropped the moment it is withheld.
    pub provider_stop: ProviderStop,
}

/// Resolve the chatting coach's roster — the live members of the active groups
/// they coach — so the conformance stage can tell a cited athlete apart from a
/// stranger.
///
/// Queried only when the persona's contract sets `require_tenant_isolation` —
/// every other persona would pay a roster lookup that no rule reads. A failed
/// or empty lookup yields `None`, and the check fails CLOSED on it: citations
/// that cannot be verified are treated as foreign and redacted.
async fn resolve_roster_scope(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    contract: &StyleContract,
) -> Option<RosterScope> {
    if !contract.require_tenant_isolation {
        return None;
    }
    let coach_user_id = Uuid::parse_str(&input.user_id).ok()?;
    match coach_roster_scope(ctx.repos.groups.as_ref(), coach_user_id).await {
        Ok(scope) => Some(scope),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "roster lookup failed; tenant-isolation conformance fails closed: every athlete citation is treated as unverifiable"
            );
            None
        }
    }
}

/// Stage 16a then 16b: gloss first-use acronyms, then enforce the persona's
/// output-format contract.
///
/// Ordered, not merely adjacent: the gloss must land before the conformance
/// scan, or the scan reports the unglossed-acronym violation the gloss just
/// pre-empted. Both read the same contremaitre snapshot for that reason.
async fn apply_style_stages(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    roster_data_read: bool,
    content: String,
    locale: &str,
    active_model: &str,
) -> String {
    let contracts_snapshot = ctx.persona_contract_registry.snapshot();
    let content = expand_acronyms_first_use(&contracts_snapshot, &content, locale);

    // In strict_mode the reply is re-prompted into compliance before
    // verification; otherwise the violations are logged only (shadow mode).
    // Before the first contremaitre sync there is no contract, and the stage
    // no-ops rather than blocking chat.
    let persona = resolve_user_persona(ctx.repos.users.as_ref(), &input.user_id).await;
    let Some(contract) = contracts_snapshot.contract(persona) else {
        return content;
    };
    let roster = resolve_roster_scope(ctx, input, &contract.style).await;
    let post_contract = for_platform_post(input.origin, &contract.style);
    let style = PersonaStyle {
        persona: persona.as_str(),
        contract: post_contract.as_ref().unwrap_or(&contract.style),
        glossary: &contracts_snapshot.glossary,
    };
    let conformance_violations =
        check_reply_conformance(style, &content, roster.as_ref(), roster_data_read);
    tracing::debug!(
        persona = persona.as_str(),
        violations = conformance_violations.len(),
        "persona conformance scan complete"
    );
    // Leak repair before style repair: an isolation violation is cut
    // deterministically; only style violations may reach the LLM rewrite.
    let content = apply_isolation_redaction(
        &ctx.messaging_strings_registry
            .get(KEY_PERSONA_ISOLATION_REDACTED, locale),
        persona.as_str(),
        content,
        &conformance_violations,
        roster.as_ref(),
    );
    let recorder = turn_call_recorder(ctx, input, PERSONA_REWRITE_CALL_TYPE);
    let judge = ctx
        .chat_provider
        .as_deref()
        .map(|provider| RecordedJudge::new(provider, Some(&recorder)));
    let editor = StyleEditor {
        model: judge.as_ref().map(|judge| -> &dyn TextModel { judge }),
        template: &ctx.prompt_registry.persona_style_editor_prompt(),
        model_id: active_model,
    };
    enforce_conformance(
        editor,
        style,
        content,
        &conformance_violations,
        roster_data_read,
    )
    .await
}

/// The persona's contract as it binds a post the platform started, when that
/// differs from the contract itself.
///
/// A post the platform started (a check-in, a reaction, a brief) is a short
/// note its prompt keeps under about a hundred words with no headings, not a
/// data report, so it is never asked for the power-athlete's `label: value`
/// block. Required anyway, the block sent 19 of 20 power-athlete check-ins to
/// the style editor for a second call (carnet#2027). A turn whose prompt is the
/// athlete's own words, the backfill re-ask of their earlier question
/// included, answers them as any reply does. Every other rule binds the post
/// as it binds a reply.
fn for_platform_post(origin: TurnOrigin, contract: &StyleContract) -> Option<StyleContract> {
    (!origin.prompt_is_the_athletes() && contract.require_line_by_line_block).then(|| {
        StyleContract {
            require_line_by_line_block: false,
            ..contract.clone()
        }
    })
}

/// Lift inline visual blocks out of a reply, returning the marker-bearing prose
/// and the encoded blocks.
///
/// Runs on the RAW reply: the prose stages that follow would rewrite or
/// truncate the JSON. What continues down the prose path is text with a
/// positional marker where each block sat, so guardrails, acronym expansion and
/// conformance all operate on something a human would read.
async fn lift_viz_blocks(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    seat: TurnSeat,
    agent_ctx: Option<&AgentRuntimeContext>,
    tools_called: &[String],
    raw_content: String,
) -> (String, Option<String>, usize) {
    // Extraction is channel-agnostic. Messaging used to short-circuit here,
    // when a chart had nowhere to go on a channel that cannot render one
    // inline; it has somewhere now, because the egress mints a signed image URL
    // per block and sends it as media. Which channels get pixels rather than
    // the prose fallback is the egress's decision, not this stage's.
    // An agent with no `visuals:` grant is never shown the contract, so a fence
    // in its reply is not something we asked for. Extracting it anyway would
    // make the grant advisory; refusing keeps it a permission. The fence stays
    // in the text, visible, rather than being silently swallowed.
    // Same rule the prompt-assembly stage used to decide whether to teach the
    // contract. If the two ever disagree, an agent is told it may draw and then
    // has its block refused — which is precisely the raw-JSON reply this stage
    // exists to prevent.
    let granted = viz_blocks::granted_visuals(agent_ctx.map(|c| c.visuals.as_slice()));
    if granted.is_empty() {
        return (raw_content, None, 0);
    }
    let granted = granted.as_slice();
    // A route block names an activity or a proposed route and the platform
    // reads its line: the geometry is thousands of points, so the agent cites
    // it and never writes it. Reads happen before extraction because a block
    // without its line has no map to render and is refused like any other
    // faulty one.
    let mut tracks = viz_route::RouteTracks::new();
    viz_route::read_route_tracks(
        ctx,
        input,
        seat,
        granted,
        tools_called,
        &raw_content,
        &mut tracks,
    )
    .await;
    // A refused block is dropped from the reply and the prose stands alone:
    // the extraction already removed its fence and logged why. It is not
    // re-asked — over 30 days of dev traffic a repair never ran.
    let Some(extraction) = viz_blocks::extract_viz_blocks(
        &ctx.viz_schemas,
        granted,
        tools_called,
        &tracks,
        &raw_content,
    ) else {
        return (raw_content, None, 0);
    };

    // Re-encoding cannot realistically fail for values that were just parsed,
    // but if it did, keeping the marker text without the blocks would leave the
    // athlete reading a bare `⟦viz:0⟧`.
    let count = extraction.blocks.len();
    // Every fence was refused: the stage still hands back the cleaned text (the
    // fences are gone from it), but there is nothing to store. Serializing the
    // empty vec would persist a literal "[]" on the message and have the egress
    // negotiate media for zero blocks.
    if count == 0 {
        return (extraction.text, None, 0);
    }
    match serde_json::to_string(&extraction.blocks) {
        Ok(json) => (extraction.text, Some(json), count),
        Err(e) => {
            warn!(error = %e, "viz-blocks: extracted blocks failed to re-encode; leaving the reply as-is");
            (raw_content, None, 0)
        }
    }
}

/// Drop sentences that cite fetched data on a turn where nothing was fetched.
///
/// Live 2026-09-02, on a zero-tool turn and immediately after the athlete had
/// corrected it for the third time: «Roster data confirme: Date ride était bien
/// lundi». The agent turned the athlete's own correction into evidence against
/// him. On a grounded turn the same sentence is true, so this returns the reply
/// untouched (registre#202).
///
/// A reply that was *nothing but* appeals is left alone rather than emptied:
/// the narration scrub downstream owns the withhold-and-replace path, and two
/// stages competing for it is how a reply goes silently blank.
fn drop_ungrounded_data_appeals(
    raw_content: String,
    turn_was_grounded: bool,
    input: &TurnInput,
) -> String {
    if turn_was_grounded {
        return raw_content;
    }
    let appeal = scrub_ungrounded_data_appeals(&raw_content);
    if !appeal.fired() || appeal.cleaned.is_empty() {
        return raw_content;
    }
    tracing::warn!(
        tenant_id = %input.conversation_tenant_id,
        sentences_removed = appeal.removed,
        "appeal to fetched data scrubbed from a turn that fetched nothing"
    );
    appeal.cleaned
}

/// Whether a reply must be withheld from a messaging group chat: it is posted
/// into one and the turn drew on data kept to Dravr's members (carnet#1170).
pub(crate) const fn withholds_from_group_chat(
    posted_to_group_chat: bool,
    drawn_from_members_only: bool,
) -> bool {
    posted_to_group_chat && drawn_from_members_only
}

/// Whether the reply is withheld whole and replaced by the canned string.
///
/// On a canary hit, or when it is posted into a messaging group chat and the
/// turn drew on data kept to Dravr's members (carnet#1170). Every read the
/// turn made already withheld that data; a reply still marked as drawn from
/// it came through a path no gate covered.
fn withheld_whole(canary_hit: bool, conversation_id: &str) -> bool {
    if withholds_from_group_chat(
        ai_scope::serving_group_chat(),
        ai_scope::derived_members_only(),
    ) {
        warn!(
            conversation_id,
            "a group-chat reply drew on data kept to Dravr's members; withheld"
        );
        return true;
    }
    canary_hit
}

/// Run post-LLM content processing over the raw assistant reply.
///
/// Owns pipeline stages 15 through 18: canary scan, text guardrails,
/// claim verification, and the channel-specific
/// [`ResponsePostProcess`](super::super::hooks::ResponsePostProcess)
/// hook. Returns the content string alongside any pending verdicts so
/// the caller can persist them with the assistant `message_id` after
/// the message write succeeds — emitting verdicts before the message
/// exists would leave orphan rows if the message write failed.
pub(crate) async fn post_process_assistant_reply(
    inputs: PostProcessInputs<'_>,
    raw_content: String,
    hooks: &PipelineHooks<'_>,
) -> PostProcessedReply {
    let PostProcessInputs {
        ctx,
        input,
        conv,
        seat,
        agent_ctx,
        prompt_guard,
        profile,
        tools_called,
        envelope_days,
        notice_units,
        turn_was_grounded,
        roster_data_read,
        active_model,
        provider_stop,
    } = inputs;
    // Stage 15: Scan for verbatim system-prompt leaks / canary hits. A canary
    // hit is conclusive exfiltration — withhold the reply and return a canned
    // localized string instead. Shingle-only hits stay WARN (logged inside the
    // scan): the localized refusal templates live in the system prompt, so a
    // legitimate refusal reproduces prompt shingles by construction and
    // blocking on them would eat every refusal.
    let locale = profile.locale.as_str();
    // Keyed on the agent that answered this turn, the same salt the canary was
    // minted with in prompt assembly.
    let leak_report = prompt_leak::scan_assistant_reply(
        prompt_guard,
        &raw_content,
        input.conversation_tenant_id,
        input.turn_agent_id(conv),
    );
    // A withheld reply still carries this turn's envelope notice: the writes
    // went through, and each earns its warning (D3).
    let notice_alone = || {
        notice_only_blocks(
            &ctx.messaging_strings_registry,
            locale,
            notice_reader(conv),
            notice_units,
            envelope_days,
        )
    };
    // A reply posted into a messaging group chat never carries data kept to
    // Dravr's members (carnet#1170): one the turn still marks as drawn from it
    // is withheld whole, like a canary hit.
    if withheld_whole(leak_report.canary_hit, &input.conversation_id) {
        return PostProcessedReply {
            content: ctx
                .messaging_strings_registry
                .get(KEY_REPLY_WITHHELD, locale),
            #[cfg(feature = "tools-verification")]
            pending_verdicts: Vec::new(),
            content_blocks: notice_alone(),
            leak_replaced: true,
            platform_written: false,
            identity_leak: None,
            verdict_chips: Vec::new(),
            offers: ModelOffers::default(),
            parked_requests: Vec::new(),
            provider_stop: ProviderStop::Complete,
        };
    }

    // Stage 15.4: Model-identity leak. A Copilot tier owns the true system
    // slot, so when one serves the turn the model can answer as itself (« I'm
    // GitHub Copilot CLI, a terminal-based coding assistant » reached a live
    // Telegram user on 2026-07-22). That is a whole persona break, not
    // salvageable sentence-by-sentence — withhold the entire reply like a
    // canary hit. `leak_replaced = true` gates Tier-2 learning and stamps the
    // persisted row with `WITHHELD_REPLY_FINISH_REASON`, which is what keeps
    // the apology out of the agent turn's replayed history
    // — the row itself IS persisted (the athlete saw it), contrary to what this
    // comment claimed before 2026-08-02: WITHHELD_REPLY_TRANSCRIPT_MARKER only
    // ever reaches the fact-extraction prompt, never the database. The
    // detection is logged (alertable) inside `scan_assistant_reply`.
    if leak_report.identity_leak.is_some() {
        return PostProcessedReply {
            content: ctx
                .messaging_strings_registry
                .get(KEY_REPLY_WITHHELD, locale),
            #[cfg(feature = "tools-verification")]
            pending_verdicts: Vec::new(),
            content_blocks: notice_alone(),
            leak_replaced: true,
            platform_written: false,
            identity_leak: leak_report.identity_leak,
            verdict_chips: Vec::new(),
            offers: ModelOffers::default(),
            parked_requests: Vec::new(),
            provider_stop: ProviderStop::Complete,
        };
    }

    // Stage 15.54: the model's quick replies. Lifted before the visual
    // blocks' grant check returns early, so a fence is stripped for every
    // agent, on every surface, in rooms and guided walks alike; where they
    // may be offered is next_steps' to decide. Before claim verification: a
    // quick reply is the athlete's possible next message, not the coach's.
    let QuickReplies {
        text: raw_content,
        candidates: quick_replies,
    } = lift_quick_replies(&raw_content);

    // Stage 15.54a: the requests a guided walk defers to its end
    // (carnet#1938). Stripped like the quick replies, on every turn, so the
    // block is never shown, stored or verified as the agent's words; only a
    // walk's probe turn keeps what it names (follow-through).
    let ParkedRequests {
        text: raw_content,
        requests: parked_requests,
    } = lift_parked_requests(&raw_content);

    // Stage 15.54b: the routine block. Its fence is stripped like the quick
    // replies', for every agent, on every surface and every kind of turn, so
    // a block is never shown, stored or verified as the agent's words.
    // Whether it becomes a card is decided at Stage 18.5.
    let LiftedRoutine {
        text: raw_content,
        block: routine_block,
    } = lift_routine_block(&raw_content);

    // Stage 15.55: Inline visual blocks.
    let (raw_content, content_blocks, block_count) =
        lift_viz_blocks(ctx, input, seat, agent_ctx, tools_called, raw_content).await;

    // Stage 15.6: Internal-narration scrub. Drops prose sentences where the
    // model narrates about its hidden scaffolding («Je continue d'ignorer le
    // bloc caché — pas de XML brut»; live leak 2026-07-10) instead of
    // coaching. Runs on the prose path only — a schema-validated plan above
    // is card JSON, not prose. A reply that was pure narration is withheld
    // and replaced like a canary hit; a mixed reply continues with the
    // narration removed, so persist/extraction/outbound all see clean text.
    // Stage 15.55b: an ungrounded turn may not appeal to data as its authority.
    let raw_content = drop_ungrounded_data_appeals(raw_content, turn_was_grounded, input);

    let scrub = scrub_internal_narration(&raw_content);
    if scrub.fired() {
        tracing::warn!(
            tenant_id = %input.conversation_tenant_id,
            sentences_removed = scrub.removed,
            emptied = scrub.cleaned.is_empty(),
            "internal narration scrubbed from assistant reply"
        );
    }
    if scrub.fired() && scrub.cleaned.is_empty() {
        return PostProcessedReply {
            content: ctx.messaging_strings_registry.get(KEY_EMPTY_REPLY, locale),
            #[cfg(feature = "tools-verification")]
            pending_verdicts: Vec::new(),
            content_blocks: notice_alone(),
            leak_replaced: true,
            platform_written: false,
            identity_leak: None,
            verdict_chips: Vec::new(),
            offers: ModelOffers::default(),
            parked_requests: Vec::new(),
            provider_stop: ProviderStop::Complete,
        };
    }
    // An untouched reply passes through byte-identical; only a fired scrub
    // swaps in the cleaned text.
    let raw_content = if scrub.fired() {
        scrub.cleaned
    } else {
        raw_content
    };

    // Stage 16: Tier 6 text guardrails.
    let mut content = apply_text_guardrails(
        &ctx.harness_config_registry,
        &ctx.messaging_strings_registry,
        &raw_content,
        locale,
    );

    // A stage that swapped the model's words for platform text, or re-asked
    // for new ones, leaves the provider's stop describing nothing delivered.
    let provider_stop = provider_stop::kept_through(provider_stop, &raw_content, &content);
    // A reply the guardrails replaced or cut is no longer the one that
    // proposed the routine: it carries no card.
    let routine_block = routine_block.filter(|_| content == raw_content);

    // Stages 16a-16b: acronym gloss, then per-persona output-format conformance.
    // Cloned for the one comparison below — a few KB once per turn.
    let before_style = content.clone();
    content = apply_style_stages(ctx, input, roster_data_read, content, locale, active_model).await;
    let provider_stop = provider_stop::kept_through(provider_stop, &before_style, &content);

    // Stage 17: claim verification (gated behind tools-verification).
    #[cfg(not(feature = "tools-verification"))]
    let verdict_chips: Vec<VerdictChip> = Vec::new();
    #[cfg(feature = "tools-verification")]
    let (pending_verdicts, verdict_chips, provider_stop) = {
        let verification_config = agent_ctx.map_or_default(|c| {
            dravr_colleur::VerificationConfig::parse_from_system_prompt(&c.system_prompt)
        });
        let judge_recorder = turn_call_recorder(ctx, input, LlmStage::ClaimJudge.call_type());
        let ClaimVerificationOutcome {
            content: verified_content,
            pending_verdicts,
            chips,
        } = apply_claim_verification(ClaimVerificationParams {
            ctx,
            renders_chips: profile.render.blocks.verdict_chips,
            reply: &content,
            config: &verification_config,
            locale,
            user_id: &input.user_id,
            tenant_id: input.conversation_tenant_id,
            judge_recorder: Some(&judge_recorder),
        })
        .await;
        let provider_stop = provider_stop::kept_through(provider_stop, &content, &verified_content);
        content = verified_content;
        (pending_verdicts, chips, provider_stop)
    };

    // Read before the surface's own transform: whether the guardrails or the
    // claim check put the platform's words in the reply's place.
    let platform_written =
        is_platform_fallback(&ctx.messaging_strings_registry, &content, &raw_content);

    // Stage 18: ResponsePostProcess hook.
    if let Some(post) = hooks.response_post_process {
        content = post.transform(&content);
    }

    // Stage 18.5: the routine card. The draft is validated and parked, and
    // its summary ends the reply in the platform's own sentences, after every
    // stage that reads or rewrites the agent's words. Nothing here makes a
    // routine: only its owner's Confirm does (`routine_card::answer`).
    let (routine_card, closing_text) = match routine_block {
        Some(block) => {
            let stage = CardStage {
                ctx,
                input,
                conv,
                seat,
                profile,
            };
            (card_for_reply(&stage, block, &mut content).await, None)
        }
        // A post the platform composed may end on a card of the platform's
        // own: the offer to change the routine that is posting. Never on a
        // reply that says there is nothing to report, which must stay that
        // sentence alone to be withheld.
        None => closing(ctx, input, profile, hooks, &mut content).unzip(),
    };

    // Blocks survive only if their markers did. Guardrails, the too-long
    // truncation and the verification fallback each replace the reply wholesale
    // without knowing about blocks; shipping the blocks anyway would render a
    // chart underneath a refusal, positioned by a marker that no longer exists.
    let content_blocks = content_blocks.filter(|_| {
        let intact = viz_blocks::markers_intact(&content, block_count);
        if !intact {
            warn!(
                block_count,
                "viz-blocks: reply was rewritten after extraction and lost its markers; dropping the blocks"
            );
        }
        intact
    });

    // Stage 15.7: the plan card. On a turn that saved or read the athlete's
    // plan, the reply carries a `workout_plan` block projected from what the
    // tool stored — never from the reply's text, so nothing above could have
    // rewritten it and no marker positions it: the card sits beside the prose.
    let content_blocks = match plan_block_for_turn(ctx, input, conv, profile, tools_called).await {
        Some(block) => append_block(content_blocks, block),
        None => content_blocks,
    };

    // Stage 15.8: the envelope notice. What the envelope check found on this
    // turn's sessions, in the platform's own sentences, beside the plan card:
    // the model can explain a warning, but nothing it wrote can drop it.
    // A coach's thread about one athlete reads the athlete's anchors as theirs.
    let content_blocks = match envelope_notice_block(
        &ctx.messaging_strings_registry,
        locale,
        notice_reader(conv),
        notice_units,
        envelope_days,
    ) {
        Some(block) => append_block(content_blocks, block),
        None => content_blocks,
    };

    PostProcessedReply {
        content,
        #[cfg(feature = "tools-verification")]
        pending_verdicts,
        content_blocks,
        leak_replaced: false,
        platform_written,
        identity_leak: None,
        verdict_chips,
        offers: ModelOffers {
            quick_replies,
            routine_card,
            closing_text,
        },
        parked_requests,
        provider_stop,
    }
}

/// Whether `content` is one of the sentences a stage puts in the place of the
/// model's `original` reply, in whichever language it chose.
fn is_platform_fallback(strings: &MessagingStringsRegistry, content: &str, original: &str) -> bool {
    content != original
        && SUPPORTED_LOCALES.iter().any(|locale| {
            [KEY_GUARDRAIL_BLOCKED_TOPIC, KEY_VERIFICATION_BLOCK_FALLBACK]
                .into_iter()
                .any(|key| content == strings.get(key, locale))
        })
}

#[cfg(test)]
mod tests {
    use dravr_colleur::StyleContract;
    use pierre_contremaitre::messaging_strings::{
        MessagingStringsRegistry, KEY_GUARDRAIL_BLOCKED_TOPIC, KEY_VERIFICATION_BLOCK_FALLBACK,
    };
    use pierre_core::models::{PostPurpose, TurnOrigin};

    use super::{for_platform_post, is_platform_fallback, withholds_from_group_chat};

    // carnet#1170: only a group-chat reply drawn from members-only data is
    // withheld; the member's own direct message keeps it.
    #[test]
    fn a_reply_is_withheld_only_from_a_group_chat_it_draws_members_only_data_into() {
        assert!(withholds_from_group_chat(true, true));
        assert!(
            !withholds_from_group_chat(false, true),
            "a direct message keeps it"
        );
        assert!(!withholds_from_group_chat(true, false));
    }

    fn power_athlete() -> StyleContract {
        StyleContract {
            require_line_by_line_block: true,
            forbid_softeners: vec!["nice work".to_owned()],
            ..StyleContract::default()
        }
    }

    /// carnet#2027: a platform post is not asked for the power-athlete's
    /// `label: value` block, and keeps every other rule of the persona.
    #[test]
    fn a_platform_post_is_not_held_to_the_line_by_line_block() {
        let relaxed =
            for_platform_post(TurnOrigin::Platform(PostPurpose::CheckIn), &power_athlete())
                .expect("post-process bug: a platform post kept the line-by-line requirement");
        assert!(
            !relaxed.require_line_by_line_block,
            "post-process bug: a platform post is still asked for the block"
        );
        assert_eq!(
            relaxed.forbid_softeners,
            vec!["nice work".to_owned()],
            "post-process bug: relaxing the block dropped another persona rule"
        );
    }

    /// A reply to the athlete's own words is held to the whole contract, block
    /// included: their message, and their earlier question asked again once
    /// their history loaded.
    #[test]
    fn a_reply_to_the_athlete_keeps_the_line_by_line_block() {
        assert!(
            for_platform_post(TurnOrigin::Athlete, &power_athlete()).is_none(),
            "post-process bug: an athlete's reply lost the persona's block requirement"
        );
        assert!(
            for_platform_post(
                TurnOrigin::Platform(PostPurpose::BackfillComplete),
                &power_athlete()
            )
            .is_none(),
            "post-process bug: the answer to the athlete's re-asked question lost the \
             persona's block requirement"
        );
    }

    /// A reply a stage replaced whole is the platform's; one it only edited
    /// is still the agent's.
    #[test]
    fn a_reply_swapped_for_a_fallback_is_the_platforms() {
        let strings = MessagingStringsRegistry::new();
        let reply = "212 W on average.";
        for key in [KEY_GUARDRAIL_BLOCKED_TOPIC, KEY_VERIFICATION_BLOCK_FALLBACK] {
            for locale in ["en", "fr"] {
                let fallback = strings.get(key, locale);
                assert!(
                    !fallback.is_empty(),
                    "the catalogue words {key} in {locale}"
                );
                assert!(
                    is_platform_fallback(&strings, &fallback, reply),
                    "{key} in {locale} is the platform's sentence"
                );
            }
        }
        for kept in [reply, "212 W on average. (checked)"] {
            assert!(
                !is_platform_fallback(&strings, kept, reply),
                "{kept:?} is the agent's"
            );
        }
    }
}

// ABOUTME: Pins the turn envelope — one turn decomposed against two surfaces' render capabilities
// ABOUTME: Proves prose is byte-identical across surfaces and a flagged claim gets exactly one affordance

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What the envelope guarantees.
//!
//! The same turn is built twice, once against the in-app profile and once
//! against a messaging profile, from one [`TurnState`]. What changes between
//! the two is which blocks exist; what must not change is what the agent
//! actually said.
//!
//! Two of the assertions here exist because their subject fails *silently*:
//!
//! - A flagged claim reaching the athlete twice — once as a chip, once as a
//!   banner folded into the prose — reads as a working feature. Nothing errors.
//! - `messaging.identity_leak` not firing looks exactly like no persona break
//!   having happened. A withheld reply is invisible from outside the turn, so
//!   the alert is the only signal, and a test is the only thing that keeps it
//!   wired.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_core::transport::TransportPolicy;
use std::collections::HashMap;

use pierre_chat_pipeline::{
    build_envelope, ProseFormat, QuotaLevel, QuotaState, QuotaWarningState, ReconnectPrompt,
    ReplyBlock, SurfaceId, SurfaceProfile, SurfaceRequest, TurnState, TurnTelemetry, VerdictChip,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    AiConsentOffer, ConversationRecord, ConversationTurnId, MessageRecord, TenantId,
    CHANNEL_TYPE_WEB,
};
use pierre_core::narration::{IdentityLeakMatch, IdentityPatternClass};
use pierre_mcp_server::services::messaging_ingress::identity_leak_notify::{
    emit_identity_leak, LeakContext,
};
use pierre_mcp_server::services::messaging_ingress::surface::messaging_surface_request;
use pierre_test_support::log_capture::{self, CapturedEvents};

// ============================================================================
// Fixtures
// ============================================================================

/// The agent's own words. Every assertion about prose compares against this
/// exact string, so a surface that quietly rewrote the reply fails loudly.
const REPLY: &str = "Ta charge grimpe depuis trois semaines. On coupe jeudi.";

/// The pre-formatted list `get_activities` hands back.
const ACTIVITY_LIST: &str =
    "Your Activities:\n\n1. [Run] Tempo - 2026-08-01 - 10.00 km - 0:45:00\n\
     2. [Ride] Endurance - 2026-08-03 - 60.00 km - 2:10:00";

/// The agent the turn ran as — not the conversation's title, which keeps
/// whatever the thread was created under.
const AGENT_TITLE: &str = "Marathon Agent";

/// A stored chart spec plus a stored plan, on the one `content_blocks` rail.
const STORED_BLOCKS: &str = r#"[{"type":"chart","source_tool":"get_activities","title":"Charge"},
     {"type":"workout_plan","source_tool":"save_training_plan","plan":{"weeks":3}}]"#;

fn in_app_profile() -> SurfaceProfile {
    SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Web,
        locale: "fr".to_owned(),
        transport: None,
        prose_contract: None,
    })
}

fn telegram_profile() -> SurfaceProfile {
    SurfaceProfile::resolve(&messaging_surface_request(
        ChannelType::Telegram,
        "fr".to_owned(),
        None,
    ))
}

fn message(id: &str, role: &str, content: &str, blocks: Option<&str>) -> MessageRecord {
    MessageRecord {
        id: id.to_owned(),
        conversation_id: "conv-1".to_owned(),
        role: role.to_owned(),
        content: content.to_owned(),
        token_count: Some(42),
        prompt_tokens: Some(120),
        model: Some("opus".to_owned()),
        finish_reason: Some("stop".to_owned()),
        content_blocks: blocks.map(str::to_owned),
        created_at: "2026-08-24T00:00:00Z".to_owned(),
        transport_policy: TransportPolicy::AnyTransport,
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: Vec::new(),
    }
}

fn conversation() -> ConversationRecord {
    ConversationRecord {
        id: "conv-1".to_owned(),
        user_id: "user-1".to_owned(),
        tenant_id: "tenant-1".to_owned(),
        title: "Charge".to_owned(),
        model: "opus".to_owned(),
        agent_id: None,
        session_id: None,
        total_tokens: 162,
        created_at: "2026-08-24T00:00:00Z".to_owned(),
        updated_at: "2026-08-24T00:05:00Z".to_owned(),
        group_id: None,
        channel_type: CHANNEL_TYPE_WEB.to_owned(),
        onboarding_state: None,
        archived_at: None,
        personal: false,
        subject_user_id: None,
        subject_group_id: None,
    }
}

/// Telemetry with the three cost-attribution fields populated by name.
fn telemetry(identity_leak: Option<IdentityLeakMatch>) -> TurnTelemetry {
    TurnTelemetry {
        model: "claude-opus-4".to_owned(),
        provider_name: "copilot_headless".to_owned(),
        tools_called: vec!["get_activities".to_owned(), "get_athlete".to_owned()],
        tool_calls_count: 2,
        activity_list_captured: true,
        activities_prefetched: false,
        usage: None,
        quota_exempt_usage: None,
        identity_leak,
        provider_warnings: Vec::new(),
    }
}

/// One turn's raw output, before any surface has seen it.
fn turn_state() -> TurnState {
    TurnState {
        turn_id: ConversationTurnId::new(),
        user_message: message("msg-user", "user", "Comment va ma charge?", None),
        assistant_message: message("msg-asst", "assistant", REPLY, Some(STORED_BLOCKS)),
        conversation: conversation(),
        content: REPLY.to_owned(),
        finish_reason: Some("stop".to_owned()),
        activity_list: Some(ACTIVITY_LIST.to_owned()),
        introduction_end: None,
        telemetry: telemetry(None),
        quota: QuotaState::Ok,
        reconnect: None,
        ai_consent: Vec::new(),
        verdict_chips: Vec::new(),
        scene_images: Vec::new(),
        actions: Vec::new(),
        actions_title: None,
        answered_by: Some(AGENT_TITLE.to_owned()),
    }
}

fn prose_of(blocks: &[ReplyBlock]) -> &str {
    blocks
        .iter()
        .find_map(|block| match block {
            ReplyBlock::Prose { text } => Some(text.as_str()),
            _ => None,
        })
        .expect("every reply carries prose")
}

// ============================================================================
// One turn, two surfaces
// ============================================================================

/// The in-app surface draws the list, the plan and the chart itself, so each
/// leaves the pipeline as its own block and the prose is the agent's sentences
/// and nothing else.
/// The agent the reply spoke as travels on the envelope untouched, so the reply
/// notification names that agent rather than the conversation's title.
#[test]
fn the_envelope_names_the_agent_the_reply_spoke_as() {
    let envelope = build_envelope(&in_app_profile(), turn_state());
    assert_eq!(envelope.answered_by.as_deref(), Some(AGENT_TITLE));
    assert_ne!(envelope.conversation.title, AGENT_TITLE);
}

#[test]
fn in_app_surface_gets_a_block_per_affordance() {
    let envelope = build_envelope(&in_app_profile(), turn_state());
    let blocks = &envelope.assistant.blocks;

    assert_eq!(
        prose_of(blocks),
        REPLY,
        "an in-app reply is the coach's sentences verbatim — nothing is folded in"
    );

    let activity = blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::ActivityList { text } => Some(text.as_str()),
            _ => None,
        })
        .expect("an in-app surface draws its own activity panel");
    assert_eq!(activity, ACTIVITY_LIST);

    let plan = blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::WorkoutPlan { plan, .. } => Some(plan.as_str()),
            _ => None,
        })
        .expect("an in-app surface renders a plan as a card");
    assert_eq!(plan, r#"{"weeks":3}"#);

    // Inline, from the spec — the surface draws it at the athlete's own theme.
    let scene = blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::Scene { specs } => Some(specs.as_str()),
            _ => None,
        })
        .expect("an in-app surface draws a scene inline");
    assert!(
        scene.contains("\"chart\"") && !scene.contains("workout_plan"),
        "the scene block carries only the chart specs: {scene}"
    );
    assert!(
        !blocks
            .iter()
            .any(|b| matches!(b, ReplyBlock::SceneImage { .. })),
        "a surface that draws a spec is never also sent pixels of it"
    );
}

/// A text channel draws none of those, so the list folds into the prose and no
/// block claims an affordance the channel does not have.
#[test]
fn messaging_surface_folds_what_it_cannot_draw() {
    let profile = telegram_profile();
    assert_eq!(profile.render.prose, ProseFormat::PlainText);

    let envelope = build_envelope(&profile, turn_state());
    let blocks = &envelope.assistant.blocks;

    let prose = prose_of(blocks);
    assert!(
        prose.ends_with(REPLY),
        "the coach's sentences survive the fold unchanged: {prose}"
    );
    assert!(
        prose.contains("1. [Run] Tempo"),
        "the athlete's activities must be IN the prose where there is no panel: {prose}"
    );
    assert!(
        prose.find("1. [Run] Tempo").unwrap() < prose.find(REPLY).unwrap(),
        "the list comes before the analysis that refers to it: {prose}"
    );

    assert!(
        !blocks
            .iter()
            .any(|b| matches!(b, ReplyBlock::ActivityList { .. })),
        "a channel with no panel must not be handed an activity block"
    );
    assert!(
        !blocks
            .iter()
            .any(|b| matches!(b, ReplyBlock::WorkoutPlan { .. })),
        "a channel with no card renderer must not be handed a plan block"
    );
    assert!(
        !blocks.iter().any(|b| matches!(b, ReplyBlock::Scene { .. })),
        "a channel that cannot draw a spec must not be handed one"
    );
}

/// The agent's introduction, the sentence the first reply in a thread is asked
/// to open with.
const INTRODUCTION: &str = "Je suis Marathon Agent de Dravr, là pour préparer ton marathon.";

/// A first reply: the introduction, then the analysis.
fn introduced_turn_state() -> TurnState {
    let mut state = turn_state();
    state.content = format!("{INTRODUCTION} {REPLY}");
    state.introduction_end = Some(INTRODUCTION.len() + 1);
    state
}

/// A first reply on a channel with no panel opens with the agent's
/// introduction, then the list, then the analysis that refers to it — never a
/// list dump ahead of « Je suis … » (carnet#1039).
#[test]
fn a_folded_list_follows_the_introduction_it_would_otherwise_precede() {
    let envelope = build_envelope(&telegram_profile(), introduced_turn_state());
    let prose = prose_of(&envelope.assistant.blocks);

    let introduction = prose
        .find(INTRODUCTION)
        .expect("the introduction is delivered");
    let list = prose.find("1. [Run] Tempo").expect("the list is folded in");
    let analysis = prose.find(REPLY).expect("the analysis is delivered");
    assert_eq!(introduction, 0, "the introduction opens the reply: {prose}");
    assert!(
        introduction < list && list < analysis,
        "introduction, then the list, then the analysis: {prose}"
    );
    assert_eq!(
        prose,
        format!("{INTRODUCTION}\n\n{}\n\n{REPLY}", ACTIVITY_LIST.trim_end()),
        "the fold adds paragraph breaks around the list and rewrites none of the words"
    );
}

/// Where the list is its own panel, the introduction changes nothing: the
/// prose is the agent's sentences verbatim, in the order it wrote them.
#[test]
fn an_introduction_leaves_an_in_app_reply_as_written() {
    let state = introduced_turn_state();
    let content = state.content.clone();
    let envelope = build_envelope(&in_app_profile(), state);
    assert_eq!(prose_of(&envelope.assistant.blocks), content);
}

/// The agent's own sentences are byte-identical on both surfaces.
///
/// Everything else about the two envelopes differs; this is the part that is
/// not allowed to. A surface-specific rewrite of the reply text is how two
/// athletes on two channels get told different things by the same turn.
#[test]
fn the_agent_sentences_are_byte_identical_across_surfaces() {
    let web = build_envelope(&in_app_profile(), turn_state());
    let telegram = build_envelope(&telegram_profile(), turn_state());

    let web_prose = prose_of(&web.assistant.blocks);
    let telegram_prose = prose_of(&telegram.assistant.blocks);

    assert_eq!(web_prose, REPLY);
    assert!(telegram_prose.ends_with(REPLY));
    assert_eq!(
        telegram_prose.strip_suffix(REPLY).map(str::trim),
        Some(ACTIVITY_LIST.trim()),
        "the only difference between the two is the folded list, never the words"
    );
}

// ============================================================================
// Exactly one verdict affordance
// ============================================================================

/// A surface that renders chips gets chips and an untouched reply.
#[test]
fn a_chip_surface_gets_chips_and_no_banner() {
    let mut state = turn_state();
    state.verdict_chips = vec![VerdictChip {
        claim: "Ton VO2max est de 82.".to_owned(),
        contradicted: true,
    }];
    let envelope = build_envelope(&in_app_profile(), state);
    let blocks = &envelope.assistant.blocks;

    let chips = blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::Verdicts { chips } => Some(chips),
            _ => None,
        })
        .expect("a chip-capable surface gets the flagged claims as chips");
    assert_eq!(chips.len(), 1);
    assert_eq!(chips[0].claim, "Ton VO2max est de 82.");
    assert!(chips[0].contradicted);

    // The banner is the other half of the XOR: the verification stage leaves
    // the reply alone when chips render, so the claim appears exactly once.
    assert_eq!(
        prose_of(blocks),
        REPLY,
        "a chip surface must not ALSO carry the caveat banner in its prose"
    );
}

/// A surface without chips gets the banner in its prose and no chip block —
/// the same claim, once, in the register the surface can show.
#[test]
fn a_banner_surface_gets_no_chip_block() {
    // What the verification stage produces for a surface without chips: the
    // banner already folded into the reply, and an empty chip list.
    let mut state = turn_state();
    state.content = format!("{REPLY}\n\n---\nÀ vérifier:\n- Ton VO2max est de 82.");
    state.verdict_chips = Vec::new();

    let envelope = build_envelope(&telegram_profile(), state);
    let blocks = &envelope.assistant.blocks;

    assert!(
        !blocks
            .iter()
            .any(|b| matches!(b, ReplyBlock::Verdicts { .. })),
        "a surface that cannot draw chips must not be handed a chip block"
    );
    let prose = prose_of(blocks);
    assert_eq!(
        prose.matches("Ton VO2max est de 82.").count(),
        1,
        "the flagged claim is surfaced exactly once: {prose}"
    );
}

// ============================================================================
// Reconnect and quota notices
// ============================================================================

/// The reconnect URL leaves as a field, so a surface with a control renders one
/// instead of asking the athlete to pick a link out of a sentence.
#[test]
fn a_reconnect_prompt_becomes_a_block_not_prose() {
    let mut state = turn_state();
    state.reconnect = Some(ReconnectPrompt {
        provider: "whoop".to_owned(),
        display_name: "WHOOP".to_owned(),
        url: "https://dravr.test/r/abc123".to_owned(),
        text: "Ta connexion WHOOP a expiré : https://dravr.test/r/abc123".to_owned(),
    });

    let envelope = build_envelope(&in_app_profile(), state);
    let block = envelope
        .assistant
        .blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::Reconnect { provider, url, .. } => Some((provider.as_str(), url.as_str())),
            _ => None,
        })
        .expect("a reconnect-capable surface gets a call-to-action block");
    assert_eq!(block, ("whoop", "https://dravr.test/r/abc123"));
    assert!(
        !prose_of(&envelope.assistant.blocks).contains("https://dravr.test"),
        "the URL belongs to the control, not to the sentence"
    );
}

/// A reply carrying the envelope notice the platform wrote beside its plan
/// (carnet#1495).
fn envelope_notice_state() -> TurnState {
    const STORED: &str = r#"[{"type":"workout_plan","source_tool":"save_training_plan","plan":{"weeks":3}},
         {"type":"envelope_notice","heading":"Saved as written, outside what the evidence supports:",
          "lines":["2026-07-14 mar: The average of work and float is about 72% of maximal aerobic intensity, below 80%."]}]"#;
    let mut state = turn_state();
    state.assistant_message = message("msg-asst", "assistant", REPLY, Some(STORED));
    state
}

/// In-app the notice is its own panel beside the plan card, and the agent's
/// sentences stay exactly as written.
#[test]
fn an_envelope_notice_is_its_own_block_beside_the_plan_in_app() {
    let envelope = build_envelope(&in_app_profile(), envelope_notice_state());
    let blocks = &envelope.assistant.blocks;
    let kinds: Vec<&str> = blocks.iter().map(|b| b.kind().as_str()).collect();
    let plan = kinds.iter().position(|k| *k == "workout_plan");
    let notice = kinds.iter().position(|k| *k == "envelope_notice");
    assert!(
        plan.zip(notice).is_some_and(|(p, n)| n == p + 1),
        "the notice follows the plan card: {kinds:?}"
    );
    let lines = blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::EnvelopeNotice { lines, .. } => Some(lines.clone()),
            _ => None,
        })
        .expect("an envelope notice block");
    assert_eq!(lines.len(), 1, "bug: one line per stored session");
    assert_eq!(
        prose_of(blocks),
        REPLY,
        "the notice is not folded into the prose"
    );
    assert!(
        !kinds.contains(&"scene"),
        "the notice is never handed to the chart renderer as a visual"
    );
}

/// A messaging channel has no panel for it, so the notice reaches the athlete
/// folded into the reply text: under the agent's sentences, never instead.
#[test]
fn a_messaging_surface_reads_the_envelope_notice_in_the_reply() {
    let envelope = build_envelope(&telegram_profile(), envelope_notice_state());
    let blocks = &envelope.assistant.blocks;
    assert!(
        !blocks
            .iter()
            .any(|b| matches!(b, ReplyBlock::EnvelopeNotice { .. })),
        "no block the channel cannot draw"
    );
    let prose = prose_of(blocks);
    let reply = prose.find(REPLY);
    let notice = prose.find("outside what the evidence supports");
    assert!(
        reply.zip(notice).is_some_and(|(r, n)| n > r),
        "the notice follows the agent's sentences: {prose}"
    );
    assert!(
        prose.contains("2026-07-14 mar: The average"),
        "bug: the session's line is folded in whole: {prose}"
    );
}

/// A reply offering the switch for a consent its read held back, its stored
/// entry beside the chart and the plan as the row holds it (carnet#1968).
fn ai_consent_state() -> TurnState {
    const STORED: &str = r#"[{"type":"chart","source_tool":"get_activities","title":"Charge"},
         {"type":"workout_plan","source_tool":"save_training_plan","plan":{"weeks":3}},
         {"type":"ai_consent","consents":[{"provider":"garmin","relayed_through":["intervals_icu"]}]}]"#;
    let mut state = turn_state();
    state.assistant_message = message("msg-asst", "assistant", REPLY, Some(STORED));
    state.ai_consent = vec![AiConsentOffer {
        provider: "garmin".to_owned(),
        relayed_through: vec!["intervals_icu".to_owned()],
    }];
    state
}

/// The web app draws the switch under the reply, after the plan card and
/// before the charts, and its stored entry is never read as a chart.
#[test]
fn the_web_app_draws_the_consent_switch_as_its_own_block() {
    let envelope = build_envelope(&in_app_profile(), ai_consent_state());
    let blocks = &envelope.assistant.blocks;
    let kinds: Vec<&str> = blocks.iter().map(|b| b.kind().as_str()).collect();
    let plan = kinds.iter().position(|k| *k == "workout_plan");
    let switch = kinds.iter().position(|k| *k == "ai_consent");
    let scene = kinds.iter().position(|k| *k == "scene");
    assert!(
        plan.zip(switch).is_some_and(|(p, s)| s == p + 1)
            && switch.zip(scene).is_some_and(|(s, c)| c == s + 1),
        "bug: the switch follows the plan card and precedes the charts: {kinds:?}"
    );
    let consents = blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::AiConsent { consents } => Some(consents.clone()),
            _ => None,
        })
        .expect("an ai_consent block");
    assert_eq!(
        consents,
        [AiConsentOffer {
            provider: "garmin".to_owned(),
            relayed_through: vec!["intervals_icu".to_owned()],
        }],
        "bug: the block carries the turn's switches as the state handed them"
    );
    let specs = blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::Scene { specs } => Some(specs.as_str()),
            _ => None,
        })
        .expect("the chart");
    assert!(
        !specs.contains("ai_consent"),
        "bug: the stored switch is handed to the chart renderer: {specs}"
    );
    assert_eq!(
        prose_of(blocks),
        REPLY,
        "the switch is not folded into the prose"
    );
}

/// The phone app and a messaging chat draw no switch, and nothing is folded
/// in its place: the model's note named the settings there instead.
#[test]
fn a_surface_without_the_switch_gets_no_block_and_no_fold() {
    let mobile = SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Mobile,
        locale: "fr".to_owned(),
        transport: None,
        prose_contract: None,
    });
    for profile in [mobile, telegram_profile()] {
        let offered = build_envelope(&profile, ai_consent_state());
        assert!(
            !offered
                .assistant
                .blocks
                .iter()
                .any(|b| matches!(b, ReplyBlock::AiConsent { .. })),
            "bug: {} is handed a switch it cannot draw",
            profile.surface.as_str()
        );
        let mut without = ai_consent_state();
        without.ai_consent.clear();
        assert_eq!(
            offered.assistant.blocks,
            build_envelope(&profile, without).assistant.blocks,
            "bug: {} folds something for a switch it does not draw",
            profile.surface.as_str()
        );
    }
}

/// A soft quota hit reaches the athlete inside the reply they are already
/// reading, with the counters the client renders.
#[test]
fn a_quota_warning_becomes_a_notice_block() {
    let mut state = turn_state();
    state.quota = QuotaState::Warning(QuotaWarningState {
        level: QuotaLevel::Burst,
        current: 240,
        limit: 200,
        resets_at: "2026-08-25T00:00:00Z".to_owned(),
    });

    let envelope = build_envelope(&in_app_profile(), state);
    let notice = envelope
        .assistant
        .blocks
        .iter()
        .find_map(|b| match b {
            ReplyBlock::Notice { kind } => Some(kind),
            _ => None,
        })
        .expect("a flagged quota reaches the athlete as a notice");
    let pierre_chat_pipeline::NoticeKind::QuotaWarning(warning) = notice;
    assert_eq!(warning.level, QuotaLevel::Burst);
    assert_eq!(warning.current, 240);
    assert_eq!(warning.limit, 200);
    assert_eq!(warning.resets_at, "2026-08-25T00:00:00Z");
    assert_eq!(envelope.quota, QuotaState::Warning(warning.clone()));
}

// ============================================================================
// Cost attribution
// ============================================================================

/// The three fields the per-turn LLM usage row is written from survive by name.
///
/// Losing one costs nothing visible — the turn answers, the athlete is happy,
/// and the cost simply stops being attributable to a model or a provider.
#[test]
fn telemetry_carries_the_cost_attribution_fields_by_name() {
    let envelope = build_envelope(&in_app_profile(), turn_state());
    assert_eq!(envelope.telemetry.model, "claude-opus-4");
    assert_eq!(envelope.telemetry.provider_name, "copilot_headless");
    assert_eq!(
        envelope.telemetry.tools_called,
        vec!["get_activities".to_owned(), "get_athlete".to_owned()]
    );
    assert_eq!(envelope.telemetry.tool_calls_count, 2);
}

// ============================================================================
// The persona-break alert
// ============================================================================

/// One `target: "notify"` event, with every field rendered as a string.
#[derive(Clone, Debug)]
struct NotifyEvent {
    event: String,
    fields: HashMap<String, String>,
}

/// The `notify` events captured so far, each required to name its `event`.
fn notify_events(events: &CapturedEvents) -> Vec<NotifyEvent> {
    log_capture::drain(events)
        .into_iter()
        .map(|fields| {
            let event = fields
                .get("event")
                .cloned()
                .unwrap_or_else(|| panic!("notify event with no `event` field: {fields:?}"));
            NotifyEvent { event, fields }
        })
        .collect()
}

fn leak_context() -> LeakContext<'static> {
    LeakContext {
        conversation_tenant_id: TenantId::from_uuid(uuid::Uuid::nil()),
        conversation_id: "conv-1",
        channel: "telegram",
    }
}

/// A withheld persona break still fires `messaging.identity_leak`.
///
/// The athlete received the canned withheld string, so the turn looks entirely
/// ordinary from outside — this alert is the only thing that says otherwise,
/// and it is silent when it breaks.
#[test]
fn a_withheld_persona_break_still_fires_the_notify_event() {
    let mut state = turn_state();
    state.telemetry = telemetry(Some(IdentityLeakMatch {
        class: IdentityPatternClass::Product,
        locale: "any",
        pattern_index: 7,
    }));
    let turn_id = state.turn_id.to_string();
    let envelope = build_envelope(&telegram_profile(), state);

    let (events, _guard) = log_capture::capture_notify();
    emit_identity_leak(&envelope, &leak_context());

    let captured = notify_events(&events);
    let leak: Vec<&NotifyEvent> = captured
        .iter()
        .filter(|e| e.event == "messaging.identity_leak")
        .collect();
    assert_eq!(
        leak.len(),
        1,
        "a withheld persona break must emit exactly one alert, saw {:?}",
        captured.iter().map(|e| e.event.clone()).collect::<Vec<_>>()
    );
    let fields = &leak[0].fields;
    assert_eq!(
        fields.get("conversation_id").map(String::as_str),
        Some("conv-1")
    );
    assert_eq!(
        fields.get("turn_id").map(String::as_str),
        Some(turn_id.as_str())
    );
    assert_eq!(fields.get("channel").map(String::as_str), Some("telegram"));
    assert_eq!(
        fields.get("model").map(String::as_str),
        Some("claude-opus-4"),
        "the alert names the model that broke persona"
    );
    assert_eq!(fields.get("pattern_index").map(String::as_str), Some("7"));
    assert_eq!(
        fields.get("pattern_locale").map(String::as_str),
        Some("any")
    );
    assert!(
        fields.contains_key("pattern_class"),
        "the pattern class labels which detector fired: {fields:?}"
    );
    assert!(
        !fields.values().any(|v| v.contains(REPLY)),
        "the alert must never carry the reply text: {fields:?}"
    );
}

/// A clean turn fires nothing. An alert that fires on every turn is an alert
/// nobody reads.
#[test]
fn a_clean_turn_fires_no_persona_break_alert() {
    let envelope = build_envelope(&telegram_profile(), turn_state());

    let (events, _guard) = log_capture::capture_notify();
    emit_identity_leak(&envelope, &leak_context());

    assert!(
        notify_events(&events).is_empty(),
        "a turn with no persona break must emit no alert"
    );
}

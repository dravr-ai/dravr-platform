// ABOUTME: Fires the post-turn learning job (facts, and the reply's advice when owed), stamped with the onboarding pillar when one applies
// ABOUTME: Kept as its own stage so the pipeline root stays under the file-size ceiling

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_providers::ai_scope;
use std::sync::Arc;

use pierre_core::constants::oauth_providers::{kept_out_of_ai_memory, names_kept_out_source};
use pierre_core::models::TenantId;
use pierre_database::database::ConversationRecord;
use pierre_services::advice_capture::HeuristicGatedLlmExtraction;
use pierre_services::memory_dedup::DedupConfig;
use pierre_services::memory_extraction::{
    spawn_extract_for_turn, AdviceSink, ExtractionJobPayload, ExtractionJobRunner,
    SpawnedExtractionRequest,
};
use tracing::debug;

use crate::recorders::usage_sink;
use crate::stages::group_subject::TurnStanding;
use crate::stages::onboarding::{extraction_params_or_default, GuidedTarget};
use crate::{ChatPipelineContext, TurnInput};

/// The two tenants one turn's extraction runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExtractionTenants {
    /// Where the extracted facts are stamped.
    facts: TenantId,
    /// Where the extraction's `llm_usage` row is billed.
    usage: TenantId,
}

impl ExtractionTenants {
    /// The tenants for a turn under `conversation` whose tools run under
    /// `tool`.
    ///
    /// Facts are stamped under the TOOL tenant — the athlete's own workspace,
    /// which a room turn resolves while its conversation row stays under the
    /// channel tenant. Every turn kind stamps there, a guided walk answer and
    /// an ordinary room message alike, so the athlete's facts have one owner:
    /// the dossier the walk composes, stage 7e's OKF bundle and the athlete's
    /// own DM all read that tenant, and a medical fact said in a room never
    /// lands in a tenant the athlete does not belong to.
    ///
    /// The usage row is billed under the conversation tenant, like every other
    /// row the turn writes (`recorders::turn_call_recorder`), so the turn's
    /// cost is the sum of its rows under one tenant.
    const fn new(conversation: TenantId, tool: TenantId) -> Self {
        Self {
            facts: tool,
            usage: conversation,
        }
    }

    /// [`Self::new`] for `input`'s two tenants.
    const fn for_turn(input: &TurnInput) -> Self {
        Self::new(input.conversation_tenant_id, input.tool_tenant_id)
    }
}

/// Stand-in for the agent reply on a turn that served data kept out of the
/// agent's memory ([`KEPT_OUT_OF_AI_MEMORY`]).
///
/// The reply drew on that data, so it never reaches the extractor; the
/// athlete's message is theirs and is extracted with this marker in the
/// reply's place, the split `WITHHELD_REPLY_TRANSCRIPT_MARKER` makes for a
/// withheld reply.
///
/// [`KEPT_OUT_OF_AI_MEMORY`]: pierre_core::constants::oauth_providers::KEPT_OUT_OF_AI_MEMORY
const KEPT_OUT_REPLY_TRANSCRIPT_MARKER: &str =
    "(kept out — the agent's reply for this turn drew on data kept out of its \
     memory; extract only from the user turn above)";

/// What one turn's extraction reads of the reply, and what its facts name.
#[derive(Debug, PartialEq, Eq)]
struct LearnedFrom<'reply> {
    /// The reply the extractor reads beside the athlete's message.
    reply: &'reply str,
    /// The AI-consent keys every fact the pass writes names.
    ai_consent_sources: Vec<String>,
}

/// What a turn that served `served` may learn from.
///
/// A turn that served data kept out of the agent's memory — Garmin's, whose
/// agreement bars building an AI knowledge base from it (v9 §15.11(c),
/// carnet#1158) — learns from the athlete's own message alone. Their words are
/// not derived from that data (Phil, 2026-12-01, carnet#1921), so the facts
/// drawn from them do not name its key; the reply is, so the extractor reads
/// [`KEPT_OUT_REPLY_TRANSCRIPT_MARKER`] in its place (no advice is captured
/// from it either: `follow_through::advice_is_owed`). Dropping the whole turn
/// instead would drop every guided-walk answer it carries, and the walk would
/// never advance.
fn learned_from(reply: &str, served: Vec<String>) -> LearnedFrom<'_> {
    if !names_kept_out_source(&served) {
        return LearnedFrom {
            reply,
            ai_consent_sources: served,
        };
    }
    debug!(sources = ?served, "the turn served data kept out of AI memory: only the athlete's message is extracted");
    LearnedFrom {
        reply: KEPT_OUT_REPLY_TRANSCRIPT_MARKER,
        ai_consent_sources: served
            .into_iter()
            .filter(|key| !kept_out_of_ai_memory(key))
            .collect(),
    }
}

/// The finished turn one extraction reads.
pub(crate) struct ExtractedTurn<'a> {
    /// Shared pipeline context.
    pub ctx: &'a ChatPipelineContext,
    /// The turn: whose message, under which tenants.
    pub input: &'a TurnInput,
    /// Its conversation, which names the agent the facts are attached to.
    pub conv: &'a ConversationRecord,
    /// Who the turn is about, and so whether it is filed on its sender.
    pub standing: TurnStanding,
    /// The reply, or the marker standing in for it.
    pub assistant_reply: &'a str,
    /// The stored reply the facts cite.
    pub assistant_message_id: &'a str,
    /// The guided topic the athlete's inbound message replies to (see
    /// [`stages::onboarding::answered_target`]), which is what extraction
    /// reads — never the topic this turn goes on to ask.
    pub answered: Option<GuidedTarget>,
    /// Whether `save_training_plan` ran on the turn.
    pub plan_was_saved: bool,
    /// The reply is advice the agent gave the athlete, which the same job
    /// captures as pending playbook advice after the facts
    /// (`follow_through::advice_is_owed`). Never on a platform reply.
    pub capture_advice: bool,
}

/// Fire the Tier 2 background fact extraction for a completed turn, stamping the
/// onboarding pillar/source/force-kind when the conversation is mid pillar walk.
///
/// Every extraction a turn owes is spawned here — after the reply, on a
/// scope-rail answer and on a guided walk's closing answer — so the turns
/// that file nothing are refused here, once ([`TurnStanding::files_on_sender`]).
/// From a group's coach seat or in a coach's thread about one athlete, what
/// the coach says is about the room or the athlete: filed as theirs it would
/// reach the coach's own dossier, and it is not the athlete's own statement
/// either, so it is filed on nobody's account. The one exception is a guided
/// walk the coach runs on themselves in their room, whose answers are theirs.
/// A turn that read another member's data, wherever it ran, is about that
/// member and is filed on nobody's account either
/// ([`TurnStanding::files_on_sender_after_reads`]).
///
/// A turn served outside Dravr's own surfaces (an API key, a third-party
/// OAuth app, A2A) spawns nothing: no fact and no pending advice, since the
/// agent's memory is first-party only (carnet#1966). It is refused here,
/// before the job row exists, from [`TurnInput::served_outside`]: the job
/// runs detached, outside the turn's transport scope, and could not tell.
pub(crate) async fn spawn_turn_extraction(turn: ExtractedTurn<'_>) {
    if turn.input.served_outside {
        debug!("the turn is served outside Dravr's own surfaces: nothing is extracted");
        return;
    }
    if !turn.input.may_learn() {
        debug!("the turn's grant does not write fitness data: no fact is extracted");
        return;
    }
    let ExtractedTurn {
        ctx,
        input,
        conv,
        standing,
        assistant_reply,
        assistant_message_id,
        answered,
        plan_was_saved,
        capture_advice,
    } = turn;
    if !standing.files_on_sender_after_reads(&input.user_id) {
        debug!(seat = ?standing.seat, "the turn is not about its sender: nothing it says is extracted");
        return;
    }
    let LearnedFrom {
        reply: assistant_reply,
        ai_consent_sources,
    } = learned_from(assistant_reply, ai_scope::derived_consent_sources());
    let (pillar, source, force_kind) = extraction_params_or_default(answered);
    let tenants = ExtractionTenants::for_turn(input);
    // The de-dup tunables are read per turn, so a harness config save reaches
    // the next extraction without a deploy.
    let memory_config = ctx.harness_config_registry.current_memory();
    let runner = ExtractionJobRunner {
        memory_repo: Arc::clone(&ctx.repos.memory),
        jobs: Arc::clone(&ctx.repos.memory_extraction_jobs),
        usage: usage_sink(ctx),
        dedup: DedupConfig {
            candidate_limit: memory_config.dedup_candidate_limit as usize,
        },
        system_prompt: ctx.memory_extraction_prompt.clone(),
        // The v1 strategy; swapping it (see `DRAVR-BACKLOG.md`) is a
        // one-line change here and in the resume sweep's wiring once a config
        // selector exists.
        advice: AdviceSink {
            playbooks: Arc::clone(&ctx.repos.playbooks),
            strategy: Arc::new(HeuristicGatedLlmExtraction::new(Arc::clone(
                &ctx.prompt_registry,
            ))),
        },
    };
    spawn_extract_for_turn(
        runner,
        ctx.chat_provider.as_ref().map(Arc::clone),
        SpawnedExtractionRequest {
            tenant_id: tenants.facts,
            usage_tenant_id: tenants.usage,
            payload: ExtractionJobPayload {
                user_id: input.user_id.clone(),
                agent_id: input.turn_agent_id(conv).map(ToOwned::to_owned),
                user_message: input.content.clone(),
                assistant_reply: assistant_reply.to_owned(),
                source_msg_id: Some(assistant_message_id.to_owned()),
                pillar,
                source,
                force_kind,
                plan_was_saved,
                transport_policy: ai_scope::derived_policy(),
                // The athlete's consents as this turn declared them: the
                // extractor reads its dedup candidates under them.
                consent_withheld: Some(ai_scope::ai_consent_withheld().iter().cloned().collect()),
                conversation_id: Some(input.conversation_id.clone()),
                turn_id: Some(input.turn_id),
                ai_consent_sources,
                capture_advice,
            },
            recorded_at: Timestamp::now(),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::constants::oauth_providers::{GARMIN, WHOOP};

    const REPLY: &str = "Ta sortie de 187 km domine ta semaine.";

    #[test]
    fn a_turn_serving_no_kept_out_data_learns_from_the_whole_turn() {
        let served = vec![WHOOP.to_owned()];

        assert_eq!(
            learned_from(REPLY, served.clone()),
            LearnedFrom {
                reply: REPLY,
                ai_consent_sources: served,
            },
            "bug: a turn serving no kept-out data is extracted whole, naming every consent it served"
        );
    }

    #[test]
    fn a_garmin_turn_learns_from_the_athletes_message_alone() {
        // carnet#1921: dropping the whole turn would drop every guided-walk
        // answer of a Garmin athlete, so their walks would never advance.
        let learned = learned_from(REPLY, vec![GARMIN.to_owned(), WHOOP.to_owned()]);

        assert_eq!(
            learned,
            LearnedFrom {
                reply: KEPT_OUT_REPLY_TRANSCRIPT_MARKER,
                // The athlete's words are not Garmin's; another consent the
                // turn served still binds what it files.
                ai_consent_sources: vec![WHOOP.to_owned()],
            },
            "bug: a Garmin turn hands the extractor the marker, never the reply, and its facts name no Garmin consent"
        );
    }

    #[test]
    fn the_kept_out_marker_scopes_extraction_to_the_user_turn() {
        assert!(
            KEPT_OUT_REPLY_TRANSCRIPT_MARKER.contains("only from the user turn"),
            "the marker must scope extraction to the user turn"
        );
    }

    #[test]
    fn a_room_turn_stamps_facts_at_home_and_bills_the_conversation() {
        let channel = TenantId::generate();
        let athlete = TenantId::generate();

        // One rule for every turn kind: an ordinary room message ("I have a
        // knee injury") lands where the athlete's walk answers and DM turns
        // read, never under the channel owner's tenant.
        assert_eq!(
            ExtractionTenants::new(channel, athlete),
            ExtractionTenants {
                facts: athlete,
                usage: channel,
            }
        );
    }

    #[test]
    fn a_personal_turn_stamps_and_bills_under_its_one_tenant() {
        let home = TenantId::generate();

        assert_eq!(
            ExtractionTenants::new(home, home),
            ExtractionTenants {
                facts: home,
                usage: home,
            }
        );
    }
}

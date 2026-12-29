// ABOUTME: A turn whose text is a tapped suggestion's postback: resolved to its words, or answered in one line
// ABOUTME: Starters, next steps, Getting started rows, add-to-team links and routine card buttons all arrive here first

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The suggestion-tap step of the turn ladder (carnet#828, carnet#830,
//! carnet#1099): a postback becomes the words it stands for, or a one-line
//! platform answer when it no longer resolves, is an add-to-team link, is a
//! button of a routine card (carnet#1793), or keeps the lead when a switch was
//! offered (carnet#2207).

use pierre_contremaitre::messaging_strings::KEY_USE_CASES_UNAVAILABLE;
use pierre_core::errors::AppResult;
use pierre_core::models::{AgentHandle, CarriedRead, ConversationRecord, ACTIONS_BLOCK_TYPE};
use pierre_database::repositories::{UNATTRIBUTED_READ_KEY, UNKNOWN_MARK_KEY};
use pierre_services::first_run;
use serde_json::Value;
use tracing::warn;

use super::{CommandTurn, TurnRequest};
use crate::lead_offer::{self, LeadOfferChoice};
use crate::next_steps::StepsAfter;
use crate::routine_card::{self, CardTap};
use crate::stages::history_scope;
use crate::suggestions::{
    self, Postback, Resolution, SuggestionEvent, SuggestionSource, TapContext,
};
use crate::surface_profile::SurfaceProfile;
use crate::team_offer::{self, OfferFor};
use crate::ChatPipelineContext;

/// What resolving a turn's text as a tapped suggestion concluded.
pub(super) enum TapOutcome {
    /// The turn goes on, with its text resolved or as it was sent.
    Proceed {
        /// The transition the turn completes, whose next steps its reply
        /// offers; `None` for every turn but the athlete's first tapped
        /// workout analysis.
        steps_after: Option<StepsAfter>,
    },
    /// A postback the platform answers in one line itself — one that no
    /// longer resolves, a link of an add-to-team offer, or a button of a
    /// routine card. No model runs and no transcript row is written: the
    /// athlete's line would be the postback, which means nothing to them.
    Answered(Box<CommandTurn>),
}

/// Rewrite `request` in place when its text is a suggestion's postback: the
/// words it stands for become the content, and the turn is reported as a
/// tapped starter or next step (carnet#828, carnet#830). `answering` is the
/// agent that answers the thread, which an add-to-team offer never offers.
///
/// # Errors
///
/// Returns the repository error when the thread's agent cannot be read.
pub(super) async fn resolve_suggestion_tap(
    ctx: &ChatPipelineContext,
    request: &mut TurnRequest<'_>,
    conversation: Option<&ConversationRecord>,
    answering: Option<&str>,
    profile: &SurfaceProfile,
) -> AppResult<TapOutcome> {
    let tap = TapContext {
        conversation,
        user_id: request.user_id,
        conversation_tenant_id: request.conversation_tenant_id,
        locale: &profile.locale,
    };
    let resolution = suggestions::resolve(
        &ctx.repos,
        &ctx.messaging_strings_registry,
        &tap,
        &request.content,
    )
    .await?;
    if let Resolution::Resolved { postback, .. } = &resolution {
        // The model wrote a quick reply's words from the reply that offered
        // it: when that reply drew on another member's data, stored as the
        // sender's own no rule would withhold them, so the tap is answered as
        // one that no longer resolves (carnet#1511 call 21: dropped, not
        // stamped).
        if postback.source() == SuggestionSource::Model
            && Box::pin(offered_after_another_members_read(
                ctx,
                request,
                conversation,
                postback,
            ))
            .await?
        {
            return Ok(TapOutcome::Answered(Box::new(unavailable_suggestion(
                ctx,
                &profile.locale,
            ))));
        }
    }
    match resolution {
        Resolution::NotAPostback => Ok(TapOutcome::Proceed { steps_after: None }),
        Resolution::Resolved { content, postback } => {
            let steps_after =
                take_words(ctx, request, conversation, profile, (content, postback)).await;
            Ok(TapOutcome::Proceed { steps_after })
        }
        Resolution::Unresolvable { postback } => {
            warn!(
                use_case = %postback.use_case(),
                conversation_id = %request.conversation_id,
                "a tapped suggestion no longer resolves; the athlete is told, no model runs"
            );
            Ok(TapOutcome::Answered(Box::new(unavailable_suggestion(
                ctx,
                &profile.locale,
            ))))
        }
        Resolution::TeamOffer {
            choice,
            pillar,
            postback,
        } => {
            record_tap(ctx, request, profile, &postback).await;
            let text = team_offer::answer(
                &ctx.repos,
                &ctx.messaging_strings_registry,
                &OfferFor {
                    user_id: request.user_id,
                    tenant_id: request.tool_tenant_id,
                    thread_agent: answering,
                    locale: &profile.locale,
                },
                choice,
                pillar,
            )
            .await;
            Ok(TapOutcome::Answered(Box::new(platform_line(text))))
        }
        Resolution::LeadOffer {
            choice,
            agent,
            postback,
        } => {
            record_tap(ctx, request, profile, &postback).await;
            answer_lead_offer(ctx, request, profile, choice, (&agent, &postback)).await
        }
        Resolution::RoutineCard {
            choice,
            draft_id,
            postback,
        } => {
            record_tap(ctx, request, profile, &postback).await;
            // Answered here, before any model reads the turn: only a press
            // its owner sent reaches a draft, never text a model wrote.
            let text = routine_card::answer(
                ctx,
                &CardTap {
                    user_id: request.user_id,
                    tenant_id: request.tool_tenant_id,
                    conversation_id: &request.conversation_id,
                    sent_by_user: request.origin.persists_user_row(),
                    locale: &profile.locale,
                    surface: profile.surface.as_str(),
                },
                choice,
                &draft_id,
            )
            .await?;
            Ok(TapOutcome::Answered(Box::new(platform_line(text))))
        }
    }
}

/// Put the words a tapped suggestion stands for in the turn's place, and
/// report the tap. Returns the transition the turn completes, if any.
async fn take_words(
    ctx: &ChatPipelineContext,
    request: &mut TurnRequest<'_>,
    conversation: Option<&ConversationRecord>,
    profile: &SurfaceProfile,
    (content, postback): (String, Postback),
) -> Option<StepsAfter> {
    // Read before this tap is recorded, which would make every tap look like
    // a repeat.
    let steps_after = match postback.catalogue_id() {
        Some(id) => match StepsAfter::on_first_tap(id) {
            Some(after) if !ever_tapped(ctx, request, id).await => Some(after),
            _ => None,
        },
        None => None,
    };
    record_tap(ctx, request, profile, &postback).await;
    if conversation.is_some_and(|thread| thread.personal) {
        first_run::after_personal_tap(
            &ctx.repos,
            request.user_id,
            request.tool_tenant_id,
            profile.surface.as_str(),
        )
        .await;
    }
    request.content = content;
    request.input_source = postback.input_source();
    steps_after
}

/// Answer a button of the lead offer: a switch goes on as the `/agent add`
/// it stands for, and keeping the lead is one platform line (carnet#2207).
async fn answer_lead_offer(
    ctx: &ChatPipelineContext,
    request: &mut TurnRequest<'_>,
    profile: &SurfaceProfile,
    choice: LeadOfferChoice,
    (agent, postback): (&AgentHandle, &Postback),
) -> AppResult<TapOutcome> {
    let offered_to = (request.user_id, request.tool_tenant_id);
    let answer = match choice {
        LeadOfferChoice::Switch => {
            // `/agent add` is the one switch: the ladder runs it next, as if
            // the athlete had typed it.
            if let Some(command) = lead_offer::accept(&ctx.repos, offered_to, agent).await? {
                request.content = command;
                request.input_source = postback.input_source();
                return Ok(TapOutcome::Proceed { steps_after: None });
            }
            unavailable_suggestion(ctx, &profile.locale)
        }
        LeadOfferChoice::Keep => platform_line(
            lead_offer::kept(
                &ctx.repos,
                &ctx.messaging_strings_registry,
                offered_to,
                &profile.locale,
            )
            .await?,
        ),
    };
    Ok(TapOutcome::Answered(Box::new(answer)))
}

/// Report the athlete's tap on `postback`, and count a catalogue entry's.
async fn record_tap(
    ctx: &ChatPipelineContext,
    request: &TurnRequest<'_>,
    profile: &SurfaceProfile,
    postback: &Postback,
) {
    let user_id = request.user_id.to_string();
    suggestions::record_tap(
        &ctx.repos,
        &SuggestionEvent {
            user_id: &user_id,
            tenant_id: request.conversation_tenant_id,
            surface: postback.surface(),
            channel: profile.surface.as_str(),
        },
        postback,
        request.tool_tenant_id,
        request.user_id,
    )
    .await;
}

/// Whether the model quick reply `postback` was offered by a reply that drew
/// on the data of anyone but the turn's sender: the model wrote its words
/// from that reply (carnet#1511 call 21).
///
/// The offering row is the newest assistant row of the replay window that
/// stored `postback` among its controls, and its own reads decide
/// (carnet#2041): every row carries the reads its turn drew on, replayed
/// ones included, as the offer decides by the turn's carried reads
/// ([`crate::next_steps::for_reply`]). Another participant's own words
/// count as theirs. An unknown mark ([`UNATTRIBUTED_READ_KEY`],
/// [`UNKNOWN_MARK_KEY`]) names no member, and the offer counts none for it:
/// it is no read here either, so the offer and the tap agree.
///
/// When no row of the window offered it, every read of the thread decides,
/// a notice's aside (no turn replays it, carnet#1937): a thread whose rows
/// read no one but the sender keeps its tap. No conversation yet holds no
/// row.
async fn offered_after_another_members_read(
    ctx: &ChatPipelineContext,
    request: &TurnRequest<'_>,
    conversation: Option<&ConversationRecord>,
    postback: &Postback,
) -> AppResult<bool> {
    let Some(conversation) = conversation else {
        return Ok(false);
    };
    let (reader, tenant) = (request.user_id.to_string(), request.conversation_tenant_id);
    let window = history_scope::next_turn_window(
        ctx,
        conversation,
        request.user_id,
        tenant,
        request.is_direct_message,
    )
    .await?;
    let offered = postback.encode();
    let offering = ctx
        .repos
        .chat
        .list_offering_rows(&conversation.id, &reader, tenant, window.floor_id())
        .await?
        .into_iter()
        .find(|row| offers(row.content_blocks.as_deref(), &offered));
    let keys: Vec<String> = match offering {
        Some(row) => {
            let mut keys = ctx
                .repos
                .chat
                .list_message_reads(&conversation.id, &reader, tenant, &row.id)
                .await?;
            keys.extend(row.about_user_id.map(CarriedRead::legacy_about_key));
            keys
        }
        None => ctx
            .repos
            .chat
            .list_member_reads(&conversation.id, &reader, tenant, None)
            .await?
            .into_iter()
            .filter(|read| !read.notice)
            .map(|read| read.key)
            .collect(),
    };
    Ok(keys
        .iter()
        .filter(|key| key.as_str() != UNATTRIBUTED_READ_KEY && key.as_str() != UNKNOWN_MARK_KEY)
        .any(|key| {
            let member = CarriedRead::from_key(key)
                .map(|read| read.member)
                .or_else(|| CarriedRead::legacy_about_member(key));
            member != Some(request.user_id)
        }))
}

/// Whether the controls a row stored (`content_blocks`) offer the postback
/// `offered`: an actions entry holding a control that sends it.
fn offers(blocks: Option<&str>, offered: &str) -> bool {
    let Some(entries) = blocks.and_then(|blocks| serde_json::from_str::<Vec<Value>>(blocks).ok())
    else {
        return false;
    };
    entries.iter().any(|entry| {
        entry.get("type").and_then(Value::as_str) == Some(ACTIONS_BLOCK_TYPE)
            && entry
                .get("actions")
                .and_then(Value::as_array)
                .is_some_and(|actions| {
                    actions
                        .iter()
                        .any(|action| action.get("value").and_then(Value::as_str) == Some(offered))
                })
    })
}

/// Whether the athlete tapped the catalogue entry `id` before this tap. An
/// unreadable ledger answers yes, so a first-time step is never offered on a
/// guess.
async fn ever_tapped(ctx: &ChatPipelineContext, request: &TurnRequest<'_>, id: &str) -> bool {
    match ctx
        .repos
        .use_case_exposures
        .use_case_exposures(request.tool_tenant_id, request.user_id)
        .await
    {
        Ok(exposures) => exposures
            .iter()
            .any(|exposure| exposure.use_case_id == id && exposure.tapped_at.is_some()),
        Err(e) => {
            warn!(error = %e, use_case = %id, "use-case taps unreadable; the tap is not taken for a first one");
            true
        }
    }
}

/// The reply to a suggestion that no longer resolves: a notice in the
/// athlete's language, no model call. Not written to the transcript — the
/// athlete's line would be the postback, which means nothing to them.
fn unavailable_suggestion(ctx: &ChatPipelineContext, locale: &str) -> CommandTurn {
    platform_line(
        ctx.messaging_strings_registry
            .get(KEY_USE_CASES_UNAVAILABLE, locale),
    )
}

/// A one-line platform answer to a tap, with nothing to press.
fn platform_line(text: String) -> CommandTurn {
    CommandTurn {
        command_name: None,
        text,
        is_rich_text: false,
        card_title: None,
        actions: Vec::new(),
        rotated_to: None,
        opened_topic: None,
        persisted: None,
        welcome: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // carnet#2041: the offering row is found by the postback a control of its
    // stored actions sends, whatever else the row stored.
    #[test]
    fn a_row_offers_the_postback_one_of_its_stored_controls_sends() {
        let blocks = r#"[{"type":"workout_plan","plan":{}},
            {"type":"actions","actions":[
                {"label":"Easy spin","action_type":"postback","value":"qr:0:Easy spin"},
                {"label":"Rest","action_type":"postback","value":"qr:1:Rest"}]}]"#;
        assert!(
            offers(Some(blocks), "qr:1:Rest"),
            "the second control's postback is offered"
        );
        assert!(
            !offers(Some(blocks), "qr:0:Rest"),
            "bug: a postback no control sends (another slot) was taken as offered"
        );
        assert!(
            !offers(None, "qr:0:Easy spin"),
            "a row with no controls offers nothing"
        );
        assert!(
            !offers(Some("not json"), "qr:0:Easy spin"),
            "a row whose controls cannot be read offers nothing"
        );
    }
}

// ABOUTME: Agent welcome — the opening row an agent posts, as itself, when it is bound into a thread
// ABOUTME: Deterministic (no LLM): localized title, one-line role, starter questions; stamps the introduction ledger
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The agent welcome (carnet#735).
//!
//! An athlete who picked an agent used to land in an empty thread: a header,
//! a composer, nothing else. The agent's introduction (carnet#501) only
//! opened its *first reply*, so it needed the athlete to speak first, with no
//! hint of what to ask.
//!
//! Now the agent opens the thread. When an agent is bound into a thread — a
//! conversation created with an `agent_id`, `/agent add`, the messaging
//! proposal's numeric pick, the fresh thread `/reset` forges for the same
//! agent (carnet#750) — it posts one row as itself: its title in the
//! athlete's language, its one-line role, and up to three starters. No model
//! runs: the row is instant and free.
//!
//! The starters are catalogue use cases ranked from the athlete's state
//! (carnet#828) — "Connect my watch" for an athlete with nothing connected,
//! "My last workout" for one with rides — then the agent's own Example Inputs
//! in the slots left, offered only to an athlete who meets the agent's
//! prerequisites. A room keeps the examples alone (D9): ranking reads one
//! athlete's state, and the whole room would read it back.
//!
//! The row counts as the agent's introduction. It is written in the same
//! transaction as the `agent_introductions` ledger row, so the agent's first
//! reply carries no introduction directive, and a second bind of the same
//! agent into the same thread finds the ledger row and posts nothing.
//!
//! The row is recognised by its [`AGENT_WELCOME_FINISH_REASON`] stamp. It
//! replays into later prompts like any assistant row — the model sees its own
//! greeting — but the starters live only in the row's actions block, and the
//! first-turn prefetch, group adoption and agent generation count around it.
//!
//! The lead's first welcome in the athlete's personal thread — the first-run
//! Meet your team turn Home opens on — says more (carnet#1099, carnet#1528):
//! what it read of the athlete's synced history, their goal and why from
//! About you, the rest of the team (the `first_welcome` module), and how to
//! change agent, with a button that sends `/agent` (carnet#2200). It asks
//! nothing: Getting started is where the goal is asked.

mod first_welcome;

use std::future::Future;
use std::pin::Pin;

use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    format_template, MessagingStringsRegistry, KEY_AGENT_WELCOME_CAN_SEE,
    KEY_AGENT_WELCOME_CHANGE_LABEL, KEY_AGENT_WELCOME_CHANGE_LINE, KEY_AGENT_WELCOME_GREETING,
    KEY_AGENT_WELCOME_GREETING_NO_ROLE, KEY_AGENT_WELCOME_LIST_AND,
    KEY_AGENT_WELCOME_STARTERS_TITLE, KEY_AGENT_WELCOME_TEAM_MANY, KEY_AGENT_WELCOME_TEAM_ONE,
    KEY_AGENT_WELCOME_TEAM_SOLO,
};
use pierre_contremaitre::use_case_catalogue::UseCase;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::groups::TranscriptSpeaker;
use pierre_core::models::onboarding::{GuidedFlow, OnboardingState};
use pierre_core::models::{
    AddMessageParams, Agent, ConversationRecord, ListAgentsFilter, MessageRecord, TenantId,
    AGENT_WELCOME_FINISH_REASON,
};
use pierre_core::transport::TransportPolicy;
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::RepositoryRegistry;
use pierre_services::agents::meets_prerequisites;
use pierre_services::answering_agent::answering_agent;
use pierre_services::first_run::{FirstRun, MEET_TEAM};
use pierre_services::units::resolve_user_units;
use pierre_services::use_case_rank::{rank_for_athlete, rotation_for, worded, MAX_STARTERS};
use tracing::{info, warn};
use uuid::Uuid;

use self::first_welcome::{
    first_sync_spoke, first_welcome_lines, read_about_you, read_histories_needed, read_history,
    FirstWelcomeLines, FirstWelcomeTemplates, WelcomeFacts, Wording,
};
use crate::envelope::{ActionKind, TurnAction};
use crate::room_copy::fan_out_to_group_transcript;
use crate::stages::command_persistence::actions_content_blocks;
use crate::stages::introduction::{
    collapse_whitespace, current_topic, display_title, introduction_thread,
};
use crate::suggestions::{emit_shown, Postback, SuggestionEvent, SURFACE_AGENT_WELCOME};
use crate::surface_profile::SurfaceId;

/// Where an agent's welcome lands and who it speaks to.
#[derive(Debug)]
pub struct WelcomeTarget<'a> {
    /// The conversation row the welcome is written into, as it stands with
    /// the agent bound.
    pub conversation: &'a ConversationRecord,
    /// The member of that row the welcome is addressed to.
    pub user_id: &'a str,
    /// Tenant that owns the conversation row; the ledger row is keyed under it.
    pub conversation_tenant_id: TenantId,
    /// The agent that speaks.
    pub agent_id: &'a str,
    /// The athlete's own tenant, where their state and team are read.
    pub agent_tenant_id: TenantId,
    /// Locale the greeting, title, role and starters are written in.
    pub locale: &'a str,
    /// The chat surface the bind happened on, reported with each starter.
    pub surface: SurfaceId,
    /// Whether that surface draws the starters as buttons a tap sends — the
    /// app always, a messaging channel when its transport renders cards.
    /// Only a starter the athlete could tap is counted as shown.
    pub renders_buttons: bool,
}

/// A welcome that was written.
#[derive(Debug, Clone)]
pub struct PostedWelcome {
    /// The persisted assistant row, stamped [`AGENT_WELCOME_FINISH_REASON`],
    /// its starters in the actions block.
    pub message: MessageRecord,
    /// The same welcome as one text, starters listed, for a messaging
    /// channel that draws no buttons — inline markdown its egress converts
    /// like a command reply.
    pub channel_text: String,
    /// The same welcome as a card, for a messaging channel that draws
    /// buttons; `None` when it offers no button.
    pub card: Option<WelcomeCard>,
}

/// An agent welcome as a card: what a channel that draws buttons sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WelcomeCard {
    /// The agent's title — never empty, which Slack and Messenger refuse.
    pub title: String,
    /// The greeting, then the lead-in above the starters when there are any,
    /// as inline markdown.
    pub body: String,
    /// One postback per starter, slot by slot, then Change agent.
    pub actions: Vec<TurnAction>,
}

/// The templates a welcome is rendered from, in one locale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WelcomeTemplates {
    /// `{0}` = title, `{1}` = role.
    pub greeting: String,
    /// `{0}` = title.
    pub greeting_no_role: String,
    /// The lead-in above the starters.
    pub starters_title: String,
    /// What the coach can see and cannot do, said to one athlete.
    pub can_see: String,
    /// The lead's first welcome naming one teammate: `{0}` = its title.
    pub team_one: String,
    /// The same naming several: `{0}` = the names, joined by `list_and`.
    pub team_many: String,
    /// Joins the last two names: `{0}`, `{1}`.
    pub list_and: String,
    /// The lead's first welcome when it is the whole team.
    pub team_solo: String,
    /// How to talk to another agent; it names `/agent`.
    pub change_line: String,
    /// The button that opens the `/agent` card.
    pub change_label: String,
}

impl WelcomeTemplates {
    /// The templates for `locale`, with the registry's own fallback chain.
    #[must_use]
    pub fn resolve(strings: &MessagingStringsRegistry, locale: &str) -> Self {
        Self {
            greeting: strings.get(KEY_AGENT_WELCOME_GREETING, locale),
            greeting_no_role: strings.get(KEY_AGENT_WELCOME_GREETING_NO_ROLE, locale),
            starters_title: strings.get(KEY_AGENT_WELCOME_STARTERS_TITLE, locale),
            can_see: strings.get(KEY_AGENT_WELCOME_CAN_SEE, locale),
            team_one: strings.get(KEY_AGENT_WELCOME_TEAM_ONE, locale),
            team_many: strings.get(KEY_AGENT_WELCOME_TEAM_MANY, locale),
            list_and: strings.get(KEY_AGENT_WELCOME_LIST_AND, locale),
            team_solo: strings.get(KEY_AGENT_WELCOME_TEAM_SOLO, locale),
            change_line: strings.get(KEY_AGENT_WELCOME_CHANGE_LINE, locale),
            change_label: strings.get(KEY_AGENT_WELCOME_CHANGE_LABEL, locale),
        }
    }
}

/// The rest of the athlete's team, as the lead's first welcome in their
/// personal thread names it — the first-run Meet your team turn
/// (carnet#1099).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamIntro {
    /// The other members' titles, in team order.
    pub members: Vec<String>,
}

/// One starter a welcome offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Starter {
    /// What its button shows.
    pub label: String,
    /// How a channel that gets the welcome as text lists it: a command
    /// starter as `/command — label`, a prompt starter as its prompt, an
    /// example as its question.
    pub line: String,
    /// What a tap sends.
    pub(crate) postback: Postback,
}

/// A welcome's words, before it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WelcomeText {
    /// The agent's title, as the greeting names it.
    pub title: String,
    /// The row's content: the greeting, with the role when there is one, and
    /// what the coach can see when the welcome says it.
    pub content: String,
    /// The lead-in above [`Self::starters`]; `None` when there are none.
    pub starters_title: Option<String>,
    /// The starters, slot by slot, at most [`MAX_STARTERS`].
    pub starters: Vec<Starter>,
    /// The label of the button that opens the `/agent` card, on the lead's
    /// first welcome; `None` on every other one.
    pub change_label: Option<String>,
}

/// What the Change agent button sends: the caller's agents, one tap each.
const CHANGE_AGENT: &str = "/agent";

impl WelcomeText {
    /// Compose the welcome of the agent titled `title`, offering `starters`.
    ///
    /// `role` is the agent's one-line description; a blank one renders the
    /// greeting without it. `capability` is what the coach can see and cannot
    /// do (PAIR, HAX G1–G2), said under the greeting; a blank one is not said.
    #[must_use]
    pub fn compose(
        templates: &WelcomeTemplates,
        title: &str,
        role: Option<&str>,
        capability: Option<&str>,
        starters: Vec<Starter>,
    ) -> Self {
        let role = role.map(collapse_whitespace).filter(|r| !r.is_empty());
        let mut content = role.as_deref().map_or_else(
            || format_template(&templates.greeting_no_role, &[title]),
            |role| format_template(&templates.greeting, &[title, role]),
        );
        if let Some(capability) = capability.map(str::trim).filter(|c| !c.is_empty()) {
            content.push_str("\n\n");
            content.push_str(capability);
        }
        let starters_title = (!starters.is_empty()).then(|| templates.starters_title.clone());
        Self {
            title: title.to_owned(),
            content,
            starters_title,
            starters,
            change_label: None,
        }
    }

    /// Introduce the rest of the team under the greeting: who else is on it,
    /// then how to talk to another agent, with the button that does it. A
    /// sentence or a label the strings hold no words for is left out.
    pub fn introduce_team(&mut self, templates: &WelcomeTemplates, team: &TeamIntro) {
        self.push_paragraphs([
            team_line(templates, &team.members),
            templates.change_line.clone(),
        ]);
        let label = templates.change_label.trim();
        self.change_label = (!label.is_empty()).then(|| label.to_owned());
    }

    /// Add each of `lines` as a paragraph of its own; a blank one is left out.
    fn push_paragraphs(&mut self, lines: impl IntoIterator<Item = String>) {
        for line in lines {
            let line = line.trim();
            if !line.is_empty() {
                self.content.push_str("\n\n");
                self.content.push_str(line);
            }
        }
    }

    /// The starters' postbacks, slot by slot.
    #[must_use]
    pub(crate) fn postbacks(&self) -> Vec<Postback> {
        self.starters.iter().map(|s| s.postback.clone()).collect()
    }

    /// The controls the welcome offers: the starters, then Change agent when
    /// it has one. A starter shows its label and sends its postback, which the
    /// turn resolves into the command or the words it stands for (carnet#828)
    /// — so a tap reaches the transcript as those, and is counted as a tap
    /// rather than as typing. Change agent sends the command itself.
    ///
    /// One list, since a stored row is read back with one block of controls.
    #[must_use]
    pub fn actions(&self) -> Vec<TurnAction> {
        self.starters
            .iter()
            .map(|starter| TurnAction {
                label: starter.label.clone(),
                kind: ActionKind::Postback,
                value: starter.postback.encode(),
            })
            .chain(self.change_label.iter().map(|label| TurnAction {
                label: label.clone(),
                kind: ActionKind::Postback,
                value: CHANGE_AGENT.to_owned(),
            }))
            .collect()
    }

    /// The welcome as a card carrying [`Self::actions`], for a channel that
    /// draws buttons; `None` when there is no button to draw.
    #[must_use]
    pub fn card(&self) -> Option<WelcomeCard> {
        let actions = self.actions();
        if actions.is_empty() {
            return None;
        }
        let body = self.starters_title.as_deref().map_or_else(
            || self.content.clone(),
            |lead_in| format!("{}\n\n{lead_in}", self.content),
        );
        Some(WelcomeCard {
            title: self.title.clone(),
            body,
            actions,
        })
    }

    /// The welcome as one text with the starters listed, for a channel that
    /// gets it as a message rather than as buttons.
    #[must_use]
    pub fn channel_text(&self) -> String {
        let Some(title) = self.starters_title.as_deref() else {
            return self.content.clone();
        };
        let mut text = format!("{}\n\n{title}", self.content);
        for starter in &self.starters {
            text.push_str("\n- ");
            text.push_str(&starter.line);
        }
        text
    }
}

/// The sentence naming `members`: one, several joined with `list_and` for
/// the last pair, or none.
fn team_line(templates: &WelcomeTemplates, members: &[String]) -> String {
    match members {
        [] => templates.team_solo.clone(),
        [one] => format_template(&templates.team_one, &[one]),
        [head @ .., last] => {
            let names = format_template(&templates.list_and, &[&head.join(", "), last]);
            format_template(&templates.team_many, &[&names])
        }
    }
}

/// What the lead's first welcome says beyond the greeting.
struct FirstWelcome {
    /// Its own lines: the history and the goal under the greeting, the Garmin
    /// line last.
    lines: FirstWelcomeLines,
    /// The rest of the team.
    team: TeamIntro,
    /// What the figures were read from must be stamped with.
    policy: TransportPolicy,
}

/// Whether a welcome on `surface` reads the athlete's history back.
///
/// Only in Dravr's own apps: the figures are provider data, and a provider's
/// terms may keep its data there. A messaging DM that shares the personal
/// thread gets the same welcome without them.
const fn reads_history_on(surface: SurfaceId) -> bool {
    matches!(surface, SurfaceId::Web | SurfaceId::Mobile)
}

/// What the lead's welcome adds when this is the first-run Meet your team
/// turn — the athlete's own personal thread, and the flow still open: the
/// history it read when it has synced, the past a push-fed grant cannot bring
/// in, the goal and the why, and the team (carnet#1099, carnet#1528,
/// carnet#1623). `None` otherwise, and when the first run or the
/// team cannot be read (logged) — the welcome then goes out as it always has.
///
/// The history is not read when carnet#831's first post already spoke about
/// it in this thread: the figures are left to that post. History that cannot
/// be read is logged and left out.
async fn first_welcome(
    repos: &RepositoryRegistry,
    strings: &MessagingStringsRegistry,
    target: &WelcomeTarget<'_>,
    user: Uuid,
) -> Option<FirstWelcome> {
    let team = first_welcome_team(repos, target, user).await?;
    let templates = FirstWelcomeTemplates::resolve(strings, target.locale);
    let in_app = reads_history_on(target.surface);
    let spoke = in_app
        && first_sync_spoke(
            repos,
            target.agent_tenant_id,
            user,
            target.conversation,
            target.conversation_tenant_id,
        )
        .await;
    let (history, policy) = if in_app && !spoke {
        read_history(repos, target.agent_tenant_id, user, Timestamp::now())
            .await
            .unwrap_or_else(|e| {
                warn!(error = %e, "synced history unreadable; the welcome says no figures");
                (None, TransportPolicy::AnyTransport)
            })
    } else {
        (None, TransportPolicy::AnyTransport)
    };
    // What a push-fed grant serving alone cannot bring in (carnet#1623): said
    // in the app, where the card's Add history action the line points at is.
    let history_needed = if in_app {
        read_histories_needed(repos, target.agent_tenant_id, user).await
    } else {
        Vec::new()
    };
    let about = read_about_you(repos, target.agent_tenant_id, target.user_id).await;
    let wording = Wording {
        strings,
        locale: target.locale,
        units: resolve_user_units(repos.unit_preferences.as_ref(), user).await,
    };
    Some(FirstWelcome {
        lines: first_welcome_lines(
            &templates,
            WelcomeFacts {
                history: history.as_ref(),
                first_sync_spoke: spoke,
                history_needed: &history_needed,
                about: &about,
            },
            &wording,
        ),
        team,
        policy,
    })
}

/// The team the lead's welcome introduces, when this is the first-run Meet
/// your team turn: the athlete's own personal thread, and the flow still
/// open. `None` otherwise, and when the first run or the team cannot be read
/// (logged).
async fn first_welcome_team(
    repos: &RepositoryRegistry,
    target: &WelcomeTarget<'_>,
    user: Uuid,
) -> Option<TeamIntro> {
    let conversation = target.conversation;
    if !conversation.personal || conversation.group_id.is_some() {
        return None;
    }
    match FirstRun::read(repos, target.agent_tenant_id, user).await {
        Ok(first_run) if first_run.is_done(MEET_TEAM) => return None,
        Ok(_) => {}
        Err(e) => {
            warn!(error = %e, "first-run progress unreadable; the welcome does not introduce the team");
            return None;
        }
    }
    let mut team = repos
        .agents
        .list(
            user,
            target.agent_tenant_id,
            &ListAgentsFilter::with_defaults(),
        )
        .await
        .inspect_err(|e| warn!(error = %e, "team unreadable; the welcome does not introduce it"))
        .ok()?;
    team.retain(|item| item.is_assigned && item.agent.id.to_string() != target.agent_id);
    if let Err(e) = repos
        .agents
        .apply_translations(&mut team, target.locale)
        .await
    {
        warn!(error = %e, locale = target.locale, "team translations unreadable; naming the team in English");
    }
    let members = team
        .iter()
        .filter_map(|item| display_title(None, &item.agent.title))
        .collect();
    Some(TeamIntro { members })
}

/// The agent's Example Inputs as starters for the slots from `first_slot`,
/// at most `room` of them, in authored order. A postback's index counts in
/// [`starter_samples`], so it points at the same words when it is tapped.
#[must_use]
pub(crate) fn example_starters(samples: &[String], first_slot: usize, room: usize) -> Vec<Starter> {
    starter_samples(samples)
        .into_iter()
        .take(room)
        .enumerate()
        .map(|(index, question)| Starter {
            label: question.clone(),
            line: question,
            postback: Postback::Example {
                position: first_slot + index,
                index,
            },
        })
        .collect()
}

/// The catalogue starter `entry` in `locale`, offered in slot `position`, or
/// `None` when the strings hold no words for it.
fn use_case_starter(
    entry: &UseCase,
    strings: &MessagingStringsRegistry,
    locale: &str,
    position: usize,
) -> Option<Starter> {
    let worded = worded(entry, strings, locale)?;
    Some(Starter {
        label: worded.label,
        line: worded.line,
        postback: Postback::UseCase {
            position,
            id: entry.id.clone(),
        },
    })
}

/// Post `target.agent_id`'s welcome into `target.conversation`, once.
///
/// `Ok(None)`, with nothing written, when the agent has already been
/// introduced in this thread, when a guided flow owns the thread (its opener
/// is the thread's first word, and the agent's first reply introduces it as
/// before), when the agent is not the one that answers this athlete in the
/// thread ([`answering_agent`]), when it has no title to introduce itself by,
/// or when the string catalogue holds no greeting to say it with.
///
/// After the row lands the member's read marker moves past it — every bind
/// puts the athlete in front of the thread — and a group-bound row is fanned
/// out to the room transcript as the agent's.
///
/// # Errors
///
/// Returns the repository error when the agent or its translation cannot be
/// read, or the row cannot be written. Callers treat a welcome as
/// best-effort: the bind already happened and is not undone.
pub async fn post_agent_welcome(
    repos: &RepositoryRegistry,
    strings: &MessagingStringsRegistry,
    target: WelcomeTarget<'_>,
) -> AppResult<Option<PostedWelcome>> {
    let conversation = target.conversation;
    if guided_walk_owns(conversation) {
        return Ok(None);
    }
    let user = parse_uuid(target.user_id)?;
    let Some((text, transport_policy)) = welcome_text(repos, strings, &target, user).await? else {
        return Ok(None);
    };
    let topic = current_topic(
        repos.chat.as_ref(),
        conversation,
        target.conversation_tenant_id,
    )
    .await;
    let blocks = actions_content_blocks(text.starters_title.as_deref(), &text.actions())
        .map_err(|e| AppError::internal(format!("agent welcome actions not encodable: {e}")))?;
    let params = AddMessageParams {
        tenant_id: target.conversation_tenant_id,
        conversation_id: &conversation.id,
        user_id: target.user_id,
        role: "assistant",
        content: &text.content,
        token_count: None,
        finish_reason: Some(AGENT_WELCOME_FINISH_REASON),
        prompt_tokens: None,
        model: None,
        content_blocks: blocks.as_deref(),
        // Starters chosen from the athlete's state carry what it was read from.
        transport_policy,
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &[],
    };
    let Some(message) = repos
        .chat
        .add_agent_welcome(
            &params,
            introduction_thread(conversation, topic.as_deref()),
            target.agent_id,
        )
        .await?
    else {
        return Ok(None);
    };
    after_written(repos, &target, &message).await;
    info!(
        agent_id = target.agent_id,
        conversation_id = %conversation.id,
        starters = text.starters.len(),
        "agent welcome posted"
    );
    // `suggestion.shown` counts a starter the athlete could tap, and so does
    // the exposure the ranker retires starters by. A messaging channel that
    // draws no buttons receives the welcome as text (`channel_text`), where a
    // starter typed back is the athlete's own words, so it does not count.
    if target.renders_buttons {
        record_shown(repos, &target, user, &text).await;
    }
    Ok(Some(PostedWelcome {
        channel_text: text.channel_text(),
        card: text.card(),
        message,
    }))
}

/// Report each starter shown, and count the ranked ones toward retiring
/// them. Best-effort: an uncounted showing only lets a starter be offered
/// once more.
async fn record_shown(
    repos: &RepositoryRegistry,
    target: &WelcomeTarget<'_>,
    user: Uuid,
    text: &WelcomeText,
) {
    let shown = SuggestionEvent {
        user_id: target.user_id,
        tenant_id: target.conversation_tenant_id,
        surface: SURFACE_AGENT_WELCOME,
        channel: target.surface.as_str(),
    };
    let postbacks = text.postbacks();
    for postback in &postbacks {
        emit_shown(&shown, postback);
    }
    let ranked: Vec<&str> = postbacks
        .iter()
        .filter_map(Postback::catalogue_id)
        .collect();
    if ranked.is_empty() {
        return;
    }
    if let Err(e) = repos
        .use_case_exposures
        .record_use_cases_shown(target.agent_tenant_id, user, &ranked, Timestamp::now())
        .await
    {
        warn!(error = %e, conversation_id = %target.conversation.id, "starters shown could not be counted");
    }
}

/// A welcome's words and the policy its row is stamped with; `None` when
/// there is nothing to greet with.
type Welcome = AppResult<Option<(WelcomeText, TransportPolicy)>>;

/// The words of `target.agent_id`'s welcome in `target.locale`, and the
/// policy the row must be stamped with; `None` when the agent is not the one
/// that answers this athlete there, has no title, or the string catalogue
/// holds no greeting to say it with.
///
/// Boxed rather than `async fn` so its body is compiled once, not again in
/// every codegen unit that awaits it (binary size).
fn welcome_text<'a>(
    repos: &'a RepositoryRegistry,
    strings: &'a MessagingStringsRegistry,
    target: &'a WelcomeTarget<'_>,
    user: Uuid,
) -> Pin<Box<dyn Future<Output = Welcome> + Send + 'a>> {
    Box::pin(async move {
        let answering = answering_agent(
            repos,
            target.conversation,
            target.user_id,
            target.conversation_tenant_id,
        )
        .await?;
        let Some(canonical) = answering.filter(|agent| agent.id.to_string() == target.agent_id)
        else {
            info!(
                agent_id = target.agent_id,
                "the agent does not answer the athlete there; no welcome"
            );
            return Ok(None);
        };
        let localized = localized_agent(repos, &canonical, target.locale).await?;
        let Some(title) = display_title(Some(&localized.title), &canonical.title) else {
            warn!(
                agent_id = target.agent_id,
                "the agent has no title to welcome by"
            );
            return Ok(None);
        };
        let (starters, mut transport_policy) =
            choose_starters(repos, strings, target, &canonical, &localized, user).await;
        let templates = WelcomeTemplates::resolve(strings, target.locale);
        // Said to one athlete about their own data; a room's welcome speaks to
        // every member, whose data the room's agent reads under each one's
        // consent, so it does not say it.
        let capability = target
            .conversation
            .group_id
            .is_none()
            .then_some(templates.can_see.as_str());
        let mut text = WelcomeText::compose(
            &templates,
            &title,
            localized.description.as_deref(),
            capability,
            starters,
        );
        if let Some(first) = first_welcome(repos, strings, target, user).await {
            text.push_paragraphs(first.lines.opening);
            text.introduce_team(&templates, &first.team);
            text.push_paragraphs(first.lines.closing);
            transport_policy = transport_policy.strictest(first.policy);
        }
        if text.content.trim().is_empty() {
            // The catalogue lacks the greeting in every locale: an instance whose
            // strings predate the welcome keys. A blank row would read as the
            // agent saying nothing at all.
            warn!(
                locale = target.locale,
                "agent welcome greeting missing from the string catalogue; no welcome"
            );
            return Ok(None);
        }
        Ok(Some((text, transport_policy)))
    })
}

/// The starters `target`'s welcome offers, and the policy the row must be
/// stamped with.
///
/// Ranked catalogue starters first, then the agent's Example Inputs in the
/// slots left — only for an athlete who meets the agent's prerequisites, so
/// "analyse my last ride" never reaches one with nothing connected. A room
/// keeps the examples alone (D9). When the athlete's state cannot be read the
/// welcome still goes out, with the examples.
async fn choose_starters(
    repos: &RepositoryRegistry,
    strings: &MessagingStringsRegistry,
    target: &WelcomeTarget<'_>,
    agent: &Agent,
    localized: &Agent,
    user: Uuid,
) -> (Vec<Starter>, TransportPolicy) {
    let examples_only = || {
        (
            example_starters(&localized.sample_prompts, 0, MAX_STARTERS),
            TransportPolicy::AnyTransport,
        )
    };
    if target.conversation.group_id.is_some() {
        return examples_only();
    }
    let ranked = match rank_for_athlete(
        repos,
        target.agent_tenant_id,
        user,
        agent.category,
        rotation_for(&target.conversation.id),
    )
    .await
    {
        Ok(ranked) => ranked,
        Err(e) => {
            warn!(error = %e, conversation_id = %target.conversation.id, "athlete state unreadable; the welcome offers the agent's examples");
            return examples_only();
        }
    };
    let mut starters = Vec::with_capacity(MAX_STARTERS);
    for entry in ranked.entries {
        if let Some(starter) = use_case_starter(entry, strings, target.locale, starters.len()) {
            starters.push(starter);
        }
    }
    if meets_prerequisites(&agent.prerequisites, ranked.state.has_provider) {
        let first_slot = starters.len();
        starters.extend(example_starters(
            &localized.sample_prompts,
            first_slot,
            MAX_STARTERS.saturating_sub(first_slot),
        ));
    }
    (starters, ranked.policy)
}

/// `canonical` translated into `locale`.
///
/// One read for the welcome and for resolving a tapped starter, so the
/// examples a postback indexes are the ones the welcome offered.
pub(crate) async fn localized_agent(
    repos: &RepositoryRegistry,
    canonical: &Agent,
    locale: &str,
) -> AppResult<Agent> {
    let mut localized = [canonical.clone()];
    repos
        .agents
        .translate_agents(&mut localized, locale)
        .await?;
    let [localized] = localized;
    Ok(localized)
}

/// An agent's Example Inputs as starters: whitespace collapsed, blanks
/// dropped, in authored order. A starter postback's index counts in this list.
#[must_use]
pub(crate) fn starter_samples(samples: &[String]) -> Vec<String> {
    samples
        .iter()
        .map(|sample| collapse_whitespace(sample))
        .filter(|sample| !sample.is_empty())
        .collect()
}

/// Whether a guided walk (`/pillars`, a season or fortnight review) is
/// running in the thread: its opener is the thread's first word and its
/// questions the next ones, so the agent does not talk over it.
///
/// The messaging intake is not such a walk — the platform asks and parses it
/// at ingress, and the pipeline steps aside from it the same way — so an
/// agent the athlete binds while it is outstanding still welcomes them.
pub(crate) fn guided_walk_owns(conversation: &ConversationRecord) -> bool {
    OnboardingState::from_column(conversation.onboarding_state.as_deref())
        .is_some_and(|state| state.flow != GuidedFlow::Intake)
}

/// Move the member's read marker past the welcome and fan it out to the
/// room. Best-effort on both counts: the row is already durable.
async fn after_written(
    repos: &RepositoryRegistry,
    target: &WelcomeTarget<'_>,
    message: &MessageRecord,
) {
    let conversation = target.conversation;
    if let Err(e) = repos
        .chat
        .mark_conversation_read(
            &conversation.id,
            target.user_id,
            target.conversation_tenant_id,
            Some(&message.id),
        )
        .await
    {
        warn!(error = %e, conversation_id = %conversation.id, "read marker could not advance past the agent welcome");
    }
    if let Err(e) = fan_out_to_group_transcript(
        repos.groups.as_ref(),
        conversation,
        target.conversation_tenant_id,
        target.user_id,
        TranscriptSpeaker::Coach,
        (message, &[]),
    )
    .await
    {
        warn!(error = %e, conversation_id = %conversation.id, "agent welcome could not reach the group transcript");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_contremaitre::use_case_catalogue::UseCaseCatalogue;

    const CAN_SEE: &str = "I see what your connected services share.";

    fn templates() -> WelcomeTemplates {
        WelcomeTemplates {
            greeting: "Hi! Dravr's {0} here.\n\n{1}".to_owned(),
            greeting_no_role: "Hi! Dravr's {0} here.".to_owned(),
            starters_title: "To get started, you can ask me:".to_owned(),
            can_see: CAN_SEE.to_owned(),
            team_one: "{0} is on your team too.".to_owned(),
            team_many: "{0} are on your team too.".to_owned(),
            list_and: "{0} and {1}".to_owned(),
            team_solo: "For now it's just me on your team.".to_owned(),
            change_line: "Type /agent to change.".to_owned(),
            change_label: "Change agent".to_owned(),
        }
    }

    fn team(members: &[&str]) -> TeamIntro {
        TeamIntro {
            members: members.iter().map(|m| (*m).to_owned()).collect(),
        }
    }

    fn introduced(members: &[&str]) -> String {
        let mut text = WelcomeText::compose(&templates(), "Agent", None, None, Vec::new());
        text.introduce_team(&templates(), &team(members));
        text.content
    }

    #[test]
    fn the_first_welcome_names_the_team_then_how_to_change_agent() {
        assert_eq!(
            introduced(&["Fuelling Agent"]),
            "Hi! Dravr's Agent here.\n\nFuelling Agent is on your team too.\n\nType /agent to change."
        );
        assert_eq!(
            introduced(&["Fuelling", "Recovery"]),
            "Hi! Dravr's Agent here.\n\nFuelling and Recovery are on your team too.\n\nType /agent to change."
        );
        assert!(introduced(&["A", "B", "C"]).contains("A, B and C are on your team too."));
    }

    #[test]
    fn a_lead_alone_says_so_and_still_says_how_to_change_agent() {
        assert_eq!(
            introduced(&[]),
            "Hi! Dravr's Agent here.\n\nFor now it's just me on your team.\n\nType /agent to change."
        );
    }

    #[test]
    fn change_agent_is_the_first_welcomes_last_button_and_opens_the_agent_card() {
        let mut text = WelcomeText::compose(&templates(), "Agent", None, None, examples(&["One?"]));
        assert_eq!(text.actions().len(), 1, "no other welcome offers it");
        text.introduce_team(&templates(), &team(&[]));
        let actions = text.actions();
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1].label, "Change agent");
        assert_eq!(actions[1].value, "/agent");
        assert_eq!(text.postbacks().len(), 1, "it is not counted as a starter");

        let mut bare = WelcomeText::compose(&templates(), "Agent", None, None, Vec::new());
        bare.introduce_team(&templates(), &team(&[]));
        let card = bare.card().expect("a button is enough for a card");
        assert_eq!(card.body, bare.content, "no starter, so no lead-in to one");
    }

    #[test]
    fn a_sentence_or_label_without_words_is_left_out() {
        let mut blank = templates();
        blank.change_line = "  ".to_owned();
        blank.change_label = String::new();
        let mut text = WelcomeText::compose(&blank, "Agent", None, None, Vec::new());
        text.introduce_team(&blank, &team(&["Fuelling"]));
        assert_eq!(
            text.content,
            "Hi! Dravr's Agent here.\n\nFuelling is on your team too."
        );
        assert_eq!(text.actions(), []);
    }

    fn samples(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn examples(items: &[&str]) -> Vec<Starter> {
        example_starters(&samples(items), 0, MAX_STARTERS)
    }

    fn labels(starters: &[Starter]) -> Vec<&str> {
        starters.iter().map(|s| s.label.as_str()).collect()
    }

    const CATALOGUE: &str = "
- {id: about_me_more, run: command, command: /pillars, requires: [], stage: any, domains: [any], repeat: recurring}
- {id: last_workout, run: prompt, command: null, requires: [], stage: any, domains: [training], repeat: recurring}
- {id: not_in_the_strings, run: prompt, command: null, requires: [], stage: any, domains: [training], repeat: once}
";

    #[test]
    fn greeting_carries_title_and_collapsed_role() {
        let text = WelcomeText::compose(
            &templates(),
            "Fuelling Agent",
            Some("Fuelling  specialist\nfor endurance."),
            None,
            Vec::new(),
        );
        assert_eq!(
            text.content,
            "Hi! Dravr's Fuelling Agent here.\n\nFuelling specialist for endurance."
        );
    }

    #[test]
    fn blank_role_uses_the_no_role_greeting() {
        for role in [None, Some(""), Some("  \n ")] {
            let text = WelcomeText::compose(&templates(), "Agent", role, None, Vec::new());
            assert_eq!(text.content, "Hi! Dravr's Agent here.");
        }
    }

    #[test]
    fn examples_take_the_room_they_are_given_and_drop_blanks() {
        let authored = samples(&["", "One?", "  ", "Two?", "Three?", "Four?"]);
        assert_eq!(
            labels(&example_starters(&authored, 0, MAX_STARTERS)),
            ["One?", "Two?", "Three?"]
        );
        let after_two_ranked = example_starters(&authored, 2, 1);
        assert_eq!(labels(&after_two_ranked), ["One?"]);
        assert_eq!(after_two_ranked[0].postback.encode(), "ex:2:0");
        assert_eq!(example_starters(&authored, 3, 0), []);
    }

    #[test]
    fn a_starter_shows_its_label_and_sends_its_postback() {
        let text = WelcomeText::compose(
            &templates(),
            "Agent",
            Some("Role."),
            None,
            examples(&["", "One?", "Two?"]),
        );
        assert_eq!(
            text.starters_title.as_deref(),
            Some("To get started, you can ask me:")
        );
        let actions = text.actions();
        let labels: Vec<&str> = actions.iter().map(|a| a.label.as_str()).collect();
        let values: Vec<&str> = actions.iter().map(|a| a.value.as_str()).collect();
        assert_eq!(labels, ["One?", "Two?"]);
        assert_eq!(values, ["ex:0:0", "ex:1:1"]);
        assert!(actions.iter().all(|a| a.kind == ActionKind::Postback));
    }

    #[test]
    fn a_postback_index_counts_in_the_normalized_examples() {
        let authored = samples(&["", "  One?  ", " ", "Two\nlines?"]);
        assert_eq!(starter_samples(&authored), samples(&["One?", "Two lines?"]));
        let offered = example_starters(&authored, 0, MAX_STARTERS);
        assert_eq!(labels(&offered), ["One?", "Two lines?"]);
        assert_eq!(offered[1].postback.encode(), "ex:1:1");
    }

    #[test]
    fn a_ranked_starter_is_labelled_from_the_strings_and_lists_what_it_runs() {
        let catalogue = UseCaseCatalogue::parse(CATALOGUE).expect("the fixture parses");
        let strings = MessagingStringsRegistry::new();
        let starter =
            |id: &str, slot| use_case_starter(catalogue.get(id).expect(id), &strings, "en", slot);

        let profile = starter("about_me_more", 0).expect("about_me_more has words");
        assert_eq!(
            profile.label,
            strings.get("use_cases.about_me_more.label", "en")
        );
        assert_eq!(profile.line, format!("/pillars — {}", profile.label));
        assert_eq!(profile.postback.encode(), "uc:0:about_me_more");

        let last = starter("last_workout", 1).expect("last_workout has words");
        assert_eq!(
            last.line,
            strings.get("use_cases.last_workout.prompt", "en")
        );
        assert_eq!(last.postback.encode(), "uc:1:last_workout");

        assert_eq!(starter("not_in_the_strings", 2), None);
    }

    #[test]
    fn no_starters_means_no_actions_and_no_title() {
        let text =
            WelcomeText::compose(&templates(), "Agent", Some("Role."), None, examples(&[" "]));
        assert_eq!(text.starters, []);
        assert!(text.starters_title.is_none());
        assert_eq!(text.actions(), []);
        assert_eq!(
            actions_content_blocks(None, &text.actions()).ok().flatten(),
            None
        );
        assert_eq!(text.channel_text(), text.content);
    }

    #[test]
    fn channel_text_lists_the_starters() {
        let text = WelcomeText::compose(
            &templates(),
            "Agent",
            Some("Role."),
            None,
            examples(&["One?", "Two?"]),
        );
        assert_eq!(
            text.channel_text(),
            "Hi! Dravr's Agent here.\n\nRole.\n\nTo get started, you can ask me:\n- One?\n- Two?"
        );
        let opaque = ["uc:", "ex:"];
        assert!(!opaque
            .iter()
            .any(|prefix| text.channel_text().contains(prefix)));
    }

    #[test]
    fn the_capability_line_follows_the_greeting_when_it_is_said() {
        let said = WelcomeText::compose(
            &templates(),
            "Agent",
            Some("Role."),
            Some(CAN_SEE),
            Vec::new(),
        );
        assert_eq!(
            said.content,
            format!("Hi! Dravr's Agent here.\n\nRole.\n\n{CAN_SEE}")
        );
        let unsaid = WelcomeText::compose(&templates(), "Agent", None, None, Vec::new());
        assert_eq!(unsaid.content, "Hi! Dravr's Agent here.");
        let blank = WelcomeText::compose(&templates(), "Agent", None, Some("  "), Vec::new());
        assert_eq!(blank.content, "Hi! Dravr's Agent here.");
    }

    #[test]
    fn a_card_titles_the_agent_and_carries_one_button_per_starter() {
        let text = WelcomeText::compose(
            &templates(),
            "Fuelling Agent",
            Some("Role."),
            Some(CAN_SEE),
            examples(&["One?", "Two?"]),
        );
        let card = text.card().expect("a welcome with starters has a card");
        assert_eq!(card.title, "Fuelling Agent");
        assert_eq!(
            card.body,
            format!(
                "Hi! Dravr's Fuelling Agent here.\n\nRole.\n\n{CAN_SEE}\n\nTo get started, you can ask me:"
            )
        );
        let values: Vec<&str> = card.actions.iter().map(|a| a.value.as_str()).collect();
        assert_eq!(values, ["ex:0:0", "ex:1:1"]);

        let bare = WelcomeText::compose(&templates(), "Agent", None, None, examples(&[]));
        assert_eq!(bare.card(), None, "no starter, no buttons to draw");
    }
}

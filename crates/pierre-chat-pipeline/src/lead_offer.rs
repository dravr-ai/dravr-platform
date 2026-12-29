// ABOUTME: The one-time offer to hand the lead to the agent for the sport an athlete's activities show
// ABOUTME: Its words and two buttons, the two postbacks they send, and what each tap does (carnet#2207)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The lead offer (carnet#2207).
//!
//! An athlete picks who leads their team before Dravr has seen them train.
//! When their first activities show one main sport and the lead is not an
//! agent for it, the platform asks once whether that sport's agent should
//! lead. When the offer is due, and that it is made once, is the server's
//! (`services::lead_offer`); this module holds its words and its taps.
//!
//! Each button posts `lo:<choice>:<handle>`. A handle typed back names nothing
//! an athlete could not already pick: "Yes" re-checks that the agent is
//! published and theirs to be given, joins it to their team, and becomes
//! `/agent add @handle`, the one command that switches who answers. "Keep"
//! is answered in one line that says how to change later. Neither runs a
//! model.

use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_AGENTS_LEAD_OFFER_ASK, KEY_AGENTS_LEAD_OFFER_KEEP,
    KEY_AGENTS_LEAD_OFFER_KEPT, KEY_AGENTS_LEAD_OFFER_SWITCH, KEY_USE_CASES_UNAVAILABLE,
};
use pierre_core::errors::AppResult;
use pierre_core::models::{AgentHandle, TenantId};
use pierre_database::RepositoryRegistry;
use pierre_services::agents::localized_name;
use pierre_services::conversation_forge::selected_or_system_agent;
use uuid::Uuid;

use crate::envelope::{ActionKind, TurnAction};
use crate::suggestions::{emit_shown, Postback, SuggestionEvent};
use crate::team_offer::join_as;

/// What a lead offer's postback opens with: `lo:<choice>:<handle>`.
pub(crate) const LEAD_OFFER_PREFIX: &str = "lo:";

/// Which of the offer's two buttons was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeadOfferChoice {
    /// "Yes, switch".
    Switch,
    /// "Keep X".
    Keep,
}

impl LeadOfferChoice {
    /// The choice as its postback writes it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Switch => "yes",
            Self::Keep => "no",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "yes" => Some(Self::Switch),
            "no" => Some(Self::Keep),
            _ => None,
        }
    }

    /// The button's place within the offer.
    #[must_use]
    pub(crate) const fn position(self) -> usize {
        match self {
            Self::Switch => 0,
            Self::Keep => 1,
        }
    }
}

/// The postback the `choice` button of an offer of `agent` sends.
#[must_use]
pub(crate) fn encode(choice: LeadOfferChoice, agent: &AgentHandle) -> String {
    format!("{LEAD_OFFER_PREFIX}{}:{}", choice.as_str(), agent.as_str())
}

/// `<choice>:<handle>` after [`LEAD_OFFER_PREFIX`]; `None` for anything else.
#[must_use]
pub(crate) fn parse(rest: &str) -> Option<(LeadOfferChoice, AgentHandle)> {
    let (choice, handle) = rest.split_once(':')?;
    // The handle grammar drops a leading `@`; a button never writes one.
    if handle.starts_with('@') {
        return None;
    }
    Some((
        LeadOfferChoice::parse(choice)?,
        AgentHandle::parse(handle).ok()?,
    ))
}

/// The names an offer is worded with, in the athlete's language.
#[derive(Debug, Clone, Copy)]
pub struct OfferNames<'a> {
    /// The main sport.
    pub sport: &'a str,
    /// The agent offered as the lead.
    pub agent: &'a str,
    /// The agent that leads now.
    pub lead: &'a str,
}

/// The offer's words and its two buttons in `locale`; `None` when the
/// catalogue has no words for any of them there.
#[must_use]
pub fn message(
    strings: &MessagingStringsRegistry,
    locale: &str,
    names: OfferNames<'_>,
    agent: &AgentHandle,
) -> Option<(String, Vec<TurnAction>)> {
    let ask = strings.render(
        KEY_AGENTS_LEAD_OFFER_ASK,
        locale,
        &[names.sport, names.agent, names.lead],
    );
    let switch = strings.get(KEY_AGENTS_LEAD_OFFER_SWITCH, locale);
    let keep = strings.render(KEY_AGENTS_LEAD_OFFER_KEEP, locale, &[names.lead]);
    if [&ask, &switch, &keep]
        .iter()
        .any(|words| words.trim().is_empty())
    {
        return None;
    }
    let button = |label, choice| TurnAction {
        label,
        kind: ActionKind::Postback,
        value: encode(choice, agent),
    };
    Some((
        ask,
        vec![
            button(switch, LeadOfferChoice::Switch),
            button(keep, LeadOfferChoice::Keep),
        ],
    ))
}

/// Report the offer of `agent` as shown to `user` on `channel`, one
/// `suggestion.shown` per button.
pub fn report_shown(user: Uuid, tenant: TenantId, channel: &str, agent: &AgentHandle) {
    let user_id = user.to_string();
    for choice in [LeadOfferChoice::Switch, LeadOfferChoice::Keep] {
        let postback = Postback::LeadOffer {
            choice,
            agent: agent.clone(),
        };
        emit_shown(
            &SuggestionEvent {
                user_id: &user_id,
                tenant_id: tenant,
                surface: postback.surface(),
                channel,
            },
            &postback,
        );
    }
}

/// Put the offered `agent` on the athlete's team, and answer the command that
/// makes it lead; `None` when it is no longer published.
///
/// `/agent add` resolves only agents on the athlete's team, hence the join
/// first.
///
/// # Errors
///
/// Returns the refusal of an agent the athlete may not be given, the
/// repository error of a read, or the install's.
pub(crate) async fn accept(
    repos: &RepositoryRegistry,
    (user, tenant): (Uuid, TenantId),
    agent: &AgentHandle,
) -> AppResult<Option<String>> {
    let Some(published) = repos.store_listings.find_published_by_handle(agent).await? else {
        return Ok(None);
    };
    if published.agent.is_coach_facing() {
        return Ok(None);
    }
    join_as(repos, &published.agent, user, tenant).await?;
    Ok(Some(format!("/agent add @{}", agent.as_str())))
}

/// The one line answering "Keep": who still leads, and how to change later.
///
/// # Errors
///
/// Returns the repository error when the lead cannot be read.
pub(crate) async fn kept(
    repos: &RepositoryRegistry,
    strings: &MessagingStringsRegistry,
    (user, tenant): (Uuid, TenantId),
    locale: &str,
) -> AppResult<String> {
    let lead = match selected_or_system_agent(repos, tenant, user).await {
        Some(id) => repos.agents.get_by_id(&id, user, tenant).await?,
        None => None,
    };
    let Some(lead) = lead else {
        return Ok(strings.get(KEY_USE_CASES_UNAVAILABLE, locale));
    };
    let name = localized_name(repos.agents.as_ref(), lead, locale).await;
    Ok(strings.render(KEY_AGENTS_LEAD_OFFER_KEPT, locale, &[&name]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lead_offer_postback_round_trips_and_fits_a_telegram_callback() {
        let longest = AgentHandle::parse(&"a".repeat(AgentHandle::MAX_LEN)).expect("a handle");
        for choice in [LeadOfferChoice::Switch, LeadOfferChoice::Keep] {
            let value = encode(choice, &longest);
            // Telegram's callback_data carries at most 64 bytes.
            assert!(value.len() <= 64, "{value}");
            assert_eq!(
                Postback::parse(&value),
                Some(Postback::LeadOffer {
                    choice,
                    agent: longest.clone()
                }),
                "bug: {value} does not parse back"
            );
        }
        let road = AgentHandle::parse("road-running-agent").expect("a handle");
        assert_eq!(
            encode(LeadOfferChoice::Switch, &road),
            "lo:yes:road-running-agent"
        );
        assert_eq!(
            encode(LeadOfferChoice::Keep, &road),
            "lo:no:road-running-agent"
        );
    }

    #[test]
    fn anything_but_a_choice_and_a_handle_is_no_lead_offer() {
        for rest in [
            "yes",
            "yes:",
            "add:road-running-agent",
            "yes:@road-running-agent",
            "yes:Road Running",
            "YES:road-running-agent",
            ":road-running-agent",
        ] {
            assert_eq!(parse(rest), None, "{rest:?}");
        }
    }

    #[test]
    fn a_lead_offer_tap_is_reported_as_the_offer_and_is_no_catalogue_entry() {
        let tap = Postback::parse("lo:no:road-running-agent").expect("a lead offer");
        assert_eq!(tap.use_case(), "lead_offer");
        assert_eq!(tap.position(), 1);
        assert_eq!(tap.catalogue_id(), None);
    }
}

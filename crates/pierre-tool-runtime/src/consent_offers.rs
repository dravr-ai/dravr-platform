// ABOUTME: The AI consents a turn's reads held data back for, offered as switches under the reply
// ABOUTME: One reader for the withheld note's consent_switch, one store per turn for the headless loop

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The consents a turn offers as switches under its reply (carnet#1968).
//!
//! On the web app the executor's withheld note lists, in `consent_switch`, the
//! missing AI consents whose switch the reply carries
//! ([`ConsentPointer::SwitchInReply`](pierre_core::ai_policy::ConsentPointer)).
//! The `ReAct`, text and CLI loops read that list straight off the tool
//! payloads they hold. The Copilot-headless loop holds none: its tools run on
//! the tool host's own task, so the list reaches it through
//! [`ConsentOfferStore`], keyed by the turn as a reconnect offer is
//! ([`crate::reconnect::ReconnectOffers`]).
//!
//! [`consent_offers_in_payload`] is the one reader both shapes go through.

use std::collections::{BTreeMap, BTreeSet};

use pierre_core::ai_policy::{CONSENT_SWITCH_KEY, RELAYED_THROUGH_KEY};
use pierre_core::constants::oauth_providers::{consent_relays, NoticeKind};
use pierre_core::models::AiConsentOffer;
use serde_json::Value;

use crate::ai_view::WITHHELD_KEY;
use crate::guardian::TurnKey;
use crate::turn_store::{Stamp, TurnStore};

/// The consents a turn's reads held data back for, by key, each with the
/// relays its held recordings came through.
///
/// Ordered by key, so a turn offers the same switches in the same order
/// whichever tool raised them first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsentOffers(BTreeMap<String, BTreeSet<String>>);

impl ConsentOffers {
    /// Whether no consent is offered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Fold `later` in: each consent keeps every relay either names.
    pub fn merge(&mut self, later: Self) {
        for (key, relays) in later.0 {
            self.0.entry(key).or_default().extend(relays);
        }
    }

    /// One offer per consent, in key order, each with its relays in order.
    #[must_use]
    pub fn into_offers(self) -> Vec<AiConsentOffer> {
        self.0
            .into_iter()
            .map(|(provider, relays)| AiConsentOffer {
                provider,
                relayed_through: relays.into_iter().collect(),
            })
            .collect()
    }
}

/// The consents one tool payload's withheld note offers as switches.
///
/// Read from the note's `consent_switch`, which only a note whose surface
/// draws the switch carries. The note names every held recording's relay at
/// once, so a consent keeps those of them its own notice lists
/// ([`consent_relays`]), spelled as the notice spells them.
#[must_use]
pub fn consent_offers_in_payload(payload: &Value) -> ConsentOffers {
    let Some(note) = payload.get(WITHHELD_KEY) else {
        return ConsentOffers::default();
    };
    let relayed = note_strings(note, RELAYED_THROUGH_KEY);
    ConsentOffers(
        note_strings(note, CONSENT_SWITCH_KEY)
            .into_iter()
            .map(|key| {
                let relays: BTreeSet<String> = consent_relays(key, NoticeKind::AiConsent)
                    .iter()
                    .filter(|relay| {
                        relayed
                            .iter()
                            .any(|named| named.eq_ignore_ascii_case(relay))
                    })
                    .map(|relay| (*relay).to_owned())
                    .collect();
                (key.to_owned(), relays)
            })
            .collect(),
    )
}

/// The strings a withheld note lists under `key`; empty when it lists none.
fn note_strings<'note>(note: &'note Value, key: &str) -> Vec<&'note str> {
    note.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Process-wide store of the consents one headless turn's reads offered.
///
/// Keyed by the turn as the reconnect offer is (carnet#1404): one athlete can
/// run overlapping turns, and a one-shot MCP call records nothing.
#[derive(Debug, Default)]
pub struct ConsentOfferStore {
    /// The loop takes a turn's offers when it returns, so an entry outlives
    /// its turn only when the loop failed or a stage read after it. Offers the
    /// store's overflow drops cost the switch, never the answer.
    offers: TurnStore<ConsentOffers>,
}

impl ConsentOfferStore {
    /// Create an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold `offers` into what `key`'s turn has recorded. A poisoned lock is
    /// skipped: the reply then carries no switch, never a panic.
    pub fn record(&self, key: &TurnKey, offers: ConsentOffers) {
        if offers.is_empty() {
            return;
        }
        self.offers.record(key, Stamp::Latest, |held| {
            let mut held = held.unwrap_or_default();
            held.merge(offers);
            held
        });
    }

    /// Consume and return what `key`'s turn recorded.
    #[must_use]
    pub fn take(&self, key: &TurnKey) -> ConsentOffers {
        self.offers.take(key).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::ai_policy::{ConsentPointer, Withheld};
    use serde_json::json;

    use super::*;

    /// A tool payload carrying the note `withheld` writes under `pointer`.
    fn payload(withheld: &Withheld, pointer: ConsentPointer<'_>) -> Value {
        json!({ "activities": [], WITHHELD_KEY: withheld.to_note(pointer) })
    }

    /// Garmin held for its consent, a Garmin watch's run relayed by Strava
    /// among what it held.
    fn relayed_garmin() -> Withheld {
        let mut withheld = Withheld::for_missing_consent("garmin");
        withheld.relayed_through.insert("strava".to_owned());
        withheld
    }

    fn offer(provider: &str, relays: &[&str]) -> AiConsentOffer {
        AiConsentOffer {
            provider: provider.to_owned(),
            relayed_through: relays.iter().map(|relay| (*relay).to_owned()).collect(),
        }
    }

    #[test]
    fn only_a_note_listing_the_switch_offers_it() {
        let switched = payload(
            &relayed_garmin(),
            ConsentPointer::SwitchInReply {
                settings_link: None,
            },
        );
        assert_eq!(
            consent_offers_in_payload(&switched).into_offers(),
            [offer("garmin", &["strava"])],
            "bug: the switch the note lists must reach the reply with its relay"
        );
        let linked = payload(&relayed_garmin(), ConsentPointer::Link("https://app/#p"));
        assert!(
            consent_offers_in_payload(&linked).is_empty(),
            "bug: a note that hands the model a link offers no switch"
        );
        assert!(
            consent_offers_in_payload(&json!({ "activities": [] })).is_empty(),
            "bug: a payload with no withheld note offers nothing"
        );
    }

    /// The note lists every relay at once; a consent whose notice names none
    /// (WHOOP) takes none of them.
    #[test]
    fn a_consent_keeps_only_the_relays_its_notice_lists() {
        let mut withheld = relayed_garmin();
        withheld.merge(Withheld::for_missing_consent("whoop"));
        let switched = payload(
            &withheld,
            ConsentPointer::SwitchInReply {
                settings_link: None,
            },
        );
        assert_eq!(
            consent_offers_in_payload(&switched).into_offers(),
            [offer("garmin", &["strava"]), offer("whoop", &[])],
            "bug: a relay is offered only beside the consent whose notice lists it"
        );
    }

    #[test]
    fn offers_merge_across_responses_by_key() {
        let mut turn = consent_offers_in_payload(&payload(
            &relayed_garmin(),
            ConsentPointer::SwitchInReply {
                settings_link: None,
            },
        ));
        let mut later = Withheld::for_missing_consent("garmin");
        later.relayed_through.insert("intervals_icu".to_owned());
        later.merge(Withheld::for_missing_consent("whoop"));
        turn.merge(consent_offers_in_payload(&payload(
            &later,
            ConsentPointer::SwitchInReply {
                settings_link: None,
            },
        )));
        assert_eq!(
            turn.into_offers(),
            [
                offer("garmin", &["intervals_icu", "strava"]),
                offer("whoop", &[])
            ],
            "bug: one switch per consent, with every relay any read named"
        );
    }

    #[test]
    fn a_turn_takes_its_merged_offers_once() {
        let store = ConsentOfferStore::new();
        let turn = TurnKey::new(None, "turn-a");
        let switched = |withheld: &Withheld| {
            consent_offers_in_payload(&payload(
                withheld,
                ConsentPointer::SwitchInReply {
                    settings_link: None,
                },
            ))
        };
        store.record(&turn, switched(&relayed_garmin()));
        store.record(&turn, switched(&Withheld::for_missing_consent("whoop")));
        assert!(
            store.take(&TurnKey::new(None, "turn-b")).is_empty(),
            "bug: another turn must not take this turn's offers"
        );
        assert_eq!(
            store.take(&turn).into_offers(),
            [offer("garmin", &["strava"]), offer("whoop", &[])],
            "bug: the turn takes every offer its reads raised"
        );
        assert!(store.take(&turn).is_empty(), "bug: offers are taken once");
    }
}

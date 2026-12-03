// ABOUTME: Why the AI rules held an athlete's data back — a consent they have not given, or a service's terms — and the note a model reads
// ABOUTME: The consent text names the services and relays, and points to the switch under the reply or the settings link (carnet#1953, #1968)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The withheld note.
//!
//! Data reaches no model for one of three causes, and each has its own
//! reason and text, because each asks something different of the agent:
//! - `consent_missing`: the athlete has not given their consent to AI use of
//!   a service's data, or withdrew it. It is optional and theirs to give at
//!   any time, so the agent mentions it once and points to where it is given.
//! - `provider_terms`: a service's terms keep the data from AI, which no
//!   setting changes, so the agent sends the athlete nowhere.
//! - `sensitive_tier`: the athlete keeps a sensitive tier from AI.
//!
//! A Garmin watch's run that Strava, intervals.icu or TrainingPeaks relayed
//! waits for the Garmin consent ([`relayed`](super::relayed)). The consent
//! text names the relay, since the athlete knows the run by the service it
//! came through, not by the device that recorded it.
//!
//! Where the consent is given is the [`ConsentPointer`]'s to say: a switch the
//! web app draws under the reply (carnet#1968), a link to the athlete's own
//! privacy settings, or nowhere.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use super::{Outcome, ProviderTerms, Withheld};
use crate::constants::oauth_providers::{consent_relay_of, consent_relays, NoticeKind};

/// The reason of data held back for a consent the athlete has not given.
const CONSENT_MISSING: &str = "consent_missing";
/// The reason of data a service's terms hold back.
const PROVIDER_TERMS: &str = "provider_terms";
/// The reason of sensitive records the athlete keeps from AI.
const SENSITIVE_TIER: &str = "sensitive_tier";
/// The note's key listing the missing consents whose switch is under the
/// reply ([`ConsentPointer::SwitchInReply`]).
pub const CONSENT_SWITCH_KEY: &str = "consent_switch";
/// The note's key naming the services the held recordings came through, as
/// the consents' notices spell them.
pub const RELAYED_THROUGH_KEY: &str = "relayed_through";

const TERMS_TEXT: &str = "Some of this athlete's data is withheld from AI by the terms of the service it came from. No setting changes that, so do not send the athlete looking for one. The athlete can still see it in the app; do not guess its contents.";
const SENSITIVE_TEXT: &str = "Some of this athlete's sensitive records (health records, or their notes and their agent's memory) are withheld because the athlete keeps them from AI. Only the athlete can allow it, in Dravr's Privacy & Data settings under Sensitive health records. The athlete can still see them in the app; do not guess their contents.";
const LINK_TEXT: &str = "settings_link opens those settings in the Dravr web app: give the athlete that link as it is, and name the setting in their language.";
/// [`LINK_TEXT`] beside a consent whose switch is under the reply: the link is
/// the sensitive tier's alone.
const SENSITIVE_LINK_TEXT: &str = "settings_link opens the Sensitive health records settings in the Dravr web app: give the athlete that link as it is for those records only, and name the setting in their language.";
/// Where a missing consent is given, when the settings are the only place.
const GIVEN_IN_SETTINGS: &str = "If they want you to use that data, they give the consent in Dravr's Privacy & Data settings, under AI use of your data.";
/// Where a missing consent is given, when its switch is under the reply.
const GIVEN_UNDER_REPLY: &str = "Dravr shows a switch for that consent under your reply, so write no link and no address for it: if they want you to use that data, they can turn it on right there, or at any time in Dravr's Privacy & Data settings, under AI use of your data.";

/// Where a missing consent's note points the athlete (carnet#1968).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentPointer<'link> {
    /// Nowhere: the deployment names no web app, or the consents are not the
    /// caller's own.
    None,
    /// The caller's own privacy settings in the web app, handed to the model.
    Link(&'link str),
    /// A switch the surface draws under the reply for each consent the note
    /// lists in `consent_switch`.
    SwitchInReply {
        /// The caller's own privacy settings, for the sensitive tier alone,
        /// which has no switch; `None` where the deployment names no web app.
        settings_link: Option<&'link str>,
    },
}

impl Withheld {
    /// One item, or a read with no item to filter, dropped whole because the
    /// athlete has not given their consent to AI use of `key`'s data.
    #[must_use]
    pub fn for_missing_consent(key: &str) -> Self {
        let key = key.to_ascii_lowercase();
        Self {
            dropped: 1,
            held_for_consent: 1,
            sources: BTreeSet::from([key.clone()]),
            consent_missing: BTreeSet::from([key]),
            ..Self::default()
        }
    }

    /// One item, or a read with no item to filter, dropped whole by the terms
    /// that govern `key`'s data, which no setting changes.
    #[must_use]
    pub fn by_terms_of(key: &str) -> Self {
        Self {
            dropped: 1,
            sources: BTreeSet::from([key.to_ascii_lowercase()]),
            ..Self::default()
        }
    }

    /// Tally one item the AI rules held back.
    ///
    /// It is held under the consent its recording answers to (`answered_to`),
    /// else its upstream `source`, else its `provider`. It waits for the
    /// athlete's consent when `lookup` says that key's consent, or its
    /// provider's, is missing. Otherwise its service's terms held it. A
    /// recording waiting for another service's consent also names the relay
    /// that served it.
    pub(super) fn record(
        &mut self,
        lookup: &dyn ProviderTerms,
        outcome: Outcome,
        provider: &str,
        source: Option<&str>,
        answered_to: Option<&str>,
    ) {
        match outcome {
            Outcome::Kept => return,
            Outcome::Reduced => self.reduced += 1,
            Outcome::Dropped => self.dropped += 1,
        }
        let held_under = answered_to
            .or(source)
            .unwrap_or(provider)
            .to_ascii_lowercase();
        let awaited = [held_under.as_str(), provider]
            .into_iter()
            .find(|key| lookup.awaits_ai_consent(key))
            .map(str::to_ascii_lowercase);
        if let Some(key) = awaited {
            self.held_for_consent += 1;
            let relay = answered_to
                .filter(|recording| recording.eq_ignore_ascii_case(&key))
                .and_then(|recording| consent_relay_of(recording, provider, source));
            self.relayed_through.extend(relay.map(str::to_owned));
            self.consent_missing.insert(key);
        }
        self.sources.insert(held_under);
    }

    /// The items a service's terms held back: every one counted in
    /// [`Self::dropped`] and [`Self::reduced`] that no missing consent did.
    const fn held_by_terms(&self) -> usize {
        (self.dropped + self.reduced).saturating_sub(self.held_for_consent)
    }

    /// The neutral note a model reads in place of what was withheld: enough
    /// to say that data exists it cannot see, never the data itself.
    ///
    /// Each cause has its reason and its own text, in this order:
    /// `consent_missing` while a consent the athlete has not given held
    /// anything back ([`Self::consent_missing`]), `provider_terms` while a
    /// service's terms did, and `sensitive_tier` while the athlete's tier
    /// consent did ([`Self::sensitive_reduced`]). `reason` is the first of
    /// `reasons`; a note may carry all three.
    ///
    /// `pointer` says where a missing consent is given. A
    /// [`ConsentPointer::Link`] rides the note as `settings_link` only when a
    /// setting there lifts a cause: never for terms alone. With
    /// [`ConsentPointer::SwitchInReply`] the note lists the missing consents
    /// in `consent_switch`, tells the model their switch is under its reply,
    /// and carries a `settings_link` for the sensitive tier alone.
    #[must_use]
    pub fn to_note(&self, pointer: ConsentPointer<'_>) -> Value {
        let switch_in_reply = matches!(pointer, ConsentPointer::SwitchInReply { .. });
        let mut reasons = Vec::new();
        let mut notes = Vec::new();
        if !self.consent_missing.is_empty() {
            reasons.push(CONSENT_MISSING);
            notes.push(self.consent_text(switch_in_reply));
        }
        if self.held_by_terms() > 0 {
            reasons.push(PROVIDER_TERMS);
            notes.push(TERMS_TEXT.to_owned());
        }
        if self.sensitive_reduced > 0 {
            reasons.push(SENSITIVE_TIER);
            notes.push(SENSITIVE_TEXT.to_owned());
        }
        let settings_link = match pointer {
            ConsentPointer::None => None,
            ConsentPointer::Link(link) => {
                (!self.consent_missing.is_empty() || self.sensitive_reduced > 0).then_some(link)
            }
            ConsentPointer::SwitchInReply { settings_link } => {
                settings_link.filter(|_| self.sensitive_reduced > 0)
            }
        };
        if settings_link.is_some() {
            notes.push(
                if switch_in_reply {
                    SENSITIVE_LINK_TEXT
                } else {
                    LINK_TEXT
                }
                .to_owned(),
            );
        }
        let mut note = json!({
            "items_dropped": self.dropped,
            "items_reduced": self.reduced,
            "sensitive_withheld": self.sensitive_reduced,
            "sources": self.sources.iter().collect::<Vec<_>>(),
            "consent_missing": self.consent_missing.iter().collect::<Vec<_>>(),
            RELAYED_THROUGH_KEY: self.relayed_through.iter().collect::<Vec<_>>(),
            "reason": reasons.first().copied().unwrap_or(PROVIDER_TERMS),
            "reasons": reasons,
            "note": notes.join(" "),
        });
        if let Value::Object(fields) = &mut note {
            if let Some(link) = settings_link {
                fields.insert("settings_link".to_owned(), Value::from(link));
            }
            if switch_in_reply && !self.consent_missing.is_empty() {
                fields.insert(
                    CONSENT_SWITCH_KEY.to_owned(),
                    self.consent_missing.iter().map(String::as_str).collect(),
                );
            }
        }
        note
    }

    /// What a model is told of the data a missing consent holds back: whose
    /// consent, the relays a held recording came through, and how to raise it
    /// without pressing (PRODUCT principle 6: AI use waits for an explicit,
    /// withdrawable consent, and an optional one never blocks anything).
    ///
    /// Where it is given is the switch under the reply when
    /// `switch_in_reply`, else the settings.
    fn consent_text(&self, switch_in_reply: bool) -> String {
        let services = listed(self.consent_missing.iter().map(String::as_str));
        // Only a consent whose notice names relays reaches a recording another
        // service relayed, so that is the device the relayed workouts came from.
        let devices = listed(
            self.consent_missing
                .iter()
                .map(String::as_str)
                .filter(|key| !consent_relays(key, NoticeKind::AiConsent).is_empty()),
        );
        let relays = listed(self.relayed_through.iter().map(String::as_str));
        let relayed = if devices.is_empty() || relays.is_empty() {
            String::new()
        } else {
            format!(" That includes workouts a {devices} device recorded that reached Dravr through {relays}: they wait for the {devices} consent, not for anything about {relays}.")
        };
        let given = if switch_in_reply {
            GIVEN_UNDER_REPLY
        } else {
            GIVEN_IN_SETTINGS
        };
        format!("Some of this athlete's data from {services} is withheld from AI because the athlete has not given their consent to its AI use, or has withdrawn it.{relayed} The consent is optional and theirs to give or withdraw at any time, and everything else works without it: mention it once, plainly, and do not press them. {given} The athlete can still see the data in the app; do not guess its contents.")
    }
}

/// `names` as an English list: `a`, `a and b`, `a, b and c`; empty for none.
fn listed<'name>(names: impl IntoIterator<Item = &'name str>) -> String {
    let names: Vec<&str> = names.into_iter().collect();
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{json, Value};

    use super::super::{
        filter_json, AiUse, Exposure, ProviderTerms, SourcePolicy, WithConsent, Withheld,
    };
    use super::{ConsentPointer, CONSENT_SWITCH_KEY};
    use crate::transport::TransportPolicy;

    /// A read for a model on one of Dravr's own surfaces.
    const MODEL: Exposure = Exposure {
        to_model: true,
        external: false,
        group_chat: false,
    };

    /// The athlete's privacy settings, as the executor builds them.
    const LINK: &str = "https://app.dravr.ai/#settings/privacy";

    /// Nolio's terms keep a Strava activity it relays to its existence.
    const NOLIO: SourcePolicy = SourcePolicy {
        direct: AiUse::Allow,
        by_source: &[(
            "strava",
            AiUse::ExistenceOnly(&["id", "provider", "source"]),
        )],
        other_sources: AiUse::Allow,
    };

    /// Terms that restrict only what Nolio relays from Strava: the athlete's
    /// consents decide the rest.
    struct Terms;

    impl ProviderTerms for Terms {
        fn ai_policy(&self, provider: &str) -> Option<&'static SourcePolicy> {
            match provider {
                "nolio" => Some(&NOLIO),
                "garmin" | "strava" => Some(&SourcePolicy::ALLOW_ALL),
                _ => None,
            }
        }

        fn transport_policy(&self, _provider: &str) -> Option<TransportPolicy> {
            Some(TransportPolicy::AnyTransport)
        }
    }

    /// What the AI rules hold back of `payload` for an athlete who has not
    /// given the `missing` consents.
    fn tally(missing: &[&str], mut payload: Value) -> Withheld {
        let withheld: BTreeSet<String> = missing.iter().map(|key| (*key).to_owned()).collect();
        let lookup = WithConsent {
            terms: &Terms,
            withheld: &withheld,
        };
        filter_json(&lookup, &mut payload, MODEL)
    }

    fn text(note: &Value) -> &str {
        note["note"].as_str().unwrap_or_default()
    }

    #[test]
    fn a_missing_consent_names_its_service_and_never_reads_as_terms() {
        let held = tally(
            &["garmin"],
            json!([
                {"id": "1", "provider": "garmin"},
                {"id": "2", "provider": "garmin", "source": "strava"}
            ]),
        );
        let note = held.to_note(ConsentPointer::None);
        assert_eq!(
            note["reasons"],
            json!(["consent_missing"]),
            "bug: a consent the athlete can give is merged with the terms: {note}"
        );
        assert_eq!(
            note["reason"], "consent_missing",
            "bug: the first reason is not the consent the athlete can give: {note}"
        );
        assert_eq!(
            note["consent_missing"],
            json!(["garmin"]),
            "bug: what a provider serves waits for that provider's consent, whatever its source: {note}"
        );
        assert_eq!(
            note["items_dropped"], 2,
            "bug: the note does not count each held item: {note}"
        );
        let text = text(&note);
        assert!(
            text.contains("data from garmin")
                && text.contains("mention it once")
                && text.contains("AI use of your data"),
            "bug: the note must name the service, ask for one plain mention and name the setting: {text}"
        );
        assert!(
            !text.contains("No setting changes"),
            "bug: a consent the athlete can give reads as terms no setting changes: {text}"
        );
        assert!(
            note.get("settings_link").is_none(),
            "a deployment that names no web app gets no invented link: {note}"
        );
    }

    #[test]
    fn terms_alone_say_no_setting_changes_them_and_link_nothing() {
        let held = tally(
            &[],
            json!([{"id": "1", "provider": "nolio", "source": "strava", "name": "Tempo"}]),
        );
        let note = held.to_note(ConsentPointer::Link(LINK));
        assert_eq!(
            note["reasons"],
            json!(["provider_terms"]),
            "bug: terms must keep their reason: {note}"
        );
        assert_eq!(
            note["consent_missing"],
            json!([]),
            "bug: terms alone name a missing consent: {note}"
        );
        assert_eq!(
            note["items_reduced"], 1,
            "bug: the note does not count the reduced item: {note}"
        );
        let text = text(&note);
        assert!(
            text.contains("No setting changes that") && !text.contains("consent"),
            "bug: the terms note must say no setting changes it and speak of no consent: {text}"
        );
        assert!(
            note.get("settings_link").is_none(),
            "bug: terms no setting changes send the athlete to settings: {note}"
        );
    }

    #[test]
    fn a_consent_and_terms_together_carry_both_reasons_consent_first() {
        let held = tally(
            &["garmin"],
            json!([
                {"id": "1", "provider": "garmin"},
                {"id": "2", "provider": "nolio", "source": "strava", "name": "Tempo"}
            ]),
        );
        let note = held.to_note(ConsentPointer::Link(LINK));
        assert_eq!(
            note["reasons"],
            json!(["consent_missing", "provider_terms"]),
            "bug: each cause keeps its own reason: {note}"
        );
        assert_eq!(
            note["reason"], "consent_missing",
            "bug: the consent's reason does not come first: {note}"
        );
        let text = text(&note);
        assert!(
            text.contains("data from garmin") && text.contains("No setting changes that"),
            "bug: a merged note carries both texts: {text}"
        );
        assert_eq!(
            note["settings_link"], LINK,
            "bug: a note a setting lifts in part drops the link: {note}"
        );
    }

    #[test]
    fn a_relayed_garmin_recording_names_the_relay_it_came_through() {
        let held = tally(
            &["garmin"],
            json!([
                {"id": "1", "provider": "strava", "device_name": "Garmin Forerunner 965"},
                {"id": "2", "provider": "sciotte", "source": "trainingpeaks", "device_name": "Garmin Edge 840"},
                {"id": "3", "provider": "strava", "device_name": "Wahoo ELEMNT ROAM"}
            ]),
        );
        assert_eq!(held.dropped, 2, "only the Garmin devices' recordings wait");
        let note = held.to_note(ConsentPointer::None);
        assert_eq!(
            note["consent_missing"],
            json!(["garmin"]),
            "bug: a relayed Garmin recording does not wait for the Garmin consent: {note}"
        );
        assert_eq!(
            note["relayed_through"],
            json!(["strava", "trainingpeaks"]),
            "bug: a relayed recording must name the service it came through: {note}"
        );
        let text = text(&note);
        assert!(
            text.contains(
                "workouts a garmin device recorded that reached Dravr through strava and trainingpeaks"
            ),
            "bug: the note must say the relayed workouts wait for the Garmin consent: {text}"
        );
    }

    /// Each pointer says where the consent is given, and only the switch lists
    /// it in `consent_switch`: the surface draws a switch per key there and
    /// nowhere else (carnet#1968).
    #[test]
    fn each_pointer_says_where_a_missing_consent_is_given() {
        let held = tally(
            &["garmin"],
            json!([{"id": "1", "provider": "strava", "device_name": "Garmin Forerunner 965"}]),
        );

        let nowhere = held.to_note(ConsentPointer::None);
        assert!(
            nowhere.get("settings_link").is_none() && nowhere.get(CONSENT_SWITCH_KEY).is_none(),
            "bug: a note pointing nowhere carries a link or a switch: {nowhere}"
        );
        assert!(
            text(&nowhere)
                .contains("in Dravr's Privacy & Data settings, under AI use of your data")
                && !text(&nowhere).contains("switch"),
            "bug: with no pointer the consent is given in the settings, by name: {nowhere}"
        );

        let linked = held.to_note(ConsentPointer::Link(LINK));
        assert_eq!(
            linked["settings_link"], LINK,
            "bug: a link pointer hands the model the link: {linked}"
        );
        assert!(
            linked.get(CONSENT_SWITCH_KEY).is_none() && !text(&linked).contains("switch"),
            "bug: a linked note speaks of a switch no surface draws: {linked}"
        );

        let switched = held.to_note(ConsentPointer::SwitchInReply {
            settings_link: Some(LINK),
        });
        assert_eq!(
            switched[CONSENT_SWITCH_KEY],
            json!(["garmin"]),
            "bug: the switch pointer must list the consents the surface draws a switch for: {switched}"
        );
        assert!(
            switched.get("settings_link").is_none(),
            "bug: a consent whose switch is under the reply still hands the model a link: {switched}"
        );
        assert_eq!(
            switched["relayed_through"],
            json!(["strava"]),
            "bug: the switch keeps the relay its recordings came through: {switched}"
        );
        let words = text(&switched);
        assert!(
            words.contains("switch for that consent under your reply")
                && words.contains("write no link and no address")
                && words.contains("turn it on right there")
                && words.contains("AI use of your data")
                && words.contains("mention it once, plainly, and do not press them"),
            "bug: the switch text must point under the reply, forbid a link and keep the rules: {words}"
        );
        assert!(
            !words.contains("settings_link"),
            "bug: the text points at a link the note does not carry: {words}"
        );
    }

    /// The sensitive tier has no switch: beside a consent's switch it keeps
    /// its link, named as its own (carnet#1968).
    #[test]
    fn the_sensitive_tier_keeps_its_link_beside_a_switch() {
        let sensitive = Withheld {
            sensitive_reduced: 1,
            ..Withheld::default()
        };
        let alone = sensitive.to_note(ConsentPointer::SwitchInReply {
            settings_link: Some(LINK),
        });
        assert_eq!(
            alone["settings_link"], LINK,
            "bug: the sensitive tier loses its link where a consent has a switch: {alone}"
        );
        assert!(
            alone.get(CONSENT_SWITCH_KEY).is_none(),
            "bug: no consent is missing, so no switch is listed: {alone}"
        );

        let mut both = Withheld::for_missing_consent("garmin");
        both.merge(sensitive);
        let note = both.to_note(ConsentPointer::SwitchInReply {
            settings_link: Some(LINK),
        });
        assert_eq!(
            note[CONSENT_SWITCH_KEY],
            json!(["garmin"]),
            "bug: the sensitive tier beside it drops the consent's switch: {note}"
        );
        assert_eq!(
            note["settings_link"], LINK,
            "bug: a consent's switch drops the sensitive tier's link: {note}"
        );
        assert!(
            text(&note).contains("for those records only"),
            "bug: the link beside a switch must say it is the sensitive tier's: {note}"
        );
        let unlinked = both.to_note(ConsentPointer::SwitchInReply {
            settings_link: None,
        });
        assert!(
            unlinked.get("settings_link").is_none(),
            "bug: a deployment that names no web app gets no invented link: {unlinked}"
        );
    }

    #[test]
    fn the_settings_link_rides_a_note_a_setting_lifts() {
        let consent = Withheld::for_missing_consent("Garmin");
        let note = consent.to_note(ConsentPointer::Link(LINK));
        assert_eq!(
            note["settings_link"], LINK,
            "bug: a missing consent's note drops the link to where it is given: {note}"
        );
        assert!(
            text(&note).contains("settings_link opens those settings"),
            "bug: the model is not told what the link is for: {note}"
        );
        let unlinked = consent.to_note(ConsentPointer::None);
        assert!(
            unlinked.get("settings_link").is_none(),
            "bug: a note given no link invents one: {unlinked}"
        );
        assert!(
            !text(&unlinked).contains("settings_link"),
            "bug: the text points at a link the note does not carry: {unlinked}"
        );

        let sensitive = Withheld {
            sensitive_reduced: 1,
            ..Withheld::default()
        };
        assert_eq!(
            sensitive.to_note(ConsentPointer::Link(LINK))["settings_link"],
            LINK,
            "the tier consent is given in the same settings"
        );
        let terms = Withheld::by_terms_of("garmin");
        assert!(
            terms
                .to_note(ConsentPointer::Link(LINK))
                .get("settings_link")
                .is_none(),
            "bug: terms no setting changes send the athlete to settings"
        );
    }

    #[test]
    fn a_hand_built_refusal_keeps_its_cause() {
        let consent = Withheld::for_missing_consent("Garmin");
        assert_eq!(
            consent.to_note(ConsentPointer::None)["reasons"],
            json!(["consent_missing"]),
            "bug: a refused read for a missing consent reads as terms"
        );
        assert_eq!(
            consent.to_note(ConsentPointer::None)["consent_missing"],
            json!(["garmin"]),
            "bug: the missing consent is not named by its lowercase key"
        );
        assert!(
            consent.sources.contains("garmin"),
            "bug: the refused read does not name its service: {:?}",
            consent.sources
        );

        let terms = Withheld::by_terms_of("garmin");
        assert_eq!(
            terms.to_note(ConsentPointer::None)["reasons"],
            json!(["provider_terms"]),
            "bug: a read the terms refused reads as a missing consent"
        );

        let mut both = consent;
        both.merge(terms);
        assert_eq!(
            both.to_note(ConsentPointer::None)["reasons"],
            json!(["consent_missing", "provider_terms"]),
            "bug: a merge keeps each cause's count apart"
        );
    }

    #[test]
    fn the_note_gives_each_cause_its_own_reason_and_text() {
        let terms = Withheld {
            dropped: 1,
            ..Withheld::default()
        };
        let note = terms.to_note(ConsentPointer::None);
        assert_eq!(
            note["reason"], "provider_terms",
            "bug: a provider hold-back keeps its reason: {note}"
        );
        assert_eq!(
            note["reasons"],
            json!(["provider_terms"]),
            "bug: one cause, one reason: {note}"
        );

        let sensitive = Withheld {
            sensitive_reduced: 2,
            ..Withheld::default()
        };
        assert!(
            sensitive.from_model(),
            "a tier hold-back is noted to a model"
        );
        let note = sensitive.to_note(ConsentPointer::None);
        assert_eq!(
            note["reason"], "sensitive_tier",
            "bug: a tier hold-back has its own reason: {note}"
        );
        assert_eq!(
            note["sensitive_withheld"], 2,
            "bug: the note counts each withheld record: {note}"
        );
        let text = note["note"].as_str().unwrap_or_default();
        assert!(
            text.contains("keeps them from AI") && !text.contains("terms of the service"),
            "bug: the tier note is its own, not the provider terms': {text}"
        );

        let mut both = terms;
        both.merge(sensitive);
        let note = both.to_note(ConsentPointer::None);
        assert_eq!(
            note["reasons"],
            json!(["provider_terms", "sensitive_tier"]),
            "bug: a merged count carries both causes: {note}"
        );
        let text = note["note"].as_str().unwrap_or_default();
        assert!(
            text.contains("terms of the service") && text.contains("keeps them from AI"),
            "bug: a merged note carries both texts: {text}"
        );
    }
}

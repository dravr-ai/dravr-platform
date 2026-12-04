// ABOUTME: The rule a Garmin device's recording answers to when intervals.icu, Strava or TrainingPeaks relays it
// ABOUTME: Read off the recording's device by the AI rules alone; where an item is served stays its relay's (carnet#1953)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Relayed recordings.
//!
//! A Garmin watch's run reaches Dravr through intervals.icu, Strava or
//! TrainingPeaks under the relay's own name, and its `device_name` is what
//! says Garmin recorded it. The AI rules give such an item Garmin's own rule
//! on top of its relay's ([`relayed_recording_consent`]), so under the
//! athlete's consents it waits for the Garmin AI consent (Phil 2026-12-02).
//! The parent module's filters call these; the transport and audience gates
//! never do.

use serde_json::Value;

use super::{AiUse, ProviderTerms};
use crate::constants::oauth_providers::{relayed_recording_consent, relays_recordings, GARMIN};

/// The rule the AI consent a relayed recording answers to sets for it
/// ([`relayed_recording_consent`]), with that consent's key: Garmin's own
/// direct rule for a Garmin device's recording another service relayed
/// (carnet#1953). Under the athlete's consents ([`WithConsent`](super::WithConsent)) that rule
/// is a denial while the consent is not given. `None` when the item answers
/// to no such consent, or when the rule restricts nothing.
pub(super) fn relayed_recording_rule(
    lookup: &dyn ProviderTerms,
    provider: &str,
    source: Option<&str>,
    device_name: Option<&str>,
) -> Option<(&'static str, AiUse)> {
    let key = relayed_recording_consent(provider, source, device_name)?;
    let rule = lookup.ai_policy(key)?.direct;
    (rule != AiUse::Allow).then_some((key, rule))
}

/// Whether an item from `provider` and `source` may answer to a relayed
/// recording's rule at all ([`relayed_recording_rule`]). This is the test a
/// typed filter runs before it serializes an item to read its device: the
/// item comes through a relay, and Garmin's rule restricts something.
pub(super) fn relayed_rule_may_apply(
    lookup: &dyn ProviderTerms,
    provider: &str,
    source: Option<&str>,
) -> bool {
    relays_recordings(provider, source)
        && lookup
            .ai_policy(GARMIN)
            .is_some_and(|policy| policy.direct != AiUse::Allow)
}

/// The recording device a serialized item names.
pub(super) fn device_name_of(value: &Value) -> Option<&str> {
    value.get("device_name").and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde::{Deserialize, Serialize};
    use serde_json::{json, Value};

    use super::super::{
        filter_items, filter_json, Exposure, ProviderTerms, SourcePolicy, WithConsent,
    };
    use crate::transport::TransportPolicy;

    /// A read for a model on one of Dravr's own surfaces.
    const MODEL: Exposure = Exposure {
        to_model: true,
        external: false,
        group_chat: false,
    };

    /// Terms that restrict nothing: only the athlete's consents decide.
    struct Lookup;

    impl ProviderTerms for Lookup {
        fn ai_policy(&self, provider: &str) -> Option<&'static SourcePolicy> {
            matches!(provider, "garmin" | "strava").then_some(&SourcePolicy::ALLOW_ALL)
        }

        fn transport_policy(&self, provider: &str) -> Option<TransportPolicy> {
            matches!(provider, "garmin" | "strava" | "intervals_icu")
                .then_some(TransportPolicy::AnyTransport)
        }
    }

    /// What each relay serves of a run a Garmin watch recorded, beside what
    /// no Garmin recorded and what a non-relay serves (carnet#1953).
    fn relayed_recordings() -> Value {
        json!([
            {"id": "1", "provider": "intervals_icu", "device_name": "Garmin Forerunner 965"},
            {"id": "2", "provider": "strava", "device_name": "Garmin Forerunner 965"},
            {"id": "3", "provider": "sciotte", "source": "trainingpeaks", "device_name": "Garmin Edge 840"},
            {"id": "4", "provider": "sciotte", "source": "strava", "device_name": "Garmin fenix 8"},
            {"id": "5", "provider": "strava", "device_name": "Wahoo ELEMNT ROAM"},
            {"id": "6", "provider": "wahoo", "device_name": "Garmin Forerunner 965"},
            {"id": "7", "provider": "intervals_icu"}
        ])
    }

    fn json_ids(payload: &Value) -> Vec<&str> {
        payload.as_array().map_or_default(|items| {
            items
                .iter()
                .filter_map(|item| item["id"].as_str())
                .collect()
        })
    }

    #[test]
    fn a_garmin_watchs_recording_any_relay_serves_waits_for_the_garmin_consent() {
        let garmin = BTreeSet::from(["garmin".to_owned()]);
        let withheld = WithConsent {
            terms: &Lookup,
            withheld: &garmin,
        };
        let mut payload = relayed_recordings();
        let outcome = filter_json(&withheld, &mut payload, MODEL);
        assert_eq!(
            json_ids(&payload),
            vec!["5", "6", "7"],
            "bug: a Garmin watch's recording reached a model through a relay without the Garmin consent"
        );
        assert_eq!(
            outcome.dropped, 4,
            "bug: the four relayed Garmin recordings are not each counted as held back"
        );
        assert_eq!(
            outcome
                .sources
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["garmin"],
            "bug: the note does not name the consent the athlete can give"
        );

        let none = BTreeSet::new();
        let consented = WithConsent {
            terms: &Lookup,
            withheld: &none,
        };
        let mut payload = relayed_recordings();
        assert!(
            filter_json(&consented, &mut payload, MODEL).is_empty(),
            "bug: the Garmin consent given still holds a relayed recording back"
        );
        assert_eq!(
            payload,
            relayed_recordings(),
            "bug: the consent given still withholds"
        );

        let mut shown = relayed_recordings();
        let athletes_own = Exposure {
            to_model: false,
            external: false,
            group_chat: false,
        };
        assert!(
            filter_json(&withheld, &mut shown, athletes_own).is_empty(),
            "bug: a read the athlete sees themselves counts a hold-back"
        );
        assert_eq!(
            shown,
            relayed_recordings(),
            "the device moves only what a model reads: the athlete still sees every recording"
        );
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct Recording {
        id: String,
        name: String,
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_name: Option<String>,
    }

    fn recordings() -> Vec<Recording> {
        let mut payload = relayed_recordings();
        if let Some(items) = payload.as_array_mut() {
            for item in items {
                item["name"] = json!("Run");
            }
        }
        serde_json::from_value(payload).unwrap_or_default()
    }

    #[test]
    fn a_typed_read_holds_back_a_relayed_garmin_recording_until_the_consent() {
        let origin = |r: &Recording| (r.provider.clone(), r.source.clone());
        let ids = |kept: &[Recording]| kept.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        assert_eq!(recordings().len(), 7, "the fixture parses");

        let garmin = BTreeSet::from(["garmin".to_owned()]);
        let withheld = WithConsent {
            terms: &Lookup,
            withheld: &garmin,
        };
        let (kept, tally) = filter_items(&withheld, recordings(), origin, &["name"], MODEL);
        assert_eq!(
            ids(&kept),
            ["5", "6", "7"],
            "bug: a typed read served a relayed Garmin recording without the Garmin consent"
        );
        assert_eq!(
            tally.dropped, 4,
            "bug: the four relayed Garmin recordings are not each counted as held back"
        );
        assert!(
            tally.sources.contains("garmin"),
            "bug: the tally does not name the consent the athlete can give: {:?}",
            tally.sources
        );

        let none = BTreeSet::new();
        let consented = WithConsent {
            terms: &Lookup,
            withheld: &none,
        };
        let (kept, tally) = filter_items(&consented, recordings(), origin, &["name"], MODEL);
        assert_eq!(
            kept.len(),
            7,
            "bug: the Garmin consent given still withholds"
        );
        assert!(
            tally.is_empty(),
            "bug: the Garmin consent given still tallies a hold-back"
        );
    }
}

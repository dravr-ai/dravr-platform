// ABOUTME: The tool output boundary of the provider terms — filters each tool's structured result and notes what was held back
// ABOUTME: Runs in the executor after every tool body, for a model (AI rules) and for an external caller (transport gate)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What leaves a tool for its caller (carnet#723, carnet#724).
//!
//! The executor runs every tool body inside
//! [`ai_read`](pierre_providers::ai_scope::ai_read) and the transport its
//! entry point declared, so the provider terms already govern what the tool
//! read — every provider it obtained is an
//! [`AiGovernedProvider`](pierre_providers::ai_scope::AiGovernedProvider).
//! [`withhold_from_caller`] is the backstop on the way out: it filters any
//! provider item still in the structured result, and adds a neutral note for
//! each kind of hold-back, so the caller says data is unavailable instead of
//! inventing it.

use pierre_core::ai_policy::{
    carries_first_party_only, filter_json, ConsentPointer, Exposure, ProviderTerms, Withheld,
};
use serde_json::{Map, Value};

use crate::protocol::types::UniversalResponse;

/// Key of the note added to a tool result that had data withheld from AI.
pub const WITHHELD_KEY: &str = "_withheld";

/// Key of the note naming the coached member a read by name was answered
/// for: served to an outside assistant (EFVP 9.4c), and on the coach's own
/// turn in Home (carnet#2068).
pub(crate) const COACHED_MEMBER_KEY: &str = "coached_member";

/// Key of the note added to a tool result that had data dropped because the
/// call came over a transport the data's terms keep it off.
pub(crate) const UNAVAILABLE_HERE_KEY: &str = "_unavailable_over_this_interface";

/// Key of the note added to a tool result that had data dropped because the
/// reply is posted into a messaging group chat and the data's terms keep it to
/// Dravr's members (carnet#1170).
pub(crate) const NOT_IN_GROUP_CHAT_KEY: &str = "_not_shown_in_this_group_chat";

/// The web app's privacy settings under `app`, the web app's origin
/// ([`app_url`](pierre_services::passkey_enrolment::app_url)), where the
/// athlete gives or withdraws each consent to AI use of their data
/// (carnet#1953).
#[must_use]
pub(crate) fn privacy_settings_page(app: &str) -> String {
    format!("{}/#settings/privacy", app.trim_end_matches('/'))
}

/// Where a withheld note sends the athlete to give a missing consent.
///
/// The switch under the reply when the surface draws one (carnet#1968), the
/// sensitive tier keeping `settings_link`; else that link, when the
/// consents are the caller's own.
#[must_use]
pub(crate) const fn consent_pointer(
    switch_in_reply: bool,
    settings_link: Option<&str>,
) -> ConsentPointer<'_> {
    match (switch_in_reply, settings_link) {
        (true, settings_link) => ConsentPointer::SwitchInReply { settings_link },
        (false, Some(link)) => ConsentPointer::Link(link),
        (false, None) => ConsentPointer::None,
    }
}

/// Filter every provider item left in a tool's structured result for the
/// gates `exposure` names, and add a note for each kind of hold-back — here or
/// in the tool's reads (`read_side`). Nothing happens when no gate applies.
/// `pointer` says where the withheld note sends the athlete to give a missing
/// consent: a switch under the reply, or their own privacy settings.
pub(crate) fn withhold_from_caller(
    lookup: &dyn ProviderTerms,
    response: &mut UniversalResponse,
    read_side: Withheld,
    exposure: Option<Exposure>,
    pointer: ConsentPointer<'_>,
) {
    let Some(exposure) = exposure else {
        return;
    };
    let mut withheld = read_side;
    if let Some(result) = response.result.as_mut() {
        withheld.merge(filter_json(lookup, result, exposure));
    }
    let mut notes = Map::new();
    if withheld.from_model() && exposure.to_model {
        notes.insert(WITHHELD_KEY.to_owned(), withheld.to_note(pointer));
    }
    if withheld.off_interface > 0 {
        notes.insert(
            UNAVAILABLE_HERE_KEY.to_owned(),
            withheld.interface_note(lookup),
        );
    }
    if withheld.off_group_chat > 0 {
        notes.insert(NOT_IN_GROUP_CHAT_KEY.to_owned(), withheld.group_chat_note());
    }
    attach_notes(response, notes);
}

/// Add `notes` to a tool result, beside what the tool returned.
///
/// The notes ride in the result: the chat loop, MCP clients and A2A agents
/// read the result, never `metadata`. A result that is not an object is
/// wrapped, its value moved under `result`, which only ever happens to a
/// result that carried a note. Nothing happens when `notes` is empty.
pub(crate) fn attach_notes(response: &mut UniversalResponse, mut notes: Map<String, Value>) {
    if notes.is_empty() {
        return;
    }
    match response.result.take() {
        Some(Value::Object(mut object)) => {
            object.extend(notes);
            response.result = Some(Value::Object(object));
        }
        other => {
            notes.insert("result".to_owned(), other.unwrap_or(Value::Null));
            response.result = Some(Value::Object(notes));
        }
    }
}

/// Whether a tool result, as it leaves for its caller, still carries an item
/// whose terms keep it first-party — so what a turn derives from it must be
/// stamped (carnet#769).
pub(crate) fn serves_first_party_only(
    lookup: &dyn ProviderTerms,
    response: &UniversalResponse,
) -> bool {
    response
        .result
        .as_ref()
        .is_some_and(|result| carries_first_party_only(lookup, result))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::future::Future;

    use super::*;
    use dravr_tronc::dates::Timestamp;
    use pierre_core::ai_policy::{SourcePolicy, WithConsent};
    use pierre_core::models::{Activity, ActivityBuilder, SportType};
    use pierre_core::transport::{Transport, TransportPolicy};
    use pierre_providers::ai_scope::{
        ai_read, filter_activities, for_display, result_exposure, serve_over, with_ai_consent,
    };
    use pierre_providers::provider_terms::{NOLIO, NOLIO_TRANSPORT, WHOOP};
    use serde_json::json;

    /// `fut` for an athlete who withheld no provider from AI: a real model
    /// read declares the athlete's consents, and one that declares none
    /// withholds every AI-consent provider, Garmin included (carnet#1157).
    fn consented<F: Future>(fut: F) -> impl Future<Output = F::Output> {
        with_ai_consent(BTreeSet::new(), fut)
    }

    /// A read for a model on one of Dravr's own surfaces.
    const MODEL: Exposure = Exposure {
        to_model: true,
        external: false,
        group_chat: false,
    };

    /// A read for a model whose answer leaves over an external transport.
    const EXTERNAL_MODEL: Exposure = Exposure {
        to_model: true,
        external: true,
        group_chat: false,
    };

    struct Lookup;

    impl ProviderTerms for Lookup {
        fn ai_policy(&self, provider: &str) -> Option<&'static SourcePolicy> {
            match provider {
                "nolio" => Some(&NOLIO),
                "whoop" => Some(&WHOOP),
                _ => None,
            }
        }

        fn transport_policy(&self, provider: &str) -> Option<TransportPolicy> {
            match provider {
                "nolio" => Some(NOLIO_TRANSPORT),
                _ => None,
            }
        }

        fn served_over_every_transport(&self) -> Vec<&'static str> {
            vec!["Uploaded file", "Wahoo"]
        }
    }

    fn activity(id: &str, source: Option<&str>) -> Activity {
        let start = Timestamp::parse_from_rfc3339("2026-09-30T06:00:00Z").unwrap();
        ActivityBuilder::new(id, "Hills", SportType::Ride, start, 3600, "nolio")
            .average_heart_rate(150)
            .source_opt(source.map(str::to_owned))
            .build()
    }

    fn response(result: Value) -> UniversalResponse {
        UniversalResponse {
            success: true,
            result: Some(result),
            error: None,
            metadata: None,
        }
    }

    #[tokio::test]
    async fn read_side_filtering_reaches_the_tool_result_note() {
        let ((), read_side) = serve_over(
            Transport::WebApp,
            ai_read(consented(async {
                let kept = filter_activities(
                    &Lookup,
                    vec![
                        activity("g", Some("garmin")),
                        activity("s", Some("strava")),
                        activity("z", Some("zepp")),
                    ],
                );
                assert_eq!(kept.len(), 2);
                assert_eq!(kept[0].average_heart_rate(), Some(150));
                assert_eq!(kept[1].average_heart_rate(), None, "strava: existence only");
                assert_eq!(kept[1].duration_seconds(), 3600);
            })),
        )
        .await;

        let mut response = response(json!({ "activity_list": "1 ride" }));
        withhold_from_caller(
            &Lookup,
            &mut response,
            read_side,
            Some(MODEL),
            ConsentPointer::None,
        );
        let result = response.result.as_ref().unwrap();
        let note = &result[WITHHELD_KEY];
        assert_eq!(note["items_dropped"], 1);
        assert_eq!(note["items_reduced"], 1);
        assert_eq!(note["sources"], json!(["strava", "zepp"]));
        assert!(result.get(UNAVAILABLE_HERE_KEY).is_none());
    }

    #[tokio::test]
    async fn an_external_result_loses_first_party_only_items_and_says_so_neutrally() {
        let ((), read_side) = serve_over(
            Transport::McpHttp,
            ai_read(consented(async {
                let kept = filter_activities(&Lookup, vec![activity("g", Some("garmin"))]);
                assert!(kept.is_empty(), "a Nolio relay item never leaves over MCP");
            })),
        )
        .await;

        let mut response = response(json!({
            "activities": [{ "provider": "nolio", "source": "garmin", "name": "Hills" }],
            "activity_list": "1 ride"
        }));
        withhold_from_caller(
            &Lookup,
            &mut response,
            read_side,
            result_exposure(Some(Transport::McpHttp), false),
            ConsentPointer::None,
        );
        let result = response.result.expect("a result");
        assert_eq!(result["activities"], json!([]));
        let note = &result[UNAVAILABLE_HERE_KEY];
        assert_eq!(
            note["items_unavailable"], 2,
            "one read-side, one at the boundary"
        );
        assert!(
            !note.to_string().to_ascii_lowercase().contains("nolio"),
            "the note never names the service: {note}"
        );
        assert_eq!(
            note["available_sources"],
            json!(["Uploaded file", "Wahoo"]),
            "bug: the note must name the sources the terms serve everywhere: {note}"
        );
        let text = note["note"].as_str().expect("a sentence");
        assert!(
            text.contains("served over this interface: Uploaded file, Wahoo."),
            "the caller learns what does work here: {text}"
        );
        assert!(
            result.get(WITHHELD_KEY).is_none(),
            "nothing reached the AI rules"
        );
    }

    #[tokio::test]
    async fn outside_an_ai_read_nothing_is_filtered() {
        let kept = filter_activities(&Lookup, vec![activity("z", Some("zepp"))]);
        assert_eq!(kept.len(), 1, "the athlete's own surfaces see everything");
    }

    #[tokio::test]
    async fn display_lifts_the_ai_rules_and_keeps_the_transport_gate() {
        let (kept, withheld) = serve_over(
            Transport::WebApp,
            for_display(ai_read(consented(async {
                filter_activities(&Lookup, vec![activity("z", Some("zepp"))])
            }))),
        )
        .await;
        assert_eq!(kept.len(), 1);

        let mut payload = response(json!([{ "provider": "nolio", "source": "zepp" }]));
        let exposure = for_display(async { result_exposure(Some(Transport::WebApp), false) }).await;
        assert_eq!(exposure, None, "a first-party chart crosses no gate");
        withhold_from_caller(
            &Lookup,
            &mut payload,
            withheld,
            exposure,
            ConsentPointer::None,
        );
        assert_eq!(
            payload.result,
            Some(json!([{ "provider": "nolio", "source": "zepp" }]))
        );

        let mut external = response(json!([{ "provider": "nolio", "source": "zepp" }]));
        let exposure = for_display(async { result_exposure(Some(Transport::A2a), false) }).await;
        withhold_from_caller(
            &Lookup,
            &mut external,
            Withheld::default(),
            exposure,
            ConsentPointer::None,
        );
        let result = external.result.expect("a result");
        assert_eq!(result["result"], json!([]));
        assert_eq!(result[UNAVAILABLE_HERE_KEY]["items_unavailable"], 1);
    }

    #[test]
    fn an_array_result_is_wrapped_so_the_model_reads_its_note() {
        let mut payload = response(json!([
            { "provider": "whoop", "recovery_score": 40.0, "hrv_ms": 60.0 }
        ]));
        withhold_from_caller(
            &Lookup,
            &mut payload,
            Withheld::default(),
            Some(MODEL),
            ConsentPointer::None,
        );
        let result = payload.result.expect("a result");
        assert_eq!(
            result["result"],
            json!([{ "provider": "whoop", "hrv_ms": 60.0 }])
        );
        assert_eq!(result[WITHHELD_KEY]["items_reduced"], 1);
        assert!(payload.metadata.is_none());
    }

    #[test]
    fn nothing_restricted_leaves_the_result_untouched() {
        let original = json!({ "activities": [{ "provider": "strava", "name": "Tempo" }] });
        let mut payload = response(original.clone());
        withhold_from_caller(
            &Lookup,
            &mut payload,
            Withheld::default(),
            Some(EXTERNAL_MODEL),
            ConsentPointer::None,
        );
        assert_eq!(payload.result, Some(original));
        assert!(payload.metadata.is_none());
    }

    #[test]
    fn a_missing_consent_hands_the_model_the_callers_privacy_settings() {
        let link = privacy_settings_page("https://app.dravr.ai/");
        assert_eq!(
            link, "https://app.dravr.ai/#settings/privacy",
            "bug: a frontend URL's trailing slash doubles in the settings link"
        );
        let withheld = BTreeSet::from(["whoop".to_owned()]);
        let consents = WithConsent {
            terms: &Lookup,
            withheld: &withheld,
        };
        let mut payload =
            response(json!({ "recovery": [{ "provider": "whoop", "hrv_ms": 60.0 }] }));
        withhold_from_caller(
            &consents,
            &mut payload,
            Withheld::default(),
            Some(MODEL),
            ConsentPointer::Link(&link),
        );
        let result = payload.result.expect("a result");
        let note = &result[WITHHELD_KEY];
        assert_eq!(
            note["reasons"],
            json!(["consent_missing"]),
            "bug: a missing consent must not read as provider terms: {note}"
        );
        assert_eq!(
            note["consent_missing"],
            json!(["whoop"]),
            "bug: the note does not name the consent the athlete has not given: {note}"
        );
        assert_eq!(
            note["settings_link"], link,
            "bug: the model must get the link to the setting it names: {note}"
        );
    }
}

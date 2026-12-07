// ABOUTME: The AI consents content derived from an athlete's data owes: recorded as it is served, applied when it is read back
// ABOUTME: A withdrawn key keeps every row naming it out of a model's prompt; Garmin never feeds a fact or summary (carnet#1157, #1158)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The consents a derived row owes (carnet#1157, #1158).
//!
//! Whatever a derivation serves of a provider whose AI use the athlete
//! consents to — an item of WHOOP's or Garmin's, a stored row naming them —
//! adds that consent's key to its [`Provenance`](super::Provenance). The row
//! it writes names those keys ([`derived_consent_sources`]). Read back for a
//! model, a row naming a key the athlete has withdrawn, or never gave, is
//! refused ([`admit_consent_sources`]); so is a memory fact or a compaction
//! summary naming a key kept out of the agent's memory
//! ([`KEPT_OUT_OF_AI_MEMORY`]). A row of the agent's memory never reaches an
//! outside client at all, consent or not: it is T3 ([`admit_memory_by_stamp`],
//! carnet#1966). The athlete's own reads cross no gate, so they always see
//! their own rows. The parent module re-exports the public surface.

use std::iter::once;

use dravr_barrage::Tier;
use pierre_core::ai_policy::Withheld;
use pierre_core::constants::oauth_providers::{
    consent_key, is_consent_class, kept_out_of_ai_memory, relayed_recording_consent, NoticeKind,
};
use pierre_core::models::Activity;
use pierre_core::transport::TransportPolicy;

#[cfg(doc)]
use pierre_core::constants::oauth_providers::KEPT_OUT_OF_AI_MEMORY;

use super::{
    admit_derived, current_provenance, exposure, flag, mark_members_only_served,
    names_members_only, record_withheld, serving_external, serving_group_chat, tier_readable,
    withheld_providers, withhold_tier, DISPLAY, FOR_MODEL, PROVENANCE, UNFILTERED,
};

/// Record on the running derivation the AI-consent key covering an item
/// served from `provider` (upstream `source`), if one covers either.
///
/// Not under [`unfiltered`](super::unfiltered), for the reason marking is
/// not: a cache write serves no one.
pub(super) fn note_served_consent(provider: &str, source: Option<&str>) {
    for name in once(provider).chain(source) {
        if let Some(key) = consent_key(&name.to_ascii_lowercase(), NoticeKind::AiConsent) {
            note_consent_key(key);
        }
    }
}

/// Record the AI consent a relayed recording answers to beyond its relay:
/// Garmin's, for a Garmin device's run intervals.icu, Strava or TrainingPeaks
/// served (carnet#1953). What is derived from it then names that consent, and
/// a withdrawal reaches it.
pub(super) fn note_relayed_recording(activity: &Activity) {
    if let Some(key) = relayed_recording_consent(
        activity.provider(),
        activity.source(),
        activity.device_name(),
    ) {
        note_consent_key(key);
    }
}

/// Record `key` on the running derivation, unless it is a consent class
/// (a sensitivity tier is no provider whose data a row was drawn from).
pub(super) fn note_consent_key(key: &str) {
    if is_consent_class(key) || flag(&UNFILTERED) {
        return;
    }
    let _ = PROVENANCE.try_with(|provenance| provenance.note_consent_source(key));
}

/// The AI-consent keys of everything the derivation running here served so
/// far, sorted: what a row it writes names. Empty outside any derivation.
#[must_use]
pub fn derived_consent_sources() -> Vec<String> {
    current_provenance().map_or_else(Vec::new, |provenance| provenance.consent_sources())
}

/// Whether a stored row naming `sources` may be read here, recording them on
/// the running derivation when it is.
///
/// A model's read (or a human coach's, which the athlete's AI consents
/// govern too) refuses a row naming a key the athlete has withdrawn or never
/// given. With `kept_out_applies` — a memory fact or a compaction summary —
/// a model's read also refuses one naming a key kept out of the agent's
/// memory, consent or not. A refusal is tallied like a withheld item. Every
/// other read admits the row, so the athlete always sees their own rows. An
/// admitted row's keys taint whatever is derived from it.
///
/// Whatever reads it, a row naming a key kept to Dravr's members
/// ([`names_members_only`]) is refused while the call feeds a messaging group
/// chat (carnet#1170), and taints the derivation reading it everywhere else.
#[must_use]
pub fn admit_consent_sources(sources: &[String], kept_out_applies: bool) -> bool {
    if sources.is_empty() {
        return true;
    }
    if names_members_only(sources) {
        if serving_group_chat() && !flag(&UNFILTERED) {
            record_withheld(Withheld {
                off_group_chat: 1,
                ..Withheld::default()
            });
            return false;
        }
        mark_members_only_served();
    }
    if let Some(refused) = refused_key(sources, kept_out_applies) {
        // A key the athlete withheld waits for their consent; any other was
        // refused because its terms keep it out of the agent's memory.
        record_withheld(if withheld_providers().contains(&refused) {
            Withheld::for_missing_consent(&refused)
        } else {
            Withheld::by_terms_of(&refused)
        });
        return false;
    }
    for key in sources {
        note_consent_key(key);
    }
    true
}

/// The first of `sources` a read made now must refuse, if any.
fn refused_key(sources: &[String], kept_out_applies: bool) -> Option<String> {
    if !exposure().is_some_and(|gate| gate.to_model) {
        return None;
    }
    let withheld = withheld_providers();
    let model_read = flag(&FOR_MODEL) && !flag(&DISPLAY);
    sources
        .iter()
        .map(|key| key.to_ascii_lowercase())
        .find(|key| {
            withheld.contains(key) || (kept_out_applies && model_read && kept_out_of_ai_memory(key))
        })
}

/// Keep only the stored rows whose consent sources [`admit_consent_sources`]
/// admits here.
pub fn retain_consented<T>(
    items: &mut Vec<T>,
    sources: impl Fn(&T) -> &[String],
    kept_out_applies: bool,
) {
    items.retain(|item| admit_consent_sources(sources(item), kept_out_applies));
}

/// Whether a row of the agent's memory — a fact, a playbook — stamped
/// `policy` and naming `sources` may be read here.
///
/// The agent's memory is T3: an outside client (MCP, A2A, an API key) never
/// reads it, `sensitive_t3` given or not ([`memory_withheld_outside`];
/// JF 2026-11-25, carnet#1966), so over an external transport every row is
/// refused, before its consents or its stamp are asked, and tallied as data
/// not served over this interface. Anywhere else its consents come first
/// ([`admit_consent_sources`], kept-out keys included), then its transport
/// stamp ([`admit_derived`]).
///
/// The gate a dossier hands its fact reads, and every prompt's memory read.
/// It is not the athlete's tier consent: Dravr's own agent reads the memory
/// only under `sensitive_t3`, which `pierre_services::memory_tier::MemoryReach`
/// asks after it (carnet#1544).
#[must_use]
pub fn admit_memory_by_stamp(policy: TransportPolicy, sources: &[String]) -> bool {
    if memory_withheld_outside() {
        withhold_tier(Tier::T3);
        return false;
    }
    admit_consent_sources(sources, true) && admit_derived(policy)
}

/// Whether the agent's memory is kept from the read made now.
///
/// It is when the read is served to an outside client, which never reads T3
/// by the one tier rule ([`tier_readable`]): no step-up grant opens T3
/// (carnet#1544 slice 4b).
///
/// For a caller that decides from the memory rather than reading it — whether
/// the athlete's pillar walk still owes a topic — and must not take memory
/// it cannot read for memory that is absent. Nothing is tallied.
#[must_use]
pub fn memory_withheld_outside() -> bool {
    serving_external() && !tier_readable(Tier::T3)
}

/// Keep only the rows of the agent's memory [`admit_memory_by_stamp`] admits here;
/// the tier consent is `MemoryReach::retain_memory`'s, asked after it.
pub fn retain_memory_by_stamp<T>(
    items: &mut Vec<T>,
    policy: impl Fn(&T) -> TransportPolicy,
    sources: impl Fn(&T) -> &[String],
) {
    items.retain(|item| admit_memory_by_stamp(policy(item), sources(item)));
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use pierre_core::constants::oauth_providers::SENSITIVE_T3;
    use pierre_core::transport::Transport;

    use super::*;
    use crate::ai_scope::{
        for_display, for_model, serve_over, tallied, tracking, with_ai_consent, Provenance,
    };

    fn keys(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|key| (*key).to_owned()).collect()
    }

    fn consented_to_all() -> BTreeSet<String> {
        BTreeSet::new()
    }

    // carnet#1157: a row naming a withdrawn key never reaches a model, while
    // the athlete's own read of it is untouched.
    #[tokio::test]
    async fn a_withdrawn_key_keeps_its_rows_from_a_model_only() {
        let garmin = keys(&["garmin"]);
        let withdrawn = BTreeSet::from(["garmin".to_owned()]);
        let model_reads = for_model(with_ai_consent(withdrawn.clone(), async {
            admit_consent_sources(&garmin, false)
        }))
        .await;
        assert!(!model_reads, "a model never reads a withdrawn key's row");
        let athlete_reads =
            with_ai_consent(withdrawn, async { admit_consent_sources(&garmin, false) }).await;
        assert!(athlete_reads, "the athlete's own read is never gated");
    }

    // carnet#1157: the rule is the consent's, whichever provider it covers.
    #[tokio::test]
    async fn a_withdrawn_whoop_key_is_refused_like_garmin() {
        let withdrawn = BTreeSet::from(["whoop".to_owned()]);
        let (whoop, strava_only) = for_model(with_ai_consent(withdrawn, async {
            (
                admit_consent_sources(&keys(&["whoop"]), false),
                admit_consent_sources(&[], false),
            )
        }))
        .await;
        assert!(
            !whoop,
            "a WHOOP-stamped row stays out once WHOOP is withdrawn"
        );
        assert!(strava_only, "a row naming no consent is always read");
    }

    // carnet#1158: a fact or summary naming Garmin stays out of a model's
    // prompt even while the athlete consents; history rows do not.
    #[tokio::test]
    async fn a_kept_out_key_keeps_memory_from_a_model_even_with_consent() {
        let garmin = keys(&["garmin"]);
        let (memory, history) = for_model(with_ai_consent(consented_to_all(), async {
            (
                admit_consent_sources(&garmin, true),
                admit_consent_sources(&garmin, false),
            )
        }))
        .await;
        assert!(!memory, "no model reads a Garmin-derived fact or summary");
        assert!(history, "a consented Garmin history row is replayed");
        let displayed = for_model(for_display(with_ai_consent(consented_to_all(), async {
            admit_consent_sources(&garmin, true)
        })))
        .await;
        assert!(displayed, "output the athlete sees is not a model's read");
    }

    // An admitted row's keys taint what is derived from it, so a reply
    // drawn from a Garmin history row names Garmin in turn.
    #[tokio::test]
    async fn an_admitted_row_taints_the_derivation_reading_it() {
        let turn = Provenance::new();
        let admitted = tracking(
            turn.clone(),
            for_model(with_ai_consent(consented_to_all(), async {
                admit_consent_sources(&keys(&["garmin"]), false)
            })),
        )
        .await;
        assert!(admitted);
        assert_eq!(turn.consent_sources(), keys(&["garmin"]));
    }

    // carnet#1170: a row derived from Garmin never feeds a group-chat post,
    // and taints a derivation everywhere else; a row naming WHOOP alone is
    // read in a group chat like any other.
    #[cfg(any(feature = "provider-garmin", feature = "provider-sciotte"))]
    #[tokio::test]
    async fn a_garmin_derived_row_stays_out_of_a_group_chat_only() {
        use crate::ai_scope::for_group_chat;

        let garmin = keys(&["garmin"]);
        let in_group = for_group_chat(
            true,
            for_model(with_ai_consent(consented_to_all(), async {
                (
                    admit_consent_sources(&garmin, false),
                    admit_consent_sources(&keys(&["whoop"]), false),
                )
            })),
        )
        .await;
        assert_eq!(
            in_group,
            (false, true),
            "bug: only the Garmin row is refused"
        );

        let turn = Provenance::new();
        let in_dm = tracking(
            turn.clone(),
            for_model(with_ai_consent(consented_to_all(), async {
                admit_consent_sources(&garmin, false)
            })),
        )
        .await;
        assert!(in_dm, "the member's own direct message reads it");
        assert!(
            turn.members_only(),
            "bug: what is derived from it may not be posted into a group chat"
        );
    }

    /// What a model read of `activities` in the web app serves under the
    /// athlete's `withheld` consents, and the AI consents what is derived from
    /// it names. The web app is Dravr's own surface: a read with no declared
    /// transport would drop Strava's first-party-only data before any consent
    /// is asked.
    async fn served_under(
        withheld: BTreeSet<String>,
        activities: Vec<Activity>,
    ) -> (usize, Vec<String>) {
        use crate::ai_scope::{filter_activities, serve_over};
        use crate::registry::global_registry;
        use pierre_core::transport::Transport;

        let turn = Provenance::new();
        let served = tracking(
            turn.clone(),
            serve_over(
                Transport::WebApp,
                for_model(with_ai_consent(withheld, async {
                    filter_activities(global_registry().as_ref(), activities)
                })),
            ),
        )
        .await;
        (served.len(), turn.consent_sources())
    }

    fn run(provider: &str, source: Option<&str>, device: &str) -> Activity {
        use dravr_tronc::dates::Timestamp;
        use pierre_core::models::{ActivityBuilder, SportType};

        let start = Timestamp::parse_from_rfc3339("2026-11-30T14:00:00Z").unwrap();
        let builder = ActivityBuilder::new("run", "Run", SportType::Run, start, 3360, provider)
            .device_name(device);
        match source {
            Some(source) => builder.source(source).build(),
            None => builder.build(),
        }
    }

    #[tokio::test]
    async fn a_relayed_garmin_recording_waits_for_the_garmin_consent_and_is_recorded_under_it() {
        let garmin_withheld = || BTreeSet::from(["garmin".to_owned()]);
        for (provider, source) in [
            ("intervals_icu", None),
            ("strava", None),
            ("sciotte", Some("strava")),
            ("sciotte", Some("trainingpeaks")),
        ] {
            assert_eq!(
                served_under(consented_to_all(), vec![run(provider, source, "Garmin Forerunner 965")])
                    .await,
                (1, keys(&["garmin"])),
                "bug: a Garmin recording {provider}/{source:?} relayed is served under no Garmin consent"
            );
            assert_eq!(
                served_under(garmin_withheld(), vec![run(provider, source, "Garmin Forerunner 965")])
                    .await
                    .0,
                0,
                "bug: a Garmin recording {provider}/{source:?} relayed reaches a model without Garmin's consent"
            );
            assert_eq!(
                served_under(
                    garmin_withheld(),
                    vec![run(provider, source, "Wahoo ELEMNT ROAM")]
                )
                .await,
                (1, Vec::new()),
                "another device's recording owes Garmin nothing"
            );
        }
    }

    /// A session read stamps the service it read as each item's `source`, so
    /// the Strava and TrainingPeaks reads are relays of Garmin recordings and
    /// Garmin's own read and COROS's are not (carnet#1953).
    #[cfg(feature = "provider-sciotte")]
    #[test]
    fn the_strava_and_trainingpeaks_reads_relay_garmin_recordings() {
        use crate::sciotte_provider::SciotteTarget;

        let read_through = |target: SciotteTarget| {
            let recording = run(
                "sciotte",
                Some(target.service_provider_name()),
                "Garmin fenix 8",
            );
            relayed_recording_consent(
                recording.provider(),
                recording.source(),
                recording.device_name(),
            )
        };
        assert_eq!(
            read_through(SciotteTarget::Strava),
            Some("garmin"),
            "bug: a Garmin recording the Strava read relays owes Garmin no consent"
        );
        assert_eq!(
            read_through(SciotteTarget::TrainingPeaks),
            Some("garmin"),
            "bug: a Garmin recording the TrainingPeaks read relays owes Garmin no consent"
        );
        assert_eq!(
            read_through(SciotteTarget::Garmin),
            None,
            "Garmin's own read is no relay"
        );
        assert_eq!(
            read_through(SciotteTarget::Coros),
            None,
            "COROS records on its own watches"
        );
    }

    // carnet#1966: the agent's memory is T3 and never reaches an outside
    // client, sensitive_t3 given or not; each refused row is tallied as data
    // not served over this interface.
    #[tokio::test]
    async fn an_outside_client_never_reads_the_agents_memory_even_under_sensitive_t3() {
        for transport in [Transport::McpHttp, Transport::A2a, Transport::ApiKey] {
            let ((admitted, withheld_outside), tally) = serve_over(
                transport,
                for_model(with_ai_consent(consented_to_all(), async {
                    tallied(async {
                        (
                            admit_memory_by_stamp(TransportPolicy::AnyTransport, &[]),
                            memory_withheld_outside(),
                        )
                    })
                    .await
                })),
            )
            .await;
            assert!(
                !admitted,
                "bug: an unstamped fact reached an outside client ({transport:?})"
            );
            assert!(
                withheld_outside,
                "bug: the memory reads as readable outside ({transport:?})"
            );
            assert_eq!(
                (tally.off_interface, tally.off_interface_tier, tally.dropped),
                (1, 1, 0),
                "bug: one refused row, tallied as the interface's ceiling ({transport:?}): {tally:?}"
            );
        }
    }

    // Dravr's own agent keeps its memory without the tier consent (E3): the
    // T3 rule is the outside client's alone, so a first-party read whose
    // athlete never gave sensitive_t3 still reads every fact.
    #[tokio::test]
    async fn dravrs_own_agent_reads_its_memory_without_sensitive_t3() {
        let t3_withheld = BTreeSet::from([SENSITIVE_T3.to_owned()]);
        let mut facts = vec![
            (TransportPolicy::AnyTransport, keys(&[])),
            (TransportPolicy::FirstPartyOnly, keys(&[])),
        ];
        let withheld_outside = serve_over(
            Transport::WebApp,
            for_model(with_ai_consent(t3_withheld, async {
                retain_memory_by_stamp(&mut facts, |fact| fact.0, |fact| &fact.1);
                memory_withheld_outside()
            })),
        )
        .await;
        assert_eq!(
            facts.len(),
            2,
            "bug: the first-party agent lost its memory without sensitive_t3"
        );
        assert!(
            !withheld_outside,
            "bug: Dravr's own surface read as an outside client"
        );
    }

    #[tokio::test]
    async fn a_served_garmin_item_is_recorded_under_the_garmin_key() {
        let turn = Provenance::new();
        tracking(turn.clone(), async {
            note_served_consent("garmin", None);
            note_served_consent("sciotte", Some("sciotte_garmin"));
            note_served_consent("strava", None);
            note_served_consent("intervals", Some("strava"));
        })
        .await;
        assert_eq!(
            turn.consent_sources(),
            keys(&["garmin"]),
            "the API and the sign-in capture are both Garmin; Strava owes no consent"
        );
        assert!(
            derived_consent_sources().is_empty(),
            "no derivation runs here"
        );
    }
}

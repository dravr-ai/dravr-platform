// ABOUTME: Intervals.icu activity provenance — the service or device that recorded an activity, named as Dravr names providers
// ABOUTME: Pure mapping of intervals.icu's `source` and `device_name`; AI policies and the Garmin attribution attach to it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Intervals.icu activity provenance
//!
//! intervals.icu relays activities other services recorded (Garmin Connect,
//! Strava, COROS, …) beside the ones the athlete uploads or enters. A
//! provider's terms bind its data whichever service relays it, so the
//! activity keeps its origin under the name the provider registry uses.
//!
//! intervals.icu's API terms (effective 2025-10-23) also bind data a Garmin
//! device recorded, however it reached intervals.icu, and identify it by the
//! activity's `device_name` containing "garmin": a FIT file the athlete
//! uploaded from a Garmin watch is Garmin-sourced, and is shown with the
//! Garmin attribution (carnet#521).

use pierre_core::constants::oauth_providers::{garmin_device, GARMIN};

/// The service or device that recorded an activity, named as Dravr names
/// providers, or `None` when nothing but the athlete stands behind it.
///
/// `raw` is intervals.icu's `source`. A relayed activity keeps the service
/// that relayed it, under the provider registry's name (`GARMIN_CONNECT` is
/// `garmin`); an origin Dravr does not know is kept, lowercased, for the
/// relay's policy to judge. An activity the athlete put in directly (an
/// upload, a manual entry, a Dropbox sync) is `garmin` when its
/// `device_name` names a Garmin device, and has no upstream otherwise.
pub(crate) fn upstream_source(raw: Option<&str>, device_name: Option<&str>) -> Option<String> {
    let raw = raw.map_or_default(str::trim);
    match raw.to_ascii_uppercase().as_str() {
        "" | "UPLOAD" | "MANUAL" | "OAUTH_CLIENT" | "DROPBOX" => {
            garmin_device(device_name).then(|| GARMIN.to_owned())
        }
        "GARMIN_CONNECT" | "GARMIN" => Some(GARMIN.to_owned()),
        _ => Some(raw.to_ascii_lowercase()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::constants::oauth_providers::{
        consent_relays, relayed_recording_consent, NoticeKind, INTERVALS_ICU,
    };

    /// This module names a Garmin device's recording `garmin`, so the Garmin
    /// AI consent must list intervals.icu as a relay: an athlete connected to
    /// it alone is then asked that consent (carnet#1953).
    #[test]
    fn intervals_is_a_relay_the_garmin_ai_consent_reaches() {
        assert!(
            consent_relays(GARMIN, NoticeKind::AiConsent).contains(&INTERVALS_ICU),
            "bug: intervals.icu relays Garmin recordings, yet its athletes are never asked Garmin's AI consent"
        );
        assert_eq!(
            relayed_recording_consent(INTERVALS_ICU, Some("coros"), Some("Garmin Edge 840")),
            Some(GARMIN),
            "a Garmin recording a relayed service passed on still answers to Garmin's consent"
        );
    }

    #[test]
    fn a_relayed_activity_keeps_the_service_that_recorded_it() {
        assert_eq!(
            upstream_source(Some("GARMIN_CONNECT"), None).as_deref(),
            Some("garmin")
        );
        assert_eq!(
            upstream_source(Some("STRAVA"), None).as_deref(),
            Some("strava")
        );
        assert_eq!(
            upstream_source(Some("COROS"), Some("Garmin Edge 840")).as_deref(),
            Some("coros"),
            "a relaying service keeps its own terms"
        );
    }

    #[test]
    fn an_activity_the_athlete_put_in_directly_has_no_upstream() {
        for direct in [
            Some("UPLOAD"),
            Some("MANUAL"),
            Some("OAUTH_CLIENT"),
            Some(" "),
            None,
        ] {
            assert_eq!(upstream_source(direct, None), None, "{direct:?}");
            assert_eq!(
                upstream_source(direct, Some("Wahoo ELEMNT BOLT")),
                None,
                "{direct:?}"
            );
        }
    }

    #[test]
    fn a_direct_activity_a_garmin_device_recorded_is_garmin_sourced() {
        for direct in [Some("UPLOAD"), Some("DROPBOX"), None] {
            assert_eq!(
                upstream_source(direct, Some("Garmin Forerunner 965")).as_deref(),
                Some("garmin"),
                "{direct:?}"
            );
        }
        assert_eq!(
            upstream_source(Some("MANUAL"), Some("GARMIN EDGE 1050")).as_deref(),
            Some("garmin")
        );
    }
}

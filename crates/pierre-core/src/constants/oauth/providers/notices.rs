// ABOUTME: The notices and consents a provider asks of an account: terms exposure, AI use, transfer, and the consent classes
// ABOUTME: One table (PROVIDER_NOTICES) with whether a connect requires or only offers each; the keys consents are recorded under
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Provider notices and consents ([`PROVIDER_NOTICES`]): what each asks of
//! an account, whether a connect waits for it, and the key its answer is
//! recorded under.

use super::{
    garmin_device, GARMIN, INTERVALS_ICU, MIRROR_PAIRS, SCIOTTE, SCIOTTE_COROS, SCIOTTE_GARMIN,
    SCIOTTE_TRAININGPEAKS, STRAVA, TRAININGPEAKS, WHOOP,
};

/// Which accounts a provider's notice is asked of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeAudience {
    /// Every account that connects the provider, whatever its feature flags:
    /// the provider's own terms bind every connection, so no admin switch
    /// can waive the notice.
    EveryAccount,
    /// Only the accounts the `provider_exposure_notice` feature flag arms,
    /// per tenant or per user; an account the flag leaves off is never asked.
    FlagArmedAccounts,
}

/// Whether a connect waits for a notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtConnect {
    /// The connect is refused until the account accepts the notice.
    Required,
    /// The connect offers the notice as a box the athlete may leave unticked:
    /// the connect goes through either way, and the athlete gives or
    /// withdraws it later in Privacy & Data (JF 2026-11-23, carnet#1157).
    Offered,
}

/// A notice a provider asks the account to accept, by the key its acceptance
/// is recorded under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderNotice {
    /// The key the acceptance is recorded under: the backend the notice
    /// guards, a consent class, or a consent of its own
    /// ([`GARMIN_WORKOUT_TRANSFER`]).
    pub backend: &'static str,
    /// The backends the notice is about: a connect to one offers or requires
    /// it ([`AtConnect`]), and its consent stands for every one of them. A
    /// consent class covers none.
    pub covers: &'static [&'static str],
    /// The services that relay a recording of the provider this notice is
    /// about under their own name: a Garmin watch's run reaching Dravr through
    /// intervals.icu, Strava or TrainingPeaks (carnet#1953). Each is named as
    /// the relay of an item it serves ([`relayed_recording_consent`]). The
    /// consent reaches those recordings as it reaches the provider's own data,
    /// and an account connected to one of these services is asked it with no
    /// connection to a backend the notice covers. A connect to one of them,
    /// through its own backend or its session-read mirror, offers it as the
    /// notice's [`AtConnect`] says ([`offered_at_connect`]). Empty for every
    /// other notice.
    pub relayed_by: &'static [&'static str],
    /// Whether a connect to a covered backend waits for it.
    pub at_connect: AtConnect,
    /// The notice's dated version; an acceptance of any other version is no
    /// acceptance of this one.
    pub version: &'static str,
    /// Which accounts are asked for it.
    pub audience: NoticeAudience,
    /// What accepting it gives Dravr, and so whether it can be withdrawn.
    pub kind: NoticeKind,
}

/// What accepting a provider's notice gives Dravr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// An acknowledgement of a risk the provider's terms of use create. It
    /// gates the connect and nothing after it, so there is nothing to
    /// withdraw: a disconnect ends the exposure.
    TermsExposure,
    /// Consent to hand the provider's data — or, for a consent class
    /// ([`CONSENT_CLASSES`]), every record of its tier — to an AI model,
    /// which the athlete can withdraw at any time, as simply as it was given.
    /// While it is not given, or once it is withdrawn, no model reads that
    /// data; the athlete still sees what is stored and the connection stays
    /// live.
    AiConsent,
    /// Consent to send the athlete's data to the provider, which the provider's
    /// terms require before the first transfer (Garmin Connect Developer
    /// Program Agreement §4.5, carnet#1390) and which the athlete can withdraw
    /// at any time. It withholds no read: while it is not given, Dravr writes
    /// nothing to the provider.
    TransferConsent,
}

impl ProviderNotice {
    /// Whether the account can withdraw its acceptance once given: a consent
    /// to AI use or to a transfer can be; a terms-of-use exposure cannot.
    #[must_use]
    pub const fn withdrawable(&self) -> bool {
        matches!(
            self.kind,
            NoticeKind::AiConsent | NoticeKind::TransferConsent
        )
    }

    /// Whether this notice covers `backend` ([`Self::covers`]).
    #[must_use]
    pub fn covers(&self, backend: &str) -> bool {
        self.covers.contains(&backend)
    }

    /// Whether a connect to `backend` connects a service this notice names as
    /// a relay of its provider's recordings ([`Self::relayed_by`]): the
    /// service's own backend, or its session-read mirror ([`MIRROR_PAIRS`]).
    /// Only an AI consent reaches what a relay serves, so no other kind
    /// answers yes.
    fn connects_relay(&self, backend: &str) -> bool {
        self.kind == NoticeKind::AiConsent
            && self.relayed_by.iter().any(|service| {
                *service == backend
                    || MIRROR_PAIRS
                        .iter()
                        .any(|(facing, mirror)| facing == service && *mirror == backend)
            })
    }
}

/// Every notice a provider requires the account to accept before connecting,
/// by the backend it guards.
///
/// Two kinds of notice share this table and the one acceptance record behind
/// it:
///
/// - **Terms-of-use exposure.** A provider read by signing in with the
///   athlete's own account, against its terms of use, states the risk before
///   the credentials: TrainingPeaks (Terms of Use section 13) and COROS (Terms
///   of Service sections 4 and 7). Asked of the accounts the
///   `provider_exposure_notice` flag arms
///   ([`NoticeAudience::FlagArmedAccounts`]). A [`NoticeKind::TermsExposure`]:
///   nothing to withdraw.
/// - **Owner authorization.** WHOOP's API Terms of Use (section 4, effective
///   2026-10-06) let Dravr store WHOOP Data, compute from it and hand it to
///   the coach only as the data's owner expressly authorizes; the athlete
///   gives that authorization before the WHOOP OAuth flow begins, and health
///   sync keeps no WHOOP record for an account that has not. The terms bind
///   every WHOOP connection, so it is asked of every account
///   ([`NoticeAudience::EveryAccount`]). A [`NoticeKind::AiConsent`]: the
///   athlete withdraws it from the privacy settings or the connection card,
///   after which no model reads WHOOP data and health sync keeps no new WHOOP
///   record until it is given again (carnet#726).
///
/// - **Consent classes.** [`SENSITIVE_T2`] and [`SENSITIVE_T3`] are no
///   provider: each is the athlete's consent to AI use of every record of
///   one sensitivity tier, owl's T2 (labs, clinical records, self-measured
///   glucose) and T3 (cycle tracking, mental and reproductive health),
///   whichever provider or import holds it (J2, 2026-11-12). Neither opens
///   T3 to an outside AI client: the athlete's notes and their agent's
///   memory never go to one, [`SENSITIVE_T3`] given or not (JF 2026-11-25,
///   carnet#1966, closing JF 2026-11-20's path), and T2 reaches one only
///   through a step-up grant opening its stream (carnet#1544 slice 4b), never
///   by the class alone. Dravr's own agent reads the athlete's notes and
///   its memory only under
///   [`SENSITIVE_T3`], and their PAR-Q and injury facts only under
///   [`SENSITIVE_T2`] (JF 2026-11-25, "Gate on tier consent"); the human
///   coach's own screen reads the notes either way. A class guards no
///   connect, since nothing connects under it; it rides this table only so
///   the one AI-consent set withholds it until given, exactly like WHOOP's
///   authorization, and so one
///   acceptance record holds every consent to AI use. Asked of every account
///   ([`NoticeAudience::EveryAccount`]) as a [`NoticeKind::AiConsent`]: given
///   and withdrawn from the privacy settings. No provider descriptor is
///   registered under its key ([`is_consent_class`]); a refusal or a route
///   names it by [`sensitive_display_name`], never by the key.
///
/// - **Garmin.** Garmin's agreement (v9 §15.10) lets its data reach an AI
///   model only with the athlete's explicit, withdrawable consent, and §4.5
///   requires a notice and the athlete's express consent before any of their
///   data is sent to Garmin. [`GARMIN`] is the AI consent, a
///   [`NoticeKind::AiConsent`] covering the official API and the sign-in
///   capture alike (JF 2026-11-23): Garmin items carry `garmin` as their
///   provider or source either way, and a read checked by backend name maps
///   the capture to the same key ([`consent_key`]). [`GARMIN_WORKOUT_TRANSFER`]
///   is the transfer consent, a [`NoticeKind::TransferConsent`] gating every
///   workout Dravr writes to the Garmin Connect calendar (carnet#1390). Both
///   are [`AtConnect::Offered`]: the connect shows them as two unticked boxes
///   and goes through whatever the athlete ticks. The AI consent also reaches
///   a Garmin device's recording that intervals.icu, Strava or TrainingPeaks
///   relays under its own name ([`ProviderNotice::relayed_by`], Phil
///   2026-12-02, carnet#1953): a model reads it only once the consent is
///   given, an account connected to one of them is asked it in Privacy &
///   Data, and a connect to one of them offers it alone, as one unticked box.
///
/// A connect to a backend an [`AtConnect::Required`] notice covers — a
/// credential login or the start of an OAuth flow — is refused until an
/// account asked for the notice accepts its current version; the web and
/// mobile connect surfaces and the hosted pages show it. An account that
/// accepted a version connects again without being asked. Bump a provider's
/// version whenever its notice text changes on any
/// surface or in any locale, so every account is asked again.
pub const PROVIDER_NOTICES: [ProviderNotice; 7] = [
    ProviderNotice {
        backend: SCIOTTE_TRAININGPEAKS,
        covers: &[SCIOTTE_TRAININGPEAKS],
        relayed_by: &[],
        at_connect: AtConnect::Required,
        version: "2026-09-24",
        audience: NoticeAudience::FlagArmedAccounts,
        kind: NoticeKind::TermsExposure,
    },
    ProviderNotice {
        backend: SCIOTTE_COROS,
        covers: &[SCIOTTE_COROS],
        relayed_by: &[],
        at_connect: AtConnect::Required,
        version: "2026-09-24",
        audience: NoticeAudience::FlagArmedAccounts,
        kind: NoticeKind::TermsExposure,
    },
    ProviderNotice {
        backend: WHOOP,
        covers: &[WHOOP],
        relayed_by: &[],
        at_connect: AtConnect::Required,
        version: "2026-09-25",
        audience: NoticeAudience::EveryAccount,
        kind: NoticeKind::AiConsent,
    },
    ProviderNotice {
        backend: SENSITIVE_T2,
        covers: &[],
        relayed_by: &[],
        at_connect: AtConnect::Required,
        version: "2026-11-20",
        audience: NoticeAudience::EveryAccount,
        kind: NoticeKind::AiConsent,
    },
    ProviderNotice {
        backend: SENSITIVE_T3,
        covers: &[],
        relayed_by: &[],
        at_connect: AtConnect::Required,
        version: "2026-11-20",
        audience: NoticeAudience::EveryAccount,
        kind: NoticeKind::AiConsent,
    },
    ProviderNotice {
        backend: GARMIN,
        covers: &[GARMIN, SCIOTTE_GARMIN],
        relayed_by: &[INTERVALS_ICU, STRAVA, TRAININGPEAKS],
        at_connect: AtConnect::Offered,
        version: "2026-11-23",
        audience: NoticeAudience::EveryAccount,
        kind: NoticeKind::AiConsent,
    },
    ProviderNotice {
        backend: GARMIN_WORKOUT_TRANSFER,
        covers: &[GARMIN, SCIOTTE_GARMIN],
        relayed_by: &[],
        at_connect: AtConnect::Offered,
        version: "2026-11-23",
        audience: NoticeAudience::EveryAccount,
        kind: NoticeKind::TransferConsent,
    },
];

/// The key of the athlete's consent to Dravr sending their workouts to the
/// Garmin Connect calendar through Garmin's Training API (carnet#1390).
///
/// No provider is registered under it: it is a consent of its own, recorded
/// as a row of `provider_terms_consents`, offered at the Garmin connect and
/// given or withdrawn in Privacy & Data ([`PROVIDER_NOTICES`]).
pub const GARMIN_WORKOUT_TRANSFER: &str = "garmin_workout_transfer";

/// Garmin's privacy policy, which the transfer notice links to (Garmin's
/// agreement §4.5 requires the link beside the notice).
pub const GARMIN_PRIVACY_URL: &str = "https://www.garmin.com/privacy/connect";

/// The key the `kind` consent covering `backend` is recorded under, or `None`
/// when no such consent covers it.
///
/// A backend checked by name — the sign-in capture's `sciotte_garmin` — and
/// its official API share one consent (JF 2026-11-23); a consent class names
/// itself.
#[must_use]
pub fn consent_key(backend: &str, kind: NoticeKind) -> Option<&'static str> {
    PROVIDER_NOTICES
        .iter()
        .find(|notice| notice.kind == kind && (notice.backend == backend || notice.covers(backend)))
        .map(|notice| notice.backend)
}

/// The services relaying recordings that the `kind` consent covering
/// `backend` reaches ([`ProviderNotice::relayed_by`]). Empty when no such
/// consent covers `backend`, or when none relays its provider's recordings.
#[must_use]
pub fn consent_relays(backend: &str, kind: NoticeKind) -> &'static [&'static str] {
    PROVIDER_NOTICES
        .iter()
        .find(|notice| notice.kind == kind && (notice.backend == backend || notice.covers(backend)))
        .map_or(&[], |notice| notice.relayed_by)
}

/// The service that relayed an item, as [`ProviderNotice::relayed_by`] names
/// it. A session read (`sciotte`) stamps the service it read as the item's
/// `source`, so that service is the relay. Any other provider is its own
/// relay.
fn relay_of<'item>(provider: &'item str, source: Option<&'item str>) -> Option<&'item str> {
    if provider.eq_ignore_ascii_case(SCIOTTE) {
        source
    } else {
        Some(provider)
    }
}

/// The relay listed by `key`'s AI consent that served an item, as the notice spells it.
///
/// The list is [`consent_relays`]. A session read (`sciotte`) is matched by
/// the service it read, its `source`; any other provider by its own name.
/// `None` when no relay that notice lists served it.
#[must_use]
pub fn consent_relay_of(key: &str, provider: &str, source: Option<&str>) -> Option<&'static str> {
    let relay = relay_of(provider, source)?;
    consent_relays(key, NoticeKind::AiConsent)
        .iter()
        .copied()
        .find(|service| service.eq_ignore_ascii_case(relay))
}

/// Whether an item `provider` served from `source` came through a service
/// that relays recordings an AI consent reaches. This is the cheap test a
/// reader runs before it looks at the recording's device.
#[must_use]
pub fn relays_recordings(provider: &str, source: Option<&str>) -> bool {
    relay_of(provider, source).is_some_and(|relay| {
        PROVIDER_NOTICES.iter().any(|notice| {
            notice
                .relayed_by
                .iter()
                .any(|service| service.eq_ignore_ascii_case(relay))
        })
    })
}

/// The AI consent a relayed recording answers to beyond its relay's own,
/// or `None`.
///
/// It is Garmin's ([`GARMIN`]) for a recording whose `device_name` names a
/// Garmin device, served by a service Garmin's notice lists as a relay
/// (carnet#1953). Only Garmin's notice names relays, and a device name is how
/// those relays identify Garmin's recordings. Every other item answers to no
/// such consent. That covers a recording its own provider made, which is keyed
/// by its own name, and one a relay already names Garmin-sourced
/// (`source: garmin`), which answers to the consent through that `source`.
#[must_use]
pub fn relayed_recording_consent(
    provider: &str,
    source: Option<&str>,
    device_name: Option<&str>,
) -> Option<&'static str> {
    if !garmin_device(device_name)
        || source.is_some_and(|source| source.eq_ignore_ascii_case(GARMIN))
    {
        return None;
    }
    consent_relay_of(GARMIN, provider, source).map(|_| GARMIN)
}

/// The notices a connect to `backend` offers as boxes the athlete may leave
/// unticked ([`AtConnect::Offered`]), by key.
///
/// A notice covering `backend` is offered, and so is an AI consent reaching
/// the recordings a service `backend` connects relays: a connect to
/// intervals.icu, Strava or TrainingPeaks, by its API or its sign-in, offers
/// Garmin's AI consent alone (carnet#1953). The consent stays Garmin's: it
/// covers none of those backends ([`consent_key`]).
pub fn offered_at_connect(backend: &str) -> impl Iterator<Item = &'static str> + '_ {
    PROVIDER_NOTICES
        .iter()
        .filter(move |notice| {
            notice.at_connect == AtConnect::Offered
                && (notice.covers(backend) || notice.connects_relay(backend))
        })
        .map(|notice| notice.backend)
}

/// Whether a connect to `backend` offers boxes for another provider's recordings.
///
/// The boxes are about recordings that reach Dravr through `backend`, as a
/// relay, so a surface words them as such.
#[must_use]
pub fn offered_as_relay(backend: &str) -> bool {
    PROVIDER_NOTICES.iter().any(|notice| {
        notice.at_connect == AtConnect::Offered
            && !notice.covers(backend)
            && notice.connects_relay(backend)
    })
}

/// The consent class of the athlete's T2 records.
///
/// Labs, medications, conditions, clinical records and self-measured
/// glucose, whichever provider or import holds them: while it is not given,
/// no model and no human coach reads one ([`PROVIDER_NOTICES`]). Its
/// acceptance is a row of `provider_terms_consents` under this key.
pub const SENSITIVE_T2: &str = "sensitive_t2";

/// The consent class of the athlete's T3 records.
///
/// Cycle tracking, mental, reproductive and substance records, whichever
/// provider or import holds them: while it is not given, no model and no
/// human coach reads one. No outside AI client (MCP, A2A, an API key) reads
/// a T3 record or the athlete's notes and their agent's memory, given or not
/// (JF 2026-11-25, carnet#1966). Dravr's own agent reads the notes and its memory only
/// while it is given (JF 2026-11-25, "Gate on tier consent"); the human
/// coach's own screen reads the notes without it ([`PROVIDER_NOTICES`]). Its
/// acceptance is a row of `provider_terms_consents` under this key.
pub const SENSITIVE_T3: &str = "sensitive_t3";

/// Every consent class [`PROVIDER_NOTICES`] carries.
pub const CONSENT_CLASSES: [&str; 2] = [SENSITIVE_T2, SENSITIVE_T3];

/// Whether `key` names a consent class rather than a provider.
#[must_use]
pub fn is_consent_class(key: &str) -> bool {
    CONSENT_CLASSES.contains(&key)
}

/// The name a refusal and a route give a consent class, in place of its key;
/// `None` for any other key.
#[must_use]
pub fn sensitive_display_name(key: &str) -> Option<&'static str> {
    match key {
        SENSITIVE_T2 => Some("Health records"),
        SENSITIVE_T3 => Some("Intimate health records"),
        _ => None,
    }
}

/// The backends whose notice is a consent to AI use
/// ([`NoticeKind::AiConsent`]): while an account has not given it, or once it
/// withdrew it, no model reads that backend's data.
pub fn ai_consent_backends() -> impl Iterator<Item = &'static str> {
    PROVIDER_NOTICES
        .iter()
        .filter(|notice| notice.kind == NoticeKind::AiConsent)
        .map(|notice| notice.backend)
}

/// The notice `backend` requires, or `None` when the provider asks for none.
#[must_use]
pub fn provider_notice(backend: &str) -> Option<&'static ProviderNotice> {
    PROVIDER_NOTICES
        .iter()
        .find(|notice| notice.backend == backend)
}

/// The current notice version for `backend`, or `None` when the provider
/// asks for no notice.
#[must_use]
pub fn provider_terms_version(backend: &str) -> Option<&'static str> {
    provider_notice(backend).map(|notice| notice.version)
}

#[cfg(test)]
mod tests {
    use super::{
        ai_consent_backends, consent_key, consent_relays, offered_as_relay, offered_at_connect,
        provider_notice, relayed_recording_consent, relays_recordings, AtConnect, NoticeKind,
        ProviderNotice, GARMIN, GARMIN_WORKOUT_TRANSFER, INTERVALS_ICU, PROVIDER_NOTICES, SCIOTTE,
        SCIOTTE_COROS, SCIOTTE_GARMIN, SCIOTTE_TRAININGPEAKS, SENSITIVE_T2, STRAVA, TRAININGPEAKS,
        WHOOP,
    };

    const FORERUNNER: Option<&str> = Some("Garmin Forerunner 965");

    #[test]
    fn the_garmin_ai_consent_reaches_what_intervals_strava_and_trainingpeaks_relay() {
        for backend in [GARMIN, SCIOTTE_GARMIN] {
            assert_eq!(
                consent_relays(backend, NoticeKind::AiConsent),
                [INTERVALS_ICU, STRAVA, TRAININGPEAKS],
                "bug: the Garmin AI consent asked of {backend} names other relays"
            );
            assert!(
                consent_relays(backend, NoticeKind::TransferConsent).is_empty(),
                "a transfer to Garmin needs a Garmin connection, whatever relays its recordings"
            );
        }
        for notice in PROVIDER_NOTICES {
            if notice.backend != GARMIN || notice.kind != NoticeKind::AiConsent {
                assert!(
                    notice.relayed_by.is_empty(),
                    "bug: {} names relays, but relayed recordings are identified by a Garmin device alone",
                    notice.backend
                );
            }
        }
    }

    #[test]
    fn a_garmin_watchs_recording_answers_to_the_garmin_consent_through_any_relay() {
        // (provider, source) as each relay stamps its items: a session read
        // names the service it read as `source`.
        for (provider, source) in [
            (INTERVALS_ICU, None),
            (INTERVALS_ICU, Some(STRAVA)),
            (STRAVA, None),
            (SCIOTTE, Some(STRAVA)),
            (SCIOTTE, Some(TRAININGPEAKS)),
        ] {
            assert!(
                relays_recordings(provider, source),
                "bug: {provider}/{source:?} is not read as a relay of Garmin recordings"
            );
            assert_eq!(
                relayed_recording_consent(provider, source, FORERUNNER),
                Some(GARMIN),
                "bug: a Garmin watch's recording from {provider}/{source:?} reaches a model without Garmin's consent"
            );
            assert_eq!(
                relayed_recording_consent(provider, source, Some("Wahoo ELEMNT ROAM")),
                None,
                "bug: another device's recording from {provider}/{source:?} answers to Garmin's consent"
            );
            assert_eq!(
                relayed_recording_consent(provider, source, None),
                None,
                "a recording naming no device answers to its relay alone"
            );
        }
    }

    #[test]
    fn only_a_relays_garmin_recording_answers_through_its_device() {
        for (provider, source) in [
            (GARMIN, None),
            (SCIOTTE, Some(GARMIN)),
            (INTERVALS_ICU, Some(GARMIN)),
            ("wahoo", None),
            ("coros", None),
            ("upload", None),
            (SCIOTTE, None),
        ] {
            assert_eq!(
                relayed_recording_consent(provider, source, FORERUNNER),
                None,
                "{provider}/{source:?} answers to Garmin's consent by its provider or source, or is no relay"
            );
        }
        assert!(
            !relays_recordings(SCIOTTE, Some(GARMIN)),
            "the Garmin sign-in is Garmin, not a relay"
        );
        assert!(
            !relays_recordings(WHOOP, None),
            "WHOOP relays no recordings"
        );
    }

    #[test]
    fn one_garmin_ai_consent_covers_the_api_and_the_sign_in() {
        for backend in [GARMIN, SCIOTTE_GARMIN] {
            assert_eq!(
                consent_key(backend, NoticeKind::AiConsent),
                Some(GARMIN),
                "bug: {backend} answers to another AI consent than Garmin's"
            );
            assert_eq!(
                consent_key(backend, NoticeKind::TransferConsent),
                Some(GARMIN_WORKOUT_TRANSFER),
                "bug: {backend} answers to another transfer consent than Garmin's"
            );
        }
        assert!(
            ai_consent_backends().any(|key| key == GARMIN),
            "bug: Garmin's AI consent withholds no read"
        );
        assert!(
            !ai_consent_backends().any(|key| key == GARMIN_WORKOUT_TRANSFER),
            "a transfer consent withholds no read"
        );
    }

    #[test]
    fn a_garmin_connect_offers_both_boxes_and_requires_neither() {
        for backend in [GARMIN, SCIOTTE_GARMIN] {
            assert_eq!(
                offered_at_connect(backend).collect::<Vec<_>>(),
                vec![GARMIN, GARMIN_WORKOUT_TRANSFER],
                "bug: a connect to {backend} offers other boxes than Garmin's two"
            );
        }
        for key in [GARMIN, GARMIN_WORKOUT_TRANSFER] {
            let notice = provider_notice(key);
            assert_eq!(
                notice.map(|notice| notice.at_connect),
                Some(AtConnect::Offered),
                "bug: {key} is not a box the connect offers"
            );
            assert!(
                notice.is_some_and(ProviderNotice::withdrawable),
                "bug: {key} cannot be withdrawn"
            );
        }
    }

    #[test]
    fn the_notices_a_connect_waits_for_still_gate_it() {
        for key in [WHOOP, SCIOTTE_TRAININGPEAKS, SCIOTTE_COROS] {
            assert_eq!(
                provider_notice(key).map(|notice| notice.at_connect),
                Some(AtConnect::Required),
                "bug: a connect to {key} no longer waits for its notice"
            );
        }
        for key in [WHOOP, SCIOTTE_COROS] {
            assert_eq!(offered_at_connect(key).count(), 0, "{key} offers no box");
        }
        assert_eq!(
            offered_at_connect(SCIOTTE_TRAININGPEAKS).collect::<Vec<_>>(),
            vec![GARMIN],
            "the TrainingPeaks sign-in offers the Garmin AI box beside the notice it waits for"
        );
        assert_eq!(
            consent_key(SENSITIVE_T2, NoticeKind::AiConsent),
            Some(SENSITIVE_T2),
            "a consent class names itself"
        );
        assert_eq!(
            consent_key("strava", NoticeKind::AiConsent),
            None,
            "bug: Strava asks for an AI consent"
        );
    }

    #[test]
    fn a_relay_connect_offers_the_garmin_ai_box_alone() {
        for backend in [INTERVALS_ICU, STRAVA, SCIOTTE, SCIOTTE_TRAININGPEAKS] {
            assert_eq!(
                offered_at_connect(backend).collect::<Vec<_>>(),
                vec![GARMIN],
                "bug: a connect to {backend} does not offer the Garmin AI box alone"
            );
            assert!(
                offered_as_relay(backend),
                "bug: a connect to {backend} words the box as Garmin's own connect"
            );
        }
        assert_eq!(
            offered_at_connect(STRAVA).collect::<Vec<_>>(),
            offered_at_connect(SCIOTTE).collect::<Vec<_>>(),
            "bug: the picker's Strava card shows the sign-in's boxes but may start the OAuth"
        );
        for backend in [GARMIN, SCIOTTE_GARMIN] {
            assert_eq!(
                offered_at_connect(backend).collect::<Vec<_>>(),
                vec![GARMIN, GARMIN_WORKOUT_TRANSFER],
                "bug: a connect to {backend} lost one of Garmin's two boxes"
            );
        }
        for backend in [GARMIN, SCIOTTE_GARMIN, WHOOP, SCIOTTE_COROS] {
            assert!(
                !offered_as_relay(backend),
                "bug: a connect to {backend} is worded as a relay's"
            );
        }
        assert_eq!(
            consent_key(STRAVA, NoticeKind::AiConsent),
            None,
            "bug: offering the box made Strava's own data answer to Garmin's consent"
        );
    }
}

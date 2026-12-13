// ABOUTME: Catalogue keys of the OAuth consent screen and the refusal pages of its flow
// ABOUTME: One constant per string, each with a positional slot wherever the page fills in a value
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Keys of the OAuth consent flow's server-rendered pages.
//!
//! `pierre-routes-identity` renders them in the reader's language. The
//! outside-Québec and express-consent lines carry legal weight, so a change to
//! their wording in any locale is a change a person reads, not a copy edit.

use std::collections::BTreeSet;

use dravr_barrage::agent_write::{row_schema, writable_streams};

use crate::MessagingStringsRegistry;

/// Key: "Authorize access": the page title and heading. No format placeholders.
pub const KEY_CONSENT_TITLE: &str = "oauth.consent.title";
/// Key: "`{0}` wants to access your Dravr fitness data."
pub const KEY_CONSENT_LEAD: &str = "oauth.consent.lead";
/// Key: "It will return you to `{0}`"
pub const KEY_CONSENT_RETURNS_TO: &str = "oauth.consent.returnsTo";
/// Key: "This will allow it to", above the scopes. No format placeholders.
pub const KEY_CONSENT_SCOPES_TITLE: &str = "oauth.consent.scopesTitle";
/// Key: what `fitness:read` allows. No format placeholders.
pub const KEY_CONSENT_SCOPE_FITNESS_READ: &str = "oauth.consent.scope.fitnessRead";
/// Key: [`KEY_CONSENT_SCOPE_FITNESS_READ`] on a preset grant's screen, without
/// the injuries and activity places a preset never shares. No format placeholders.
pub const KEY_CONSENT_SCOPE_FITNESS_READ_PRESET: &str = "oauth.consent.scope.fitnessReadPreset";
/// Key: what `fitness:write` allows. No format placeholders.
pub const KEY_CONSENT_SCOPE_FITNESS_WRITE: &str = "oauth.consent.scope.fitnessWrite";
/// Key: what `profile:read` allows. No format placeholders.
pub const KEY_CONSENT_SCOPE_PROFILE_READ: &str = "oauth.consent.scope.profileRead";
/// Key: what `profile:write` allows. No format placeholders.
pub const KEY_CONSENT_SCOPE_PROFILE_WRITE: &str = "oauth.consent.scope.profileWrite";
/// Key: what `offline_access` allows. No format placeholders.
pub const KEY_CONSENT_SCOPE_OFFLINE_ACCESS: &str = "oauth.consent.scope.offlineAccess";
/// Key: "Allow access", the approving button. No format placeholders.
pub const KEY_CONSENT_ALLOW: &str = "oauth.consent.allow";
/// Key: "Deny", the button that refuses. No format placeholders.
pub const KEY_CONSENT_DENY: &str = "oauth.consent.deny";
/// Key: "Signed in as `{0}`"
pub const KEY_CONSENT_SIGNED_IN_AS: &str = "oauth.consent.signedInAs";
/// Key: "Use another account". No format placeholders.
pub const KEY_CONSENT_USE_ANOTHER_ACCOUNT: &str = "oauth.consent.useAnotherAccount";
/// Key: that the access can be revoked in settings. No format placeholders.
pub const KEY_CONSENT_REVOKE_ANYTIME: &str = "oauth.consent.revokeAnytime";
/// Key: "Privacy policy". No format placeholders.
pub const KEY_CONSENT_PRIVACY_POLICY: &str = "oauth.consent.privacyPolicy";
/// Key: "Terms". No format placeholders.
pub const KEY_CONSENT_TERMS: &str = "oauth.consent.terms";
/// Key: "Verified: `{0}` by `{1}`", the product and the company behind it
pub const KEY_CONSENT_VERIFIED: &str = "oauth.consent.verified";
/// Key: "Unverified app." No format placeholders.
pub const KEY_CONSENT_UNVERIFIED_TITLE: &str = "oauth.consent.unverifiedTitle";
/// Key: that nobody verified who runs the app. No format placeholders.
pub const KEY_CONSENT_UNVERIFIED_BODY: &str = "oauth.consent.unverifiedBody";
/// Key: the host publishing an unverified app's metadata document, `{0}`
pub const KEY_CONSENT_UNVERIFIED_PUBLISHED_BY: &str = "oauth.consent.unverifiedPublishedBy";
/// Key: that the app returns to a program on this device. No format placeholders.
pub const KEY_CONSENT_UNVERIFIED_LOOPBACK: &str = "oauth.consent.unverifiedLoopback";
/// Key: what data reaches the client `{0}`, and that it is not medical advice
pub const KEY_CONSENT_HEALTH: &str = "oauth.consent.health";
/// Key: [`KEY_CONSENT_HEALTH`] on a preset grant's screen: the data listed
/// below reaches the client `{0}`, and it is not medical advice
pub const KEY_CONSENT_HEALTH_PRESET: &str = "oauth.consent.healthPreset";
/// Key: Law 25 s.8 for a known client: `{0}` is run by `{1}` and processes `{2}`
pub const KEY_CONSENT_OUTSIDE_QUEBEC_KNOWN: &str = "oauth.consent.outsideQuebecKnown";
/// Key: Law 25 s.8 for any other client `{0}`
pub const KEY_CONSENT_OUTSIDE_QUEBEC_UNKNOWN: &str = "oauth.consent.outsideQuebecUnknown";
/// Key: "in the United States", preposition included, which `{2}` above reads
pub const KEY_CONSENT_IN_UNITED_STATES: &str = "oauth.consent.inUnitedStates";
/// Key: Law 25 s.12: choosing the button `{0}` expressly consents to sharing with `{1}`
pub const KEY_CONSENT_EXPRESS: &str = "oauth.consent.express";
/// Key: [`KEY_CONSENT_EXPRESS`] on a preset grant's screen: choosing the
/// button `{0}` expressly consents to sharing the listed data with `{1}`
pub const KEY_CONSENT_EXPRESS_PRESET: &str = "oauth.consent.expressPreset";
/// Key: data from the services `{0}` stays inside Dravr and never reaches `{1}`
pub const KEY_CONSENT_FIRST_PARTY_ONLY: &str = "oauth.consent.firstPartyOnly";
/// Key: "`{0}` and `{1}`", joining the last service to the ones before it
pub const KEY_CONSENT_LIST_PAIR: &str = "oauth.consent.listPair";
/// Key: shown to a human coach who leads an active group: `{0}`, the client,
/// also sees by name the training of the members who allowed their coach's AI
/// tools (carnet#1511)
pub const KEY_CONSENT_ROLE_COACH: &str = "oauth.consent.roleCoach";
/// Key: shown to an admin: `{0}`, the client, is offered every tool, and may
/// act as a user in a support session (carnet#1511)
pub const KEY_CONSENT_ROLE_ADMIN: &str = "oauth.consent.roleAdmin";
/// Key: the Admin access box's label, shown to an admin only (carnet#1511)
pub const KEY_CONSENT_ADMIN_ACCESS_LABEL: &str = "oauth.consent.adminAccessLabel";
/// Key: who sees the Admin access box, that it is asked every time, and where
/// to withdraw it
pub const KEY_CONSENT_ADMIN_ACCESS_HINT: &str = "oauth.consent.adminAccessHint";
/// Key: where admin access goes: `{0}`, the redirect host in bold, or
/// [`KEY_CONSENT_ADMIN_ACCESS_THIS_COMPUTER`]
pub const KEY_CONSENT_ADMIN_ACCESS_GOES_TO: &str = "oauth.consent.adminAccessGoesTo";
/// Key: where admin access goes when the client's metadata document is on
/// another host: `{0}` as above, `{1}` that host in bold
pub const KEY_CONSENT_ADMIN_ACCESS_GOES_TO_TWO_HOSTS: &str =
    "oauth.consent.adminAccessGoesToTwoHosts";
/// Key: what `{0}` reads for a loopback redirect: a program on this device
pub const KEY_CONSENT_ADMIN_ACCESS_THIS_COMPUTER: &str = "oauth.consent.adminAccessThisComputer";

/// Key: above the picker: choose what `{0}`, the client, can read
pub const KEY_CONSENT_GRANT_CHOICE_TITLE: &str = "oauth.consent.grantChoiceTitle";
/// Key: the picker's first choice, preselected: every tool, as today
pub const KEY_CONSENT_GRANT_EVERYTHING: &str = "oauth.consent.grantEverything";
/// Key: what Everything grants, and that it lasts until removed
pub const KEY_CONSENT_GRANT_EVERYTHING_HINT: &str = "oauth.consent.grantEverythingHint";
/// Key: the `training_coach` preset's name
pub const KEY_CONSENT_GRANT_TRAINING_COACH: &str = "oauth.consent.grantTrainingCoach";
/// Key: what `training_coach` reads: `{0}`, the days of data back
pub const KEY_CONSENT_GRANT_TRAINING_COACH_HINT: &str = "oauth.consent.grantTrainingCoachHint";
/// Key: what `training_coach` reads without raw samples: `{0}`, the days
/// of data back
pub const KEY_CONSENT_GRANT_TRAINING_COACH_SUMMARY_HINT: &str =
    "oauth.consent.grantTrainingCoachSummaryHint";
/// Key: the `sleep_coach` preset's name
pub const KEY_CONSENT_GRANT_SLEEP_COACH: &str = "oauth.consent.grantSleepCoach";
/// Key: what `sleep_coach` reads: `{0}`, the days of data back
pub const KEY_CONSENT_GRANT_SLEEP_COACH_HINT: &str = "oauth.consent.grantSleepCoachHint";
/// Key: how long a preset grant lasts: `{0}`, whole days
pub const KEY_CONSENT_GRANT_LASTS_DAYS: &str = "oauth.consent.grantLastsDays";
/// Key: how long a preset grant lasts: `{0}`, hours, under a day
pub const KEY_CONSENT_GRANT_LASTS_HOURS: &str = "oauth.consent.grantLastsHours";
/// Key: above a request's resolved details: `{0}`, the client, asks only for
pub const KEY_CONSENT_GRANT_REQUESTED: &str = "oauth.consent.grantRequested";
/// Key: the client's purpose, quoted: `{0}` the client, `{1}` its words
pub const KEY_CONSENT_GRANT_PURPOSE: &str = "oauth.consent.grantPurpose";
/// Key: above the client's commitments, each quoted: `{0}`, the client
pub const KEY_CONSENT_GRANT_COMMITMENTS: &str = "oauth.consent.grantCommitments";
/// Key: the box beside a preset choice: always allow `{0}`, the client, this
/// preset, renewing it without asking again
pub const KEY_CONSENT_STANDING_POLICY: &str = "oauth.consent.standingPolicy";

// The step-up screen's lines (owl Phase 5, slice 4b), under their own
// `oauth.stepUp.` namespace: the plain consent screen never shows them, so
// they are versioned with the step-up screen's own review digest
// (`STEP_UP_SCREEN_KEYS`), never in `CONSENT_SCREEN_KEYS`, and a remembered
// ordinary grant is not asked again when they change. While the English line
// of any is empty, the step-up screen is not offered and a step-up request is
// refused before sign-in ("step-up is not offered yet").

/// Key: the step-up screen's title: `{0}`, the client, asks for a one-off
/// look that includes health records
pub const KEY_STEP_UP_TITLE: &str = "oauth.stepUp.title";
/// Key: what a one-off grant discloses: health records (T2) among what it
/// reads, read once, then ended. `{0}`, the client
pub const KEY_STEP_UP_T2_DISCLOSURE: &str = "oauth.stepUp.t2Disclosure";
/// Key: the host's own declaration, which Dravr cannot verify: `{0}`, the
/// client, says it handles health records with care
pub const KEY_STEP_UP_HOST: &str = "oauth.stepUp.host";
/// Key: above the streams a one-off question reads: `{0}`, the client, may
/// read these once
pub const KEY_STEP_UP_STREAMS_TITLE: &str = "oauth.stepUp.streamsTitle";
/// Key: the vital signs stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_VITALS: &str = "oauth.stepUp.stream.vitals";
/// Key: the clinical reports stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_REPORTS: &str = "oauth.stepUp.stream.reports";
/// Key: the medications stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_MEDICATIONS: &str = "oauth.stepUp.stream.medications";
/// Key: the conditions stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_CONDITIONS: &str = "oauth.stepUp.stream.conditions";
/// Key: the allergies stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_ALLERGIES: &str = "oauth.stepUp.stream.allergies";
/// Key: the immunizations stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_IMMUNIZATIONS: &str = "oauth.stepUp.stream.immunizations";
/// Key: the procedures stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_PROCEDURES: &str = "oauth.stepUp.stream.procedures";
/// Key: the daily activity stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_ACTIVITY_DAILY: &str = "oauth.stepUp.stream.activityDaily";
/// Key: the workouts stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_WORKOUT: &str = "oauth.stepUp.stream.workout";
/// Key: the training load stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_TRAINING_LOAD: &str = "oauth.stepUp.stream.trainingLoad";
/// Key: the sleep stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_SLEEP: &str = "oauth.stepUp.stream.sleep";
/// Key: the daily heart rate summary stream, on the step-up screen. No
/// placeholders.
pub const KEY_STEP_UP_STREAM_CARDIO_DAILY: &str = "oauth.stepUp.stream.cardioDaily";
/// Key: the body measurements stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_BODY: &str = "oauth.stepUp.stream.body";
/// Key: the fitness estimates stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_FITNESS: &str = "oauth.stepUp.stream.fitness";
/// Key: the daily recovery stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_RECOVERY_DAILY: &str = "oauth.stepUp.stream.recoveryDaily";
/// Key: the profile stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_PROFILE: &str = "oauth.stepUp.stream.profile";
/// Key: the lab results stream, on the step-up screen. No placeholders.
pub const KEY_STEP_UP_STREAM_LABS: &str = "oauth.stepUp.stream.labs";
/// Key: [`KEY_CONSENT_GRANT_LASTS_HOURS`] for a count of one, on the step-up
/// screen: `{0}`, the 1
pub const KEY_STEP_UP_LASTS_HOUR: &str = "oauth.stepUp.lastsHour";
/// Key: [`KEY_CONSENT_GRANT_LASTS_DAYS`] for a count of one, on the step-up
/// screen: `{0}`, the 1
pub const KEY_STEP_UP_LASTS_DAY: &str = "oauth.stepUp.lastsDay";
/// Key: Law 25 s.12 on the step-up screen, in place of
/// [`KEY_CONSENT_EXPRESS_PRESET`]: choosing the button `{0}` expressly
/// consents to sharing with `{1}` the streams `{2}` names, and only those
pub const KEY_STEP_UP_EXPRESS: &str = "oauth.stepUp.express";

/// Key: the hosted sign-in's reason for asking before a step-up: `{0}`, the
/// app, asked for sensitive health data, so the athlete signs in, then
/// confirms with their passkey
pub const KEY_SIGN_IN_STEP_UP_REASON: &str = "oauth.signIn.stepUpReason";

/// The step-up screen's lines that replace a line of the plain screen when
/// the catalogue words them, and leave it in place until then: worded or not,
/// they never switch the step-up off ([`step_up_worded`]).
const STEP_UP_REPLACING_KEYS: [&str; 3] = [
    KEY_STEP_UP_LASTS_HOUR,
    KEY_STEP_UP_LASTS_DAY,
    KEY_STEP_UP_EXPRESS,
];

/// Every line the step-up screen can show beside the requested details': its
/// own review digest covers them, and its test holds every `oauth.stepUp.`
/// key in the catalogue to this list.
///
/// The seven clinical summary labels come first among the stream labels, in
/// this order: the agent-write digest reads [`AGENT_WRITE_SCREEN_KEYS`], then
/// these labels as listed, and every recorded agent-write approval is bound
/// to that sequence, so reordering them asks each of those approvals again.
pub const STEP_UP_SCREEN_KEYS: [&str; 24] = [
    KEY_STEP_UP_TITLE,
    KEY_STEP_UP_T2_DISCLOSURE,
    KEY_STEP_UP_HOST,
    KEY_STEP_UP_STREAMS_TITLE,
    KEY_STEP_UP_STREAM_VITALS,
    KEY_STEP_UP_STREAM_REPORTS,
    KEY_STEP_UP_STREAM_MEDICATIONS,
    KEY_STEP_UP_STREAM_CONDITIONS,
    KEY_STEP_UP_STREAM_ALLERGIES,
    KEY_STEP_UP_STREAM_IMMUNIZATIONS,
    KEY_STEP_UP_STREAM_PROCEDURES,
    KEY_STEP_UP_STREAM_ACTIVITY_DAILY,
    KEY_STEP_UP_STREAM_WORKOUT,
    KEY_STEP_UP_STREAM_TRAINING_LOAD,
    KEY_STEP_UP_STREAM_SLEEP,
    KEY_STEP_UP_STREAM_CARDIO_DAILY,
    KEY_STEP_UP_STREAM_BODY,
    KEY_STEP_UP_STREAM_FITNESS,
    KEY_STEP_UP_STREAM_RECOVERY_DAILY,
    KEY_STEP_UP_STREAM_PROFILE,
    KEY_STEP_UP_STREAM_LABS,
    KEY_STEP_UP_LASTS_HOUR,
    KEY_STEP_UP_LASTS_DAY,
    KEY_STEP_UP_EXPRESS,
];

/// Whether `strings` word every line of the step-up screen in English.
///
/// The one switch of the step-up. The pinned catalogue words them; a catalogue
/// that lost any (a contremaitre sync dropping it) turns the step-up off
/// rather than show an athlete a screen with a line missing: the AS refuses a
/// step-up request and no tool refusal offers one. A line that replaces one of
/// the plain screen's ([`STEP_UP_REPLACING_KEYS`]) is not needed: unworded,
/// the screen shows the line it replaces.
#[must_use]
pub fn step_up_worded(strings: &MessagingStringsRegistry) -> bool {
    STEP_UP_SCREEN_KEYS
        .iter()
        .filter(|key| !STEP_UP_REPLACING_KEYS.contains(key))
        .all(|key| strings.get_exact(key, "en").is_some())
}

// The agent-write section of the consent screen (carnet#1544 slice 4c, owl
// PDPP §4.5): what a client may propose for the athlete to review. Its lines
// are its own review digest's, as the step-up screen's are its; until the
// catalogue words every one in English, an agent-write request is refused
// before sign-in ("agent writes are not offered yet").

/// Key: the write section's title: `{0}`, the client, asks to propose records
/// for the athlete to review
pub const KEY_AGENT_WRITE_TITLE: &str = "oauth.agentWrite.title";
/// Key: above the streams it may propose into: `{0}`, the client
pub const KEY_AGENT_WRITE_PROPOSES: &str = "oauth.agentWrite.proposes";
/// Key: nothing proposed is used until the athlete confirms it. No
/// placeholders.
pub const KEY_AGENT_WRITE_REVIEW: &str = "oauth.agentWrite.review";
/// Key: the daily record cap: `{0}`, the number
pub const KEY_AGENT_WRITE_RATE: &str = "oauth.agentWrite.rate";
/// Key: the hourly request cap beside it: `{0}`, the number
pub const KEY_AGENT_WRITE_RATE_HOURLY: &str = "oauth.agentWrite.rateHourly";
/// Key: when the grant ends: `{0}`, the date
pub const KEY_AGENT_WRITE_UNTIL: &str = "oauth.agentWrite.until";
/// Key: above a stream's proposable fields. No placeholders.
pub const KEY_AGENT_WRITE_FIELDS_TITLE: &str = "oauth.agentWrite.fieldsTitle";

/// The prefix of every stream label key, on the step-up screen and in the
/// agent-write section.
pub const STREAM_LABEL_PREFIX: &str = "oauth.stepUp.stream.";

/// The prefix of every proposable field's label key (`healthFields.soreness`).
///
/// The agent-write section and the athlete's proposals screens read each
/// field by it (carnet#1544, plan §21.14); every field any writable stream
/// proposes has one.
pub const HEALTH_FIELD_PREFIX: &str = "healthFields.";

/// The label key of a proposable `field` (`healthFields.soreness`).
#[must_use]
pub fn health_field_key(field: &str) -> String {
    format!("{HEALTH_FIELD_PREFIX}{field}")
}

/// The label key of every field any writable stream proposes, each once:
/// barrage's row schemas are the one list of what a client may propose.
#[must_use]
pub fn health_field_keys() -> BTreeSet<String> {
    writable_streams()
        .filter_map(row_schema)
        .flat_map(|schema| schema.fields.iter())
        .map(|field| health_field_key(field.name))
        .collect()
}

/// Every line the agent-write section can show beside the stream labels.
///
/// Its review digest covers them, and its test holds every
/// `oauth.agentWrite.` key to this list. The stream labels, the clinical
/// summaries' included, are the step-up screen's ([`STEP_UP_SCREEN_KEYS`]):
/// a one-off question may read those streams.
pub const AGENT_WRITE_SCREEN_KEYS: [&str; 7] = [
    KEY_AGENT_WRITE_TITLE,
    KEY_AGENT_WRITE_PROPOSES,
    KEY_AGENT_WRITE_REVIEW,
    KEY_AGENT_WRITE_RATE,
    KEY_AGENT_WRITE_RATE_HOURLY,
    KEY_AGENT_WRITE_UNTIL,
    KEY_AGENT_WRITE_FIELDS_TITLE,
];

/// Whether `strings` word every line of the agent-write section in English:
/// its own lines, the step-up screen's stream labels, and the label of every
/// field a client may propose ([`health_field_keys`]).
///
/// The one switch of agent-write grants (`consent-agent-write` in
/// `feature-phases.yaml`), read by the authorization server and by every
/// surface that offers the write tool or challenges for it: a catalogue
/// missing any line refuses an agent-write request rather than show the
/// athlete a section with a line missing, and then no host is offered one.
#[must_use]
pub fn agent_write_worded(strings: &MessagingStringsRegistry) -> bool {
    AGENT_WRITE_SCREEN_KEYS
        .iter()
        .chain(
            STEP_UP_SCREEN_KEYS
                .iter()
                .filter(|key| key.starts_with(STREAM_LABEL_PREFIX)),
        )
        .all(|key| strings.get_exact(key, "en").is_some())
        && health_field_keys()
            .iter()
            .all(|key| strings.get_exact(key, "en").is_some())
}

/// Every line the consent screen can show.
///
/// What the user reads when they choose Allow access.
/// `pierre-routes-identity` versions the consent it records by this text, so
/// a key the screen renders and this list leaves out is a wording change
/// nobody is asked again about; its test holds every `oauth.consent.` key in
/// the catalogue to this list.
pub const CONSENT_SCREEN_KEYS: [&str; 52] = [
    KEY_CONSENT_TITLE,
    KEY_CONSENT_LEAD,
    KEY_CONSENT_RETURNS_TO,
    KEY_CONSENT_SCOPES_TITLE,
    KEY_CONSENT_SCOPE_FITNESS_READ,
    KEY_CONSENT_SCOPE_FITNESS_READ_PRESET,
    KEY_CONSENT_SCOPE_FITNESS_WRITE,
    KEY_CONSENT_SCOPE_PROFILE_READ,
    KEY_CONSENT_SCOPE_PROFILE_WRITE,
    KEY_CONSENT_SCOPE_OFFLINE_ACCESS,
    KEY_CONSENT_ALLOW,
    KEY_CONSENT_DENY,
    KEY_CONSENT_SIGNED_IN_AS,
    KEY_CONSENT_USE_ANOTHER_ACCOUNT,
    KEY_CONSENT_REVOKE_ANYTIME,
    KEY_CONSENT_PRIVACY_POLICY,
    KEY_CONSENT_TERMS,
    KEY_CONSENT_VERIFIED,
    KEY_CONSENT_UNVERIFIED_TITLE,
    KEY_CONSENT_UNVERIFIED_BODY,
    KEY_CONSENT_UNVERIFIED_PUBLISHED_BY,
    KEY_CONSENT_UNVERIFIED_LOOPBACK,
    KEY_CONSENT_HEALTH,
    KEY_CONSENT_HEALTH_PRESET,
    KEY_CONSENT_OUTSIDE_QUEBEC_KNOWN,
    KEY_CONSENT_OUTSIDE_QUEBEC_UNKNOWN,
    KEY_CONSENT_IN_UNITED_STATES,
    KEY_CONSENT_EXPRESS,
    KEY_CONSENT_EXPRESS_PRESET,
    KEY_CONSENT_FIRST_PARTY_ONLY,
    KEY_CONSENT_LIST_PAIR,
    KEY_CONSENT_ROLE_COACH,
    KEY_CONSENT_ROLE_ADMIN,
    KEY_CONSENT_ADMIN_ACCESS_LABEL,
    KEY_CONSENT_ADMIN_ACCESS_HINT,
    KEY_CONSENT_ADMIN_ACCESS_GOES_TO,
    KEY_CONSENT_ADMIN_ACCESS_GOES_TO_TWO_HOSTS,
    KEY_CONSENT_ADMIN_ACCESS_THIS_COMPUTER,
    KEY_CONSENT_GRANT_CHOICE_TITLE,
    KEY_CONSENT_GRANT_EVERYTHING,
    KEY_CONSENT_GRANT_EVERYTHING_HINT,
    KEY_CONSENT_GRANT_TRAINING_COACH,
    KEY_CONSENT_GRANT_TRAINING_COACH_HINT,
    KEY_CONSENT_GRANT_TRAINING_COACH_SUMMARY_HINT,
    KEY_CONSENT_GRANT_SLEEP_COACH,
    KEY_CONSENT_GRANT_SLEEP_COACH_HINT,
    KEY_CONSENT_GRANT_LASTS_DAYS,
    KEY_CONSENT_GRANT_LASTS_HOURS,
    KEY_CONSENT_GRANT_REQUESTED,
    KEY_CONSENT_GRANT_PURPOSE,
    KEY_CONSENT_GRANT_COMMITMENTS,
    KEY_CONSENT_STANDING_POLICY,
];

/// Key: "Connection Failed": the error page's title and heading. No format placeholders.
pub const KEY_ERROR_TITLE: &str = "oauth.error.title";
/// Key: "Please try again." No format placeholders.
pub const KEY_ERROR_TRY_AGAIN: &str = "oauth.error.tryAgain";
/// Key: a stale or forged consent form. No format placeholders.
pub const KEY_ERROR_CONSENT_EXPIRED: &str = "oauth.error.consentExpired";
/// Key: the form token could not be minted. No format placeholders.
pub const KEY_ERROR_CONSENT_UNAVAILABLE: &str = "oauth.error.consentUnavailable";
/// Key: an account waiting on its confirmation link. No format placeholders.
pub const KEY_ERROR_AWAITS_EMAIL_PROOF: &str = "oauth.error.awaitsEmailProof";
/// Key: an account waiting on an admin. No format placeholders.
pub const KEY_ERROR_AWAITS_APPROVAL: &str = "oauth.error.awaitsApproval";
/// Key: a suspended account. No format placeholders.
pub const KEY_ERROR_SUSPENDED: &str = "oauth.error.suspended";
/// Key: a session naming an account that is gone. No format placeholders.
pub const KEY_ERROR_ACCOUNT_GONE: &str = "oauth.error.accountGone";
/// Key: the account could not be read. No format placeholders.
pub const KEY_ERROR_ACCOUNT_UNAVAILABLE: &str = "oauth.error.accountUnavailable";
/// Key: past the window's allowance. No format placeholders.
pub const KEY_ERROR_RATE_LIMITED: &str = "oauth.error.rateLimited";
/// Key: the limiter could not count the request. No format placeholders.
pub const KEY_ERROR_LIMITER_UNAVAILABLE: &str = "oauth.error.limiterUnavailable";
/// Key: Google or the account rules turned the sign-in down. No format placeholders.
pub const KEY_ERROR_GOOGLE_REFUSED: &str = "oauth.error.googleRefused";
/// Key: a Google callback this browser did not start. No format placeholders.
pub const KEY_ERROR_GOOGLE_EXPIRED: &str = "oauth.error.googleExpired";
/// Key: Apple or the account rules turned the sign-in down. No format placeholders.
pub const KEY_ERROR_APPLE_REFUSED: &str = "oauth.error.appleRefused";
/// Key: an Apple callback this browser did not start. No format placeholders.
pub const KEY_ERROR_APPLE_EXPIRED: &str = "oauth.error.appleExpired";
/// Key: the admin's sign-up bounds admit no new account. No format placeholders.
pub const KEY_ERROR_SIGNUP_PAUSED: &str = "oauth.error.signupPaused";
/// Key: any other `invalid_request`. No format placeholders.
pub const KEY_ERROR_INVALID_REQUEST: &str = "oauth.error.invalidRequest";
/// Key: a pushed request's `request_uri` that expired or was already used.
/// No format placeholders.
pub const KEY_ERROR_INVALID_REQUEST_URI: &str = "oauth.error.invalidRequestUri";
/// Key: any other `invalid_client`. No format placeholders.
pub const KEY_ERROR_INVALID_CLIENT: &str = "oauth.error.invalidClient";
/// Key: any other `access_denied`. No format placeholders.
pub const KEY_ERROR_DENIED: &str = "oauth.error.denied";
/// Key: any other `server_error`. No format placeholders.
pub const KEY_ERROR_SERVER: &str = "oauth.error.serverError";
/// Key: any other `temporarily_unavailable`. No format placeholders.
pub const KEY_ERROR_UNAVAILABLE: &str = "oauth.error.unavailable";

#[cfg(test)]
mod tests {
    use super::*;

    /// A line that replaces one of the plain screen's never switches the
    /// step-up off: the screen shows the line it replaces until it is
    /// worded. Every other step-up line still does.
    #[test]
    fn only_a_missing_step_up_line_of_its_own_turns_the_step_up_off() {
        let strings = MessagingStringsRegistry::new();
        for key in STEP_UP_SCREEN_KEYS {
            strings.update(key, "en", format!("{key} {{0}}"), "worded".to_owned());
        }
        assert!(step_up_worded(&strings), "a fully worded step-up is on");
        for key in STEP_UP_REPLACING_KEYS {
            strings.update(key, "en", String::new(), String::new());
        }
        assert!(
            step_up_worded(&strings),
            "bug: an unworded replacing line turned the step-up off"
        );
        strings.update(KEY_STEP_UP_TITLE, "en", String::new(), String::new());
        assert!(
            !step_up_worded(&strings),
            "bug: a step-up with no title is on"
        );
    }

    /// The write consent is lit only when its section, the stream labels and
    /// every proposable field's label are worded: one unlabelled field keeps
    /// it dark, so no surface offers a write the authorization server refuses.
    #[test]
    fn an_unlabelled_field_keeps_the_write_consent_dark() {
        let strings = MessagingStringsRegistry::new();
        let stream_labels = STEP_UP_SCREEN_KEYS
            .into_iter()
            .filter(|key| key.starts_with(STREAM_LABEL_PREFIX));
        for key in AGENT_WRITE_SCREEN_KEYS.into_iter().chain(stream_labels) {
            strings.update(key, "en", format!("{key} {{0}}"), "worded".to_owned());
        }
        let fields = health_field_keys();
        for key in &fields {
            strings.update(key, "en", key.clone(), "worded".to_owned());
        }
        assert!(
            agent_write_worded(&strings),
            "bug: a fully worded write consent is dark"
        );
        let unlabelled = health_field_key("value");
        assert!(
            fields.contains(&unlabelled),
            "bug: vitals and labs no longer propose `value`; pick another field"
        );
        strings.update(&unlabelled, "en", String::new(), String::new());
        assert!(
            !agent_write_worded(&strings),
            "bug: a write consent with an unlabelled field is lit"
        );
    }

    /// Every field a writable stream proposes has one label key, each once,
    /// and a field two streams share (`local_date`) one key.
    #[test]
    fn every_proposable_field_has_one_label_key() {
        let keys = health_field_keys();
        let mut names: Vec<&str> = writable_streams()
            .filter_map(row_schema)
            .flat_map(|schema| schema.fields.iter().map(|field| field.name))
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(keys.len(), names.len(), "bug: one key per field name");
        for name in names {
            assert!(
                keys.contains(&format!("healthFields.{name}")),
                "bug: {name} has no label key"
            );
        }
        assert!(
            keys.contains("healthFields.soreness"),
            "bug: owl row 12's soreness"
        );
    }
}

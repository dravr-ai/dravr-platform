// ABOUTME: The closed set of product events a notification can carry, and the catalogue keys naming them
// ABOUTME: A stored row keeps the event kind plus its parameters, never a sentence in one language

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Notification events
//!
//! A notification row records *what happened* — an event kind plus the
//! parameters that describe it — and the sentence is rendered per locale at
//! read time from the string catalogue. Writing the sentence at creation time
//! froze one language into the database: an athlete whose locale is `fr` read
//! an English wrapper around her agent's French reply, on every surface
//! including push, and switching language repaired nothing.
//!
//! The event kind is the `notification_type` column that already existed; what
//! this module adds is the parameter object stored beside it under
//! [`PARAMS_DATA_KEY`], and the catalogue keys that turn the pair back into a
//! sentence. It mirrors `pierre_memory::PredicateCode`: a closed code with a
//! `catalogue_key`, rendered by one renderer above this crate.

use pierre_core::models::NotificationScreen;
use pierre_core::transport::TransportPolicy;
use serde_json::{json, Map, Value};

use uuid::Uuid;

use crate::models::{
    NotificationActionType, NotificationCategory, TransportPolicy as PushTransportPolicy,
};
use crate::TenantId;

/// Key under a notification's `data` object holding the event's parameters.
///
/// Its presence is what marks a row as event-rendered: a row that carries it
/// renders from the catalogue in the reader's locale, and one that does not
/// predates the event vocabulary and keeps the text it was stored with.
pub const PARAMS_DATA_KEY: &str = "params";

/// A product event that raises a notification.
///
/// The wire form is the `notification_type` value persisted on the row, so the
/// set is closed by the same strings the clients already route on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationEvent {
    /// Acute training load crossed the alert threshold.
    TrainingLoadAlert,
    /// The recovery score dropped below the alert threshold.
    LowRecoveryScore,
    /// The training-stress trend suggests accumulating fatigue.
    OvertrainingWarning,
    /// A synced run set an all-time best effort at a standard distance.
    PersonalRecord,
    /// A fitness metric improved.
    FitnessImprovement,
    /// An agent sent the athlete a message.
    AgentMessage,
    /// An administrator edited a system agent the athlete is assigned.
    AgentUpdated,
    /// An administrator assigned the athlete a system agent.
    AgentAssigned,
    /// A provider sync failed.
    SyncFailure,
    /// The athlete's shared Strava seat will be released unless they come
    /// back: the seat-reclaim sweeper's warning before it disconnects them.
    SeatReleaseWarning,
    /// A company the athlete sent a data access request to must answer
    /// within three days (carnet#1646). Sent once per due date by the
    /// daily sweep.
    DataAccessRequestDueSoon,
    /// The due date of the athlete's data access request passed with no
    /// answer recorded; the body names the recourse. Sent once per due date
    /// by the daily sweep.
    DataAccessRequestOverdue,
    /// A group's coach asked to read a member's `TrainingPeaks` workouts
    /// through the coach's own `TrainingPeaks` account: sent to the member,
    /// whose confirmation is the consent to that read.
    DelegationProposed,
    /// The member confirmed the coach's link: sent to the coach.
    DelegationConfirmed,
    /// The member declined the coach's link: sent to the coach.
    DelegationDeclined,
    /// The coaching platform no longer lists a linked member on the coach's
    /// roster, so the link ended: sent to the coach. On a platform that lists
    /// an athlete only while they let their coaches' apps reach their data,
    /// the notice carries [`OFF_ROSTER_CAUSE_APP_ACCESS`] and its body names
    /// that setting as the likely cause.
    DelegationOffRoster,
    /// The same end, sent to the member: their workouts are no longer read
    /// through the coach's account. Its body names the app-access setting
    /// whenever the coach's does.
    DelegationOffCoachRoster,
    /// A group's human coach published their draft of the athlete's plan: it
    /// is the plan the athlete reads now. Sent to the athlete.
    CoachPlanPublished,
    /// A group's human coach put the athlete's plan on the athlete's provider
    /// calendar through their link. Sent to the athlete.
    CoachPlanPushed,
    /// A group's human coach set one of the athlete's per-sport thresholds
    /// from Group info (carnet#1561). Sent to the athlete.
    CoachPhysiologySet,
    /// The weekly digest of the pushes a persona floor withheld.
    PersonaDigest,
    /// The daily digest of the pushes a persona floor withheld.
    PersonaDailyDigest,
    /// The digest of the pushes a persona floor withheld since the athlete's
    /// previous training session, sent when their next one lands.
    PersonaSessionDigest,
    /// The digest of the pushes a persona floor withheld about one athlete,
    /// sent to the coach they concern — one per athlete.
    PersonaAthleteDigest,
    /// An admin granted the coach-access request the recipient made: they
    /// hold coach access now and coach every coachless group they own
    /// (carnet#1521). Sent to the requester.
    CoachAccessGranted,
    /// An admin declined the coach-access request the recipient made,
    /// with the reason they gave when they gave one (`reason`). Sent to the
    /// requester, who may ask again.
    CoachAccessDeclined,
    /// A coaching group's weekly roll-up, sent to the members who manage it.
    ///
    /// Its body is the summary line [`Self::body_params`] fills, followed by
    /// the trend and one line per member drawn from the `trend`, `members`,
    /// `highlights` and `concerns` parameters.
    GroupWeeklyDigest,
    /// An athlete's answer to the day's check-in reported pain or illness, a
    /// strong pain, or a pause (carnet#1855): sent at once to each human
    /// coach they share with. Its words name the athlete and nothing of the
    /// answer, which the coach reads in the app.
    CheckInAlert,
    /// The human coach approved a proposal on the athlete's plan (carnet#1858):
    /// the session they validated, and whether the athlete's watch already
    /// holds it. Sent to the athlete; the room's proposal card updates in place.
    PlanProposalApproved,
    /// The human coach had not answered a proposal by the hour their silence
    /// is decided (15 h): the plan stays as it was, and the athlete is told
    /// once, with what to do if the session does not go well (carnet#1858).
    PlanProposalCoachSilent,
    /// The session did not reach the athlete's watch: the provider refused
    /// the write, or asks the athlete to sign in again (`cause`). The watch
    /// keeps the session it had (carnet#1858). Sent to the athlete.
    WatchPushFailed,
    /// The same failure, told to each human coach the athlete shares with:
    /// the athlete, and the provider the session did not reach. Sent to the
    /// coach (carnet#1858).
    WatchPushFailedCoach,
    /// An athlete changed their own plan and has stopped changing it: one
    /// notice naming the athlete and the dates that differ, sent to each
    /// human coach they share with (carnet#2216).
    OwnPlanChangedCoach,
    /// Nothing synced after a planned session by the evening: one question,
    /// asked once, naming the watch's own app (carnet#1858).
    SessionNotSynced,
    /// The human coach's morning digest landed with proposals waiting on
    /// their call (carnet#1856). Its words are lock-screen safe: how many
    /// proposals wait, never an athlete or what they reported.
    CoachDigest,
    /// A What's New post was published (carnet#2016): its week number and its
    /// one-line notice in the recipient's language. Sent to the app alone,
    /// never to a linked chat.
    WhatsNewPublished,
    /// The day's check-in landed in the athlete's app thread (carnet#1857).
    /// Its words are lock-screen safe and generic, never the post's first
    /// line or anything about sleep or health; the post itself is read once
    /// the phone is unlocked, and the push's actions answer it.
    CheckIn,
    /// A passkey was added to the athlete's account through an emailed
    /// enrolment or recovery link (carnet#1849): its name, and that it
    /// approves outside access only once its 24 h hold ends, which the
    /// athlete can cancel in Settings meanwhile. Sent to the account holder.
    PasskeyAdded,
}

/// The passkey's name in a [`NotificationEvent::PasskeyAdded`] notice.
pub const PASSKEY_NAME_PARAM: &str = "passkey_name";

impl NotificationEvent {
    /// The `notification_type` value this event is stored under.
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::TrainingLoadAlert => "training_load_alert",
            Self::LowRecoveryScore => "low_recovery_score",
            Self::OvertrainingWarning => "overtraining_warning",
            Self::PersonalRecord => "personal_record",
            Self::FitnessImprovement => "fitness_improvement",
            Self::AgentMessage => "coach_message",
            Self::AgentUpdated => "agent_updated",
            Self::AgentAssigned => "agent_assigned",
            Self::SyncFailure => "sync_failure",
            Self::SeatReleaseWarning => "seat_release_warning",
            Self::DataAccessRequestDueSoon => "data_access_request_due_soon",
            Self::DataAccessRequestOverdue => "data_access_request_overdue",
            Self::DelegationProposed => "delegation_proposed",
            Self::DelegationConfirmed => "delegation_confirmed",
            Self::DelegationDeclined => "delegation_declined",
            Self::DelegationOffRoster => "delegation_off_roster",
            Self::DelegationOffCoachRoster => "delegation_off_coach_roster",
            Self::CoachPlanPublished => "coach_plan_published",
            Self::CoachPlanPushed => "coach_plan_pushed",
            Self::CoachPhysiologySet => "coach_physiology_set",
            Self::PersonaDigest => "persona_digest",
            Self::PersonaDailyDigest => "persona_daily_digest",
            Self::PersonaSessionDigest => "persona_session_digest",
            Self::PersonaAthleteDigest => "persona_athlete_digest",
            Self::GroupWeeklyDigest => "group_weekly_digest",
            Self::CoachAccessGranted => "coach_access_granted",
            Self::CoachAccessDeclined => "coach_access_declined",
            Self::CheckInAlert => "check_in_alert",
            Self::PlanProposalApproved => "plan_proposal_approved",
            Self::PlanProposalCoachSilent => "plan_proposal_coach_silent",
            Self::WatchPushFailed => "watch_push_failed",
            Self::WatchPushFailedCoach => "watch_push_failed_coach",
            Self::OwnPlanChangedCoach => "own_plan_changed_coach",
            Self::SessionNotSynced => "session_not_synced",
            Self::CoachDigest => "coach_digest",
            Self::WhatsNewPublished => "whats_new_published",
            Self::CheckIn => "check_in",
            Self::PasskeyAdded => "passkey_added",
        }
    }

    /// Whether this event's own words may show on a phone's lock screen,
    /// read by whoever holds the phone (carnet#1857).
    ///
    /// Anything about the athlete's health stays off it: a recovery score, a
    /// load or fatigue reading, a check-in that reported pain or illness, and
    /// the digests and roll-ups that quote such notices or a member's
    /// concerns. Those still reach the app, and a chat as the door says; the
    /// phone is simply not pushed. A product update never leaves the app. No
    /// arm is a wildcard, so a new event cannot ship unclassified.
    #[must_use]
    pub const fn shows_on_a_lock_screen(self) -> bool {
        match self {
            Self::TrainingLoadAlert
            | Self::LowRecoveryScore
            | Self::OvertrainingWarning
            | Self::CheckInAlert
            | Self::PersonaDigest
            | Self::PersonaDailyDigest
            | Self::PersonaSessionDigest
            | Self::PersonaAthleteDigest
            | Self::GroupWeeklyDigest
            | Self::WhatsNewPublished => false,
            Self::PersonalRecord
            | Self::FitnessImprovement
            | Self::AgentMessage
            | Self::AgentUpdated
            | Self::AgentAssigned
            | Self::SyncFailure
            | Self::SeatReleaseWarning
            | Self::DataAccessRequestDueSoon
            | Self::DataAccessRequestOverdue
            | Self::DelegationProposed
            | Self::DelegationConfirmed
            | Self::DelegationDeclined
            | Self::DelegationOffRoster
            | Self::DelegationOffCoachRoster
            | Self::CoachPlanPublished
            | Self::CoachPlanPushed
            | Self::CoachPhysiologySet
            | Self::CoachAccessGranted
            | Self::CoachAccessDeclined
            | Self::PlanProposalApproved
            | Self::PlanProposalCoachSilent
            | Self::WatchPushFailed
            | Self::WatchPushFailedCoach
            | Self::OwnPlanChangedCoach
            | Self::SessionNotSynced
            | Self::CoachDigest
            | Self::CheckIn
            | Self::PasskeyAdded => true,
        }
    }

    /// The event a stored `notification_type` names, or `None` for a type no
    /// event owns.
    #[must_use]
    pub fn from_wire(wire: &str) -> Option<Self> {
        [
            Self::TrainingLoadAlert,
            Self::LowRecoveryScore,
            Self::OvertrainingWarning,
            Self::PersonalRecord,
            Self::FitnessImprovement,
            Self::AgentMessage,
            Self::AgentUpdated,
            Self::AgentAssigned,
            Self::SyncFailure,
            Self::SeatReleaseWarning,
            Self::DataAccessRequestDueSoon,
            Self::DataAccessRequestOverdue,
            Self::DelegationProposed,
            Self::DelegationConfirmed,
            Self::DelegationDeclined,
            Self::DelegationOffRoster,
            Self::DelegationOffCoachRoster,
            Self::CoachPlanPublished,
            Self::CoachPlanPushed,
            Self::CoachPhysiologySet,
            Self::PersonaDigest,
            Self::PersonaDailyDigest,
            Self::PersonaSessionDigest,
            Self::PersonaAthleteDigest,
            Self::GroupWeeklyDigest,
            Self::CoachAccessGranted,
            Self::CoachAccessDeclined,
            Self::CheckInAlert,
            Self::PlanProposalApproved,
            Self::PlanProposalCoachSilent,
            Self::WatchPushFailed,
            Self::WatchPushFailedCoach,
            Self::OwnPlanChangedCoach,
            Self::SessionNotSynced,
            Self::CoachDigest,
            Self::WhatsNewPublished,
            Self::CheckIn,
            Self::PasskeyAdded,
        ]
        .into_iter()
        .find(|event| event.wire() == wire)
    }

    /// The catalogue key whose text is this event's notification title.
    #[must_use]
    pub const fn title_key(self) -> &'static str {
        match self {
            Self::TrainingLoadAlert => "notifications.event.training_load_alert.title",
            Self::LowRecoveryScore => "notifications.event.low_recovery_score.title",
            Self::OvertrainingWarning => "notifications.event.overtraining_warning.title",
            Self::PersonalRecord => "notifications.event.personal_record.title",
            Self::FitnessImprovement => "notifications.event.fitness_improvement.title",
            Self::AgentMessage => "notifications.event.agent_message.title",
            Self::AgentUpdated => "notifications.event.agent_updated.title",
            Self::AgentAssigned => "notifications.event.agent_assigned.title",
            Self::SyncFailure => "notifications.event.sync_failure.title",
            Self::SeatReleaseWarning => "notifications.event.seat_release_warning.title",
            Self::DataAccessRequestDueSoon => {
                "notifications.event.data_access_request_due_soon.title"
            }
            Self::DataAccessRequestOverdue => {
                "notifications.event.data_access_request_overdue.title"
            }
            Self::DelegationProposed => "notifications.event.delegation_proposed.title",
            Self::DelegationConfirmed => "notifications.event.delegation_confirmed.title",
            Self::DelegationDeclined => "notifications.event.delegation_declined.title",
            Self::DelegationOffRoster => "notifications.event.delegation_off_roster.title",
            Self::DelegationOffCoachRoster => {
                "notifications.event.delegation_off_coach_roster.title"
            }
            Self::CoachPlanPublished => "notifications.event.coach_plan_published.title",
            Self::CoachPlanPushed => "notifications.event.coach_plan_pushed.title",
            Self::CoachPhysiologySet => "notifications.event.coach_physiology_set.title",
            Self::PersonaDigest => "notifications.digest.title",
            Self::PersonaDailyDigest => "notifications.digest.daily.title",
            Self::PersonaSessionDigest => "notifications.digest.session.title",
            Self::PersonaAthleteDigest => "notifications.digest.athlete.title",
            Self::GroupWeeklyDigest => "notifications.group_digest.title",
            // A human coach's own access: its words live under `humanCoach.*`
            // with every other sentence about the human coach (ADR-026).
            Self::CoachAccessGranted => "humanCoach.access.grantedTitle",
            Self::CoachAccessDeclined => "humanCoach.access.declinedTitle",
            // Words for a human coach, under `humanCoach.*` (ADR-026).
            Self::CheckInAlert => "humanCoach.check_in.alert_title",
            Self::PlanProposalApproved => "notifications.event.plan_proposal_approved.title",
            Self::PlanProposalCoachSilent => "notifications.event.plan_proposal_coach_silent.title",
            Self::WatchPushFailed => "notifications.event.watch_push_failed.title",
            Self::WatchPushFailedCoach => "notifications.event.watch_push_failed_coach.title",
            Self::OwnPlanChangedCoach => "notifications.event.own_plan_changed_coach.title",
            Self::SessionNotSynced => "notifications.event.session_not_synced.title",
            Self::CoachDigest => "humanCoach.digest.push_title",
            Self::WhatsNewPublished => "notifications.event.whats_new_published.title",
            Self::CheckIn => "notifications.event.check_in.title",
            Self::PasskeyAdded => "notifications.event.passkey_added.title",
        }
    }

    /// The catalogue key whose text is this event's notification body.
    #[must_use]
    pub const fn body_key(self) -> &'static str {
        match self {
            Self::TrainingLoadAlert => "notifications.event.training_load_alert.body",
            Self::LowRecoveryScore => "notifications.event.low_recovery_score.body",
            Self::OvertrainingWarning => "notifications.event.overtraining_warning.body",
            Self::PersonalRecord => "notifications.event.personal_record.body",
            Self::FitnessImprovement => "notifications.event.fitness_improvement.body",
            Self::AgentMessage => "notifications.event.agent_message.body",
            Self::AgentUpdated => "notifications.event.agent_updated.body",
            Self::AgentAssigned => "notifications.event.agent_assigned.body",
            Self::SyncFailure => "notifications.event.sync_failure.body",
            Self::SeatReleaseWarning => "notifications.event.seat_release_warning.body",
            Self::DataAccessRequestDueSoon => {
                "notifications.event.data_access_request_due_soon.body"
            }
            Self::DataAccessRequestOverdue => {
                "notifications.event.data_access_request_overdue.body"
            }
            Self::DelegationProposed => "notifications.event.delegation_proposed.body",
            Self::DelegationConfirmed => "notifications.event.delegation_confirmed.body",
            Self::DelegationDeclined => "notifications.event.delegation_declined.body",
            // The plain drops; the renderer takes
            // `humanCoach.offRoster.appAccessCoach` and
            // `humanCoach.offRoster.appAccessMember` when the notice carries
            // [`OFF_ROSTER_CAUSE_APP_ACCESS`].
            Self::DelegationOffRoster => "notifications.event.delegation_off_roster.body",
            Self::DelegationOffCoachRoster => {
                "notifications.event.delegation_off_coach_roster.body"
            }
            Self::CoachPlanPublished => "notifications.event.coach_plan_published.body",
            Self::CoachPlanPushed => "notifications.event.coach_plan_pushed.body",
            Self::CoachPhysiologySet => "notifications.event.coach_physiology_set.body",
            Self::PersonaDigest => "notifications.digest.body",
            Self::PersonaDailyDigest => "notifications.digest.daily.body",
            Self::PersonaSessionDigest => "notifications.digest.session.body",
            Self::PersonaAthleteDigest => "notifications.digest.athlete.body",
            Self::GroupWeeklyDigest => "notifications.group_digest.summary",
            Self::CoachAccessGranted => "humanCoach.access.grantedBody",
            // Without a reason; the renderer reads `reason` and takes
            // `humanCoach.access.declinedReasonBody` when one was given.
            Self::CoachAccessDeclined => "humanCoach.access.declinedBody",
            Self::CheckInAlert => "humanCoach.check_in.alert_body",
            // The plain body; the renderer takes [`PLAN_PROPOSAL_APPROVED_WATCH_BODY_KEY`]
            // when the watch already holds the session.
            Self::PlanProposalApproved => "notifications.event.plan_proposal_approved.body",
            Self::PlanProposalCoachSilent => "notifications.event.plan_proposal_coach_silent.body",
            // The provider's refusal; the renderer takes
            // [`WATCH_PUSH_RECONNECT_BODY_KEY`] when the athlete must sign in again.
            Self::WatchPushFailed => "notifications.event.watch_push_failed.body_refused",
            Self::WatchPushFailedCoach => "notifications.event.watch_push_failed_coach.body",
            // One date; the renderer takes [`OWN_PLAN_CHANGED_TWO_BODY_KEY`] for
            // two and [`OWN_PLAN_CHANGED_MANY_BODY_KEY`] for more.
            Self::OwnPlanChangedCoach => "notifications.event.own_plan_changed_coach.body",
            Self::SessionNotSynced => "notifications.event.session_not_synced.body",
            Self::CoachDigest => "humanCoach.digest.push_body",
            Self::WhatsNewPublished => "notifications.event.whats_new_published.body",
            Self::CheckIn => "notifications.event.check_in.body",
            Self::PasskeyAdded => "notifications.event.passkey_added.body",
        }
    }

    /// The parameter names filling the title template's `{0}`, `{1}`, … slots.
    #[must_use]
    pub const fn title_params(self) -> &'static [&'static str] {
        match self {
            Self::SyncFailure
            | Self::SeatReleaseWarning
            | Self::WatchPushFailed
            | Self::SessionNotSynced => &["provider_name"],
            Self::DelegationProposed
            | Self::DelegationConfirmed
            | Self::DelegationDeclined
            | Self::DelegationOffRoster
            | Self::DelegationOffCoachRoster => &["platform_name"],
            Self::GroupWeeklyDigest => &["group_name"],
            Self::PersonaAthleteDigest
            | Self::CheckInAlert
            | Self::WatchPushFailedCoach
            | Self::OwnPlanChangedCoach => &["athlete_name"],
            Self::DataAccessRequestDueSoon | Self::DataAccessRequestOverdue => {
                &[DATA_ACCESS_COMPANY_PARAM]
            }
            // The title and the body share one positional list: the pushed
            // title names only the provider, as `{1}`, so the coach still
            // holds `{0}` there.
            Self::CoachPlanPublished | Self::CoachPlanPushed => self.body_params(),
            Self::CoachPhysiologySet | Self::PlanProposalCoachSilent => &["coach_name"],
            Self::PlanProposalApproved => &["coach_name", PROPOSAL_SESSION_PARAM],
            Self::WhatsNewPublished => &[WHATS_NEW_WEEK_PARAM],
            _ => &[],
        }
    }

    /// The parameter names filling the body template's `{0}`, `{1}`, … slots.
    #[must_use]
    pub const fn body_params(self) -> &'static [&'static str] {
        match self {
            Self::TrainingLoadAlert => &["atl_value"],
            Self::LowRecoveryScore => &["score"],
            Self::OvertrainingWarning
            | Self::CoachAccessGranted
            | Self::CoachAccessDeclined
            | Self::PlanProposalApproved
            | Self::SessionNotSynced
            | Self::CheckIn => &[],
            Self::PersonalRecord => &["distance", "time_display"],
            Self::FitnessImprovement => &["metric_name", "value_display"],
            Self::AgentMessage | Self::AgentUpdated | Self::AgentAssigned => &["agent_name"],
            Self::SyncFailure | Self::WatchPushFailed => &["provider_name"],
            Self::SeatReleaseWarning => &["idle_days", "provider_name", "days_left"],
            // The due date is stored as an ISO date and written in the
            // reader's language when the body is rendered.
            Self::DataAccessRequestDueSoon | Self::DataAccessRequestOverdue => &[
                DATA_ACCESS_COMPANY_PARAM,
                DATA_ACCESS_REFERENCE_PARAM,
                DATA_ACCESS_DUE_ON_PARAM,
            ],
            Self::DelegationProposed | Self::DelegationOffCoachRoster => {
                &["coach_name", "group_name", "platform_name"]
            }
            Self::DelegationConfirmed | Self::DelegationDeclined | Self::DelegationOffRoster => {
                &["member_name", "group_name", "platform_name"]
            }
            Self::CoachPlanPublished => &["coach_name", "race_name"],
            Self::CoachPlanPushed => &["coach_name", "provider_name"],
            // The renderer names the anchor in the reader's language from its
            // stored code; the slot order is the template's.
            Self::CoachPhysiologySet => &["coach_name", "anchor"],
            Self::PersonaDigest | Self::PersonaDailyDigest | Self::PersonaSessionDigest => {
                &["item_count"]
            }
            Self::PersonaAthleteDigest => &["item_count", "athlete_name"],
            Self::GroupWeeklyDigest => &["active_members", "total_members", "avg_volume_km"],
            Self::CheckInAlert => &["athlete_name"],
            Self::PlanProposalCoachSilent => &["coach_name"],
            Self::WatchPushFailedCoach => &["athlete_name", "provider_name"],
            // The dates are stored as ISO dates and written in the reader's
            // language when the body is rendered.
            Self::OwnPlanChangedCoach => &["athlete_name", OWN_PLAN_CHANGED_DATES_PARAM],
            Self::CoachDigest => &["item_count"],
            Self::WhatsNewPublished => &[WHATS_NEW_NOTICE_PARAM],
            Self::PasskeyAdded => &[PASSKEY_NAME_PARAM],
        }
    }

    /// The title and body keys a phone's lock screen reads for this event in
    /// place of its own words, or `None` when its own words may show there
    /// (carnet#1857).
    ///
    /// A lock screen is read by whoever holds the phone, so a personal
    /// record and a fitness improvement show no number; the watch failure a
    /// coach is told of, an athlete's own plan change, the link (delegation) notices and the notices a
    /// coach's plan, thresholds and proposal replies raise name no one; and
    /// a data-request reminder names no company, and a passkey notice does
    /// not name the passkey. Neither key takes a
    /// parameter. The stored row, the app and a
    /// linked chat keep the full words. No arm is a wildcard, so a new event
    /// is classified here too.
    #[must_use]
    pub const fn lock_screen_keys(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::PersonalRecord => Some((
                "notifications.event.personal_record.lock_title",
                "notifications.event.personal_record.lock_body",
            )),
            Self::FitnessImprovement => Some((
                "notifications.event.fitness_improvement.lock_title",
                "notifications.event.fitness_improvement.lock_body",
            )),
            Self::WatchPushFailedCoach => Some((
                "notifications.event.watch_push_failed_coach.lock_title",
                "notifications.event.watch_push_failed_coach.lock_body",
            )),
            Self::OwnPlanChangedCoach => Some((
                "notifications.event.own_plan_changed_coach.lock_title",
                "notifications.event.own_plan_changed_coach.lock_body",
            )),
            Self::DelegationProposed => Some((
                "notifications.event.delegation_proposed.lock_title",
                "notifications.event.delegation_proposed.lock_body",
            )),
            Self::DelegationConfirmed => Some((
                "notifications.event.delegation_confirmed.lock_title",
                "notifications.event.delegation_confirmed.lock_body",
            )),
            Self::DelegationDeclined => Some((
                "notifications.event.delegation_declined.lock_title",
                "notifications.event.delegation_declined.lock_body",
            )),
            Self::DelegationOffRoster => Some((
                "notifications.event.delegation_off_roster.lock_title",
                "notifications.event.delegation_off_roster.lock_body",
            )),
            Self::DelegationOffCoachRoster => Some((
                "notifications.event.delegation_off_coach_roster.lock_title",
                "notifications.event.delegation_off_coach_roster.lock_body",
            )),
            Self::CoachPlanPublished => Some((
                "notifications.event.coach_plan_published.lock_title",
                "notifications.event.coach_plan_published.lock_body",
            )),
            Self::CoachPlanPushed => Some((
                "notifications.event.coach_plan_pushed.lock_title",
                "notifications.event.coach_plan_pushed.lock_body",
            )),
            Self::CoachPhysiologySet => Some((
                "notifications.event.coach_physiology_set.lock_title",
                "notifications.event.coach_physiology_set.lock_body",
            )),
            Self::PlanProposalApproved => Some((
                "notifications.event.plan_proposal_approved.lock_title",
                "notifications.event.plan_proposal_approved.lock_body",
            )),
            Self::PlanProposalCoachSilent => Some((
                "notifications.event.plan_proposal_coach_silent.lock_title",
                "notifications.event.plan_proposal_coach_silent.lock_body",
            )),
            Self::DataAccessRequestDueSoon => Some((
                "notifications.event.data_access_request_due_soon.lock_title",
                "notifications.event.data_access_request_due_soon.lock_body",
            )),
            Self::DataAccessRequestOverdue => Some((
                "notifications.event.data_access_request_overdue.lock_title",
                "notifications.event.data_access_request_overdue.lock_body",
            )),
            Self::PasskeyAdded => Some((
                "notifications.event.passkey_added.lock_title",
                "notifications.event.passkey_added.lock_body",
            )),
            Self::TrainingLoadAlert
            | Self::LowRecoveryScore
            | Self::OvertrainingWarning
            | Self::CheckInAlert
            | Self::PersonaDigest
            | Self::PersonaDailyDigest
            | Self::PersonaSessionDigest
            | Self::PersonaAthleteDigest
            | Self::GroupWeeklyDigest
            | Self::WhatsNewPublished
            | Self::AgentMessage
            | Self::AgentUpdated
            | Self::AgentAssigned
            | Self::SyncFailure
            | Self::SeatReleaseWarning
            | Self::CoachAccessGranted
            | Self::CoachAccessDeclined
            | Self::WatchPushFailed
            | Self::SessionNotSynced
            | Self::CoachDigest
            | Self::CheckIn => None,
        }
    }

    /// The title and body keys a *group* of this event renders through, when
    /// the feed collapses consecutive rows into one.
    ///
    /// Both take the group size as `{0}`. `None` for an event the feed never
    /// collapses, which is every event but [`Self::SyncFailure`].
    #[must_use]
    pub const fn collapsed_keys(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::SyncFailure => Some((
                "notifications.event.sync_failure.collapsed_title",
                "notifications.event.sync_failure.collapsed_body",
            )),
            _ => None,
        }
    }
}

/// An action button a trigger attaches to its notification.
///
/// The button's label is not carried here: it is rendered from the catalogue
/// in the reader's locale, exactly like the title and body, so a French
/// athlete never taps an English "Reply".
#[derive(Debug, Clone)]
pub struct NotificationActionSpec {
    /// Stable action id — what the client sends back, and the key the label
    /// is looked up under.
    pub id: &'static str,
    /// What tapping the button does.
    pub action_type: NotificationActionType,
}

/// Action id: open the agent conversation with the composer focused.
pub const ACTION_REPLY: &str = "reply";
/// Action id: reopen the provider connection flow.
pub const ACTION_RECONNECT: &str = "reconnect";
/// Action id: open the coach's Home, which a coach-access grant just opened.
pub const ACTION_OPEN_COACH_HOME: &str = "open_coach_home";

/// Action id: open the watch's own app (Garmin Connect), where a session that
/// never synced would show.
pub const ACTION_OPEN_PROVIDER_APP: &str = "open_provider_app";
/// Action id: the athlete did not do the session that never synced.
pub const ACTION_NOT_DONE: &str = "not_done";
/// Action id: the athlete did the session without their watch.
pub const ACTION_DONE_WITHOUT_WATCH: &str = "done_without_watch";

/// The parameter an approval carries the validated session under, written as
/// the proposal wrote it (`3 × 8`).
pub const PROPOSAL_SESSION_PARAM: &str = "session";
/// The parameter an approval carries when the athlete's watch already holds
/// the validated session: the boolean `true`.
pub const PROPOSAL_WATCH_UPDATED_PARAM: &str = "watch_updated";
/// The catalogue key of an approval's body when the watch is up to date.
pub const PLAN_PROPOSAL_APPROVED_WATCH_BODY_KEY: &str =
    "notifications.event.plan_proposal_approved.body_watch";

/// The parameter a failed watch push carries its cause under.
pub const WATCH_PUSH_CAUSE_PARAM: &str = "cause";
/// A failed watch push's cause: the provider asks the athlete to sign in again.
pub const WATCH_PUSH_CAUSE_RECONNECT: &str = "reconnect";
/// A failed watch push's cause: the provider refused the write.
pub const WATCH_PUSH_CAUSE_REFUSED: &str = "refused";
/// The catalogue key of a failed push's body when the athlete must sign in
/// again.
pub const WATCH_PUSH_RECONNECT_BODY_KEY: &str =
    "notifications.event.watch_push_failed.body_reconnect";

/// The parameter a coach's notice of an athlete's own plan change carries the
/// changed dates under: an array of `YYYY-MM-DD`, ascending.
pub const OWN_PLAN_CHANGED_DATES_PARAM: &str = "dates";
/// The catalogue key of that notice's body for two dates: `{0}` the athlete,
/// `{1}` and `{2}` the dates.
pub const OWN_PLAN_CHANGED_TWO_BODY_KEY: &str =
    "notifications.event.own_plan_changed_coach.body_two";
/// The catalogue key of that notice's body for three dates or more: `{0}` the
/// athlete, `{1}` how many, `{2}` the first and `{3}` the last.
pub const OWN_PLAN_CHANGED_MANY_BODY_KEY: &str =
    "notifications.event.own_plan_changed_coach.body_many";

/// The parameter both roster-drop notices carry their cause under, when the
/// platform points to one.
pub const OFF_ROSTER_CAUSE_PARAM: &str = "cause";
/// A roster drop's cause: the athlete's app-access opt-in.
///
/// The platform lists an athlete on a coach's roster only while the athlete
/// lets their coaches' apps reach their data (Intervals.icu), so turning that
/// setting off drops them as surely as leaving the coach does. A notice
/// without it says the roster dropped the athlete and nothing of why.
pub const OFF_ROSTER_CAUSE_APP_ACCESS: &str = "app_access";

/// The parameter an agent message carries its post's first line under.
///
/// Only for a post about its recipient alone (carnet#1948): the renderer
/// makes it the body, under [`AGENT_MESSAGE_PREVIEW_TITLE_PARAM`].
pub const AGENT_MESSAGE_PREVIEW_PARAM: &str = "preview";
/// The parameter an agent message with a preview carries its title under: the
/// routine's own name, or the agent's.
pub const AGENT_MESSAGE_PREVIEW_TITLE_PARAM: &str = "preview_title";

/// `dispatch` without the post it quotes: the agent message that only says
/// who wrote, or `None` when it quotes nothing. A lock screen shows this in
/// place of the post, which can read the athlete's sleep or recovery
/// (carnet#1857).
pub(crate) fn without_quoted_post(dispatch: &EventDispatch) -> Option<EventDispatch> {
    if dispatch.event != NotificationEvent::AgentMessage
        || dispatch.params.get(AGENT_MESSAGE_PREVIEW_PARAM).is_none()
    {
        return None;
    }
    let mut pointer = dispatch.clone();
    if let Value::Object(params) = &mut pointer.params {
        params.remove(AGENT_MESSAGE_PREVIEW_PARAM);
        params.remove(AGENT_MESSAGE_PREVIEW_TITLE_PARAM);
    }
    Some(pointer)
}

/// The parameter a What's New notice carries its post's week number under
/// (`49`), which the title names.
pub const WHATS_NEW_WEEK_PARAM: &str = "week";
/// The parameter a What's New notice carries its post's one-line notice under,
/// already in the recipient's language: the body.
pub const WHATS_NEW_NOTICE_PARAM: &str = "notice";

/// The parameter a declined coach-access notice carries the admin's
/// reason under, when one was given.
pub const COACH_ACCESS_DECLINE_REASON_PARAM: &str = "reason";

/// The parameter a data access reminder names the company under.
pub const DATA_ACCESS_COMPANY_PARAM: &str = "company";
/// The parameter a data access reminder carries the request's reference under.
pub const DATA_ACCESS_REFERENCE_PARAM: &str = "reference";
/// The parameter a data access reminder carries the due date under, as an
/// ISO `YYYY-MM-DD` date the renderer writes in the reader's language.
pub const DATA_ACCESS_DUE_ON_PARAM: &str = "due_on";

/// The routing payload a data access reminder carries: the athlete's privacy
/// settings, opened on the request `request_id` the reminder is about, where
/// its letter, its due date and its steps are.
#[must_use]
pub fn data_access_request_route(request_id: Uuid) -> Value {
    json!({
        "screen": NotificationScreen::Privacy.as_str(),
        "id": request_id.to_string(),
    })
}

/// The routing payload a What's New notice carries: the What's New page.
#[must_use]
pub fn whats_new_route() -> Value {
    json!({ "screen": NotificationScreen::WhatsNew.as_str() })
}

/// The catalogue key naming an action button, or `None` for an id the
/// catalogue has no word for — that button keeps the label it was stored
/// with rather than showing a key.
#[must_use]
pub fn action_label_key(id: &str) -> Option<&'static str> {
    match id {
        ACTION_REPLY => Some("notifications.action.reply"),
        ACTION_RECONNECT => Some("notifications.action.reconnect"),
        ACTION_OPEN_COACH_HOME => Some("humanCoach.access.openHome"),
        ACTION_OPEN_PROVIDER_APP => Some("notifications.action.open_provider_app"),
        ACTION_NOT_DONE => Some("notifications.action.not_done"),
        ACTION_DONE_WITHOUT_WATCH => Some("notifications.action.done_without_watch"),
        _ => None,
    }
}

/// The surface restriction `dravr-commere` stores with a notification, for a
/// platform [`TransportPolicy`].
///
/// A notification derived from data whose terms keep it on Dravr's own
/// surfaces (carnet#769) is left out of what an external caller reads of the
/// feed (carnet#789). The restriction is the notification's own typed field,
/// stored in its `first_party_only` column; its `data` carries the deep link
/// alone.
#[must_use]
pub const fn push_policy(policy: TransportPolicy) -> PushTransportPolicy {
    match policy {
        TransportPolicy::FirstPartyOnly => PushTransportPolicy::FirstPartyOnly,
        TransportPolicy::AnyTransport => PushTransportPolicy::AnyTransport,
    }
}

/// The platform [`TransportPolicy`] a stored notification's surface
/// restriction names, so the feed and the platform agree on which rows are
/// restricted.
#[must_use]
pub const fn notification_policy(policy: PushTransportPolicy) -> TransportPolicy {
    match policy {
        PushTransportPolicy::FirstPartyOnly => TransportPolicy::FirstPartyOnly,
        PushTransportPolicy::AnyTransport => TransportPolicy::AnyTransport,
    }
}

/// Merge an event's parameters into its deep-link routing payload, producing
/// the `data` object stored on the notification row.
///
/// `route` is the screen/id payload the clients navigate on; `params` lands
/// under [`PARAMS_DATA_KEY`] so the read path can re-render the sentence.
#[must_use]
pub fn event_data(route: Value, params: Value) -> Value {
    let mut object = match route {
        Value::Object(map) => map,
        other => {
            let mut map = Map::new();
            if !other.is_null() {
                map.insert("route".to_owned(), other);
            }
            map
        }
    };
    object.insert(PARAMS_DATA_KEY.to_owned(), params);
    Value::Object(object)
}

/// The parameter object stored on a notification row, or `None` when the row
/// predates the event vocabulary and carries no parameters.
#[must_use]
pub fn event_params(data: Option<&Value>) -> Option<&Map<String, Value>> {
    data?.get(PARAMS_DATA_KEY)?.as_object()
}

/// Key under a notification's `data` object naming the athlete the
/// notification concerns when that athlete is not its recipient.
///
/// A coach told about one member of their group gets a row carrying it; a
/// row without it concerns its own recipient.
///
/// The `per_athlete` persona digest rolls the withheld notifications it
/// returns up on this key, one digest per athlete.
pub const SUBJECT_ATHLETE_DATA_KEY: &str = "subject_athlete";

/// The athlete a notification concerns, when that is not its recipient.
///
/// Stored under [`SUBJECT_ATHLETE_DATA_KEY`] with the name the notification
/// used, so a digest naming the athlete reads what the notifications it rolls
/// up read, without another lookup of someone else's account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectAthlete {
    /// The athlete's user id.
    pub id: Uuid,
    /// The athlete's name as the notification gave it.
    pub name: String,
}

impl SubjectAthlete {
    /// The value stored under [`SUBJECT_ATHLETE_DATA_KEY`].
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({ "id": self.id.to_string(), "name": self.name })
    }

    /// The athlete a stored notification's `data` names, or `None` when the
    /// notification concerns its own recipient.
    #[must_use]
    pub fn from_data(data: Option<&Value>) -> Option<Self> {
        let subject = data?.get(SUBJECT_ATHLETE_DATA_KEY)?;
        let id = subject.get("id")?.as_str()?.parse().ok()?;
        let name = subject.get("name")?.as_str()?.to_owned();
        Some(Self { id, name })
    }
}

/// A product event, ready to dispatch.
///
/// A trigger declares *what happened* and nothing about how it reads: the
/// facade renders the title, body and action labels through
/// [`crate::NotificationLocalizer`] in the recipient's own language, and the
/// stored row keeps the event plus its parameters so the notification centre
/// can render it again when the athlete changes language.
#[derive(Debug, Clone)]
pub struct EventDispatch {
    /// Recipient.
    pub user_id: Uuid,
    /// Tenant scope for multi-tenant isolation.
    pub tenant_id: TenantId,
    /// Preference bucket the dispatch pipeline suppresses on.
    pub category: NotificationCategory,
    /// What happened.
    pub event: NotificationEvent,
    /// The event's parameters, an object keyed by
    /// [`NotificationEvent::title_params`] and
    /// [`NotificationEvent::body_params`].
    pub params: Value,
    /// Deep-link routing payload — the `screen` / `id` pair the clients
    /// navigate on. Merged with `params` into the stored `data`.
    pub route: Value,
    /// Action buttons, by id; their labels are rendered per locale.
    pub actions: Option<Vec<NotificationActionSpec>>,
    /// When true, skip the daily frequency cap (agent traffic).
    pub bypass_frequency_cap: bool,
    /// The stamp of what the event was derived from (carnet#769). The facade
    /// tightens it to the derivation the dispatch runs in, so a trigger fired
    /// from inside a turn needs to name nothing.
    pub transport_policy: TransportPolicy,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_coach_access_events_round_trip_through_their_wire_names() {
        for event in [
            NotificationEvent::CoachAccessGranted,
            NotificationEvent::CoachAccessDeclined,
        ] {
            assert_eq!(NotificationEvent::from_wire(event.wire()), Some(event));
            assert!(event.title_key().starts_with("humanCoach.access."));
            assert!(event.body_key().starts_with("humanCoach.access."));
        }
        assert_eq!(
            action_label_key(ACTION_OPEN_COACH_HOME),
            Some("humanCoach.access.openHome")
        );
    }

    #[test]
    fn a_data_access_reminder_opens_its_request_in_the_privacy_pane() {
        let request = Uuid::new_v4();
        let data = event_data(
            data_access_request_route(request),
            json!({ DATA_ACCESS_COMPANY_PARAM: "Acme" }),
        );
        assert_eq!(
            data["screen"], "privacy",
            "bug: the reminder does not open the privacy screen: {data}"
        );
        assert_eq!(
            data["id"],
            request.to_string(),
            "bug: the reminder does not name its request: {data}"
        );
        // The routing keys and the parameters share the stored object.
        assert_eq!(
            data[PARAMS_DATA_KEY][DATA_ACCESS_COMPANY_PARAM], "Acme",
            "bug: the route dropped the reminder's parameters: {data}"
        );
    }

    #[test]
    fn a_whats_new_notice_names_its_week_and_notice_and_opens_the_page() {
        let event = NotificationEvent::WhatsNewPublished;
        assert_eq!(
            NotificationEvent::from_wire(event.wire()),
            Some(event),
            "bug: a stored whats_new_published row does not resolve back to its event"
        );
        assert_eq!(
            event.title_params(),
            &[WHATS_NEW_WEEK_PARAM],
            "bug: the title's {{0}} is not the week number"
        );
        assert_eq!(
            event.body_params(),
            &[WHATS_NEW_NOTICE_PARAM],
            "bug: the body's {{0}} is not the notice"
        );
        assert_eq!(
            event.collapsed_keys(),
            None,
            "bug: the feed collapses What's New notices"
        );
        let data = event_data(whats_new_route(), json!({ WHATS_NEW_WEEK_PARAM: "49" }));
        assert_eq!(
            data["screen"], "whats_new",
            "bug: the notice does not open the What's New page: {data}"
        );
    }

    #[test]
    fn a_passkey_notice_round_trips_and_names_the_passkey_in_its_body() {
        let event = NotificationEvent::PasskeyAdded;
        assert_eq!(NotificationEvent::from_wire(event.wire()), Some(event));
        assert!(
            event.title_params().is_empty(),
            "bug: a passkey notice title takes no parameters: {:?}",
            event.title_params()
        );
        assert_eq!(event.body_params(), &[PASSKEY_NAME_PARAM]);
        assert_eq!(event.collapsed_keys(), None);
    }

    #[test]
    fn a_push_restriction_round_trips_between_the_platform_and_commere() {
        for policy in [
            TransportPolicy::FirstPartyOnly,
            TransportPolicy::AnyTransport,
        ] {
            assert_eq!(notification_policy(push_policy(policy)), policy);
        }
        assert_eq!(
            push_policy(TransportPolicy::FirstPartyOnly),
            PushTransportPolicy::FirstPartyOnly
        );
        assert_eq!(
            push_policy(TransportPolicy::AnyTransport),
            PushTransportPolicy::AnyTransport
        );
    }
}

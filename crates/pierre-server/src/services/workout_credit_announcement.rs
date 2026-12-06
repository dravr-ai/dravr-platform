// ABOUTME: The one-time notice that Dravr will end the workout names it writes with " · Dravr", swept over every active user
// ABOUTME: No model turn; one fixed message per person and audience, claimed once, so the sweep can run again safely

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The workout credit announcement (carnet#2019).
//!
//! Before the credit on workout names is armed, everyone it concerns is told
//! once, in their own language, with a message the platform words itself:
//!
//! - an athlete with an intervals.icu calendar connected gets the athlete's
//!   message ([`KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT`]), since that
//!   is the calendar whose workouts reach Zwift and from there Strava;
//! - a user who holds coach access gets the coach's message
//!   ([`KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT`]), about the workouts
//!   Dravr writes to their athletes' calendars.
//!
//! A coach who is also an athlete with intervals.icu gets both: they say
//! different things, one about their own calendar, one about their
//! athletes'.
//!
//! ## Once per person and audience
//!
//! Each message is claimed in `platform_post_claims` under
//! [`PostPurpose::Announcement`] and its own subject ([`SUBJECT_ATHLETE`],
//! [`SUBJECT_COACH`]), in the person's home tenant. A message that landed
//! keeps its claim for good; one that could not be said gives it back, so
//! the next sweep tries again. Running the sweep twice tells nobody twice.
//!
//! ## Where and when
//!
//! The message goes where every routine's message goes
//! ([`Destination::resolve`], [`say_to_one`]): the person's door, the open DM
//! they last wrote from, else their app thread with a push signed Dravr. A
//! person inside their quiet hours is passed over with nothing claimed, so a
//! later sweep reaches them, as the routine engine holds a routine's post.
//! The announcement is no routine's post: the daily cap leaves it out of its
//! count.
//!
//! ## Bounded
//!
//! The sweep runs inside the request that asked for it (the service has no
//! CPU once the response is sent), one user after another, and stops
//! starting new users once [`SWEEP_BUDGET`] has passed. The report says
//! whether it reached everyone; the next sweep picks up the rest, and every
//! message already told reads as already sent.

use std::time::{Duration, Instant};

use dravr_tronc::dates::civil_clock::resolve_zone;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT,
    KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{
    ConnectionStatus, PostPurpose, TenantId, User, UserStatus, SUPPORTED_LOCALES,
};
use pierre_core::pagination::PaginationParams;
use pierre_providers::ai_scope::Provenance;
use pierre_providers::backend_resolver::user_facing_name;
use pierre_services::plan_calendar_push::connected_calendars;
use serde::Serialize;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::platform_post::PostSurface;
use crate::services::post_delivery::{
    coach_quiet_hours, say_to_one, Destination, PostAthlete, Said, POST_CLAIM_LEASE,
};

/// The claim subject of the athlete's message.
pub(crate) const SUBJECT_ATHLETE: &str = "workout_credit";

/// The claim subject of the coach's message.
pub(crate) const SUBJECT_COACH: &str = "workout_credit_coach";

/// Longest one sweep walks before it stops starting new users: well inside
/// the request timeout, so the report always comes back.
const SWEEP_BUDGET: Duration = Duration::from_secs(240);

/// Users read per page of the walk.
const PAGE_SIZE: usize = 100;

/// Who a message speaks to: which words, and which claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Audience {
    /// An athlete with an intervals.icu calendar connected.
    Athlete,
    /// A user who holds coach access.
    Coach,
}

impl Audience {
    /// The claim subject this audience's message is told once under.
    const fn subject(self) -> &'static str {
        match self {
            Self::Athlete => SUBJECT_ATHLETE,
            Self::Coach => SUBJECT_COACH,
        }
    }

    /// The catalogue key of this audience's message.
    const fn key(self) -> &'static str {
        match self {
            Self::Athlete => KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
            Self::Coach => KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT,
        }
    }

    /// The audience as the log line names it.
    const fn label(self) -> &'static str {
        match self {
            Self::Athlete => "athlete",
            Self::Coach => "coach",
        }
    }
}

/// What telling one message came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    /// The message was stored, and its claim kept.
    Sent,
    /// An earlier sweep told it, or one running now holds its claim.
    AlreadySent,
    /// The person is inside their quiet hours: the claim was given back.
    Deferred,
    /// Nothing could be said, or the claim could not be read (logged): the
    /// claim, if taken, was given back.
    Failed,
}

/// What one sweep did, as the route answers it: counts only, never an id or
/// an address.
///
/// `skipped` counts users; every other count is of messages, so a coach who
/// is also an athlete with intervals.icu counts twice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) struct WorkoutCreditReport {
    /// Athlete messages stored by this sweep.
    pub athletes_sent: u32,
    /// Coach messages stored by this sweep.
    pub coaches_sent: u32,
    /// Messages an earlier sweep already told, or one running now is telling.
    pub already_sent: u32,
    /// Users the announcement does not concern: no intervals.icu calendar
    /// and no coach access, a deactivated account, or no tenant.
    pub skipped: u32,
    /// Messages held for the person's quiet hours: nothing claimed, and the
    /// next sweep tells them.
    pub deferred: u32,
    /// Messages that could not be said, and users whose tenant or
    /// connections could not be read (logged): any claim taken was given
    /// back, so the next sweep tries again.
    pub failed: u32,
    /// Whether the sweep walked every active user before its budget ran out.
    pub completed: bool,
}

impl WorkoutCreditReport {
    /// Count one message to `audience` that came to `told`.
    fn count(&mut self, audience: Audience, told: Told) {
        let tally = match (told, audience) {
            (Told::Sent, Audience::Athlete) => &mut self.athletes_sent,
            (Told::Sent, Audience::Coach) => &mut self.coaches_sent,
            (Told::AlreadySent, _) => &mut self.already_sent,
            (Told::Deferred, _) => &mut self.deferred,
            (Told::Failed, _) => &mut self.failed,
        };
        *tally = tally.saturating_add(1);
    }

    /// Count one user the announcement does not concern.
    fn skip(&mut self) {
        self.skipped = self.skipped.saturating_add(1);
    }
}

/// Walk every active user once and tell each the announcement they are owed,
/// delivering DM messages through the adapters `resolver` builds.
///
/// # Errors
///
/// `ResourceUnavailable` before anything is claimed when the catalogue has
/// no words for either message in a supported locale: the strings land in
/// contremaitre first. A database error when a page of users cannot be read.
/// A failure for one person is counted in the report, never raised.
pub(crate) async fn announce_workout_credit(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
) -> AppResult<WorkoutCreditReport> {
    require_words(&resources.mcp.messaging_strings_registry)?;
    let deadline = Instant::now() + SWEEP_BUDGET;
    let status = UserStatus::Active.to_string();
    let mut report = WorkoutCreditReport::default();
    let mut cursor = None;
    loop {
        let page = resources
            .common
            .repos
            .users
            .get_by_status_cursor(&status, None, &PaginationParams::forward(cursor, PAGE_SIZE))
            .await?;
        for user in &page.items {
            if Instant::now() >= deadline {
                warn!(
                    ?report,
                    "Workout credit announcement: the sweep's budget ran out; run it again for the rest"
                );
                return Ok(report);
            }
            announce_to(resources, resolver, user, &mut report).await;
        }
        match page.next_cursor {
            Some(next) if page.has_more => cursor = Some(next),
            _ => break,
        }
    }
    report.completed = true;
    info!(
        ?report,
        "Workout credit announcement: the sweep reached every active user"
    );
    Ok(report)
}

/// Refuse the sweep before anything is claimed when the catalogue has no
/// words for either message in some supported locale. Each locale is read
/// on its own, with no fallback, so a person is never told in another
/// language because theirs is missing.
fn require_words(strings: &MessagingStringsRegistry) -> AppResult<()> {
    for audience in [Audience::Athlete, Audience::Coach] {
        for locale in SUPPORTED_LOCALES {
            if strings.get_exact(audience.key(), locale).is_none() {
                warn!(
                    key = audience.key(),
                    locale, "Workout credit announcement: the catalogue has no words for it yet"
                );
                return Err(AppError::new(
                    ErrorCode::ResourceUnavailable,
                    format!(
                        "the catalogue has no words for {} in {locale} yet",
                        audience.key()
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// The message under `key` in `locale`; `None` when the catalogue has no
/// words for it.
fn worded(strings: &MessagingStringsRegistry, key: &str, locale: &str) -> Option<String> {
    let text = strings.get(key, locale);
    (!text.trim().is_empty()).then_some(text)
}

/// Tell `user` every message the announcement owes them, counting each in
/// `report`.
async fn announce_to(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    user: &User,
    report: &mut WorkoutCreditReport,
) {
    if !user.is_active {
        report.skip();
        return;
    }
    let repos = &resources.common.repos;
    let tenant_id = match repos.tenants.first_for_user(user.id).await {
        Ok(Some(tenant_id)) => tenant_id,
        Ok(None) => {
            report.skip();
            return;
        }
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "Workout credit announcement: the user's tenant is unreadable");
            report.count(Audience::Athlete, Told::Failed);
            return;
        }
    };
    let athlete = match keeps_an_intervals_calendar(resources, tenant_id, user.id).await {
        Ok(keeps) => keeps,
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "Workout credit announcement: the user's connections are unreadable");
            report.count(Audience::Athlete, Told::Failed);
            return;
        }
    };
    let audiences: Vec<Audience> = [
        athlete.then_some(Audience::Athlete),
        user.holds_coach_access().then_some(Audience::Coach),
    ]
    .into_iter()
    .flatten()
    .collect();
    if audiences.is_empty() {
        report.skip();
        return;
    }
    let person = PostAthlete {
        user_id: user.id,
        tenant_id,
    };
    let mut quiet = None;
    for audience in audiences {
        let told = tell(resources, resolver, user, person, audience, &mut quiet).await;
        report.count(audience, told);
    }
}

/// Whether `user_id` holds an intervals.icu connection under `tenant_id`
/// that writes a training calendar, as the plan push ranks them
/// ([`connected_calendars`]). A connection through a human coach's link
/// counts: Dravr writes that calendar too. A revoked one does not.
async fn keeps_an_intervals_calendar(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<bool> {
    let connections = resources
        .common
        .repos
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await?;
    let backends: Vec<&str> = connections
        .iter()
        .filter(|connection| connection.status != ConnectionStatus::Revoked)
        .map(|connection| connection.provider.as_str())
        .collect();
    Ok(
        connected_calendars(resources.fitness.provider_registry.as_ref(), &backends)
            .into_iter()
            .any(|backend| user_facing_name(backend) == oauth_providers::INTERVALS_ICU),
    )
}

/// Tell `person` the message for `audience`, once: claim it, hold it for
/// their quiet hours, say it, then keep the claim when it landed or give it
/// back when it did not.
///
/// `quiet` caches whether the person's quiet hours cover now, read at their
/// first claimed message.
async fn tell(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    user: &User,
    person: PostAthlete,
    audience: Audience,
    quiet: &mut Option<bool>,
) -> Told {
    let now = Timestamp::now();
    let token = match claim(resources, person, audience, now).await {
        Claim::Taken(token) => token,
        Claim::Held => return Told::AlreadySent,
        Claim::Failed => return Told::Failed,
    };
    if in_quiet_hours(resources, user, person, now, quiet).await {
        return give_back(resources, person, audience, &token, Told::Deferred).await;
    }
    let Some(surface) = say(resources, resolver, person, audience, now).await else {
        return give_back(resources, person, audience, &token, Told::Failed).await;
    };
    mark_sent(resources, person, audience, &token).await;
    info!(
        audience = audience.label(),
        destination = %surface.destination(),
        user_id = %person.user_id,
        "Workout credit announcement: sent"
    );
    Told::Sent
}

/// Give a claimed message back so the next sweep may say it, log why, and
/// answer `told`: [`Told::Deferred`] for quiet hours, [`Told::Failed`] when
/// nothing could be said.
async fn give_back(
    resources: &ServerContext,
    person: PostAthlete,
    audience: Audience,
    token: &str,
    told: Told,
) -> Told {
    release(resources, person, audience, token).await;
    if matches!(told, Told::Deferred) {
        info!(audience = audience.label(), user_id = %person.user_id, "Workout credit announcement: held for the person's quiet hours");
    } else {
        warn!(audience = audience.label(), user_id = %person.user_id, "Workout credit announcement: nothing could be said; the claim was given back");
    }
    told
}

/// What claiming a person's message gave.
enum Claim {
    /// This sweep holds it, under this token.
    Taken(String),
    /// It was sent before, or another sweep holds it now.
    Held,
    /// The claim could not be read or written; logged.
    Failed,
}

/// Claim `person`'s message for `audience`, so no other sweep says it too.
async fn claim(
    resources: &ServerContext,
    person: PostAthlete,
    audience: Audience,
    now: Timestamp,
) -> Claim {
    let claimed = resources
        .common
        .repos
        .platform_post_claims
        .claim_platform_post_once(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            audience.subject(),
            now - POST_CLAIM_LEASE,
            now,
        )
        .await;
    match claimed {
        Ok(Some(token)) => Claim::Taken(token),
        Ok(None) => Claim::Held,
        Err(e) => {
            warn!(error = %e, audience = audience.label(), user_id = %person.user_id, "Workout credit announcement: the claim could not be taken");
            Claim::Failed
        }
    }
}

/// Whether `person`'s quiet hours cover `now`, read once per person and kept
/// in `quiet` for their second message.
async fn in_quiet_hours(
    resources: &ServerContext,
    user: &User,
    person: PostAthlete,
    now: Timestamp,
    quiet: &mut Option<bool>,
) -> bool {
    if let Some(known) = *quiet {
        return known;
    }
    let zone = resolve_zone(user.timezone.as_deref());
    let known = coach_quiet_hours(resources, person.user_id, person.tenant_id, now, &zone).await;
    *quiet = Some(known);
    known
}

/// Say `audience`'s message to `person` where they read Dravr, in their
/// language. `None` when it could not be said anywhere.
async fn say(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    person: PostAthlete,
    audience: Audience,
    now: Timestamp,
) -> Option<PostSurface> {
    let strings = &resources.mcp.messaging_strings_registry;
    let text = |locale: &str| worded(strings, audience.key(), locale);
    let provenance = Provenance::default();
    let said = Said {
        purpose: PostPurpose::Announcement,
        provenance: &provenance,
    };
    let destination = Destination::resolve(resources, person, now).await;
    say_to_one(resources, resolver, person, destination, &text, said).await
}

/// Keep the claim on a message that landed, so no sweep says it again. A
/// failure is logged: the message was said, and the lease keeps the claim
/// until it expires.
async fn mark_sent(
    resources: &ServerContext,
    person: PostAthlete,
    audience: Audience,
    token: &str,
) {
    let marked = resources
        .common
        .repos
        .platform_post_claims
        .mark_platform_post_posted(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            audience.subject(),
            token,
            Timestamp::now(),
        )
        .await;
    match marked {
        Ok(true) => {}
        Ok(false) => {
            warn!(audience = audience.label(), user_id = %person.user_id, "Workout credit announcement: the claim no longer held its row");
        }
        Err(e) => {
            warn!(error = %e, audience = audience.label(), user_id = %person.user_id, "Workout credit announcement: marking the message sent failed");
        }
    }
}

/// Give back the claim `token` holds on `person`'s message for `audience`,
/// so the next sweep may tell it. A failure is logged: the claim's lease
/// frees it then.
async fn release(resources: &ServerContext, person: PostAthlete, audience: Audience, token: &str) {
    let released = resources
        .common
        .repos
        .platform_post_claims
        .release_platform_post(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            audience.subject(),
            token,
        )
        .await;
    if let Err(e) = released {
        warn!(error = %e, audience = audience.label(), user_id = %person.user_id, "Workout credit announcement: giving the claim back failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_audience_is_claimed_under_its_own_subject_and_words() {
        assert_ne!(
            Audience::Athlete.subject(),
            Audience::Coach.subject(),
            "bug: a coach who is also an athlete would be told only one message"
        );
        assert_ne!(
            Audience::Athlete.key(),
            Audience::Coach.key(),
            "bug: the athlete and the coach would read the same words"
        );
    }

    #[test]
    fn the_report_counts_sends_by_audience_and_the_rest_together() {
        let mut report = WorkoutCreditReport::default();
        report.count(Audience::Athlete, Told::Sent);
        report.count(Audience::Coach, Told::Sent);
        report.count(Audience::Coach, Told::Sent);
        report.count(Audience::Athlete, Told::AlreadySent);
        report.count(Audience::Coach, Told::AlreadySent);
        report.count(Audience::Coach, Told::Deferred);
        report.count(Audience::Athlete, Told::Failed);
        report.skip();
        assert_eq!(
            report,
            WorkoutCreditReport {
                athletes_sent: 1,
                coaches_sent: 2,
                already_sent: 2,
                skipped: 1,
                deferred: 1,
                failed: 1,
                completed: false,
            },
            "bug: a message was counted under the wrong tally"
        );
    }

    #[test]
    fn a_blank_catalogue_entry_is_no_words() {
        let strings = MessagingStringsRegistry::new();
        strings.update(
            KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
            "en",
            "  ".to_owned(),
            String::new(),
        );
        assert_eq!(
            worded(
                &strings,
                KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
                "en"
            ),
            None,
            "bug: a blank entry reads as words"
        );
        strings.update(
            KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
            "en",
            "Workouts now end in · Dravr".to_owned(),
            String::new(),
        );
        assert_eq!(
            worded(
                &strings,
                KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
                "en"
            )
            .as_deref(),
            Some("Workouts now end in · Dravr"),
            "bug: the catalogue's words are not read as written"
        );
    }
}

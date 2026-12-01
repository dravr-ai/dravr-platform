// ABOUTME: One morning of the unusual-break routine: the reading under the athlete's grant, and the message written from its counts
// ABOUTME: No model turn; one message per break, to the athlete alone, and nothing read while they share with a human coach

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The unusual-break routine fires (carnet#1793, carnet#1797, ADR-036).
//!
//! Every morning, for an athlete who turned it on, the routine scores their
//! current break against their own last weeks and tells them, once per
//! break, when it is longer than any before it.
//!
//! ## The reading comes before the gates
//!
//! [`read_morning`] runs before quiet hours, the conversation rule and the
//! daily cap. Most mornings there is nothing to say, and a detector with
//! nothing to say must not be deferred three times by a conversation or
//! recorded as held: only a morning with a finding meets the gates.
//!
//! | The morning | [`Reading`] |
//! |---|---|
//! | the row is no longer a grant | quiet, skipped; nothing read |
//! | the athlete shares with a human coach | quiet, skipped; nothing read |
//! | a source to reconnect, or the read was cut | quiet, skipped |
//! | under 4 weeks of history | quiet, skipped |
//! | a usual break, or none | quiet, empty |
//! | unusual, and they declared a pause in a check-in | quiet, empty |
//! | unusual, already told for this break | quiet, empty |
//! | unusual, no sync covers their local midnight | wait |
//! | unusual, data fresh | speak |
//!
//! ## Nothing without the grant
//!
//! The read takes a [`BaselineGrant`], built only from the active routine
//! row, and a [`SelfCoached`](pierre_services::coach_sharing::SelfCoached)
//! proof, read at this firing: without either there is no call to make. Both
//! are read again before the message is written, so a pause that lands while
//! a firing runs posts nothing ([`NudgeRun::Withdrawn`]), and neither does a
//! share with a human coach that began meanwhile ([`NudgeRun::StandingBy`]).
//!
//! ## Once per break
//!
//! The break is claimed by its last training day, before the gates
//! ([`RoutineClaim::once`]). A gate that holds or defers the firing gives the
//! claim back; a message that landed keeps it for good, so the same break is
//! never told twice, and a new session starts a new one.
//!
//! ## The message
//!
//! Written by the server from cageux's five figures and nothing else
//! ([`nudge_text`]): counts and the last training day, never a percentage,
//! a load figure or a guess at why. It lands where the athlete last wrote
//! from, or in their app thread with a push, as a platform-authored row
//! carrying the provenance of the activities it counted.

use std::sync::Arc;

use dravr_cageux::training_gap::TrainingGapReading;
use dravr_tronc::dates::civil_clock::format_civil_day;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_PLATFORM_POST_BASELINE_NUDGE_CLOSE,
    KEY_PLATFORM_POST_BASELINE_NUDGE_DAYS, KEY_PLATFORM_POST_BASELINE_NUDGE_DAYS_ONE,
    KEY_PLATFORM_POST_BASELINE_NUDGE_MESSAGE, KEY_PLATFORM_POST_BASELINE_NUDGE_MESSAGE_NO_BREAK,
    KEY_PLATFORM_POST_BASELINE_NUDGE_RATE, KEY_PLATFORM_POST_BASELINE_NUDGE_RATE_ONE,
};
use pierre_core::models::{
    BaselineGrant, DoorTopic, NotificationRoom, PostPurpose, Routine, RunOutcome,
};
use pierre_core::transport::Transport;
use pierre_providers::ai_scope::{self, Provenance};
use pierre_services::coach_sharing::{self_coached, SelfCoached};
use pierre_services::commitment_sweep::data_covers_window;
use pierre_services::notification_door::DoorResolver;
use pierre_tool_runtime::commitment_refresh::refresh_commitment_activities;
use pierre_tool_runtime::own_break_check::{check_own_breaks, OwnBreak, OwnBreakRequest};
use pierre_tool_runtime::ToolRuntime;
use tracing::{debug, info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::platform_post::PostSurface;
use crate::services::post_delivery::{linked_dms, say_to_one, LinkedDms, PostAthlete, Said};
use crate::services::routine_claim::{ClaimRefusal, RoutineClaim};

/// An unusual break, claimed and ready to be told.
pub(crate) struct BreakFinding<'a> {
    /// The break, as cageux read it.
    pub reading: TrainingGapReading,
    /// The routine's claim on that break, already taken.
    pub claim: RoutineClaim<'a>,
    /// What the reading was derived from, for the row the message is stored
    /// as.
    pub provenance: Provenance,
}

/// What one morning's reading came to.
pub(crate) enum Reading<'a> {
    /// There is an unusual break to tell: on to the gates.
    Speak(BreakFinding<'a>),
    /// Nothing to say this morning; how its run is recorded.
    Quiet(RunOutcome),
    /// There may be a break to tell, and the data is not fresh enough to
    /// believe it: a refresh was asked for.
    Wait,
}

/// What telling a finding did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NudgeRun {
    /// The message was stored on that surface, and the break's claim kept.
    Posted(PostSurface),
    /// Nothing could be said (no thread, no words in the athlete's
    /// language): the claim was released.
    Unattempted,
    /// The routine was turned off while the firing ran: nothing was written
    /// and the claim was released.
    Withdrawn,
    /// The athlete began sharing their training with a human coach while
    /// the firing ran, or their groups could not be read: nothing was
    /// written and the claim was released.
    StandingBy,
}

/// Read `routine`'s morning at `now`, on its owner's clock `zone`.
///
/// Every failure to read is a quiet morning (logged), never a finding: an
/// unreadable membership, connection or activity cache says nothing.
pub(crate) async fn read_morning<'a>(
    resources: &'a Arc<ServerContext>,
    routine: &Routine,
    zone: &Zone,
    now: Timestamp,
) -> Reading<'a> {
    let (grant, reading, provenance) = match unusual_break(resources, routine, zone, now).await {
        Ok(found) => found,
        Err(quiet) => return Reading::Quiet(quiet),
    };
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
    // The break is known by its last training day: told once, and again
    // only after a session ends it.
    let key = format!("break:{}", reading.last_session);
    let claim = match RoutineClaim::once(resources, routine, &key, now).await {
        Ok(claim) => claim,
        Err(ClaimRefusal::AlreadyClaimed) => return Reading::Quiet(RunOutcome::Empty),
        Err(ClaimRefusal::Failed) => return Reading::Quiet(RunOutcome::Skipped),
    };
    if !fresh_since_midnight(resources, &grant, zone, now).await {
        claim.release().await;
        ask_for_refresh(&runtime, &grant, zone, &reading).await;
        return Reading::Wait;
    }
    Reading::Speak(BreakFinding {
        reading,
        claim,
        provenance,
    })
}

/// The athlete's grant and the proof that no human coach receives their
/// training, read now; `None` (logged) without either, and then nothing of
/// theirs may be read.
async fn standing_grant(
    resources: &ServerContext,
    routine: &Routine,
) -> Option<(BaselineGrant, SelfCoached)> {
    let Some(grant) = BaselineGrant::of(routine) else {
        debug!(routine_id = %routine.id, "Unusual breaks: the row is not a grant; nothing read");
        return None;
    };
    match self_coached(&resources.common.repos, grant.athlete()).await {
        Ok(Some(alone)) => Some((grant, alone)),
        Ok(None) => {
            debug!(routine_id = %routine.id, "Unusual breaks: standing by, the athlete shares with a human coach; nothing read");
            None
        }
        Err(e) => {
            warn!(error = %e, routine_id = %routine.id, "Unusual breaks: the athlete's groups are unreadable; nothing read");
            None
        }
    }
}

/// The unusual break `routine`'s owner is in at `now`, with the grant it was
/// read under and what it was derived from; otherwise how the quiet morning
/// is recorded.
///
/// Every failure to read is a quiet morning (logged), never a finding.
async fn unusual_break(
    resources: &Arc<ServerContext>,
    routine: &Routine,
    zone: &Zone,
    now: Timestamp,
) -> Result<(BaselineGrant, TrainingGapReading, Provenance), RunOutcome> {
    let Some((grant, alone)) = standing_grant(resources, routine).await else {
        return Err(RunOutcome::Skipped);
    };
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
    let provenance = Provenance::default();
    let request = OwnBreakRequest {
        grant: &grant,
        alone: &alone,
        zone,
        today: zone.date_at(now),
        thresholds: &resources.common.config.coach_home,
    };
    // Served to the athlete's own surfaces, by a job of the platform's, as
    // the morning brief declares its roster read.
    let read = ai_scope::tracking(provenance.clone(), check_own_breaks(&runtime, request));
    let found = ai_scope::serve_over(Transport::PlatformJob, read)
        .await
        .map_err(|e| {
            warn!(error = %e, routine_id = %routine.id, "Unusual breaks: the athlete's training days are unreadable");
            RunOutcome::Skipped
        })?;
    match found {
        OwnBreak::Unusual(reading) => Ok((grant, reading, provenance)),
        OwnBreak::Usual | OwnBreak::Declared(_) => Err(RunOutcome::Empty),
        OwnBreak::Unreadable | OwnBreak::NotEnoughHistory => Err(RunOutcome::Skipped),
    }
}

/// Whether a sync of the athlete's activities covers their local midnight:
/// only then is an empty stretch a break and not sessions still to arrive.
/// An unreadable freshness reads as stale (logged).
async fn fresh_since_midnight(
    resources: &ServerContext,
    grant: &BaselineGrant,
    zone: &Zone,
    now: Timestamp,
) -> bool {
    let Ok(midnight) = zone.start_of_day(zone.date_at(now)) else {
        warn!("Unusual breaks: the athlete's local midnight is out of range");
        return false;
    };
    match resources
        .common
        .repos
        .activity_cache
        .latest_activity_sync_any(grant.athlete(), &grant.tenant_id())
        .await
    {
        Ok(last_sync) => data_covers_window(last_sync, midnight),
        Err(e) => {
            warn!(error = %e, "Unusual breaks: the sync freshness is unreadable");
            false
        }
    }
}

/// Refresh the athlete's activities from their last training day on, so the
/// next try reads a cache that caught up.
///
/// Awaited: the firing runs inside the wake Cloud Tasks delivers, and a
/// fetch left running after it answers would run on an instance with no CPU
/// (carnet#1352).
async fn ask_for_refresh(
    runtime: &Arc<dyn ToolRuntime>,
    grant: &BaselineGrant,
    zone: &Zone,
    reading: &TrainingGapReading,
) {
    let Ok(since) = zone.start_of_day(reading.last_session) else {
        return;
    };
    let started = refresh_commitment_activities(
        runtime,
        grant.athlete(),
        grant.tenant_id(),
        since.epoch_seconds(),
    )
    .await;
    info!(
        started,
        "Unusual breaks: the cache does not cover this morning; a refresh was asked for"
    );
}

/// Tell `finding` to `routine`'s owner at `now`: write the message from its
/// counts, deliver it, and keep the break's claim when it landed.
pub(crate) async fn run_baseline_nudge(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    routine: &Routine,
    finding: BreakFinding<'_>,
    now: Timestamp,
) -> NudgeRun {
    let BreakFinding {
        reading,
        claim,
        provenance,
    } = finding;
    if let Some(stopped) = stopped_meanwhile(resources, routine).await {
        claim.release().await;
        return stopped;
    }
    let athlete = PostAthlete {
        user_id: routine.owner_user_id,
        tenant_id: routine.tenant_id,
    };
    let strings = &resources.mcp.messaging_strings_registry;
    let text = |locale: &str| nudge_text(strings, locale, &reading);
    let dms = through_the_door(
        resources,
        athlete,
        linked_dms(resources, athlete, now).await,
        now,
    )
    .await;
    let said = Said {
        purpose: PostPurpose::Routine,
        provenance: &provenance,
        push: true,
    };
    let Some(surface) = say_to_one(resources, resolver, athlete, dms, &text, said).await else {
        claim.release().await;
        return NudgeRun::Unattempted;
    };
    claim.mark_posted(now).await;
    NudgeRun::Posted(surface)
}

/// Whether the firing must write nothing after all, read just before the
/// write: the routine was turned off since the reading
/// ([`NudgeRun::Withdrawn`]), or the athlete began sharing with a human coach
/// ([`NudgeRun::StandingBy`]). `None` when both still stand.
///
/// Whatever cannot be read stops the write (logged): an unreadable row is
/// no grant, and an unreadable membership is never read as no coach.
async fn stopped_meanwhile(resources: &ServerContext, routine: &Routine) -> Option<NudgeRun> {
    let repos = &resources.common.repos;
    let still_granted = match repos.routines.routine(routine.tenant_id, routine.id).await {
        Ok(row) => row.as_ref().and_then(BaselineGrant::of).is_some(),
        Err(e) => {
            warn!(error = %e, routine_id = %routine.id, "Unusual breaks: the routine is unreadable before the message; nothing written");
            false
        }
    };
    if !still_granted {
        return Some(NudgeRun::Withdrawn);
    }
    let still_alone = match self_coached(repos, routine.owner_user_id).await {
        Ok(alone) => alone.is_some(),
        Err(e) => {
            warn!(error = %e, routine_id = %routine.id, "Unusual breaks: the athlete's groups are unreadable before the message; nothing written");
            false
        }
    };
    (!still_alone).then_some(NudgeRun::StandingBy)
}

/// The DMs the message may take, as the athlete's notification door for
/// their own room allows: none when the door is the app, every one
/// otherwise.
///
/// An unreadable door keeps them all: the message still lands.
async fn through_the_door(
    resources: &ServerContext,
    athlete: PostAthlete,
    dms: LinkedDms,
    now: Timestamp,
) -> LinkedDms {
    let doors = DoorResolver::new(Arc::clone(&resources.common.repos));
    let reach = doors
        .reach_at(
            athlete.user_id,
            athlete.tenant_id,
            NotificationRoom::Personal,
            DoorTopic::Message,
            now,
        )
        .await;
    match reach {
        Ok(reach) if !reach.chat => LinkedDms {
            open: None,
            held: Vec::new(),
        },
        Ok(_) => dms,
        Err(e) => {
            warn!(error = %e, "Unusual breaks: the athlete's notification door is unreadable; every DM stays a destination");
            dms
        }
    }
}

/// The message for `reading` in `locale`; `None` when the catalogue has no
/// words for a line it needs.
///
/// Three lines: the break against the longest one before it and the last
/// training day; how often the athlete usually trains, left out when the
/// rate rounds to none; and the closing lines. A daily trainer's longest
/// earlier break is none at all, said in a sentence of its own, never as
/// "0 days".
#[must_use]
pub(crate) fn nudge_text(
    strings: &MessagingStringsRegistry,
    locale: &str,
    reading: &TrainingGapReading,
) -> Option<String> {
    let days = |count: u32| {
        if count == 1 {
            strings.get(KEY_PLATFORM_POST_BASELINE_NUDGE_DAYS_ONE, locale)
        } else {
            strings.render(
                KEY_PLATFORM_POST_BASELINE_NUDGE_DAYS,
                locale,
                &[&count.to_string()],
            )
        }
    };
    let weeks = reading.weeks_of_history.to_string();
    let last_session = format_civil_day(reading.last_session, locale);
    let current = days(reading.break_days);
    let finding = if reading.longest_previous_break == 0 {
        strings.render(
            KEY_PLATFORM_POST_BASELINE_NUDGE_MESSAGE_NO_BREAK,
            locale,
            &[&current, &weeks, &last_session],
        )
    } else {
        strings.render(
            KEY_PLATFORM_POST_BASELINE_NUDGE_MESSAGE,
            locale,
            &[
                &current,
                &weeks,
                &days(reading.longest_previous_break),
                &last_session,
            ],
        )
    };
    let rate = match reading.days_per_week {
        0 => None,
        1 => Some(strings.get(KEY_PLATFORM_POST_BASELINE_NUDGE_RATE_ONE, locale)),
        rate => Some(strings.render(
            KEY_PLATFORM_POST_BASELINE_NUDGE_RATE,
            locale,
            &[&rate.to_string()],
        )),
    };
    let close = strings.get(KEY_PLATFORM_POST_BASELINE_NUDGE_CLOSE, locale);
    let blank = |line: &String| line.trim().is_empty();
    if blank(&current) || blank(&finding) || blank(&close) || rate.as_ref().is_some_and(blank) {
        warn!(
            locale,
            "Unusual breaks: the catalogue has no words for the message; nothing said"
        );
        return None;
    }
    Some(
        [Some(finding), rate, Some(close)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::CivilDate;

    use super::*;

    const LOCALES: [&str; 5] = ["en", "fr", "de", "es", "pt"];

    fn reading(break_days: u32, longest: u32, per_week: u32) -> TrainingGapReading {
        TrainingGapReading {
            last_session: CivilDate::from_ymd(2026, 11, 20).expect("a date"),
            break_days,
            longest_previous_break: longest,
            days_per_week: per_week,
            weeks_of_history: 8,
        }
    }

    /// The message in every locale the catalogue ships.
    fn in_every_locale(reading: &TrainingGapReading) -> Vec<(&'static str, String)> {
        let strings = MessagingStringsRegistry::new();
        LOCALES
            .into_iter()
            .map(|locale| {
                let text = nudge_text(&strings, locale, reading)
                    .unwrap_or_else(|| panic!("bug: the message has no words in {locale}"));
                (locale, text)
            })
            .collect()
    }

    #[test]
    fn the_message_carries_counts_and_never_a_percentage_or_a_health_word() {
        // The framing rule of Unusual Training Breaks: counts and context,
        // never a percentage and never a guess at health.
        const HEALTH: [&str; 24] = [
            "injur",
            "risk",
            "ill",
            "sick",
            "fatigue",
            "tired",
            "bless",
            "risque",
            "malad",
            "fatigu",
            "verletz",
            "risiko",
            "krank",
            "müd",
            "lesi",
            "riesgo",
            "enferm",
            "cansa",
            "risco",
            "doen",
            "overtrain",
            "surentra",
            "übertrain",
            "sobreentren",
        ];
        for (locale, text) in in_every_locale(&reading(6, 3, 4)) {
            assert!(
                !text.contains('%'),
                "bug: the {locale} message carries a percentage: {text}"
            );
            let lowered = text.to_lowercase();
            for word in HEALTH {
                assert!(
                    !lowered
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|said| said.starts_with(word)),
                    "bug: the {locale} message guesses at health with `{word}`: {text}"
                );
            }
            for figure in ["6", "3", "8", "4"] {
                assert!(
                    text.contains(figure),
                    "bug: the {locale} message lost the count {figure}: {text}"
                );
            }
        }
    }

    #[test]
    fn a_daily_trainer_reads_no_earlier_break_never_zero_days() {
        let daily = reading(4, 0, 7);
        for (locale, text) in in_every_locale(&daily) {
            // The last training day is a date, and a date may hold a zero.
            let text = text.replace(&format_civil_day(daily.last_session, locale), "");
            assert!(
                !text.contains('0'),
                "bug: the {locale} message tells a daily trainer their longest break was 0 days: {text}"
            );
            assert!(
                text.contains('4') && text.contains('8'),
                "bug: the {locale} message for a daily trainer lost the break or the weeks: {text}"
            );
        }
    }

    #[test]
    fn one_day_is_singular() {
        let strings = MessagingStringsRegistry::new();
        let text = nudge_text(&strings, "en", &reading(3, 1, 1)).expect("an English message");
        assert!(
            text.contains("the longest was 1 day."),
            "bug: a longest break of one day is not singular: {text}"
        );
        assert!(
            text.contains("You usually train 1 day a week."),
            "bug: a rate of one day a week is not singular: {text}"
        );
        assert!(
            text.contains("no session for 3 days"),
            "bug: a break of three days is not plural: {text}"
        );
    }

    #[test]
    fn the_rate_line_is_left_out_when_it_rounds_to_none() {
        let strings = MessagingStringsRegistry::new();
        let with = nudge_text(&strings, "en", &reading(6, 3, 4)).expect("an English message");
        let without = nudge_text(&strings, "en", &reading(6, 3, 0)).expect("an English message");
        assert_eq!(
            (with.lines().count(), without.lines().count()),
            (3, 2),
            "bug: a rate that rounds to none still writes its line, or a real one lost it"
        );
        assert!(
            !without.contains("usually train"),
            "bug: an athlete whose rate rounds to none is told they usually train 0 days: {without}"
        );
    }

    #[test]
    fn no_words_in_the_catalogue_says_nothing() {
        let strings = MessagingStringsRegistry::new();
        strings.update(
            KEY_PLATFORM_POST_BASELINE_NUDGE_CLOSE,
            "en",
            String::new(),
            String::new(),
        );
        assert_eq!(
            nudge_text(&strings, "en", &reading(6, 3, 4)),
            None,
            "bug: a message was written though the catalogue has no words for its closing lines"
        );
    }
}

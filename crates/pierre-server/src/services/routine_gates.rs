// ABOUTME: The gates every unprompted post passes: silence, quiet hours, a conversation, the daily cap, a rest after withheld turns
// ABOUTME: Each reads the firing's own policy, so a scheduled routine waits where one an activity fired is skipped

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The gates (ADR-036, carnet#1795).
//!
//! [`gate`] runs them in one order for every firing, and says what caught it
//! and what to do about it ([`GatePolicy`], decided per kind and trigger by
//! [`pierre_core::models::RoutineKind::gates`]). A gate the policy does not
//! apply to the firing is not read:
//!
//! 1. **Silence** (carnet#2020). The time since the recipient last wrote
//!    anything of their own, or since their account was made when they never
//!    did. Past [`SILENCE_PAUSES_AFTER`] every firing is held. Past
//!    [`SILENCE_SLOWS_AFTER`] a post the platform starts on its own
//!    ([`Silence::Started`]) goes out only while none has landed since that
//!    week began, and one the recipient asked for ([`Silence::Asked`]) goes
//!    out with the reminder that it will pause ([`Gate::Open`]'s `remind`).
//!    Silence never defers: only the recipient's next turn ends it.
//! 2. **Quiet hours.** The rule that holds a coach push holds a post.
//! 3. **Not mid-conversation.** The recipient wrote within
//!    [`CONVERSATION_QUIET`]: anywhere of their own
//!    ([`ConversationReach::AnySurface`]), or only in the conversations the
//!    post could land in ([`ConversationReach::Destinations`], the newest
//!    [`RECENT_MESSAGES`] of each). The narrower read is the landing
//!    reaction's: an athlete writing to another agent is not in the
//!    conversation the reaction would join.
//! 4. **The daily cap.** At most [`ATHLETE_DAILY_CAP`] unprompted posts a
//!    local day, counted across every sender that marks a claim posted,
//!    except a coach's routine an athlete's activity fired
//!    ([`pierre_core::models::PostPurpose::RoutineAboutAthlete`]). A firing
//!    the cap catches is never deferred: tomorrow is another slot.
//! 5. **A rest after withheld turns** (carnet#2021). A routine whose last
//!    [`WITHHELD_BEFORE_REST`] turns were all withheld rests until
//!    [`REST_AFTER_WITHHELD`] after the last of them: each of those turns was
//!    a model call nobody read. Held and skipped runs ran no turn and are
//!    passed over; a post, or a turn with nothing to report, ends the run of
//!    withheld ones.
//!
//! The engine acts on the answer: it defers or drops a scheduled firing, and
//! skips one an activity fired.

use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ConversationReach, DailyCap, GatePolicy, Routine, RoutineRun, RunOutcome, Silence, TenantId,
    WhenCaught,
};
use pierre_core::transport::TransportPolicy;
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::post_delivery::coach_quiet_hours;
use crate::services::routine_engine::{
    HoldReason, ATHLETE_DAILY_CAP, CONVERSATION_QUIET, SILENCE_PAUSES_AFTER, SILENCE_SLOWS_AFTER,
};

/// How many of a routine's turns in a row may be withheld before it rests
/// (carnet#2021).
const WITHHELD_BEFORE_REST: usize = 3;

/// How long a routine rests after its last withheld turn, once
/// [`WITHHELD_BEFORE_REST`] of them came in a row.
const REST_AFTER_WITHHELD: Elapsed = Elapsed::days(7);

/// The newest messages read per conversation when the conversation gate
/// reads only where a post could land.
const RECENT_MESSAGES: i64 = 10;

/// What the gates said about one firing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Nothing holds it.
    Open {
        /// Set when the recipient asked for the post and is in their second
        /// silent week: they are owed the reminder that it will pause
        /// ([`crate::services::silence_reminder::remind`]), before it goes
        /// out.
        remind: Option<SilentSince>,
    },
    /// A gate caught it.
    Caught {
        /// Which gate.
        reason: HoldReason,
        /// What the firing's policy does about it.
        then: WhenCaught,
    },
}

/// The instant a recipient's silence began: their last turn, or their
/// account's creation when they never wrote. It names the silent spell, so a
/// reminder is owed once per spell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SilentSince(pub Timestamp);

/// Whom a firing would post to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Recipient<'r> {
    /// The tenant the post is made in.
    pub tenant_id: TenantId,
    /// The recipient.
    pub user_id: Uuid,
    /// Their own clock.
    pub zone: &'r Zone,
    /// The conversations the post could land in; read only under
    /// [`ConversationReach::Destinations`].
    pub destinations: &'r [&'r str],
}

/// Silence, then quiet hours, then the conversation rule, then the cap, as
/// `policy` says, then `routine`'s rest.
///
/// # Errors
///
/// A database error when the recipient's writing, their account, their posts
/// or the routine's runs cannot be read, or their local midnight is out of
/// range.
pub(crate) async fn gate(
    resources: &ServerContext,
    routine: &Routine,
    who: Recipient<'_>,
    policy: GatePolicy,
    now: Timestamp,
) -> AppResult<Gate> {
    let remind = match silence(resources, who, policy.silence, now).await? {
        Heard::Passes(remind) => remind,
        Heard::Holds(reason) => {
            return Ok(Gate::Caught {
                reason,
                then: WhenCaught::Skip,
            })
        }
    };
    if let Some(then) = policy.quiet_hours {
        if coach_quiet_hours(resources, who.user_id, who.tenant_id, now, who.zone).await {
            return Ok(Gate::Caught {
                reason: HoldReason::QuietHours,
                then,
            });
        }
    }
    if let Some(then) = policy.conversation {
        if writing(resources, who, policy.reach, now).await? {
            return Ok(Gate::Caught {
                reason: HoldReason::MidConversation,
                then,
            });
        }
    }
    if policy.cap == DailyCap::Held {
        let midnight = who
            .zone
            .start_of_day(who.zone.date_at(now))
            .map_err(|e| AppError::internal(format!("the recipient's local midnight: {e}")))?;
        let landed = resources
            .common
            .repos
            .platform_post_claims
            .platform_posts_landed_since(who.tenant_id, who.user_id, midnight)
            .await?;
        if landed >= ATHLETE_DAILY_CAP {
            return Ok(Gate::Caught {
                reason: HoldReason::DailyCap,
                then: WhenCaught::Skip,
            });
        }
    }
    if resting(resources, routine, now).await? {
        return Ok(Gate::Caught {
            reason: HoldReason::Resting,
            then: WhenCaught::Skip,
        });
    }
    Ok(Gate::Open { remind })
}

/// Whether `routine` rests at `now`, as [`rests`] reads its latest turns.
async fn resting(resources: &ServerContext, routine: &Routine, now: Timestamp) -> AppResult<bool> {
    let turns = resources
        .common
        .repos
        .routine_runs
        .recent_turns(
            routine.tenant_id,
            routine.id,
            u32::try_from(WITHHELD_BEFORE_REST).unwrap_or(u32::MAX),
        )
        .await?;
    Ok(rests(&turns, now))
}

/// Whether a routine whose runs, newest first, are `runs` rests at `now`: its
/// last [`WITHHELD_BEFORE_REST`] turns were all withheld, the last less than
/// [`REST_AFTER_WITHHELD`] before `now`. A held or skipped run ran no turn and
/// is passed over; a post or an empty turn ends the run of withheld ones.
fn rests<'run>(runs: impl IntoIterator<Item = &'run RoutineRun>, now: Timestamp) -> bool {
    let turns: Vec<&RoutineRun> = runs
        .into_iter()
        .filter(|run| {
            matches!(
                run.outcome,
                RunOutcome::Posted | RunOutcome::Withheld | RunOutcome::Empty
            )
        })
        .take(WITHHELD_BEFORE_REST)
        .collect();
    turns.len() == WITHHELD_BEFORE_REST
        && turns.iter().all(|run| run.outcome == RunOutcome::Withheld)
        && turns
            .first()
            .is_some_and(|last| now - last.ran_at < REST_AFTER_WITHHELD)
}

/// What the recipient's silence did to one firing.
enum Heard {
    /// It passes, owed the reminder that it will pause when set.
    Passes(Option<SilentSince>),
    /// It is held, for that reason.
    Holds(HoldReason),
}

/// What the recipient's silence does to a firing under `rule`.
///
/// A recipient whose account cannot be found in their tenant is not read as
/// silent: whatever runs the firing finds the account gone.
async fn silence(
    resources: &ServerContext,
    who: Recipient<'_>,
    rule: Silence,
    now: Timestamp,
) -> AppResult<Heard> {
    if rule == Silence::Exempt {
        return Ok(Heard::Passes(None));
    }
    let Some(since) = silent_since(resources, who).await? else {
        return Ok(Heard::Passes(None));
    };
    let silent = now - since;
    if silent >= SILENCE_PAUSES_AFTER {
        return Ok(Heard::Holds(HoldReason::SilentTwoWeeks));
    }
    if silent < SILENCE_SLOWS_AFTER {
        return Ok(Heard::Passes(None));
    }
    match rule {
        Silence::Asked => Ok(Heard::Passes(Some(SilentSince(since)))),
        Silence::Started => {
            let landed = resources
                .common
                .repos
                .platform_post_claims
                .platform_posts_landed_since(
                    who.tenant_id,
                    who.user_id,
                    since + SILENCE_SLOWS_AFTER,
                )
                .await?;
            Ok(if landed == 0 {
                Heard::Passes(None)
            } else {
                Heard::Holds(HoldReason::SilentWeek)
            })
        }
        Silence::Exempt => Ok(Heard::Passes(None)),
    }
}

/// When the recipient's silence began: their last turn of their own, or
/// their account's creation when they never wrote. `None` when the account
/// is not found in the recipient's tenant.
async fn silent_since(
    resources: &ServerContext,
    who: Recipient<'_>,
) -> AppResult<Option<Timestamp>> {
    let repos = &resources.common.repos;
    if let Some(wrote) = repos
        .chat
        .user_last_wrote_at(who.tenant_id, who.user_id)
        .await?
    {
        return Ok(Some(wrote));
    }
    Ok(repos
        .users
        .get(who.user_id, who.tenant_id)
        .await?
        .map(|user| user.created_at))
}

/// Whether the recipient wrote within [`CONVERSATION_QUIET`], where `reach`
/// says to look.
async fn writing(
    resources: &ServerContext,
    who: Recipient<'_>,
    reach: ConversationReach,
    now: Timestamp,
) -> AppResult<bool> {
    match reach {
        ConversationReach::AnySurface => {
            resources
                .common
                .repos
                .chat
                .user_wrote_since(who.tenant_id, who.user_id, now - CONVERSATION_QUIET)
                .await
        }
        ConversationReach::Destinations => Ok(wrote_where_it_lands(resources, who, now).await),
    }
}

/// Whether the recipient wrote within [`CONVERSATION_QUIET`] in any of the
/// conversations the post could land in.
///
/// A conversation that cannot be read (logged) counts as quiet: the live
/// reply reads the same store, so an unreadable one is not a conversation in
/// progress.
pub(crate) async fn wrote_where_it_lands(
    resources: &ServerContext,
    who: Recipient<'_>,
    now: Timestamp,
) -> bool {
    let user = who.user_id.to_string();
    for conversation in who.destinations {
        // FirstPartyOnly admits every row: the strictest stamp is readable.
        let messages = match resources
            .common
            .repos
            .chat
            .get_recent_messages(
                conversation,
                &user,
                who.tenant_id,
                RECENT_MESSAGES,
                TransportPolicy::FirstPartyOnly,
            )
            .await
        {
            Ok(messages) => messages,
            Err(e) => {
                warn!(error = %e, "Routines: recent messages unreadable");
                continue;
            }
        };
        let wrote_lately = messages
            .iter()
            .filter(|message| message.role == "user")
            .filter_map(|message| Timestamp::parse_from_rfc3339(&message.created_at).ok())
            .any(|at| now - at < CONVERSATION_QUIET);
        if wrote_lately {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use pierre_core::models::LeftOut;

    use super::*;

    fn now() -> Timestamp {
        Timestamp::from_epoch_millis(1_765_000_000_000).expect("an instant in range")
    }

    /// A run that ended `outcome` `hours_ago` hours before [`now`].
    fn ran(outcome: RunOutcome, hours_ago: i64) -> RoutineRun {
        let ran_at = now() - Elapsed::hours(hours_ago);
        RoutineRun {
            slot: ran_at,
            ran_at,
            outcome,
            items: 0,
            left_out: LeftOut::default(),
        }
    }

    #[test]
    fn three_withheld_turns_in_a_row_rest_the_routine_until_a_week_after_the_last() {
        let runs = [
            ran(RunOutcome::Withheld, 24),
            ran(RunOutcome::Withheld, 48),
            ran(RunOutcome::Withheld, 72),
        ];
        assert!(
            rests(runs.iter(), now()),
            "bug: three withheld turns in a row did not rest the routine"
        );
        // The last withheld turn ran a day before `now`: its week ends six
        // days after `now`.
        assert!(
            rests(runs.iter(), now() + Elapsed::days(6) - Elapsed::minutes(1)),
            "bug: the routine woke before a week had passed since its last withheld turn"
        );
        assert!(
            !rests(runs.iter(), now() + Elapsed::days(6)),
            "bug: the routine still rests a week after its last withheld turn"
        );
        assert!(
            !rests(runs.iter().take(2), now()),
            "bug: two withheld turns rested the routine"
        );
    }

    #[test]
    fn held_and_skipped_runs_between_withheld_turns_are_passed_over() {
        let runs = [
            ran(RunOutcome::Held, 1),
            ran(RunOutcome::Withheld, 24),
            ran(RunOutcome::Skipped, 36),
            ran(RunOutcome::Withheld, 48),
            ran(RunOutcome::Held, 60),
            ran(RunOutcome::Withheld, 72),
        ];
        assert!(
            rests(runs.iter(), now()),
            "bug: a run that ran no turn broke the run of withheld turns"
        );
    }

    #[test]
    fn a_post_or_an_empty_turn_ends_the_run_of_withheld_ones() {
        for ending in [RunOutcome::Posted, RunOutcome::Empty] {
            let between = [
                ran(RunOutcome::Withheld, 24),
                ran(RunOutcome::Withheld, 48),
                ran(ending, 60),
                ran(RunOutcome::Withheld, 72),
            ];
            assert!(
                !rests(between.iter(), now()),
                "bug: a turn that ended {} did not end the run of withheld ones",
                ending.as_str()
            );
            let newest = [
                ran(ending, 12),
                ran(RunOutcome::Withheld, 24),
                ran(RunOutcome::Withheld, 48),
                ran(RunOutcome::Withheld, 72),
            ];
            assert!(
                !rests(newest.iter(), now()),
                "bug: a routine rests although its latest turn ended {}",
                ending.as_str()
            );
        }
    }
}

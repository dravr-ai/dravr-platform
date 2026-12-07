// ABOUTME: The reaction to a workout a live sync just landed, posted once a day or once per ride: the landing kind's action
// ABOUTME: Resolves activity_landed.* for the athlete, claims the landing, and posts read-only through PlatformPost

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The reaction when a workout syncs (carnet#1486).
//!
//! It is the routine engine's action for
//! [`pierre_core::models::RoutineKind::ActivityLanded`] (carnet#1795).
//!
//! A live write that lands a workout newer than everything the athlete held,
//! and no copy of one, reaches the engine through the server's
//! [`SessionLandedRouter`](crate::services::session_landed::SessionLandedRouter).
//! The engine decides whether the reaction runs
//! ([`crate::services::routine_engine::RoutineEngine::land`]); this module is
//! what it runs. The post is a verified pipeline turn
//! ([`PlatformPost`](crate::services::platform_post::PlatformPost)) in a
//! light format (carnet#2022): it runs no tool, the platform reads the
//! workout through the athlete's terms and hands the model those figures
//! ([`crate::services::landing_read`]), and the post ends on the workout's
//! data line. It may suggest, never act ([`PostAccess::SuggestOnly`]):
//! nobody is typing.
//!
//! ## What the engine checks first, cheap first, no model call before the claim
//!
//! 0. Not the athlete's first data (that is the first-sync post's), and the
//!    workout started within [`LANDED_FRESH_FOR`].
//! 1. The account is active ([`active_zone`]).
//! 2. The athlete has a coach thread ([`LandingGround`]): their personal
//!    thread, or a linked messaging DM, open or held. Without one the landing
//!    goes to the digest.
//! 3. No routine the athlete built posted for this activity: one that did
//!    replaces the reaction.
//! 4. Their reactions choice is not `off` (carnet#2022). It alone decides:
//!    the check-in cadence governs check-ins only.
//! 5. No other unprompted post covered the workout already ([`covered`]).
//! 6. The workout is stored and the athlete's provider terms and AI consents
//!    let the agent read it; under the default choice, key sessions only, it
//!    is a key session ([`pierre_services::key_session`]). A skip by the
//!    choice is reported as `coach.activity_landed_skipped`.
//! 7. The gates every unprompted post passes: silence, quiet hours, a
//!    conversation where it would land, a rest after withheld turns. Any of
//!    them skips the landing; nothing is deferred.
//!
//! ## What [`run_landing`] does
//!
//! 8. `activity_landed.frequency` and `.digest` are read for the athlete,
//!    user → tenant → system-wide → default, once per landing.
//! 9. The claim: under `per_day` the day's one row, under `per_ride` one row
//!    per `<provider>:<activity_id>`. Neither is held by the daily cap; a
//!    stored post counts toward it for every other sender.
//!
//! A skipped gate claims nothing, and since a later copy of the same workout
//! never lands again, a skipped landing never posts later.
//!
//! ## Where
//!
//! As every routine decides it ([`Destination::resolve`], carnet#1947): the
//! athlete's door first, then the DM they last wrote from while its window is
//! open, otherwise the app's thread.

use dravr_tronc::dates::civil_clock::resolve_zone;
use dravr_tronc::dates::civil_clock::LOCAL_MINUTE;
use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use pierre_chat_pipeline::hooks::{ReplyAdmission, StoredAs, ToolOffer};
use pierre_config::activity_landed::{LandingDigest, LandingFrequency, DIGEST_KEY, FREQUENCY_KEY};
use pierre_contremaitre::messaging_strings::KEY_PLATFORM_POST_ACTIVITY_LANDED_LIGHT_PROMPT;
use pierre_core::errors::AppResult;
use pierre_core::models::{PostPurpose, UserStatus};
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};
use pierre_services::key_session::KeyReason;
use pierre_services::live_activities::LandedSession;
use pierre_services::personal_thread::find_personal_thread;
use pierre_services::units::resolve_user_units;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::check_in_post::RoutinePoster;
use crate::services::landing_read::{facts, worded_line, SessionRead};
use crate::services::platform_post::{PostAccess, PostSurface};
use crate::services::post_delivery::{
    post_to_one, Destination, IntentFindings, LandedPush, PostAthlete, PostIntent, POST_CLAIM_LEASE,
};
use crate::services::routine_engine::HoldReason;

/// How old a workout may be when it lands and still be reacted to: past it,
/// "your ride from last Tuesday" would arrive after a reconnect (OQ4).
pub const LANDED_FRESH_FOR: Elapsed = Elapsed::hours(48);

/// What one landing came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Landed {
    /// The reaction was stored on `PostSurface`; the digest mode resolved for
    /// the athlete says whether the per-session digest still goes.
    Posted(PostSurface, LandingDigest),
    /// The turn ran and its reply was withheld (ungrounded or a refusal). The
    /// claim is kept: the model call is spent and the workout is not retried.
    Withheld,
    /// A gate held the landing, or nothing could be attempted.
    Skipped(SkipReason),
    /// The athlete has no coach thread: the landing is the digest's.
    Digest,
}

impl Landed {
    /// Whether the per-session digest still goes after this landing: always,
    /// unless a stored post replaced it.
    #[must_use]
    pub const fn sends_digest(self) -> bool {
        !matches!(self, Self::Posted(_, LandingDigest::ReplaceDigest))
    }
}

/// Why a landing posted nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The server is shutting down.
    ShuttingDown,
    /// The store held nothing before: the first-sync post's moment.
    FirstData,
    /// The workout started more than [`LANDED_FRESH_FOR`] before it landed.
    Stale,
    /// The account is not active, or unreadable.
    Inactive,
    /// The athlete wrote to the coach lately, where the post could land.
    MidConversation,
    /// The athlete's quiet hours cover the moment.
    QuietHours,
    /// Today's post, or this ride's, is already claimed.
    Claimed,
    /// No instruction in the athlete's language, or no thread to post in.
    NothingAttempted,
    /// A routine the athlete built posted for this activity: it replaces the
    /// reaction.
    Superseded,
    /// The reaction's own routine is paused.
    Paused,
    /// Another unprompted post read the workout already (carnet#1998).
    Covered,
    /// The athlete has written nothing for a week and already had this
    /// week's one unprompted post, or for two weeks (carnet#2020).
    Silent,
    /// The reaction's last turns were withheld one after another: it rests a
    /// week (carnet#2021).
    Resting,
    /// The athlete asked for key sessions only and this workout is not one
    /// (carnet#2022).
    NotKey,
    /// The athlete turned reactions off (carnet#2022).
    ReactionsOff,
}

impl SkipReason {
    /// The reason as the log names it.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ShuttingDown => "shutting_down",
            Self::FirstData => "first_data",
            Self::Stale => "stale",
            Self::Inactive => "inactive",
            Self::MidConversation => "mid_conversation",
            Self::QuietHours => "quiet_hours",
            Self::Claimed => "claimed",
            Self::NothingAttempted => "nothing_attempted",
            Self::Superseded => "superseded",
            Self::Paused => "paused",
            Self::Covered => "covered",
            Self::Silent => "silent",
            Self::Resting => "resting",
            Self::NotKey => "not_key",
            Self::ReactionsOff => "reactions_off",
        }
    }

    /// Why a landing the gates caught posted nothing. Only silence, quiet
    /// hours, a conversation and a rest after withheld turns can catch the
    /// reaction: it is exempt from the daily cap and has no window to miss.
    pub(crate) const fn caught_by(reason: HoldReason) -> Self {
        match reason {
            HoldReason::QuietHours => Self::QuietHours,
            HoldReason::MidConversation => Self::MidConversation,
            HoldReason::SilentWeek | HoldReason::SilentTwoWeeks => Self::Silent,
            HoldReason::Resting => Self::Resting,
            HoldReason::WindowPassed
            | HoldReason::DailyCap
            | HoldReason::Unattempted
            | HoldReason::DataNotFresh => Self::NothingAttempted,
        }
    }
}

/// `activity_landed.*` as resolved for one athlete at one landing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LandingConfig {
    /// One post per local day, or one per landing.
    pub frequency: LandingFrequency,
    /// Whether a stored post replaces the per-session digest.
    pub digest: LandingDigest,
}

impl LandingConfig {
    /// Both keys read for `athlete`, user → tenant → system-wide → default.
    /// No admin config, or a failed read (logged), takes the defaults.
    async fn resolve(config: Option<&dyn AdminConfigLookup>, athlete: PostAthlete) -> Self {
        let Some(config) = config else {
            return Self::default();
        };
        let user = athlete.user_id.to_string();
        let tenant = athlete.tenant_id.to_string();
        let scope = ConfigLookupScope::user(&user, &tenant);
        let frequency = read_key(config, FREQUENCY_KEY, scope).await;
        let digest = read_key(config, DIGEST_KEY, scope).await;
        Self {
            frequency: LandingFrequency::from_value(frequency.as_ref()),
            digest: LandingDigest::from_value(digest.as_ref()),
        }
    }
}

/// Whether a post stored for `athlete`'s landing replaces their per-session
/// digest: `activity_landed.digest` as resolved for them.
///
/// The reaction's own post reads it, and so does the post of a routine the
/// athlete built to run after an activity, so one setting governs both.
pub(crate) async fn landing_digest(
    resources: &ServerContext,
    athlete: PostAthlete,
) -> LandingDigest {
    let config = resources
        .agent
        .admin_config
        .as_deref()
        .map(|config| -> &dyn AdminConfigLookup { config });
    LandingConfig::resolve(config, athlete).await.digest
}

/// `key`'s effective value at `scope`; `None` (logged) when the read failed.
async fn read_key(
    config: &dyn AdminConfigLookup,
    key: &str,
    scope: ConfigLookupScope<'_>,
) -> Option<serde_json::Value> {
    match config.get_value(key, scope).await {
        Ok(value) => value,
        Err(e) => {
            warn!(key, error = %e, "Landing post: config unreadable; using the default");
            None
        }
    }
}

/// A claim this landing took: the subject it is under and its lease token.
struct Claim {
    subject: String,
    lease: String,
}

/// Where a post to one athlete could land right now: read once per landing,
/// for the conversation gate and for the post itself.
pub(crate) struct LandingGround {
    /// Where a post for them goes now ([`Destination::resolve`]).
    pub destination: Destination,
    /// Their personal thread in the app, when they have one.
    pub thread: Option<String>,
}

impl LandingGround {
    /// Where `athlete`'s post goes at `now`, and their personal thread. An
    /// unreadable thread (logged) reads as none.
    pub(crate) async fn read(
        resources: &ServerContext,
        athlete: PostAthlete,
        now: Timestamp,
    ) -> Self {
        let destination = Destination::resolve(resources, athlete, now).await;
        let thread = match find_personal_thread(
            &resources.common.repos,
            &athlete.user_id.to_string(),
            athlete.tenant_id,
        )
        .await
        {
            Ok(thread) => thread.map(|thread| thread.id),
            Err(e) => {
                warn!(error = %e, "Landing post: the athlete's personal thread is unreadable");
                None
            }
        };
        Self {
            destination,
            thread,
        }
    }

    /// Whether the athlete has a coach thread at all: their personal thread,
    /// or a linked DM, open, held or behind their door.
    pub(crate) fn has_coach_thread(&self) -> bool {
        self.thread.is_some() || self.destination.has_dm()
    }

    /// The conversations a post could land in: the personal thread and the
    /// DM the post is made on.
    pub(crate) fn destinations(&self) -> Vec<&str> {
        let mut conversations: Vec<&str> = self.thread.iter().map(String::as_str).collect();
        conversations.extend(self.destination.dm_conversation_id());
        conversations
    }
}

/// What the reaction's own turn came to, and where it ran.
pub(crate) struct LandingRun {
    /// What the landing came to.
    pub landed: Landed,
    /// The surface the turn ran on; `None` when no turn ran.
    pub surface: Option<PostSurface>,
}

/// React to `session` for `athlete`, whose clock is `zone`: resolve
/// `activity_landed.*`, claim the landing, post read-only on `destination`,
/// and mark the claim posted or release it.
///
/// The engine ran the gates first; this is the reaction's action only.
pub(crate) async fn run_landing(
    resources: &ServerContext,
    poster: RoutinePoster<'_>,
    athlete: PostAthlete,
    zone: &Zone,
    destination: Destination,
    (session, read): (&LandedSession, &SessionRead),
    now: Timestamp,
) -> LandingRun {
    let no_turn = |landed| LandingRun {
        landed,
        surface: None,
    };
    let config = LandingConfig::resolve(
        resources
            .agent
            .admin_config
            .as_deref()
            .map(|config| -> &dyn AdminConfigLookup { config }),
        athlete,
    )
    .await;
    let Some(claim) = claim(resources, athlete, session, config.frequency, zone, now).await else {
        return no_turn(Landed::Skipped(SkipReason::Claimed));
    };
    let start = zone.format_with(session.start, &LOCAL_MINUTE);
    let units = resolve_user_units(
        resources.common.repos.unit_preferences.as_ref(),
        athlete.user_id,
    )
    .await;
    // The turn is written from what the platform read, with no tool; the
    // workout's data line ends the post as read (carnet#2022).
    let line = |locale: &str| worded_line(&read.activity, locale, units);
    let prompt =
        |locale: &str| light_prompt(resources, locale, &start, &facts(read, locale, units));
    let appendix = |locale: &str| line(locale);
    let outcome = post_to_one(
        resources,
        poster.post,
        poster.resolver,
        athlete,
        destination,
        &prompt,
        PostIntent {
            purpose: PostPurpose::ActivityLanded,
            // Nobody is typing: the turn reads the workout and writes nothing.
            access: PostAccess::SuggestOnly,
            findings: Some(IntentFindings {
                appendix: &appendix,
                provenance: &read.provenance,
            }),
            // A kept digest already tells the athlete about the workout; a
            // post that replaces it pushes in its place, its first line shown.
            push: if config.digest == LandingDigest::ReplaceDigest {
                LandedPush::Preview { title: None }
            } else {
                LandedPush::Silent
            },
            admission: ReplyAdmission::Grounded,
            tools: ToolOffer::None,
            stored_as: StoredAs::Turn,
            closing: None,
        },
    )
    .await;
    match outcome.map(|(surface, end)| (surface, end.stored())) {
        Some((surface, true)) => {
            report_landed(athlete, surface, true, read.key);
            mark_posted(resources, athlete, &claim, now).await;
            LandingRun {
                landed: Landed::Posted(surface, config.digest),
                surface: Some(surface),
            }
        }
        Some((surface, false)) => {
            report_landed(athlete, surface, false, read.key);
            LandingRun {
                landed: Landed::Withheld,
                surface: Some(surface),
            }
        }
        None => {
            release(resources, athlete, &claim).await;
            no_turn(Landed::Skipped(SkipReason::NothingAttempted))
        }
    }
}

/// The athlete's own zone when their account is active; `None` otherwise,
/// and when it is unreadable (logged).
pub(crate) async fn active_zone(resources: &ServerContext, athlete: PostAthlete) -> Option<Zone> {
    match resources
        .common
        .repos
        .users
        .get_global(athlete.user_id)
        .await
    {
        Ok(Some(user)) if user.user_status == UserStatus::Active => {
            Some(resolve_zone(user.timezone.as_deref()))
        }
        Ok(_) => None,
        Err(e) => {
            warn!(error = %e, "Landing post: the athlete's account is unreadable");
            None
        }
    }
}

/// The purposes of the posts that can cover a workout: a check-in, a
/// routine's post or the first-sync post, each of which reads the athlete's
/// recent activities. A science note rides a reply, a held post's record is
/// no post of its own, and another workout's reaction is about that workout.
const COVERING_POSTS: [PostPurpose; 3] = [
    PostPurpose::CheckIn,
    PostPurpose::Routine,
    PostPurpose::FirstSync,
];

/// How long before the workout was found a covering post may have been
/// claimed: a post's turn fetches the athlete's activities in its first
/// seconds, which is how its own fetch can be the one that finds the workout.
const FOUND_BY_ITS_FETCH: Elapsed = Elapsed::minutes(2);

/// Whether an unprompted post already covers `session`'s workout
/// (carnet#1998).
///
/// That is one claimed after the workout ended, and no earlier than
/// [`FOUND_BY_ITS_FETCH`] before the workout was found, posted or still
/// under way. Its turn read the athlete's activities with the workout in
/// them, so it said what the reaction would: the check-in whose own fetch
/// found the morning run three seconds after it was claimed, on 2026-12-04,
/// is the case it was written for.
///
/// - A post claimed minutes before the workout was found ran before it
///   synced, so a run that syncs late still gets its reaction.
/// - The window closes just before `now`, the landing's own instant: a
///   routine this landing fired claims at that instant, and what it did is
///   for `Superseded` to read.
/// - A claim cannot tell a turn still running from one that ended withheld or
///   silent, so such a post swallows the reaction all the same.
///
/// # Errors
///
/// A database error when the athlete's recent claims cannot be read.
pub(crate) async fn covered(
    resources: &ServerContext,
    athlete: PostAthlete,
    session: &LandedSession,
    now: Timestamp,
) -> AppResult<bool> {
    let ended = session.start + session.moving;
    let since = ended.max(session.found - FOUND_BY_ITS_FETCH);
    let purposes = resources
        .common
        .repos
        .platform_post_claims
        .platform_post_purposes_claimed_between(athlete.tenant_id, athlete.user_id, since, now)
        .await?;
    Ok(purposes
        .iter()
        .any(|purpose| COVERING_POSTS.iter().any(|post| post.as_str() == purpose)))
}

/// Take the landing's claim under `frequency`: the day's one row, retaken
/// once its claim predates the athlete's local midnight, or this ride's own
/// row. `None` when a replica, a retry or an earlier landing holds it, or the
/// claim failed (logged).
async fn claim(
    resources: &ServerContext,
    athlete: PostAthlete,
    session: &LandedSession,
    frequency: LandingFrequency,
    zone: &Zone,
    now: Timestamp,
) -> Option<Claim> {
    let claims = &resources.common.repos.platform_post_claims;
    let purpose = PostPurpose::ActivityLanded.as_str();
    let (subject, claimed) = match frequency {
        LandingFrequency::PerDay => {
            let since_midnight = zone.civil_at(now).time().num_seconds_from_midnight();
            let midnight = now - Elapsed::seconds(i64::from(since_midnight));
            let claimed = claims
                .claim_platform_post_since(
                    athlete.tenant_id,
                    athlete.user_id,
                    purpose,
                    PostPurpose::NO_SUBJECT,
                    midnight,
                    now,
                )
                .await;
            (PostPurpose::NO_SUBJECT.to_owned(), claimed)
        }
        LandingFrequency::PerRide => {
            // A provider key never contains ':', so the pair is unambiguous
            // even when the id itself carries one.
            let subject = format!("{}:{}", session.provider, session.activity_id);
            let claimed = claims
                .claim_platform_post_once(
                    athlete.tenant_id,
                    athlete.user_id,
                    purpose,
                    &subject,
                    now - POST_CLAIM_LEASE,
                    now,
                )
                .await;
            (subject, claimed)
        }
    };
    match claimed {
        Ok(lease) => lease.map(|lease| Claim { subject, lease }),
        Err(e) => {
            warn!(error = %e, "Landing post: the claim failed");
            None
        }
    }
}

/// Mark the landing's post made, so its claim is never retaken.
async fn mark_posted(
    resources: &ServerContext,
    athlete: PostAthlete,
    claim: &Claim,
    now: Timestamp,
) {
    match resources
        .common
        .repos
        .platform_post_claims
        .mark_platform_post_posted(
            athlete.tenant_id,
            athlete.user_id,
            PostPurpose::ActivityLanded.as_str(),
            &claim.subject,
            &claim.lease,
            now,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => warn!("Landing post: the claim lapsed before the post was marked"),
        Err(e) => warn!(error = %e, "Landing post: marking the post made failed"),
    }
}

/// Release the claim of a landing nothing could be attempted for.
async fn release(resources: &ServerContext, athlete: PostAthlete, claim: &Claim) {
    if let Err(e) = resources
        .common
        .repos
        .platform_post_claims
        .release_platform_post(
            athlete.tenant_id,
            athlete.user_id,
            PostPurpose::ActivityLanded.as_str(),
            &claim.subject,
            &claim.lease,
        )
        .await
    {
        warn!(error = %e, "Landing post: releasing the claim of an unmade post failed");
    }
}

/// The light reaction's instruction in `locale`: the workout's local start
/// and what the platform read of it, never its name (athlete text). `None`
/// (logged) when the catalogue does not carry it.
fn light_prompt(
    resources: &ServerContext,
    locale: &str,
    start: &str,
    facts: &str,
) -> Option<String> {
    let prompt = resources.mcp.messaging_strings_registry.render(
        KEY_PLATFORM_POST_ACTIVITY_LANDED_LIGHT_PROMPT,
        locale,
        &[start, facts],
    );
    if prompt.trim().is_empty() {
        warn!(
            locale,
            "Landing post: the catalogue carries no instruction; nothing posted"
        );
        return None;
    }
    Some(prompt)
}

/// Report one landing post: where it was posted, and whether the agent's
/// reply grounded in the athlete's data and was stored.
fn report_landed(
    athlete: PostAthlete,
    surface: PostSurface,
    grounded: bool,
    key: Option<KeyReason>,
) {
    info!(
        target: "notify",
        event = "coach.activity_landed",
        user_id = %athlete.user_id,
        tenant_id = %athlete.tenant_id,
        destination = %surface.destination(),
        grounded,
        mode = "light",
        key_reason = key.map_or("none", KeyReason::as_str),
        "coach reaction to a synced workout"
    );
}

/// Report a landing the athlete's reactions choice left without a reaction
/// (carnet#2022): `reason` is `not_key` or `reactions_off`.
pub(crate) fn report_choice_skipped(athlete: PostAthlete, reason: SkipReason) {
    info!(
        target: "notify",
        event = "coach.activity_landed_skipped",
        user_id = %athlete.user_id,
        tenant_id = %athlete.tenant_id,
        reason = reason.as_str(),
        "no reaction to a synced workout: the athlete's reactions choice"
    );
}

#[cfg(test)]
mod tests {
    use pierre_core::models::TenantId;
    use uuid::Uuid;

    use super::*;

    #[tokio::test]
    async fn no_admin_config_reads_as_once_a_day_replacing_the_digest() {
        let athlete = PostAthlete {
            user_id: Uuid::new_v4(),
            tenant_id: TenantId::generate(),
        };
        assert_eq!(
            LandingConfig::resolve(None, athlete).await,
            LandingConfig {
                frequency: LandingFrequency::PerDay,
                digest: LandingDigest::ReplaceDigest,
            },
            "bug: a server with no admin config must take the documented defaults"
        );
    }

    #[test]
    fn only_a_post_that_replaced_the_digest_holds_it_back() {
        assert!(
            !Landed::Posted(PostSurface::InApp, LandingDigest::ReplaceDigest).sends_digest(),
            "bug: a stored post under replace_digest replaces the digest"
        );
        for landed in [
            Landed::Posted(PostSurface::InApp, LandingDigest::KeepDigest),
            Landed::Withheld,
            Landed::Skipped(SkipReason::QuietHours),
            Landed::Digest,
        ] {
            assert!(
                landed.sends_digest(),
                "bug: {landed:?} must leave the digest to go"
            );
        }
    }
}

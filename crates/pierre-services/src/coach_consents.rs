// ABOUTME: What a member lets their group's human coach do beyond reading their training: calendar writes and wellness reads
// ABOUTME: Held on the member's coach relationship, granted only from Dravr's own app, revocable from anywhere; a wellness revoke purges

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Coach consents
//!
//! Joining a group is the member's consent to share their training with its
//! human coach (`coach_sharing_consent`). Two further consents are the
//! member's alone, held on that same coach relationship, their membership row
//! ([`CoachConsents`]), never on a link:
//!
//! - `calendar_write`: the group's coach writes the member's training
//!   calendar on a coaching platform, through the coach's own account there.
//!   It holds whether the member reaches the platform through a link to the
//!   coach's account or through a connection of their own. Offered where a
//!   coaching platform takes a coach's calendar writes
//!   ([`ProviderCapabilities::supports_coach_calendar_write`]).
//! - `wellness_read`: the group's coach, through Dravr, may read the
//!   member's sleep, HRV, resting heart rate, weight, readiness and daily
//!   notes from every app they connect. Offered whenever the group has a
//!   human coach. A confirmed link whose platform reads a member's wellness
//!   through the coach's credential
//!   ([`crate::coach_platform::CoachPlatform::reads_member_wellness`])
//!   syncs it under this consent too. It is also the only thing that lets
//!   the readiness the coach reads in the member's plan include their
//!   sleep, HRV and resting heart rate (carnet#1423).
//!
//! A link only binds a platform athlete to the member; it is how a member with
//! no connection of their own is onboarded, and it carries no consent.
//!
//! Each consent is off until the member grants it: when they confirm a link,
//! through an explicit choice (a confirm that names none grants nothing), or
//! at any time on their membership ([`set_coach_consents`]). A grant that is
//! not offered is ignored, never stored. A grant is accepted only from
//! Dravr's own app, never over an API key or another external transport; a
//! revoke is accepted from anywhere. Revoking `wellness_read` ends the
//! coach's access and deletes the wellness every confirmed link of the
//! member's in the group wrote under their tenant, with its attestation row;
//! the workouts the links read, and the wellness the member's own
//! connections filed, stay.
//!
//! `wellness_read` once covered only the wellness a link syncs through the
//! coach's account. A grant given before it widened
//! ([`wellness_read_widened_at`]) stands, and the apps tell the member it now
//! covers every app they connect ([`wellness_notice_due`]) until they keep it
//! (a fresh grant, which stamps it again) or revoke it.
//!
//! - `sensitive_t2_read`: the group's coach may also read the member's
//!   health records (owl tier T2: labs, clinical records, self-measured
//!   glucose), for 30 days or until revoked ([`SensitiveWindow`]). Its own
//!   grant, beside `wellness_read`, never folded into what that grant names:
//!   it reaches a coach's read only alongside `wellness_read`, and the
//!   member's own consent to AI use of those records still applies on top
//!   (J2, row 64). Offered whenever the group has a human coach.
//! - `routine_detection`: the group's coach is told when the member's
//!   current break is longer than any in their own last 8 weeks while
//!   nothing is planned for them (carnet#1792). Learning the member's pattern
//!   is profiling (Law 25 art. 8.1), so it is off until granted in the app.
//!   Offered where the group has a human coach other than the member, who is
//!   asked once ([`routine_detection_notice_due`]); every answer is stamped.
//! - `missed_session_check`: the group's coach is told of the planned
//!   sessions the member missed (carnet#1792). On by default, so the member
//!   is told once that it is ([`missed_session_notice_due`]) and keeps it on
//!   or turns it off; every answer is stamped.
//!
//! No coach can change a consent: every write is scoped to the member's own
//! membership.
//!
//! A wellness source of the member's own wins over a link whatever they
//! granted ([`wellness_read_skipped`]): the link then syncs none of their
//! wellness, and both apps say so beside the consent.

use std::cmp::Ordering;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::groups::{CoachConsents, CoachingGroup, GroupMember};
use pierre_core::models::{DelegatedConnection, DelegationStatus};
use pierre_core::transport::Transport;
use pierre_database::repositories::{CoachingGroupRepository, ProviderPurge, PurgeReason};
use pierre_database::RepositoryRegistry;
use pierre_providers::ai_scope;
use pierre_providers::backend_resolver::backend_pair_for;
use pierre_providers::precedence::{rank, wellness_source, Kind};
use pierre_providers::registry::{global_registry, ProviderRegistry};
#[cfg(doc)]
use pierre_providers::spi::ProviderCapabilities;
use serde_json::json;
use tracing::info;
use uuid::Uuid;

use crate::coach_platform::{coach_platform, coach_platforms};
use crate::delegated_read::{holds_own_connection, holds_own_session, OwnLogins};

/// The reason a grant made outside Dravr's own app is refused with, in
/// `details.reason`.
const GRANT_NEEDS_APP: &str = "consent_grant_needs_app";

/// The instant `wellness_read` last widened.
///
/// On 2026-11-05 it widened from the wellness a link syncs through the
/// coach's account to every app the member connects (carnet#1387). This is
/// 2026-11-12T16:30:00Z, when the consent copy began naming the AI tools
/// the coach connects to Dravr as readers too (carnet#1452). A grant
/// stamped before it was given to a narrower consent, so the member is told
/// of the widening ([`wellness_notice_due`]).
const WELLNESS_READ_WIDENED_AT_SECS: i64 = 1_794_501_000;

/// [`WELLNESS_READ_WIDENED_AT_SECS`] as an instant; it lies inside the range
/// the date types hold.
fn wellness_read_widened_at() -> Timestamp {
    Timestamp::UNIX_EPOCH + Elapsed::seconds(WELLNESS_READ_WIDENED_AT_SECS)
}

/// Which coach consents are offered: by a member's coach relationship right
/// now ([`consent_offer`]), or by one link's platform ([`link_offer`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsentOffer {
    /// A coaching platform takes a coach's writes to an athlete's calendar.
    pub calendar_write: bool,
    /// For a relationship, the group has a human coach, who may read the
    /// member's wellness from every app they connect. For a link, its
    /// platform's coach credential reads the member's wellness, so the link
    /// syncs it under the consent.
    pub wellness_read: bool,
    /// For a relationship, the group has a human coach other than the member,
    /// whose AI assistant may include them in the roster tools
    /// ([`CoachConsents::assistant_read`]). A link never carries it: the
    /// opt-in has no platform behind it.
    pub assistant_read: bool,
    /// For a relationship, the group has a human coach other than the member,
    /// who may be told of the sessions the member missed
    /// ([`CoachConsents::missed_session_check`]). A link never carries it.
    pub missed_session_check: bool,
    /// For a relationship, the group has a human coach other than the member,
    /// who may be told of a break longer than the member's usual ones
    /// ([`CoachConsents::routine_detection`]). A link never carries it.
    pub routine_detection: bool,
}

/// Whether a coaching platform Dravr serves takes a coach's writes to an
/// athlete's calendar.
#[must_use]
pub fn calendar_write_offered(registry: &ProviderRegistry) -> bool {
    coach_platforms(registry).iter().any(|platform| {
        registry
            .get_capabilities(platform.backend())
            .is_some_and(|caps| caps.supports_coach_calendar_write())
    })
}

/// Whether `link`'s platform reads its member's wellness through the coach's
/// credential.
#[must_use]
pub fn link_reads_wellness(registry: &ProviderRegistry, link: &DelegatedConnection) -> bool {
    coach_platform(registry, &link.provider)
        .is_some_and(|platform| platform.reads_member_wellness())
}

/// The consents `link`'s own platform takes: calendar writes where it takes a
/// coach's, wellness reads where the coach's credential reads it.
#[must_use]
pub fn link_offer(registry: &ProviderRegistry, link: &DelegatedConnection) -> ConsentOffer {
    ConsentOffer {
        calendar_write: registry
            .get_capabilities(&link.provider)
            .is_some_and(|caps| caps.supports_coach_calendar_write()),
        wellness_read: link_reads_wellness(registry, link),
        assistant_read: false,
        missed_session_check: false,
        routine_detection: false,
    }
}

/// The consents a member's relationship with the coach of `group` can carry.
///
/// None while the group has no coach; else calendar writes where a platform
/// takes them, wellness reads, whatever the member connects or links, and,
/// for a member who is not the coach, the coach's AI assistant including them
/// in the roster tools.
#[must_use]
pub fn consent_offer(
    registry: &ProviderRegistry,
    group: &CoachingGroup,
    member: Uuid,
) -> ConsentOffer {
    let coached = group.coach_user_id.is_some();
    ConsentOffer {
        calendar_write: coached && calendar_write_offered(registry),
        wellness_read: coached,
        assistant_read: assistant_read_offered(group, member),
        missed_session_check: assistant_read_offered(group, member),
        routine_detection: assistant_read_offered(group, member),
    }
}

/// Whether `member`'s relationship with the coach of `group` offers the
/// coach's AI assistant including them in the roster tools.
///
/// The group has a human coach, and it is not the member. No platform
/// condition: the opt-in is about the coach's assistant, not a platform.
#[must_use]
fn assistant_read_offered(group: &CoachingGroup, member: Uuid) -> bool {
    group.coach_user_id.is_some_and(|coach| coach != member)
}

/// Whether the apps tell the member their wellness grant widened.
///
/// They say it now covers every app the member connects, and ask whether to
/// keep it, while the relationship offers wellness reads (`offer`) and the
/// grant stands, stamped before the consent widened
/// ([`wellness_read_widened_at`]) or never stamped at all. Keeping it is a
/// fresh grant, which stamps it again and clears the notice.
#[must_use]
pub fn wellness_notice_due(offer: ConsentOffer, consents: CoachConsents) -> bool {
    offer.wellness_read
        && consents.wellness_read
        && consents
            .wellness_read_at
            .is_none_or(|at| at < wellness_read_widened_at())
}

/// Whether the apps tell `member` that `group`'s human coach's AI tools read
/// them by name, and ask whether to keep sharing (EFVP "AI Assistant
/// Connections", decision 9.2b).
///
/// Due while the group has a human coach other than the member, the member
/// shares their training with them, and they have not answered the notice
/// yet (`answered_at`, when they did). Every member sharing with a human
/// coach is told once, whenever they joined. Only the app's coach-sharing
/// write records an answer, and only when served in the app
/// ([`served_in_app`]): a coach-sharing change from an API key, an MCP
/// client or the messaging `/group consent coach` leaves it due.
#[must_use]
pub fn assistant_notice_due(
    group: &CoachingGroup,
    member: &GroupMember,
    answered_at: Option<Timestamp>,
) -> bool {
    group
        .coach_user_id
        .is_some_and(|coach| coach != member.user_id)
        && member.coach_sharing_consent
        && answered_at.is_none()
}

/// Whether the apps ask `member` once whether their coach may be told of a
/// break longer than their own usual ones (carnet#1792, P3b).
///
/// Due while the relationship offers routine detection (`offer`: the group
/// has a human coach other than the member), the member shares their training
/// with the coach, and they never answered (`routine_detection_at` unset).
/// Any answer clears it, "not now" included: that is a revoke while already
/// off, and every answer is stamped ([`set_coach_consents`]).
#[must_use]
pub fn routine_detection_notice_due(offer: ConsentOffer, member: &GroupMember) -> bool {
    offer.routine_detection
        && member.coach_sharing_consent
        && member.coach_consents.routine_detection_at.is_none()
}

/// Whether the apps tell `member` once that their coach is told of the
/// planned sessions they missed (carnet#1792): the check is on by default,
/// and a member who shared before it existed was never told.
///
/// Due while the relationship offers the check (`offer`: the group has a
/// human coach other than the member), the member shares their training with
/// the coach, and they never answered (`missed_session_check_at` unset). Any
/// answer clears it, "keep on" included: that is a write of the value it
/// already holds, and every answer is stamped ([`set_coach_consents`]).
#[must_use]
pub fn missed_session_notice_due(offer: ConsentOffer, member: &GroupMember) -> bool {
    offer.missed_session_check
        && member.coach_sharing_consent
        && member.coach_consents.missed_session_check_at.is_none()
}

/// The consents `member` gave the coach of the group `group_id`: those on
/// their live membership, none when they are no longer a member.
///
/// # Errors
///
/// Returns the repository error when the membership cannot be read.
pub async fn member_consents(
    groups: &dyn CoachingGroupRepository,
    group_id: Uuid,
    member: Uuid,
) -> AppResult<CoachConsents> {
    Ok(groups
        .get_member(&group_id.to_string(), member)
        .await?
        .map_or_default(|membership| membership.coach_consents))
}

/// The consents `link`'s member gave the coach of the link's group.
///
/// # Errors
///
/// Returns the repository error when the membership cannot be read.
pub async fn link_consents(
    groups: &dyn CoachingGroupRepository,
    link: &DelegatedConnection,
) -> AppResult<CoachConsents> {
    member_consents(groups, link.group_id, link.member_user_id).await
}

/// Why a link syncs none of its member's wellness, whatever they granted: a
/// source of their own already gives Dravr it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WellnessReadSkip {
    /// The member holds a credential of their own for the link's platform,
    /// in any tenant, which wins over every link.
    OwnConnection,
    /// The member holds a wellness connection of their own whose service
    /// ranks above the link's (a Garmin, a WHOOP...): it stays the source of
    /// record for what it measures.
    OwnWellnessSource,
}

impl WellnessReadSkip {
    /// The name the apps and the logs read it by.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnConnection => "own_connection",
            Self::OwnWellnessSource => "own_wellness_source",
        }
    }
}

/// Why `link` syncs none of its member's wellness whether or not they
/// granted it, read from the member's own logins alone; `None` when nothing
/// of theirs keeps it from syncing.
///
/// A confirmed link checks the member's own wellness connections that rank
/// above the link's platform for recovery under the one precedence rule
/// ([`own_wellness_backends`]) in the tenant it files under; a proposal, which names no tenant yet, checks
/// every tenant of theirs. A WHOOP record read back through another platform
/// would also pass by WHOOP's own terms gate, which keys on WHOOP as the
/// record's source.
///
/// # Errors
///
/// Returns the repository error when the member's sessions or connections
/// cannot be read.
pub async fn wellness_read_skipped(
    logins: OwnLogins<'_>,
    link: &DelegatedConnection,
) -> AppResult<Option<WellnessReadSkip>> {
    let member = link.member_user_id;
    if holds_own_session(logins.tokens, member, None, &[&link.provider]).await? {
        return Ok(Some(WellnessReadSkip::OwnConnection));
    }
    let backends = own_wellness_backends(&global_registry(), &link.provider);
    let backends: Vec<&str> = backends.iter().map(String::as_str).collect();
    if holds_own_connection(logins, member, link.member_tenant_id, &backends).await? {
        return Ok(Some(WellnessReadSkip::OwnWellnessSource));
    }
    Ok(None)
}

/// Every backend a member's own wellness connection that outranks `link`'s
/// platform is stored under: each connection the registry knows to sync
/// sleep or recovery whose source [`rank`] puts above the link's for
/// recovery, with its usr/pwd mirror.
///
/// A link's wellness is then not stored at all (a write-side skip): the
/// member's own service is the source of record for what it measures, and a
/// lower-ranked relay of it would only be a second copy.
fn own_wellness_backends(registry: &ProviderRegistry, link: &str) -> Vec<String> {
    let link = wellness_source(link, None);
    let mut keys: Vec<&str> = registry
        .supported_providers()
        .into_iter()
        .filter(|key| registry.supports_sleep(key) || registry.supports_recovery(key))
        .filter(|key| rank(Kind::Recovery, &wellness_source(key, None), &link) == Ordering::Less)
        .collect();
    keys.sort_unstable();
    let mut backends: Vec<String> = keys.into_iter().flat_map(backend_pair_for).collect();
    backends.dedup();
    backends
}

/// How long a `sensitive_t2_read` grant holds: owl's preset windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SensitiveWindow {
    /// Until the member revokes it.
    #[default]
    UntilRevoked,
    /// For 30 days from the grant.
    ThirtyDays,
}

impl SensitiveWindow {
    /// The only window length a member may pick besides "until revoked".
    pub const DAYS: u32 = 30;

    /// The window a request's `sensitive_days` asks for: absent, until
    /// revoked; 30, thirty days.
    ///
    /// # Errors
    ///
    /// Returns an invalid-input error for any other number of days.
    pub fn try_from_days(days: Option<u32>) -> AppResult<Self> {
        match days {
            None => Ok(Self::UntilRevoked),
            Some(Self::DAYS) => Ok(Self::ThirtyDays),
            Some(other) => Err(AppError::invalid_input(format!(
                "sensitive_days must be {}, or left out for until revoked; got {other}",
                Self::DAYS
            ))),
        }
    }

    /// When a grant made at `now` lapses; `None` until revoked.
    #[must_use]
    pub fn until(self, now: Timestamp) -> Option<Timestamp> {
        match self {
            Self::UntilRevoked => None,
            Self::ThirtyDays => Some(now + Elapsed::days(i64::from(Self::DAYS))),
        }
    }
}

/// The member's change to their coach consents: `Some` grants or revokes
/// one, `None` leaves it as it stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConsentChange {
    /// Grant or revoke the coach's writes to the member's calendar.
    pub calendar_write: Option<bool>,
    /// Grant or revoke the coach's reads of the member's wellness.
    pub wellness_read: Option<bool>,
    /// Turn on or off the coach's AI assistant including the member in the
    /// roster tools.
    pub assistant_read: Option<bool>,
    /// Turn on or off the coach being told of the sessions the member missed.
    pub missed_session_check: Option<bool>,
    /// Grant or revoke the coach being told of a break longer than the
    /// member's usual ones; a revoke while already off ("not now") is still
    /// an answer, and stamped.
    pub routine_detection: Option<bool>,
    /// Grant or revoke the coach's reads of the member's health records (T2).
    pub sensitive_t2_read: Option<bool>,
    /// How long a `sensitive_t2_read` grant holds.
    pub sensitive_window: SensitiveWindow,
}

impl ConsentChange {
    /// The grants a link confirm asks for: each consent named is granted,
    /// each one left out is left as it stands.
    #[must_use]
    pub const fn grants(calendar_write: bool, wellness_read: bool) -> Self {
        Self {
            calendar_write: if calendar_write { Some(true) } else { None },
            wellness_read: if wellness_read { Some(true) } else { None },
            assistant_read: None,
            missed_session_check: None,
            routine_detection: None,
            sensitive_t2_read: None,
            sensitive_window: SensitiveWindow::UntilRevoked,
        }
    }

    /// Whether the change grants anything.
    #[must_use]
    pub const fn grants_any(self) -> bool {
        matches!(self.calendar_write, Some(true))
            || matches!(self.wellness_read, Some(true))
            || matches!(self.assistant_read, Some(true))
            || matches!(self.missed_session_check, Some(true))
            || matches!(self.routine_detection, Some(true))
            || matches!(self.sensitive_t2_read, Some(true))
    }

    /// The change, with every grant `offer` does not carry dropped. A revoke
    /// always stands: withdrawing what is not offered is harmless. Health
    /// records are offered wherever wellness reads are: a group with a
    /// human coach.
    pub(crate) const fn within(self, offer: ConsentOffer) -> Self {
        Self {
            calendar_write: keep(self.calendar_write, offer.calendar_write),
            wellness_read: keep(self.wellness_read, offer.wellness_read),
            assistant_read: keep(self.assistant_read, offer.assistant_read),
            missed_session_check: keep(self.missed_session_check, offer.missed_session_check),
            routine_detection: keep(self.routine_detection, offer.routine_detection),
            sensitive_t2_read: keep(self.sensitive_t2_read, offer.wellness_read),
            sensitive_window: self.sensitive_window,
        }
    }
}

/// `change`, unless it grants what is not `offered`.
const fn keep(change: Option<bool>, offered: bool) -> Option<bool> {
    match change {
        Some(true) if !offered => None,
        other => other,
    }
}

/// `member` grants or revokes their consents to the coach of `group`, as
/// `change` says.
///
/// A grant the relationship does not offer is ignored ([`consent_offer`]).
/// A `wellness_read` grant is stamped even over a standing one: the member
/// agrees to the consent as it reads now, which is how they keep a grant
/// given before it widened ([`wellness_notice_due`]). Every
/// `routine_detection` answer is stamped too, a revoke while already off
/// included: that is "not now" on the card that asks for it
/// ([`routine_detection_notice_due`]). So is every `missed_session_check`
/// answer, turning it on while already on included: that is "keep on" on
/// the card that says it is on ([`missed_session_notice_due`]). Revoking
/// `wellness_read` deletes the wellness the member's confirmed links in the
/// group wrote, whatever it stood at before, so a revoke repeated after a
/// failed purge deletes what the first one left.
///
/// # Errors
///
/// Returns a permission-denied error (`consent_grant_needs_app`) when it
/// grants a consent outside Dravr's own app, a not-found error when `member`
/// is no longer a live member of `group`, or a repository error.
pub async fn set_coach_consents(
    repos: &RepositoryRegistry,
    purge: &Arc<dyn ProviderPurge>,
    registry: &ProviderRegistry,
    group: &CoachingGroup,
    member: Uuid,
    change: ConsentChange,
) -> AppResult<GroupMember> {
    require_app_for_grant(change.grants_any())?;
    let change = change.within(consent_offer(registry, group, member));
    let now = Timestamp::now();
    let group_key = group.id.to_string();
    let consents = match change.sensitive_t2_read {
        Some(t2_read) => {
            repos
                .groups
                .set_coach_sensitive_reads(
                    &group_key,
                    member,
                    change.calendar_write,
                    change.wellness_read,
                    Some((t2_read, change.sensitive_window.until(now))),
                    now,
                )
                .await?
        }
        None => {
            repos
                .groups
                .set_coach_consents(
                    &group_key,
                    member,
                    change.calendar_write,
                    change.wellness_read,
                    now,
                )
                .await?
        }
    }
    .ok_or_else(|| AppError::not_found("Group member"))?;
    let updated = match change.assistant_read {
        Some(granted) => repos
            .groups
            .set_coach_assistant_read(&group_key, member, granted, now)
            .await?
            .ok_or_else(|| AppError::not_found("Group member"))?,
        None => consents,
    };
    let updated = match change.missed_session_check {
        Some(on) => repos
            .groups
            .set_coach_missed_session_check(&group_key, member, on, now)
            .await?
            .ok_or_else(|| AppError::not_found("Group member"))?,
        None => updated,
    };
    let updated = match change.routine_detection {
        Some(on) => repos
            .groups
            .set_coach_routine_detection(&group_key, member, on, now)
            .await?
            .ok_or_else(|| AppError::not_found("Group member"))?,
        None => updated,
    };
    info!(
        group_id = %group.id,
        member_user_id = %member,
        calendar_write = updated.coach_consents.calendar_write,
        wellness_read = updated.coach_consents.wellness_read,
        assistant_read = updated.coach_consents.assistant_read,
        missed_session_check = updated.coach_consents.missed_session_check,
        routine_detection = updated.coach_consents.routine_detection,
        sensitive_t2_read = updated.coach_consents.sensitive_t2_read,
        sensitive_t2_read_until = ?updated.coach_consents.sensitive_t2_read_until,
        "Coach consents set"
    );
    if change.wellness_read == Some(false) {
        purge_member_wellness(repos, purge.as_ref(), group, member).await?;
    }
    Ok(updated)
}

/// Delete the wellness `member`'s confirmed links in `group` wrote: every row
/// the wellness sync filed for them from each link's platform under the
/// tenant they confirmed in, where the link's reads are filed (the sleep,
/// recovery and health rows, the data sources they reference and the sync's
/// cursors over them).
///
/// The member's own wellness stays: another app's is filed under that app,
/// and a login of their own to the link's platform in that tenant files
/// under the platform beside the link, so every row there is then theirs to
/// keep, whatever the link synced before it.
async fn purge_member_wellness(
    repos: &RepositoryRegistry,
    purger: &dyn ProviderPurge,
    group: &CoachingGroup,
    member: Uuid,
) -> AppResult<()> {
    let links = repos
        .delegated_connections
        .list_live_for_member_in_group(group.id, member)
        .await?;
    for link in links
        .iter()
        .filter(|link| link.status == DelegationStatus::Confirmed)
    {
        let tenant = link
            .member_tenant_id
            .ok_or_else(|| AppError::internal("A confirmed link carries no member tenant"))?;
        let own = OwnLogins::of(repos);
        if holds_own_connection(own, member, Some(tenant), &[&link.provider]).await? {
            info!(
                link_id = %link.id,
                group_id = %group.id,
                "Kept the wellness filed under a delegated link's platform: the member's own login files there too"
            );
            continue;
        }
        let purge = purger
            .purge_user_provider_wellness(
                member,
                &tenant,
                &link.provider,
                PurgeReason::WellnessConsentWithdrawn,
            )
            .await?;
        info!(
            link_id = %link.id,
            group_id = %group.id,
            removed = purge.total(),
            "Deleted the wellness read through a delegated link"
        );
    }
    Ok(())
}

/// Whether the call is declared served over one of Dravr's own transports.
///
/// That is [`Transport::is_first_party`]; on REST, the member's session in
/// Dravr's app. Only there does a member grant their coach a consent or
/// answer the notice of the coach's AI tools; an API key, an MCP or A2A
/// client, or an undeclared caller does not.
#[must_use]
pub fn served_in_app() -> bool {
    ai_scope::declared_transport().is_some_and(Transport::is_first_party)
}

/// Refuse a grant made anywhere but Dravr's own app.
///
/// `grants` says whether the request grants anything. A grant is accepted
/// only when the call is declared served over a first-party transport (the
/// member's session in Dravr's app); an API key, an MCP or A2A client, or an
/// undeclared caller cannot grant. A request that only revokes passes.
///
/// # Errors
///
/// Returns a permission-denied error (`consent_grant_needs_app`) for a grant
/// made outside Dravr's own app.
pub(crate) fn require_app_for_grant(grants: bool) -> AppResult<()> {
    if !grants || served_in_app() {
        return Ok(());
    }
    let mut error = AppError::new(
        ErrorCode::PermissionDenied,
        "Grant what your human coach may do in the Dravr app; from here it can only be revoked",
    );
    error.details = Some(Box::new(json!({ "reason": GRANT_NEEDS_APP })));
    Err(error)
}

#[cfg(test)]
mod tests {
    use pierre_core::constants::oauth_providers::{
        GARMIN, INTERVALS_ICU, SCIOTTE_GARMIN, TRAININGPEAKS, WHOOP,
    };

    use super::*;

    /// A signed-in Garmin athlete's session and connection are both
    /// stored under the mirror's slug, so checking Garmin by its own name
    /// alone would miss nearly every Garmin athlete.
    #[test]
    fn an_own_garmin_source_counts_under_its_session_read_mirror_too() {
        let registry = ProviderRegistry::new();
        for link in [INTERVALS_ICU, TRAININGPEAKS] {
            let backends = own_wellness_backends(&registry, link);
            for slug in [GARMIN, SCIOTTE_GARMIN, WHOOP] {
                assert!(
                    backends.iter().any(|b| b == slug),
                    "{link} {slug}: {backends:?}"
                );
            }
            assert!(
                !backends.iter().any(|b| b == link),
                "a link never outranks itself: {backends:?}"
            );
        }
    }

    /// The skip follows the one precedence rule, not a list: a source that
    /// ranks below the link's platform for recovery keeps nothing from it.
    #[test]
    fn only_a_source_ranking_above_the_link_keeps_its_wellness_from_syncing() {
        let registry = ProviderRegistry::new();
        let backends = own_wellness_backends(&registry, GARMIN);
        assert!(backends.iter().any(|b| b == WHOOP), "{backends:?}");
        assert!(!backends.iter().any(|b| b == INTERVALS_ICU), "{backends:?}");
    }

    #[test]
    fn a_relationship_keeps_only_the_grants_it_offers_and_every_revoke() {
        let both = ConsentChange::grants(true, true);
        let calendar_only = ConsentOffer {
            calendar_write: true,
            wellness_read: false,
            assistant_read: false,
            missed_session_check: false,
            routine_detection: false,
        };
        assert_eq!(
            both.within(calendar_only),
            ConsentChange {
                calendar_write: Some(true),
                ..ConsentChange::default()
            }
        );
        let nothing = ConsentOffer {
            calendar_write: false,
            wellness_read: false,
            assistant_read: false,
            missed_session_check: false,
            routine_detection: false,
        };
        assert_eq!(both.within(nothing), ConsentChange::default());
        let opt_in = ConsentChange {
            assistant_read: Some(true),
            ..ConsentChange::default()
        };
        assert!(
            opt_in.grants_any(),
            "an opt-in is a grant: it is held to the app"
        );
        assert_eq!(
            opt_in.within(nothing),
            ConsentChange::default(),
            "bug: an opt-in the offer does not hold is dropped"
        );
        let revokes = ConsentChange {
            calendar_write: Some(false),
            wellness_read: Some(false),
            assistant_read: Some(false),
            missed_session_check: Some(false),
            routine_detection: Some(false),
            sensitive_t2_read: Some(false),
            ..ConsentChange::default()
        };
        assert_eq!(revokes.within(nothing), revokes);
        assert_eq!(
            ConsentChange::grants(false, false),
            ConsentChange::default()
        );
        assert!(!revokes.grants_any());
        assert!(both.grants_any());
    }

    #[test]
    fn health_records_are_offered_with_wellness_and_only_for_thirty_days_or_until_revoked() {
        let records = ConsentChange {
            sensitive_t2_read: Some(true),
            ..ConsentChange::default()
        };
        assert!(
            records.grants_any(),
            "bug: a health-records grant is a grant"
        );
        let coached = ConsentOffer {
            calendar_write: false,
            wellness_read: true,
            assistant_read: false,
            missed_session_check: false,
            routine_detection: false,
        };
        assert_eq!(
            records.within(coached),
            records,
            "bug: a coached group offers the health-records grant"
        );
        let uncoached = ConsentOffer {
            calendar_write: false,
            wellness_read: false,
            assistant_read: false,
            missed_session_check: false,
            routine_detection: false,
        };
        assert_eq!(
            records.within(uncoached).sensitive_t2_read,
            None,
            "bug: a group with no human coach offers no health-records grant"
        );

        let now = Timestamp::now();
        assert_eq!(
            SensitiveWindow::try_from_days(None).unwrap().until(now),
            None,
            "bug: no window holds until revoked"
        );
        assert_eq!(
            SensitiveWindow::try_from_days(Some(30)).unwrap().until(now),
            Some(now + Elapsed::days(30)),
            "bug: a 30-day window lapses 30 days after the grant"
        );
        for refused in [0, 7, 31, 365] {
            assert_eq!(
                SensitiveWindow::try_from_days(Some(refused))
                    .expect_err("bug: only 30 days is a window")
                    .code,
                ErrorCode::InvalidInput,
                "{refused}"
            );
        }
    }

    /// A grant given before the consent widened to every app is told of the
    /// widening until it is given again; one given at the widening or after
    /// it, a revoked one, and one the relationship no longer offers are not.
    #[test]
    fn only_a_standing_grant_from_before_the_widening_is_told_of_it() {
        let offered = ConsentOffer {
            calendar_write: false,
            wellness_read: true,
            assistant_read: true,
            missed_session_check: true,
            routine_detection: true,
        };
        let granted_at = |at: Option<Timestamp>| CoachConsents {
            wellness_read: true,
            wellness_read_at: at,
            ..CoachConsents::default()
        };
        let before = wellness_read_widened_at() - Elapsed::seconds(1);
        assert!(
            wellness_notice_due(offered, granted_at(Some(before))),
            "a grant a second before the widening was given to the narrower consent"
        );
        assert!(
            wellness_notice_due(offered, granted_at(None)),
            "a grant with no instant cannot be shown to postdate the widening"
        );
        assert!(
            !wellness_notice_due(offered, granted_at(Some(wellness_read_widened_at()))),
            "a grant at the widening was given to the consent as it reads now"
        );
        let revoked = CoachConsents {
            wellness_read: false,
            ..granted_at(Some(before))
        };
        assert!(
            !wellness_notice_due(offered, revoked),
            "nothing to keep once revoked"
        );
        let no_coach = ConsentOffer {
            calendar_write: false,
            wellness_read: false,
            assistant_read: false,
            missed_session_check: false,
            routine_detection: false,
        };
        assert!(
            !wellness_notice_due(no_coach, granted_at(Some(before))),
            "a group with no coach asks nothing"
        );
    }

    /// A member sharing with the group's human coach is told once that the
    /// coach's AI tools read them, until they answer; a member who stopped,
    /// the coach themselves and a group with no coach are not.
    #[test]
    fn only_a_sharing_member_who_never_answered_is_told_of_the_coachs_tools() {
        use pierre_core::models::groups::{GroupDigestMode, GroupRespondMode, GroupRole};

        let now = Timestamp::now();
        let coach = Uuid::new_v4();
        let group = |coach_user_id: Option<Uuid>| CoachingGroup {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4().to_string(),
            name: "Les Rouleurs".to_owned(),
            description: None,
            agent_id: Uuid::new_v4().to_string(),
            owner_id: coach,
            coach_user_id,
            peer_data_sharing: false,
            respond_mode: GroupRespondMode::default(),
            digest_mode: GroupDigestMode::default(),
            max_members: 20,
            is_active: true,
            channel_type: None,
            channel_chat_id: None,
            chat_connection: None,
            created_at: now,
            updated_at: now,
        };
        let member = |sharing: bool| GroupMember {
            id: Uuid::new_v4(),
            group_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4().to_string(),
            role: GroupRole::Member,
            peer_sharing_consent: false,
            coach_sharing_consent: sharing,
            coach_sharing_consent_at: Some(now),
            coach_consents: CoachConsents::default(),
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        };
        let coached = group(Some(coach));
        assert!(
            assistant_notice_due(&coached, &member(true), None),
            "a member sharing who never answered is told, however recently they joined"
        );
        assert!(
            !assistant_notice_due(&coached, &member(true), Some(now)),
            "an answer is given once"
        );
        assert!(
            !assistant_notice_due(&coached, &member(false), None),
            "nothing to keep once stopped"
        );
        assert!(
            !assistant_notice_due(&group(None), &member(true), None),
            "a group with no coach asks nothing"
        );
        let mut the_coach = member(true);
        the_coach.user_id = coach;
        assert!(
            !assistant_notice_due(&coached, &the_coach, None),
            "the coach is never told of their own tools"
        );
    }

    /// Routine detection is offered where the group has a human coach other
    /// than the member, is held to the app as any grant, and its card is
    /// due to a sharing member until they answer it, "not now" included.
    #[test]
    fn the_routine_detection_card_is_due_once_to_a_sharing_member_of_a_coached_group() {
        use pierre_core::models::groups::{GroupDigestMode, GroupRespondMode, GroupRole};

        let now = Timestamp::now();
        let coach = Uuid::new_v4();
        let group = |coach_user_id: Option<Uuid>| CoachingGroup {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4().to_string(),
            name: "Les Rouleurs".to_owned(),
            description: None,
            agent_id: Uuid::new_v4().to_string(),
            owner_id: coach,
            coach_user_id,
            peer_data_sharing: false,
            respond_mode: GroupRespondMode::default(),
            digest_mode: GroupDigestMode::default(),
            max_members: 20,
            is_active: true,
            channel_type: None,
            channel_chat_id: None,
            chat_connection: None,
            created_at: now,
            updated_at: now,
        };
        let member = |sharing: bool, answered_at: Option<Timestamp>| GroupMember {
            id: Uuid::new_v4(),
            group_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4().to_string(),
            role: GroupRole::Member,
            peer_sharing_consent: false,
            coach_sharing_consent: sharing,
            coach_sharing_consent_at: Some(now),
            coach_consents: CoachConsents {
                routine_detection_at: answered_at,
                ..CoachConsents::default()
            },
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        };
        let registry = ProviderRegistry::new();
        let coached = group(Some(coach));
        let sharer = member(true, None);
        let offer = consent_offer(&registry, &coached, sharer.user_id);
        assert!(
            offer.routine_detection,
            "bug: a group with a human coach other than the member offers routine detection"
        );
        assert!(
            routine_detection_notice_due(offer, &sharer),
            "bug: a sharing member who never answered is not asked"
        );
        assert!(
            !routine_detection_notice_due(offer, &member(true, Some(now))),
            "bug: the card is asked again after an answer"
        );
        assert!(
            !routine_detection_notice_due(offer, &member(false, None)),
            "bug: a member who does not share with the coach is asked"
        );
        let coachless = consent_offer(&registry, &group(None), sharer.user_id);
        assert!(
            !coachless.routine_detection && !routine_detection_notice_due(coachless, &sharer),
            "bug: a group with no human coach offers or asks routine detection"
        );
        let own = consent_offer(&registry, &coached, coach);
        assert!(
            !own.routine_detection,
            "bug: the coach is offered routine detection of themselves"
        );

        let grant = ConsentChange {
            routine_detection: Some(true),
            ..ConsentChange::default()
        };
        assert!(
            grant.grants_any(),
            "bug: a routine-detection grant is not held to the app"
        );
        assert_eq!(
            grant.within(offer),
            grant,
            "bug: an offered routine-detection grant is dropped"
        );
        assert_eq!(
            grant.within(own),
            ConsentChange::default(),
            "bug: a routine-detection grant the offer does not hold is kept"
        );
        let not_now = ConsentChange {
            routine_detection: Some(false),
            ..ConsentChange::default()
        };
        assert!(
            !not_now.grants_any(),
            "bug: \"not now\" is held to the app like a grant"
        );
        assert_eq!(
            not_now.within(own),
            not_now,
            "bug: a routine-detection revoke is dropped"
        );
    }

    /// The check is on by default, so a sharing member is told once that it
    /// is: until they answer, "keep on" included.
    #[test]
    fn the_missed_session_card_is_due_once_to_a_sharing_member_offered_the_check() {
        use pierre_core::models::groups::GroupRole;

        let now = Timestamp::now();
        let member = |sharing: bool, answered_at: Option<Timestamp>| GroupMember {
            id: Uuid::new_v4(),
            group_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4().to_string(),
            role: GroupRole::Member,
            peer_sharing_consent: false,
            coach_sharing_consent: sharing,
            coach_sharing_consent_at: Some(now),
            coach_consents: CoachConsents {
                missed_session_check_at: answered_at,
                ..CoachConsents::default()
            },
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        };
        let offer = |missed_session_check: bool| ConsentOffer {
            calendar_write: false,
            wellness_read: false,
            assistant_read: false,
            missed_session_check,
            routine_detection: false,
        };
        let sharer = member(true, None);
        assert!(
            sharer.coach_consents.missed_session_check,
            "bug: the check is not on by default"
        );
        assert!(
            missed_session_notice_due(offer(true), &sharer),
            "bug: a sharing member who never answered is not told the check is on"
        );
        assert!(
            !missed_session_notice_due(offer(true), &member(true, Some(now))),
            "bug: the card is shown again after an answer"
        );
        assert!(
            !missed_session_notice_due(offer(true), &member(false, None)),
            "bug: a member who does not share with the coach is shown the card"
        );
        assert!(
            !missed_session_notice_due(offer(false), &sharer),
            "bug: the card is shown where the check is not offered"
        );
        let keep_on = ConsentChange {
            missed_session_check: Some(true),
            ..ConsentChange::default()
        };
        assert_eq!(
            keep_on.within(offer(true)),
            keep_on,
            "bug: \"keep on\" is dropped where the check is offered"
        );
    }

    #[tokio::test]
    async fn only_dravrs_own_app_grants_and_anywhere_revokes() {
        for transport in [Transport::WebApp, Transport::MobileApp] {
            assert!(
                ai_scope::serve_over(transport, async { require_app_for_grant(true) })
                    .await
                    .is_ok(),
                "{transport:?}"
            );
        }
        for transport in [Transport::ApiKey, Transport::McpHttp, Transport::A2a] {
            let refused = ai_scope::serve_over(transport, async { require_app_for_grant(true) })
                .await
                .expect_err("an external caller cannot grant");
            assert!(
                refused.code == ErrorCode::PermissionDenied,
                "{transport:?}: {refused:?}"
            );
            assert_eq!(
                refused.details.as_deref().map(|d| d["reason"].clone()),
                Some(json!(GRANT_NEEDS_APP)),
                "{transport:?}"
            );
            assert!(
                ai_scope::serve_over(transport, async { require_app_for_grant(false) })
                    .await
                    .is_ok(),
                "a revoke passes over {transport:?}"
            );
        }
        assert!(
            require_app_for_grant(true).is_err(),
            "a caller that declared no transport is not vouched for"
        );
        assert!(require_app_for_grant(false).is_ok());
    }
}

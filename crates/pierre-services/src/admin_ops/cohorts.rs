// ABOUTME: Admin cohort membership: put an account in a cohort with an end date, take it out, list a cohort (carnet#2026)
// ABOUTME: One resolver turns an admin's end date, "none" or nothing into the stored instant, for every designation path

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Cohort membership as admins manage it.
//!
//! Shared by the admin routes (`/admin/users/{id}/cohorts/{cohort}`,
//! `/admin/cohorts/{cohort}` and their console twins), so `pierre-cli user
//! cohort` and the console write the same rows. A membership never touches
//! `users.tier`: the quota check, checkout and analytics read it beside the
//! tier.
//!
//! [`resolve_until`] is the one place an end date is decided. An admin who
//! names a date gets that date; `none` gets no end; naming nothing takes the
//! cohort's default from admin configuration (`cohort.<name>.default_until`,
//! see `pierre_config::cohorts`). An alpha invitation calls it with nothing
//! named when it is redeemed; a signup code calls it when it is minted, with
//! the admin's `--until` or nothing. Both then write the membership through
//! [`grant_on_sign_up`].
//!
//! [`backfill_cohort`] puts every account an admin's segment selects in a
//! cohort at once, on launch day: active since a day, optionally created
//! before another. The segment holds Active accounts, plus Pending ones when
//! the admin asks (the alpha testers who signed up but were never let in),
//! never a Suspended or switched-off one; Pending ones need a created-before
//! day, so an account that signs up after billing opens meets the plan step
//! rather than the cohort. "Active since" reads `users.last_active`, the
//! stamp every login, session refresh, authenticated request (a session or
//! connector JWT, or an API key) and messaging turn writes; the Strava seat
//! reclaim measures idle time from the same column. Every write on the row
//! stamps it too (a tier, display name or password change, a whole-row
//! update), so an account an admin re-tiered after the day counts as active;
//! an approval or a suspension does not stamp it.

use std::collections::{HashMap, HashSet};

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_config::cohorts::{
    compiled_default_until, default_until_key, parse_until, parse_window_end,
    BILLING_WINDOW_END_KEY, DEFAULT_BILLING_WINDOW_END,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    last_day_of, start_of_cohort_day, until_from_date, User, UserCohort, UserCohortGrant,
    UserStatus,
};
use pierre_database::RepositoryRegistry;
use pierre_middleware::mask_email;
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};
use serde::Serialize;
use tracing::{info, warn};
use uuid::Uuid;

use crate::analytics::{cache_user_cohorts, evict_user_cohort};

/// One account's membership of a cohort, as the admin surfaces show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CohortMember {
    /// The member.
    pub user_id: Uuid,
    /// The member's address; `None` only when the account could not be read.
    pub email: Option<String>,
    /// The cohort.
    pub cohort: UserCohort,
    /// When the account first joined the cohort.
    pub granted_at: Timestamp,
    /// The first instant the membership no longer holds; `None` for no end.
    pub until_at: Option<Timestamp>,
    /// The last day the membership holds, in Montreal: the date an admin
    /// typed. `None` for no end.
    pub until: Option<CivilDate>,
    /// Whether the membership holds now.
    pub active: bool,
    /// The admin who granted it, when attributable.
    pub granted_by: Option<Uuid>,
    /// Admin-facing note.
    pub note: Option<String>,
}

impl CohortMember {
    /// The member view of `grant` at `now`, with the account's address.
    ///
    /// # Errors
    ///
    /// Returns the zone error of [`last_day_of`] when the end cannot be read
    /// back as a date.
    pub fn from_grant(
        grant: UserCohortGrant,
        email: Option<String>,
        now: Timestamp,
    ) -> AppResult<Self> {
        let active = grant.is_active_at(now);
        let until = grant.until_at.map(last_day_of).transpose()?;
        Ok(Self {
            user_id: grant.user_id,
            email,
            cohort: grant.cohort,
            granted_at: grant.granted_at,
            until_at: grant.until_at,
            until,
            active,
            granted_by: grant.granted_by,
            note: grant.note,
        })
    }
}

/// The instant a membership of `cohort` ends, from what the admin asked.
///
/// `explicit` is the admin's own end: a `YYYY-MM-DD` date (the last day the
/// membership holds, read in Montreal) or `none` for no end. `None` means the
/// admin named nothing, and the cohort's default end date in admin
/// configuration is taken, read system-wide; the compiled default stands in
/// when no configuration is wired or the parameter is unregistered.
///
/// # Errors
///
/// Returns an invalid-input error for an `explicit` value that is neither a
/// date nor `none`; an internal error when the stored default is not one
/// (a row edited in the database never went through the catalog's check); and
/// the configuration read's own error when it fails.
pub async fn resolve_until(
    config: Option<&dyn AdminConfigLookup>,
    cohort: UserCohort,
    explicit: Option<&str>,
) -> AppResult<Option<Timestamp>> {
    let last_day = match explicit {
        Some(text) => parse_until(text).map_err(AppError::invalid_input)?,
        None => configured_last_day(config, cohort).await?,
    };
    last_day.map(until_from_date).transpose()
}

/// The cohort's default last day from admin configuration, or the compiled
/// default when none is wired.
async fn configured_last_day(
    config: Option<&dyn AdminConfigLookup>,
    cohort: UserCohort,
) -> AppResult<Option<CivilDate>> {
    let compiled = || parse_until(compiled_default_until(cohort)).map_err(AppError::internal);
    let Some(config) = config else {
        return compiled();
    };
    let key = default_until_key(cohort);
    let Some(value) = config.get_value(key, ConfigLookupScope::global()).await? else {
        return compiled();
    };
    let text = value
        .as_str()
        .ok_or_else(|| AppError::internal(format!("{key} holds {value}, not a date or none")))?;
    parse_until(text).map_err(|message| AppError::internal(format!("{key}: {message}")))
}

/// The last day of the billing launch window, `billing_launch.window_end`.
///
/// Read system-wide in admin configuration, as a day in Montreal: the day
/// the founding offer for alpha testers ends. The compiled default stands in
/// when no configuration is wired or the parameter is unregistered.
///
/// # Errors
///
/// Returns an internal error when the stored value is not a date (a row
/// edited in the database never went through the catalog's check), and the
/// configuration read's own error when it fails.
pub async fn launch_window_end(config: Option<&dyn AdminConfigLookup>) -> AppResult<CivilDate> {
    let compiled = || parse_window_end(DEFAULT_BILLING_WINDOW_END).map_err(AppError::internal);
    let Some(config) = config else {
        return compiled();
    };
    let Some(value) = config
        .get_value(BILLING_WINDOW_END_KEY, ConfigLookupScope::global())
        .await?
    else {
        return compiled();
    };
    let text = value.as_str().ok_or_else(|| {
        AppError::internal(format!(
            "{BILLING_WINDOW_END_KEY} holds {value}, not a date"
        ))
    })?;
    parse_window_end(text)
        .map_err(|message| AppError::internal(format!("{BILLING_WINDOW_END_KEY}: {message}")))
}

/// Put `user_id` in `cohort`, or move the end, granter and note of the
/// membership the account already holds; the first grant's time is kept.
///
/// `until` is the admin's end as [`resolve_until`] reads it. Returns the
/// membership as stored.
///
/// # Errors
///
/// Returns not-found for an account that does not exist, invalid-input for an
/// end that is not a date or `none`, and the repository's error when the
/// write fails.
pub async fn set_cohort(
    repos: &RepositoryRegistry,
    config: Option<&dyn AdminConfigLookup>,
    user_id: Uuid,
    cohort: UserCohort,
    until: Option<&str>,
    note: Option<String>,
    granted_by: Option<Uuid>,
) -> AppResult<CohortMember> {
    let user = account(repos, user_id).await?;
    let until_at = resolve_until(config, cohort, until).await?;
    let now = Timestamp::now();
    repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            user_id,
            cohort,
            granted_at: now,
            until_at,
            granted_by,
            note,
        })
        .await?;
    let memberships = repos.user_cohorts.list_for_user(user_id).await?;
    cache_user_cohorts(&user_id.to_string(), &memberships);
    let stored = memberships
        .into_iter()
        .find(|grant| grant.cohort == cohort)
        .ok_or_else(|| {
            AppError::internal(format!(
                "the {} membership just written is not there",
                cohort.label()
            ))
        })?;
    info!(
        target_user_id = %user_id,
        target_user_email = %mask_email(&user.email),
        cohort = cohort.label(),
        until_at = ?until_at,
        granted_by = ?granted_by,
        "Cohort membership set"
    );
    CohortMember::from_grant(stored, Some(user.email), now)
}

/// Put an account a sign-up path just let in into `cohort`: an alpha
/// invitation redeemed, or a signup code minted with a cohort.
///
/// A membership the account already holds is left as it stands, so a
/// sign-up path never moves an end an admin set. `until_at` is the end the
/// path resolved; `via` names the path in the row's note. Returns whether a
/// membership was written.
///
/// # Errors
///
/// Returns the repository's error when the write fails.
pub async fn grant_on_sign_up(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    cohort: UserCohort,
    until_at: Option<Timestamp>,
    granted_by: Option<Uuid>,
    via: &str,
) -> AppResult<bool> {
    let inserted = repos
        .user_cohorts
        .backfill(cohort, until_at, granted_by, Some(via), &[user_id])
        .await?;
    let granted = inserted > 0;
    info!(
        target_user_id = %user_id,
        cohort = cohort.label(),
        until_at = ?until_at,
        granted_by = ?granted_by,
        via = %via,
        granted,
        "Cohort membership granted on sign-up"
    );
    Ok(granted)
}

/// Take `user_id` out of `cohort`. Returns `true` when the account was in it.
///
/// # Errors
///
/// Returns the repository's error when the delete fails.
pub async fn unset_cohort(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    cohort: UserCohort,
) -> AppResult<bool> {
    let removed = repos.user_cohorts.delete(user_id, cohort).await?;
    // Re-read what the account still holds, so its analytics person stops
    // carrying the cohort it left on this pod at once.
    match repos.user_cohorts.list_for_user(user_id).await {
        Ok(memberships) => cache_user_cohorts(&user_id.to_string(), &memberships),
        Err(error) => {
            evict_user_cohort(&user_id.to_string());
            warn!(
                target_user_id = %user_id,
                error = %error,
                "remaining cohorts could not be re-read; the analytics cohort cache entry was dropped"
            );
        }
    }
    info!(
        target_user_id = %user_id,
        cohort = cohort.label(),
        removed,
        "Cohort membership removed"
    );
    Ok(removed)
}

/// Every member of `cohort`, ended memberships included, earliest grant
/// first, each with its address and whether it holds now.
///
/// # Errors
///
/// Returns the repository's error when a read fails.
pub async fn list_cohort(
    repos: &RepositoryRegistry,
    cohort: UserCohort,
) -> AppResult<Vec<CohortMember>> {
    let grants = repos.user_cohorts.list_by_cohort(cohort).await?;
    let ids: Vec<Uuid> = grants.iter().map(|grant| grant.user_id).collect();
    let mut users: HashMap<Uuid, User> = repos.users.get_global_many(&ids).await?;
    let now = Timestamp::now();
    grants
        .into_iter()
        .map(|grant| {
            let email = users.remove(&grant.user_id).map(|user| user.email);
            CohortMember::from_grant(grant, email, now)
        })
        .collect()
}

/// Refuse a segment that would put a Pending account signing up after billing
/// opens in the cohort: one that includes Pending accounts needs a
/// created-before day, and one no later than today in Montreal (`now`'s day).
fn refuse_open_pending_segment(segment: BackfillSegment, now: Timestamp) -> AppResult<()> {
    if !segment.include_pending {
        return Ok(());
    }
    let Some(created_before) = segment.created_before else {
        return Err(AppError::invalid_input(
            "including pending accounts needs a created-before day: an account \
             that signs up after billing opens must be asked its plan, not put in \
             the cohort",
        ));
    };
    if start_of_cohort_day(created_before)? > now {
        return Err(AppError::invalid_input(format!(
            "including pending accounts needs a created-before day no later than \
             today in Montreal, not {created_before}: an account that signs up \
             after billing opens must be asked its plan, not put in the cohort"
        )));
    }
    Ok(())
}

/// The accounts a cohort backfill selects.
///
/// Days are read in Montreal, as a cohort's end date is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackfillSegment {
    /// Selects the accounts whose `users.last_active` is at or after the
    /// start of this day.
    pub active_since: CivilDate,
    /// When set, keeps only the accounts created before the start of this
    /// day: "before launch day".
    pub created_before: Option<CivilDate>,
    /// Also selects Pending accounts: signed up, never let in. Needs
    /// `created_before`, so an account created after billing opens is asked
    /// its plan rather than put in the cohort. Suspended accounts are never
    /// selected.
    pub include_pending: bool,
}

/// What a cohort backfill selected and wrote, or with `dry_run` would write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CohortBackfill {
    /// The cohort.
    pub cohort: UserCohort,
    /// The last day every new membership holds, in Montreal; `None` for no
    /// end.
    pub until: Option<CivilDate>,
    /// The first instant every new membership no longer holds; `None` for no
    /// end.
    pub until_at: Option<Timestamp>,
    /// The segment's "active since" day.
    pub active_since: CivilDate,
    /// The segment's "created before" day, when it has one.
    pub created_before: Option<CivilDate>,
    /// Whether the segment takes Pending accounts as well as Active ones.
    pub include_pending: bool,
    /// Whether nothing was written.
    pub dry_run: bool,
    /// How many accounts the segment selects.
    pub eligible: usize,
    /// How many of `eligible` are Pending; always 0 without
    /// `include_pending`.
    pub pending: usize,
    /// How many of those already hold a row of the cohort, ended or not: a
    /// backfill leaves each untouched.
    pub already_members: usize,
    /// How many memberships the backfill writes: `eligible` less
    /// `already_members`.
    pub would_grant: usize,
    /// How many memberships were written; `None` on a dry run.
    pub granted: Option<u64>,
}

/// Whether `user` falls in a segment active at or after `active_from` and,
/// when `created_until` is set, created before it.
///
/// An `Active` account is selected, and a `Pending` one only with
/// `include_pending`: an alpha tester who signed up and was never let in. A
/// `Suspended` account was put out and a switched-off one is off, so neither
/// is ever selected.
fn in_segment(
    user: &User,
    active_from: Timestamp,
    created_until: Option<Timestamp>,
    include_pending: bool,
) -> bool {
    (user.user_status == UserStatus::Active
        || (include_pending && user.user_status == UserStatus::Pending))
        && user.is_active
        && user.last_active >= active_from
        && created_until.is_none_or(|until| user.created_at < until)
}

/// The note a backfilled membership carries: the segment that selected it.
fn backfill_note(segment: BackfillSegment) -> String {
    let since = segment.active_since;
    let note = segment.created_before.map_or_else(
        || format!("backfill: active since {since}"),
        |before| format!("backfill: active since {since}, created before {before}"),
    );
    if segment.include_pending {
        format!("{note}, pending included")
    } else {
        note
    }
}

/// The accounts a backfill reads its segment from: every Active one, and
/// every Pending one when the segment includes them. The two status sets do
/// not overlap, so no account is read twice.
async fn backfill_candidates(
    repos: &RepositoryRegistry,
    include_pending: bool,
) -> AppResult<Vec<User>> {
    let mut accounts = repos.users.get_by_status("active", None).await?;
    if include_pending {
        accounts.extend(repos.users.get_by_status("pending", None).await?);
    }
    Ok(accounts)
}

/// Put every account `segment` selects in `cohort` with the end `until`, a
/// `YYYY-MM-DD` last day or `none`, as [`resolve_until`] reads it.
///
/// A membership an account already holds, ended or not, is left as it stands,
/// so a re-run writes nothing and never moves an end an admin set. With
/// `dry_run`, nothing is written and the result says how many memberships a
/// real run would write. The new rows carry `granted_by` and a note naming
/// the segment.
///
/// The segment is read in Rust over every Active account (and every Pending
/// one when the segment includes them) rather than in SQL: on `SQLite`,
/// `users.last_active` holds two text shapes (RFC 3339 on insert,
/// `CURRENT_TIMESTAMP`'s `YYYY-MM-DD HH:MM:SS` on update) that do not compare
/// as text, while the `Timestamp` decoder reads both as instants.
///
/// # Errors
///
/// Returns invalid-input for a cohort only an admin naming the account grants
/// ([`UserCohort::granted_without_naming_account`]), for a segment that
/// includes Pending accounts without a created-before day or with one after
/// today, and for an end that is neither a date nor `none`; and the
/// repository's error when a read or the write fails.
pub async fn backfill_cohort(
    repos: &RepositoryRegistry,
    cohort: UserCohort,
    until: &str,
    segment: BackfillSegment,
    dry_run: bool,
    granted_by: Option<Uuid>,
) -> AppResult<CohortBackfill> {
    if !cohort.granted_without_naming_account() {
        return Err(AppError::invalid_input(format!(
            "a backfill cannot grant the {} cohort: an admin grants it to a named account",
            cohort.label()
        )));
    }
    refuse_open_pending_segment(segment, Timestamp::now())?;
    let until_at = resolve_until(None, cohort, Some(until)).await?;
    let until_day = until_at.map(last_day_of).transpose()?;
    let active_from = start_of_cohort_day(segment.active_since)?;
    let created_until = segment
        .created_before
        .map(start_of_cohort_day)
        .transpose()?;

    let candidates = backfill_candidates(repos, segment.include_pending).await?;
    let selected: Vec<&User> = candidates
        .iter()
        .filter(|user| in_segment(user, active_from, created_until, segment.include_pending))
        .collect();
    let pending = selected
        .iter()
        .filter(|user| user.user_status == UserStatus::Pending)
        .count();
    let eligible: Vec<Uuid> = selected.iter().map(|user| user.id).collect();
    let members: HashSet<Uuid> = repos
        .user_cohorts
        .list_by_cohort(cohort)
        .await?
        .into_iter()
        .map(|grant| grant.user_id)
        .collect();
    let already_members = eligible.iter().filter(|id| members.contains(*id)).count();
    let would_grant = eligible.len() - already_members;

    let granted = if dry_run {
        None
    } else {
        let note = backfill_note(segment);
        Some(
            repos
                .user_cohorts
                .backfill(cohort, until_at, granted_by, Some(note.as_str()), &eligible)
                .await?,
        )
    };
    info!(
        cohort = cohort.label(),
        until_at = ?until_at,
        active_since = %segment.active_since,
        created_before = ?segment.created_before,
        include_pending = segment.include_pending,
        dry_run,
        eligible = eligible.len(),
        pending,
        already_members,
        would_grant,
        granted = ?granted,
        granted_by = ?granted_by,
        "Cohort backfill processed"
    );
    Ok(CohortBackfill {
        cohort,
        until: until_day,
        until_at,
        active_since: segment.active_since,
        created_before: segment.created_before,
        include_pending: segment.include_pending,
        dry_run,
        eligible: eligible.len(),
        pending,
        already_members,
        would_grant,
        granted,
    })
}

/// The account `user_id` names.
async fn account(repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<User> {
    repos
        .users
        .get_global(user_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("User {user_id}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn day(year: i32, month: u32, day: u32) -> CivilDate {
        CivilDate::from_ymd(year, month, day).unwrap()
    }

    /// An account in good standing created and last seen at the two instants.
    fn account_at(created_at: &str, last_active: &str) -> User {
        let mut user = User::new("segment@example.com".to_owned(), "hash".to_owned(), None);
        user.created_at = at(created_at);
        user.last_active = at(last_active);
        user
    }

    #[test]
    fn the_segment_starts_at_the_active_since_instant_inclusive() {
        let from = at("2026-09-01T04:00:00Z");
        assert!(in_segment(
            &account_at("2026-01-01T00:00:00Z", "2026-09-01T04:00:00Z"),
            from,
            None,
            false
        ));
        assert!(!in_segment(
            &account_at("2026-01-01T00:00:00Z", "2026-09-01T03:59:59Z"),
            from,
            None,
            false
        ));
    }

    #[test]
    fn created_before_keeps_only_older_accounts_exclusive() {
        let from = at("2026-09-01T04:00:00Z");
        let until = Some(at("2026-12-01T05:00:00Z"));
        assert!(in_segment(
            &account_at("2026-12-01T04:59:59Z", "2026-11-15T00:00:00Z"),
            from,
            until,
            false
        ));
        assert!(!in_segment(
            &account_at("2026-12-01T05:00:00Z", "2026-12-02T00:00:00Z"),
            from,
            until,
            false
        ));
    }

    #[test]
    fn an_account_out_of_good_standing_is_never_selected() {
        let from = at("2026-09-01T04:00:00Z");
        let mut suspended = account_at("2026-01-01T00:00:00Z", "2026-10-01T00:00:00Z");
        suspended.user_status = UserStatus::Suspended;
        assert!(
            !in_segment(&suspended, from, None, false),
            "bug: a Suspended account is selected"
        );
        let mut switched_off = account_at("2026-01-01T00:00:00Z", "2026-10-01T00:00:00Z");
        switched_off.is_active = false;
        assert!(
            !in_segment(&switched_off, from, None, false),
            "bug: a switched-off Active account is selected"
        );
    }

    #[test]
    fn a_pending_account_is_selected_only_when_pending_is_included() {
        let from = at("2026-09-01T04:00:00Z");
        let until = Some(at("2026-12-01T05:00:00Z"));
        let mut pending = account_at("2026-03-01T00:00:00Z", "2026-10-01T00:00:00Z");
        pending.user_status = UserStatus::Pending;
        assert!(
            !in_segment(&pending, from, until, false),
            "bug: a Pending account is selected without include_pending"
        );
        assert!(
            in_segment(&pending, from, until, true),
            "bug: a Pending account in the segment is left out with include_pending"
        );
        let mut late = account_at("2026-12-01T05:00:00Z", "2026-12-02T00:00:00Z");
        late.user_status = UserStatus::Pending;
        assert!(
            !in_segment(&late, from, until, true),
            "a pending account created on or after the created-before day stays out"
        );
    }

    #[test]
    fn a_suspended_or_switched_off_account_is_never_selected_even_with_pending_included() {
        let from = at("2026-09-01T04:00:00Z");
        let until = Some(at("2026-12-01T05:00:00Z"));
        let mut suspended = account_at("2026-01-01T00:00:00Z", "2026-10-01T00:00:00Z");
        suspended.user_status = UserStatus::Suspended;
        assert!(
            !in_segment(&suspended, from, until, true),
            "bug: a Suspended account is selected because Pending ones are included"
        );
        let mut pending_switched_off = account_at("2026-01-01T00:00:00Z", "2026-10-01T00:00:00Z");
        pending_switched_off.user_status = UserStatus::Pending;
        pending_switched_off.is_active = false;
        assert!(
            !in_segment(&pending_switched_off, from, until, true),
            "bug: a switched-off Pending account is selected"
        );
    }

    #[test]
    fn a_pending_segment_needs_a_created_before_day_no_later_than_today() {
        let today = day(2026, 12, 18);
        let now = start_of_cohort_day(today).unwrap();
        let segment = |created_before, include_pending| BackfillSegment {
            active_since: day(2025, 1, 1),
            created_before,
            include_pending,
        };
        assert!(
            refuse_open_pending_segment(segment(None, true), now).is_err(),
            "bug: Pending accounts are backfilled with no created-before day"
        );
        assert!(
            refuse_open_pending_segment(segment(Some(day(2026, 12, 19)), true), now).is_err(),
            "bug: a created-before day after today lets in accounts that sign up after launch"
        );
        assert!(
            refuse_open_pending_segment(segment(Some(today), true), now).is_ok(),
            "bug: today as the created-before day is refused"
        );
        assert!(
            refuse_open_pending_segment(segment(Some(day(2026, 12, 19)), false), now).is_ok(),
            "bug: an Active-only segment is held to the Pending rule"
        );
    }

    #[test]
    fn the_note_names_the_segment() {
        let since = day(2026, 9, 1);
        assert_eq!(
            backfill_note(BackfillSegment {
                active_since: since,
                created_before: None,
                include_pending: false,
            }),
            "backfill: active since 2026-09-01"
        );
        assert_eq!(
            backfill_note(BackfillSegment {
                active_since: since,
                created_before: Some(day(2026, 12, 1)),
                include_pending: false,
            }),
            "backfill: active since 2026-09-01, created before 2026-12-01"
        );
    }

    #[test]
    fn the_note_says_pending_was_included() {
        assert_eq!(
            backfill_note(BackfillSegment {
                active_since: day(2025, 1, 1),
                created_before: Some(day(2026, 12, 1)),
                include_pending: true,
            }),
            "backfill: active since 2025-01-01, created before 2026-12-01, pending included",
            "bug: the note does not say Pending accounts were included"
        );
    }
}

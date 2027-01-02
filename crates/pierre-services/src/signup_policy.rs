// ABOUTME: The admin's bounds on self-serve sign-up: kill switch, 24-hour and hourly ceilings, activation on a proven address
// ABOUTME: Read from system_settings per sign-up, so tripping the switch needs no deploy (carnet#1063)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What lets a stranger create an account, and what bounds it.
//!
//! Four admin knobs in `system_settings`:
//!
//! - **open** — the kill switch. Closed, every self-serve door refuses: the
//!   public register form, the messaging link page, in-chat sign-up and a
//!   first Google sign-in. An admin's own door (an invitation) stays
//!   open, since an admin vouches for those accounts. Closed, it also holds
//!   the accounts already waiting: confirming an address still records the
//!   proof, and activates nobody an admin did not name.
//! - **daily limit** — the most accounts self-serve sign-up admits in any 24
//!   hours. Counted from the `users` table, whatever created the rows, because
//!   that is the one count every replica and every deploy agrees on.
//! - **hourly limit** — the most accounts strangers open in any hour, all
//!   clients together. Counted from the places self-serve sign-up takes
//!   (`self_serve_signups`), so neither an invitation nor a signup code's
//!   cohort uses it up. A place is taken before the account is written and
//!   given back when none was, so sign-ups arriving together cannot all read
//!   the same free place.
//! - **activate on a verified email** — when on, proving the address
//!   activates an account no auto-approval rule admitted. This is how sign-up
//!   opens without `AUTO_APPROVE_USERS`, which admits an address nobody proved.
//!   It works only behind a real bot check: without one it cannot be turned
//!   on, and a stored "on" is read as off.
//!
//! Reopening the switch activates nobody by itself: an account held while it
//! was closed is let in at its next sign-in, when a rule still admits it and
//! its address is proven. An admin who does not want those accounts clears
//! the pending queue before reopening.
//!
//! None has an environment tier: the row is the only authority, so an
//! admin trips the switch from the console or `pierre-cli settings signup`
//! and every replica reads it on the next sign-up.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_config::constants::signup as defaults;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_database::backends::factory::Database;
use pierre_database::database::system_settings::{
    SETTING_SIGNUP_ACTIVATE_ON_VERIFIED_EMAIL, SETTING_SIGNUP_DAILY_LIMIT,
    SETTING_SIGNUP_DAILY_LIMIT_RESET_AT, SETTING_SIGNUP_HOURLY_LIMIT, SETTING_SIGNUP_OPEN,
};
use pierre_database::RepositoryRegistry;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::email_verification::resolve_clamped;

/// How long the daily ceiling looks back.
const DAY: Elapsed = Elapsed::hours(24);

/// How long the hourly ceiling looks back.
const HOUR: Elapsed = Elapsed::hours(1);

/// What a self-serve sign-up refused by the kill switch or a ceiling reads.
/// It names neither: whoever is refused only needs to know to come back.
pub const SIGNUP_PAUSED: &str = "Sign-up is paused right now. Please try again later.";

/// What an admin turning on activation by email confirmation reads on a
/// server whose sign-up form has no bot check.
pub const ACTIVATION_NEEDS_HUMAN_CHECK: &str =
    "activate_on_verified_email needs the sign-up bot check: \
     set real TURNSTILE_SITE_KEY and TURNSTILE_SECRET_KEY values first";

/// The refusal of a sign-up the admin's bounds do not admit.
fn paused() -> AppError {
    AppError::new(ErrorCode::QuotaExceeded, SIGNUP_PAUSED)
}

/// Whether `error` is the admin's bounds refusing a sign-up (a closed kill
/// switch or a reached ceiling), so a door can say [`SIGNUP_PAUSED`] instead
/// of a refusal that blames the person's account or input.
#[must_use]
pub fn is_signup_paused(error: &AppError) -> bool {
    error.code == ErrorCode::QuotaExceeded && error.message.ends_with(SIGNUP_PAUSED)
}

/// The sign-up bounds in force right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignupPolicy {
    /// Whether self-serve sign-up admits new accounts
    pub open: bool,
    /// The most accounts admitted in any 24 hours; zero sets no ceiling
    pub daily_limit: i64,
    /// The most accounts strangers open in any hour; zero sets no ceiling
    pub hourly_limit: i64,
    /// Whether proving the address activates an account no rule admitted,
    /// right now: stored on, with a bot check configured
    pub activate_on_verified_email: bool,
    /// Whether that activation is stored on and waits for a bot check
    pub activation_needs_human_check: bool,
}

impl Default for SignupPolicy {
    fn default() -> Self {
        Self {
            open: true,
            daily_limit: defaults::DEFAULT_DAILY_LIMIT,
            hourly_limit: defaults::DEFAULT_HOURLY_LIMIT,
            activate_on_verified_email: false,
            activation_needs_human_check: false,
        }
    }
}

/// The fields an admin changes; `None` leaves a field as stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignupPolicyUpdate {
    /// The kill switch
    pub open: Option<bool>,
    /// The 24-hour ceiling, zero for none
    pub daily_limit: Option<i64>,
    /// The hourly ceiling, zero for none
    pub hourly_limit: Option<i64>,
    /// Activation on a proven address
    pub activate_on_verified_email: Option<bool>,
}

/// Read one boolean setting, `default` when the row is absent, unreadable or
/// neither `true` nor `false`.
async fn resolve_flag(db: &Database, key: &str, default: bool) -> bool {
    match db.get_system_setting(key).await {
        Ok(Some(setting)) => match setting.value.trim().to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => {
                warn!(
                    setting = key,
                    "system setting is not a boolean; using the compiled default"
                );
                default
            }
        },
        Ok(None) => default,
        Err(e) => {
            warn!(setting = key, error = %e, "failed to read system setting; using the compiled default");
            default
        }
    }
}

/// Whether the kill switch admits self-serve sign-ups right now.
async fn resolve_open(db: &Database) -> bool {
    resolve_flag(db, SETTING_SIGNUP_OPEN, SignupPolicy::default().open).await
}

/// The 24-hour ceiling in force right now.
async fn resolve_daily_limit(db: &Database) -> i64 {
    resolve_clamped(
        db,
        SETTING_SIGNUP_DAILY_LIMIT,
        defaults::DEFAULT_DAILY_LIMIT,
        defaults::MIN_DAILY_LIMIT,
        defaults::MAX_DAILY_LIMIT,
    )
    .await
}

/// The hourly ceiling in force right now.
async fn resolve_hourly_limit(db: &Database) -> i64 {
    resolve_clamped(
        db,
        SETTING_SIGNUP_HOURLY_LIMIT,
        defaults::DEFAULT_HOURLY_LIMIT,
        defaults::MIN_HOURLY_LIMIT,
        defaults::MAX_HOURLY_LIMIT,
    )
    .await
}

/// Resolve the sign-up bounds in force right now, on a server whose sign-up
/// form has a bot check when `human_check` says so.
///
/// Never fails. A setting that cannot be read takes its default: the switch
/// stays open, because a database hiccup must not close sign-up by itself, and
/// activation stays off, so the same hiccup never opens it either.
pub async fn resolve_signup_policy(db: &Database, human_check: bool) -> SignupPolicy {
    let activation = resolve_flag(
        db,
        SETTING_SIGNUP_ACTIVATE_ON_VERIFIED_EMAIL,
        SignupPolicy::default().activate_on_verified_email,
    )
    .await;
    SignupPolicy {
        open: resolve_open(db).await,
        daily_limit: resolve_daily_limit(db).await,
        hourly_limit: resolve_hourly_limit(db).await,
        activate_on_verified_email: activation && human_check,
        activation_needs_human_check: activation && !human_check,
    }
}

/// Refuse a ceiling outside `[min, max]`.
fn check_limit(field: &str, limit: Option<i64>, min: i64, max: i64) -> AppResult<()> {
    match limit {
        Some(limit) if !(min..=max).contains(&limit) => Err(AppError::invalid_input(format!(
            "{field} must be between {min} and {max} (0 sets no ceiling)"
        ))),
        _ => Ok(()),
    }
}

/// Store the fields `update` names.
///
/// # Errors
///
/// Returns an invalid-input error for a ceiling outside its range, and for
/// turning activation on a proven address on while `human_check` says this
/// server's sign-up form has no bot check, both before anything is written;
/// an internal error when a write fails.
pub async fn set_signup_policy(
    db: &Database,
    update: SignupPolicyUpdate,
    human_check: bool,
) -> AppResult<()> {
    check_limit(
        "daily_limit",
        update.daily_limit,
        defaults::MIN_DAILY_LIMIT,
        defaults::MAX_DAILY_LIMIT,
    )?;
    check_limit(
        "hourly_limit",
        update.hourly_limit,
        defaults::MIN_HOURLY_LIMIT,
        defaults::MAX_HOURLY_LIMIT,
    )?;
    if update.activate_on_verified_email == Some(true) && !human_check {
        return Err(AppError::invalid_input(ACTIVATION_NEEDS_HUMAN_CHECK));
    }
    let writes = [
        (SETTING_SIGNUP_OPEN, update.open.map(|v| v.to_string())),
        (
            SETTING_SIGNUP_DAILY_LIMIT,
            update.daily_limit.map(|v| v.to_string()),
        ),
        (
            SETTING_SIGNUP_HOURLY_LIMIT,
            update.hourly_limit.map(|v| v.to_string()),
        ),
        (
            SETTING_SIGNUP_ACTIVATE_ON_VERIFIED_EMAIL,
            update.activate_on_verified_email.map(|v| v.to_string()),
        ),
    ];
    for (key, value) in writes {
        let Some(value) = value else { continue };
        db.set_system_setting(key, &value).await.map_err(|e| {
            error!(setting = key, error = %e, "Failed to store sign-up setting");
            AppError::internal(format!("Failed to store sign-up setting {key}: {e}"))
        })?;
    }
    Ok(())
}

/// The accounts a ceiling counts right now, and since when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CeilingCount {
    /// The window's start: the later of one window ago and the last reset
    pub since: Timestamp,
    /// Accounts counted since then
    pub counted: i64,
}

/// When an admin last reset the ceilings' counts, `None` when never or when
/// the row cannot be read or parsed. An unreadable reset counts the full
/// window, so a database hiccup never widens the ceiling.
async fn resolve_reset_at(db: &Database) -> Option<Timestamp> {
    match db
        .get_system_setting(SETTING_SIGNUP_DAILY_LIMIT_RESET_AT)
        .await
    {
        Ok(Some(setting)) => Timestamp::parse_from_rfc3339(setting.value.trim())
            .map_err(|e| warn!(error = %e, "sign-up reset time is not RFC 3339; ignoring it"))
            .ok(),
        Ok(None) => None,
        Err(e) => {
            warn!(error = %e, "failed to read the sign-up reset time; counting the full window");
            None
        }
    }
}

/// The start of a window `length` long that ends now, cut short by an
/// admin's reset inside it.
async fn window_start(db: &Database, length: Elapsed) -> Timestamp {
    let earliest = Timestamp::now() - length;
    resolve_reset_at(db)
        .await
        .map_or(earliest, |reset_at| reset_at.max(earliest))
}

/// How many accounts the daily ceiling counts right now, whatever created
/// them.
///
/// # Errors
///
/// Returns the repository's error when the count fails.
pub async fn ceiling_count(db: &Database, repos: &RepositoryRegistry) -> AppResult<CeilingCount> {
    let since = window_start(db, DAY).await;
    let counted = repos.users.count_created_since(since).await?;
    Ok(CeilingCount { since, counted })
}

/// How many accounts strangers opened in the hourly ceiling's window.
///
/// # Errors
///
/// Returns the repository's error when the count fails.
pub async fn hourly_count(db: &Database, repos: &RepositoryRegistry) -> AppResult<CeilingCount> {
    let since = window_start(db, HOUR).await;
    let counted = repos.self_serve_signups.count_places_since(since).await?;
    Ok(CeilingCount { since, counted })
}

/// Restart both ceilings' counts from zero now, leaving the limits as they
/// are (carnet#1131). Returns the new windows' start.
///
/// # Errors
///
/// Returns an internal error when the reset cannot be stored.
pub async fn reset_ceiling_count(db: &Database, by: Option<Uuid>) -> AppResult<Timestamp> {
    let now = Timestamp::now();
    db.set_system_setting(SETTING_SIGNUP_DAILY_LIMIT_RESET_AT, &now.to_rfc3339())
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to store the sign-up reset time");
            AppError::internal(format!("Failed to reset the sign-up count: {e}"))
        })?;
    info!(reset_by = ?by, "Sign-up ceiling counts reset");
    Ok(now)
}

/// Whether a ceiling of `limit` leaves room for one more account, with
/// `counted` in its window.
const fn has_room(limit: i64, counted: i64) -> bool {
    limit == 0 || counted < limit
}

/// Why the admin's bounds refuse a self-serve sign-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignupRefusal {
    /// The kill switch is closed
    Closed,
    /// `recent` accounts were created in the last 24 hours, `daily_limit` or more
    CeilingReached {
        /// Accounts created in the last 24 hours
        recent: i64,
        /// The ceiling in force
        daily_limit: i64,
    },
    /// Strangers opened `recent` accounts in the last hour, `hourly_limit` or more
    BurstReached {
        /// Accounts strangers opened in the last hour
        recent: i64,
        /// The ceiling in force
        hourly_limit: i64,
    },
}

impl SignupRefusal {
    /// Log the refusal and return what the person reads. A reached hourly
    /// ceiling carries the `abuse_signal` field the alert on it counts.
    fn refuse(self) -> AppError {
        let (reason, recent, limit) = match self {
            Self::Closed => ("closed by an admin", None, None),
            Self::CeilingReached {
                recent,
                daily_limit,
            } => ("24-hour ceiling reached", Some(recent), Some(daily_limit)),
            Self::BurstReached {
                recent,
                hourly_limit,
            } => {
                warn!(
                    abuse_signal = "sign_up_burst",
                    recent,
                    hourly_limit,
                    "Self-serve sign-up refused: the hourly ceiling is reached"
                );
                return paused();
            }
        };
        warn!(reason, recent, limit, "Self-serve sign-up refused");
        paused()
    }
}

/// A ceiling's count, `None` when it cannot be read.
///
/// A count that fails admits the sign-up: the account write that follows
/// fails on the same database anyway, and a refusal would misreport an outage
/// as an admin's pause.
fn counted(count: AppResult<CeilingCount>) -> Option<i64> {
    match count {
        Ok(count) => Some(count.counted),
        Err(e) => {
            error!(error = %e, "Could not count recent accounts; admitting the sign-up");
            None
        }
    }
}

/// What the admin's bounds say to one more self-serve sign-up right now:
/// `None` admits it. Takes nothing and logs no refusal, so a form can ask
/// before it is shown.
pub async fn signup_refusal(db: &Database, repos: &RepositoryRegistry) -> Option<SignupRefusal> {
    if !resolve_open(db).await {
        return Some(SignupRefusal::Closed);
    }
    let daily_limit = resolve_daily_limit(db).await;
    if daily_limit != 0 {
        if let Some(recent) = counted(ceiling_count(db, repos).await) {
            if !has_room(daily_limit, recent) {
                return Some(SignupRefusal::CeilingReached {
                    recent,
                    daily_limit,
                });
            }
        }
    }
    let hourly_limit = resolve_hourly_limit(db).await;
    if hourly_limit != 0 {
        if let Some(recent) = counted(hourly_count(db, repos).await) {
            if !has_room(hourly_limit, recent) {
                return Some(SignupRefusal::BurstReached {
                    recent,
                    hourly_limit,
                });
            }
        }
    }
    None
}

/// The place an admitted sign-up holds in the hourly ceiling.
///
/// Kept by the account it opened. A sign-up that opened none gives it back
/// ([`Self::give_back`]), so a refused password or an address already taken
/// uses up nobody's place.
#[derive(Debug)]
#[must_use = "a sign-up that opens no account gives its place back"]
pub struct SignupPlace(Option<Uuid>);

impl SignupPlace {
    /// An admission that holds no place in the hourly ceiling.
    pub(crate) const fn none() -> Self {
        Self(None)
    }

    /// Return the place. Best-effort: one that cannot be returned stays
    /// counted until its hour is over.
    pub async fn give_back(self, repos: &RepositoryRegistry) {
        let Some(place) = self.0 else { return };
        if let Err(e) = repos.self_serve_signups.give_back_place(place).await {
            warn!(error = %e, "A sign-up place could not be given back; it counts for an hour");
        }
    }
}

/// Refuse a self-serve sign-up the admin's bounds do not admit right now,
/// taking no place ([`signup_refusal`]).
///
/// # Errors
///
/// Returns a quota-exceeded error (429) reading [`SIGNUP_PAUSED`] when the
/// switch is closed or a ceiling is reached: a refusal the client is told
/// about in words, and no server fault.
pub async fn refuse_if_paused(db: &Database, repos: &RepositoryRegistry) -> AppResult<()> {
    signup_refusal(db, repos)
        .await
        .map_or_else(|| Ok(()), |refusal| Err(refusal.refuse()))
}

/// Admit one self-serve sign-up and take its place in the hourly ceiling, or
/// refuse it ([`refuse_if_paused`]).
///
/// The place is taken first and counted after, so of sign-ups arriving
/// together no more than the ceiling keep one.
///
/// # Errors
///
/// Returns the error of [`refuse_if_paused`].
pub async fn admit_self_signup(
    db: &Database,
    repos: &RepositoryRegistry,
) -> AppResult<SignupPlace> {
    refuse_if_paused(db, repos).await?;
    let now = Timestamp::now();
    let place = match repos.self_serve_signups.take_place(now, now - DAY).await {
        Ok(place) => SignupPlace(Some(place)),
        Err(e) => {
            error!(error = %e, "Could not take a sign-up place; admitting the sign-up");
            return Ok(SignupPlace::none());
        }
    };
    let hourly_limit = resolve_hourly_limit(db).await;
    match counted(hourly_count(db, repos).await) {
        Some(taken) if hourly_limit != 0 && taken > hourly_limit => {
            place.give_back(repos).await;
            Err(SignupRefusal::BurstReached {
                recent: taken - 1,
                hourly_limit,
            }
            .refuse())
        }
        _ => Ok(place),
    }
}

/// Whether the kill switch lets a waiting self-serve account activate: open,
/// a proven address, a domain rule or a signup code may; closed, only an
/// admin does.
///
/// A switch that is stored and cannot be read holds the account, as an
/// unread verification state does: the account activates at a later sign-in.
/// A switch nobody ever set is open.
pub async fn admits_waiting_accounts(db: &Database) -> bool {
    match db.get_system_setting(SETTING_SIGNUP_OPEN).await {
        Ok(None) => SignupPolicy::default().open,
        Ok(Some(setting)) => setting.value.trim().eq_ignore_ascii_case("true"),
        Err(e) => {
            warn!(error = %e, "Could not read the sign-up switch; waiting accounts stay pending");
            false
        }
    }
}

/// Whether a sign-up carrying a signup code is admitted right now: the switch
/// alone decides, so a code still works while a ceiling is reached.
pub async fn admits_signup_codes(db: &Database) -> bool {
    resolve_open(db).await
}

/// Admit one sign-up that carries a valid signup code (carnet#1128).
///
/// The kill switch still refuses it. The ceilings do not, since the code's own
/// use limit sized the cohort, and it takes no place in the hourly one.
///
/// # Errors
///
/// Returns a quota-exceeded error (429) reading [`SIGNUP_PAUSED`] when the
/// switch is closed.
pub async fn admit_signup_code(db: &Database) -> AppResult<()> {
    if admits_signup_codes(db).await {
        return Ok(());
    }
    warn!("Signup code refused: sign-up is closed by an admin");
    Err(paused())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ceiling_admits_up_to_its_limit_and_no_further() {
        assert!(has_room(3, 2), "the third of three is admitted");
        assert!(!has_room(3, 3), "the fourth of three is refused");
        assert!(!has_room(3, 4), "past the ceiling stays refused");
    }

    #[test]
    fn a_zero_ceiling_sets_none() {
        assert!(has_room(0, i64::MAX), "zero is no ceiling at all");
    }

    #[test]
    fn only_the_bounds_refusal_reads_as_a_paused_sign_up() {
        assert!(
            is_signup_paused(&paused()),
            "bug: the bounds' own refusal must read as a paused sign-up"
        );
        assert!(
            !is_signup_paused(&AppError::new(
                ErrorCode::QuotaExceeded,
                "Usage quota exceeded for your current plan"
            )),
            "bug: a plan quota is not the sign-up bounds"
        );
        assert!(
            !is_signup_paused(&AppError::invalid_input(SIGNUP_PAUSED)),
            "bug: only a quota refusal carrying the sentence is the bounds'"
        );
    }

    #[test]
    fn the_default_is_open_bounded_and_not_self_activating() {
        let default = SignupPolicy::default();
        assert!(default.open, "sign-up opens with no row stored");
        assert_eq!(default.daily_limit, 25, "25 accounts a day by default");
        assert_eq!(default.hourly_limit, 5, "5 accounts an hour by default");
        assert!(
            !default.activate_on_verified_email,
            "activation waits for an admin to turn it on"
        );
    }
}

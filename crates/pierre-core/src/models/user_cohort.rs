// ABOUTME: User cohorts — a named group an admin puts an account in, with an optional end date (carnet#2026)
// ABOUTME: An end date D means active through the end of D in Montreal: stored as the start of D+1 there

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::{AppError, AppResult};

/// The zone a cohort's end date is read in: the company's own clock, so one
/// date means one instant for every member wherever they live.
pub const COHORT_END_ZONE: &str = "America/Montreal";

/// A named group of accounts an admin designates.
///
/// Stored in `user_cohorts.cohort` as [`Self::stored`]. The column is free
/// text checked here rather than by a database constraint, so a value no
/// variant stores is refused when it is read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserCohort {
    /// The alpha testers: replies uncapped under the fair-use ceiling until
    /// their end date, then the founding offer at checkout.
    Alpha,
    /// The team's own accounts: every quota cap lifted, with no fair-use
    /// ceiling and, by default, no end date. An admin grants it per account;
    /// it is never granted at sign-up or by a backfill (see
    /// [`UserCohort::granted_without_naming_account`]).
    Staff,
    /// The first coaches: the founding price of the coach's plan and a trial
    /// of it that asks for no card. It lifts no quota. An admin grants it per
    /// account, like staff: the offer is for coaches the team knows.
    FoundingCoach,
}

impl UserCohort {
    /// Every cohort, in the order an admin listing shows them.
    pub const ALL: [Self; 3] = [Self::Alpha, Self::Staff, Self::FoundingCoach];

    /// The `cohort` column's value.
    #[must_use]
    pub const fn stored(self) -> &'static str {
        match self {
            Self::Alpha => "alpha",
            Self::Staff => "staff",
            Self::FoundingCoach => "founding_coach",
        }
    }

    /// Whether an active grant of this cohort bars extra replies.
    ///
    /// Alpha and staff accounts are never sold any, even once the fair-use
    /// ceiling puts the tier's caps back on an alpha account.
    #[must_use]
    pub const fn bars_extras(self) -> bool {
        matches!(self, Self::Alpha | Self::Staff)
    }

    /// The cohort a stored `cohort` value names.
    ///
    /// # Errors
    ///
    /// Returns a database error for a value no cohort stores.
    pub fn from_stored(raw: &str) -> AppResult<Self> {
        match raw {
            "alpha" => Ok(Self::Alpha),
            "staff" => Ok(Self::Staff),
            "founding_coach" => Ok(Self::FoundingCoach),
            other => Err(AppError::database(format!(
                "user_cohorts cohort holds an unknown value: {other}"
            ))),
        }
    }

    /// The cohort an admin typed, such as `alpha` on the command line.
    ///
    /// # Errors
    ///
    /// Returns an invalid-input error naming the known cohorts when the text
    /// names none of them.
    pub fn parse_label(raw: &str) -> AppResult<Self> {
        Self::ALL
            .into_iter()
            .find(|cohort| cohort.label() == raw)
            .ok_or_else(|| {
                let known: Vec<&str> = Self::ALL.into_iter().map(Self::label).collect();
                AppError::invalid_input(format!(
                    "unknown cohort '{raw}'; known cohorts: {}",
                    known.join(", ")
                ))
            })
    }

    /// The name admins, the command line and the routes use for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Alpha => "alpha",
            Self::Staff => "staff",
            Self::FoundingCoach => "founding_coach",
        }
    }

    /// Whether a path that does not name the account may grant the cohort:
    /// an invitation, a signup code, or a backfill by activity segment.
    ///
    /// Staff is granted only by an admin naming the account: a code anyone
    /// holding it can redeem, or a segment of every recently active account,
    /// would hand out uncapped use with no ceiling. Founding coaches are
    /// named the same way: their trial and price are for coaches the team
    /// chose.
    #[must_use]
    pub const fn granted_without_naming_account(self) -> bool {
        match self {
            Self::Alpha => true,
            Self::Staff | Self::FoundingCoach => false,
        }
    }
}

/// One account's membership of one cohort.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserCohortGrant {
    /// The member.
    pub user_id: Uuid,
    /// The cohort.
    pub cohort: UserCohort,
    /// When the account first joined the cohort; a later grant keeps it.
    pub granted_at: Timestamp,
    /// The first instant the membership no longer holds, `None` for no end.
    /// Built from an admin's date by [`until_from_date`].
    pub until_at: Option<Timestamp>,
    /// The admin who granted it, when attributable (`None` for a service
    /// token, a sign-up path, or an admin account since deleted).
    pub granted_by: Option<Uuid>,
    /// Admin-facing note: why, or which list the account came from.
    pub note: Option<String>,
}

impl UserCohortGrant {
    /// Whether the membership holds at `now`: no end date, or `now` before it.
    #[must_use]
    pub fn is_active_at(&self, now: Timestamp) -> bool {
        self.until_at.is_none_or(|until| now < until)
    }
}

/// The membership an account is known by: the first of `memberships` in
/// [`UserCohort::ALL`] order.
///
/// Ended memberships count, and an alpha tester who is also staff reads as
/// alpha. `None` for an account in no cohort.
///
/// One rule for every reader that shows a single cohort: the analytics
/// person and the athlete's own `GET /api/me/cohort`.
#[must_use]
pub fn carried_cohort(memberships: &[UserCohortGrant]) -> Option<&UserCohortGrant> {
    UserCohort::ALL
        .into_iter()
        .find_map(|cohort| memberships.iter().find(|grant| grant.cohort == cohort))
}

/// The instant a membership ending on `date` stops holding.
///
/// `date` is the last day the member is in the cohort, read in
/// [`COHORT_END_ZONE`]: the membership holds through the whole of that day
/// there, so the stored instant is the start of the next day in that zone,
/// and a member is active while `now` is before it.
///
/// # Errors
///
/// Returns an internal error when the zone is missing from the compiled-in
/// database, and an invalid-input error for a date at the end of the
/// calendar's range.
pub fn until_from_date(date: CivilDate) -> AppResult<Timestamp> {
    let zone = cohort_end_zone()?;
    let next = date.succ().ok_or_else(|| {
        AppError::invalid_input(format!("cohort end date {date} is out of range"))
    })?;
    zone.start_of_day(next).map_err(|e| {
        AppError::invalid_input(format!("cohort end date {date} is out of range: {e}"))
    })
}

/// The first instant of `date` in [`COHORT_END_ZONE`]: where a day an admin
/// names for a cohort rule other than an end begins, such as the "active
/// since" day of a backfill.
///
/// # Errors
///
/// Returns an internal error when the zone is missing from the compiled-in
/// database, and an invalid-input error for a date the zone cannot place.
pub fn start_of_cohort_day(date: CivilDate) -> AppResult<Timestamp> {
    cohort_end_zone()?
        .start_of_day(date)
        .map_err(|e| AppError::invalid_input(format!("cohort day {date} is out of range: {e}")))
}

/// The last day a membership ending at `until` holds, read in
/// [`COHORT_END_ZONE`]: the date an admin typed for it, the inverse of
/// [`until_from_date`].
///
/// # Errors
///
/// Returns an internal error when the zone is missing from the compiled-in
/// database, and an invalid-input error for an instant on the first day of
/// the calendar's range.
pub fn last_day_of(until: Timestamp) -> AppResult<CivilDate> {
    let zone = cohort_end_zone()?;
    let ends_on = zone.date_at(until);
    ends_on
        .pred()
        .ok_or_else(|| AppError::invalid_input(format!("cohort end {until} has no day before it")))
}

/// The zone a cohort's end date is read in, from the compiled-in database.
fn cohort_end_zone() -> AppResult<Zone> {
    Zone::from_name(COHORT_END_ZONE)
        .map_err(|e| AppError::internal(format!("cohort end zone unavailable: {e}")))
}

/// A whole percentage off a plan's first invoices: what the founding offer
/// gives an alpha tester who buys one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PercentDiscount {
    /// Percentage off, 1 to 100.
    pub percent_off: u8,
    /// How many months of invoices it discounts.
    pub months: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> CivilDate {
        CivilDate::from_ymd(year, month, day).unwrap()
    }

    fn utc(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn stored_and_label_round_trip_for_every_cohort() {
        for cohort in UserCohort::ALL {
            assert_eq!(UserCohort::from_stored(cohort.stored()).unwrap(), cohort);
            assert_eq!(UserCohort::parse_label(cohort.label()).unwrap(), cohort);
        }
    }

    #[test]
    fn an_unknown_stored_value_is_refused_not_defaulted() {
        assert!(UserCohort::from_stored("beta").is_err());
        assert!(UserCohort::from_stored("").is_err());
        assert!(UserCohort::from_stored("Alpha").is_err());
    }

    #[test]
    fn an_unknown_label_names_the_known_cohorts() {
        let err = UserCohort::parse_label("gamma").unwrap_err();
        assert!(err.to_string().contains("alpha"), "{err}");
    }

    // Pinned on purpose: a persisted value (user_cohorts.cohort,
    // signup_codes.cohort) and a wire value the web client parses.
    #[test]
    fn the_wire_form_is_the_stored_form() {
        assert_eq!(
            serde_json::to_string(&UserCohort::Alpha).unwrap(),
            "\"alpha\""
        );
        assert_eq!(
            serde_json::to_string(&UserCohort::Staff).unwrap(),
            "\"staff\""
        );
        assert_eq!(
            serde_json::to_string(&UserCohort::FoundingCoach).unwrap(),
            "\"founding_coach\""
        );
    }

    #[test]
    fn an_account_is_known_by_its_first_cohort_in_listing_order() {
        let grant = |cohort| UserCohortGrant {
            user_id: Uuid::nil(),
            cohort,
            granted_at: utc("2026-12-01T00:00:00Z"),
            until_at: None,
            granted_by: None,
            note: None,
        };
        let both = [grant(UserCohort::Staff), grant(UserCohort::Alpha)];
        assert_eq!(
            carried_cohort(&both).map(|grant| grant.cohort),
            Some(UserCohort::Alpha),
            "bug: an alpha tester who is also staff is not known as alpha"
        );
        assert_eq!(
            carried_cohort(&both[..1]).map(|grant| grant.cohort),
            Some(UserCohort::Staff)
        );
        assert_eq!(carried_cohort(&[]), None);
    }

    #[test]
    fn only_alpha_is_granted_without_naming_the_account() {
        assert!(
            UserCohort::Alpha.granted_without_naming_account(),
            "bug: an alpha code, invitation or backfill would be refused"
        );
        assert!(
            !UserCohort::Staff.granted_without_naming_account(),
            "bug: staff, uncapped with no ceiling, could go to accounts no admin named"
        );
        assert!(
            !UserCohort::FoundingCoach.granted_without_naming_account(),
            "bug: the founding coach offer could go to accounts no admin named"
        );
    }

    #[test]
    fn a_winter_end_date_holds_through_midnight_eastern_standard_time() {
        // 2027-01-31 ends at 2027-02-01 00:00 EST, five hours behind UTC.
        assert_eq!(
            until_from_date(date(2027, 1, 31)).unwrap(),
            utc("2027-02-01T05:00:00Z")
        );
    }

    #[test]
    fn a_summer_end_date_holds_through_midnight_eastern_daylight_time() {
        // 2027-07-15 ends at 2027-07-16 00:00 EDT, four hours behind UTC.
        assert_eq!(
            until_from_date(date(2027, 7, 15)).unwrap(),
            utc("2027-07-16T04:00:00Z")
        );
    }

    #[test]
    fn a_month_end_rolls_into_the_next_month() {
        assert_eq!(
            until_from_date(date(2027, 3, 31)).unwrap(),
            utc("2027-04-01T04:00:00Z")
        );
    }

    #[test]
    fn the_last_day_reads_back_the_date_the_end_was_built_from() {
        for (year, month, day) in [(2027, 1, 31), (2027, 3, 14), (2027, 7, 15), (2027, 11, 7)] {
            let typed = date(year, month, day);
            assert_eq!(
                last_day_of(until_from_date(typed).unwrap()).unwrap(),
                typed,
                "bug: {typed} does not read back from its stored end"
            );
        }
    }

    #[test]
    fn a_cohort_day_starts_at_midnight_in_montreal_and_the_day_before_ends_there() {
        // 2026-09-01 starts at 00:00 EDT, four hours behind UTC.
        assert_eq!(
            start_of_cohort_day(date(2026, 9, 1)).unwrap(),
            utc("2026-09-01T04:00:00Z")
        );
        assert_eq!(
            start_of_cohort_day(date(2026, 9, 1)).unwrap(),
            until_from_date(date(2026, 8, 31)).unwrap(),
            "bug: a day must start where the day before it ends"
        );
    }

    #[test]
    fn the_membership_holds_until_the_stored_instant_and_not_at_it() {
        let until = until_from_date(date(2027, 1, 31)).unwrap();
        let grant = UserCohortGrant {
            user_id: Uuid::new_v4(),
            cohort: UserCohort::Alpha,
            granted_at: utc("2026-12-12T15:00:00Z"),
            until_at: Some(until),
            granted_by: None,
            note: None,
        };
        assert!(grant.is_active_at(utc("2027-02-01T04:59:59Z")));
        assert!(!grant.is_active_at(until));
        assert!(!grant.is_active_at(utc("2027-02-02T00:00:00Z")));
    }

    #[test]
    fn a_membership_without_an_end_date_always_holds() {
        let grant = UserCohortGrant {
            user_id: Uuid::new_v4(),
            cohort: UserCohort::Alpha,
            granted_at: utc("2026-12-12T15:00:00Z"),
            until_at: None,
            granted_by: None,
            note: None,
        };
        assert!(grant.is_active_at(utc("2099-01-01T00:00:00Z")));
    }
}

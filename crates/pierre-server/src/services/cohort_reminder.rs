// ABOUTME: The daily reminders to alpha testers: their alpha access ends in 14 days, the founding offer ends in 14 days
// ABOUTME: Worded by the platform, no model turn, each claimed once per end date in platform_post_claims (carnet#2026)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The alpha cohort's reminders (carnet#2026).
//!
//! Two messages, each said in the member's agent thread (or the DM they last
//! wrote from) with words the platform writes itself:
//!
//! - **Access ending** ([`KEY_PLATFORM_POST_COHORT_ENDING`]): to each alpha
//!   member whose membership ends within [`REMINDER_LEAD`], naming the last
//!   day it holds. It promises the founding offer only to a member who still
//!   gets it once their access has ended
//!   ([`KEY_PLATFORM_POST_COHORT_ENDING_WITHOUT_OFFER`] otherwise).
//! - **Founding offer ending** ([`KEY_PLATFORM_POST_COHORT_WINDOW_ENDING`]):
//!   to every alpha member, ended memberships included, once the billing
//!   launch window (`billing_launch.window_end` in admin configuration) ends
//!   within [`REMINDER_LEAD`]. Any account with an alpha row gets the founding
//!   offer at checkout, so a membership that ended in January still owes it.
//!   A member for whom an admin set the offer to 0% is told nothing.
//!
//! A member who already holds an entitled subscription (active or trialing)
//! is told neither: their access does not end, and the founding offer is
//! one they have already taken or passed on (carnet#2026).
//!
//! [`SystemJob::CohortReminder`](crate::services::routine_waker::SystemJob)
//! runs it once a day. Every run reads the whole lead window, so a missed day
//! still sends.
//!
//! ## Once per end date
//!
//! Each message is claimed in `platform_post_claims` under
//! [`PostPurpose::Announcement`] and a subject naming its date
//! (`cohort_end:alpha:<last day>`, `launch_window_end:<last day>`), in the
//! member's home tenant. A message that landed keeps its claim, so the next
//! run says nothing; an admin who moves the date owes the member a new one,
//! under the new subject. A message that could be said nowhere (no words in
//! the catalogue yet, no thread) gives its claim back, so the next run tries
//! again.
//!
//! ## Bounded
//!
//! The run happens inside the wake's request, one member after another, and
//! stops starting new members once [`RUN_BUDGET`] has passed: the claims make
//! the next day's run pick up the rest.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    format_template, MessagingStringsRegistry, KEY_PLATFORM_POST_COHORT_ENDING,
    KEY_PLATFORM_POST_COHORT_ENDING_WITHOUT_OFFER, KEY_PLATFORM_POST_COHORT_WINDOW_ENDING,
};
use pierre_core::errors::AppResult;
use pierre_core::models::{
    last_day_of, PostPurpose, User, UserCohort, UserCohortGrant, UserStatus,
};
use pierre_providers::ai_scope::Provenance;
use pierre_runtime_context::AdminConfigLookup;
use pierre_services::admin_ops::{founding_discount, open_launch_window};
use pierre_services::data_access_requests::written_date;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::post_delivery::{
    say_to_one, Destination, PostAthlete, Said, POST_CLAIM_LEASE,
};

/// How long before an end its reminder is owed.
pub(crate) const REMINDER_LEAD: Elapsed = Elapsed::days(14);

/// Longest one run walks before it stops starting new members, the bound the
/// workout credit sweep keeps: the alpha cohort is tens of accounts, and the
/// claims make the next day's run pick up any it did not reach.
const RUN_BUDGET: Duration = Duration::from_secs(240);

/// One reminder: which words, about which last day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reminder {
    /// The member's alpha access ends on `day`.
    AccessEnding {
        /// The last day it holds.
        day: CivilDate,
        /// Whether the founding offer is still theirs once it has ended.
        offer: bool,
    },
    /// The billing launch window, and the founding offer with it, ends on
    /// this day.
    WindowEnding(CivilDate),
}

impl Reminder {
    /// The claim subject this reminder is said once under.
    fn subject(self) -> String {
        match self {
            Self::AccessEnding { day, .. } => format!("cohort_end:alpha:{day}"),
            Self::WindowEnding(day) => format!("launch_window_end:{day}"),
        }
    }

    /// The catalogue key of its words.
    const fn key(self) -> &'static str {
        match self {
            Self::AccessEnding { offer: true, .. } => KEY_PLATFORM_POST_COHORT_ENDING,
            Self::AccessEnding { offer: false, .. } => {
                KEY_PLATFORM_POST_COHORT_ENDING_WITHOUT_OFFER
            }
            Self::WindowEnding(_) => KEY_PLATFORM_POST_COHORT_WINDOW_ENDING,
        }
    }

    /// The day its words name.
    const fn day(self) -> CivilDate {
        match self {
            Self::AccessEnding { day, .. } | Self::WindowEnding(day) => day,
        }
    }

    /// The reminder as the log line names it.
    const fn label(self) -> &'static str {
        match self {
            Self::AccessEnding { .. } => "access_ending",
            Self::WindowEnding(_) => "window_ending",
        }
    }
}

/// What one run did, as its log line reports it: counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RunReport {
    /// Reminders stored by this run.
    sent: u32,
    /// Reminders an earlier run already said, or one running now holds.
    already_sent: u32,
    /// Members passed over: an account deactivated, gone, with no tenant, or
    /// already subscribed.
    skipped: u32,
    /// Reminders that could not be said or claimed (logged); any claim taken
    /// was given back, so the next run tries again.
    failed: u32,
    /// Whether the run's budget ran out before every member was reached.
    cut_short: bool,
}

/// What telling one reminder came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    /// Stored, and its claim kept.
    Sent,
    /// An earlier run told it, or one running now holds its claim.
    AlreadySent,
    /// Nothing could be said, or the claim could not be taken (logged).
    Failed,
}

impl RunReport {
    /// Count one reminder that came to `told`.
    fn count(&mut self, told: Told) {
        let tally = match told {
            Told::Sent => &mut self.sent,
            Told::AlreadySent => &mut self.already_sent,
            Told::Failed => &mut self.failed,
        };
        *tally = tally.saturating_add(1);
    }

    /// Count `members` reminders that could not be told at all.
    fn count_failed(&mut self, members: usize) {
        self.failed = self
            .failed
            .saturating_add(u32::try_from(members).unwrap_or(u32::MAX));
    }

    /// Count one member passed over.
    fn skip(&mut self) {
        self.skipped = self.skipped.saturating_add(1);
    }
}

/// Run the day's alpha reminders at `now`, delivering DM messages through
/// the adapters `resolver` builds.
///
/// Best-effort: a list that cannot be read is logged and the other list
/// still runs; one member's failure is counted, never raised.
pub(crate) async fn remind_alpha_cohort(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    now: Timestamp,
) {
    let deadline = Instant::now() + RUN_BUDGET;
    let mut report = RunReport::default();
    let lists = [
        ("ending_memberships", access_ending(resources, now).await),
        ("launch_window_members", window_ending(resources, now).await),
    ];
    for (list, due) in lists {
        match due {
            Ok(due) => tell_all(resources, resolver, &due, now, deadline, &mut report).await,
            Err(e) => warn!(error = %e, list, "Cohort reminder: a list of members is unreadable"),
        }
    }
    log_run(&report);
}

/// Log what a run did, when it did anything.
fn log_run(report: &RunReport) {
    if *report != RunReport::default() {
        info!(?report, "Cohort reminder: the day's run finished");
    }
}

/// Each alpha member whose membership ends within [`REMINDER_LEAD`] of
/// `now`, with the reminder naming their last day.
async fn access_ending(
    resources: &ServerContext,
    now: Timestamp,
) -> AppResult<Vec<(Uuid, Reminder)>> {
    let grants = resources
        .common
        .repos
        .user_cohorts
        .list_ending_between(UserCohort::Alpha, now, now + REMINDER_LEAD)
        .await?;
    let mut due = Vec::with_capacity(grants.len());
    for grant in grants {
        let Some(until) = grant.until_at else {
            continue;
        };
        let Some(offer) = offered(resources, grant.user_id, until).await else {
            continue;
        };
        let day = last_day_of(until)?;
        due.push((grant.user_id, Reminder::AccessEnding { day, offer }));
    }
    Ok(due)
}

/// Whether the founding offer is `user_id`'s at `at`; `None` when it cannot be
/// read (logged), so the member is told on a later run rather than told wrong.
async fn offered(resources: &ServerContext, user_id: Uuid, at: Timestamp) -> Option<bool> {
    match founding_discount(admin_config(resources), user_id, at).await {
        Ok(discount) => Some(discount.is_some()),
        Err(e) => {
            warn!(error = %e, user_id = %user_id, "Cohort reminder: the member's founding offer is unreadable");
            None
        }
    }
}

/// The admin configuration, when one is wired.
fn admin_config(resources: &ServerContext) -> Option<&dyn AdminConfigLookup> {
    resources
        .agent
        .admin_config
        .as_deref()
        .map(|config| -> &dyn AdminConfigLookup { config })
}

/// Every alpha member the founding offer is owed to, ended memberships
/// included, once the billing launch window ends within [`REMINDER_LEAD`] of
/// `now`; nobody before that, or once the window has ended.
async fn window_ending(
    resources: &ServerContext,
    now: Timestamp,
) -> AppResult<Vec<(Uuid, Reminder)>> {
    let config = admin_config(resources);
    let Some(last_day) = open_launch_window(config, now).await? else {
        return Ok(Vec::new());
    };
    if open_launch_window(config, now + REMINDER_LEAD)
        .await?
        .is_some()
    {
        return Ok(Vec::new());
    }
    let members: Vec<UserCohortGrant> = resources
        .common
        .repos
        .user_cohorts
        .list_by_cohort(UserCohort::Alpha)
        .await?;
    let mut due = Vec::with_capacity(members.len());
    for grant in members {
        if offered(resources, grant.user_id, now).await == Some(true) {
            due.push((grant.user_id, Reminder::WindowEnding(last_day)));
        }
    }
    Ok(due)
}

/// Tell each member of `due` their reminder, counting into `report`, until
/// `deadline`.
async fn tell_all(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    due: &[(Uuid, Reminder)],
    now: Timestamp,
    deadline: Instant,
    report: &mut RunReport,
) {
    if due.is_empty() {
        return;
    }
    let ids: Vec<Uuid> = due.iter().map(|(user_id, _)| *user_id).collect();
    let accounts: HashMap<Uuid, User> =
        match resources.common.repos.users.get_global_many(&ids).await {
            Ok(accounts) => accounts,
            Err(e) => {
                warn!(error = %e, "Cohort reminder: the members' accounts are unreadable");
                report.count_failed(due.len());
                return;
            }
        };
    for &(user_id, reminder) in due {
        if Instant::now() >= deadline {
            stop_for_budget(report);
            return;
        }
        let account = accounts.get(&user_id).filter(|user| in_good_standing(user));
        match reach(resources, account).await {
            Reach::Person(person) => {
                report.count(tell(resources, resolver, person, reminder, now).await);
            }
            Reach::PassedOver => report.skip(),
            Reach::Unreadable => report.count(Told::Failed),
        }
    }
}

/// Mark `report` cut short by the run's budget, and say so.
fn stop_for_budget(report: &mut RunReport) {
    warn!(
        ?report,
        "Cohort reminder: the run's budget ran out; the next run tells the rest"
    );
    report.cut_short = true;
}

/// Whether, and where, a member can be told.
enum Reach {
    /// The member, in their home tenant.
    Person(PostAthlete),
    /// Passed over: no account in good standing, no tenant, or already
    /// subscribed.
    PassedOver,
    /// Something needed to decide could not be read (logged).
    Unreadable,
}

/// Where `account` is told, if it is told at all.
async fn reach(resources: &ServerContext, account: Option<&User>) -> Reach {
    let Some(user) = account else {
        return Reach::PassedOver;
    };
    match already_subscribed(resources, user.id).await {
        Ok(false) => {}
        Ok(true) => return Reach::PassedOver,
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "Cohort reminder: the member's subscription is unreadable");
            return Reach::Unreadable;
        }
    }
    match resources.common.repos.tenants.first_for_user(user.id).await {
        Ok(Some(tenant_id)) => Reach::Person(PostAthlete {
            user_id: user.id,
            tenant_id,
        }),
        Ok(None) => Reach::PassedOver,
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "Cohort reminder: the member's tenant is unreadable");
            Reach::Unreadable
        }
    }
}

/// Whether `user_id` already holds an entitled subscription (active or
/// trialing): their access does not end, and the founding offer is moot.
async fn already_subscribed(resources: &ServerContext, user_id: Uuid) -> AppResult<bool> {
    Ok(resources
        .common
        .repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await?
        .is_some_and(|subscription| subscription.is_entitled()))
}

/// Whether the account is one the platform still speaks to.
fn in_good_standing(user: &User) -> bool {
    user.is_active && user.user_status == UserStatus::Active
}

/// What trying to claim one reminder came to.
enum Claim {
    /// Taken, under this token.
    Taken(String),
    /// An earlier run told it, or one running now holds it.
    Held,
    /// The claim could not be taken (logged).
    Failed,
}

/// Tell `person` `reminder` once: claim it, say it, then keep the claim when
/// it landed or give it back when it did not.
async fn tell(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    person: PostAthlete,
    reminder: Reminder,
    now: Timestamp,
) -> Told {
    let subject = reminder.subject();
    let token = match take_claim(resources, person, reminder, &subject, now).await {
        Claim::Taken(token) => token,
        Claim::Held => return Told::AlreadySent,
        Claim::Failed => return Told::Failed,
    };
    if say(resources, resolver, person, reminder, now).await {
        keep_claim(resources, person, &subject, &token, now).await;
        info!(reminder = reminder.label(), user_id = %person.user_id, "Cohort reminder: said");
        Told::Sent
    } else {
        give_claim_back(resources, person, reminder, &subject, &token).await;
        Told::Failed
    }
}

/// Claim `reminder` for `person` under `subject`.
async fn take_claim(
    resources: &ServerContext,
    person: PostAthlete,
    reminder: Reminder,
    subject: &str,
    now: Timestamp,
) -> Claim {
    match resources
        .common
        .repos
        .platform_post_claims
        .claim_platform_post_once(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            subject,
            now - POST_CLAIM_LEASE,
            now,
        )
        .await
    {
        Ok(Some(token)) => Claim::Taken(token),
        Ok(None) => Claim::Held,
        Err(e) => {
            warn!(error = %e, reminder = reminder.label(), user_id = %person.user_id, "Cohort reminder: the claim could not be taken");
            Claim::Failed
        }
    }
}

/// Say `reminder` to `person`; whether it landed anywhere.
async fn say(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    person: PostAthlete,
    reminder: Reminder,
    now: Timestamp,
) -> bool {
    let strings = &resources.mcp.messaging_strings_registry;
    let text = |locale: &str| worded(strings, reminder, locale);
    let provenance = Provenance::default();
    let said = Said {
        purpose: PostPurpose::Announcement,
        provenance: &provenance,
    };
    let destination = Destination::resolve(resources, person, now).await;
    say_to_one(resources, resolver, person, destination, &text, said)
        .await
        .is_some()
}

/// Keep the claim of a reminder that landed, so no later run repeats it.
async fn keep_claim(
    resources: &ServerContext,
    person: PostAthlete,
    subject: &str,
    token: &str,
    now: Timestamp,
) {
    match resources
        .common
        .repos
        .platform_post_claims
        .mark_platform_post_posted(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            subject,
            token,
            now,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            warn!(user_id = %person.user_id, "Cohort reminder: the claim no longer held its row");
        }
        Err(e) => {
            warn!(error = %e, user_id = %person.user_id, "Cohort reminder: marking it said failed");
        }
    }
}

/// Give back the claim of a reminder that could be said nowhere, so the next
/// run tries again.
async fn give_claim_back(
    resources: &ServerContext,
    person: PostAthlete,
    reminder: Reminder,
    subject: &str,
    token: &str,
) {
    if let Err(e) = resources
        .common
        .repos
        .platform_post_claims
        .release_platform_post(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            subject,
            token,
        )
        .await
    {
        warn!(error = %e, user_id = %person.user_id, "Cohort reminder: giving the claim back failed");
    }
    warn!(reminder = reminder.label(), user_id = %person.user_id, "Cohort reminder: nothing could be said; the claim was given back");
}

/// The reminder in `locale`, its day written out in that language; `None`
/// when the catalogue has no words for it.
fn worded(strings: &MessagingStringsRegistry, reminder: Reminder, locale: &str) -> Option<String> {
    let template = strings.get(reminder.key(), locale);
    if template.trim().is_empty() {
        return None;
    }
    let day = written_date(reminder.day(), locale);
    Some(format_template(&template, &[day.as_str()]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u32, day: u32) -> CivilDate {
        CivilDate::from_ymd(year, month, day).expect("a valid date")
    }

    fn access_ending_on(day: CivilDate) -> Reminder {
        Reminder::AccessEnding { day, offer: true }
    }

    // The subjects are persisted values: platform_post_claims rows already
    // written under them are what stops a reminder repeating.
    #[test]
    fn each_end_date_is_its_own_claim_subject() {
        let january = access_ending_on(day(2027, 1, 31));
        assert_eq!(january.subject(), "cohort_end:alpha:2027-01-31");
        assert_ne!(
            january.subject(),
            access_ending_on(day(2027, 2, 14)).subject(),
            "bug: a re-dated membership reuses its old subject, so it is never reminded again"
        );
        assert_eq!(
            Reminder::WindowEnding(day(2027, 3, 31)).subject(),
            "launch_window_end:2027-03-31"
        );
        let unoffered = Reminder::AccessEnding {
            day: day(2027, 1, 31),
            offer: false,
        };
        assert_eq!(
            unoffered.subject(),
            january.subject(),
            "bug: turning the offer off tells a member twice about one end date"
        );
    }

    #[test]
    fn the_words_name_the_day_in_the_readers_language() {
        let strings = MessagingStringsRegistry::new();
        let reminder = access_ending_on(day(2027, 1, 31));
        let shipped = worded(&strings, reminder, "en").expect("the catalogue words the reminder");
        assert!(
            shipped.contains("January 31, 2027") && !shipped.contains("{0}"),
            "bug: the shipped words do not name the day: {shipped}"
        );
        strings.update(
            KEY_PLATFORM_POST_COHORT_ENDING,
            "en",
            String::new(),
            String::new(),
        );
        assert_eq!(
            worded(&strings, reminder, "en"),
            None,
            "bug: no words read as words"
        );
        strings.update(
            KEY_PLATFORM_POST_COHORT_ENDING,
            "en",
            "Your alpha access ends on {0}.".to_owned(),
            String::new(),
        );
        strings.update(
            KEY_PLATFORM_POST_COHORT_ENDING,
            "fr",
            "Ton accès alpha se termine le {0}.".to_owned(),
            String::new(),
        );
        assert_eq!(
            worded(&strings, reminder, "en").as_deref(),
            Some("Your alpha access ends on January 31, 2027.")
        );
        assert_eq!(
            worded(&strings, reminder, "fr").as_deref(),
            Some("Ton accès alpha se termine le 31 janvier 2027.")
        );
    }

    #[test]
    fn the_report_counts_each_outcome_under_its_own_tally() {
        let mut report = RunReport::default();
        report.count(Told::Sent);
        report.count(Told::Sent);
        report.count(Told::AlreadySent);
        report.count(Told::Failed);
        report.skip();
        assert_eq!(
            report,
            RunReport {
                sent: 2,
                already_sent: 1,
                skipped: 1,
                failed: 1,
                cut_short: false,
            }
        );
    }
}

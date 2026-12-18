// ABOUTME: Whose monthly replies a turn draws on, the period they are counted in, how many they are, and the refusal past them
// ABOUTME: Read-only: the count itself is written with the reply, by pierre-database's reply ledger (carnet#1062)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The monthly reply allowance.
//!
//! [`admit`] runs before a turn the athlete sent: it finds who pays, reads
//! how many replies that account has had this period, and refuses at the
//! limit with no burst. It writes nothing. The standing it returns travels
//! with the turn, and the reply's own write turns it into one `reply_ledger`
//! row ([`ReplyStanding::count`]), so a reply is counted when it is stored
//! and against the period it was admitted in.
//!
//! **Who pays.** A group turn whose coach is on the coach plan draws on that
//! coach's pool. Every other turn draws on the asker's own allowance, and so
//! does one whose group cannot be read.
//!
//! **The period.** Monthly steps from the start of the payer's subscription
//! period, a yearly one included, for as long as the subscription keeps its
//! tier; the UTC calendar month for an account with none.
//!
//! **The launch numbers.** A period that starts on or before the launch
//! window's last day keeps them to its own end. A subscription starts when it
//! was bought, so its day is read in Montreal, as the window is; a calendar
//! month starts on its first, whatever the clock says elsewhere, so the month
//! after the window never opens inside it.
//!
//! **Who is limited.** Nobody while billing is closed for the payer, and
//! never a staff or alpha account under the cohort rules of
//! [`crate::quota_policy`]: their replies are recorded as lifted. An
//! allowance that cannot be read limits nobody either: a failed read of a
//! limit never refuses a turn.
//!
//! **What is never refused.** A turn already on the ledger: a run that stored
//! its reply and died before sending it has spent that reply, so running the
//! turn again must not be told the month is over. And a message the platform
//! answers itself ([`AskedTurn::platform_answers`]), which takes no reply.
//!
//! **How many.** `reply_allowance.*` in admin configuration
//! ([`pierre_config::reply_allowance`]).

use dravr_tronc::dates::{CivilDate, CivilTime, SecondsFormat, Timestamp, Zone};
use pierre_config::reply_allowance::{
    default_launch_monthly, default_monthly, launch_monthly_key, monthly_key,
    DEFAULT_EXTRA_ATHLETE, EXTRA_ATHLETE_KEY,
};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_MONTHLY_EXTRAS_CAP_REACHED, KEY_MONTHLY_REPLIES_POOL_REACHED,
    KEY_MONTHLY_REPLIES_REACHED,
};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{
    until_from_date, Subscription, TenantId, TenantPlan, UserTier, COHORT_END_ZONE,
};
use pierre_database::repositories::{ExtrasOffer, ReplyCount, ReplyMetering};
use pierre_database::RepositoryRegistry;
use pierre_groups::athlete_billing;
use pierre_runtime_context::AdminConfigLookup;
use serde::Serialize;
use serde_json::{json, Value};
use tracing::warn;
use uuid::Uuid;

use crate::admin_ops;
use crate::billing_switch;
use crate::coach_roster::seat_holder;
use crate::data_access_requests::written_date;
use crate::quota_policy::{self, QuotaPolicyInputs, QuotaSurface};
use crate::reply_overage::{self, ExtrasStanding};
use crate::training_history_read;
use crate::usage_counter::{
    LimitCheckResult, DEFAULT_WARNING_THRESHOLD_PERCENT, WARNING_THRESHOLD_KEY,
};

/// The `limit_type` of the monthly reply limit, in a refusal's details, the
/// `quota.limit_reached` notice and the quota route.
pub const LIMIT_TYPE: &str = "monthly_replies";

/// The refusal detail saying the spent allowance is the coach's pool, which
/// the person refused cannot raise.
const POOL_DETAIL: &str = "coach_pool";

/// The refusal detail saying where the payer's own extra replies stand
/// ([`ExtrasStanding::details`]).
const EXTRAS_DETAIL: &str = "extra_replies";

/// The group a turn runs in.
#[derive(Debug, Clone, Copy)]
pub struct GroupTurn<'a> {
    /// The group.
    pub group_id: &'a str,
    /// The tenant the conversation, and so the group, lives in.
    pub tenant_id: TenantId,
}

/// A turn asking to be admitted.
#[derive(Debug, Clone, Copy)]
pub struct AskedTurn<'a> {
    /// Who asks.
    pub asker: Uuid,
    /// The asker's own tenant, which a refusal's notice names.
    pub tenant_id: TenantId,
    /// The group the turn runs in, if any.
    pub group: Option<GroupTurn<'a>>,
    /// The turn's id, which an earlier run of it may have been counted
    /// under; `None` before it has one.
    pub turn_id: Option<Uuid>,
    /// Whether the platform answers the message itself, in place of a reply.
    pub platform_answers: bool,
}

/// Where a payer stands when a turn is admitted: what the turn's reply is
/// counted against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyStanding {
    /// Whose allowance the reply draws on.
    pub payer: Uuid,
    /// The payer's tier.
    pub tier: UserTier,
    /// The start of the payer's current period.
    pub period_start: Timestamp,
    /// When the period ends and the count starts again.
    pub resets_at: Timestamp,
    /// What limits the payer's replies this period.
    pub metering: ReplyMetering,
    /// The extra replies the payer should be able to buy once the allowance
    /// is spent; `None` when none are sold to them.
    pub extras: Option<ExtrasOffer>,
}

impl ReplyStanding {
    /// What the ledger records for the reply of `turn_id`, asked by `asker`.
    #[must_use]
    pub fn count(&self, turn_id: Uuid, asker: Uuid) -> ReplyCount {
        ReplyCount {
            turn_id,
            asker,
            payer: self.payer,
            tier: self.tier.clone(),
            period_start: self.period_start,
            metering: self.metering,
            extras: self.extras.clone(),
        }
    }

    /// The limit of a pool a coach's athletes share; `None` for an athlete's
    /// own allowance, and for a pool nothing limits.
    const fn pool_limit(&self) -> Option<i64> {
        match (self.tier.tenant_plan(), self.metering) {
            (TenantPlan::Professional | TenantPlan::Enterprise, ReplyMetering::UpTo(limit)) => {
                Some(limit)
            }
            _ => None,
        }
    }
}

/// Admit `turn`, or refuse it because the replies it would draw on are spent.
/// Writes nothing. A refusal at the cap on the payer's extra replies is also
/// announced as `extra_replies.cap_reached`.
///
/// # Errors
///
/// Returns [`AppError::quota_exceeded`] with the limit type [`LIMIT_TYPE`]
/// when the payer has no reply left this period, and the repository error
/// when the count cannot be read.
pub async fn admit(
    inputs: &QuotaPolicyInputs<'_>,
    turn: &AskedTurn<'_>,
    now: Timestamp,
) -> AppResult<ReplyStanding> {
    let payer = payer_of(inputs.repos, turn.asker, turn.group).await;
    let standing = standing_of(inputs, payer, now).await?;
    if turn.platform_answers {
        return Ok(standing);
    }
    let Some(check) = measure(inputs, &standing).await? else {
        return Ok(standing);
    };
    if !check.allowed && already_counted(inputs.repos, turn.turn_id).await? {
        return Ok(standing);
    }
    let extras = if check.allowed {
        None
    } else {
        extras_past(inputs, &standing, now).await?
    };
    if extras.as_ref().is_some_and(ExtrasStanding::sells) {
        return Ok(standing);
    }
    reply_overage::announce_cap_reached(
        inputs.repos.subscriptions.as_ref(),
        payer,
        standing.extras.as_ref(),
        extras.as_ref(),
    )
    .await;
    quota_policy::refuse_spent_allowance(
        inputs.repos,
        turn.tenant_id,
        payer,
        LIMIT_TYPE,
        &check,
        &QuotaSurface::ChatTurn(quota_policy::PreChatScope::default()),
    )
    .await
    .map_err(|refusal| {
        let pooled = payer != turn.asker;
        // A coach's athlete is told only that the pool is the coach's.
        name_the_extras(
            name_the_pool(refusal, pooled),
            extras.as_ref().filter(|_| !pooled),
        )
    })?;
    Ok(standing)
}

/// Where the payer's extra replies stand once `standing`'s allowance is
/// spent; `None` when none are sold to them.
async fn extras_past(
    inputs: &QuotaPolicyInputs<'_>,
    standing: &ReplyStanding,
    now: Timestamp,
) -> AppResult<Option<ExtrasStanding>> {
    let Some(offer) = standing.extras.as_ref() else {
        return Ok(None);
    };
    reply_overage::spent_allowance_extras(inputs.repos, standing.payer, &standing.tier, offer, now)
        .await
        .map(Some)
}

/// Whether an earlier run of `turn_id` already has its reply on the ledger.
async fn already_counted(repos: &RepositoryRegistry, turn_id: Option<Uuid>) -> AppResult<bool> {
    match turn_id {
        Some(turn_id) => repos.reply_ledger.turn_is_counted(turn_id).await,
        None => Ok(false),
    }
}

/// Where an account stands against its own plan's replies.
#[derive(Debug, Clone)]
pub struct OwnAllowance {
    /// The plan's replies this period. Allowed while extra replies sell past
    /// them, so a payer who is buying is not shown a blocked counter.
    pub check: LimitCheckResult,
    /// The extra replies sold in the billing window, while they sell.
    pub extras: Option<ExtrasUse>,
}

/// The extra replies a payer bought in their billing window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ExtrasUse {
    /// Extra replies counted under the cap.
    pub used: i64,
    /// The cap; `None` on a coach seat with none set.
    pub cap: Option<i64>,
}

/// Where `user_id` stands against their own plan's replies this period;
/// `None` while nothing limits them.
///
/// # Errors
///
/// Returns the repository error when the count cannot be read.
pub async fn own_allowance(
    inputs: &QuotaPolicyInputs<'_>,
    user_id: Uuid,
    now: Timestamp,
) -> AppResult<Option<OwnAllowance>> {
    let standing = standing_of(inputs, user_id, now).await?;
    let Some(mut check) = measure(inputs, &standing).await? else {
        return Ok(None);
    };
    let sold = extras_past(inputs, &standing, now).await?;
    if sold.as_ref().is_some_and(ExtrasStanding::sells) {
        check.allowed = true;
    }
    let extras = match sold {
        Some(ExtrasStanding::Live { used, cap, .. }) => Some(ExtrasUse { used, cap }),
        Some(_) | None => None,
    };
    Ok(Some(OwnAllowance { check, extras }))
}

/// The limit of a coach's pool the `used`th reply leaves nearly spent.
///
/// Nearly spent is past the share at which every quota warns
/// (`usage_quotas.warning_threshold_percent`). `None` for an athlete's own
/// allowance and for a pool with room left.
pub async fn nearly_spent_pool(
    config: Option<&dyn AdminConfigLookup>,
    standing: &ReplyStanding,
    used: i64,
) -> Option<i64> {
    let limit = standing.pool_limit()?;
    let percent = warning_percent(config, standing.payer).await;
    is_nearly_spent(used, limit, percent).then_some(limit)
}

/// The replies a month one plan carries, as a plan page shows them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlanAllowance {
    /// Replies a month; for the coach plan, the pool its athletes share.
    /// `None` for a plan with no limit.
    pub monthly: Option<i64>,
    /// The replies a month it carries instead when its first period starts in
    /// the launch window; `None` when it would not, and for a plan the launch
    /// gives nothing more.
    pub launch_monthly: Option<i64>,
    /// What each athlete billed above a coach plan's included ones adds to
    /// its pool. `None` for a plan with no limit.
    pub per_extra_athlete: Option<i64>,
}

/// What a plan of `tier` carries for `reader` if bought at `now`, or, for
/// the free plan, held at `now`: the numbers [`admit`] enforces, read the way
/// it reads them.
///
/// `reader`'s own overrides come first; a visitor (`None`) is shown the
/// system-wide values. The free plan is bought by nobody, so its period is
/// the calendar month holding `now`, and it keeps the launch's number to the
/// end of the month the window ends in.
///
/// # Errors
///
/// Returns the configuration read's own error, and an internal error for a
/// stored value out of range.
pub async fn plan_allowance(
    config: Option<&dyn AdminConfigLookup>,
    reader: Option<Uuid>,
    tier: &UserTier,
    now: Timestamp,
) -> AppResult<PlanAllowance> {
    let Some(monthly) = default_monthly(tier) else {
        return Ok(PlanAllowance::default());
    };
    let monthly = admin_ops::whole_number(config, reader, &monthly_key(tier), monthly).await?;
    let launch_monthly = match default_launch_monthly(tier) {
        Some(launch) => {
            let last_day = admin_ops::launch_window_end(config).await?;
            let calendar = *tier == UserTier::Starter;
            let start = if calendar {
                period_at(None, now)?.start
            } else {
                now
            };
            if launch_holds(start, calendar, last_day)? {
                Some(
                    admin_ops::whole_number(config, reader, &launch_monthly_key(tier), launch)
                        .await?,
                )
            } else {
                None
            }
        }
        None => None,
    };
    let per_extra_athlete =
        admin_ops::whole_number(config, reader, EXTRA_ATHLETE_KEY, DEFAULT_EXTRA_ATHLETE).await?;
    Ok(PlanAllowance {
        monthly: Some(monthly),
        launch_monthly,
        per_extra_athlete: Some(per_extra_athlete),
    })
}

/// The zone a reader's dates are written in: their own, else Montreal, where
/// the launch window is read. A stored name the zone database does not know
/// is logged and Montreal stands in.
pub async fn reader_zone(repos: &RepositoryRegistry, reader: Uuid) -> Zone {
    let own = match training_history_read::user_timezone(repos, reader).await {
        Ok(own) => own,
        Err(error) => {
            warn!(user_id = %reader, error = %error, "the reader's timezone could not be read; Montreal stands in");
            None
        }
    };
    own.and_then(|name| {
        Zone::from_name(&name)
            .inspect_err(|error| warn!(user_id = %reader, zone = %name, error = %error, "the reader's timezone is unknown; Montreal stands in"))
            .ok()
    })
    .or_else(|| Zone::from_name(COHORT_END_ZONE).ok())
    .unwrap_or_else(Zone::utc)
}

/// The athlete's words for a spent monthly allowance on a messaging surface,
/// in `locale`.
///
/// Their own names the limit, the day it starts again and `plans_url`; a
/// coach's pool names the day only, since the athlete has nothing to buy
/// there. The day is the reader's own, in `zone` ([`reader_zone`]): the one
/// on which the replies start again where they are. `None` for any other
/// error, and for a catalogue that does not hold the sentence yet: both keep
/// the generic quota reply.
#[must_use]
pub fn spent_allowance_reply(
    err: &AppError,
    strings: &MessagingStringsRegistry,
    locale: &str,
    zone: &Zone,
    plans_url: &str,
) -> Option<String> {
    if err.code != ErrorCode::QuotaExceeded {
        return None;
    }
    let details = err.details.as_deref()?;
    if details.get("limit_type").and_then(Value::as_str) != Some(LIMIT_TYPE) {
        return None;
    }
    if let Some(reply) = spent_extras_reply(details, strings, locale, zone, plans_url) {
        return Some(reply);
    }
    let limit = details.get("limit").and_then(Value::as_i64)?.to_string();
    let resets_at: Timestamp = details.get("resets_at")?.as_str()?.parse().ok()?;
    let day = written_date(zone.date_at(resets_at), locale);
    let reply = if details.get(POOL_DETAIL) == Some(&Value::Bool(true)) {
        strings.render(KEY_MONTHLY_REPLIES_POOL_REACHED, locale, &[&day])
    } else {
        strings.render(
            KEY_MONTHLY_REPLIES_REACHED,
            locale,
            &[&limit, &day, plans_url],
        )
    };
    (!reply.trim().is_empty()).then_some(reply)
}

/// The words for a refusal whose payer's extra replies sell and whose cap
/// is spent: the cap, the day it starts again and where to raise it. `None`
/// for any other refusal, and for a catalogue without the sentence, which
/// leaves the plan's words.
fn spent_extras_reply(
    details: &Value,
    strings: &MessagingStringsRegistry,
    locale: &str,
    zone: &Zone,
    plans_url: &str,
) -> Option<String> {
    let extras = details.get(EXTRAS_DETAIL)?;
    if extras.get("state").and_then(Value::as_str) != Some("live") {
        return None;
    }
    let cap = extras.get("cap").and_then(Value::as_i64)?;
    let used = extras.get("used").and_then(Value::as_i64)?;
    if used < cap {
        return None;
    }
    let resets_at: Timestamp = extras.get("resets_at")?.as_str()?.parse().ok()?;
    let day = written_date(zone.date_at(resets_at), locale);
    let reply = strings.render(
        KEY_MONTHLY_EXTRAS_CAP_REACHED,
        locale,
        &[&cap.to_string(), &day, plans_url],
    );
    (!reply.trim().is_empty()).then_some(reply)
}

/// Say in `refusal`'s details where the payer's own extra replies stand,
/// when they are sold to them.
fn name_the_extras(mut refusal: AppError, extras: Option<&ExtrasStanding>) -> AppError {
    if let (Some(extras), Some(details)) = (
        extras,
        refusal
            .details
            .as_deref_mut()
            .and_then(Value::as_object_mut),
    ) {
        details.insert(EXTRAS_DETAIL.to_owned(), extras.details());
    }
    refusal
}

/// Say in `refusal`'s details that the spent allowance is the coach's pool.
fn name_the_pool(mut refusal: AppError, pooled: bool) -> AppError {
    if pooled {
        if let Some(details) = refusal
            .details
            .as_deref_mut()
            .and_then(Value::as_object_mut)
        {
            details.insert(POOL_DETAIL.to_owned(), json!(true));
        }
    }
    refusal
}

/// Whose allowance a turn of `asker`'s draws on: the coach of `group` when
/// that coach is on the coach plan, else `asker`.
///
/// A group that cannot be read leaves the asker paying: a guess at a coach
/// would spend a pool that may not be theirs.
async fn payer_of(repos: &RepositoryRegistry, asker: Uuid, group: Option<GroupTurn<'_>>) -> Uuid {
    let Some(group) = group else {
        return asker;
    };
    // Pinned to the heap: the coach rule's lookups would otherwise sit inline
    // in every turn's future, past clippy's `large_futures` budget.
    match Box::pin(paying_coach(repos, group)).await {
        Ok(coach) => coach.unwrap_or(asker),
        Err(error) => {
            warn!(
                user_id = %asker,
                group_id = group.group_id,
                error = %error,
                "whose plan pays for this group's replies could not be read; the asker's own does"
            );
            asker
        }
    }
}

/// The holder of `group`'s coach seat, when they are on the coach plan.
async fn paying_coach(repos: &RepositoryRegistry, group: GroupTurn<'_>) -> AppResult<Option<Uuid>> {
    let Some(found) = repos
        .groups
        .get_group(group.group_id, group.tenant_id)
        .await?
    else {
        return Ok(None);
    };
    let members = repos.groups.list_members(group.group_id).await?;
    let Some(coach) = seat_holder(repos, &found, &members).await? else {
        return Ok(None);
    };
    let on_the_coach_plan = repos
        .users
        .get_global(coach)
        .await?
        .is_some_and(|user| user.tier.tenant_plan() != TenantPlan::Starter);
    Ok(on_the_coach_plan.then_some(coach))
}

/// Where `payer` stands at `now`: their tier, their period and what limits
/// them. What cannot be read is logged and limits nobody.
///
/// # Errors
///
/// Returns an error only for a date outside the calendar's range.
async fn standing_of(
    inputs: &QuotaPolicyInputs<'_>,
    payer: Uuid,
    now: Timestamp,
) -> AppResult<ReplyStanding> {
    let tier = tier_of(inputs.repos, payer).await;
    let subscription = subscription_in_force(inputs.repos, payer).await;
    let period = period_at(subscription.as_ref(), now)?;
    let cohort = if tier.is_some() && billing_switch::limits_apply(inputs.admin_config, payer).await
    {
        Some(quota_policy::reply_cohort(inputs, payer, now).await)
    } else {
        None
    };
    let limited = cohort.is_some_and(|cohort| !cohort.lifts);
    let tier = tier.unwrap_or(UserTier::Starter);
    let metering = if limited {
        metering_of(inputs, payer, &tier, subscription.as_ref(), &period).await
    } else {
        ReplyMetering::Lifted
    };
    // Extra replies are sold past a limit only, never on a cohort grant.
    let extras = match (metering, cohort) {
        (ReplyMetering::UpTo(_), Some(cohort)) if !cohort.bars_extras => {
            reply_overage::offer(&tier, subscription.as_ref())
        }
        _ => None,
    };
    Ok(ReplyStanding {
        payer,
        tier,
        period_start: period.start,
        resets_at: period.resets_at,
        metering,
        extras,
    })
}

/// The plan `payer` is on, the free one for an account that is gone; `None`
/// when it cannot be read.
async fn tier_of(repos: &RepositoryRegistry, payer: Uuid) -> Option<UserTier> {
    match repos.users.get_global(payer).await {
        Ok(user) => Some(user.map_or(UserTier::Starter, |user| user.tier)),
        Err(error) => {
            warn!(user_id = %payer, error = %error, "the payer's tier could not be read; nothing limits this reply");
            None
        }
    }
}

/// The subscription whose billing period `payer`'s replies follow, while it
/// keeps its tier. One that cannot be read is logged and left out.
async fn subscription_in_force(repos: &RepositoryRegistry, payer: Uuid) -> Option<Subscription> {
    match repos.subscriptions.get_subscription_by_user(payer).await {
        Ok(found) => found.filter(|held| held.status.keeps_tier()),
        Err(error) => {
            warn!(user_id = %payer, error = %error, "the payer's billing period could not be read; the calendar month stands in");
            None
        }
    }
}

/// What limits a payer whose plan is enforced. An allowance that cannot be
/// read is logged and limits nobody.
async fn metering_of(
    inputs: &QuotaPolicyInputs<'_>,
    payer: Uuid,
    tier: &UserTier,
    subscription: Option<&Subscription>,
    period: &Period,
) -> ReplyMetering {
    match limit_of(inputs, payer, tier, subscription, period).await {
        Ok(Some(limit)) => ReplyMetering::UpTo(limit),
        Ok(None) => ReplyMetering::Unlimited,
        Err(error) => {
            warn!(user_id = %payer, error = %error, "the payer's reply allowance could not be read; nothing limits this reply");
            ReplyMetering::Lifted
        }
    }
}

/// The replies `tier` carries in `period`; `None` for a plan with no limit.
async fn limit_of(
    inputs: &QuotaPolicyInputs<'_>,
    payer: Uuid,
    tier: &UserTier,
    subscription: Option<&Subscription>,
    period: &Period,
) -> AppResult<Option<i64>> {
    let config = inputs.admin_config;
    let Some(monthly) = default_monthly(tier) else {
        return Ok(None);
    };
    if let Some(launch) = default_launch_monthly(tier) {
        let last_day = admin_ops::launch_window_end(config).await?;
        if period.opens_by(last_day)? {
            return Ok(Some(
                admin_ops::whole_number(config, Some(payer), &launch_monthly_key(tier), launch)
                    .await?,
            ));
        }
    }
    let plan = admin_ops::whole_number(config, Some(payer), &monthly_key(tier), monthly).await?;
    let extra_athletes = match subscription {
        Some(subscription) => {
            athlete_billing::extra_athletes_on(
                inputs.repos.groups.as_ref(),
                inputs.repos.tenants.as_ref(),
                subscription,
            )
            .await?
        }
        None => 0,
    };
    if extra_athletes == 0 {
        return Ok(Some(plan));
    }
    let each = admin_ops::whole_number(
        config,
        Some(payer),
        EXTRA_ATHLETE_KEY,
        DEFAULT_EXTRA_ATHLETE,
    )
    .await?;
    let extra = i64::try_from(extra_athletes)
        .unwrap_or(i64::MAX)
        .saturating_mul(each);
    Ok(Some(plan.saturating_add(extra)))
}

/// The share of a limit, in percent, past which `payer` is warned. One that
/// cannot be read is logged and takes its default: a warning's own threshold
/// never refuses a turn.
async fn warning_percent(config: Option<&dyn AdminConfigLookup>, payer: Uuid) -> i64 {
    let default = DEFAULT_WARNING_THRESHOLD_PERCENT;
    admin_ops::whole_number(config, Some(payer), WARNING_THRESHOLD_KEY, default)
        .await
        .unwrap_or_else(|error| {
            warn!(user_id = %payer, error = %error, "the warning share could not be read; its default stands in");
            default
        })
}

/// Whether `used` of `limit` is at or past `percent` of it.
const fn is_nearly_spent(used: i64, limit: i64, percent: i64) -> bool {
    used.saturating_mul(100) >= limit.saturating_mul(percent)
}

/// What a limited payer has used; `None` when nothing limits them.
async fn measure(
    inputs: &QuotaPolicyInputs<'_>,
    standing: &ReplyStanding,
) -> AppResult<Option<LimitCheckResult>> {
    let ReplyMetering::UpTo(limit) = standing.metering else {
        return Ok(None);
    };
    let used = inputs
        .repos
        .reply_ledger
        .counted_replies(standing.payer, standing.period_start)
        .await?;
    let percent = warning_percent(inputs.admin_config, standing.payer).await;
    Ok(Some(LimitCheckResult {
        allowed: used < limit,
        current: used,
        limit,
        warning: is_nearly_spent(used, limit, percent),
        burst_zone: false,
        resets_at: standing
            .resets_at
            .to_rfc3339_opts(SecondsFormat::Secs, true),
    }))
}

/// One month of a payer's replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Period {
    /// Its first instant.
    start: Timestamp,
    /// The first instant of the next.
    resets_at: Timestamp,
    /// Whether it is a UTC calendar month, with no purchase to start from.
    calendar: bool,
}

impl Period {
    /// Whether the period starts on or before `last_day`, the whole of which
    /// is in (see the module docs for whose day it is).
    fn opens_by(&self, last_day: CivilDate) -> AppResult<bool> {
        launch_holds(self.start, self.calendar, last_day)
    }
}

/// Whether a period starting at `start` carries the launch's replies, the
/// window's last day being `last_day`: a calendar month's start is a UTC day,
/// a purchase's is read in Montreal, as the window is (see the module docs).
///
/// # Errors
///
/// Returns an error for a date outside the calendar's range.
fn launch_holds(start: Timestamp, calendar: bool, last_day: CivilDate) -> AppResult<bool> {
    if calendar {
        return Ok(start.utc_date() <= last_day);
    }
    Ok(start < until_from_date(last_day)?)
}

/// The monthly period holding `now`.
///
/// Stepped from the subscription's period when it has one, so a yearly
/// subscription still refills every month and a late renewal event moves
/// nothing; the UTC calendar month otherwise.
///
/// # Errors
///
/// Returns an error for a date outside the calendar's range.
fn period_at(subscription: Option<&Subscription>, now: Timestamp) -> AppResult<Period> {
    let anchored = subscription.and_then(|subscription| {
        let start = subscription.current_period_start?.trunc_subsecs(0);
        let day = anchor_day(start, subscription.current_period_end);
        Some((day, start.utc_time()))
    });
    let (day, time) = anchored.unwrap_or((1, CivilTime::MIDNIGHT));
    let this_month = now.utc_date().first_of_month();
    let this = boundary(Some(this_month), day, time)?;
    let (start, resets_at) = if this <= now {
        let next = boundary(this_month.checked_add_months(1), day, time)?;
        (this, next)
    } else {
        let previous = boundary(this_month.checked_sub_months(1), day, time)?;
        (previous, this)
    };
    Ok(Period {
        start,
        resets_at,
        calendar: anchored.is_none(),
    })
}

/// The instant a period turns in the month starting on `first`: day `day`, or
/// the month's last day when it is shorter, at `time` UTC.
fn boundary(first: Option<CivilDate>, day: u32, time: CivilTime) -> AppResult<Timestamp> {
    first
        .and_then(|first| first.with_day(day.min(first.days_in_month())))
        .and_then(|date| date.and_time(time).and_utc().ok())
        .ok_or_else(|| AppError::internal("the reply period falls outside the calendar's range"))
}

/// The day of the month a subscription renews on.
///
/// The period's start says it, except on the last day of a month, where a
/// subscription bought on the 31st also lands: the period's end then tells
/// the two apart.
fn anchor_day(start: Timestamp, end: Option<Timestamp>) -> u32 {
    let start = start.utc_date();
    if start.day() < start.days_in_month() {
        return start.day();
    }
    end.map_or_else(|| start.day(), |end| end.utc_date().day().max(start.day()))
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use pierre_config::cohorts::BILLING_WINDOW_END_KEY;
    use pierre_contremaitre::messaging_strings::DEFAULT_LOCALE;
    use pierre_core::models::SubscriptionStatus;
    use pierre_runtime_context::ConfigLookupScope;

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("a test instant")
    }

    /// A subscription whose current period runs from `start` to `end`.
    fn subscribed(start: &str, end: &str) -> Subscription {
        let now = at(start);
        Subscription {
            id: Uuid::new_v4(),
            tenant_id: TenantId::generate(),
            user_id: Uuid::new_v4(),
            provider: "dummy".to_owned(),
            provider_customer_id: "cus_period".to_owned(),
            provider_subscription_id: Some("sub_period".to_owned()),
            status: SubscriptionStatus::Active,
            plan_tier: UserTier::AthletePlus,
            current_period_start: Some(now),
            current_period_end: Some(at(end)),
            cancel_at_period_end: false,
            canceled_at: None,
            trial_end: None,
            metadata: None,
            created_at: now,
            updated_at: now,
            last_event_at: None,
        }
    }

    /// Asserts the period holding `now`, for each `(now, start, end)`.
    fn assert_periods(subscription: Option<&Subscription>, cases: &[(&str, &str, &str)]) {
        for (now, start, end) in cases {
            assert_eq!(
                period_at(subscription, at(now)).expect("a period"),
                Period {
                    start: at(start),
                    resets_at: at(end),
                    calendar: subscription.is_none(),
                },
                "the period holding {now}"
            );
        }
    }

    #[test]
    fn an_account_with_no_subscription_counts_by_the_utc_calendar_month() {
        assert_periods(
            None,
            &[
                (
                    "2027-01-01T00:00:00Z",
                    "2027-01-01T00:00:00Z",
                    "2027-02-01T00:00:00Z",
                ),
                (
                    "2027-12-31T23:59:59Z",
                    "2027-12-01T00:00:00Z",
                    "2028-01-01T00:00:00Z",
                ),
            ],
        );
    }

    #[test]
    fn a_subscription_bought_on_january_31_turns_on_the_last_day_of_each_short_month() {
        let first = subscribed("2027-01-31T15:30:00Z", "2027-02-28T15:30:00Z");
        assert_periods(
            Some(&first),
            &[
                (
                    "2027-02-28T15:29:59Z",
                    "2027-01-31T15:30:00Z",
                    "2027-02-28T15:30:00Z",
                ),
                (
                    "2027-02-28T15:30:00Z",
                    "2027-02-28T15:30:00Z",
                    "2027-03-31T15:30:00Z",
                ),
            ],
        );
        // Once renewed, the period starts on February 28 and ends on March
        // 31: the end keeps the 31st, so the count never drifts to the 28th.
        let renewed = subscribed("2027-02-28T15:30:00Z", "2027-03-31T15:30:00Z");
        assert_periods(
            Some(&renewed),
            &[
                (
                    "2027-03-30T00:00:00Z",
                    "2027-02-28T15:30:00Z",
                    "2027-03-31T15:30:00Z",
                ),
                (
                    "2027-04-30T16:00:00Z",
                    "2027-04-30T15:30:00Z",
                    "2027-05-31T15:30:00Z",
                ),
            ],
        );
    }

    #[test]
    fn a_yearly_subscription_refills_every_month() {
        let yearly = subscribed("2027-01-14T15:30:00Z", "2028-01-14T15:30:00Z");
        assert_periods(
            Some(&yearly),
            &[
                (
                    "2027-01-20T00:00:00Z",
                    "2027-01-14T15:30:00Z",
                    "2027-02-14T15:30:00Z",
                ),
                (
                    "2027-09-14T15:29:00Z",
                    "2027-08-14T15:30:00Z",
                    "2027-09-14T15:30:00Z",
                ),
            ],
        );
    }

    #[test]
    fn the_warning_starts_at_the_configured_share_and_not_one_reply_below() {
        assert!(!is_nearly_spent(511, 640, 80), "511 of 640 is under 80%");
        assert!(is_nearly_spent(512, 640, 80), "512 of 640 is 80%");
    }

    /// The refusal of an allowance of `limit`, the coach's pool when `pooled`.
    fn refusal(limit_type: &str, limit: i64, pooled: bool) -> AppError {
        name_the_pool(
            AppError::quota_exceeded(limit_type, limit, limit, "2027-02-01T00:00:00Z"),
            pooled,
        )
    }

    /// A catalogue holding both English refusals as templates that show their
    /// arguments.
    fn catalogue() -> MessagingStringsRegistry {
        let strings = MessagingStringsRegistry::new();
        for (key, template) in [
            (KEY_MONTHLY_REPLIES_REACHED, "own {0} / {1} / {2}"),
            (KEY_MONTHLY_REPLIES_POOL_REACHED, "pool {0}"),
        ] {
            strings.update(key, "en", template.to_owned(), "test".to_owned());
        }
        strings
    }

    #[test]
    fn the_refusal_names_the_plans_to_the_payer_and_only_the_day_to_a_coachs_athlete() {
        let strings = catalogue();
        let plans = "https://app.example/plans";
        assert_eq!(
            spent_allowance_reply(
                &refusal(LIMIT_TYPE, 10, false),
                &strings,
                "en",
                &Zone::utc(),
                plans
            ),
            Some("own 10 / February 1, 2027 / https://app.example/plans".to_owned()),
            "their own allowance: the limit, the day and where the plans are"
        );
        assert_eq!(
            spent_allowance_reply(
                &refusal(LIMIT_TYPE, 640, true),
                &strings,
                "en",
                &Zone::utc(),
                plans
            ),
            Some("pool February 1, 2027".to_owned()),
            "a coach's pool: the day, and nothing to buy"
        );
        assert_eq!(
            spent_allowance_reply(
                &refusal("weekly_tokens", 10, false),
                &strings,
                "en",
                &Zone::utc(),
                plans
            ),
            None,
            "another cap keeps its own words"
        );
    }

    #[test]
    fn a_spent_cap_names_the_cap_not_the_plans() {
        let strings = catalogue();
        strings.update(
            KEY_MONTHLY_EXTRAS_CAP_REACHED,
            "en",
            "cap {0} / {1} / {2}".to_owned(),
            "test".to_owned(),
        );
        let plans = "https://app.example/plans";
        let capped = |used| {
            name_the_extras(
                refusal(LIMIT_TYPE, 10, false),
                Some(&ExtrasStanding::Live {
                    used,
                    cap: Some(50),
                    resets_at: at("2027-01-14T00:00:00Z"),
                }),
            )
        };
        let reply =
            |err: &AppError| spent_allowance_reply(err, &strings, "en", &Zone::utc(), plans);
        assert_eq!(
            reply(&capped(50)),
            Some("cap 50 / January 14, 2027 / https://app.example/plans".to_owned()),
            "bug: a payer whose extra replies hit their cap is told the plan's replies are spent"
        );
        assert_eq!(
            reply(&name_the_extras(
                refusal(LIMIT_TYPE, 10, false),
                Some(&ExtrasStanding::Off)
            )),
            Some("own 10 / February 1, 2027 / https://app.example/plans".to_owned()),
            "bug: a payer with no extra replies is told of a cap they never set"
        );
        strings.update(
            KEY_MONTHLY_EXTRAS_CAP_REACHED,
            "en",
            String::new(),
            "test".to_owned(),
        );
        assert_eq!(
            reply(&capped(50)),
            Some("own 10 / February 1, 2027 / https://app.example/plans".to_owned()),
            "bug: a catalogue without the cap sentence leaves the payer with no words"
        );
    }

    /// Admin configuration with the launch window ending on 15 March 2027,
    /// and `athlete_plus` overridden to 60 for one account only.
    struct MidMonthWindow;

    const OVERRIDDEN: Uuid = Uuid::from_u128(7);

    #[async_trait]
    impl AdminConfigLookup for MidMonthWindow {
        async fn get_value(
            &self,
            key: &str,
            scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            let mine = scope.user_id == Some(OVERRIDDEN.to_string().as_str());
            Ok(match key {
                BILLING_WINDOW_END_KEY => Some(json!("2027-03-15")),
                "reply_allowance.monthly.athlete_plus" if mine => Some(json!(60)),
                _ => None,
            })
        }

        async fn get_override_value(
            &self,
            key: &str,
            scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            self.get_value(key, scope).await
        }
    }

    async fn shown(reader: Option<Uuid>, tier: &UserTier, now: &str) -> PlanAllowance {
        plan_allowance(Some(&MidMonthWindow), reader, tier, at(now))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_plan_page_shows_the_launch_replies_the_limit_gives() {
        let free = UserTier::Starter;
        assert_eq!(
            shown(None, &free, "2027-03-20T12:00:00Z")
                .await
                .launch_monthly,
            default_launch_monthly(&free),
            "bug: the free plan's March started in the window, so March keeps the launch number"
        );
        assert_eq!(
            shown(None, &free, "2027-04-01T00:00:00Z")
                .await
                .launch_monthly,
            None,
            "bug: April starts after the window, so it has the plain number"
        );
        let plus = UserTier::AthletePlus;
        assert_eq!(
            shown(None, &plus, "2027-03-16T02:00:00Z")
                .await
                .launch_monthly,
            default_launch_monthly(&plus),
            "bug: still 15 March in Montreal, so a purchase now opens in the window"
        );
        assert_eq!(
            shown(None, &plus, "2027-03-16T05:00:00Z")
                .await
                .launch_monthly,
            None,
            "bug: 16 March in Montreal, so a purchase now opens after the window"
        );
        assert_eq!(
            shown(None, &UserTier::Enterprise, "2027-03-20T12:00:00Z").await,
            PlanAllowance::default(),
            "bug: a plan with no limit is shown numbers"
        );
    }

    #[tokio::test]
    async fn a_plan_page_shows_the_readers_own_override() {
        let plus = UserTier::AthletePlus;
        let now = "2027-05-01T00:00:00Z";
        assert_eq!(
            shown(Some(OVERRIDDEN), &plus, now).await.monthly,
            Some(60),
            "bug: the page shows another number than the one this account is limited to"
        );
        assert_eq!(
            shown(None, &plus, now).await.monthly,
            default_monthly(&plus),
            "bug: a visitor is shown one account's override"
        );
        assert_eq!(
            shown(Some(Uuid::from_u128(8)), &plus, now)
                .await
                .per_extra_athlete,
            Some(DEFAULT_EXTRA_ATHLETE),
            "bug: the pool each extra athlete adds"
        );
    }

    #[test]
    fn the_day_named_is_the_readers_own() {
        let strings = catalogue();
        let refused = name_the_pool(
            AppError::quota_exceeded(LIMIT_TYPE, 40, 40, "2027-02-14T23:30:00Z"),
            false,
        );
        let paris = Zone::from_name("Europe/Paris").unwrap();
        assert_eq!(
            spent_allowance_reply(&refused, &strings, "en", &paris, "/"),
            Some("own 40 / February 15, 2027 / /".to_owned()),
            "bug: a reader in Paris is told a day on which they are still refused"
        );
    }

    #[test]
    fn a_catalogue_without_the_sentence_leaves_the_generic_reply() {
        let strings = MessagingStringsRegistry::new();
        for key in [
            KEY_MONTHLY_REPLIES_REACHED,
            KEY_MONTHLY_REPLIES_POOL_REACHED,
        ] {
            for locale in ["en", DEFAULT_LOCALE] {
                strings.update(key, locale, String::new(), "test".to_owned());
            }
        }
        for pooled in [false, true] {
            assert_eq!(
                spent_allowance_reply(
                    &refusal(LIMIT_TYPE, 10, pooled),
                    &strings,
                    "en",
                    &Zone::utc(),
                    "/"
                ),
                None,
                "never an empty message (pooled: {pooled})"
            );
        }
    }
}

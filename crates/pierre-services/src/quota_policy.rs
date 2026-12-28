// ABOUTME: The usage-cap policy — one ladder, one tier resolution, one cohort lift, for every surface
// ABOUTME: Chat turns and direct tool calls (/mcp, A2A) differ only in which extra counters they add on top

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Pre-request usage-cap enforcement.
//!
//! [`check_quotas`] is the single implementation of the platform's quota
//! policy. Two surfaces enter it:
//!
//! - a chat turn, through `pierre_chat_pipeline::quota_policy::check_pre_chat_quotas_scoped`,
//!   which is itself reached from exactly one place (the turn service), so no
//!   chat surface can acquire a turn without passing it;
//! - a direct tool call, over `POST /mcp` or in an A2A message, through
//!   [`check_tool_call`], which adds the activity-mode counters.
//!
//! Both read the same account ladder — daily messages, weekly tokens, daily
//! tokens — resolve the tier from the same `users` row, degrade to the same
//! compiled-in [`pierre_core::models::TierQuotaConfig`] defaults when the admin
//! config service is unavailable, and honour the same cohort lift. The
//! surface decides only which *extra* counters it adds: per-conversation and
//! per-agent caps for a chat turn, the tool-call ladder for an `/mcp` call
//! and for a chat turn that spends the athlete's tool calls
//! ([`PreChatScope::draws_tool_calls`]). One daily tool allowance therefore
//! holds on both doors: calls made over `/mcp` refuse the next chat turn, and
//! the reverse (carnet#1062).
//!
//! The monthly reply allowance (carnet#1062) is not on this ladder: whose it
//! is depends on the group the turn runs in, and a slash command must work
//! with none left, so [`crate::reply_allowance`] checks it once the turn is
//! known not to be a command. It refuses through this module's own
//! [`refuse_spent_allowance`] and takes its exemptions from the same lift.
//!
//! The cohort lift (carnet#2026) is the only exemption here. An active `staff`
//! membership skips every cap on every surface: it is the on-call exemption,
//! granted per account by an admin. An active `alpha` membership whose own
//! requests cost the platform less than the fair-use ceiling
//! (`fair_use.monthly_cost_ceiling_usd`) this UTC month skips only the reply
//! and message caps — `daily_messages`, `conversation_messages`,
//! `daily_coach_messages`, the monthly replies; the token caps and the
//! tool-call ladder still apply to it.
//!
//! The free plan's daily tool calls are part of the plans billing sells, so
//! they hold an account only once billing is open for it and no cohort lifts
//! it. Until then a Starter account has the cap every paid tier has, which
//! only stops a runaway loop ([`tool_call_tier`]).
//!
//! Memberships live in `user_cohorts`, so every exemption shows in the
//! admin console, and no environment variable exempts anyone. The admin role
//! exempts nothing on any surface: `/mcp` used to exempt admins and chat never
//! did, which meant the same account refused at two different points
//! depending on which door it knocked on.
//!
//! That is the whole point of the module. Messaging spent four months
//! bypassing every message and token cap because enforcement lived in the web
//! handler and the webhook path never invoked it (registre#9). The `/mcp`
//! handler then grew a *second* ladder that resolved the tier and the
//! thresholds itself and described itself in a comment as mirroring the chat
//! route; a mirror is a copy that drifts. There is now one ladder and two
//! entry points into it.
//!
//! Placement: the policy lives here rather than in `pierre-chat-pipeline`
//! because `pierre-server`'s `/mcp` handler is compiled unconditionally while
//! `pierre-chat-pipeline` is an optional dependency behind `client-chat`. A
//! policy only half the surfaces can link to is not shared.

use std::fmt;

use dravr_tronc::dates::Timestamp;
use pierre_config::cohorts::{DEFAULT_FAIR_USE_CEILING_USD, FAIR_USE_CEILING_KEY};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TenantId, UserCohort, UserCohortGrant, UserTier};
use pierre_core::usage_log::{self, LimitHit};
use pierre_database::repositories::analytics::current_utc_month_start;
use pierre_database::RepositoryRegistry;
use pierre_runtime_context::{default_admin_config, AdminConfigLookup, ConfigLookupScope};
use serde_json::Value;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::analytics;
use crate::billing_switch;
use crate::usage_counter::{LimitCheckResult, UsageCounterService};

/// The tool-call gate an account's own plan would hold a call to, for the
/// connector record.
mod tool_gate;

/// The one check a direct tool call passes, whichever door it came through.
mod tool_call;

pub use tool_call::{check_tool_call, ActivityRead, QUOTA_UNAVAILABLE_MESSAGE};
pub use tool_gate::{history_reach_label, own_tool_gate, ToolGate};

/// Optional scope hint passed through so conversation- and agent-keyed caps
/// fire in the same call as the global daily/weekly caps.
#[derive(Debug, Default, Clone)]
pub struct PreChatScope<'a> {
    /// Conversation row id (`chat_conversations.id`). When present, the
    /// `conversation_messages` per-conversation cap from
    /// [`pierre_core::models::TierQuotaConfig`] is enforced.
    pub conversation_id: Option<&'a str>,
    /// Agent id (`agents.id`). When present, the `daily_coach_messages` cap
    /// from [`pierre_core::models::TierQuotaConfig`] is enforced.
    pub agent_id: Option<&'a str>,
    /// Whether the turn spends the athlete's tool-call allowance.
    ///
    /// When set, the daily and weekly tool-call ladder a direct `/mcp` call
    /// passes is checked too, on the same counters, caps and burst
    /// (carnet#1062).
    ///
    /// Set by a turn the athlete sent; never by one the platform started,
    /// whose tool calls charge nothing, nor by a message the platform answers
    /// itself with the emergency redirect, which no cap stands before.
    pub draws_tool_calls: bool,
}

/// Which surface is asking, and therefore which counters the shared account
/// ladder is extended with.
///
/// The account ladder itself is not a variant of this enum — it is what both
/// surfaces have in common, and making it selectable is how the two
/// implementations drifted in the first place.
#[derive(Debug, Clone)]
pub enum QuotaSurface<'a> {
    /// A chat turn on any chat surface (web, mobile, messaging, A2A).
    ///
    /// Adds the per-conversation and per-agent daily message caps when the
    /// relevant ids are present, and the daily and weekly tool-call ladder
    /// when the turn draws on it ([`PreChatScope::draws_tool_calls`]).
    ChatTurn(PreChatScope<'a>),
    /// A direct `POST /mcp` tool call. Adds the daily and weekly tool-call
    /// ladder, the counters every dispatch increments after a tool executes.
    ///
    /// Not a chat-turn ingress: it has its own entry point, its own
    /// `call_type = "mcp_tool"` usage row, and no conversation or agent to
    /// scope by. Only the policy is shared.
    McpToolCall,
    /// A tool call an A2A message carries: [`Self::McpToolCall`]'s caps.
    A2aToolCall,
}

impl QuotaSurface<'_> {
    /// The `surface` value the `quota.limit_reached` notice carries: `chat`
    /// for a chat turn, `mcp` or `a2a` for a direct tool call.
    const fn label(&self) -> &'static str {
        match self {
            Self::ChatTurn(_) => "chat",
            Self::McpToolCall => "mcp",
            Self::A2aToolCall => "a2a",
        }
    }
}

/// Everything the policy reads, independent of which surface asked.
pub struct QuotaPolicyInputs<'a> {
    /// Repository registry — supplies the `users` row the tier comes from and
    /// the usage counters the ladder reads.
    pub repos: &'a RepositoryRegistry,
    /// Admin config lookup for per-tenant cap overrides. `None` degrades to
    /// the compiled-in tier defaults rather than skipping enforcement.
    pub admin_config: Option<&'a dyn AdminConfigLookup>,
}

impl fmt::Debug for QuotaPolicyInputs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuotaPolicyInputs")
            .field("repos", &self.repos)
            .finish_non_exhaustive()
    }
}

/// Who the caps are measured for: the tier that selects them, and the email
/// the `quota.limit_reached` notice names the athlete by.
struct QuotaSubject {
    tier: UserTier,
    /// `None` when the `users` row could not be loaded.
    email: Option<String>,
}

/// Resolve the user's tier and email from the `users` row, falling back to
/// `Starter` and no email when the row cannot be loaded (multi-tenant
/// `get_global` here because quotas key on the user, not on a single tenant
/// membership).
async fn resolve_quota_subject(repos: &RepositoryRegistry, user_id: Uuid) -> QuotaSubject {
    match repos.users.get_global(user_id).await {
        Ok(Some(user)) => QuotaSubject {
            tier: user.tier,
            email: Some(user.email),
        },
        _ => QuotaSubject {
            tier: UserTier::Starter,
            email: None,
        },
    }
}

/// What a cohort membership lifts for this request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CohortLift {
    /// No active membership lifts anything: the tier's caps apply.
    Nothing,
    /// An active alpha membership under the fair-use ceiling: the reply and
    /// message caps are skipped; the token caps and tool-call ladder apply.
    MessageCaps,
    /// An active staff membership: no cap is checked at all.
    Every,
}

/// What a cohort lifts for `user_id` at `now`.
///
/// Staff lifts every cap, with no ceiling. Alpha lifts the reply and message
/// caps while what the account's own requests cost the platform since the
/// start of the UTC month, whoever's seat pays, is under the fair-use ceiling; at or above it the tier caps apply
/// again until the month turns. A membership or cost that cannot be read
/// falls back to the tier caps: a failed lookup of an exemption never refuses
/// a request.
async fn cohort_lift(inputs: &QuotaPolicyInputs<'_>, user_id: Uuid, now: Timestamp) -> CohortLift {
    cohort_read(inputs, user_id, now).await.lift
}

/// What one read of `user_id`'s cohort memberships says at `now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CohortRead {
    /// The caps it lifts.
    lift: CohortLift,
    /// Whether it bars extra replies (see [`grant_bars_extras`]); a
    /// membership that cannot be read bars them too.
    bars_extras: bool,
}

/// [`cohort_lift`], with whether the same read bars extra replies.
async fn cohort_read(inputs: &QuotaPolicyInputs<'_>, user_id: Uuid, now: Timestamp) -> CohortRead {
    let memberships = match inputs.repos.user_cohorts.list_for_user(user_id).await {
        Ok(memberships) => {
            // The read every turn already pays warms the analytics person's
            // cohort, so PostHog events carry it without a read of their own.
            analytics::cache_user_cohorts(&user_id.to_string(), &memberships);
            memberships
        }
        Err(error) => {
            warn!(
                user_id = %user_id,
                error = %error,
                "cohort memberships could not be read; the tier's reply caps apply"
            );
            return CohortRead {
                lift: CohortLift::Nothing,
                bars_extras: true,
            };
        }
    };
    let bars_extras = grant_bars_extras(&memberships, now);
    let holds = |cohort: UserCohort| {
        memberships
            .iter()
            .any(|grant| grant.cohort == cohort && grant.is_active_at(now))
    };
    if holds(UserCohort::Staff) {
        return CohortRead {
            lift: CohortLift::Every,
            bars_extras,
        };
    }
    if !holds(UserCohort::Alpha) {
        return CohortRead {
            lift: CohortLift::Nothing,
            bars_extras,
        };
    }

    let ceiling_usd = fair_use_ceiling_usd(inputs.admin_config).await;
    let lift = match inputs
        .repos
        .llm_usage
        .sum_requested_cost_since(user_id, current_utc_month_start())
        .await
    {
        Ok(month_to_date_usd) if month_to_date_usd < ceiling_usd => CohortLift::MessageCaps,
        Ok(month_to_date_usd) => {
            report_fair_use_ceiling(user_id, month_to_date_usd, ceiling_usd);
            CohortLift::Nothing
        }
        Err(error) => {
            warn!(
                user_id = %user_id,
                error = %error,
                "an alpha account's month-to-date LLM cost could not be read; the tier's reply caps apply"
            );
            CohortLift::Nothing
        }
    };
    CohortRead { lift, bars_extras }
}

/// Whether `memberships` bar extra replies at `now`.
///
/// An active alpha or staff grant does, even once the fair-use ceiling puts
/// the tier's caps back on an alpha account. Extra replies are never sold on
/// a grant.
#[must_use]
pub(crate) fn grant_bars_extras(memberships: &[UserCohortGrant], now: Timestamp) -> bool {
    memberships
        .iter()
        .any(|grant| grant.cohort.bars_extras() && grant.is_active_at(now))
}

/// The fair-use ceiling in US dollars, read system-wide; the compiled default
/// when no configuration is wired, the key is unregistered, the value is not a
/// number, or the read fails.
async fn fair_use_ceiling_usd(config: Option<&dyn AdminConfigLookup>) -> f64 {
    let Some(config) = config else {
        return DEFAULT_FAIR_USE_CEILING_USD;
    };
    match config
        .get_value(FAIR_USE_CEILING_KEY, ConfigLookupScope::global())
        .await
    {
        Ok(value) => value
            .as_ref()
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_FAIR_USE_CEILING_USD),
        Err(error) => {
            warn!(
                error = %error,
                "the fair-use ceiling could not be read; the default applies"
            );
            DEFAULT_FAIR_USE_CEILING_USD
        }
    }
}

/// What a cohort membership does to `user_id`'s monthly replies at `now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplyCohort {
    /// Whether it lifts them: staff always, alpha under the fair-use ceiling.
    pub(crate) lifts: bool,
    /// Whether it bars extra replies past them ([`grant_bars_extras`]).
    pub(crate) bars_extras: bool,
}

/// [`ReplyCohort`] for `user_id` at `now`, from one read of the memberships.
pub(crate) async fn reply_cohort(
    inputs: &QuotaPolicyInputs<'_>,
    user_id: Uuid,
    now: Timestamp,
) -> ReplyCohort {
    let read = cohort_read(inputs, user_id, now).await;
    ReplyCohort {
        lifts: read.lift != CohortLift::Nothing,
        bars_extras: read.bars_extras,
    }
}

/// The tier whose tool-call caps a Starter account has while the free plan
/// does not limit it.
pub const UNHELD_STARTER_TOOL_TIER: UserTier = UserTier::AthletePlus;

/// The tier whose tool-call caps hold `user_id`.
///
/// Their own, except for a Starter account the free plan does not limit yet:
/// a cohort lifts it, or billing is closed for it. That one has the paid
/// tiers' caps.
pub async fn tool_call_tier(
    inputs: &QuotaPolicyInputs<'_>,
    user_id: Uuid,
    tier: &UserTier,
) -> UserTier {
    let lift = cohort_lift(inputs, user_id, Timestamp::now()).await;
    tool_call_tier_under(inputs, user_id, tier, lift).await
}

/// [`tool_call_tier`] when the account's lift is already read.
async fn tool_call_tier_under(
    inputs: &QuotaPolicyInputs<'_>,
    user_id: Uuid,
    tier: &UserTier,
    lift: CohortLift,
) -> UserTier {
    let own_caps_hold = *tier != UserTier::Starter
        || (lift == CohortLift::Nothing
            && billing_switch::limits_apply(inputs.admin_config, user_id).await);
    if own_caps_hold {
        tier.clone()
    } else {
        UNHELD_STARTER_TOOL_TIER
    }
}

/// Record that an alpha account's requests reached the fair-use ceiling this
/// month, so its tier's reply caps apply again.
///
/// A log line, not a notify event: contremaitre's `notify-events.yaml`
/// catalogues no ceiling event, and an uncatalogued notify event fails the
/// platform's coupling check. Logged on every checked request while
/// the account stays over; a refusal that follows still reports
/// `quota.limit_reached`.
fn report_fair_use_ceiling(user_id: Uuid, month_to_date_usd: f64, ceiling_usd: f64) {
    info!(
        user_id = %user_id,
        month_to_date_usd,
        ceiling_usd,
        "alpha account at its fair-use ceiling; the tier's reply caps apply"
    );
}

/// The counter a request was refused on, and where it stood.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BreachedCap {
    /// The counter, e.g. `daily_messages` — the notice's `limit_type`.
    counter_type: &'static str,
    current: i64,
    limit: i64,
    /// ISO 8601 instant the counter resets at.
    resets_at: String,
}

impl BreachedCap {
    fn from_check(counter_type: &'static str, check: &LimitCheckResult) -> Self {
        Self {
            counter_type,
            current: check.current,
            limit: check.limit,
            resets_at: check.resets_at.clone(),
        }
    }

    /// The refusal the caller receives.
    fn into_error(self) -> AppError {
        AppError::quota_exceeded(self.counter_type, self.current, self.limit, &self.resets_at)
    }
}

/// Why the ladder stopped: a cap refused the request, or a counter could not
/// be read. Only the first is reported as `quota.limit_reached`.
#[derive(Debug)]
enum LadderStop {
    Cap(BreachedCap),
    Failed(AppError),
}

impl From<AppError> for LadderStop {
    fn from(error: AppError) -> Self {
        Self::Failed(error)
    }
}

/// Refuse when `check` reports the hard limit breached (burst multiplier
/// applied), naming `counter_type` in the refusal.
fn refuse_if_over_burst(
    counter_type: &'static str,
    check: &LimitCheckResult,
) -> Result<(), LadderStop> {
    if check.allowed {
        return Ok(());
    }
    Err(LadderStop::Cap(BreachedCap::from_check(
        counter_type,
        check,
    )))
}

/// Refuse when `check` has reached the soft limit, for counters that allow no
/// burst at all (weekly tokens, per-conversation messages).
fn refuse_if_at_limit(
    counter_type: &'static str,
    check: &LimitCheckResult,
) -> Result<(), LadderStop> {
    if check.current < check.limit {
        return Ok(());
    }
    Err(LadderStop::Cap(BreachedCap::from_check(
        counter_type,
        check,
    )))
}

/// Refuse a request whose allowance `check` shows spent, reporting it as
/// every refused cap is.
///
/// `payer` is whose allowance it is: the notice names them, since its button
/// raises the account it names.
///
/// # Errors
///
/// Returns [`AppError::quota_exceeded`] naming `limit_type` at the limit.
pub(crate) async fn refuse_spent_allowance(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    payer: Uuid,
    limit_type: &'static str,
    check: &LimitCheckResult,
    surface: &QuotaSurface<'_>,
) -> AppResult<()> {
    match refuse_if_at_limit(limit_type, check) {
        Ok(()) => Ok(()),
        Err(LadderStop::Failed(error)) => Err(error),
        Err(LadderStop::Cap(breach)) => {
            let subject = resolve_quota_subject(repos, payer).await;
            report_limit_reached(tenant_id, payer, &subject, surface, &breach);
            Err(breach.into_error())
        }
    }
}

/// Check every cap that applies to this request and report where the athlete
/// stands.
///
/// Enforces the account ladder — daily messages (with burst), weekly tokens
/// (hard cap), daily tokens (with burst) — for every surface, then the extra
/// counters [`QuotaSurface`] names. The user's [`UserTier`] is resolved from
/// the `users` row so per-tier defaults from
/// [`pierre_core::models::TierQuotaConfig`] apply before any admin-config
/// override.
///
/// `tenant_id` is the athlete's own tenant. On a shared messaging bot that is
/// not the tenant that owns the webhook, and reading the bot's counters is how
/// registre#9 stayed invisible: the caps were measured against a budget
/// nothing was ever recorded into.
///
/// On success returns the most restrictive soft warning observed on the
/// account ladder, or `None` when every counter is clear. Callers that render
/// a warning to the athlete read `burst_zone` / `warning` off the returned
/// check to pick a severity.
///
/// An active `staff` membership skips every cap and returns `Ok(None)`. An
/// active `alpha` one under the fair-use ceiling skips the reply and message
/// caps only (see the module docs); the token caps and the tool-call ladder
/// still apply to it.
///
/// A refusal is also reported to admins as the `quota.limit_reached`
/// notify event, whose Slack card carries the button that raises the athlete
/// to Enterprise. A staff account and a counter that cannot be read report
/// nothing.
///
/// # Errors
///
/// Returns [`AppError::quota_exceeded`] when any hard cap is breached, and the
/// underlying repository error when a counter cannot be read.
pub async fn check_quotas(
    inputs: &QuotaPolicyInputs<'_>,
    tenant_id: TenantId,
    user_id: Uuid,
    surface: &QuotaSurface<'_>,
) -> AppResult<Option<LimitCheckResult>> {
    let lift = cohort_lift(inputs, user_id, Timestamp::now()).await;
    if lift == CohortLift::Every {
        debug!(user_id = %user_id, "staff cohort: no quota is checked");
        return Ok(None);
    }
    let subject = resolve_quota_subject(inputs.repos, user_id).await;
    match run_ladder(inputs, tenant_id, user_id, &subject.tier, lift, surface).await {
        Ok(warning) => Ok(warning.map(|(limit_type, check)| {
            report_warning(tenant_id, user_id, surface, limit_type, &check);
            check
        })),
        Err(LadderStop::Failed(error)) => Err(error),
        Err(LadderStop::Cap(breach)) => {
            report_limit_reached(tenant_id, user_id, &subject, surface, &breach);
            Err(breach.into_error())
        }
    }
}

/// Tell admins an athlete hit a hard cap, as the `quota.limit_reached`
/// notify event.
///
/// Repeats are not filtered here: every refused request reports. Collapsing
/// an athlete's retries against one cap into a single ping belongs to the
/// event's routing rule in contremaitre's `notify-routing.yaml`, which must
/// declare `dedup_per: [user_id, limit_type]` with a `dedup_window`; without
/// that rule, each refusal posts its own card.
fn report_limit_reached(
    tenant_id: TenantId,
    user_id: Uuid,
    subject: &QuotaSubject,
    surface: &QuotaSurface<'_>,
    breach: &BreachedCap,
) {
    let user_id = user_id.to_string();
    // Warm the identity cache first: the notify enricher resolves user_email
    // from user_id, and without it the Slack ping loses the athlete.
    if let Some(email) = &subject.email {
        analytics::cache_user_email(&user_id, email);
    }
    info!(
        target: "notify",
        event = "quota.limit_reached",
        user_id = %user_id,
        tenant_id = %tenant_id,
        limit_type = breach.counter_type,
        current = breach.current,
        limit = breach.limit,
        tier = subject.tier.as_str(),
        surface = surface.label(),
        "athlete reached a usage cap"
    );
}

/// The account ladder plus the counters `surface` adds, stopping at the first
/// cap that refuses. With the message caps lifted, no reply or message
/// counter is read: neither `daily_messages` nor a chat turn's
/// per-conversation and per-agent caps, and none of them can supply the
/// warning.
async fn run_ladder(
    inputs: &QuotaPolicyInputs<'_>,
    tenant_id: TenantId,
    user_id: Uuid,
    tier: &UserTier,
    lift: CohortLift,
    surface: &QuotaSurface<'_>,
) -> Result<Option<(&'static str, LimitCheckResult)>, LadderStop> {
    // Degrade to compile-time tier defaults (rather than skipping
    // enforcement) when the admin config service is unavailable.
    let compiled_defaults: &dyn AdminConfigLookup = default_admin_config();
    let admin_config: &dyn AdminConfigLookup = inputs.admin_config.unwrap_or(compiled_defaults);

    let usage_svc = UsageCounterService::new(inputs.repos.usage_counters.as_ref(), admin_config);
    let tenant_str = tenant_id.to_string();
    let user_str = user_id.to_string();

    // Daily message cap (allows 1.5x burst), unless a cohort lifts it.
    let message_caps_lifted = lift != CohortLift::Nothing;
    let daily_msg_check = if message_caps_lifted {
        None
    } else {
        let check = usage_svc
            .check_limit_for_tier(&tenant_str, &user_str, "daily_messages", tier)
            .await?;
        refuse_if_over_burst("daily_messages", &check)?;
        Some(check)
    };

    // Weekly token budget (hard cap, no burst allowed).
    let weekly_token_check = usage_svc
        .check_limit_for_tier(&tenant_str, &user_str, "weekly_tokens", tier)
        .await?;
    refuse_if_at_limit("weekly_tokens", &weekly_token_check)?;

    // Daily token budget (allows 1.5x burst).
    let daily_token_check = usage_svc
        .check_limit_for_tier(&tenant_str, &user_str, "daily_tokens", tier)
        .await?;
    refuse_if_over_burst("daily_tokens", &daily_token_check)?;

    let draws_tool_calls = match surface {
        QuotaSurface::ChatTurn(scope) => {
            if !message_caps_lifted {
                check_chat_turn_scope(&usage_svc, &tenant_str, &user_str, tier, scope).await?;
            }
            scope.draws_tool_calls
        }
        QuotaSurface::McpToolCall | QuotaSurface::A2aToolCall => true,
    };
    // The tool-call ladder is not a message cap: an alpha lift leaves it on.
    if draws_tool_calls {
        let held_to = tool_call_tier_under(inputs, user_id, tier, lift).await;
        check_tool_call_ladder(&usage_svc, &tenant_str, &user_str, &held_to).await?;
    }

    Ok(select_usage_warning(
        daily_msg_check.as_ref(),
        &daily_token_check,
        &weekly_token_check,
    ))
}

/// The per-conversation and per-agent daily message caps a chat turn adds on
/// top of the account ladder.
async fn check_chat_turn_scope(
    usage_svc: &UsageCounterService<'_>,
    tenant_str: &str,
    user_str: &str,
    tier: &UserTier,
    scope: &PreChatScope<'_>,
) -> Result<(), LadderStop> {
    // Per-conversation daily message cap (hard cap, no burst).
    if let Some(conv_id) = scope.conversation_id {
        let conv_check = usage_svc
            .check_limit_with_dimension_for_tier(
                tenant_str,
                user_str,
                "conversation_messages",
                conv_id,
                tier,
            )
            .await?;
        refuse_if_at_limit("conversation_messages", &conv_check)?;
    }

    // Per-agent daily message cap (allows 1.5x burst — agents are already
    // individually rate-limited at the model layer).
    if let Some(agent_id) = scope.agent_id {
        let agent_check = usage_svc
            .check_limit_with_dimension_for_tier(
                tenant_str,
                user_str,
                "daily_coach_messages",
                agent_id,
                tier,
            )
            .await?;
        refuse_if_over_burst("daily_coach_messages", &agent_check)?;
    }

    Ok(())
}

/// The daily and weekly tool-call caps a direct `/mcp` tool call, and a chat
/// turn that draws on them, add on top of the account ladder.
///
/// They are the same counters every dispatch increments once the tool has
/// executed.
async fn check_tool_call_ladder(
    usage_svc: &UsageCounterService<'_>,
    tenant_str: &str,
    user_str: &str,
    tier: &UserTier,
) -> Result<(), LadderStop> {
    for counter_type in ["daily_tool_calls", "weekly_tool_calls"] {
        let check = usage_svc
            .check_limit_for_tier(tenant_str, user_str, counter_type, tier)
            .await?;
        refuse_if_over_burst(counter_type, &check)?;
    }
    Ok(())
}

/// Select the most restrictive usage warning from the daily and weekly checks.
///
/// Priority: burst zone > approaching warning. Within each tier, weekly caps
/// take precedence over daily since they represent a harder boundary.
/// `daily_msg_check` is `None` when a cohort lifts the message caps and the
/// counter was never read.
fn select_usage_warning(
    daily_msg_check: Option<&LimitCheckResult>,
    daily_token_check: &LimitCheckResult,
    weekly_token_check: &LimitCheckResult,
) -> Option<(&'static str, LimitCheckResult)> {
    let checks: [(&'static str, Option<&LimitCheckResult>); 3] = [
        ("weekly_tokens", Some(weekly_token_check)),
        ("daily_tokens", Some(daily_token_check)),
        ("daily_messages", daily_msg_check),
    ];
    let read = || {
        checks
            .iter()
            .filter_map(|&(limit_type, check)| check.map(|c| (limit_type, c)))
    };

    read()
        .find(|(_, c)| c.burst_zone)
        .or_else(|| read().find(|(_, c)| c.warning))
        .map(|(limit_type, c)| (limit_type, c.clone()))
}

/// Log that the athlete is near `limit_type`, the counter the warning they
/// will be shown is about. Once per checked request while they stay over the
/// threshold: the notice itself is shown once per window, but which limit an
/// athlete was working against is what an admin needs to read back.
fn report_warning(
    tenant_id: TenantId,
    user_id: Uuid,
    surface: &QuotaSurface<'_>,
    limit_type: &'static str,
    check: &LimitCheckResult,
) {
    let user_id = user_id.to_string();
    let tenant_id = tenant_id.to_string();
    usage_log::warning(
        &LimitHit {
            user_id: &user_id,
            tenant_id: Some(&tenant_id),
            limit_type,
            current: check.current,
            limit: check.limit,
            surface: surface.label(),
        },
        if check.burst_zone {
            "burst"
        } else {
            "approaching"
        },
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use async_trait::async_trait;
    use pierre_config::cohorts::BILLING_OPEN_KEY;
    use pierre_core::errors::{AppResult, ErrorCode};
    use pierre_core::models::UserTier;
    use pierre_core::usage_log;
    use pierre_runtime_context::{default_admin_config, AdminConfigLookup, ConfigLookupScope};
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::log_capture::{capture_notify, capture_target, drain};
    use pierre_test_support::server::create_test_user;
    use serde_json::Value;
    use uuid::Uuid;

    use super::{
        check_quotas, refuse_if_at_limit, refuse_if_over_burst, report_warning,
        select_usage_warning, BreachedCap, LadderStop, LimitCheckResult, PreChatScope,
        QuotaPolicyInputs, QuotaSurface, TenantId, UsageCounterService,
    };

    /// Admin configuration that opens billing and knows nothing else.
    struct BillingOpen;

    #[async_trait]
    impl AdminConfigLookup for BillingOpen {
        async fn get_value(
            &self,
            key: &str,
            _scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            Ok((key == BILLING_OPEN_KEY).then_some(Value::Bool(true)))
        }

        async fn get_override_value(
            &self,
            _key: &str,
            _scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            Ok(None)
        }
    }

    const RESETS_AT: &str = "2099-01-01T00:00:00Z";

    fn check(allowed: bool, current: i64, limit: i64) -> LimitCheckResult {
        LimitCheckResult {
            allowed,
            current,
            limit,
            warning: false,
            burst_zone: false,
            resets_at: RESETS_AT.to_owned(),
        }
    }

    /// The cap a refusal names, or `None` when the check let the request through.
    fn breach(outcome: Result<(), LadderStop>) -> Option<BreachedCap> {
        match outcome {
            Ok(()) => None,
            Err(LadderStop::Cap(cap)) => Some(cap),
            Err(LadderStop::Failed(e)) => panic!("a pure check cannot fail to read: {e}"),
        }
    }

    #[test]
    fn a_counter_without_burst_refuses_at_its_limit_and_not_one_below() {
        assert_eq!(
            breach(refuse_if_at_limit("weekly_tokens", &check(true, 99, 100))),
            None,
            "one below the limit is still allowed"
        );
        assert_eq!(
            breach(refuse_if_at_limit("weekly_tokens", &check(true, 100, 100))),
            Some(BreachedCap {
                counter_type: "weekly_tokens",
                current: 100,
                limit: 100,
                resets_at: RESETS_AT.to_owned(),
            }),
            "reaching the limit is a breach of that counter at those values"
        );
    }

    #[test]
    fn a_burst_counter_refuses_only_once_the_check_disallows_it() {
        assert_eq!(
            breach(refuse_if_over_burst("daily_messages", &check(true, 60, 50))),
            None,
            "the burst zone above the soft limit is still allowed"
        );
        let cap = breach(refuse_if_over_burst(
            "daily_messages",
            &check(false, 75, 50),
        ))
        .expect("a disallowed check is a breach");
        assert_eq!(
            cap.counter_type, "daily_messages",
            "the breached counter is named"
        );
        assert_eq!((cap.current, cap.limit), (75, 50), "its values ride along");
    }

    #[test]
    fn a_breach_is_refused_with_the_quota_exceeded_error_naming_the_counter() {
        let error = BreachedCap {
            counter_type: "daily_tool_calls",
            current: 30,
            limit: 20,
            resets_at: RESETS_AT.to_owned(),
        }
        .into_error();
        assert_eq!(
            error.code,
            ErrorCode::QuotaExceeded,
            "a cap is a quota refusal"
        );
        let details = error
            .details
            .as_deref()
            .expect("quota errors carry details");
        assert_eq!(details["limit_type"], "daily_tool_calls", "{details}");
        assert_eq!(details["current"], 30, "{details}");
        assert_eq!(details["limit"], 20, "{details}");
        assert_eq!(details["resets_at"], RESETS_AT, "{details}");
    }

    #[test]
    fn each_surface_is_named_as_the_notice_catalogues_it() {
        assert_eq!(
            QuotaSurface::ChatTurn(PreChatScope::default()).label(),
            "chat",
            "a chat turn reports the chat surface"
        );
        assert_eq!(
            QuotaSurface::McpToolCall.label(),
            "mcp",
            "a direct tool call reports the mcp surface"
        );
        assert_eq!(
            QuotaSurface::A2aToolCall.label(),
            "a2a",
            "an A2A tool call reports the a2a surface"
        );
    }

    #[tokio::test]
    async fn a_starter_over_its_daily_message_burst_is_refused_with_that_counter() {
        let db = create_test_db().await.expect("test database");
        let repos = db.repositories();
        let user = create_test_user(&format!("{}@quota.test", Uuid::new_v4()), None);
        let user_id = repos.users.create(&user).await.expect("user row");
        let tenant_id = TenantId::from_uuid(Uuid::new_v4());
        let inputs = QuotaPolicyInputs {
            repos,
            admin_config: None,
        };
        let usage = UsageCounterService::new(repos.usage_counters.as_ref(), default_admin_config());
        let (tenant, user) = (tenant_id.to_string(), user_id.to_string());

        let (events, _guard) = capture_notify();

        // Starter allows 50 daily messages with a 1.5x burst: 74 still passes.
        usage
            .increment(&tenant, &user, "daily_messages", 74)
            .await
            .expect("counter write");
        let allowed = check_quotas(&inputs, tenant_id, user_id, &QuotaSurface::McpToolCall).await;
        assert!(allowed.is_ok(), "74 of a 75 burst is allowed: {allowed:?}");
        assert_eq!(
            drain(&events),
            Vec::<HashMap<String, String>>::new(),
            "a request under the cap reports nothing"
        );

        usage
            .increment(&tenant, &user, "daily_messages", 1)
            .await
            .expect("counter write");
        let error = check_quotas(&inputs, tenant_id, user_id, &QuotaSurface::McpToolCall)
            .await
            .expect_err("the 75th message breaches the burst");
        assert_eq!(error.code, ErrorCode::QuotaExceeded, "{error:?}");
        let details = error
            .details
            .as_deref()
            .expect("quota errors carry details");
        assert_eq!(details["limit_type"], "daily_messages", "{details}");
        assert_eq!(details["current"], 75, "{details}");
        assert_eq!(details["limit"], 50, "{details}");

        let reported = drain(&events);
        assert_eq!(reported.len(), 1, "one refusal, one notice: {reported:?}");
        let notice = &reported[0];
        for (field, expected) in [
            ("event", "quota.limit_reached".to_owned()),
            ("user_id", user_id.to_string()),
            ("tenant_id", tenant_id.to_string()),
            ("limit_type", "daily_messages".to_owned()),
            ("current", "75".to_owned()),
            ("limit", "50".to_owned()),
            ("tier", "starter".to_owned()),
            ("surface", "mcp".to_owned()),
        ] {
            assert_eq!(
                notice.get(field),
                Some(&expected),
                "the notice carries {field}: {notice:?}"
            );
        }
    }

    #[tokio::test]
    async fn only_the_daily_cap_refuses_tool_calls() {
        let db = create_test_db().await.expect("test database");
        let repos = db.repositories();
        let tenant_id = TenantId::from_uuid(Uuid::new_v4());
        let tenant = tenant_id.to_string();
        let usage = UsageCounterService::new(repos.usage_counters.as_ref(), default_admin_config());
        let open: &dyn AdminConfigLookup = &BillingOpen;

        let (events, _guard) = capture_notify();
        // No tier caps tool calls by the week: a week spent at the daily cap
        // every day passes, and only the daily burst (1.5 x the daily cap:
        // Starter 37, every paid tier 3000) refuses, once the day's count
        // reaches it. The free plan's cap holds only once billing is open.
        let refused = Some("daily_tool_calls");
        for (tier, billing_open, daily, weekly, refused_on) in [
            (UserTier::Starter, true, 36, 175, None),
            (UserTier::Starter, true, 37, 175, refused),
            (UserTier::Starter, false, 2_000, 14_000, None),
            (UserTier::Starter, false, 3_000, 14_000, refused),
            (UserTier::AthletePlus, true, 2_000, 14_000, None),
            (UserTier::Professional, true, 2_000, 14_000, None),
            (UserTier::Professional, true, 3_000, 14_000, refused),
            (UserTier::Enterprise, true, 3_000, 21_000, None),
        ] {
            let inputs = QuotaPolicyInputs {
                repos,
                admin_config: billing_open.then_some(open),
            };
            let mut athlete = create_test_user(&format!("{}@quota.test", Uuid::new_v4()), None);
            athlete.tier = tier.clone();
            let user_id = repos.users.create(&athlete).await.expect("user row");
            let user = user_id.to_string();
            for (counter, count) in [("daily_tool_calls", daily), ("weekly_tool_calls", weekly)] {
                usage
                    .increment(&tenant, &user, counter, count)
                    .await
                    .expect("counter write");
            }

            let outcome =
                check_quotas(&inputs, tenant_id, user_id, &QuotaSurface::McpToolCall).await;
            let reported = drain(&events);
            if let Some(counter) = refused_on {
                let error = outcome.expect_err("a capped tier is refused");
                let details = error.details.as_deref().expect("quota details");
                assert_eq!(details["limit_type"], counter, "{tier:?}: {details}");
                assert_eq!(reported.len(), 1, "{tier:?}: {reported:?}");
                assert_eq!(
                    reported[0].get("limit_type").map(String::as_str),
                    Some(counter),
                    "{tier:?}: the notice names the counter that refused"
                );
            } else {
                assert!(
                    outcome.is_ok(),
                    "{tier:?} at {daily} calls today and {weekly} this week is under its daily burst and has no weekly cap: {outcome:?}"
                );
                assert!(reported.is_empty(), "{tier:?}: {reported:?}");
            }
        }
    }

    /// A chat turn that draws on the tool allowance is refused at the daily
    /// tool burst a direct call is refused at; one that does not (a platform
    /// turn, an emergency) is not (carnet#1062).
    #[tokio::test]
    async fn a_chat_turn_drawing_tool_calls_is_refused_at_the_tool_cap() {
        let db = create_test_db().await.expect("test database");
        let repos = db.repositories();
        let tenant_id = TenantId::from_uuid(Uuid::new_v4());
        let open: &dyn AdminConfigLookup = &BillingOpen;
        let inputs = QuotaPolicyInputs {
            repos,
            admin_config: Some(open),
        };
        let athlete = create_test_user(&format!("{}@quota.test", Uuid::new_v4()), None);
        let user_id = repos.users.create(&athlete).await.expect("user row");
        let usage = UsageCounterService::new(repos.usage_counters.as_ref(), default_admin_config());
        let turn = |draws_tool_calls| {
            QuotaSurface::ChatTurn(PreChatScope {
                draws_tool_calls,
                ..PreChatScope::default()
            })
        };

        // Starter allows 25 daily tool calls with a 1.5x burst: 36 passes.
        usage
            .increment(
                &tenant_id.to_string(),
                &user_id.to_string(),
                "daily_tool_calls",
                36,
            )
            .await
            .expect("counter write");
        let under = check_quotas(&inputs, tenant_id, user_id, &turn(true)).await;
        assert!(under.is_ok(), "bug: 36 of a 37 burst is allowed: {under:?}");

        usage
            .increment(
                &tenant_id.to_string(),
                &user_id.to_string(),
                "daily_tool_calls",
                1,
            )
            .await
            .expect("counter write");
        let error = check_quotas(&inputs, tenant_id, user_id, &turn(true))
            .await
            .expect_err("bug: the 37th call breaches the daily tool burst for a chat turn");
        let details = error
            .details
            .as_deref()
            .expect("quota errors carry details");
        assert_eq!(
            details["limit_type"], "daily_tool_calls",
            "bug: the turn is refused on the tool allowance: {details}"
        );
        let spared = check_quotas(&inputs, tenant_id, user_id, &turn(false)).await;
        assert!(
            spared.is_ok(),
            "bug: a turn that spends no tool call is not held to the tool cap: {spared:?}"
        );
    }

    /// The warning names the counter it is about, burst before warning and
    /// weekly before daily, so the log can say which limit an athlete is near
    /// (carnet#1630).
    #[test]
    fn the_selected_warning_names_its_counter() {
        let near = |warning: bool, burst_zone: bool| LimitCheckResult {
            warning,
            burst_zone,
            ..check(true, 400_000, 500_000)
        };
        let quiet = near(false, false);
        assert_eq!(
            select_usage_warning(Some(&quiet), &near(true, false), &quiet).map(|(name, _)| name),
            Some("daily_tokens"),
            "the daily token counter past its warning threshold"
        );
        assert_eq!(
            select_usage_warning(
                Some(&near(true, false)),
                &near(true, false),
                &near(false, true)
            )
            .map(|(name, _)| name),
            Some("weekly_tokens"),
            "a burst outranks a warning, whatever the order"
        );
        assert_eq!(
            select_usage_warning(Some(&quiet), &quiet, &quiet).map(|(name, _)| name),
            None,
            "no counter near its limit, no warning"
        );
        assert_eq!(
            select_usage_warning(None, &near(true, false), &quiet).map(|(name, _)| name),
            Some("daily_tokens"),
            "with the message counter unread, a token warning still surfaces"
        );
    }

    /// A warning is logged with who, which counter, its numbers and level.
    #[test]
    fn a_warning_is_logged_with_its_counter_and_numbers() {
        let (events, _guard) = capture_target(usage_log::TARGET);
        let user_id = Uuid::new_v4();
        let warned = LimitCheckResult {
            warning: true,
            ..check(true, 400_447, 500_000)
        };
        report_warning(
            TenantId::generate(),
            user_id,
            &QuotaSurface::McpToolCall,
            "daily_tokens",
            &warned,
        );
        let lines = drain(&events);
        assert_eq!(lines.len(), 1, "one line per warning: {lines:?}");
        let line = &lines[0];
        assert_eq!(line.get("user_id"), Some(&user_id.to_string()));
        assert_eq!(
            line.get("limit_type").map(String::as_str),
            Some("daily_tokens")
        );
        assert_eq!(line.get("current").map(String::as_str), Some("400447"));
        assert_eq!(line.get("limit").map(String::as_str), Some("500000"));
        assert_eq!(line.get("level").map(String::as_str), Some("approaching"));
    }
}

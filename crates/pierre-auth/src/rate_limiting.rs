// ABOUTME: Request budgets for JWT, cookie, channel-link, API-key and A2A-client callers, plus the OAuth2 IP limiter
// ABOUTME: One RequestBudget per authenticated request: the gate reads it, the X-RateLimit-* headers render it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Request budgets
//!
//! What an authenticated principal may still spend. A user (JWT, cookie,
//! channel link) has a monthly request budget, counted from the first instant
//! of the UTC month: an admin's per-user override when one is set, else its
//! tier's limit. An API key, and an A2A client acting on a client-credentials
//! token, each have their own row's `rate_limit_requests` over a sliding
//! `rate_limit_window_seconds`. Every calculator answers with one
//! [`RequestBudget`], which authentication gates on and reports as the
//! `X-RateLimit-*` response headers, and takes `now` so a caller and its tests
//! agree on the instant the window is measured from.

use dravr_tronc::dates::{Elapsed, Timestamp};
use serde::Serialize;

use crate::api_keys::{ApiKey, ApiKeyTier};
use crate::config::rate_limit::RateLimitConfig;
use pierre_core::constants::oauth_rate_limiting::{
    DOCUMENT_FETCHES_PER_HOST, INVITE_PREVIEW_ATTEMPTS, KNOWN_DEVICE_FAILURES,
    KNOWN_HOST_DOCUMENT_FETCHES, SIGNUP_CODE_ATTEMPTS, STRANGER_DOCUMENT_FETCHES,
    STRANGER_DOCUMENT_FETCHES_IN_ALL,
};
use pierre_core::errors::AppResult;
use pierre_core::models::{A2AClient, JwtMonthlyUsage, JwtUsage, User, WindowUsage};
use pierre_database::repositories::analytics::next_utc_month_start;
use pierre_database::repositories::UsageRepository;
use uuid::Uuid;

/// What a principal may still spend in its current rate-limit window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestBudget {
    /// No ceiling (an Enterprise user or key): no `X-RateLimit-*` is sent.
    Unlimited,
    /// `limit` requests per window.
    Metered {
        /// Requests the window admits
        limit: u32,
        /// Requests counted in the window before this one
        used: u32,
        /// When the window frees capacity again
        resets_at: Timestamp,
    },
}

impl RequestBudget {
    /// Whether this request is refused: the window has already admitted
    /// `limit` requests.
    #[must_use]
    pub const fn is_exceeded(&self) -> bool {
        match self {
            Self::Unlimited => false,
            Self::Metered { limit, used, .. } => *used >= *limit,
        }
    }

    /// What is left once this request is counted, never below zero; `None`
    /// for an unlimited budget.
    ///
    /// `used` is the count before this request, so a request that is
    /// admitted leaves `limit - used - 1`, and a refused one leaves 0.
    #[must_use]
    pub const fn remaining_after_this_request(&self) -> Option<u32> {
        match self {
            Self::Unlimited => None,
            Self::Metered { limit, used, .. } => Some(limit.saturating_sub(used.saturating_add(1))),
        }
    }
}

impl RequestBudget {
    /// The tighter of two budgets that both admit a request: the one with
    /// less left once it is counted, an unlimited budget being the looser.
    /// What the `X-RateLimit-*` headers report when two budgets apply.
    #[must_use]
    pub const fn tighter(self, other: Self) -> Self {
        match (
            self.remaining_after_this_request(),
            other.remaining_after_this_request(),
        ) {
            (None, _) => other,
            (Some(_), None) => self,
            (Some(own), Some(theirs)) => {
                if theirs < own {
                    other
                } else {
                    self
                }
            }
        }
    }
}

/// A user's monthly request budget, from its month-to-date requests and the
/// admin's override read with them.
///
/// The limit is the override's when one is set, else the tier's
/// ([`MonthlyLimitOverride::resolve`](pierre_core::models::MonthlyLimitOverride::resolve)).
/// With no limit it is [`RequestBudget::Unlimited`]; otherwise it resets at
/// the first instant of the next UTC month.
#[must_use]
pub fn calculate_jwt_rate_limit(
    user: &User,
    usage: JwtMonthlyUsage,
    now: Timestamp,
) -> RequestBudget {
    usage
        .monthly_override
        .resolve(&user.tier)
        .map_or(RequestBudget::Unlimited, |limit| RequestBudget::Metered {
            limit,
            used: usage.used,
            resets_at: next_utc_month_start(now),
        })
}

/// The sliding window a consent grant's `requests_per_hour` is counted over,
/// in hours.
const GRANT_WINDOW_HOURS: i64 = 1;

/// The first instant a consent grant's hourly window covers at `now`: the
/// requests admitted under it after this count against its budget.
#[must_use]
pub fn grant_window_start(now: Timestamp) -> Timestamp {
    now - Elapsed::hours(GRANT_WINDOW_HOURS)
}

/// A consent grant's request budget: `requests_per_hour` over a sliding hour,
/// given the requests `usage` counted inside it (the grant's `jwt_usage`
/// rows), metered by [`sliding_window_budget`].
#[must_use]
pub fn calculate_grant_budget(
    requests_per_hour: u32,
    usage: &WindowUsage,
    now: Timestamp,
) -> RequestBudget {
    sliding_window_budget(
        requests_per_hour,
        Elapsed::hours(GRANT_WINDOW_HOURS),
        usage,
        now,
    )
}

/// Admit one request to propose records under agent-write grant
/// `client_grant_id`, of its `requests_per_hour` over the sliding hour.
///
/// The one meter of both agent-write bindings: the endpoint's (binding A,
/// `endpoint` `http:agent_write`) and an MCP package write child's (binding
/// B, `mcp:propose_health_records`), so an app meets the same budget on
/// either. The request is counted as it is admitted, in one step
/// ([`UsageRepository::admit_grant_request`]), so requests arriving
/// together cannot all take the hour's last one. Returns the hour as it
/// stood before this request: the request was refused, and nothing counted,
/// when that budget [`is_exceeded`](RequestBudget::is_exceeded).
///
/// # Errors
///
/// A database error when the hour cannot be read or the request cannot be
/// counted. Every caller refuses the request on it: a request is never
/// admitted uncounted.
pub async fn admit_agent_write_request(
    usage: &dyn UsageRepository,
    user_id: Uuid,
    client_grant_id: &str,
    endpoint: &str,
    requests_per_hour: u32,
    now: Timestamp,
) -> AppResult<RequestBudget> {
    let request = JwtUsage {
        id: None,
        user_id,
        timestamp: now,
        endpoint: endpoint.to_owned(),
        method: "AGENT_WRITE".to_owned(),
        status_code: 200,
        response_time_ms: None,
        request_size_bytes: None,
        response_size_bytes: None,
        ip_address: None,
        user_agent: None,
        client_grant_id: Some(client_grant_id.to_owned()),
    };
    let window = usage
        .admit_grant_request(&request, requests_per_hour, grant_window_start(now))
        .await?;
    Ok(calculate_grant_budget(requests_per_hour, &window, now))
}

/// The first instant an API key's sliding window covers at `now`: its calls
/// after this count against its `rate_limit_requests`.
#[must_use]
pub fn api_key_window_start(api_key: &ApiKey, now: Timestamp) -> Timestamp {
    now - api_key_window(api_key)
}

/// An API key's budget over its own sliding window.
///
/// An Enterprise key is [`RequestBudget::Unlimited`]; every other key is
/// metered by [`sliding_window_budget`].
#[must_use]
pub fn calculate_api_key_rate_limit(
    api_key: &ApiKey,
    usage: &WindowUsage,
    now: Timestamp,
) -> RequestBudget {
    if api_key.tier == ApiKeyTier::Enterprise {
        return RequestBudget::Unlimited;
    }
    sliding_window_budget(
        api_key.rate_limit_requests,
        api_key_window(api_key),
        usage,
        now,
    )
}

/// The length of an API key's sliding window.
fn api_key_window(api_key: &ApiKey) -> Elapsed {
    Elapsed::seconds(i64::from(api_key.rate_limit_window_seconds))
}

/// The first instant an A2A client's sliding window covers at `now`: its
/// calls after this count against its `rate_limit_requests`.
#[must_use]
pub fn a2a_client_window_start(client: &A2AClient, now: Timestamp) -> Timestamp {
    now - a2a_client_window(client)
}

/// An A2A client's budget on a client-credentials token: its row's
/// `rate_limit_requests` over a sliding `rate_limit_window_seconds`, metered
/// by [`sliding_window_budget`].
///
/// Always metered: a client row carries a limit and no tier that lifts it.
#[must_use]
pub fn calculate_a2a_client_rate_limit(
    client: &A2AClient,
    usage: &WindowUsage,
    now: Timestamp,
) -> RequestBudget {
    sliding_window_budget(
        client.rate_limit_requests,
        a2a_client_window(client),
        usage,
        now,
    )
}

/// When an A2A client's sliding window frees its first slot, given the
/// calls `usage` counted inside it: the reset its budget names.
#[must_use]
pub fn a2a_client_window_resets_at(
    client: &A2AClient,
    usage: &WindowUsage,
    now: Timestamp,
) -> Timestamp {
    window_resets_at(a2a_client_window(client), usage, now)
}

/// The length of an A2A client's sliding window.
fn a2a_client_window(client: &A2AClient) -> Elapsed {
    Elapsed::seconds(i64::from(client.rate_limit_window_seconds))
}

/// `limit` calls per sliding `window`, given the calls `usage` counted inside
/// it, resetting at [`window_resets_at`].
fn sliding_window_budget(
    limit: u32,
    window: Elapsed,
    usage: &WindowUsage,
    now: Timestamp,
) -> RequestBudget {
    RequestBudget::Metered {
        limit,
        used: usage.count,
        resets_at: window_resets_at(window, usage, now),
    }
}

/// When a sliding `window` frees its first slot: when the oldest call in it
/// leaves, at `oldest + window`; an empty window names `now + window`.
///
/// That instant is exact while `used <= limit`; after concurrent requests
/// overshoot the limit, the first freed slot still leaves the window full, so
/// a client retrying on it is refused once more with a fresh retry window.
fn window_resets_at(window: Elapsed, usage: &WindowUsage, now: Timestamp) -> Timestamp {
    usage.oldest.map_or(now + window, |oldest| oldest + window)
}

/// An `OAuth2` endpoint the per-address limiter meters. Each has its own limit
/// and, per client address, its own window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OAuth2Endpoint {
    /// `GET /oauth2/authorize`
    Authorize,
    /// `POST /oauth2/token`
    Token,
    /// `POST /oauth2/token` redeeming a live grant of one user, metered per
    /// user rather than per address
    TokenUser,
    /// `POST /oauth2/register`
    Register,
    /// `POST /oauth2/par`, RFC 9126 pushed authorization requests, metered per
    /// client address at a rate of its own
    Par,
    /// `POST /oauth2/introspect`, RFC 7662 token introspection, metered per
    /// client address in a window of its own at the token endpoint's rate
    Introspect,
    /// A signed-in account re-confirming its password (`change-password`,
    /// account deletion), metered per account rather than per address
    PasswordConfirm,
    /// A refused password sign-in (`POST /oauth2/login`, the messaging link
    /// page, the device approval page), metered per client address
    PasswordLogin,
    /// A refused password sign-in, metered per account named rather than per
    /// address
    PasswordLoginAccount,
    /// A refused password sign-in from a browser that signed in to the
    /// account before, metered per known device instead of in the account
    /// window (carnet#1088)
    PasswordLoginKnownDevice,
    /// A self-serve account sign-up (`POST /api/auth/register`, the messaging
    /// link page's register form), a verification-mail resend or a
    /// confirmation press, metered per client address
    SignUp,
    /// An attempt to redeem a signup code, at registration or from the
    /// pending page, metered per client address (carnet#1128)
    SignupCode,
    /// A read of the public invite card (`GET /api/invites/<code>`), metered
    /// per client address (carnet#1649)
    InvitePreview,
    /// A fetch of a client metadata document from a host that never served a
    /// valid one, metered per client address
    StrangerDocument,
    /// The same fetch, metered for every address together
    StrangerDocumentInAll,
    /// A fetch of a client metadata document from a host that served a valid
    /// one before, metered per client address
    KnownHostDocument,
    /// The same fetch, metered per document host
    DocumentHost,
}

impl OAuth2Endpoint {
    /// The endpoint's name, as its window's cache key spells it
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Authorize => "authorize",
            Self::Token => "token",
            Self::TokenUser => "token_user",
            Self::Register => "register",
            Self::Par => "par",
            Self::Introspect => "introspect",
            Self::PasswordConfirm => "password_confirm",
            Self::PasswordLogin => "password_login",
            Self::PasswordLoginAccount => "password_login_account",
            Self::PasswordLoginKnownDevice => "password_login_known_device",
            Self::SignUp => "sign_up",
            Self::SignupCode => "signup_code",
            Self::InvitePreview => "invite_preview",
            Self::StrangerDocument => "stranger_document",
            Self::StrangerDocumentInAll => "stranger_document_in_all",
            Self::KnownHostDocument => "known_host_document",
            Self::DocumentHost => "document_host",
        }
    }
}

/// `OAuth2`-specific rate limit configuration
#[derive(Debug, Clone)]
pub struct OAuth2RateLimitConfig {
    /// Requests per minute for authorization endpoint
    pub authorize_rpm: u32,
    /// Requests per minute for token endpoint
    pub token_rpm: u32,
    /// Requests per minute for the pushed authorization request endpoint
    pub par_rpm: u32,
    /// Grants one user's tokens may redeem at the token endpoint per window
    pub token_user_rpm: u32,
    /// Requests per minute for registration endpoint
    pub register_rpm: u32,
    /// Password re-confirmations per account per window
    pub password_confirm_rpm: u32,
    /// Refused password sign-ins per client address per window
    pub password_login_rpm: u32,
    /// Refused password sign-ins per account named per window
    pub password_login_account_rpm: u32,
    /// Self-serve sign-ups and verification resends per client address per window
    pub sign_up_rpm: u32,
}

impl OAuth2RateLimitConfig {
    /// Create new `OAuth2` rate limit configuration with defaults
    #[must_use]
    pub const fn new() -> Self {
        use pierre_core::constants::oauth_rate_limiting;
        Self {
            authorize_rpm: oauth_rate_limiting::AUTHORIZE_RPM, // 1 per second
            token_rpm: oauth_rate_limiting::TOKEN_RPM,         // 10 per second
            par_rpm: oauth_rate_limiting::PAR_RPM,             // 5 per second
            token_user_rpm: oauth_rate_limiting::TOKEN_USER_RPM,
            register_rpm: oauth_rate_limiting::REGISTER_RPM, // 1 per 6 seconds
            password_confirm_rpm: oauth_rate_limiting::PASSWORD_CONFIRM_RPM,
            password_login_rpm: oauth_rate_limiting::PASSWORD_LOGIN_RPM,
            password_login_account_rpm: oauth_rate_limiting::PASSWORD_LOGIN_ACCOUNT_RPM,
            sign_up_rpm: oauth_rate_limiting::SIGN_UP_RPM,
        }
    }

    /// Create `OAuth2` rate limit configuration from `RateLimitConfig`
    #[must_use]
    pub const fn from_rate_limit_config(config: &RateLimitConfig) -> Self {
        Self {
            authorize_rpm: config.oauth_authorize_rpm,
            token_rpm: config.oauth_token_rpm,
            par_rpm: config.oauth_par_rpm,
            token_user_rpm: config.oauth_token_user_rpm,
            register_rpm: config.oauth_register_rpm,
            password_confirm_rpm: config.password_confirm_rpm,
            password_login_rpm: config.password_login_rpm,
            password_login_account_rpm: config.password_login_account_rpm,
            sign_up_rpm: config.sign_up_rpm,
        }
    }

    /// Requests `endpoint` admits per window
    #[must_use]
    pub const fn get_limit(&self, endpoint: OAuth2Endpoint) -> u32 {
        match endpoint {
            OAuth2Endpoint::Authorize => self.authorize_rpm,
            OAuth2Endpoint::Token | OAuth2Endpoint::Introspect => self.token_rpm,
            OAuth2Endpoint::Par => self.par_rpm,
            OAuth2Endpoint::TokenUser => self.token_user_rpm,
            OAuth2Endpoint::Register => self.register_rpm,
            OAuth2Endpoint::PasswordConfirm => self.password_confirm_rpm,
            OAuth2Endpoint::PasswordLogin => self.password_login_rpm,
            OAuth2Endpoint::PasswordLoginAccount => self.password_login_account_rpm,
            OAuth2Endpoint::PasswordLoginKnownDevice => KNOWN_DEVICE_FAILURES,
            OAuth2Endpoint::SignUp => self.sign_up_rpm,
            OAuth2Endpoint::SignupCode => SIGNUP_CODE_ATTEMPTS,
            OAuth2Endpoint::InvitePreview => INVITE_PREVIEW_ATTEMPTS,
            OAuth2Endpoint::StrangerDocument => STRANGER_DOCUMENT_FETCHES,
            OAuth2Endpoint::StrangerDocumentInAll => STRANGER_DOCUMENT_FETCHES_IN_ALL,
            OAuth2Endpoint::KnownHostDocument => KNOWN_HOST_DOCUMENT_FETCHES,
            OAuth2Endpoint::DocumentHost => DOCUMENT_FETCHES_PER_HOST,
        }
    }
}

impl Default for OAuth2RateLimitConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// `OAuth2` rate limit status including retry information
#[derive(Debug, Clone, Serialize)]
pub struct OAuth2RateLimitStatus {
    /// Whether the request is rate limited
    pub is_limited: bool,
    /// Maximum requests allowed per minute
    pub limit: u32,
    /// Remaining requests in the current minute
    pub remaining: u32,
    /// When the rate limit resets (Unix timestamp)
    pub reset_at: i64,
    /// Seconds until rate limit resets (for Retry-After header)
    pub retry_after_seconds: Option<u32>,
}

impl OAuth2RateLimitStatus {
    /// Calculate retry-after seconds from reset timestamp.
    ///
    /// Floored at one second: `reset_at` is truncated to whole seconds, so in
    /// the window's last partial second the difference reads 0, and a refusal
    /// still in force must never advertise "retry now".
    #[must_use]
    pub fn with_retry_after(mut self) -> Self {
        if self.is_limited {
            let now = Timestamp::now().epoch_seconds();
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            // Safe: retry_after is always positive (max(1)) and bounded by the limiter's window
            let retry_after = ((self.reset_at - now).max(1)) as u32;
            self.retry_after_seconds = Some(retry_after);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(count: u32, oldest: Option<Timestamp>) -> WindowUsage {
        WindowUsage { count, oldest }
    }

    #[test]
    fn a_grant_budget_meters_its_hour_and_resets_as_its_oldest_call_leaves() {
        let now = Timestamp::now();
        let oldest = now - Elapsed::minutes(10);
        let budget = calculate_grant_budget(30, &usage(29, Some(oldest)), now);
        assert!(
            !budget.is_exceeded(),
            "bug: the last call of the hour was refused"
        );
        assert_eq!(
            budget.remaining_after_this_request(),
            Some(0),
            "bug: the last call of the hour reports calls left"
        );
        let spent = calculate_grant_budget(30, &usage(30, Some(oldest)), now);
        assert!(spent.is_exceeded(), "bug: a spent hour admitted a call");
        assert_eq!(
            spent,
            RequestBudget::Metered {
                limit: 30,
                used: 30,
                resets_at: oldest + Elapsed::hours(1),
            },
            "bug: a spent hour does not reset as its oldest call leaves"
        );
        assert_eq!(
            grant_window_start(now),
            now - Elapsed::hours(1),
            "bug: the grant's window is not the last hour"
        );
    }

    #[test]
    fn a_push_is_metered_at_its_own_rate() {
        let limits = OAuth2RateLimitConfig::from_rate_limit_config(&RateLimitConfig {
            oauth_token_rpm: 7,
            oauth_par_rpm: 3,
            ..RateLimitConfig::default()
        });
        assert_eq!(
            limits.get_limit(OAuth2Endpoint::Par),
            3,
            "bug: the push endpoint does not read its own setting"
        );
        assert_eq!(
            limits.get_limit(OAuth2Endpoint::Token),
            7,
            "bug: the push setting changed the token endpoint's rate"
        );
    }

    #[test]
    fn the_tighter_budget_is_the_one_with_less_left() {
        let now = Timestamp::now();
        let monthly = RequestBudget::Metered {
            limit: 1_000,
            used: 10,
            resets_at: now,
        };
        let hourly = calculate_grant_budget(30, &usage(5, None), now);
        assert_eq!(
            monthly.tighter(hourly),
            hourly,
            "bug: the looser budget was reported"
        );
        assert_eq!(
            hourly.tighter(monthly),
            hourly,
            "bug: the looser budget was reported"
        );
        assert_eq!(
            RequestBudget::Unlimited.tighter(hourly),
            hourly,
            "bug: an unlimited budget read as the tighter"
        );
        assert_eq!(
            hourly.tighter(RequestBudget::Unlimited),
            hourly,
            "bug: an unlimited budget read as the tighter"
        );
    }
}

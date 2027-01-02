// ABOUTME: Authentication route group — credential login, OAuth callback, hosted sign-in, provider-link webhook
// ABOUTME: Decoupled from pierre-server via AuthRoutesContext; mounted by the composition root
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Auth Routes
//!
//! Hosts every authentication-adjacent REST surface that ships with the
//! platform:
//!
//! - User-lifecycle endpoints (`/api/auth/*`, `/api/user/*`) — registration,
//!   credential login, Firebase SSO, session restore, profile update,
//!   password change, password reset, invitation acceptance, analytics
//!   consent, locale, coaching persona, self-serve account deletion, plus the
//!   first-party `OAuth2` token endpoint at `/oauth/token` (authorization
//!   code + PKCE, refresh).
//! - OAuth callback + provider connect/disconnect endpoints
//!   (`/api/oauth/*`, `/api/providers/*`) — handles fitness provider OAuth
//!   flows (Strava, Garmin, WHOOP, …) including mobile in-app browser
//!   initiation, callback redirect to web/mobile, and explicit sync triggers.
//! - Session-read provider credential-login endpoints
//!   (`/api/providers/sciotte/*`) and the channel-initiated hosted-login UI
//!   (`/providers/signin`, `/providers/signin/{success,error}`; the earlier
//!   `/providers/sciotte/{login,success,error}` paths serve the same pages),
//!   whose link-tokens are minted in-process.
//!
//! Everything is wired through [`AuthRoutesContext`] — a concrete state
//! struct collecting the Arc handles every auth handler needs (auth manager,
//! JWKS, CSRF, repos, config, email + Firebase services, provider registry,
//! tenant OAuth client, optional sync orchestrator, Cache,
//! plus the `provider-sciotte`-gated link-token nonce store). The composition root in `pierre-server` builds the context once
//! from its `ServerContext` and passes it as Axum state.
//!
//! The context-struct pattern (rather than a 13-method `AuthRoutesCtx`
//! trait) matches the precedent set by [`pierre_routes_identity::oauth2`]
//! (`OAuth2Context`) and `pierre_routes_admin::AdminApiContext` — fields
//! pulled from disparate optional crates (Firebase, Resend, the session-read satellite) where
//! growing the trait would force `pierre-runtime-context` to depend on the
//! union of all of them.

#![warn(missing_docs)]

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use axum::{
    routing::{delete, get, post, put},
    Router,
};

use dravr_barrage::store::ActivityRecordStore;
use pierre_auth::admin::jwks::JwksManager;
use pierre_auth::auth::AuthManager;
use pierre_auth::firebase::FirebaseAuth;
use pierre_auth::human_check::HumanCheck;
use pierre_auth::oauth2_server::rate_limiting::OAuth2RateLimiter;
use pierre_auth::security::csrf::CsrfTokenManager;
use pierre_cache::Cache;
use pierre_config::environment::ServerConfig;
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_database::RepositoryRegistry;
use pierre_email::ResendEmailService;
use pierre_groups::GroupService;
#[cfg(feature = "provider-sciotte")]
use pierre_middleware::provider_link_token::NonceStore;
use pierre_middleware::McpAuthMiddleware;
use pierre_providers::ProviderRegistry;
use pierre_runtime_context::{AdminConfigLookup, DataContext};
use pierre_services::originals_bundle::OriginalsBundleService;
use pierre_services::passkey_enrolment::PasskeyEnrolment;
use pierre_services::signup_domains::SignupDomains;
#[cfg(feature = "health-sync")]
use pierre_services::sync_failure_notice::SyncFailureNotices;
use tokio_util::task::TaskTracker;

mod account_deletion;
mod agent_consent_prompt;
#[cfg(feature = "provider-sciotte")]
mod browser_signin;
mod card_backend;
/// Where a provider card's history stands.
mod card_history;
mod card_seats;
pub mod chat_return;
/// The roster probe an Intervals.icu key link owes, queued to run in a request
/// of its own (carnet#1920).
pub mod coach_access_probe;
/// The `provider.connect_failed` event every sign-in path reports through.
mod connect_failure;
/// What a provider connect owes after it answers, queued to run in a request
/// of its own (carnet#1352).
pub mod connect_follow_up;
#[cfg(feature = "provider-sciotte")]
mod connect_hosted;
#[cfg(feature = "provider-sciotte")]
mod connect_hosted_import;
#[cfg(feature = "provider-sciotte")]
mod connect_hosted_intervals;
#[cfg(feature = "provider-sciotte")]
mod connect_hosted_templates;
#[cfg(feature = "provider-sciotte")]
mod connect_session;
/// The athlete's statutory data access requests and their letters.
mod data_access_requests;
mod data_export;
mod dead_grant;
mod email_verification;
mod first_sync;
/// The self-service password reset: one answer for every address, the work done after it
mod forgot_password;
/// The health backfill a provider connect starts.
#[cfg(feature = "health-sync")]
mod health_backfill;
#[cfg(feature = "provider-sciotte")]
mod hosted_page;
mod import_tombstones;
mod intervals_icu;
mod invitation;
mod invite_preview;
/// `POST /api/user/legal-acceptance`: the app's accept screen (carnet#1081)
mod legal_acceptance;
mod login;
mod oauth;
/// The provider OAuth callback, and one held until its account signs in.
mod oauth_callback;
/// What a provider's OAuth callback starts once its grant is stored.
mod oauth_connect;
/// What an OAuth start carries, and the notice precondition it passes
mod oauth_start;
mod originals_export;
/// Whose browser goes on with a connect, and the sign-in that proves it (carnet#2197).
pub mod owner_proof;
/// The athlete's passkeys: list, emailed enrolment link, cancel, removal (carnet#1849)
mod passkeys;
mod password_attempts;
mod pending_session;
mod provider_ai_consent;
#[cfg(feature = "provider-sciotte")]
mod provider_link_webhook;
/// The public register form: the guards, the account, and one answer whether or not the address had one
mod public_register;
/// The browser an account was registered in, recognized when it confirms the address
mod registering_browser;
mod registration_sign_in;
#[cfg(feature = "provider-sciotte")]
mod sciotte;
#[cfg(feature = "provider-sciotte")]
mod sciotte_caller;
#[cfg(feature = "provider-sciotte")]
mod sciotte_cancel;
#[cfg(feature = "provider-sciotte")]
mod sciotte_hosted;
#[cfg(feature = "provider-sciotte")]
mod sciotte_hosted_templates;
#[cfg(feature = "provider-sciotte")]
mod sciotte_installer;
#[cfg(feature = "provider-sciotte")]
mod sciotte_login_answer;
#[cfg(feature = "provider-sciotte")]
mod sciotte_login_step;
#[cfg(feature = "provider-sciotte")]
mod sciotte_prefetch;
#[cfg(feature = "provider-sciotte")]
mod sciotte_rejection;
#[cfg(feature = "provider-sciotte")]
mod sciotte_session_reuse;
#[cfg(feature = "provider-sciotte")]
mod sciotte_step_hold;
#[cfg(feature = "provider-sciotte")]
mod sciotte_takeover;
/// The notice precondition a provider sign-in passes
#[cfg(feature = "provider-sciotte")]
mod sciotte_terms;
#[cfg(feature = "provider-sciotte")]
mod sciotte_two_factor;
mod short_link;
#[cfg(feature = "provider-sciotte")]
pub mod sign_in_follow_up;
#[cfg(feature = "provider-sciotte")]
mod sign_in_grant;
#[cfg(feature = "provider-sciotte")]
mod signin_connected;
/// The sign-in extension's store listings and the hosted pages' script for it
#[cfg(feature = "provider-sciotte")]
mod signin_extension;
mod signup_code;
mod signup_guards;
/// The RFC 6749 §5.2 error bodies of the password and refresh-token grant.
mod token_errors;
/// The first-party `OAuth2` token endpoint: the password and refresh grants
mod token_grant;
#[cfg(feature = "provider-sciotte")]
mod trainingpeaks_account;

// Re-exported for the session sign-in error-handling and challenge regression
// tests (`sciotte_login_error_handling_test`, `sciotte_login_challenge_test`):
// the `sciotte` module is private, so
// these pure/near-pure helpers are the testable seam guarding the "no raw
// error to the user" + friendly-copy contract. Doc-hidden — internal-only.
#[cfg(feature = "provider-sciotte")]
#[doc(hidden)]
pub use sciotte::{
    friendly_login_challenge_message, friendly_login_failure_message, report_login_system_failure,
};

// Re-exported for the session sign-in flow-binding and backpressure regression tests
// (`sciotte_flow_binding_test`, `sciotte_backpressure_test`): the `sciotte`
// module is private, and the cache-backed pending-flow registry is the whole of
// the caller-to-parked-browser binding, so these are the seam for asserting
// that a continuation without a live flow of the caller's own is refused, that
// the entry is reachable from any pod sharing the cache, that it is scoped to
// the tenant that parked it, and that a service load-shed answers with a
// retryable 503 instead of an admin alert. Doc-hidden — internal-only.
#[cfg(feature = "provider-sciotte")]
#[doc(hidden)]
pub use sciotte::{
    forget_remote_flow, login_failure_response, remember_remote_flow, remember_remote_flow_for,
    require_remote_flow, CODE_REJECTED_REASON, LOGIN_CHALLENGE_REASON, LOGIN_FLOW_EXPIRED_REASON,
    REMOTE_FLOW_TTL_SECS, SIGN_IN_NOT_REMEMBERED_REASON, SIGN_IN_UNAVAILABLE_REASON,
};

// Re-export the cross-cutting auth DTOs so existing
// `crate::routes::auth::*` paths in pierre-server tests + callers continue
// to compile after the move (`pub use pierre_routes_auth as auth;` in
// `routes/mod.rs`).
pub use pierre_auth::dto::auth::{
    AnalyticsConsentRequest, ChangePasswordRequest, CompleteResetRequest, ConnectionStatus,
    FirebaseLoginRequest, ForgotPasswordRequest, ForgotPasswordResponse, LoginRequest,
    LoginResponse, LogoutRequest, OAuth2ErrorResponse, OAuth2TokenRequest, OAuth2TokenResponse,
    OAuthAuthorizationResponse, ProviderStatus, ProvidersStatusResponse, RegisterRequest,
    RegisterResponse, SessionResponse, UpdateProfileRequest, UpdateProfileResponse, UserInfo,
    UserStatsResponse,
};

pub use first_sync::{FirstSyncHook, FirstSyncSlot, CONNECT_RECENT_DAYS};
pub use pierre_mcp_transport::OAuthCallbackResponse;
use pierre_services::admin_mail::PendingSignupMail;
pub use pierre_services::auth::AuthService;
use pierre_services::auth::SignupSafeguards;
pub use pierre_services::oauth_flow::OAuthService;

/// Shared state for every auth route handler in this crate.
///
/// Collects the Arc handles the handlers need from the composition root's
/// `ServerContext`. The struct is `Clone` (every field is an `Arc` or
/// trivially cloneable) so Axum can pass it as state through the router.
#[derive(Clone)]
pub struct AuthRoutesContext {
    /// JWT auth manager (token mint / parse).
    pub auth_manager: Arc<AuthManager>,
    /// JWKS manager — signing-key source for `auth_manager`.
    pub jwks_manager: Arc<JwksManager>,
    /// Stateless CSRF token manager.
    pub csrf_manager: Arc<CsrfTokenManager>,
    /// Inbound `Authorization` header / cookie auth pipeline.
    pub auth_middleware: Arc<McpAuthMiddleware>,
    /// Repository registry — auth handlers span `AuthRepos` (`users`,
    /// `tenants`, `admin`, `oauth_tokens`) plus a thin slice of
    /// `FitnessRepos` (`provider_connections` is written when an OAuth
    /// callback succeeds), so the full registry is the canonical fit.
    pub repos: Arc<RepositoryRegistry>,
    /// Server config (base URL, frontend URL, security policy, admin TTL).
    pub config: Arc<ServerConfig>,
    /// Data context bundle (database + repos + cache + provider registry)
    /// — handed to `AuthService` and `OAuthService` constructors.
    pub data: DataContext,
    /// Firebase auth service. `None` when Firebase is not configured.
    pub firebase_auth: Option<Arc<FirebaseAuth>>,
    /// Outbound email service (Resend). `None` when not configured.
    pub email_service: Option<Arc<ResendEmailService>>,
    /// Provider registry — descriptor lookups (PKCE capability, OAuth params).
    pub provider_registry: Arc<ProviderRegistry>,
    /// Health-data sync orchestrator (enforme). `None` when health-sync
    /// feature is disabled or orchestrator init failed.
    #[cfg(feature = "health-sync")]
    pub sync_orchestrator: Option<Arc<dravr_enforme::SyncOrchestrator>>,
    /// The one notice a failing provider sync owes the athlete — told when
    /// the backfill after a connect fails, re-armed when it lands.
    #[cfg(feature = "health-sync")]
    pub sync_failure_notices: SyncFailureNotices,
    /// Told once a connect has landed the athlete's first data (carnet#831).
    /// Shared with the composition root, which installs the hook after its
    /// own `Arc` exists; empty until then.
    pub first_sync: FirstSyncSlot,
    /// Shared cache handle — used by the session-read prefetch path.
    pub cache: Arc<Cache>,
    /// The context's one activity record store, which live reads and archive
    /// imports write: the athlete's export reads their records from it.
    pub activity_records: Arc<dyn ActivityRecordStore>,
    /// Builds and hands out the athlete's originals bundle; `None` where no
    /// blob store is placed, and the bundle routes answer unavailable.
    pub originals_bundles: Option<Arc<OriginalsBundleService>>,
    /// The hot-reloadable string catalogue — shared with every surface that
    /// renders server-side text; resolves each provider's description in the
    /// reader's locale.
    pub messaging_strings: Arc<MessagingStringsRegistry>,
    /// The `OAuth2` endpoint limiter, shared with `/oauth2/*`; meters each
    /// account's password re-confirmations (`change-password`, account
    /// deletion) in a window of its own.
    pub rate_limiter: Arc<OAuth2RateLimiter>,
    /// The bot check the public register form passes (carnet#1063); `None`
    /// when Turnstile's keys are not configured.
    pub human_check: Option<Arc<dyn HumanCheck>>,
    /// The check on the domain of an address typed at sign-up (carnet#2224);
    /// `None` on a local stack, which signs up `example.com` accounts.
    pub mail_domains: Option<SignupDomains>,
    /// Tracks what a route leaves running after it answered, so a shutdown
    /// waits for it: the mails a sign-up or a password reset sends, whose
    /// time says whether the address has an account.
    pub background: TaskTracker,
    /// Joins an account a coach's signup code approved to the coach's group
    /// (carnet#1128); `None` in a build without group coaching, where no
    /// coach code can have been minted.
    pub group_service: Option<Arc<GroupService>>,
    /// Admin-token JWT signing secret — also used to verify the hosted
    /// sign-in link-token.
    pub admin_jwt_secret: Arc<str>,
    /// Passkey enrolment by emailed link (carnet#1849); `None` where
    /// passkeys are off, and the passkey routes answer unavailable.
    pub passkeys: Option<Arc<PasskeyEnrolment>>,
    /// The import sources this server offers an athlete (carnet#1218): the
    /// keys `GET /api/imports` lists, empty when imports do not run here.
    /// Non-empty, the connect picker offers the hosted import page and the
    /// page opens on it; each provider card names its own offered source.
    pub offered_archive_sources: Vec<&'static str>,
    /// The registered tools that read their caller's own data alone
    /// (`pierre_tool_runtime::read_subject::may_read_others` false for each):
    /// a legacy A2A tool task whose tool is one of them, naming no person,
    /// is the exporter's own (carnet#1511 design §6.2). A tool not listed,
    /// one no longer registered included, may have read someone else.
    pub own_data_tools: Arc<BTreeSet<String>>,
    /// Single-use nonce store for hosted-login link-token jti claims.
    #[cfg(feature = "provider-sciotte")]
    pub nonce_store: Arc<NonceStore<Cache>>,
    /// Queues the check that follows a sign-in the provider refused
    /// (carnet#1837): a Cloud Tasks task where turns run on Cloud Tasks, a
    /// timer in the process elsewhere. `None` queues nothing; the refusal is
    /// still logged and counted.
    #[cfg(feature = "provider-sciotte")]
    pub sign_in_follow_ups: Option<Arc<dyn sign_in_follow_up::SignInFollowUps>>,
    /// Queues what a provider connect owes after it answers — the backfill or
    /// first read, the coach's first post, the history walk (carnet#1352): a
    /// Cloud Tasks delivery where turns run on Cloud Tasks, a task in the
    /// process elsewhere.
    pub connect_follow_ups: Arc<dyn connect_follow_up::ConnectFollowUps>,
    /// Queues the roster probe an Intervals.icu key link owes (carnet#1920):
    /// a Cloud Tasks delivery where turns run on Cloud Tasks, a task in the
    /// process elsewhere and wherever the queue refuses it.
    pub coach_access_probes: Arc<dyn coach_access_probe::CoachAccessProbes>,
    /// Opens the tenant's bot in a chat's app, for the hosted success page's
    /// way back to the chat (carnet#2061). `None` where messaging is compiled
    /// out, and the page offers no button.
    pub chat_return: Option<Arc<dyn chat_return::ChatReturn>>,
    /// The runtime admin configuration, which an alpha invitation reads its
    /// cohort's default end date from when it is redeemed (carnet#2026);
    /// `None` takes the compiled default, as a server without the service
    /// does.
    pub admin_config: Option<Arc<dyn AdminConfigLookup>>,
}

impl fmt::Debug for AuthRoutesContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("AuthRoutesContext");
        debug.field("auth_manager", &self.auth_manager);
        debug.field("jwks_manager", &self.jwks_manager);
        debug.field("csrf_manager", &self.csrf_manager);
        debug.field("auth_middleware", &self.auth_middleware);
        debug.field("repos", &self.repos);
        debug.field("config", &self.config);
        debug.field("data", &self.data);
        debug.field("firebase_auth", &self.firebase_auth);
        debug.field("email_service", &self.email_service);
        debug.field("provider_registry", &self.provider_registry);
        #[cfg(feature = "health-sync")]
        debug.field("sync_orchestrator", &self.sync_orchestrator);
        #[cfg(feature = "health-sync")]
        debug.field("sync_failure_notices", &self.sync_failure_notices);
        debug.field("cache", &self.cache);
        debug.field("activity_records", &"ActivityRecordStore");
        debug.field("originals_bundles", &self.originals_bundles);
        debug.field("messaging_strings", &self.messaging_strings);
        debug.field("rate_limiter", &self.rate_limiter);
        debug.field("human_check", &self.human_check.is_some());
        debug.field("mail_domains", &self.mail_domains);
        debug.field("group_service", &self.group_service);
        debug.field("admin_jwt_secret", &"[REDACTED]");
        debug.field("passkeys", &self.passkeys);
        debug.field("offered_archive_sources", &self.offered_archive_sources);
        debug.field("own_data_tools", &self.own_data_tools.len());
        #[cfg(feature = "provider-sciotte")]
        debug.field("nonce_store", &self.nonce_store);
        #[cfg(feature = "provider-sciotte")]
        debug.field("sign_in_follow_ups", &self.sign_in_follow_ups);
        debug.field("connect_follow_ups", &self.connect_follow_ups);
        debug.field("coach_access_probes", &self.coach_access_probes);
        debug.field("chat_return", &self.chat_return);
        debug.field("admin_config", &self.admin_config.is_some());
        debug.finish_non_exhaustive()
    }
}

impl AuthRoutesContext {
    /// Whether this server imports an athlete's own history at all.
    #[must_use]
    pub fn archive_imports_offered(&self) -> bool {
        !self.offered_archive_sources.is_empty()
    }

    /// The account service for a route that may create an account: an
    /// account it leaves waiting for approval is also emailed to the
    /// admins when outbound email is configured (carnet#1056).
    #[must_use]
    pub fn account_service(&self) -> AuthService {
        AuthService::new(
            self.auth_manager.clone(),
            self.jwks_manager.clone(),
            self.config.clone(),
            self.data.clone(),
        )
        .with_pending_signup_mail(self.email_service.as_ref().map(|email| {
            PendingSignupMail::new(Arc::clone(email), self.config.frontend_url.as_deref())
        }))
        .with_admin_config(self.admin_config.clone())
        .with_signup_safeguards(self.signup_safeguards())
    }

    /// What this server checks a stranger's sign-up with.
    pub(crate) fn signup_safeguards(&self) -> SignupSafeguards {
        SignupSafeguards {
            human_check: self.human_check.clone(),
            mail_domains: self.mail_domains.clone(),
        }
    }
}

/// Authentication route group entry point.
///
/// Builds the Axum router covering every endpoint documented in the
/// crate-level summary above. `Router<()>` is returned with the
/// [`AuthRoutesContext`] already installed as state so the composition root
/// can merge it directly into the main application router.
#[derive(Debug)]
pub struct AuthRoutes;

impl AuthRoutes {
    /// Create all authentication routes (Axum).
    pub fn routes(context: AuthRoutesContext) -> Router {
        let router = Router::new()
            .route(
                "/api/auth/register",
                post(public_register::handle_public_register),
            )
            // What the register form needs before it is shown: whether
            // sign-up is open, and the bot check's site key.
            .route(
                "/api/auth/signup-config",
                get(signup_guards::handle_signup_config),
            )
            // GET is a link followed (by a person or a mail scanner) and only
            // forwards to the confirmation page; POST is that page's button,
            // the one request that claims the token.
            .route(
                "/api/auth/verify-email",
                get(email_verification::handle_verify_email_link)
                    .post(email_verification::handle_confirm_email),
            )
            .route(
                "/api/auth/resend-verification",
                post(email_verification::handle_resend_verification),
            )
            .route("/api/auth/firebase", post(login::handle_firebase_login))
            .route("/api/auth/logout", post(login::handle_logout))
            .route("/api/auth/session", get(login::handle_session))
            .route("/api/user/profile", put(login::handle_update_profile))
            .route(
                "/api/user/change-password",
                put(login::handle_change_password),
            )
            .route("/api/user/passkeys", get(passkeys::handle_list))
            .route(
                "/api/user/passkeys/enrolment",
                post(passkeys::handle_request_enrolment),
            )
            .route("/api/user/passkeys/{id}", delete(passkeys::handle_cancel))
            .route(
                "/api/user/passkeys/{id}/removal/options",
                post(passkeys::handle_removal_options),
            )
            .route(
                "/api/user/passkeys/{id}/removal",
                post(passkeys::handle_removal),
            )
            .route(
                "/api/auth/forgot-password",
                post(forgot_password::handle_forgot_password),
            )
            .route(
                "/api/auth/complete-reset",
                post(login::handle_complete_reset),
            )
            // An invitee chooses their password; the single-use token from the
            // mailed link is the authorization.
            .route(
                "/api/auth/accept-invitation",
                post(invitation::handle_accept_invitation),
            )
            .route("/api/user/stats", get(login::handle_user_stats))
            .route(
                "/api/user/analytics-consent",
                put(login::handle_analytics_consent),
            )
            // Self-serve account deletion: preview what it asks for and what
            // blocks it, then delete with the confirmation.
            .route(
                "/api/user/account-deletion",
                get(account_deletion::handle_account_deletion_preview)
                    .post(account_deletion::handle_delete_account),
            )
            // The explicit clear of what a deleted account left on an
            // identity this account now holds; a Pending account reaches it.
            .route(
                "/api/user/import-tombstones/clear",
                post(import_tombstones::handle_clear_import_tombstone),
            )
            // A Pending account enters a signup code from the waiting screen
            // (carnet#1128); reached without the status gate, like the clear.
            .route(
                "/api/user/signup-code/redeem",
                post(signup_code::handle_redeem_signup_code),
            )
            // The app's accept screen of the Terms, the Privacy Policy and the
            // 16+ confirmation (carnet#1081); a Pending account reaches it,
            // verified without the status gate like the two above.
            .route(
                "/api/user/legal-acceptance",
                post(legal_acceptance::handle_accept_legal),
            )
            // The group invite a link carried, held right after a sign-in for
            // an account Pending or active (carnet#1648).
            .route(
                "/api/user/group-invite",
                put(signup_code::handle_hold_group_invite)
                    .get(signup_code::handle_get_held_group_invite),
            )
            // The card a group invite link shows before any form: public,
            // metered per address, signed in or out (carnet#1649).
            .route(
                "/api/invites/{code}",
                get(invite_preview::handle_invite_preview),
            )
            // The athlete's own data as one downloadable JSON file (Law 25 s.27).
            .route("/api/user/export", get(data_export::handle_user_export))
            // The bytes it leaves out, built on request into one bundle it names.
            .route(
                "/api/user/export/originals",
                get(originals_export::handle_latest_bundle)
                    .post(originals_export::handle_request_bundle),
            )
            .route(
                "/api/user/export/originals/{id}",
                get(originals_export::handle_bundle_status),
            )
            .route(
                "/api/user/export/originals/{id}/download",
                get(originals_export::handle_bundle_download),
            )
            // The athlete's requests to a company for their data (Quebec P-39.1
            // art. 27, GDPR Art. 15): the letter Dravr writes and the athlete
            // sends, and the legal deadline it runs to.
            .route(
                "/api/user/data-access-requests",
                get(data_access_requests::handle_list).post(data_access_requests::handle_create),
            )
            .route(
                "/api/user/data-access-requests/{id}",
                get(data_access_requests::handle_get).patch(data_access_requests::handle_edit),
            )
            .route(
                "/api/user/data-access-requests/{id}/letter",
                get(data_access_requests::handle_letter),
            )
            .route(
                "/api/user/data-access-requests/{id}/sent",
                post(data_access_requests::handle_sent),
            )
            .route(
                "/api/user/data-access-requests/{id}/extension",
                post(data_access_requests::handle_extension),
            )
            .route(
                "/api/user/data-access-requests/{id}/answered",
                post(data_access_requests::handle_answered),
            )
            .route(
                "/api/user/data-access-requests/{id}/close",
                post(data_access_requests::handle_close),
            )
            .route("/api/user/locale", put(login::handle_update_locale))
            .route("/api/user/theme", put(login::handle_update_theme))
            .route(
                "/api/user/coaching-persona",
                put(login::handle_update_coaching_persona),
            )
            .route(
                "/api/user/coaching-role",
                put(login::handle_update_coaching_role),
            )
            // First-party token endpoint: the apps' authorization-code (PKCE) and refresh grants
            .route("/oauth/token", post(token_grant::handle_oauth2_token))
            .route(
                "/api/oauth/callback/{provider}",
                get(oauth_callback::handle_oauth_callback),
            )
            // A callback landing outside its account's browser is held until
            // that browser signs in (carnet#2197): the login page returns to
            // the first (`first_party::OWNER_CALLBACK_PATH`, written out for
            // the route scan), and the callback goes on, or is given up, at
            // the second.
            .route(
                "/api/oauth/owner/callback",
                get(owner_proof::handle_owner_callback),
            )
            .route(
                "/api/oauth/connect/resume",
                get(oauth_callback::handle_connect_resume)
                    .post(oauth_callback::handle_connect_decline),
            )
            .route("/api/providers", get(oauth::handle_providers_status))
            // OAuth launch — 302s the browser to the provider (requires auth).
            // A popup opened onto this never sits blank, unlike fetching the URL
            // and assigning it client-side.
            .route(
                "/api/oauth/authorize/{provider}",
                get(oauth::handle_oauth_authorize_redirect),
            )
            // Mobile OAuth initiation — returns OAuth URL in JSON (requires auth).
            // Kept for the native app, which hands the URL to an in-app browser
            // rather than navigating a popup.
            .route(
                "/api/oauth/mobile/init/{provider}",
                get(oauth::handle_mobile_oauth_init),
            )
            // Disconnect a provider (requires auth)
            .route(
                "/api/oauth/providers/{provider}/disconnect",
                delete(oauth::handle_disconnect_provider_rest),
            )
            // Read, give or withdraw the consent to AI use of a provider's
            // data or of a consent class (requires auth; carnet#726, J2)
            .route(
                "/api/providers/{provider}/ai-consent",
                get(provider_ai_consent::handle_get_ai_consent)
                    .put(provider_ai_consent::handle_grant_ai_consent)
                    .delete(provider_ai_consent::handle_withdraw_ai_consent),
            )
            // The one-time question letting Dravr's own agent read its
            // memory and the health records (requires auth; carnet#1544)
            .route(
                "/api/consents/agent-prompt",
                get(agent_consent_prompt::handle_get_agent_prompt)
                    .post(agent_consent_prompt::handle_answer_agent_prompt),
            )
            // Give or withdraw the consent to Dravr sending a provider the
            // athlete's data: Garmin's workout transfer (carnet#1390). The
            // provider card's `transfer_consent` reads the answer back.
            .route(
                "/api/providers/{provider}/transfer-consent",
                put(provider_ai_consent::handle_grant_transfer_consent)
                    .delete(provider_ai_consent::handle_withdraw_transfer_consent),
            )
            // Intervals.icu API-key linking (non-OAuth; validates the key live
            // before persisting). Always registered — the handler degrades to a
            // clear error when the provider feature is not compiled in.
            .route(
                "/api/providers/intervals_icu/link-credentials",
                post(intervals_icu::handle_intervals_icu_link),
            )
            .route(
                "/api/providers/intervals_icu/disconnect",
                delete(intervals_icu::handle_intervals_icu_disconnect),
            )
            // Short-link redirect: `<base>/r/{code}` → 303 to the stored target
            // URL. Public (the JWT inside the target is the gate) and ungated so
            // every channel surface can hand out dot-free, WhatsApp-clickable links.
            .route("/r/{code}", get(short_link::handle_short_link_redirect));

        // Session-read provider routes (credential login + session management)
        #[cfg(feature = "provider-sciotte")]
        let router = router
            .route(
                "/api/providers/sciotte/login",
                post(sciotte::handle_sciotte_login),
            )
            // The answer a login gave, for a window whose phone dropped it
            // (carnet#2051): read from what the login filed, nothing started.
            .route(
                "/api/providers/sciotte/login-answer",
                post(sciotte_login_answer::handle_sciotte_login_answer),
            )
            .route(
                "/api/providers/sciotte/select-2fa",
                post(sciotte_two_factor::handle_sciotte_select_2fa),
            )
            .route(
                "/api/providers/sciotte/submit-otp",
                post(sciotte::handle_sciotte_submit_otp),
            )
            // Explicit cancel of the sign-in a closed window left running:
            // the dropped connection never reaches the session-read service.
            .route(
                "/api/providers/sciotte/cancel",
                post(sciotte_cancel::handle_sciotte_cancel),
            )
            // The sign-in run in the athlete's own browser (carnet#1617): how
            // each provider is signed in to, and the session it hands over.
            .route(
                "/api/providers/browser-signin",
                get(browser_signin::handle_browser_signin_catalog),
            )
            .route(
                "/api/providers/browser-signin/{target}",
                post(browser_signin::handle_browser_signin),
            )
            // Under /ws, so the frontend's nginx `location /ws` carries the
            // upgrade (ADR-034).
            .route(
                "/ws/providers/sciotte/takeover",
                get(sciotte_takeover::handle_sciotte_takeover_ws),
            )
            // Channel-initiated hosted credential sign-in pages. Their
            // link-tokens are minted in-process by the messaging pipeline and
            // the backfill notifier; no HTTP route mints one. The paths name no
            // backend: the athlete reads them in the address bar. The first is
            // `provider_link_token::HOSTED_SIGNIN_PATH`, spelled out because
            // scripts/ci/backend-routes.py reads route paths as literals.
            .route(
                "/providers/signin",
                get(sciotte_hosted::handle_sciotte_hosted_login_page),
            )
            .route(
                "/providers/signin/success",
                get(sciotte_hosted::handle_sciotte_hosted_success_page),
            )
            // The hosted sign-in's OAuth fallback, once its sign-in and the
            // sign-in extension failed: a form POST carrying the page's
            // sign-in session (carnet#1617).
            .route(
                "/api/providers/signin/oauth-init",
                post(sciotte_hosted::handle_signin_oauth_start),
            )
            // Is the page's provider connected now? Asked by a hosted page
            // back in the foreground, after an OAuth that finished in another
            // browser (carnet#2061).
            .route(
                "/api/providers/signin/connected",
                post(signin_connected::handle_signin_connected),
            )
            // The login page at the path links were minted with before
            // carnet#1207: messages and short links already sent still carry
            // it, so it keeps opening.
            .route(
                "/providers/sciotte/login",
                get(sciotte_hosted::handle_sciotte_hosted_login_page),
            )
            // Channel-initiated hosted CONNECT picker: a generic, connect-scoped
            // link-token (minted in-process by the messaging pipeline) lands the
            // user on a provider picker that routes to OAuth or the session sign-in flow.
            .route(
                "/providers/connect",
                get(connect_hosted::handle_connect_hosted_page),
            )
            .route(
                "/providers/connect/success",
                get(connect_hosted::handle_connect_hosted_success_page),
            )
            // The picker's Intervals.icu card: an athlete id + API key form,
            // authed by the same connect link-token.
            .route(
                "/providers/connect/intervals_icu",
                get(connect_hosted_intervals::handle_intervals_icu_form_page)
                    .post(connect_hosted_intervals::handle_intervals_icu_form_submit),
            )
            // `provider_link_token::CONNECT_OAUTH_INIT_PATH`, spelled out for
            // scripts/ci/backend-routes.py as the sign-in path above is: the
            // chat-sent start by its link, and the picker's start by a form
            // POST carrying the connect session (carnet#1881).
            .route(
                "/api/providers/connect/oauth-init/{provider}",
                get(connect_hosted::handle_connect_oauth_init),
            )
            .route(
                "/api/providers/connect/oauth-init",
                post(connect_hosted::handle_connect_oauth_start),
            )
            // The picker's "Import your own data": the hosted import page,
            // opened with the same connect link-token. Its script calls the
            // import routes `pierre-server` serves under
            // `/providers/connect/import/{source}` with the narrower import
            // link-token the page mints.
            .route(
                "/providers/connect/import",
                get(connect_hosted_import::handle_connect_import_page),
            );

        router.with_state(context)
    }
}

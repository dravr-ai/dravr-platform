// ABOUTME: Authentication business logic for registration, login, and account management
// ABOUTME: Protocol-agnostic service reusable across REST, MCP, and A2A entry points
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use secrecy::{ExposeSecret, SecretString};
use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use tokio::task;
use tracing::{debug, error, info, warn};

use pierre_auth::admin::jwks::JwksManager;
use pierre_auth::auth::AuthManager;
use pierre_auth::dto::auth::{
    FirebaseLoginRequest, LoginRequest, LoginResponse, RegisterRequest, RegisterResponse,
    RegistrationActivation, UserInfo,
};
use pierre_auth::firebase::FirebaseAuth;
use pierre_auth::oauth2_server::grant_standing::GrantStandings;
use pierre_auth::password::verify_password_at_constant_cost;
use pierre_auth::refresh_rotation::{
    consume_or_revoke_family, generate_refresh_token, refresh_token_lifetime,
};
use pierre_config::environment::ServerConfig;
use pierre_core::constants::{error_messages, limits, tiers};
use pierre_core::error_helpers::{user_state_error, validation_error};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::agents::first_athlete_facing;
use pierre_core::models::{
    normalize_email, LegalAcceptanceSource, LegalAcceptanceSurface, PreApprovedEmail,
    ProductUpdateConsentSource, ProductUpdateEmailFrequency, ProductUpdateSurface,
    SessionRefreshToken, Tenant, TenantId, User, UserStatus,
};
use pierre_runtime_context::DataContext;

use crate::admin_mail::PendingSignupMail;
use crate::admin_settings::get_auto_approval_settings;
use crate::analytics::{analytics, cache_user_email, hash_id};
use crate::import_tombstones::{email_held, pending_email_tombstone};
use crate::legal_acceptance::{check_legal_acceptance, record_signup_legal_answer};
use crate::product_update_contacts::{sync_contact, sync_reader_contact};
use dravr_tronc::dates::Elapsed;

/// Sign-in through an external identity (Firebase, Google) and the account rules both follow
mod federated;

/// The first-party session a redeemed code opens, and its user.login event
mod code_sign_in;
/// An invitation link redeemed into an active account, coach seats included
mod invitation_signup;
/// The admin's bounds on a stranger's sign-up, and activation on a proven address
mod self_signup;
/// Signup codes: register with one, redeem one from the pending page, activate on a proven address
mod signup_code;
pub use signup_code::RedeemedSignupCode;

pub use federated::{FederatedIdentity, ProviderSubject, SignupSource};

// ---------------------------------------------------------------------------
// AuthService — domain logic for user authentication and registration
// ---------------------------------------------------------------------------

/// The refusal a login answers when the credentials it was given do not open
/// the account. It names neither the account nor why: a client reads only the
/// generic "credentials are invalid" an [`ErrorCode::AuthInvalid`] carries.
///
/// [`ErrorCode::AuthInvalid`]: pierre_core::errors::ErrorCode::AuthInvalid
fn invalid_credentials() -> AppError {
    AppError::auth_invalid(format!(
        "Authentication failed: {}",
        error_messages::INVALID_CREDENTIALS
    ))
}

/// What a refresh-token exchange yields: the same response a login gives,
/// plus the successor token the device must hold from now on.
#[derive(Debug)]
pub struct RefreshedSession {
    /// Fresh JWT, expiry and user, exactly as a login answers.
    pub login: LoginResponse,
    /// The successor refresh token. The one that was presented is dead.
    pub refresh_token: SecretString,
}

/// Authentication service encapsulating business logic for user lifecycle
///
/// Handles registration, credential login, Firebase SSO login, refresh-token
/// issue and exchange, tenant provisioning, and approval-status
/// determination. Accepts narrow Rust types rather than HTTP framework
/// extractors so it can be called from REST, MCP, or A2A entry points.
#[derive(Clone, Debug)]
pub struct AuthService {
    auth_manager: Arc<AuthManager>,
    jwks_manager: Arc<JwksManager>,
    config: Arc<ServerConfig>,
    data: DataContext,
    /// Emails the admins about an account left Pending; `None` sends
    /// the Slack ping alone. Set by the services that create accounts.
    pending_signup_mail: Option<PendingSignupMail>,
    /// Where an alpha invitation reads its cohort's default end (carnet#2026).
    admin_config: Option<invitation_signup::AdminConfig>,
}

impl AuthService {
    /// Where consents to OAuth clients stand, through the cache the resource
    /// servers read them from, so a change here is one they see.
    #[must_use]
    pub fn grant_standings(&self) -> GrantStandings {
        GrantStandings::new(
            self.data.repos().oauth2_server.clone(),
            self.data.cache().clone(),
        )
    }

    /// Creates a new authentication service
    #[must_use]
    pub const fn new(
        auth_manager: Arc<AuthManager>,
        jwks_manager: Arc<JwksManager>,
        config: Arc<ServerConfig>,
        data: DataContext,
    ) -> Self {
        Self {
            auth_manager,
            jwks_manager,
            config,
            data,
            pending_signup_mail: None,
            admin_config: None,
        }
    }

    /// Email the admins through `mail` when an account this service
    /// handles proves its address and still waits for approval.
    #[must_use]
    pub fn with_pending_signup_mail(mut self, mail: Option<PendingSignupMail>) -> Self {
        self.pending_signup_mail = mail;
        self
    }

    /// Tell the users room about an account no auto-approval rule admitted,
    /// whatever the sign-up source.
    ///
    /// The two paths that create an account under the approval posture call
    /// it: [`Self::create_account`] (password, invitation, chat and link-page
    /// sign-ups) and the federated create (Google, Firebase).
    /// `user.pending_approval` is routed to the users room, the only room whose
    /// Approve and Reject taps the Slack interactivity route honours. An
    /// account that is already Active raises nothing here: `user.signed_up`
    /// counts every sign-up. Nor does one that `self_activates`: with sign-up
    /// open to verified addresses, proving the address is what admits it, so
    /// there is nothing for an admin to decide. The admins' email
    /// waits for the address to be proven ([`Self::mail_admins_if_pending`]).
    fn announce_if_pending(user: &User, tenant_id: TenantId, self_activates: bool) {
        if user.user_status != UserStatus::Pending || self_activates {
            return;
        }
        // The enricher resolves the subject's address from this cache, so the
        // ping names who is waiting.
        cache_user_email(&user.id.to_string(), &user.email);
        info!(
            target: "notify",
            event = "user.pending_approval",
            user_id = %user.id,
            tenant_id = %tenant_id,
            "account waiting for approval"
        );
    }

    /// Email the admins about an account whose address was just proven
    /// for the first time and that still waits for approval (carnet#1056).
    ///
    /// Waiting for the proof keeps a burst of throwaway sign-ups out of the
    /// admins' inboxes and off the shared Resend quota: an address nobody
    /// confirmed never reaches them. Callers pass only a first proof (the
    /// confirmation link, the chat OTP, a provider vouching for the address),
    /// so each account is mailed once. Sent off the request path, and only
    /// when this service carries a [`PendingSignupMail`].
    fn mail_admins_if_pending(&self, user: &User) {
        if user.user_status != UserStatus::Pending {
            return;
        }
        let Some(mail) = self.pending_signup_mail.clone() else {
            return;
        };
        let users = Arc::clone(&self.data.repos().users);
        let applicant = user.clone();
        task::spawn(async move {
            mail.send(users.as_ref(), &applicant).await;
        });
    }

    /// Register `request`'s account through a stranger's door.
    ///
    /// Normalizes the email ([`normalize_email`]), validates email/password,
    /// checks uniqueness in any casing, hashes credentials, creates the user
    /// with appropriate approval status and provisions a personal tenant.
    /// The account activates itself by proving its address when sign-up is
    /// open to verified addresses, so it skips the admins' review and is told
    /// to confirm its email. `code_vouched` says a signup code will activate
    /// it once the address is proven (carnet#1128), so it is not announced
    /// for review either.
    ///
    /// The form's legal box ([`RegisterRequest::legal_acceptance`]) is
    /// checked with the other fields, before anything is written, and
    /// recorded from `legal_source` in `legal_surface` once the account
    /// exists.
    async fn register_through(
        &self,
        request: RegisterRequest,
        code_vouched: bool,
        legal_source: LegalAcceptanceSource,
        legal_surface: LegalAcceptanceSurface,
    ) -> AppResult<RegisterResponse> {
        info!("User registration attempt");

        // One form for the address from here on: the uniqueness check, the
        // stored row, the pre-approval match and the domain allow-list all
        // read it, so `Jane@X.com` and `jane@x.com` are one person to each.
        let email = normalize_email(&request.email);

        // Validate email format
        if !Self::is_valid_email(&email) {
            return Err(validation_error(error_messages::INVALID_EMAIL_FORMAT));
        }

        // Validate password strength
        if !Self::is_valid_password(request.password.expose_secret()) {
            return Err(validation_error(error_messages::PASSWORD_TOO_WEAK));
        }

        // A stale form or an unconfirmed age refuses before the account exists
        if let Some(legal) = &request.legal_acceptance {
            check_legal_acceptance(legal)?;
        }

        // Check if user already exists, in any casing
        if let Ok(Some(_)) = self.data.repos().users.get_by_email(&email).await {
            return Err(user_state_error(error_messages::USER_ALREADY_EXISTS));
        }

        // Check if user should be auto-approved (global setting, domain
        // allow-list, or a per-email pre-approval carrying its admin)
        let approval = self.determine_approval_status(&email).await?;
        let self_activates = (code_vouched && !email_held(self.data.repos(), &email).await)
            || self.activates_on_verified(&email).await;
        let (user_id, user, tenant_id) = self
            .create_account(
                &email,
                request.password,
                request.display_name,
                approval,
                self_activates,
                request.analytics_consent,
            )
            .await?;
        // The Terms first: the What's New sync holds an account that owes them.
        record_signup_legal_answer(
            self.data.repos(),
            user_id,
            request.legal_acceptance.as_ref(),
            legal_source,
            legal_surface,
        )
        .await;
        self.record_product_updates_answer(
            user_id,
            &user,
            tenant_id,
            request.product_updates_email,
            ProductUpdateConsentSource::Signup,
        )
        .await;

        info!(user_id = %user_id, "User registered successfully");

        let activation = if user.user_status == UserStatus::Active {
            RegistrationActivation::Active
        } else if self_activates {
            RegistrationActivation::ConfirmEmail
        } else {
            RegistrationActivation::Review
        };

        Ok(RegisterResponse {
            user_id: user_id.to_string(),
            email: user.email.clone(),
            user_status: user.user_status,
            display_name: user.display_name,
            activation,
            message: activation.message().to_owned(),
            tenant_id,
        })
    }

    /// Create a password account in the given approval state, with its
    /// personal tenant, and return the user and that tenant. Shared by every
    /// path that creates one: registration and an accepted invitation.
    /// `self_activates` says a proven address will activate it, so a Pending
    /// one is not announced for review. `analytics_consent` is the form's
    /// answer to the usage-analytics opt-in, `None` where there was no form.
    ///
    /// # Errors
    ///
    /// Returns an error when hashing fails, the address is taken, or the
    /// tenant cannot be created or assigned.
    async fn create_account(
        &self,
        email: &str,
        password: SecretString,
        display_name: Option<String>,
        (status, approved_at, approved_by): (UserStatus, Option<Timestamp>, Option<uuid::Uuid>),
        self_activates: bool,
        analytics_consent: Option<bool>,
    ) -> AppResult<(uuid::Uuid, User, TenantId)> {
        let password_hash = Self::hash_password(password).await?;

        let mut user = User::new(email.to_owned(), password_hash, display_name);
        user.user_status = status;
        user.approved_at = approved_at;
        user.approved_by = approved_by;
        // Written with the row, stamped as the consent route stamps a change,
        // so the answer is never lost to a second write failing.
        if let Some(enabled) = analytics_consent {
            user.analytics_consent = enabled;
            user.analytics_consent_at = Some(Timestamp::now());
        }

        // Propagated, not re-wrapped: `create` is insert-only now and reports a
        // duplicate email as `invalid_input`. Wrapping it in `AppError::database`
        // turned that into a 500, so the one case a caller can actually act on —
        // "that address is taken" — arrived as a server fault. The bare `?` is
        // what the Firebase-link branch below already does.
        let user_id = self.data.repos().users.create(&user).await?;

        // The account's first events (its sign-in, its first provider) are
        // gated on this cache, so it is warm before any of them fire.
        if let Some(enabled) = analytics_consent {
            analytics().set_consent(&hash_id(&user_id.to_string()), enabled);
        }

        // Create a personal tenant for the user (required for MCP operations)
        let tenant_name = user
            .display_name
            .as_deref()
            .unwrap_or_else(|| email.split('@').next().unwrap_or("user"));

        let tenant_id = self
            .create_personal_tenant(user_id, tenant_name, tiers::STARTER)
            .await?;

        // Assign user to their personal tenant
        self.data
            .repos()
            .users
            .update_tenant_id(user_id, tenant_id)
            .await
            .map_err(|e| {
                error!("Failed to assign user to tenant: {}", e);
                AppError::database(format!("Failed to assign tenant: {e}"))
            })?;

        Self::announce_if_pending(&user, tenant_id, self_activates);

        Ok((user_id, user, tenant_id))
    }

    /// Record a sign-up form's answer to the What's New box on the account it
    /// just created (carnet#2015): `Some` marks the ask answered, so Home does
    /// not ask again, and `Some(true)` turns the weekly email on with its
    /// consent receipt from `source`. `None` is a door with no box, and the
    /// account is asked on Home instead.
    ///
    /// Only the web forms show the box, so the receipt names the web. A failed
    /// write is logged rather than failing the sign-up: the account exists
    /// either way, and an unrecorded answer leaves Home asking. A recorded
    /// yes syncs the account's Resend contact (carnet#2017), best effort.
    async fn record_product_updates_answer(
        &self,
        user_id: uuid::Uuid,
        user: &User,
        tenant_id: TenantId,
        answer: Option<bool>,
        source: ProductUpdateConsentSource,
    ) {
        let product_updates = &self.data.repos().product_updates;
        let recorded = match answer {
            None => return,
            Some(true) => product_updates
                .set(
                    user_id,
                    tenant_id,
                    ProductUpdateEmailFrequency::Weekly,
                    source,
                    ProductUpdateSurface::Web,
                    &user.locale,
                )
                .await
                .map(|_| ()),
            Some(false) => product_updates.mark_ask_seen(user_id).await,
        };
        if let Err(e) = recorded {
            error!(user_id = %user_id, error = %e, "Account created but its What's New answer not recorded");
            return;
        }
        // A ticked box made the new account a reader of the email: its
        // Resend contact follows (carnet#2017).
        if answer == Some(true) {
            sync_contact(&self.config, self.data.repos(), user_id).await;
        }
    }

    /// Sync `user_id`'s What's New contact after their acceptance of the
    /// Terms, which held it (carnet#1081).
    pub async fn sync_contact_after_acceptance(&self, user_id: uuid::Uuid) {
        sync_reader_contact(&self.config, self.data.repos(), user_id).await;
    }

    /// Handle user login with email/password credentials
    ///
    /// Looks up the user, verifies the password (off the async executor),
    /// checks account status, auto-approves if eligible, generates a JWT,
    /// and raises the `user.login` notify event.
    ///
    /// # Errors
    /// Returns error if authentication fails or token generation fails
    #[tracing::instrument(skip(self, request), fields(route = "login"))]
    pub async fn login(&self, request: LoginRequest) -> AppResult<LoginResponse> {
        debug!("User login attempt");

        // Get user from database
        let found = self
            .data
            .repos()
            .users
            .get_by_email(&request.email)
            .await
            // The lookup failing is an outage, not a wrong password.
            .inspect_err(|e| error!(error = %e, "Login could not complete: user lookup failed"))?;

        // An unknown email is checked too, at the cost of a wrong password:
        // how long a refusal takes does not say whether the account exists.
        let stored = found.as_ref().map(|user| user.password_hash.clone());
        let is_valid = verify_password_at_constant_cost(request.password.clone(), stored).await?;
        let Some(user) = found else {
            debug!(email = %request.email, "Login refused: no such account");
            return Err(AppError::auth_invalid("Invalid email or password"));
        };

        if !is_valid {
            warn!(user_id = %user.id, "Failed login: invalid password");
            info!(
                target: "notify",
                event = "user.login_failed",
                reason = "invalid_password",
                "login rejected"
            );
            return Err(invalid_credentials());
        }

        // Block suspended users; pending users authenticate so the frontend
        // can show the "pending approval" page (user_status is in the response).
        // The auth middleware enforces status on subsequent API calls.
        Self::reject_if_suspended(&user)?;

        // Retroactively approve pending users whose domain now qualifies. An
        // account a rule admits is read again by that write: one suspended
        // while its password was being verified is refused here.
        let mut user = user;
        self.auto_approve_if_eligible(&mut user).await?;
        Self::reject_if_suspended(&user)?;

        // Update last active timestamp
        self.data
            .repos()
            .users
            .update_last_active(user.id)
            .await
            .map_err(|e| AppError::database(format!("Failed to update last active: {e}")))?;

        // Persist the user's IANA timezone if the client reported one
        // that differs from the stored value. The web/mobile clients
        // capture this via Intl.DateTimeFormat().resolvedOptions().
        // timeZone on every login attempt; the chat prompt-assembly
        // stage reads it back to resolve `{{CURRENT_DATE}}` to the
        // user's local calendar day. Same-value writes are skipped to
        // avoid pointless DB churn on every login.
        if let Some(ref tz) = request.timezone {
            if !tz.is_empty() && user.timezone.as_deref() != Some(tz.as_str()) {
                if let Err(e) = self.data.repos().users.set_timezone(user.id, tz).await {
                    warn!(user_id = %user.id, error = %e, "Failed to persist user timezone");
                }
            }
        }

        // Ensure user has a tenant (auto-creates one for admin setup/CLI users)
        let active_tenant_id = self.ensure_user_has_tenant(&user).await?;
        let tenant_id_for_response = active_tenant_id.clone();

        // Generate JWT token using RS256 with active_tenant_id
        let jwt_token = self
            .auth_manager
            .generate_token_with_tenant(&user, &self.jwks_manager, active_tenant_id)
            .map_err(|e| AppError::internal(format!("Failed to generate token: {e}")))?;
        let expires_at = Timestamp::now() + Elapsed::hours(limits::DEFAULT_SESSION_HOURS); // Default 24h expiry

        info!(user_id = %user.id, "User logged in successfully");

        let user_info = self.user_info(&user, tenant_id_for_response).await;
        Ok(LoginResponse {
            jwt_token: Some(SecretString::from(jwt_token)),
            csrf_token: SecretString::default(), // Will be set by HTTP handler
            expires_at: expires_at.to_rfc3339(),
            user: user_info,
        })
    }

    /// Handle Firebase login - authenticate with Firebase ID token
    ///
    /// Validates the Firebase ID token, then signs the person it names in
    /// through [`Self::login_with_federated_identity`]: the account its
    /// Firebase UID or Google account id is linked to, else the account its
    /// proven email names, else a new account.
    ///
    /// # Errors
    /// Returns error if Firebase validation fails, or user creation fails
    pub async fn login_with_firebase(
        &self,
        request: FirebaseLoginRequest,
        firebase_auth: &FirebaseAuth,
    ) -> AppResult<LoginResponse> {
        tracing::info!("Firebase login attempt");

        // Validate the Firebase ID token
        let claims = firebase_auth
            .validate_token(request.id_token.expose_secret())
            .await?;

        // Get the email from the claims (required), in its stored form: the
        // account it names is found, or created, whatever casing the provider
        // reports it in.
        let email = claims
            .email
            .as_deref()
            .map(normalize_email)
            .ok_or_else(|| AppError::auth_invalid("Firebase token missing email claim"))?;

        self.login_with_federated_identity(FederatedIdentity {
            firebase_uid: Some(&claims.sub),
            subject: claims.provider_subject(),
            revocable_token: None,
            email,
            email_verified: claims.email_verified == Some(true),
            display_name: claims.name.as_deref(),
            provider: &claims.provider,
            signup_source: SignupSource::Firebase,
            locale: None,
        })
        .await
    }

    /// Create a personal tenant for a user (required for MCP operations)
    ///
    /// # Errors
    /// Returns error if tenant creation fails
    async fn create_personal_tenant(
        &self,
        user_id: uuid::Uuid,
        display_name: &str,
        plan: &str,
    ) -> AppResult<TenantId> {
        let tenant_id = TenantId::generate();
        let tenant_name = format!("{display_name}'s Workspace");
        let tenant_slug = format!("user-{}", user_id.as_simple());
        let now = Timestamp::now();

        let tenant = Tenant {
            id: tenant_id,
            name: tenant_name.clone(),
            slug: tenant_slug,
            domain: None,
            plan: plan.to_owned(),
            owner_user_id: user_id,
            created_at: now,
            updated_at: now,
        };

        self.data
            .repos()
            .tenants
            .create(&tenant)
            .await
            .map_err(|e| {
                error!(
                    "Failed to create personal tenant for user {}: {}",
                    user_id, e
                );
                AppError::database(format!("Failed to create personal tenant: {e}"))
            })?;

        debug!("Created personal tenant: {} ({})", tenant_name, tenant_id);

        self.select_starter_agent(tenant_id, user_id).await;

        Ok(tenant_id)
    }

    /// Give a brand-new workspace an agent to talk to.
    ///
    /// Without this a user reaches chat with nothing selected, which reads to
    /// every downstream check as "not onboarded" — the state that had the
    /// messaging surface re-running the agent proposal at someone who had
    /// already finished the web wizard. The agent proposal still runs and still
    /// lets them choose; this only ensures the floor is a working conversation
    /// rather than an empty one.
    ///
    /// Picks the first system agent of the catalogue deterministically. The
    /// catalogue is seeded in the seed admin's tenant, never in this new one,
    /// so it is read catalogue-wide (carnet#1041). Not a recommendation —
    /// the proposal does that once there is data to reason about — just a
    /// sensible default that any later selection replaces.
    ///
    /// Best-effort: registration has already succeeded, and failing it over a
    /// default would trade a working account for a cosmetic one.
    ///
    /// The account has not said yet whether it trains, so the starter is an
    /// athlete-facing agent; a coach who does not train has it released when
    /// they answer (see [`crate::intake::release_coach_only_agent`]), and
    /// their thread resolves the roster agent from then on.
    async fn select_starter_agent(&self, tenant_id: TenantId, user_id: uuid::Uuid) {
        let agents = match self
            .data
            .repos()
            .agents
            .list_catalogue_system_agents()
            .await
        {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "could not list system agents for the starter selection");
                return;
            }
        };

        let Some(first) = first_athlete_facing(&agents) else {
            // A deployment with no athlete-facing system agent seeded yet. The
            // proposal will still offer whatever exists by the time the user
            // gets there, but the account starts with nothing selected.
            warn!(
                %tenant_id,
                %user_id,
                catalogue_size = agents.len(),
                "no athlete-facing system agent to select as the starter"
            );
            return;
        };

        let agent_id = first.id.to_string();
        if let Err(e) = self
            .data
            .repos()
            .tenants
            .set_selected_agent(tenant_id, user_id, Some(&agent_id))
            .await
        {
            warn!(error = %e, "could not set the starter coach selection");
        }
    }

    /// Ensure user has at least one tenant, creating a personal tenant if needed.
    ///
    /// Returns the `tenant_id` to use as `active_tenant_id` in JWT claims.
    /// Users created via admin setup or CLI may not have a tenant; this method
    /// auto-creates one on first login so route handlers can rely on `active_tenant_id`.
    ///
    /// # Errors
    /// Returns error if database operations fail
    async fn ensure_user_has_tenant(&self, user: &User) -> AppResult<Option<String>> {
        let first = self
            .data
            .repos()
            .tenants
            .first_for_user(user.id)
            .await
            .map_err(|e| AppError::database(format!("Failed to get user tenants: {e}")))?;

        if let Some(first) = first {
            return Ok(Some(first.to_string()));
        }

        // User has no tenant — create a personal one (handles admin setup, CLI users)
        let display_name = user
            .display_name
            .as_deref()
            .unwrap_or_else(|| user.email.split('@').next().unwrap_or("user"));

        let tenant_id = self
            .create_personal_tenant(user.id, display_name, tiers::STARTER)
            .await?;

        self.data
            .repos()
            .users
            .update_tenant_id(user.id, tenant_id)
            .await
            .map_err(|e| {
                error!("Failed to assign user to tenant: {}", e);
                AppError::database(format!("Failed to assign tenant: {e}"))
            })?;

        info!(user_id = %user.id, tenant_id = %tenant_id, "Auto-created personal tenant on login");

        Ok(Some(tenant_id.to_string()))
    }

    /// Whether global auto-approval is on (ignores the domain allow-list).
    ///
    /// [`get_auto_approval_settings`] owns the env > database > default
    /// precedence; a failed read of the stored row is the caller's error, so
    /// no account is created under a posture nobody chose.
    async fn is_auto_approval_enabled(&self) -> AppResult<bool> {
        let settings =
            get_auto_approval_settings(self.data.database(), &self.config.app_behavior).await?;
        Ok(settings.enabled)
    }

    /// Fetch the standing per-email pre-approval for `email`, if any.
    ///
    /// Lookup failures degrade to `None` with a warning: a broken allow-list
    /// read must leave registration in the safe posture (pending queue),
    /// never fail it.
    async fn pre_approval_for(&self, email: &str) -> Option<PreApprovedEmail> {
        match self.data.repos().pre_approved_emails.get(email).await {
            Ok(entry) => entry,
            Err(e) => {
                warn!("Pre-approved email lookup failed, treating as not allowed: {e}");
                None
            }
        }
    }

    /// `admin`, while that admin's account still exists.
    ///
    /// An allow and an invitation both outlive the account of the admin
    /// who recorded them (neither carries a foreign key onto `users`), but
    /// `users.approved_by` references `users(id)` on Postgres: attributing a
    /// new or promoted account to a deleted admin would fail the very
    /// approval the allow or invitation grants. A lookup failure degrades the
    /// same way, to an unattributed approval, never to a refused account.
    async fn existing_admin(&self, admin: Option<uuid::Uuid>) -> Option<uuid::Uuid> {
        let id = admin?;
        match self.data.repos().users.get_global(id).await {
            Ok(user) => user.map(|_| id),
            Err(e) => {
                warn!(admin = %id, "Approving admin lookup failed, approval left unattributed: {e}");
                None
            }
        }
    }

    /// Check if a specific email should be auto-approved.
    ///
    /// Returns true when:
    /// - Global auto-approval is enabled (`AUTO_APPROVE_USERS=true`), OR
    /// - The address is on the per-email pre-approval list (`pierre-cli user
    ///   allow --email X`), OR
    /// - The email domain is in the `AUTO_APPROVE_DOMAINS` allow-list
    ///
    /// # Errors
    /// Returns an error if the stored auto-approval setting cannot be read.
    async fn should_auto_approve_email(&self, email: &str) -> AppResult<bool> {
        if self.is_auto_approval_enabled().await? {
            return Ok(true);
        }

        if self.pre_approval_for(email).await.is_some() {
            tracing::debug!("Auto-approving pre-approved email");
            return Ok(true);
        }

        let domains = &self.config.app_behavior.auto_approve_domains;
        if domains.is_empty() {
            return Ok(false);
        }

        // Extract domain from email (lowercase for case-insensitive comparison)
        let email_domain = match email.rsplit_once('@') {
            Some((_, domain)) => domain.to_lowercase(),
            None => return Ok(false),
        };

        let approved = domains.iter().any(|d| d == &email_domain);
        if approved {
            tracing::debug!(email_domain = %email_domain, "Auto-approving user from allowed domain");
        }
        Ok(approved)
    }

    /// Determine user approval status from the per-email pre-approval list,
    /// the global auto-approval setting, and the email-domain allow-list.
    ///
    /// A per-email pre-approval also carries the admin who recorded it, so
    /// the new account's `approved_by` attributes the decision to a person;
    /// the global switch and domain list are policy, not a person, and leave
    /// it `None`. An email a deleted account's tombstone holds is admitted by
    /// no rule: it waits Pending for an admin or an explicit clear.
    ///
    /// # Errors
    /// Returns an error if the stored auto-approval setting cannot be read.
    async fn determine_approval_status(
        &self,
        email: &str,
    ) -> AppResult<(UserStatus, Option<Timestamp>, Option<uuid::Uuid>)> {
        let now = Timestamp::now();
        if email_held(self.data.repos(), email).await {
            return Ok((UserStatus::Pending, None, None));
        }
        if let Some(entry) = self.pre_approval_for(email).await {
            tracing::debug!("Auto-approval granted via pre-approved email");
            let approved_by = self.existing_admin(entry.allowed_by).await;
            return Ok((UserStatus::Active, Some(now), approved_by));
        }
        if self.should_auto_approve_email(email).await? {
            tracing::debug!("Auto-approval granted for new user");
            Ok((UserStatus::Active, Some(now), None))
        } else {
            Ok((UserStatus::Pending, None, None))
        }
    }

    /// Reject login for suspended users.
    ///
    /// Pending users are allowed to authenticate so the frontend can show
    /// the "pending approval" page. The auth middleware gates API access.
    fn reject_if_suspended(user: &User) -> AppResult<()> {
        if user.user_status == UserStatus::Suspended {
            tracing::warn!(user_id = %user.id, "Login denied: account suspended");
            return Err(AppError::account_suspended(
                "Your account has been suspended",
            ));
        }
        Ok(())
    }

    /// Open a refresh-token family for a device that just logged in.
    ///
    /// The JWT the login minted lasts `JWT_EXPIRY_HOURS`; this is what the
    /// device holds past that. It is returned once, in plaintext, and stored
    /// only as its HMAC. `tenant_id` is the tenant the login resolved and
    /// `client_id` the client it signed in to, so the JWTs a refresh mints
    /// later carry the same ones. `family_id` names the family, which the
    /// sign-in's own JWT already carries as its `session_family`.
    ///
    /// # Errors
    /// Returns an error if the RNG fails or the token cannot be stored.
    pub async fn issue_refresh_token(
        &self,
        user_id: uuid::Uuid,
        tenant_id: Option<String>,
        client_id: String,
        family_id: String,
    ) -> AppResult<String> {
        let now = Timestamp::now();
        let record = SessionRefreshToken {
            family_id,
            user_id,
            tenant_id,
            client_id: Some(client_id),
            created_at: now,
            expires_at: now + self.refresh_token_lifetime(),
        };
        self.store_refresh_token(&record).await
    }

    /// Exchange a refresh token for a fresh JWT and its own successor.
    ///
    /// The presented token is read, the account checked, and then the token
    /// revoked and its successor stored in one transaction, so it works
    /// exactly once and its family always holds a live token: a phone
    /// registered for push under the family is never seen signed out in the
    /// middle of a refresh (carnet#1857). A token that no longer exchanges but
    /// is still on record was rotated out and then presented again — the
    /// shape a stolen credential takes once the legitimate device has moved
    /// on — and revokes its whole family, live successor included; so does a
    /// token a concurrent exchange took first. Every failure answers the same
    /// `AuthInvalid` so a caller cannot tell an expired token from a foreign
    /// one. A suspended account's exchange is refused and its token kept, so
    /// the sign-in resumes once the suspension is lifted.
    ///
    /// # Errors
    /// Returns `AuthInvalid` for an unknown, expired, revoked or replayed
    /// token, `AccountSuspended` for a suspended user, and a database error
    /// when the exchange cannot be recorded.
    pub async fn refresh_session(&self, presented: &str) -> AppResult<RefreshedSession> {
        let now = Timestamp::now();
        let repos = self.data.repos();
        let Some(record) = consume_or_revoke_family(
            repos.session_refresh_tokens.live_token(presented, now),
            || {
                repos
                    .session_refresh_tokens
                    .revoke_token_family(presented, now)
            },
        )
        .await?
        else {
            return Err(AppError::auth_invalid("Invalid or expired refresh token"));
        };

        let user = repos
            .users
            .get_global(record.user_id)
            .await
            .map_err(|e| AppError::database(format!("Failed to get user: {e}")))?
            .ok_or_else(|| AppError::not_found("User"))?;

        // A suspended account cannot extend its session; the token is left
        // as it was, so the sign-in (and the phone registered under it) lives
        // on once the suspension is lifted. A pending one can extend it, so
        // the app keeps polling for the approval.
        Self::reject_if_suspended(&user)?;

        // Everything that can fail without creating anything runs before the
        // exchange: once the successor is stored, a failure would strand it
        // and the client's retry with the presented token would read as a
        // replay and revoke the whole family.
        let (kept_tenant, known_tenant) = self
            .tenants_before_refresh(user.id, record.tenant_id.clone())
            .await?;
        // The client the family was signed in to, re-stamped on every JWT it
        // mints and carried to the successor, so a session names its client
        // for as long as it keeps refreshing.
        let mint = |tenant_id: Option<String>| {
            self.auth_manager
                .generate_client_session_token(
                    &user,
                    &self.jwks_manager,
                    tenant_id,
                    record.client_id.as_deref(),
                    Some(&record.family_id),
                )
                .map_err(|e| AppError::internal(format!("Failed to generate token: {e}")))
        };
        let minted = mint(known_tenant.clone())?;

        let successor = SessionRefreshToken {
            family_id: record.family_id.clone(),
            user_id: user.id,
            tenant_id: kept_tenant,
            client_id: record.client_id.clone(),
            created_at: now,
            expires_at: now + self.refresh_token_lifetime(),
        };
        let refresh_token = generate_refresh_token()?;
        if consume_or_revoke_family(
            repos
                .session_refresh_tokens
                .rotate_token(presented, &refresh_token, &successor, now),
            || {
                repos
                    .session_refresh_tokens
                    .revoke_token_family(presented, now)
            },
        )
        .await?
        .is_none()
        {
            return Err(AppError::auth_invalid("Invalid or expired refresh token"));
        }

        // The successor is stored, so nothing below fails the exchange.
        let (tenant_id, jwt_token) = if known_tenant.is_some() {
            (known_tenant, minted)
        } else {
            self.first_tenant_after_refresh(&user, minted, mint).await
        };
        let expires_at = now + Elapsed::hours(limits::DEFAULT_SESSION_HOURS);

        // The successor is already stored: failing the exchange here would
        // strand it and make the client's retry read as a replay.
        if let Err(e) = repos.users.update_last_active(user.id).await {
            warn!(user_id = %user.id, error = %e, "Session refreshed; last active not recorded");
        }

        info!(user_id = %user.id, "Session refreshed");

        let user_info = self.user_info(&user, tenant_id).await;
        Ok(RefreshedSession {
            login: LoginResponse {
                jwt_token: Some(SecretString::from(jwt_token)),
                csrf_token: SecretString::default(), // Will be set by HTTP handler
                expires_at: expires_at.to_rfc3339(),
                user: user_info,
            },
            refresh_token: SecretString::from(refresh_token),
        })
    }

    /// How long a freshly issued refresh token stays exchangeable.
    fn refresh_token_lifetime(&self) -> Elapsed {
        refresh_token_lifetime(self.config.auth.refresh_token_expiry_days)
    }

    /// The tenants a refresh resolves before its exchange, creating nothing:
    /// the one the family recorded, kept while the user still belongs to it,
    /// and the one its JWT names — that kept tenant, else the first the user
    /// already belongs to.
    ///
    /// A member removed since the login, or a session opened before the user
    /// had a tenant, keeps none: the family keeps sliding, so a tenant it
    /// recorded is never trusted past its membership, and the successor
    /// records none and resolves again. Only creating a tenant waits for the
    /// exchange to win ([`Self::first_tenant_after_refresh`]), so two racing
    /// refreshes cannot both create one.
    ///
    /// # Errors
    /// Returns a database error when a membership cannot be read.
    async fn tenants_before_refresh(
        &self,
        user_id: uuid::Uuid,
        recorded: Option<String>,
    ) -> AppResult<(Option<String>, Option<String>)> {
        let kept = match recorded {
            Some(tenant_id) if self.is_tenant_member(user_id, &tenant_id).await? => Some(tenant_id),
            _ => None,
        };
        if kept.is_some() {
            return Ok((kept.clone(), kept));
        }
        let first = self
            .data
            .repos()
            .tenants
            .first_for_user(user_id)
            .await
            .map_err(|e| AppError::database(format!("Failed to get user tenants: {e}")))?;
        Ok((None, first.map(|tenant_id| tenant_id.to_string())))
    }

    /// The personal tenant a refresh creates for a user who has none, and the
    /// JWT naming it, once the exchange has stored its successor.
    ///
    /// Infallible by design: the successor is already stored, so a failure
    /// here answers with `minted`, the tenant-less JWT minted before the
    /// exchange, and the next refresh resolves the tenant again.
    async fn first_tenant_after_refresh(
        &self,
        user: &User,
        minted: String,
        mint: impl Fn(Option<String>) -> AppResult<String>,
    ) -> (Option<String>, String) {
        let tenant_id = match self.ensure_user_has_tenant(user).await {
            Ok(Some(tenant_id)) => tenant_id,
            Ok(None) => return (None, minted),
            Err(e) => {
                warn!(user_id = %user.id, error = %e, "Session refreshed; no tenant created");
                return (None, minted);
            }
        };
        match mint(Some(tenant_id.clone())) {
            Ok(jwt_token) => (Some(tenant_id), jwt_token),
            Err(e) => {
                warn!(user_id = %user.id, error = %e, "Session refreshed; JWT minted without its new tenant");
                (None, minted)
            }
        }
    }

    /// Whether `user_id` still holds a membership row in the tenant a JWT or
    /// refresh token recorded. A value that is not a tenant id is no
    /// membership.
    ///
    /// # Errors
    /// Returns a database error when the lookup fails.
    async fn is_tenant_member(&self, user_id: uuid::Uuid, tenant_id: &str) -> AppResult<bool> {
        let Ok(tenant_id) = TenantId::parse_str(tenant_id) else {
            return Ok(false);
        };
        Ok(self
            .data
            .repos()
            .tenants
            .get_user_role(user_id, tenant_id)
            .await?
            .is_some())
    }

    /// Mint a token, store its record, and hand the plaintext back — the same
    /// value shape the `OAuth2` server's refresh tokens take.
    async fn store_refresh_token(&self, record: &SessionRefreshToken) -> AppResult<String> {
        let token = generate_refresh_token()?;
        self.data
            .repos()
            .session_refresh_tokens
            .store_token(&token, record)
            .await?;
        Ok(token)
    }

    /// The user as a login or refresh response describes them.
    async fn user_info(&self, user: &User, tenant_id: Option<String>) -> UserInfo {
        UserInfo {
            id: user.id.to_string(),
            user_id: user.id.to_string(),
            email: user.email.clone(),
            display_name: user.display_name.clone(),
            is_admin: user.role.is_admin(),
            role: user.role.as_str().to_owned(),
            user_status: user.user_status.to_string(),
            tenant_id,
            // `.ok()` maps a failed lookup to None — "we did not resolve it" —
            // rather than false, which would claim the address is unconfirmed.
            email_verified: self
                .data
                .repos()
                .email_verification
                .is_verified(user.id)
                .await
                .ok(),
            email_tombstone: pending_email_tombstone(
                self.data.repos().import_tombstones.as_ref(),
                user,
            )
            .await,
            activation: self.activation_of(user).await,
            created_at: user.created_at.to_rfc3339(),
            locale: user.locale.clone(),
            coaching_persona: user.coaching_persona.as_str().to_owned(),
            manages_roster: user.manages_roster,
            analytics_consent: user.analytics_consent,
            analytics_consent_answered: user.analytics_consent_at.is_some(),
            // `.ok()` as `email_verified`: a failed read is "not resolved",
            // never a claim the account owes or settled an acceptance.
            legal: self
                .data
                .repos()
                .legal_acceptances
                .legal_status(user.id)
                .await
                .ok(),
        }
    }

    /// Validate email format
    ///
    /// Whitespace and `<` `>` are refused outright: no deliverable unquoted
    /// address carries them, and Slack renders `<!channel>` or `<url|text>`
    /// in an admin ping as a room-wide mention or a disguised link, so an
    /// address an applicant typed must never hold them (carnet#1056).
    #[must_use]
    pub fn is_valid_email(email: &str) -> bool {
        // Simple email validation
        if email.len() <= 5 {
            return false;
        }
        if email.contains(|c: char| c.is_whitespace() || c == '<' || c == '>') {
            return false;
        }
        let Some(at_pos) = email.find('@') else {
            return false;
        };
        if at_pos == 0 || at_pos == email.len() - 1 {
            return false; // @ at start or end
        }
        let domain_part = &email[at_pos + 1..];
        domain_part.contains('.')
    }

    /// Validate password strength
    #[must_use]
    pub const fn is_valid_password(password: &str) -> bool {
        password.len() >= 8
    }

    /// Hash a plaintext password with bcrypt.
    ///
    /// Runs on a blocking thread to avoid stalling the async executor.
    ///
    /// # Errors
    /// Returns error if the hashing operation fails
    pub async fn hash_password(password: SecretString) -> AppResult<String> {
        task::spawn_blocking(move || bcrypt::hash(password.expose_secret(), bcrypt::DEFAULT_COST))
            .await
            .map_err(|e| AppError::internal(format!("Password hashing task failed: {e}")))?
            .map_err(|e| AppError::internal(format!("Password hashing failed: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::AuthService;

    #[test]
    fn an_address_slack_would_read_as_markup_is_not_an_address() {
        for address in [
            "<!channel>@example.com",
            "x<https://evil.example|open>@example.com",
            "first last@example.com",
            "tab\there@example.com",
            "new\nline@example.com",
        ] {
            assert!(!AuthService::is_valid_email(address), "{address:?}");
        }
        assert!(AuthService::is_valid_email("user.name+tag@domain.co.uk"));
    }
}

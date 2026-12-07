// ABOUTME: OAuth flow business logic extracted from route handlers
// ABOUTME: Opaque state minting, redirect URL validation, PKCE, token exchange, provider disconnect, connection status
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use dravr_tronc::dates::Timestamp;
use secrecy::SecretString;
use tracing::{debug, error, field, info, warn, Span};

use crate::analytics::cache_user_email;
use crate::coach_platform::coach_platform;
use crate::delegated_connections::{forget_coach_roster, supersede_delegated_link};
use crate::import_tombstones::{refused_tombstone_id, TOMBSTONED_ERROR_CODE};
use crate::provider_connected::{self, ConnectVia, ProviderConnected};
use crate::provider_revocation::{self, DisconnectReason};
use crate::strava_reconnect::{self, ReplacedGrants, StorePrecondition};
use pierre_auth::config::oauth::OAuthProviderConfig;
use pierre_auth::dto::auth::{ConnectionStatus, OAuthAuthorizationResponse};
use pierre_auth::oauth2_client::{
    OAuth2Client, OAuth2Config, OAuth2Token, OAuthClientState, PkceParams,
};
use pierre_auth::tenant::oauth_manager::{
    authorizing_client, issuing_client, IssuingClient, IssuingLookup,
};
use pierre_config::environment::ServerConfig;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{ConnectionType, TenantId, User, UserOAuthToken};
use pierre_database::database::repositories::UserRepository;
use pierre_mcp_transport::OAuthCallbackResponse;

pub use crate::oauth_state_redeem::ParsedOAuthState;
use dravr_tronc::dates::Elapsed;
use pierre_providers::backend_resolver;
use pierre_providers::request_budget::RequestBudget;
use pierre_providers::spi::ProviderDescriptor;
use pierre_runtime_context::DataContext;

/// What a flow's starter asks of it beyond the authorization itself.
#[derive(Debug, Default, Clone, Copy)]
pub struct AuthUrlOptions<'a> {
    /// A post-OAuth return URL, kept in the flow's server-side state row.
    ///
    /// The same channel the mobile deep-link flow uses. The session-less
    /// callback reads it back from the row it redeems and redirects
    /// success/failure there instead of the SPA. It never rides the `state`
    /// the provider sees: a hosted connect start's URL carries the athlete's
    /// connect link token (carnet#1873). The channel-initiated hosted connect
    /// flow passes its picker URL so a failed Strava OAuth bounces the user
    /// back to the picker (which opens the session sign-in fallback) rather
    /// than stranding them on the SPA error page. The URL is validated against
    /// the redirect allowlist by the callback before it is honored.
    pub return_redirect: Option<&'a str>,
}

/// A fresh `state` for a provider authorization: 256 random bits, base64url.
///
/// It names nothing — not the user, not the return URL — because it travels
/// in the provider's authorize URL and our callback's request logs; the
/// server-side row keyed by it holds the rest.
pub(crate) fn opaque_state() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

/// What a resolved OAuth client presents at its provider
/// ([`OAuthService::client_settings`]).
struct ClientSettings {
    client_id: String,
    client_secret: SecretString,
    redirect_uri: String,
    /// The scopes it asks for, joined by the provider's separator; empty when
    /// the provider takes none.
    scope: String,
    /// The daily request budget its admin registered (a tenant's own app);
    /// `None` takes the provider's.
    daily_limit: Option<u32>,
}

// ---------------------------------------------------------------------------
// OAuthService — core business logic for OAuth flows
// ---------------------------------------------------------------------------

/// OAuth service for OAuth flow business logic
#[derive(Clone, Debug)]
pub struct OAuthService {
    /// Crate-visible for the `provider_revocation` companion module.
    pub(crate) data: DataContext,
    config: Arc<ServerConfig>,
}

/// The backends a disconnect of `provider` for `reason` clears.
///
/// The athlete's own disconnect and an admin's clear the whole coalesced
/// pair, not just the resolved backend: the card the user acted on may be
/// served by either half, and the clients name it differently, so the
/// pairing belongs here rather than in each of them (see `backend_pair_for`
/// for why resolution alone is not enough).
///
/// A seat reclaim, the provider's own revocation and a takeover withdraw one
/// grant, not the athlete's whole connection, so they clear the backend they
/// name and nothing beside it: the athlete's sign-in session of the same
/// provider keeps serving them (carnet#1494). Each still deletes what that
/// grant contributed, as the provider's terms require.
fn disconnected_backends(provider: &str, reason: DisconnectReason) -> Vec<String> {
    match reason {
        DisconnectReason::Athlete | DisconnectReason::Admin => {
            backend_resolver::backend_pair_for(provider)
        }
        DisconnectReason::SeatReclaim
        | DisconnectReason::ProviderRevoked
        | DisconnectReason::TakenOver => {
            vec![provider.to_owned()]
        }
    }
}

impl OAuthService {
    /// Creates a new OAuth service instance
    #[must_use]
    pub const fn new(data_context: DataContext, config: Arc<ServerConfig>) -> Self {
        Self {
            data: data_context,
            config,
        }
    }

    /// Get server configuration
    #[must_use]
    pub const fn config(&self) -> &Arc<ServerConfig> {
        &self.config
    }

    /// Handle OAuth callback
    ///
    /// Validates the state parameter against server-side storage to prevent CSRF attacks,
    /// then exchanges the authorization code for tokens. Uses PKCE when the code verifier
    /// was stored with the state during authorization URL generation.
    ///
    /// [`Self::redeem_state`] then [`Self::complete_callback`]; a caller that
    /// must know the verified mobile redirect even when the exchange fails
    /// calls the two itself.
    ///
    /// # Errors
    /// Returns error if OAuth state is invalid/expired/reused or callback processing fails
    pub async fn handle_callback(
        &self,
        code: &str,
        state: &str,
        provider: &str,
    ) -> AppResult<OAuthCallbackResponse> {
        let parsed_state = self.redeem_state(state, provider).await?;
        self.complete_callback(code, provider, parsed_state).await
    }

    /// Exchange the authorization code of a flow whose state
    /// [`Self::redeem_state`] already redeemed, store the token, take a
    /// push-only provider account over from its other holders, and notify.
    ///
    /// # Errors
    /// Returns an error when the user or tenant cannot be resolved, the code
    /// exchange fails, the token cannot be stored, or another holder of a
    /// push-only provider account cannot be cleared (the token stays stored).
    #[tracing::instrument(
        skip(self, code, parsed_state),
        fields(
            provider = %provider,
            user_id = field::Empty,
            tenant_id = field::Empty,
        )
    )]
    pub async fn complete_callback(
        &self,
        code: &str,
        provider: &str,
        parsed_state: ParsedOAuthState,
    ) -> AppResult<OAuthCallbackResponse> {
        let user_id = parsed_state.user_id;
        // The shared-app pool member pinned at authorize (Strava). Used to
        // resolve the same client_id/secret at exchange and recorded on the
        // token so refresh uses that app's secret. `None` = env-default app.
        let oauth_app_client_id = parsed_state.oauth_app_client_id;
        let mobile_redirect_url = parsed_state.mobile_redirect_url;
        let flow_label = if mobile_redirect_url.is_some() {
            " (mobile flow)"
        } else {
            ""
        };

        info!("Processing OAuth callback for user {user_id} provider {provider}{flow_label}");

        // Get user and tenant from database
        let (user, tenant_id) = self
            .get_user_and_tenant(user_id, provider, parsed_state.tenant_id)
            .await?;

        // Record IDs on the current span so the NotifyLayer can attribute the
        // events of this callback without re-passing tenant/user fields.
        let span = Span::current();
        span.record("user_id", field::display(&user_id));
        span.record("tenant_id", field::display(&tenant_id));

        // The Strava tokens this connect replaces, read before the exchange so
        // the store lands only over the row read here (`strava_reconnect`).
        let storage_tenant = TenantId::parse_str(&tenant_id)
            .map_err(|_| AppError::internal(format!("Invalid tenant_id: {tenant_id}")))?;
        let replaced = ReplacedGrants::read(self, user_id, storage_tenant, provider).await;

        // Exchange OAuth code for access token (with PKCE if verifier was stored)
        // Pass tenant_id from state so exchange uses tenant-specific credentials if available
        let (token, budget) = self
            .exchange_oauth_code(
                code,
                provider,
                user_id,
                parsed_state.pkce_code_verifier.as_deref(),
                parsed_state.tenant_id,
                oauth_app_client_id.as_deref(),
            )
            .await?;

        info!("Successfully exchanged OAuth code for user {user_id} provider {provider}");

        // A token that arrived without its provider-side owner id gets it now,
        // so a provider push event can be routed to this user.
        let token = self
            .with_provider_user_id(provider, user_id, token, budget)
            .await;
        // A provider account that belonged to a deleted account is refused
        // until its tombstone is cleared; the grant just issued is withdrawn.
        self.refuse_tombstoned_account(
            user_id,
            storage_tenant,
            provider,
            &token,
            oauth_app_client_id.as_deref(),
        )
        .await?;

        // Persist token and dispatch all post-connection side effects. A failure
        // there still settles the grants: see `ReplacedGrants::abandon`.
        let attribution = oauth_app_client_id.as_deref();
        let expires_at = match self
            .finalize_oauth_connection(
                user_id,
                tenant_id,
                provider,
                &token,
                attribution,
                replaced.precondition(),
            )
            .await
        {
            Ok(expires_at) => expires_at,
            Err(error) => {
                replaced
                    .abandon(self, user_id, storage_tenant, &token, attribution)
                    .await;
                return Err(error);
            }
        };
        // Now that the token is durable, a move onto another Strava app
        // withdraws the grants it supersedes.
        replaced.revoke_superseded(self, attribution).await;
        // A push-only provider pushes one holder: this connect takes the
        // athlete's account over from any other Dravr account holding it.
        self.take_over_push_grant(user_id, storage_tenant, provider, &token)
            .await?;

        // notify: provider successfully linked. Fires after token persist +
        // notifications dispatch so a Slack ping only goes out for a usable link.
        // Warm the identity cache first — the enricher resolves user_email from
        // user_id, and this event is now the only connect notification, so
        // without it the ping would name the provider but not the athlete.
        cache_user_email(&user_id.to_string(), &user.email);
        provider_connected::announce(
            self.data.connect_log(),
            ProviderConnected {
                user_id,
                tenant_id: storage_tenant,
                backend: provider,
                via: ConnectVia::OAuth,
            },
        )
        .await;

        Ok(OAuthCallbackResponse {
            user_id: user_id.to_string(),
            provider: provider.to_owned(),
            expires_at: expires_at.map(Timestamp::to_rfc3339),
            scopes: token.scope.unwrap_or_else(|| "read".to_owned()),
            mobile_redirect_url,
            tenant_id: storage_tenant.to_string(),
        })
    }

    /// Persist the OAuth token and dispatch all post-connection side effects.
    ///
    /// Stores the token and the UI notification. The `provider.connected`
    /// notify event is raised by the caller, after this returns, so a Slack
    /// ping only goes out for a link that actually persisted.
    async fn finalize_oauth_connection(
        &self,
        user_id: uuid::Uuid,
        tenant_id: String,
        provider: &str,
        token: &OAuth2Token,
        oauth_app_client_id: Option<&str>,
        precondition: StorePrecondition,
    ) -> AppResult<Option<Timestamp>> {
        let expires_at = self
            .store_oauth_token(
                user_id,
                tenant_id,
                provider,
                token,
                oauth_app_client_id,
                precondition,
            )
            .await?;
        self.store_oauth_notification(user_id, provider, expires_at)
            .await?;

        // What the connect owes next (a backfill, or none for a provider that
        // pushes its data) is the callback handler's to start and to log; the
        // scheduler also picks this user up on its next cycle.

        Ok(expires_at)
    }

    /// Validate that the provider is registered, or — like `trainingpeaks`,
    /// which only a mirror serves — that a backend serving it is.
    pub(crate) fn validate_provider(&self, provider: &str) -> AppResult<()> {
        let registry = self.data.provider_registry();
        let serving = backend_resolver::serving_backends(provider);
        if registry.is_supported(provider) || serving.iter().any(|b| registry.is_supported(b)) {
            return Ok(());
        }
        Err(AppError::invalid_input(format!(
            "Unsupported provider: {provider}"
        )))
    }

    /// Exchange OAuth code for access token, using PKCE when a code verifier is available
    ///
    /// When `tenant_id` is provided, attempts to use tenant-specific OAuth credentials
    /// (`client_id`, `client_secret`) before falling back to environment configuration.
    async fn exchange_oauth_code(
        &self,
        code: &str,
        provider: &str,
        user_id: uuid::Uuid,
        pkce_code_verifier: Option<&str>,
        tenant_id: Option<uuid::Uuid>,
        oauth_app_client_id: Option<&str>,
    ) -> AppResult<(OAuth2Token, Option<RequestBudget>)> {
        let (oauth_config, daily_limit) = self
            .create_oauth_config_with_user(provider, user_id, tenant_id, oauth_app_client_id)
            .await?;
        // The budget of the app that signs the token, which its first calls
        // (the owner-id read) are admitted against.
        let budget = self
            .data
            .provider_registry()
            .request_budget(&oauth_config.client_id, daily_limit);
        let oauth_client = OAuth2Client::new(oauth_config)?;

        let token = if let Some(verifier) = pkce_code_verifier {
            // Use PKCE-enhanced token exchange when verifier was stored with the state
            let pkce = PkceParams {
                code_verifier: verifier.to_owned(),
                code_challenge: String::new(),
                code_challenge_method: "S256".to_owned(),
            };
            oauth_client
                .exchange_code_with_pkce(code, &pkce)
                .await
                .map_err(|e| code_exchange_failure(e, provider, user_id))?
        } else {
            oauth_client
                .exchange_code(code)
                .await
                .map_err(|e| code_exchange_failure(e, provider, user_id))?
        };

        Ok((token, budget))
    }

    /// Create `OAuth2` config with user-specific credential priority
    ///
    /// The client is the one [`issuing_client`] resolves: the Strava pool app
    /// `oauth_app_client_id` names (pinned at authorize for the exchange,
    /// recorded on the token for a revocation), else the user's own app, the
    /// tenant's credentials, then the environment. The endpoints, token URL
    /// and PKCE flag come from the provider's descriptor.
    ///
    /// This ensures the token exchange uses the same credentials as the authorization
    /// URL generation, preventing `client_id` mismatches that cause "invalid code" errors.
    /// The second value is the app's own daily request budget (a tenant's app).
    ///
    /// # Errors
    /// Returns error if provider is unsupported, a credential lookup fails, or
    /// no credentials are configured
    pub(crate) async fn create_oauth_config_with_user(
        &self,
        provider: &str,
        user_id: uuid::Uuid,
        tenant_id: Option<uuid::Uuid>,
        oauth_app_client_id: Option<&str>,
    ) -> AppResult<(OAuth2Config, Option<u32>)> {
        let descriptor = self
            .data
            .provider_registry()
            .get_descriptor(provider)
            .ok_or_else(|| AppError::invalid_input(format!("Unsupported provider: {provider}")))?;
        let endpoints = descriptor.oauth_endpoints().ok_or_else(|| {
            AppError::invalid_input(format!("Provider {provider} does not support OAuth"))
        })?;
        let params = descriptor.oauth_params().ok_or_else(|| {
            AppError::config(format!("Provider {provider} OAuth params not configured"))
        })?;

        let server = &self.config.oauth;
        let server_level = server.server_app(provider);
        let repos = self.data.repos();
        let client = issuing_client(
            IssuingLookup {
                user_id: Some(user_id),
                tenant_id: tenant_id.map(TenantId::from_uuid),
                provider,
                issuing_app: oauth_app_client_id,
                server,
            },
            repos.tenants.as_ref(),
            repos.oauth_tokens.as_ref(),
        )
        .await?;

        let ClientSettings {
            client_id,
            client_secret,
            redirect_uri,
            scope,
            daily_limit,
        } = self.client_settings(
            provider,
            client,
            descriptor,
            params.scope_separator,
            server_level,
        );

        let config = OAuth2Config {
            client_id,
            client_secret: SecretString::from(client_secret),
            auth_url: self.auth_url_for(provider, &endpoints),
            token_url: self.token_url_for(provider, &endpoints),
            redirect_uri,
            scopes: vec![scope],
            use_pkce: params.use_pkce,
        };
        Ok((config, daily_limit))
    }

    /// What `client` presents at `provider`: its id and secret, the redirect
    /// URI registered with it, and the scope it asks for.
    ///
    /// The authorize URL and the code exchange both read it, so the two name
    /// the same client and the same redirect URI, which RFC 6749 section
    /// 4.1.3 requires of the exchange.
    ///
    /// The server's app and an athlete's own app present this server's
    /// callback ([`provider_callback_uri`]), the only URL an authorization
    /// completes through: the redirect stored with an athlete's app is what
    /// a client once sent, and an old mobile build sent a retired domain.
    fn client_settings(
        &self,
        provider: &str,
        client: IssuingClient,
        descriptor: &dyn ProviderDescriptor,
        scope_separator: &str,
        server_level: &OAuthProviderConfig,
    ) -> ClientSettings {
        let callback_uri = || self.config.provider_callback_uri(provider);
        match client {
            IssuingClient::UserApp(app) => ClientSettings {
                client_id: app.client_id,
                client_secret: app.client_secret,
                redirect_uri: callback_uri(),
                scope: descriptor.default_scopes().join(scope_separator),
                daily_limit: None,
            },
            IssuingClient::Tenant(credentials) => ClientSettings {
                scope: credentials.scopes.join(scope_separator),
                daily_limit: Some(credentials.rate_limit_per_day),
                client_id: credentials.client_id,
                client_secret: credentials.client_secret,
                redirect_uri: credentials.redirect_uri,
            },
            IssuingClient::StravaPool {
                client_id,
                client_secret,
            }
            | IssuingClient::ServerLevel {
                client_id,
                client_secret,
            } => {
                // The server's own app asks for what its configuration names:
                // `PIERRE_<P>_SCOPES` when set, else the provider's defaults.
                ClientSettings {
                    client_id,
                    client_secret,
                    redirect_uri: callback_uri(),
                    scope: server_level.scopes.join(scope_separator),
                    daily_limit: None,
                }
            }
        }
    }

    /// Store OAuth token in database, over the row `precondition` names
    ///
    /// A token the provider issued without `expires_in` is stored without an
    /// expiry: it is valid until the athlete withdraws it (Intervals.icu issues
    /// no other kind). An invented expiry would read it as dead an hour later,
    /// with no refresh grant to renew it.
    async fn store_oauth_token(
        &self,
        user_id: uuid::Uuid,
        tenant_id: String,
        provider: &str,
        token: &OAuth2Token,
        oauth_app_client_id: Option<&str>,
        precondition: StorePrecondition,
    ) -> AppResult<Option<Timestamp>> {
        let expires_at = token.expires_at;

        let user_oauth_token = UserOAuthToken {
            id: uuid::Uuid::new_v4().to_string(),
            user_id,
            tenant_id,
            provider: provider.to_owned(),
            access_token: token.access_token.clone(),
            refresh_token: token.refresh_token.clone(),
            token_type: token.token_type.clone(),
            expires_at,
            scope: token.scope.clone(),
            // Provider-side owner id (Strava athlete id) captured at token
            // exchange. Persisting it lets provider push events (e.g.
            // Strava webhooks) be routed to the single owning user.
            provider_user_id: token.provider_user_id.clone(),
            // Which shared-app pool member issued this token (pinned at authorize)
            // so refresh resolves the matching secret. `None` = env-default app.
            oauth_app_client_id: oauth_app_client_id.map(str::to_owned),
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        };

        strava_reconnect::store_guarded(
            self.data.repos().oauth_tokens.as_ref(),
            &user_oauth_token,
            precondition,
        )
        .await?;

        // Register provider connection alongside the OAuth token
        let raw_tenant = &user_oauth_token.tenant_id;
        let connection_tenant_id = TenantId::parse_str(raw_tenant).map_err(|_| {
            AppError::internal(format!("Invalid tenant_id in OAuth token: {raw_tenant}"))
        })?;
        // A coaching platform the athlete now connects themselves takes the
        // place of a link their group coach read them through, and a roster
        // read through the credential this one replaces is dropped.
        if coach_platform(self.data.provider_registry(), provider).is_some() {
            supersede_delegated_link(
                self.data.repos(),
                self.data.provider_purge()?,
                user_id,
                connection_tenant_id,
                provider,
            )
            .await?;
            forget_coach_roster(self.data.cache(), user_id, connection_tenant_id, provider).await;
        }
        self.data
            .repos()
            .provider_connections
            .register_connection(
                user_id,
                connection_tenant_id,
                provider,
                &ConnectionType::OAuth,
                None,
            )
            .await
            .map_err(|e| {
                AppError::database(format!("Failed to register provider connection: {e}"))
            })?;

        Ok(expires_at)
    }

    /// Store OAuth notification in database
    async fn store_oauth_notification(
        &self,
        user_id: uuid::Uuid,
        provider: &str,
        expires_at: Option<Timestamp>,
    ) -> AppResult<()> {
        let notification_id = self
            .data
            .repos()
            .notifications
            .store(
                user_id,
                provider,
                true,
                "OAuth authorization completed successfully",
                expires_at.map(Timestamp::to_rfc3339).as_deref(),
            )
            .await
            .map_err(|e| AppError::database(format!("Failed to store OAuth notification: {e}")))?;

        info!(
            "Created OAuth completion notification {} for user {} provider {}",
            notification_id, user_id, provider
        );

        Ok(())
    }

    /// Disconnect OAuth provider for user
    ///
    /// The domain chokepoint for provider disconnects: every surface (REST
    /// route, chat tool loop, `/mcp` + SSE carve-out) funnels here, so the
    /// backend resolution, the lockstep deletes and the `provider.disconnected`
    /// notify event cannot drift apart per transport; `reason` says on that
    /// event who asked. Returns what the provider said about the grant, which
    /// never blocks the local deletion.
    ///
    /// Safe to repeat: a pair none of whose backends is still held
    /// (`provider_revocation::backend_held`) is left alone, with no
    /// revocation, purge or event, and answers
    /// [`RevocationOutcome::NoGrant`](provider_revocation::RevocationOutcome::NoGrant).
    /// A disconnect that failed part way leaves a connection row standing, so
    /// its retry clears the pair again. Disconnects of one pair arriving at
    /// once are serialised by its clear lock, on every instance
    /// ([`lock_clear`](pierre_database::repositories::ProviderConnectionRepository::lock_clear)):
    /// one clears and emits, the others wait and find nothing held.
    ///
    /// # Errors
    /// Returns error if provider is unsupported or disconnection fails
    pub async fn disconnect_provider(
        &self,
        user_id: uuid::Uuid,
        provider: &str,
        active_tenant_id: Option<uuid::Uuid>,
        reason: DisconnectReason,
    ) -> AppResult<provider_revocation::RevocationOutcome> {
        debug!(
            "Processing OAuth provider disconnect for user {} provider {}",
            user_id, provider
        );

        // Validate provider is supported
        self.validate_provider(provider)?;

        // The tenant the caller resolved for the request; this service selects none.
        let tenant_id = active_tenant_id.map(TenantId::from_uuid).ok_or_else(|| {
            AppError::auth_invalid("No active tenant in session — cannot disconnect provider")
        })?;

        let user_facing = backend_resolver::user_facing_name(provider).to_owned();
        let backends = disconnected_backends(provider, reason);

        // A pair with no backend held has nothing to clear: a repeat press, or
        // a provider never connected. Clearing it again would re-run the
        // revocation and the purge and count a second `provider.disconnected`
        // (carnet#1838). Read without the lock, so a repeat takes none.
        let (held, _) = self.split_held(user_id, tenant_id, &backends).await?;
        if held.is_empty() {
            debug!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                provider = %user_facing,
                reason = reason.as_str(),
                "Disconnect found no backend of the provider held; nothing to clear"
            );
            return Ok(provider_revocation::RevocationOutcome::NoGrant);
        }

        let Some(outcomes) = self
            .clear_if_held(
                user_id,
                tenant_id,
                provider,
                &user_facing,
                &backends,
                reason,
            )
            .await?
        else {
            return Ok(provider_revocation::RevocationOutcome::NoGrant);
        };

        // notify: provider revoked. Emitted here rather than on any transport
        // so chat/MCP disconnects count the same as REST ones, and carries
        // user_id/tenant_id inline (the user-facing provider name, not the
        // mirror backend) because the messaging ingress span has neither and
        // the PostHog sink drops events it cannot attribute.
        info!(
            target: "notify",
            event = "provider.disconnected",
            provider = %user_facing,
            user_id = %user_id,
            tenant_id = %tenant_id,
            reason = reason.as_str(),
            "user disconnected fitness provider"
        );

        Ok(provider_revocation::RevocationOutcome::combine(outcomes))
    }

    /// Clear the pair under its clear lock, or `None` when none of
    /// `backends` is held any more (a concurrent disconnect cleared it).
    ///
    /// The lock is held across the second read of what is held and the
    /// clear, on every instance: a disconnect racing this one waits, then
    /// reads nothing held.
    async fn clear_if_held(
        &self,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        requested: &str,
        user_facing: &str,
        backends: &[String],
        reason: DisconnectReason,
    ) -> AppResult<Option<Vec<provider_revocation::RevocationOutcome>>> {
        let lock = self
            .data
            .repos()
            .provider_connections
            .lock_clear(user_id, tenant_id, user_facing)
            .await?;
        let (held, rowless) = self.split_held(user_id, tenant_id, backends).await?;
        if held.is_empty() {
            drop(lock);
            debug!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                provider = %user_facing,
                reason = reason.as_str(),
                "Disconnect waited behind a concurrent one that cleared the provider; nothing to clear"
            );
            return Ok(None);
        }
        // The backends the user does not hold are cleared first, for the rows
        // filed under their key: should one of their purges fail, the held
        // backends' connection rows still stand, so the retry runs again.
        let outcomes = self
            .clear_in_order(user_id, tenant_id, rowless.into_iter().chain(held), reason)
            .await?;
        Self::refuse_survivors(
            &self.data,
            user_id,
            tenant_id,
            requested,
            user_facing,
            backends,
        )
        .await?;
        drop(lock);
        Ok(Some(outcomes))
    }

    /// Split `backends` into those the user still holds in `tenant_id` and
    /// those holding no row, in their order.
    async fn split_held<'a>(
        &self,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        backends: &'a [String],
    ) -> AppResult<(Vec<&'a String>, Vec<&'a String>)> {
        let mut held = Vec::with_capacity(backends.len());
        let mut rowless = Vec::with_capacity(backends.len());
        for backend in backends {
            if provider_revocation::backend_held(&self.data, user_id, tenant_id, backend).await? {
                held.push(backend);
            } else {
                rowless.push(backend);
            }
        }
        Ok((held, rowless))
    }

    /// Clear each of `backends` in the order given, stopping at the first
    /// that fails, and collect what each provider said about its grant.
    async fn clear_in_order<'a>(
        &self,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        backends: impl Iterator<Item = &'a String>,
        reason: DisconnectReason,
    ) -> AppResult<Vec<provider_revocation::RevocationOutcome>> {
        let mut outcomes = Vec::new();
        for backend in backends {
            outcomes.push(
                provider_revocation::clear_backend(
                    self, &self.data, user_id, tenant_id, backend, reason,
                )
                .await?,
            );
        }
        Ok(outcomes)
    }

    /// Refuse to report a disconnect whose backends still hold rows.
    ///
    /// The post-condition proves the state changed before success is reported
    /// (see `surviving_rows` for why a false success is invisible otherwise).
    /// Logged at ERROR, not WARN, because the alert policy filters
    /// `severity>=ERROR` — a WARN would reach nobody.
    async fn refuse_survivors(
        data: &DataContext,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        requested: &str,
        user_facing: &str,
        backends: &[String],
    ) -> AppResult<()> {
        let survivors =
            provider_revocation::surviving_rows(data, user_id, tenant_id, backends).await;
        if survivors.is_empty() {
            return Ok(());
        }
        error!(
            requested = %requested,
            user_facing = %user_facing,
            user_id = %user_id,
            tenant_id = %tenant_id,
            survivors = ?survivors,
            "disconnect deleted its backends but rows survived — refusing to report success the client would render as disconnected"
        );
        Err(AppError::internal(format!(
            "Disconnect of {user_facing} did not clear every stored credential"
        )))
    }

    /// Generate OAuth authorization URL for provider
    ///
    /// The one authorize builder every surface (web launch, mobile init, the
    /// chat connect tool, hosted connect) mints through. The client is the one
    /// [`authorizing_client`] resolves (the user's own app, the tenant's
    /// credentials, for Strava the shared-pool seat, then the server-level
    /// app), presented with the same id, redirect URI and scope the code
    /// exchange will present; the endpoints and PKCE flag come from the
    /// provider's descriptor.
    ///
    /// Stores the OAuth state server-side with TTL for CSRF protection, and generates
    /// PKCE parameters when the provider declares `use_pkce=true`. What else the
    /// flow's starter asks of it — a post-OAuth return URL — rides
    /// [`AuthUrlOptions`].
    ///
    /// # Errors
    /// Returns error if provider is unsupported or OAuth credentials not configured
    pub async fn get_auth_url(
        &self,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        provider: &str,
        options: AuthUrlOptions<'_>,
    ) -> AppResult<OAuthAuthorizationResponse> {
        // Get provider descriptor from registry
        let descriptor = self
            .data
            .provider_registry()
            .get_descriptor(provider)
            .ok_or_else(|| AppError::invalid_input(format!("Unsupported provider: {provider}")))?;

        // Get OAuth endpoints and params from descriptor
        let endpoints = descriptor.oauth_endpoints().ok_or_else(|| {
            AppError::invalid_input(format!("Provider {provider} does not support OAuth"))
        })?;
        let params = descriptor.oauth_params().ok_or_else(|| {
            AppError::config(format!("Provider {provider} OAuth params not configured"))
        })?;

        // The client this authorization runs under, resolved in the order the
        // code exchange resolves it, so the two name the same client.
        let server = &self.config.oauth;
        let server_level = server.server_app(provider);
        let repos = self.data.repos();
        let (client, oauth_app_attribution) = authorizing_client(
            user_id,
            tenant_id,
            provider,
            server,
            repos.tenants.as_ref(),
            repos.oauth_tokens.as_ref(),
        )
        .await?;
        let ClientSettings {
            client_id,
            client_secret,
            redirect_uri,
            scope,
            ..
        } = self.client_settings(
            provider,
            client,
            descriptor,
            params.scope_separator,
            server_level,
        );

        // The state the provider sees is opaque: everything the callback needs
        // (the user, the tenant, the return URL) lives in the row it redeems.
        let state = opaque_state();

        // The same configuration the code exchange presents. Its builder
        // sends the challenge, and the verifier is kept below, only when the
        // provider uses PKCE; the provider's own parameters ride last.
        let oauth_config = OAuth2Config {
            client_id,
            client_secret,
            auth_url: self.auth_url_for(provider, &endpoints),
            token_url: self.token_url_for(provider, &endpoints),
            redirect_uri: redirect_uri.clone(),
            scopes: vec![scope.clone()],
            use_pkce: params.use_pkce,
        };
        let pkce = PkceParams::generate();
        let authorization_url =
            oauth_config.authorization_url(&state, &pkce, params.additional_auth_params)?;

        // Store state server-side for CSRF protection with 10-minute TTL.
        // The code_challenge field stores the PKCE code_verifier (needed during
        // token exchange to prove we initiated the authorization request).
        let now = Timestamp::now();
        let client_state = OAuthClientState {
            state: state.clone(),
            provider: provider.to_owned(),
            user_id: Some(user_id),
            tenant_id: Some(tenant_id.to_string()),
            redirect_uri,
            scope: Some(scope).filter(|scope| !scope.is_empty()),
            pkce_code_verifier: params.use_pkce.then_some(pkce.code_verifier),
            oauth_app_client_id: oauth_app_attribution,
            return_redirect: options.return_redirect.map(str::to_owned),
            created_at: now,
            expires_at: now + Elapsed::minutes(10),
            used: false,
        };

        self.data
            .repos()
            .oauth_client_state
            .store_oauth_client_state(&client_state)
            .await
            .map_err(|e| {
                error!("Failed to store OAuth state for CSRF protection: {}", e);
                AppError::internal(format!("Failed to initiate OAuth flow: {e}"))
            })?;

        debug!(
            "Generated OAuth authorization URL for user {} tenant {} provider {}",
            user_id, tenant_id, provider
        );

        Ok(OAuthAuthorizationResponse {
            authorization_url,
            state,
            instructions: format!("Click the link to authorize {provider} access"),
            expires_in_minutes: 10,
        })
    }

    /// Get connection status for all providers for a user
    ///
    /// Uses `provider_connections` table as the single source of truth.
    /// For OAuth connections, also looks up token expiry and scope info.
    ///
    /// # Errors
    /// Returns error if database operation fails
    pub async fn get_connection_status(
        &self,
        user_id: uuid::Uuid,
    ) -> AppResult<Vec<ConnectionStatus>> {
        debug!("Getting provider connection status for user {}", user_id);

        // Get all provider connections (cross-tenant view)
        let connections = self
            .data
            .repos()
            .provider_connections
            .get_for_user(user_id, None)
            .await
            .map_err(|e| AppError::database(format!("Failed to get provider connections: {e}")))?;

        // For OAuth connections, look up token expiry/scope info
        let oauth_tokens = self
            .data
            .repos()
            .oauth_tokens
            .get_tokens(user_id, None)
            .await
            .unwrap_or_default();

        let token_map: HashMap<String, &UserOAuthToken> = oauth_tokens
            .iter()
            .map(|t| (t.provider.clone(), t))
            .collect();

        let mut providers_seen = HashSet::new();
        let mut statuses = Vec::new();

        // Build status for each connected provider
        for conn in &connections {
            if providers_seen.insert(conn.provider.clone()) {
                let (expires_at, scopes) = if conn.connection_type == ConnectionType::OAuth {
                    // Look up OAuth token details for expiry/scope info
                    token_map.get(&conn.provider).map_or((None, None), |t| {
                        (t.expires_at.map(Timestamp::to_rfc3339), t.scope.clone())
                    })
                } else {
                    (None, None)
                };

                statuses.push(ConnectionStatus {
                    provider: conn.provider.clone(),
                    connected: true,
                    connection_type: Some(conn.connection_type.as_str().to_owned()),
                    expires_at,
                    scopes,
                });
            }
        }

        // Add default disconnected status for all registered OAuth providers not in connections
        for provider_name in self.data.provider_registry().oauth_providers() {
            if !providers_seen.contains(provider_name) {
                statuses.push(ConnectionStatus {
                    provider: provider_name.to_owned(),
                    connected: false,
                    connection_type: None,
                    expires_at: None,
                    scopes: None,
                });
            }
        }

        Ok(statuses)
    }
}

// ---------------------------------------------------------------------------
// Helper functions used by OAuth handlers
// ---------------------------------------------------------------------------

/// Retrieve user from database with proper error handling
///
/// # Errors
/// Returns `AppError::not_found` when the user does not exist, or
/// `AppError::database` when the underlying repository call fails.
pub async fn get_user_for_oauth(
    users: &dyn UserRepository,
    user_id: uuid::Uuid,
) -> Result<User, AppError> {
    match users.get_global(user_id).await {
        Ok(Some(user)) => Ok(user),
        Ok(None) => {
            error!("User {} not found in database", user_id);
            Err(AppError::not_found("User account not found"))
        }
        Err(e) => {
            error!("Failed to get user {} for OAuth: {}", user_id, e);
            Err(AppError::database(format!(
                "Failed to retrieve user information: {e}"
            )))
        }
    }
}

/// The error a failed authorization-code exchange surfaces as, logged at the
/// level its cause deserves.
///
/// The provider refusing the code (expired, reused, forged) is the caller's
/// and passes through as the refusal it is. Anything else is the provider or
/// this server failing, and pages.
fn code_exchange_failure(error: AppError, provider: &str, user_id: uuid::Uuid) -> AppError {
    if error.is_server_fault() {
        error!("OAuth token exchange failed for {provider} - user_id: {user_id}, error: {error}");
        AppError::internal(format!("Failed to exchange OAuth code for token: {error}"))
    } else {
        warn!("OAuth token exchange refused for {provider} - user_id: {user_id}, error: {error}");
        error
    }
}

/// Categorize OAuth errors for better user messaging
///
/// A provider account a deleted account's tombstone refused is reported by
/// its machine-readable code alone ([`TOMBSTONED_ERROR_CODE`]): the clients
/// render that refusal's text from their string catalogue.
#[must_use]
pub fn categorize_oauth_error(error: &AppError) -> (&'static str, Option<&'static str>) {
    let error_str = error.to_string().to_lowercase();

    if refused_tombstone_id(error).is_some() {
        (TOMBSTONED_ERROR_CODE, None)
    } else if error_str.contains("jwt") && error_str.contains("expired") {
        (
            "Your session has expired",
            Some("Please log in again to continue with OAuth authorization"),
        )
    } else if error_str.contains("jwt") && error_str.contains("invalid signature") {
        (
            "Invalid authentication token",
            Some("The authentication token signature is invalid. This may happen if the server's secret key has changed. Please log in again."),
        )
    } else if error_str.contains("jwt") && error_str.contains("malformed") {
        (
            "Malformed authentication token",
            Some("The authentication token format is invalid. Please log in again."),
        )
    } else if error_str.contains("jwt") {
        (
            "Authentication token validation failed",
            Some("There was an issue validating your authentication token. Please log in again."),
        )
    } else if error_str.contains("user not found") {
        (
            "User account not found",
            Some("The user account associated with this OAuth request could not be found."),
        )
    } else if error_str.contains("tenant") {
        (
            "Tenant configuration error",
            Some("There was an issue with your account's tenant configuration. Please contact support."),
        )
    } else if error_str.contains("oauth code") || error_str.contains("token exchange") {
        (
            "OAuth token exchange failed",
            Some("Failed to exchange the authorization code for an access token. The provider may have rejected the request."),
        )
    } else if error_str.contains("state parameter") {
        (
            "Invalid OAuth state",
            Some("The OAuth state parameter is invalid or has been tampered with. This is a security measure to prevent CSRF attacks."),
        )
    } else {
        (
            "OAuth authorization failed",
            Some("An unexpected error occurred during the OAuth authorization process."),
        )
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::constants::oauth::providers as oauth_providers;

    use super::{disconnected_backends, DisconnectReason};

    /// The athlete's disconnect clears the pair; a reclaim, a revocation or a
    /// takeover withdraws the grant it names and keeps the session
    /// (carnet#1494).
    #[test]
    fn only_the_athlete_or_an_admin_clears_the_whole_pair() {
        for reason in [DisconnectReason::Athlete, DisconnectReason::Admin] {
            assert_eq!(
                disconnected_backends(oauth_providers::STRAVA, reason),
                [oauth_providers::STRAVA, oauth_providers::SCIOTTE],
                "bug: a {reason:?} disconnect leaves half the card connected"
            );
        }
        for reason in [
            DisconnectReason::SeatReclaim,
            DisconnectReason::ProviderRevoked,
            DisconnectReason::TakenOver,
        ] {
            assert_eq!(
                disconnected_backends(oauth_providers::STRAVA, reason),
                [oauth_providers::STRAVA],
                "bug: a {reason:?} disconnect takes the athlete's session with the grant"
            );
        }
    }
}

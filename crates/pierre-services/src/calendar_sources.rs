// ABOUTME: Calendar sources: connecting a Google account Dravr reads, and keeping its access token fresh (carnet#2035)
// ABOUTME: Its own connection model, never the fitness-provider registry; reuses only the generic OAuth pieces
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Calendar sources.
//!
//! An athlete connects the calendars Dravr reads when it plans. These are not
//! fitness connections: the provider registry, `provider_connections` and
//! `user_oauth_tokens` take every row for a training-data source, so a
//! calendar never enters them. What a calendar connect shares with a provider
//! connect is generic: the opaque state row with its PKCE verifier
//! ([`OAuthClientStateRepository`](pierre_database::repositories::OAuthClientStateRepository)),
//! the code exchange and the refresh grant ([`OAuth2Client`]), the redirect
//! allowlist, and the Google web client sign-in already uses, so there is one
//! consent screen to verify.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::oauth2_client::{OAuth2Client, OAuth2Config, OAuthClientState, PkceParams};
use pierre_config::environment::ServerConfig;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::TenantId;
use pierre_database::repositories::{
    CalendarCredentials, CalendarSource, CalendarSourceKind, CalendarSourceStatus,
    NewCalendarSource,
};
use pierre_database::RepositoryRegistry;
use pierre_external::google_calendar::revoke_google_grant;
pub use pierre_external::google_calendar::{
    CalendarInfo, GoogleCalendarClient, GOOGLE_CALENDAR_API, GOOGLE_REVOKE_ENDPOINT,
};
use secrecy::SecretString;
use tracing::{info, warn};
use uuid::Uuid;

use crate::oauth_flow::opaque_state;
use crate::oauth_redirects::is_allowed_redirect_url;

/// What Dravr asks Google for: the list of calendars and their events, read
/// only. Nothing that writes, and no contacts or mail.
pub const GOOGLE_CALENDAR_SCOPES: [&str; 2] = [
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "https://www.googleapis.com/auth/calendar.events.readonly",
];

/// How long an athlete has between starting a connect and Google sending
/// them back.
const STATE_LIFETIME: Elapsed = Elapsed::minutes(10);

/// An access token this close to its expiry is refreshed before use, so it
/// cannot lapse between the check and the read.
const EXPIRY_MARGIN: Elapsed = Elapsed::minutes(2);

/// The path a provider sends the athlete back to, followed by the kind.
pub const CALLBACK_PATH: &str = "/api/calendar-sources/callback";

/// The provider name a calendar connect's state row is filed under: apart
/// from every fitness provider's, so neither flow can redeem the other's.
#[must_use]
pub const fn state_provider(kind: CalendarSourceKind) -> &'static str {
    match kind {
        CalendarSourceKind::Google => "calendar_google",
        CalendarSourceKind::Microsoft => "calendar_microsoft",
        CalendarSourceKind::Link => "calendar_link",
    }
}

/// The Google Calendar client calendar reads go through: Google's own API,
/// or the base the configuration names (`GOOGLE_CALENDAR_API_BASE`), which
/// only a test sets, to a local stand-in.
#[must_use]
pub fn google_calendar_client(config: &ServerConfig) -> GoogleCalendarClient {
    config
        .external_services
        .google_calendar_api_base
        .as_deref()
        .map_or_else(GoogleCalendarClient::new, GoogleCalendarClient::with_base)
}

/// Where `kind`'s provider sends the athlete back: under the server's public
/// URL (`BASE_URL`), else this host's own port. Registered on the provider's
/// client exactly as written.
#[must_use]
pub fn callback_uri(config: &ServerConfig, kind: CalendarSourceKind) -> String {
    let base = if config.base_url.trim().is_empty() {
        format!("http://localhost:{}", config.http_port)
    } else {
        config.base_url.trim_end_matches('/').to_owned()
    };
    format!("{base}{CALLBACK_PATH}/{}", kind.as_str())
}

/// The OAuth client a `kind` connect and refresh run under.
///
/// # Errors
/// A configuration error when Google's client is not configured, and an
/// invalid-input error for a kind that cannot be connected yet.
fn oauth_config(config: &ServerConfig, kind: CalendarSourceKind) -> AppResult<OAuth2Config> {
    match kind {
        CalendarSourceKind::Google => {
            let google = config
                .oauth2_server
                .google_sign_in
                .as_deref()
                .ok_or_else(|| {
                    AppError::config(
                    "Google calendars need GOOGLE_OAUTH_CLIENT_ID and GOOGLE_OAUTH_CLIENT_SECRET",
                )
                })?;
            Ok(OAuth2Config {
                client_id: google.client_id.clone(),
                client_secret: google.client_secret.clone(),
                auth_url: google.authorization_endpoint.clone(),
                token_url: google.token_endpoint.clone(),
                redirect_uri: callback_uri(config, kind),
                scopes: GOOGLE_CALENDAR_SCOPES.map(str::to_owned).to_vec(),
                use_pkce: true,
            })
        }
        CalendarSourceKind::Microsoft | CalendarSourceKind::Link => Err(AppError::invalid_input(
            format!("{} calendars cannot be connected yet", kind.as_str()),
        )),
    }
}

/// Whether a return URL is on the redirect allowlist.
fn is_allowed_return(config: &ServerConfig, url: &str) -> bool {
    is_allowed_redirect_url(
        url,
        &config.base_url,
        &config.security.allowed_mobile_redirect_origins,
    )
}

/// Start connecting a `kind` account for `user_id`: store the state row and
/// return the URL to send the athlete to.
///
/// `return_redirect` is where the callback sends the athlete afterwards (the
/// iPhone app's URL); it must be on the redirect allowlist.
///
/// # Errors
/// An invalid-input error for a return URL off the allowlist or a kind that
/// cannot be connected yet, a configuration error when the provider's client
/// is missing, and a database error when the state row cannot be stored.
pub async fn start_connect(
    repos: &RepositoryRegistry,
    config: &ServerConfig,
    tenant: TenantId,
    user_id: Uuid,
    kind: CalendarSourceKind,
    return_redirect: Option<&str>,
) -> AppResult<String> {
    if let Some(url) = return_redirect {
        if !is_allowed_return(config, url) {
            return Err(AppError::invalid_input(
                "That return address is not allowed",
            ));
        }
    }
    let oauth = oauth_config(config, kind)?;
    let pkce = PkceParams::generate();
    let state = opaque_state();
    let now = Timestamp::now();
    repos
        .oauth_client_state
        .store_oauth_client_state(&OAuthClientState {
            state: state.clone(),
            provider: state_provider(kind).to_owned(),
            user_id: Some(user_id),
            tenant_id: Some(tenant.to_string()),
            redirect_uri: oauth.redirect_uri.clone(),
            scope: Some(oauth.scopes.join(" ")),
            pkce_code_verifier: Some(pkce.code_verifier.clone()),
            oauth_app_client_id: None,
            return_redirect: return_redirect.map(str::to_owned),
            created_at: now,
            expires_at: now + STATE_LIFETIME,
            used: false,
        })
        .await?;
    // offline: a refresh token, so Dravr can read again tomorrow; consent:
    // Google sends a refresh token only when it shows the consent screen,
    // and a reconnect needs one too.
    oauth.authorization_url(
        &state,
        &pkce,
        &[
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("include_granted_scopes", "true"),
        ],
    )
}

/// A finished connect.
#[derive(Debug)]
pub struct Connected {
    /// The source the account is stored as.
    pub source_id: String,
    /// The tenant it is stored under.
    pub tenant: TenantId,
    /// The athlete it belongs to.
    pub user_id: Uuid,
    /// Where to send the athlete, when the start named an allowed place.
    pub return_redirect: Option<String>,
}

/// Finish a connect: redeem the state, exchange the code, store the account.
///
/// The account's calendars are listed and every suggested one counted. A
/// reconnect of an account already stored keeps the athlete's earlier choice.
///
/// # Errors
/// An invalid-input error for a state that is unknown, spent or expired,
/// [`AppError::auth_invalid`] when the provider refuses the code, and the
/// provider's or the database's error otherwise.
pub async fn finish_connect(
    repos: &RepositoryRegistry,
    config: &ServerConfig,
    google: &GoogleCalendarClient,
    kind: CalendarSourceKind,
    state: &str,
    code: &str,
) -> AppResult<Connected> {
    let now = Timestamp::now();
    let row = repos
        .oauth_client_state
        .consume_oauth_client_state(state, state_provider(kind), now)
        .await?
        .ok_or_else(|| {
            AppError::invalid_input("This connection has expired; start again from Settings")
        })?;
    let user_id = row
        .user_id
        .ok_or_else(|| AppError::invalid_input("This connection names no athlete"))?;
    let tenant = row
        .tenant_id
        .as_deref()
        .ok_or_else(|| AppError::invalid_input("This connection names no tenant"))
        .and_then(|tenant| {
            TenantId::parse_str(tenant)
                .map_err(|e| AppError::invalid_input(format!("This connection's tenant: {e}")))
        })?;
    let verifier = row
        .pkce_code_verifier
        .ok_or_else(|| AppError::invalid_input("This connection carries no PKCE verifier"))?;
    let return_redirect = row
        .return_redirect
        .filter(|url| is_allowed_return(config, url));

    let client = OAuth2Client::new(OAuth2Config {
        redirect_uri: row.redirect_uri,
        ..oauth_config(config, kind)?
    })?;
    let token = client
        .exchange_code_with_pkce(
            code,
            &PkceParams {
                code_verifier: verifier,
                code_challenge: String::new(),
                code_challenge_method: "S256".to_owned(),
            },
        )
        .await?;
    if token.refresh_token.is_none() {
        // Without one Dravr could read for an hour and then never again.
        warn!(
            kind = kind.as_str(),
            "calendar connect returned no refresh token"
        );
    }

    let account = google.primary_calendar_id(&token.access_token).await?;
    let selected: Vec<String> = google
        .list_calendars(&token.access_token)
        .await?
        .into_iter()
        .filter(|calendar| calendar.suggested)
        .map(|calendar| calendar.id)
        .collect();
    let credentials = CalendarCredentials {
        access_token: Some(token.access_token),
        access_expires_at: token.expires_at,
        refresh_token: token.refresh_token,
        link_url: None,
    };
    let source_id = repos
        .calendar_sources
        .connect_calendar_source(
            tenant,
            user_id,
            &NewCalendarSource {
                kind,
                account_id: &account,
                account_hint: &account,
                credentials: &credentials,
                selected_calendars: &selected,
            },
            now,
        )
        .await?;
    // `user_id`/`tenant_id` ride inline because the PostHog sink drops events
    // it cannot attribute. Never provider.connected: that is the onboarding
    // funnel's connect step, and a calendar is not a fitness source.
    info!(
        target: "notify",
        event = "calendar.connected",
        kind = kind.as_str(),
        calendars = selected.len(),
        user_id = %user_id,
        tenant_id = %tenant,
        "athlete connected a calendar source"
    );
    Ok(Connected {
        source_id,
        tenant,
        user_id,
        return_redirect,
    })
}

/// An access token for `source` that works now: the stored one while it has
/// time left, else a refreshed one, stored over the revision this read.
///
/// A refresh the provider refuses moves the source to
/// [`CalendarSourceStatus::NeedsReauth`], once, and returns the refusal: the
/// athlete reconnects it. A refresh that lost the store to a concurrent one
/// still returns its own token, which works; the winner's pair is the one
/// kept.
///
/// # Errors
/// [`AppError::auth_invalid`] when the source cannot be refreshed, and the
/// provider's or the database's error otherwise.
pub async fn fresh_access_token(
    repos: &RepositoryRegistry,
    config: &ServerConfig,
    tenant: TenantId,
    user_id: Uuid,
    source: &CalendarSource,
) -> AppResult<SecretString> {
    let now = Timestamp::now();
    if let (Some(token), Some(expires_at)) = (
        source.credentials.access_token.as_ref(),
        source.credentials.access_expires_at,
    ) {
        if expires_at > now + EXPIRY_MARGIN {
            return Ok(token.clone());
        }
    }
    let Some(refresh_token) = source.credentials.refresh_token.as_ref() else {
        mark_needs_reauth(repos, tenant, user_id, source, "no refresh token").await;
        return Err(AppError::auth_invalid("This calendar must be reconnected"));
    };
    let client = OAuth2Client::new(oauth_config(config, source.kind)?)?;
    let token = match client.refresh_access_token(refresh_token).await {
        Ok(token) => token,
        Err(e) if e.code == ErrorCode::AuthInvalid => {
            mark_needs_reauth(repos, tenant, user_id, source, "refresh refused").await;
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    let stored = CalendarCredentials {
        access_token: Some(token.access_token.clone()),
        access_expires_at: token.expires_at,
        refresh_token: token.refresh_token,
        link_url: None,
    };
    let landed = repos
        .calendar_sources
        .swap_calendar_tokens(tenant, user_id, &source.id, source.revision, &stored, now)
        .await?;
    if !landed {
        info!(source = %source.id, "a concurrent refresh stored its tokens first");
    }
    Ok(token.access_token)
}

/// The calendars of one connected account, read live, for the athlete to
/// choose among. A source that cannot be read answers its refusal.
///
/// # Errors
/// As [`fresh_access_token`], Google's error when the list fails, and an
/// invalid-input error for a kind this build cannot read.
pub async fn source_calendars(
    repos: &RepositoryRegistry,
    config: &ServerConfig,
    google: &GoogleCalendarClient,
    tenant: TenantId,
    user_id: Uuid,
    source: &CalendarSource,
) -> AppResult<Vec<CalendarInfo>> {
    match source.kind {
        CalendarSourceKind::Google => {
            let token = fresh_access_token(repos, config, tenant, user_id, source).await?;
            google.list_calendars(&token).await
        }
        CalendarSourceKind::Microsoft | CalendarSourceKind::Link => Err(AppError::invalid_input(
            format!("{} calendars cannot be read yet", source.kind.as_str()),
        )),
    }
}

/// Forget a source and withdraw its grant at the provider.
///
/// The grant is withdrawn at `revoke_endpoint` (Google's,
/// [`GOOGLE_REVOKE_ENDPOINT`], except in tests), then the source and its
/// credentials are deleted. A provider that cannot be reached does not keep
/// the source: the athlete asked for it gone, and the grant is listed in their
/// Google account for them to remove. Returns whether there was one.
///
/// # Errors
/// The database's error.
pub async fn disconnect(
    repos: &RepositoryRegistry,
    revoke_endpoint: &str,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
) -> AppResult<bool> {
    let Some(source) = repos
        .calendar_sources
        .get_calendar_source(tenant, user_id, id)
        .await?
    else {
        return Ok(false);
    };
    withdraw_grant(revoke_endpoint, &source).await;
    let deleted = repos
        .calendar_sources
        .delete_calendar_source(tenant, user_id, id)
        .await?;
    if deleted {
        info!(
            target: "notify",
            event = "calendar.disconnected",
            kind = source.kind.as_str(),
            user_id = %user_id,
            tenant_id = %tenant,
            "athlete disconnected a calendar source"
        );
    }
    Ok(deleted)
}

/// Withdraw the grant of every calendar source `user_id` holds, in every
/// tenant, before an account delete removes the rows.
///
/// Best-effort: an unreadable list or an unreachable provider is logged and
/// the deletion goes on, as the athlete asked; the grant then stays listed
/// in their Google account for them to remove.
pub async fn withdraw_all_grants(repos: &RepositoryRegistry, revoke_endpoint: &str, user_id: Uuid) {
    let tenants = match repos.tenants.list_for_user(user_id).await {
        Ok(tenants) => tenants,
        Err(e) => {
            warn!(user_id = %user_id, error = %e, "could not list the tenants whose calendar grants to withdraw");
            return;
        }
    };
    for tenant in tenants {
        match repos
            .calendar_sources
            .list_calendar_sources(tenant.id, user_id)
            .await
        {
            Ok(sources) => {
                for source in &sources {
                    withdraw_grant(revoke_endpoint, source).await;
                }
            }
            Err(e) => {
                warn!(user_id = %user_id, tenant_id = %tenant.id, error = %e, "could not read the calendar sources to withdraw");
            }
        }
    }
}

/// Withdraw one source's grant at its provider, logging a failure.
async fn withdraw_grant(revoke_endpoint: &str, source: &CalendarSource) {
    if source.kind != CalendarSourceKind::Google {
        return;
    }
    let grant = source
        .credentials
        .refresh_token
        .as_ref()
        .or(source.credentials.access_token.as_ref());
    if let Some(grant) = grant {
        if let Err(e) = revoke_google_grant(revoke_endpoint, grant).await {
            warn!(source = %source.id, error = %e, "could not withdraw a Google calendar grant");
        }
    }
}

/// Record that `source` needs reconnecting. A failure to record it is
/// logged and not raised: the read it interrupts already fails.
async fn mark_needs_reauth(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    source: &CalendarSource,
    reason: &str,
) {
    match repos
        .calendar_sources
        .set_calendar_source_status(
            tenant,
            user_id,
            &source.id,
            CalendarSourceStatus::NeedsReauth,
            Some(reason),
            Timestamp::now(),
        )
        .await
    {
        Ok(true) => info!(
            target: "notify",
            event = "calendar.needs_reauth",
            kind = source.kind.as_str(),
            reason,
            user_id = %user_id,
            tenant_id = %tenant,
            "a calendar source needs reconnecting"
        ),
        Ok(false) => {}
        Err(e) => {
            warn!(source = %source.id, error = %e, "could not record a calendar source's refusal");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_calendar_states_provider_never_matches_a_fitness_providers() {
        for kind in [
            CalendarSourceKind::Google,
            CalendarSourceKind::Microsoft,
            CalendarSourceKind::Link,
        ] {
            assert!(
                state_provider(kind).starts_with("calendar_"),
                "bug: a calendar connect's state is filed under a fitness provider's name"
            );
        }
    }

    #[test]
    fn the_callback_sits_under_the_public_url_or_the_local_port() {
        let mut config = ServerConfig {
            http_port: 8081,
            base_url: String::new(),
            ..ServerConfig::default()
        };
        assert_eq!(
            callback_uri(&config, CalendarSourceKind::Google),
            "http://localhost:8081/api/calendar-sources/callback/google",
            "bug: without a public URL the callback is not under the local port"
        );
        config.base_url = "https://app.dravr.ai/".to_owned();
        assert_eq!(
            callback_uri(&config, CalendarSourceKind::Google),
            "https://app.dravr.ai/api/calendar-sources/callback/google",
            "bug: the callback is not under the public URL"
        );
    }

    #[test]
    fn only_google_connects_in_this_phase() {
        let config = ServerConfig::default();
        for kind in [CalendarSourceKind::Microsoft, CalendarSourceKind::Link] {
            assert_eq!(
                oauth_config(&config, kind).map(|_| ()).unwrap_err().code,
                ErrorCode::InvalidInput,
                "bug: a kind this phase cannot connect is not refused as invalid input"
            );
        }
    }
}

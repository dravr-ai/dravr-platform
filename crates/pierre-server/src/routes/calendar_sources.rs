// ABOUTME: /api/me/calendar-sources — connect, list, choose and disconnect the Google calendars Dravr reads (carnet#2035)
// ABOUTME: Dark behind FeatureKey::CalendarSources: every route answers 404 while the flag is off for the caller
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's calendar sources.
//!
//! - `GET /api/me/calendar-sources` — `{"sources": [{"id", "kind",
//!   "account_hint", "status", "calendars": [{"id", "name", "primary",
//!   "selected"}]}]}`. Calendars are read live from the provider; a source
//!   Dravr cannot read lists none and says so in `status`.
//! - `GET /api/me/calendar-sources/connect/{kind}?return_to=…` —
//!   `{"authorize_url"}`: where to send the athlete. `return_to` (the iPhone
//!   app's URL) must be on the redirect allowlist.
//! - `GET /api/calendar-sources/callback/{kind}` — where the provider sends
//!   the athlete back; the state row names them. It finishes in a browser
//!   signed in as them, and has any other sign in as them first (carnet#2197).
//!   Redirects to `return_to`, else the web app's `/oauth-callback` page,
//!   with `provider=calendar_<kind>&success=…`.
//! - `GET /api/calendar-sources/connect/resume` — where that sign-in goes on;
//!   `POST` gives the connect up.
//! - `PUT /api/me/calendar-sources/{id}/selection` with `{"calendars": […]}` —
//!   the provider calendar ids that count; answers as `GET` does.
//! - `DELETE /api/me/calendar-sources/{id}` — withdraw the grant and forget
//!   the source; answers as `GET` does.
//! - `GET /api/me/calendar-sources/digest` — what Dravr sees over the next
//!   days, read live in the athlete's zone (`calendar_digest`), with the
//!   sources it could not read.
//!
//! Stored per athlete under their active tenant. These never touch the
//! fitness-provider connections: see [`pierre_services::calendar_sources`].

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::TenantId;
use pierre_database::repositories::{CalendarSource, CalendarSourceKind, CalendarSourceStatus};
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_routes_auth::owner_proof::{
    held_callback, hold_for_owner, lapsed_page, release_callback, resumable_callback, HeldCallback,
};
use pierre_runtime_context::{require_tenant, AdminConfigLookup};
use pierre_services::athlete_clock::athlete_zone;
use pierre_services::calendar_digest::{read_horizon_days, CalendarDigest, DigestReader};
use pierre_services::calendar_sources::{
    disconnect, finish_connect, google_calendar_client, source_calendars, start_connect,
    state_provider, GoogleCalendarClient, GOOGLE_REVOKE_ENDPOINT,
};
use pierre_services::oauth_redirects::{oauth_failure_url, oauth_return_url};
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;

/// One calendar of a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct CalendarBody {
    id: String,
    name: String,
    primary: bool,
    selected: bool,
}

/// One connected source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SourceBody {
    id: String,
    kind: &'static str,
    account_hint: String,
    status: &'static str,
    calendars: Vec<CalendarBody>,
}

/// Body of `GET /api/me/calendar-sources` and of every change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SourcesBody {
    sources: Vec<SourceBody>,
}

/// Body of `GET /api/me/calendar-sources/connect/{kind}`.
#[derive(Debug, Serialize)]
struct ConnectBody {
    authorize_url: String,
}

/// Query of `GET /api/me/calendar-sources/connect/{kind}`.
#[derive(Debug, Deserialize)]
struct ConnectQuery {
    return_to: Option<String>,
}

/// Body of `PUT /api/me/calendar-sources/{id}/selection`.
#[derive(Debug, Deserialize)]
struct SelectionUpdate {
    calendars: Vec<String>,
}

/// The most calendars one source may count: each is one provider request on
/// every turn that reads the athlete's calendars.
const MAX_SELECTED_CALENDARS: usize = 25;

/// The longest calendar id a selection may name; Google's are well under it.
const MAX_CALENDAR_ID_LEN: usize = 256;

/// Where a held calendar callback goes on, or is given up.
const RESUME_PATH: &str = "/api/calendar-sources/connect/resume";

/// The kinds a provider's callback connects; a link is pasted, not authorized.
const CONNECTED_KINDS: [CalendarSourceKind; 2] =
    [CalendarSourceKind::Google, CalendarSourceKind::Microsoft];

/// The kind a path names, or 404.
fn path_kind(kind: &str) -> AppResult<CalendarSourceKind> {
    CalendarSourceKind::parse(kind).ok_or_else(|| AppError::not_found("calendar source kind"))
}

/// The caller's tenant when calendar sources are on for them; 404 otherwise,
/// so a route of a dark feature does not exist for who it is dark to.
async fn require_calendar_sources(
    resources: &Arc<ServerContext>,
    auth: &AuthenticatedUser,
) -> AppResult<TenantId> {
    let tenant = require_tenant(resources, auth).await?;
    let flags = resources
        .common
        .repos
        .feature_flags
        .resolve_for_user(tenant.as_uuid(), auth.user_id)
        .await?;
    if flags
        .get(&FeatureKey::CalendarSources)
        .copied()
        .unwrap_or_else(|| FeatureKey::CalendarSources.default_enabled())
    {
        Ok(tenant)
    } else {
        Err(AppError::not_found("calendar sources"))
    }
}

/// One source as Settings shows it, its calendars read live.
async fn source_body(
    resources: &ServerContext,
    google: &GoogleCalendarClient,
    tenant: TenantId,
    user_id: Uuid,
    source: &CalendarSource,
) -> SourceBody {
    let mut status = source.status;
    let calendars = if status == CalendarSourceStatus::Active {
        match source_calendars(
            &resources.common.repos,
            &resources.common.config,
            google,
            tenant,
            user_id,
            source,
        )
        .await
        {
            Ok(calendars) => calendars
                .into_iter()
                .map(|calendar| CalendarBody {
                    selected: source.selected_calendars.contains(&calendar.id),
                    id: calendar.id,
                    name: calendar.name,
                    primary: calendar.primary,
                })
                .collect(),
            Err(e) => {
                if e.code == ErrorCode::AuthInvalid {
                    status = CalendarSourceStatus::NeedsReauth;
                }
                warn!(source = %source.id, error = %e, "could not list a calendar source's calendars");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    SourceBody {
        id: source.id.clone(),
        kind: source.kind.as_str(),
        account_hint: source.account_hint.clone(),
        status: status.as_str(),
        calendars,
    }
}

/// The answer every verb gives: the athlete's sources.
async fn sources_body(
    resources: &ServerContext,
    tenant: TenantId,
    user_id: Uuid,
) -> AppResult<SourcesBody> {
    let google = google_calendar_client(&resources.common.config);
    let sources = resources
        .common
        .repos
        .calendar_sources
        .list_calendar_sources(tenant, user_id)
        .await?;
    let mut bodies = Vec::with_capacity(sources.len());
    for source in &sources {
        bodies.push(source_body(resources, &google, tenant, user_id, source).await);
    }
    Ok(SourcesBody { sources: bodies })
}

/// `GET /api/me/calendar-sources`.
async fn list_sources(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<SourcesBody>> {
    let tenant = require_calendar_sources(&resources, &auth).await?;
    Ok(Json(sources_body(&resources, tenant, auth.user_id).await?))
}

/// `GET /api/me/calendar-sources/connect/{kind}`.
async fn start(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(kind): Path<String>,
    Query(query): Query<ConnectQuery>,
) -> AppResult<Json<ConnectBody>> {
    let tenant = require_calendar_sources(&resources, &auth).await?;
    let authorize_url = start_connect(
        &resources.common.repos,
        &resources.common.config,
        tenant,
        auth.user_id,
        path_kind(&kind)?,
        query.return_to.as_deref(),
    )
    .await?;
    Ok(Json(ConnectBody { authorize_url }))
}

/// `GET /api/calendar-sources/callback/{kind}`: the provider sent the browser
/// back. The state row names the athlete, and its return URL is honoured only
/// once redeemed.
async fn callback(
    State(resources): State<Arc<ServerContext>>,
    Path(kind): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Ok(kind) = path_kind(&kind) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    answer_callback(&resources, kind, &params, &headers).await
}

/// `GET /api/calendar-sources/connect/resume`: the browser signed in to the
/// account the callback it holds belongs to ([`pierre_routes_auth::owner_proof`]).
/// A connect that lapsed meanwhile is not redeemed: the page says to start it
/// again.
async fn resume(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let held = resumable_callback(&resources.auth_routes_context(), &headers, RESUME_PATH).await?;
    answer_held(&resources, &headers, held, HeldCallback::into_params).await
}

/// `POST /api/calendar-sources/connect/resume`: the reader gave the callback
/// this browser holds up.
async fn decline(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let held = held_callback(&resources.auth_routes_context(), &headers, RESUME_PATH);
    answer_held(
        &resources,
        &headers,
        held,
        HeldCallback::into_declined_params,
    )
    .await
}

/// Answer `held`, the callback this browser holds, with the query `params_of`
/// makes of it, and forget it.
async fn answer_held(
    resources: &Arc<ServerContext>,
    headers: &HeaderMap,
    held: Option<HeldCallback>,
    params_of: fn(HeldCallback) -> HashMap<String, String>,
) -> AppResult<Response> {
    let auth = resources.auth_routes_context();
    let held = held.and_then(|held| {
        CONNECTED_KINDS
            .into_iter()
            .find(|kind| state_provider(*kind) == held.provider)
            .map(|kind| (kind, held))
    });
    let Some((kind, held)) = held else {
        return Ok(release_callback(
            &auth,
            headers,
            RESUME_PATH,
            lapsed_page(&auth, headers)?,
        ));
    };
    let response = answer_callback(resources, kind, &params_of(held), headers).await;
    Ok(release_callback(&auth, headers, RESUME_PATH, response))
}

/// Finish the callback `params` carry, or answer with the page that holds it.
async fn answer_callback(
    resources: &Arc<ServerContext>,
    kind: CalendarSourceKind,
    params: &HashMap<String, String>,
    headers: &HeaderMap,
) -> Response {
    let provider = state_provider(kind);
    let frontend_base = resources
        .common
        .config
        .frontend_url
        .as_deref()
        .map(|url| format!("{}/oauth-callback", url.trim_end_matches('/')));
    let state = params.get("state").map_or("", String::as_str);
    let Some(code) = params.get("code") else {
        // Cancelled at the provider: burn the state so it cannot be replayed,
        // and send the athlete back without one.
        let error = params.get("error").map_or("cancelled", String::as_str);
        if let Err(e) = resources
            .common
            .repos
            .oauth_client_state
            .consume_oauth_client_state(state, provider, Timestamp::now())
            .await
        {
            warn!(provider, error = %e, "could not burn a cancelled calendar connect's state");
        }
        return frontend_base.map_or_else(
            || StatusCode::BAD_REQUEST.into_response(),
            |base| redirect(&oauth_return_url(&base, provider, false, Some(error))),
        );
    };
    let held = HeldCallback {
        provider: provider.to_owned(),
        state: state.to_owned(),
        code: code.clone(),
        scope: None,
        resume_path: RESUME_PATH.to_owned(),
    };
    match hold_for_owner(&resources.auth_routes_context(), headers, held).await {
        Ok(None) => {}
        Ok(Some(page)) => return page,
        Err(e) => return connect_failed(frontend_base, provider, &e),
    }
    match finish_connect(
        &resources.common.repos,
        &resources.common.config,
        &google_calendar_client(&resources.common.config),
        kind,
        state,
        code,
    )
    .await
    {
        Ok(connected) => {
            let base = connected.return_redirect.or(frontend_base);
            base.map_or_else(
                || StatusCode::OK.into_response(),
                |base| redirect(&oauth_return_url(&base, provider, true, None)),
            )
        }
        Err(e) => connect_failed(frontend_base, provider, &e),
    }
}

/// Send the athlete back from a connect that failed with `error`.
fn connect_failed(frontend_base: Option<String>, provider: &str, error: &AppError) -> Response {
    warn!(provider, error = %error, "calendar connect failed");
    frontend_base.map_or_else(
        || StatusCode::BAD_REQUEST.into_response(),
        |base| redirect(&oauth_failure_url(&base, provider, error)),
    )
}

fn redirect(location: &str) -> Response {
    (
        StatusCode::FOUND,
        [(header::LOCATION, location.to_owned())],
        "",
    )
        .into_response()
}

/// `GET /api/me/calendar-sources/digest`: what Dravr sees over the next
/// days, read live, as the strip draws it. The athlete's own view: titles
/// and places included.
async fn get_digest(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<CalendarDigest>> {
    let tenant = require_calendar_sources(&resources, &auth).await?;
    let repos = &resources.common.repos;
    let zone = athlete_zone(repos, auth.user_id).await;
    let google = google_calendar_client(&resources.common.config);
    let horizon = read_horizon_days(
        resources
            .agent
            .admin_config
            .as_deref()
            .map(|config| -> &dyn AdminConfigLookup { config }),
    )
    .await;
    let digest = DigestReader {
        repos,
        config: &resources.common.config,
        google: &google,
    }
    .read(
        tenant,
        auth.user_id,
        &zone,
        zone.date_at(Timestamp::now()),
        horizon,
    )
    .await?;
    Ok(Json(digest))
}

/// `PUT /api/me/calendar-sources/{id}/selection`.
async fn put_selection(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(id): Path<String>,
    Json(update): Json<SelectionUpdate>,
) -> AppResult<Json<SourcesBody>> {
    let tenant = require_calendar_sources(&resources, &auth).await?;
    if update.calendars.len() > MAX_SELECTED_CALENDARS
        || update
            .calendars
            .iter()
            .any(|id| id.is_empty() || id.len() > MAX_CALENDAR_ID_LEN)
    {
        return Err(AppError::invalid_input(format!(
            "A selection names at most {MAX_SELECTED_CALENDARS} calendars, each by a non-empty id"
        )));
    }
    let found = resources
        .common
        .repos
        .calendar_sources
        .set_calendar_selection(
            tenant,
            auth.user_id,
            &id,
            &update.calendars,
            Timestamp::now(),
        )
        .await?;
    if !found {
        return Err(AppError::not_found("calendar source"));
    }
    Ok(Json(sources_body(&resources, tenant, auth.user_id).await?))
}

/// `DELETE /api/me/calendar-sources/{id}`.
async fn delete_source(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(id): Path<String>,
) -> AppResult<Json<SourcesBody>> {
    let tenant = require_calendar_sources(&resources, &auth).await?;
    if !disconnect(
        &resources.common.repos,
        GOOGLE_REVOKE_ENDPOINT,
        tenant,
        auth.user_id,
        &id,
    )
    .await?
    {
        return Err(AppError::not_found("calendar source"));
    }
    Ok(Json(sources_body(&resources, tenant, auth.user_id).await?))
}

/// Mount-helper for the calendar-source endpoints.
#[derive(Debug)]
pub struct CalendarSourceRoutes;

impl CalendarSourceRoutes {
    /// The athlete's routes (a session), the provider callback and where a
    /// held one resumes (the browser's proof of the account).
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        Router::new()
            .route("/api/me/calendar-sources", get(list_sources))
            .route("/api/me/calendar-sources/digest", get(get_digest))
            .route("/api/me/calendar-sources/connect/{kind}", get(start))
            .route("/api/calendar-sources/callback/{kind}", get(callback))
            // `RESUME_PATH`, written out for the route scan.
            .route(
                "/api/calendar-sources/connect/resume",
                get(resume).post(decline),
            )
            .route(
                "/api/me/calendar-sources/{id}/selection",
                put(put_selection),
            )
            .route("/api/me/calendar-sources/{id}", delete(delete_source))
            .with_state(resources)
    }
}

// ABOUTME: Route handlers for the notification REST API (preferences, feed, the iOS app's APNs device)
// ABOUTME: Generic over GroupsCtx + MiddlewareCtx; mounted by the composition root
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Notification routes
//!
//! This module handles notification endpoints for preference management,
//! the notification feed, and the registration of the iOS app's APNs device
//! (carnet#1857). All endpoints require JWT authentication and enforce
//! tenant-scoped data access.

use pierre_providers::ai_scope;
use pierre_runtime_context::require_tenant;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use dravr_tronc::notifications::apns::ApnsEnvironment;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::info;
use uuid::Uuid;

use pierre_auth::auth::AuthResult;
use pierre_auth::oauth2_server::first_party::{MOBILE_BUNDLE_ID, MOBILE_CLIENT_ID};
use pierre_core::errors::{AppError, ErrorCode, ErrorResponse};
use pierre_core::models::default_locale;
use pierre_middleware::AuthenticatedUser;
use pierre_notifications::events::event_params;
use pierre_notifications::models::{
    collapse_notifications, ListNotificationsQuery, NotificationCategory, NotificationFeedResponse,
    NotificationItem, NotificationPreferenceItem, NotificationPreferencesResponse,
    RegisterApnsDevice, TenantId, UpdateNotificationPreferenceRequest,
    UpsertNotificationPreferenceParams,
};
use pierre_notifications::{to_app_error, CommereError, NotificationEvent, NotificationService};
use pierre_runtime_context::{GroupsCtx, MiddlewareCtx};
use pierre_services::notification_text::NotificationTextRenderer;
use pierre_services::units::resolve_user_units;

/// Rewrite one feed row's title, body and action labels in the reader's
/// locale, with every distance in the reader's units.
///
/// A row carrying its event parameters is rendered from the catalogue, so the
/// same row reads French for a French athlete and English for an English one,
/// and changing language repairs it. A row written before the event vocabulary
/// existed carries no parameters and keeps the text it was stored with —
/// nothing else is known about what it said.
fn localize_item(item: &mut NotificationItem, renderer: NotificationTextRenderer<'_>) {
    // A label that names the provider reads it from the row's parameters.
    let no_params = serde_json::Map::new();
    let label_params = event_params(item.data.as_ref())
        .cloned()
        .unwrap_or(no_params);
    if let Some(actions) = item.actions.as_mut() {
        for action in actions.iter_mut() {
            if let Some(title) = renderer.action_title(&action.id, &label_params) {
                action.title = title;
            }
        }
    }

    let Some(event) = NotificationEvent::from_wire(&item.notification_type) else {
        return;
    };
    if item.collapsed_count > 1 {
        if let Some((title, body)) = renderer.collapsed(event, item.collapsed_count) {
            item.title = title;
            item.body = body;
            return;
        }
    }
    let Some(params) = event_params(item.data.as_ref()) else {
        return;
    };
    item.title = renderer.title(event, params);
    item.body = renderer.body(event, params);
}

/// Convert `CommereResult<T>` to `AppResult<T>` using structured error mapping
fn notif<T>(result: pierre_notifications::CommereResult<T>) -> Result<T, AppError> {
    result.map_err(to_app_error)
}

/// Notification routes configuration
#[derive(Debug)]
pub struct NotificationRoutes;

/// Response for mark-all-read operation
#[derive(Debug, Serialize)]
struct MarkAllReadResponse {
    updated_count: u64,
}

/// `PUT /api/notifications/devices/{installation_id}`: the iOS app's APNs
/// device as it stands now.
#[derive(Deserialize)]
struct RegisterDeviceRequest {
    /// The APNs device token, hex.
    token: String,
    /// The APNs environment the token was issued in: `sandbox` or
    /// `production`.
    environment: String,
    /// The app's bundle id, which must be the topic pushes name.
    bundle_id: String,
    /// Whether the person lets the app show alerts; a device that does not
    /// is kept and never pushed to.
    alerts_allowed: bool,
}

/// `details.reason` of a device registration a non-app caller made.
const REASON_NOT_THE_APP: &str = "not_the_app";

/// `details.reason` of a device registration whose session names no refresh
/// family: the app refreshes its session, then registers again.
const REASON_REFRESH_SESSION: &str = "refresh_session";

/// `details.reason` of a device registration the server cannot store.
const REASON_INVALID_DEVICE: &str = "invalid_device";

/// `error` answered with `status`, `details.reason` naming `reason` for the
/// app.
fn device_refusal(status: StatusCode, mut error: AppError, reason: &str) -> Response {
    error.details = Some(Box::new(json!({ "reason": reason })));
    (status, Json(ErrorResponse::from(error))).into_response()
}

/// 422 for a device the request describes wrongly, naming the field.
fn invalid_device(message: &str) -> Response {
    device_refusal(
        StatusCode::UNPROCESSABLE_ENTITY,
        AppError::new(ErrorCode::InvalidInput, message),
        REASON_INVALID_DEVICE,
    )
}

/// 403 unless the caller is Dravr's iOS app: only it holds an APNs device.
fn refuse_unless_the_app(auth: &AuthResult) -> Option<Response> {
    (auth.client_id.as_deref() != Some(MOBILE_CLIENT_ID)).then(|| {
        device_refusal(
            StatusCode::FORBIDDEN,
            AppError::new(
                ErrorCode::PermissionDenied,
                "Only the Dravr iOS app registers a device for push",
            ),
            REASON_NOT_THE_APP,
        )
    })
}

impl NotificationRoutes {
    /// Create all notification routes
    ///
    /// # Endpoints
    ///
    /// - `GET /api/notifications/preferences` - Get notification preferences
    /// - `PUT /api/notifications/preferences` - Update notification preferences
    /// - `GET /api/notifications` - List notifications (feed)
    /// - `GET /api/notifications/unread-count` - Get unread count
    /// - `POST /api/notifications/:id/read` - Mark notification as read
    /// - `POST /api/notifications/read-all` - Mark all as read
    /// - `DELETE /api/notifications/:id` - Delete notification
    /// - `PUT /api/notifications/devices/:installation_id` - Register the iOS app's APNs device
    /// - `DELETE /api/notifications/devices/:installation_id` - Stop pushing to it
    pub fn routes<C: GroupsCtx + MiddlewareCtx>(resources: Arc<C>) -> Router {
        Router::new()
            // Preferences management
            .route(
                "/api/notifications/preferences",
                get(Self::handle_get_preferences::<C>).put(Self::handle_update_preferences::<C>),
            )
            // Notification feed
            .route(
                "/api/notifications",
                get(Self::handle_list_notifications::<C>),
            )
            .route(
                "/api/notifications/unread-count",
                get(Self::handle_unread_count::<C>),
            )
            .route(
                "/api/notifications/{id}/read",
                post(Self::handle_mark_read::<C>),
            )
            .route(
                "/api/notifications/read-all",
                post(Self::handle_mark_all_read::<C>),
            )
            .route(
                "/api/notifications/{id}",
                delete(Self::handle_delete_notification::<C>),
            )
            // LIMITATION(registre#2049): /api/notifications/devices/{installation_id} has no caller in this tree until dravr-ios registers its device
            .route(
                "/api/notifications/devices/{installation_id}",
                put(Self::handle_register_device::<C>).delete(Self::handle_forget_device::<C>),
            )
            .with_state(resources)
    }

    /// The tenant this request acts in, resolved by the canonical rule and
    /// carried in the notification service's own id type.
    async fn tenant_of<C: GroupsCtx + MiddlewareCtx>(
        resources: &Arc<C>,
        auth: &AuthResult,
    ) -> Result<TenantId, AppError> {
        let tenant = require_tenant(resources, auth).await?;
        Ok(TenantId::from_uuid(tenant.as_uuid()))
    }

    /// Get the notification service from the context, returning an error if not initialized
    fn get_service<C: GroupsCtx>(resources: &Arc<C>) -> Result<&NotificationService, AppError> {
        resources
            .notification_service()
            .map(Arc::as_ref)
            .ok_or_else(|| AppError::internal("Notification service not initialized"))
    }

    /// Handle GET /api/notifications/preferences - Get all preferences
    async fn handle_get_preferences<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let service = Self::get_service(&resources)?;
        let prefs = notif(
            service
                .get_notification_preferences(auth.user_id, tenant_id)
                .await,
        )?;

        let items: Vec<NotificationPreferenceItem> = prefs
            .into_iter()
            .map(NotificationPreferenceItem::from)
            .collect();

        let response = NotificationPreferencesResponse {
            user_id: auth.user_id,
            tenant_id,
            preferences: items,
        };

        Ok((StatusCode::OK, Json(response)).into_response())
    }

    /// Handle PUT /api/notifications/preferences - Update a preference
    async fn handle_update_preferences<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
        Json(request): Json<UpdateNotificationPreferenceRequest>,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let enabled = request.enabled.unwrap_or(true);
        let external = ai_scope::serving_external();

        // An external caller's preference is checked by commere below.
        if let Some(max) = request.max_per_day.filter(|_| !external) {
            if !(0..=1000).contains(&max) {
                return Err(AppError::invalid_input(
                    "max_per_day must be between 0 and 1000",
                ));
            }
        }

        let params = UpsertNotificationPreferenceParams {
            user_id: auth.user_id,
            tenant_id,
            category: request.category.as_str().to_owned(),
            enabled,
            sub_preferences: request.sub_preferences.clone(),
            quiet_hours_start: request.quiet_hours_start.clone(),
            quiet_hours_end: request.quiet_hours_end.clone(),
            timezone: request.timezone.clone(),
            max_per_day: request.max_per_day,
        };

        let service = Self::get_service(&resources)?;
        let pref = notif(if external {
            // Category, daily cap, quiet hours and timezone, under commere's rules.
            service.set_notification_preference(&params).await
        } else {
            service.upsert_notification_preference(&params).await
        })?;

        info!(
            user_id = %auth.user_id,
            category = %request.category,
            enabled = enabled,
            "Notification preference updated"
        );

        let item = NotificationPreferenceItem::from(pref);
        Ok((StatusCode::OK, Json(item)).into_response())
    }

    /// Handle GET /api/notifications - List notifications (feed)
    async fn handle_list_notifications<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
        Query(query): Query<ListNotificationsQuery>,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let limit = query.limit.unwrap_or(20).clamp(1, 100);
        let offset = query.offset.unwrap_or(0);
        let unread_only = query.unread_only.unwrap_or(false);
        let external = ai_scope::serving_external();

        // An external caller's category is checked by commere below.
        if let Some(cat) = query.category.as_ref().filter(|_| !external) {
            if NotificationCategory::from_str_opt(cat).is_none() {
                let valid = NotificationCategory::all()
                    .iter()
                    .map(NotificationCategory::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(AppError::invalid_input(format!(
                    "Invalid category: {cat}. Valid categories: {valid}"
                )));
            }
        }

        let service = Self::get_service(&resources)?;
        let category = query.category.as_deref();
        let (notifications, total, unread_count) = if external {
            let page = notif(
                service
                    .list_readable_notifications(
                        auth.user_id,
                        tenant_id,
                        limit,
                        offset,
                        category,
                        unread_only,
                    )
                    .await,
            )?;
            (page.notifications, page.total, page.unread_count)
        } else {
            notif(
                service
                    .list_notifications(
                        auth.user_id,
                        tenant_id,
                        limit,
                        offset,
                        category,
                        unread_only,
                    )
                    .await,
            )?
        };
        let items: Vec<NotificationItem> = notifications
            .into_iter()
            .map(NotificationItem::from)
            .collect();

        // Collapse consecutive notifications of the same collapsible type
        let mut collapsed_items = collapse_notifications(items);

        // Render last, over the collapsed feed, so a group's own sentence is
        // the one the athlete reads rather than the representative row's.
        let locale = Self::reader_locale(&resources, auth.user_id).await;
        let repos = resources.repos();
        let units = resolve_user_units(repos.unit_preferences.as_ref(), auth.user_id).await;
        let renderer = NotificationTextRenderer::new(
            GroupsCtx::messaging_strings_registry(resources.as_ref()),
            &locale,
        )
        .with_units(units);
        for item in &mut collapsed_items {
            localize_item(item, renderer);
        }

        let response = NotificationFeedResponse {
            data: collapsed_items,
            total,
            unread_count,
        };

        Ok((StatusCode::OK, Json(response)).into_response())
    }

    /// The locale the feed renders in: the reader's own stored language.
    ///
    /// A user row that cannot be read falls back to the default locale — the
    /// sentence still comes from the catalogue, so the athlete never reads a
    /// raw key or a language nobody chose.
    async fn reader_locale<C: MiddlewareCtx>(resources: &Arc<C>, user_id: Uuid) -> String {
        resources
            .repos()
            .users
            .get_global(user_id)
            .await
            .ok()
            .flatten()
            .map_or_else(default_locale, |user| user.locale)
    }

    /// Handle GET /api/notifications/unread-count - Get unread count
    async fn handle_unread_count<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let service = Self::get_service(&resources)?;
        // An external caller's count leaves out first-party-only rows, as its
        // feed does.
        let count = notif(if ai_scope::serving_external() {
            service.readable_unread_count(auth.user_id, tenant_id).await
        } else {
            service.get_unread_count(auth.user_id, tenant_id).await
        })?;

        Ok((
            StatusCode::OK,
            Json(serde_json::json!({"unread_count": count})),
        )
            .into_response())
    }

    /// Handle POST /api/notifications/:id/read - Mark as read
    async fn handle_mark_read<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
        Path(id): Path<Uuid>,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let service = Self::get_service(&resources)?;
        let marked = notif(
            service
                .mark_notification_read(auth.user_id, tenant_id, id)
                .await,
        )?;

        if !marked {
            return Err(AppError::not_found("Notification"));
        }

        Ok((StatusCode::OK, Json(serde_json::json!({"success": true}))).into_response())
    }

    /// Handle POST /api/notifications/read-all - Mark all as read
    async fn handle_mark_all_read<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let service = Self::get_service(&resources)?;
        let updated = notif(
            service
                .mark_all_notifications_read(auth.user_id, tenant_id)
                .await,
        )?;

        info!(
            user_id = %auth.user_id,
            updated_count = updated,
            "Marked all notifications as read"
        );

        let response = MarkAllReadResponse {
            updated_count: updated,
        };

        Ok((StatusCode::OK, Json(response)).into_response())
    }

    /// Handle DELETE /api/notifications/:id - Delete notification
    async fn handle_delete_notification<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
        Path(id): Path<Uuid>,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let service = Self::get_service(&resources)?;
        let deleted = notif(
            service
                .delete_notification(auth.user_id, tenant_id, id)
                .await,
        )?;

        if !deleted {
            return Err(AppError::not_found("Notification"));
        }

        Ok((StatusCode::OK, Json(serde_json::json!({"success": true}))).into_response())
    }

    /// Handle `PUT /api/notifications/devices/{installation_id}`: register the
    /// iOS app's APNs device.
    ///
    /// `installation_id` is the app's `identifierForVendor`, stable across
    /// token rotation, so one install holds one row per tenant: the app puts
    /// it on every launch and the row follows. The device is bound to the
    /// sign-in the session token names (its refresh family), and every push
    /// first checks that sign-in is still live, so signing out or a password
    /// change or reset stops the pushes without a hook.
    ///
    /// 204 once stored; 403 `not_the_app` for any caller but the iOS app;
    /// 409 `refresh_session` when the session names no refresh family (a
    /// session minted before families were named: refresh, then register
    /// again); 422 `invalid_device` for a token that is not hex, an unknown
    /// environment, another app's bundle id, or an installation id that is
    /// empty or too long.
    async fn handle_register_device<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
        Path(installation_id): Path<String>,
        Json(request): Json<RegisterDeviceRequest>,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        if let Some(refused) = refuse_unless_the_app(&auth) {
            return Ok(refused);
        }
        let Some(environment) = ApnsEnvironment::parse(request.environment.trim()) else {
            return Ok(invalid_device(
                "environment: must be `sandbox` or `production`",
            ));
        };
        if request.bundle_id.trim() != MOBILE_BUNDLE_ID {
            return Ok(invalid_device(&format!(
                "bundle_id: must be {MOBILE_BUNDLE_ID}"
            )));
        }
        let Some(grant_id) = auth.session_family.clone() else {
            return Ok(device_refusal(
                StatusCode::CONFLICT,
                AppError::new(
                    ErrorCode::ResourceLocked,
                    "This session names no sign-in to bind the device to: refresh it, then register again",
                ),
                REASON_REFRESH_SESSION,
            ));
        };
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let service = Self::get_service(&resources)?;
        let registered = service
            .register_apns_device(&RegisterApnsDevice {
                user_id: auth.user_id,
                tenant_id,
                installation_id,
                token: request.token,
                environment,
                alerts_allowed: request.alerts_allowed,
                grant_id,
            })
            .await;
        match registered {
            Ok(device) => {
                info!(
                    user_id = %auth.user_id,
                    device_id = %device.id,
                    environment = %device.environment,
                    alerts_allowed = device.alerts_allowed,
                    "APNs device registered"
                );
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            // The token's hex, the installation id's length or the binding:
            // the app described its device wrongly.
            Err(CommereError::Validation { field, reason }) => {
                Ok(invalid_device(&format!("{field}: {reason}")))
            }
            Err(other) => Err(to_app_error(other)),
        }
    }

    /// Handle `DELETE /api/notifications/devices/{installation_id}`: stop
    /// pushing to the iOS app's device, as on sign-out.
    ///
    /// 204 whether or not the installation held an active row, so a retried
    /// sign-out reads the same; 403 `not_the_app` for any caller but the iOS
    /// app.
    async fn handle_forget_device<C: GroupsCtx + MiddlewareCtx>(
        State(resources): State<Arc<C>>,
        auth: AuthenticatedUser,
        Path(installation_id): Path<String>,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        if let Some(refused) = refuse_unless_the_app(&auth) {
            return Ok(refused);
        }
        let tenant_id = Self::tenant_of(&resources, &auth).await?;

        let service = Self::get_service(&resources)?;
        let deactivated = notif(
            service
                .deactivate_apns_device(auth.user_id, tenant_id, &installation_id)
                .await,
        )?;
        info!(user_id = %auth.user_id, deactivated, "APNs device forgotten");
        Ok(StatusCode::NO_CONTENT.into_response())
    }
}

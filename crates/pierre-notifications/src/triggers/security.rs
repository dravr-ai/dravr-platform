// ABOUTME: Account-security triggers: the notice that a passkey was added to the account, past the daily cap
// ABOUTME: Sent at P1 to the account holder, carrying the passkey's name and no route; the 24 h hold is in its words

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Account-security notices (carnet#1849).
//!
//! A passkey added through an emailed link approves outside access only
//! after a 24 h hold, which the account holder can cancel in Settings. The
//! email already says so; this notice says it again in the app, so a person
//! who did not ask for it sees it wherever they look first.

use pierre_core::transport::TransportPolicy;
use serde_json::json;
use uuid::Uuid;

use super::deliver;
use crate::events::PASSKEY_NAME_PARAM;
use crate::models::{NotificationCategory, TenantId};
use crate::{EventDispatch, NotificationEvent, NotificationService, PushTier};

/// Tell `user_id` that the passkey `passkey_name` was added to their account.
///
/// It bypasses the daily cap and goes out at P1: it is about the account
/// itself, and a cap or a quiet tier could hide it inside the hold it exists
/// to let the athlete use. It carries no route: no screen token names the
/// Settings section where the passkey is cancelled, and its words say where.
pub async fn trigger_passkey_added(
    service: &NotificationService,
    user_id: Uuid,
    tenant_id: TenantId,
    passkey_name: &str,
) {
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::System,
        event: NotificationEvent::PasskeyAdded,
        params: json!({ PASSKEY_NAME_PARAM: passkey_name }),
        route: json!({}),
        actions: None,
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P1).await;
}

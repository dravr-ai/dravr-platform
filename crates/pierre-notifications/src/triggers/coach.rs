// ABOUTME: Triggers telling a human coach about one athlete: their check-in, a watch that missed a session, their own plan change
// ABOUTME: Each names the athlete and opens them, and never says what is planned or what the athlete reported
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A human coach's notices about one athlete who shares with them.

use std::sync::Arc;

use pierre_core::transport::TransportPolicy;
use serde_json::json;
use uuid::Uuid;

use super::{about_member, deliver, plan_notice};
use crate::events::OWN_PLAN_CHANGED_DATES_PARAM;
use crate::models::{NotificationCategory, TenantId};
use crate::{EventDispatch, NotificationEvent, NotificationService, PushTier};

/// Trigger the alert telling a human coach about the athlete's check-in.
///
/// The athlete `athlete_id` reported pain or illness, a strong pain, or a
/// pause in the day's check-in (carnet#1855).
///
/// It goes out at once, past the daily cap, at P1: pain and illness bypass
/// the coach's digest by design. Its words name the athlete and nothing of
/// the answer — the lock screen shows it to whoever holds the phone — and it
/// opens the athlete, where the coach reads the answer in the app.
pub async fn trigger_check_in_alert(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    athlete_id: Uuid,
    athlete_name: &str,
) {
    let dispatch = EventDispatch {
        user_id: coach_id,
        tenant_id,
        category: NotificationCategory::Coach,
        event: NotificationEvent::CheckInAlert,
        params: json!({ "athlete_name": athlete_name }),
        route: about_member(athlete_id, athlete_name),
        actions: None,
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P1).await;
}

/// Trigger the notice telling a human coach, `coach_id`, that a session of
/// the athlete's plan did not reach the athlete's watch through
/// `provider_name`.
///
/// It names the athlete and the provider and nothing else, and opens the
/// athlete. P2: the athlete has been told what to do.
pub async fn trigger_watch_push_failed_coach(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    athlete_id: Uuid,
    athlete_name: &str,
    provider_name: &str,
) {
    let dispatch = plan_notice(
        coach_id,
        tenant_id,
        NotificationCategory::Coach,
        NotificationEvent::WatchPushFailedCoach,
        json!({ "athlete_name": athlete_name, "provider_name": provider_name }),
        about_member(athlete_id, athlete_name),
        None,
    );
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger the notice telling a human coach, `coach_id`, that the athlete
/// changed `dates` (`YYYY-MM-DD`, ascending) of their own plan.
///
/// It names the athlete and the dates, never what is planned on them, and
/// opens the athlete. P2: the change already applies.
pub async fn trigger_own_plan_changed_coach(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    athlete_id: Uuid,
    athlete_name: &str,
    dates: &[String],
) {
    let dispatch = plan_notice(
        coach_id,
        tenant_id,
        NotificationCategory::Coach,
        NotificationEvent::OwnPlanChangedCoach,
        json!({ "athlete_name": athlete_name, OWN_PLAN_CHANGED_DATES_PARAM: dates }),
        about_member(athlete_id, athlete_name),
        None,
    );
    deliver(service, dispatch, PushTier::P2).await;
}

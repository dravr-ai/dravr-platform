// ABOUTME: GET/PUT /api/billing/plan-step — whether the account is asked to choose a plan, and choosing the free one
// ABOUTME: Reached by a pending account's own session; a support session reads it and is refused the choice (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use axum::extract::{Json as AxumJson, State};
use axum::Json;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TenantId, User, UserStatus};
use pierre_database::RepositoryRegistry;
use pierre_middleware::extractors::AwaitingApprovalUser;
use pierre_runtime_context::{BillingCtx, MiddlewareCtx};
use pierre_services::plan_step::{
    choose_starter, plan_step, refuse_held_address, PlanStep, PlanStepSkip, CHOICE_STARTER,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::entitlement;

/// `GET /api/billing/plan-step` view, and the `PUT`'s answer.
#[derive(Debug, Clone, Serialize)]
pub struct PlanStepView {
    /// Whether the account is asked to choose a plan now.
    pub ask: bool,
    /// Why it is not asked; `None` when it is.
    pub reason: Option<PlanStepSkip>,
    /// The plan it chose at the step without paying (`starter`); `None`
    /// until then. A paid plan is read from the subscription.
    pub chosen: Option<&'static str>,
    /// The account's approval status, on the `PUT`'s answer only: a pending
    /// account goes on waiting for its review or its address confirmation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_status: Option<UserStatus>,
}

impl PlanStepView {
    /// The view of `step`.
    fn of(step: PlanStep) -> Self {
        let reason = step.skip();
        Self {
            ask: step.asks(),
            reason,
            chosen: (reason == Some(PlanStepSkip::ChoseStarter)).then_some(CHOICE_STARTER),
            user_status: None,
        }
    }
}

/// Wire body of `PUT /api/billing/plan-step`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanChoiceBody {
    /// The plan chosen: only `starter`, the free plan, is chosen here.
    choice: String,
}

/// The account the request acts for, as stored.
async fn account(repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<User> {
    // SECURITY: Global lookup — the authenticated caller's own account
    repos
        .users
        .get_global(user_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("User {user_id}")))
}

/// The tenant an event about `user_id` is attributed to: the one a checkout
/// would attach to. Best-effort: a failed read only costs the attribution.
async fn attribution_tenant(repos: &RepositoryRegistry, user_id: Uuid) -> Option<TenantId> {
    entitlement::checkout_tenant(repos, user_id)
        .await
        .inspect_err(|error| {
            warn!(
                user_id = %user_id,
                error = %error,
                "no tenant to attribute a plan-step event to"
            );
        })
        .ok()
}

/// `GET /api/billing/plan-step` — whether the caller is asked to choose a
/// plan, why not, and what it chose.
///
/// A pending account reads it with its own session; an admin's support
/// session may read it too. Each read that asks raises `plan_step.shown`,
/// unless an admin is the one reading.
pub(crate) async fn get_plan_step<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AwaitingApprovalUser,
) -> AppResult<Json<PlanStepView>> {
    let repos = BillingCtx::repos(resources.as_ref());
    let user = account(repos, auth.user_id).await?;
    let config = resources.admin_config();
    let step = plan_step(repos, config.as_deref(), &user).await;
    if step.asks() && auth.auth_method.impersonation().is_none() {
        let tenant = attribution_tenant(repos, user.id).await;
        info!(
            target: "notify",
            event = "plan_step.shown",
            user_id = %user.id,
            tenant_id = tenant.map(display),
            "plan step shown"
        );
    }
    Ok(Json(PlanStepView::of(step)))
}

/// `PUT /api/billing/plan-step` — the caller chooses the free plan.
///
/// Refused, in order: under an admin's support session (403, audited); a
/// pending account whose address a tombstone holds (409
/// `import_tombstoned`); any choice but `starter` (400: a paid plan is a
/// checkout); billing closed to the account (403 `billing_closed`); any
/// account the step does not ask (409, `details.reason`). An account that
/// already chose it is answered as such and nothing is written. Recording the
/// choice activates nothing: a pending account goes on waiting.
pub(crate) async fn put_plan_step<C: BillingCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AwaitingApprovalUser,
    AxumJson(body): AxumJson<PlanChoiceBody>,
) -> AppResult<Json<PlanStepView>> {
    let repos = BillingCtx::repos(resources.as_ref());
    // The plan is the account owner's to choose, never an admin's acting as
    // them (carnet#1634).
    auth.refuse_impersonation(repos.admin_audit.as_ref(), "choose a plan")
        .await?;
    let user = account(repos, auth.user_id).await?;
    refuse_held_address(repos, &user).await?;
    if body.choice != CHOICE_STARTER {
        return Err(AppError::invalid_input(
            "Only the free plan is chosen here; a paid plan is bought through checkout",
        ));
    }
    let tenant = attribution_tenant(repos, user.id).await;
    let config = resources.admin_config();
    if choose_starter(repos, config.as_deref(), &user, tenant).await? {
        info!(
            target: "notify",
            event = "plan_step.chosen",
            user_id = %user.id,
            tenant_id = tenant.map(display),
            choice = CHOICE_STARTER,
            "plan chosen at the plan step"
        );
    }
    let mut view = PlanStepView::of(PlanStep::Skip(PlanStepSkip::ChoseStarter));
    view.user_status = Some(user.user_status);
    Ok(Json(view))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_view_says_what_was_chosen_only_once_it_was() {
        assert_eq!(
            serde_json::to_value(PlanStepView::of(PlanStep::Ask)).unwrap(),
            json!({ "ask": true, "reason": null, "chosen": null }),
            "bug: an account the step asks reads as chosen or skipped"
        );
        assert_eq!(
            serde_json::to_value(PlanStepView::of(PlanStep::Skip(PlanStepSkip::Cohort))).unwrap(),
            json!({ "ask": false, "reason": "cohort", "chosen": null }),
            "bug: a skipped account does not name its reason, or reads as chosen"
        );
        assert_eq!(
            serde_json::to_value(PlanStepView::of(PlanStep::Skip(PlanStepSkip::ChoseStarter)))
                .unwrap(),
            json!({ "ask": false, "reason": "chose_starter", "chosen": "starter" }),
            "bug: an account that chose the free plan is not told it chose starter"
        );
    }

    #[test]
    fn a_choice_names_no_other_field() {
        assert!(
            serde_json::from_value::<PlanChoiceBody>(json!({ "choice": "starter", "tier": "x" }))
                .is_err(),
            "bug: a plan choice accepts fields it never reads"
        );
        let body: PlanChoiceBody = serde_json::from_value(json!({ "choice": "starter" })).unwrap();
        assert_eq!(
            body.choice, CHOICE_STARTER,
            "bug: the choice read is not the one sent"
        );
    }
}

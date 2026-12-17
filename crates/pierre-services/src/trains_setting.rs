// ABOUTME: A coach's « I train too » setting: the one write behind PUT /api/me/trains (carnet#2150)
// ABOUTME: Records the answer on a row of its own, keeps the coach's role, and moves their own threads to the answer's agent

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach's « I train too » setting (carnet#2150).
//!
//! A coach says at onboarding whether they train; the app lets them change
//! it later. [`set_trains`] is the one write behind that change, so no client
//! writes the step rows or knows the rule behind them. Every surface reads
//! the answer back from those rows ([`intake::trains`]).

use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::agents::Agent;
use pierre_core::models::TenantId;
use pierre_database::RepositoryRegistry;
use serde_json::json;
use uuid::Uuid;

use crate::intake::{
    self, STATUS_COMPLETE, STATUS_NOT_APPLICABLE, STEP_ABOUT_YOU, STEP_OWN_TRAINING, STEP_PARQ,
    STEP_PROFILE_TYPE,
};
use crate::{coach_roster, conversation_forge, default_agent};

/// The `details.reason` of the 403 that refuses the setting ([`set_trains`])
/// to an account that coaches nobody. A wire value.
pub const NOT_A_COACH: &str = "not_a_coach";

/// Set whether a coach trains too, and return the answer as
/// [`intake::trains`] then reads it: the write behind `PUT /api/me/trains`.
///
/// In this order, so a call that fails part-way finishes when it is sent
/// again:
///
/// 1. The account is recorded as coaching others: always when they turn
///    training off, as every surface records a coach who does not train, and
///    when they turn it on with coach access, so their answer reads « both »
///    and not « athlete ».
/// 2. When the side their own thread answers from changes (the coach-only
///    answer is on record and they now train, or it is not and they now do
///    not), their own thread and their plan thread move to the new side's
///    agent (`follow_the_answer`). This comes before any step row: until the
///    rows record the new answer, a call sent again still finds the side to
///    change and finishes moving them, and once they do, sending the same
///    answer again moves nothing.
/// 3. The step rows. On, the coach-only answer goes wherever it is recorded,
///    the setting's own row (`own_training`) and any waiver the wizard or
///    the chat intake left on `about_you` or `parq`, each deleted only while
///    it still holds [`STATUS_NOT_APPLICABLE`]: a PAR-Q never answered then
///    has no row, so Home asks it and so does a conversation a chat app
///    opens ([`intake::is_outstanding`]). Off, the setting's own row records
///    the coach-only answer, so no step the person answered or put off is
///    written over.
/// 4. The role question, answered if it was not: its row comes after the
///    coach-only answer, so a read in between never finds « trains » for a
///    coach who just said they do not (carnet#2060). A role row that already
///    says so is left alone: the connect-stall sweep reads its time as the
///    day the person answered.
/// 5. Off, last and every time, the athlete's agent selection is released
///    ([`intake::release_coach_only_agent`]); nothing before it reads the
///    selection it releases.
///
/// `tenant_id` is the audit column of the rows written. The account is still
/// a coach when the call is sent again, except one whose only mark as a coach
/// was a coach-only answer: turning training on takes that answer away, so a
/// retry is refused.
///
/// # Errors
///
/// `PermissionDenied` with `details.reason` [`NOT_A_COACH`] for an account
/// that coaches nobody (no coach access, no answer that they coach others and
/// no coach-only answer), in either direction: an athlete's own steps are
/// theirs, and are not taken away by a coach's setting. The repository error
/// when a read or a write fails.
pub async fn set_trains(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant_id: Option<&str>,
    training: bool,
) -> AppResult<Option<bool>> {
    if !coach_roster::account_coaches(repos, user_id).await? {
        let mut refusal = AppError::new(
            ErrorCode::PermissionDenied,
            "Only a coach can say whether they also train",
        );
        refusal.details = Some(Box::new(json!({ "reason": NOT_A_COACH })));
        return Err(refusal);
    }
    let holds_coach_access = repos
        .users
        .get_global(user_id)
        .await?
        .is_some_and(|user| user.manages_roster);
    if !training || holds_coach_access {
        repos.users.set_coaches_others(user_id, true).await?;
    }
    let onboarding = repos.user_onboarding.as_ref();
    let user_key = user_id.to_string();
    let steps = onboarding.get_onboarding_steps(&user_key).await?;
    if intake::athlete_steps_waived(&steps) == training {
        follow_the_answer(repos, user_id, training).await?;
    }
    if training {
        for step_id in [STEP_OWN_TRAINING, STEP_ABOUT_YOU, STEP_PARQ] {
            onboarding
                .clear_onboarding_step(&user_key, step_id, STATUS_NOT_APPLICABLE)
                .await?;
        }
    } else {
        onboarding
            .set_onboarding_step(
                &user_key,
                STEP_OWN_TRAINING,
                STATUS_NOT_APPLICABLE,
                None,
                tenant_id,
            )
            .await?;
    }
    if !intake::answered(&steps, STEP_PROFILE_TYPE) {
        onboarding
            .set_onboarding_step(
                &user_key,
                STEP_PROFILE_TYPE,
                STATUS_COMPLETE,
                None,
                tenant_id,
            )
            .await?;
    }
    if !training {
        intake::release_coach_only_agent(
            repos.tenants.as_ref(),
            user_id,
            STEP_OWN_TRAINING,
            STATUS_NOT_APPLICABLE,
        )
        .await?;
    }
    Ok(intake::trains(
        &onboarding.get_onboarding_steps(&user_key).await?,
    ))
}

/// Move the coach's own thread and plan thread, in every membership, to the
/// agent of the side they now answer from.
///
/// The agent comes from the answer alone, never from a selection the call
/// releases: off, the roster agent
/// ([`default_agent::own_thread_default`]); on, an athlete-facing agent they
/// selected, else the first athlete-facing one
/// ([`conversation_forge::selected_agent_id`], the rule a room reads). On, a
/// coach-facing selection is cleared first, as a room ignores it: the roster
/// agent a coach who did not train may have bound answers nobody who trains,
/// and their messaging DM would rebind to it at every turn.
///
/// An in-app thread keeps its agent from turn to turn, so the changed answer
/// reaches it only here. A thread moves when it runs on no agent, or on a
/// system agent of the side being left ([`follows`]); one on an agent they
/// created or installed is their own choice and stays. The threads are read as
/// they stand, never adopted or forged: one not there yet is forged later on
/// the answer's agent.
///
/// # Errors
///
/// Returns the repository error when a read, a selection or a rebind fails.
async fn follow_the_answer(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    training: bool,
) -> AppResult<()> {
    let system = repos.agents.list_catalogue_system_agents().await?;
    let chat = repos.chat.as_ref();
    let user_key = user_id.to_string();
    for tenant_id in repos.tenants.list_membership_tenant_ids(user_id).await? {
        let answer = if training {
            drop_coach_facing_selection(repos, tenant_id, user_id).await?;
            conversation_forge::selected_agent_id(repos, tenant_id, &user_key)
                .await
                .or_else(|| default_agent::own_thread_default(&system, false))
        } else {
            default_agent::own_thread_default(&system, true)
        };
        let own = chat.personal_conversation(&user_key, tenant_id).await?;
        let plan = chat.plan_thread_conversation(&user_key, tenant_id).await?;
        let threads = [own, plan].into_iter().flatten();
        for thread in threads {
            let bound = thread.agent_id.as_deref();
            if follows(bound, &system, training) && bound != answer.as_deref() {
                chat.set_conversation_agent_id(&thread.id, answer.as_deref(), tenant_id)
                    .await?;
            }
        }
    }
    Ok(())
}

/// Clear `user_id`'s selection in `tenant_id` when it is a coach-facing agent.
///
/// # Errors
///
/// Returns the repository error when the selection or its agent cannot be
/// read, or the selection cannot be cleared.
async fn drop_coach_facing_selection(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<()> {
    let Some(selected) = repos.tenants.get_selected_agent(tenant_id, user_id).await? else {
        return Ok(());
    };
    let agent = repos
        .agents
        .get_by_id(&selected, user_id, tenant_id)
        .await?;
    if agent.is_some_and(|agent| agent.is_coach_facing()) {
        repos
            .tenants
            .set_selected_agent(tenant_id, user_id, None)
            .await?;
    }
    Ok(())
}

/// Whether a thread bound to `bound` moves with the answer: it runs on no
/// agent, or on one of the `system` agents from the side being left, a
/// coach-facing one when the coach now trains (`training`) and an
/// athlete-facing one when they now do not. Any other agent is one they
/// created or installed, and stays.
fn follows(bound: Option<&str>, system: &[Agent], training: bool) -> bool {
    let Some(bound) = bound else {
        return true;
    };
    system
        .iter()
        .find(|agent| agent.id.to_string() == bound)
        .is_some_and(|agent| agent.is_coach_facing() == training)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROSTER: &str = "00000000-0000-0000-0000-00000000000a";
    const ENDURANCE: &str = "00000000-0000-0000-0000-00000000000c";
    const OWN_PICK: &str = "00000000-0000-0000-0000-00000000000d";

    fn system_agent(id: &str, tags: &[&str]) -> Agent {
        serde_json::from_value(json!({
            "id": id,
            "user_id": "00000000-0000-0000-0000-000000000001",
            "tenant_id": "00000000-0000-0000-0000-000000000002",
            "title": id,
            "description": null,
            "system_prompt": "Test.",
            "category": "training",
            "tags": tags,
            "token_count": 0,
            "created_at": "2026-12-17T00:00:00Z",
            "updated_at": "2026-12-17T00:00:00Z",
        }))
        .unwrap()
    }

    fn catalogue() -> Vec<Agent> {
        vec![
            system_agent(ROSTER, &[Agent::COACH_TOOL_TAG]),
            system_agent(ENDURANCE, &["endurance"]),
        ]
    }

    #[test]
    fn a_thread_on_no_agent_follows_either_way() {
        for training in [false, true] {
            assert!(
                follows(None, &catalogue(), training),
                "bug: a thread on the house prompt keeps it after turning training {training}"
            );
        }
    }

    #[test]
    fn a_thread_on_the_side_being_left_follows() {
        assert!(
            follows(Some(ROSTER), &catalogue(), true),
            "bug: a coach who now trains keeps the roster agent"
        );
        assert!(
            follows(Some(ENDURANCE), &catalogue(), false),
            "bug: a coach who now does not train keeps an athlete's agent"
        );
    }

    #[test]
    fn a_thread_already_on_the_new_side_stays() {
        assert!(
            !follows(Some(ENDURANCE), &catalogue(), true),
            "bug: an athlete's agent was moved on turning training on"
        );
        assert!(
            !follows(Some(ROSTER), &catalogue(), false),
            "bug: the roster agent was moved on turning training off"
        );
    }

    #[test]
    fn a_thread_on_an_agent_they_created_or_installed_stays() {
        for training in [false, true] {
            assert!(
                !follows(Some(OWN_PICK), &catalogue(), training),
                "bug: their own agent was taken on turning training {training}"
            );
        }
    }
}

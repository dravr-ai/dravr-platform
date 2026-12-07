// ABOUTME: The derived content an activity's own thread carries, held to the terms of the provider it is about
// ABOUTME: Rows carry their own provenance stamp; a thread opened from an activity carries it on the conversation itself

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Derived content over an external transport (carnet#769).
//!
//! Content derived from an athlete's data is stamped where it is written: a
//! reply, a fact, a note, a plan and the rest carry the
//! [`TransportPolicy`] of what they were built from, and a reader withholds a
//! stamped row from an external caller — in its SQL where it lists, with
//! [`ai_scope::admit_derived`](pierre_providers::ai_scope::admit_derived)
//! where it reads one.
//!
//! One kind of content carries its provenance on a link rather than on its
//! rows: a conversation opened from an activity's view is about that activity
//! (`activity_conversations`). Its first question names the activity, its
//! title may too, and every turn in it reasons over it — so writing the link
//! marks the conversation with the activity's terms, and the whole thread is
//! held to them. The mark is the conversation's and outlives the link: an
//! erased, replaced, unlinked or purged activity leaves its thread no more
//! widely read than when it was opened. A live first-party-only link holds
//! the thread too, so a link whose writer left no mark (one that predates
//! the marks) never reads it more widely either: the thread takes the
//! stricter of the two.

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_core::transport::TransportPolicy;
use pierre_providers::ai_scope;

use crate::runtime::ToolRuntime;

/// The terms a thread of `tenant_id` is held to.
///
/// First-party-only once a first-party-only activity's view opened it,
/// whatever became of that activity's link since, and while a live
/// first-party-only link names it, whether or not its writer marked it;
/// [`TransportPolicy::AnyTransport`] for a thread no such activity opened.
///
/// # Errors
///
/// The repository error when the conversation's mark or links cannot be
/// read.
pub async fn thread_policy(
    runtime: &dyn ToolRuntime,
    tenant_id: &TenantId,
    conversation_id: &str,
) -> AppResult<TransportPolicy> {
    runtime
        .repos()
        .activity_conversations
        .conversation_transport_policy(tenant_id, conversation_id)
        .await
}

/// Refuse an external caller a thread opened from a first-party-only
/// activity; a no-op on Dravr's own surfaces.
///
/// # Errors
///
/// [`ErrorCode::UnavailableOverTransport`](pierre_core::errors::ErrorCode::UnavailableOverTransport)
/// when the thread is withheld here, and the repository error when the
/// conversation's mark or links cannot be read.
pub async fn refuse_withheld_thread(
    runtime: &dyn ToolRuntime,
    tenant_id: &TenantId,
    conversation_id: &str,
) -> AppResult<()> {
    if !ai_scope::serving_external() {
        return Ok(());
    }
    let policy = thread_policy(runtime, tenant_id, conversation_id).await?;
    if policy.is_first_party_only() {
        return Err(withheld_thread_refusal());
    }
    Ok(())
}

/// The refusal of a thread withheld from an external caller, in the one
/// wording every route withholding a thread uses, so the caller learns
/// nothing of why it was withheld.
#[must_use]
pub fn withheld_thread_refusal() -> AppError {
    AppError::unavailable_over_transport("this conversation is not available over this interface")
}

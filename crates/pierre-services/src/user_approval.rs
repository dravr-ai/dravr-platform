// ABOUTME: UserApprovalNotifier — the injected seam for notifying a just-approved user, and the one
// ABOUTME: announcement every approval surface makes: the user.approved notify event, then the user told
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! User-approval notification seam.
//!
//! Every approval path (admin REST, web-admin, Slack ops button, and
//! registration auto-approve) notifies the approved user identically: an
//! account-approved email plus a message on each of their linked messaging
//! channels (Telegram/WhatsApp/Slack/…). The concrete implementation lives in
//! the binary (`pierre-server`), where the email service and messaging
//! adapters are wired; it is injected into each approval path's context behind
//! this trait so the route crates need no messaging dependency.
//!
//! [`announce_approval`] is the one announcement of an approval: the admin
//! API, a pre-approval allow, the Slack sign-up room and a paid plan all
//! raise the same `user.approved` event and tell the user the same way.

use std::sync::Arc;

use async_trait::async_trait;
use pierre_core::models::Tenant;
use pierre_database::RepositoryRegistry;
use pierre_middleware::redaction::mask_email;
use tracing::{info, warn};
use uuid::Uuid;

use crate::analytics::cache_user_email;
use crate::invitation::IssuedInvitation;

/// Notifies a just-approved user across every surface.
///
/// Best-effort by contract: implementations log and swallow per-surface
/// failures so a notification never fails the approval itself. The user's
/// tenant(s) and linked channels are resolved by the implementation, so
/// callers pass only the user's identity.
#[async_trait]
pub trait UserApprovalNotifier: Send + Sync {
    /// Send the account-approved email and a localized "approved" message to
    /// each of the user's linked messaging channels.
    async fn notify_user_approved(&self, user_id: Uuid, email: &str, display_name: Option<&str>);

    /// Send the invitation email carrying its single-use accept link, and say
    /// whether it went out.
    ///
    /// Takes the issued invitation rather than a user id because an invitee
    /// has no account yet, and therefore no linked channels either: this
    /// reaches them by email alone. The link's origin is resolved by the
    /// implementation, which is where the frontend origin is configured.
    ///
    /// Returns `false` when no mail service or frontend origin is configured,
    /// or the send failed. The token exists only in `invitation`, so an
    /// invitation that was not mailed is one nobody can redeem, and the caller
    /// withdraws it instead of reporting it sent.
    async fn notify_user_invited(&self, invitation: &IssuedInvitation) -> bool;
}

/// A context that hands out the approval notifier.
///
/// A route crate whose context trait lives in `pierre-runtime-context`, below
/// this crate, cannot name [`UserApprovalNotifier`] there; it takes this as a
/// second bound instead. `None` where the binary was built without the
/// messaging surfaces the notifier reaches.
pub trait ApprovalNotifierSource: Send + Sync {
    /// The notifier an approval tells the user through, when one is wired.
    fn approval_notifier(&self) -> Option<Arc<dyn UserApprovalNotifier>>;
}

/// The account an approval made active, as it is announced.
#[derive(Debug, Clone, Copy)]
pub struct ApprovedAccount<'account> {
    /// The account's id.
    pub id: Uuid,
    /// The account's email, which the approval email goes to.
    pub email: &'account str,
    /// The account's display name, when set.
    pub display_name: Option<&'account str>,
}

/// Announce an approval: raise the `user.approved` notify event, then tell the user.
///
/// The one announcement for every surface that approves an account: the
/// admin API, a pre-approval allow, the Slack sign-up room and a paid plan.
/// `approved_by` names the surface or the admin, as the approvals room reads
/// it.
///
/// The identity cache is warmed first because the notify enricher only
/// attaches `user_email` when the record carries `user_id` and that id
/// resolves: an approved account is not otherwise guaranteed to be cached,
/// and without both the Slack message loses the subject entirely.
///
/// Best-effort, like the notifier it calls: a failed tenant read only costs
/// the event its attribution, and nothing here fails the approval.
pub async fn announce_approval(
    repos: &RepositoryRegistry,
    notifier: Option<&dyn UserApprovalNotifier>,
    account: &ApprovedAccount<'_>,
    approved_by: &str,
) {
    let user_id = account.id;
    cache_user_email(&user_id.to_string(), account.email);
    // The tenant sign-up keyed its events on, so user.approved lands on the
    // same identity instead of the shared `service` one.
    let tenant_id = repos
        .tenants
        .list_for_user(user_id)
        .await
        .ok()
        .and_then(|tenants| Tenant::attribution_tenant(&tenants, user_id));
    info!(
        target: "notify",
        event = "user.approved",
        user_id = %user_id,
        tenant_id = tenant_id.map(display),
        approved_by = %approved_by,
        "user account approved"
    );

    // Tell the user: the approval email and a message on each linked channel.
    if let Some(notifier) = notifier {
        notifier
            .notify_user_approved(user_id, account.email, account.display_name)
            .await;
    } else {
        warn!(
            recipient = %mask_email(account.email),
            "No approval notifier wired — account-approved email not sent"
        );
    }
}

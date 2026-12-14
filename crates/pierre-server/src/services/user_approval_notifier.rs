// ABOUTME: ApprovalNotifier — the concrete UserApprovalNotifier wired in the binary:
// ABOUTME: the account-approved email, a localized message on each linked channel, then any unasked analytics question.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Binary-side implementation of [`UserApprovalNotifier`].
//!
//! Built once from the assembled [`ServerContext`] and injected (behind the
//! trait) into every approval path so REST, web-admin, the Slack ops button,
//! and registration auto-approve all notify the user the same way. Every step
//! is best-effort — failures are logged, never propagated, so a notification
//! can't fail the approval. Every outcome — sent, skipped, failed — is logged
//! at INFO or WARN with the masked recipient, since the deployed server runs
//! at INFO and an admin needs to tell "sent" from "skipped" there.

use std::sync::Arc;

use async_trait::async_trait;
use pierre_contremaitre::messaging_strings::{MessagingStringsRegistry, KEY_REGISTRATION_APPROVED};
use pierre_core::models::InvitationKind;
use pierre_database::RepositoryRegistry;
use pierre_email::ResendEmailService;
use pierre_middleware::redaction::mask_email;
use pierre_services::channel_adapters::ChannelAdapterFactory;
use pierre_services::invitation::{IssuedInvitation, INVITATION_TTL_DAYS};
use pierre_services::messaging_broadcast::send_to_linked_channels;
use pierre_services::user_approval::UserApprovalNotifier;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::messaging_ingress::consent_ask::ask_linked_chats_after_approval;

/// Account-approved notifier: sends the approval email plus a localized message
/// on each of the user's linked messaging channels.
pub(crate) struct ApprovalNotifier {
    repos: Arc<RepositoryRegistry>,
    email_service: Option<Arc<ResendEmailService>>,
    strings: Arc<MessagingStringsRegistry>,
    frontend_url: Option<String>,
    /// Builds the adapter each linked chat is reached through: the factory
    /// the context was built on.
    adapters: Arc<dyn ChannelAdapterFactory>,
}

impl ApprovalNotifier {
    /// Build the injectable notifier from the assembled server context.
    #[must_use]
    pub(crate) fn from_context(resources: &ServerContext) -> Arc<dyn UserApprovalNotifier> {
        Arc::new(Self {
            repos: resources.common.repos.clone(),
            email_service: resources.common.email_service.clone(),
            strings: resources.mcp.messaging_strings_registry.clone(),
            frontend_url: resources.common.config.frontend_url.clone(),
            adapters: Arc::clone(&resources.mcp.channel_adapters),
        })
    }

    /// Send the account-approved email; no-op (logged) when email is unconfigured.
    async fn send_email(&self, email: &str, display_name: Option<&str>) {
        let recipient = mask_email(email);
        let Some(svc) = &self.email_service else {
            warn!(%recipient, "Email service not configured — skipping account-approved email");
            return;
        };
        match svc
            .send_registration_approved(email, display_name, self.frontend_url.as_deref())
            .await
        {
            Ok(()) => info!(%recipient, "Account-approved email sent"),
            Err(e) => warn!(%recipient, error = %e, "Failed to send account-approved email"),
        }
    }

    /// Send the approval message to each of the user's linked channels.
    ///
    /// Rendered per link locale through the shared proactive path — the same
    /// one the notification messaging sink uses, so "which channels has this
    /// user linked, and how do we reach them" is resolved in one place. That
    /// path reads the user's links across every tenant that stores one, each
    /// link once, so a single call reaches every chat without sending twice.
    async fn send_channel_messages(&self, user_id: Uuid) {
        send_to_linked_channels(
            self.repos.messaging.as_ref(),
            self.adapters.as_ref(),
            user_id,
            |locale| self.strings.render(KEY_REGISTRATION_APPROVED, locale, &[]),
        )
        .await;
    }
}

#[async_trait]
impl UserApprovalNotifier for ApprovalNotifier {
    async fn notify_user_approved(&self, user_id: Uuid, email: &str, display_name: Option<&str>) {
        self.send_email(email, display_name).await;
        self.send_channel_messages(user_id).await;
        // A chat sign-up linked while pending was not asked at link time; it
        // is asked now, after the approval message (carnet#1366).
        ask_linked_chats_after_approval(
            &self.repos,
            self.adapters.as_ref(),
            &self.strings,
            user_id,
        )
        .await;
    }

    async fn notify_user_invited(&self, invitation: &IssuedInvitation) -> bool {
        let recipient = mask_email(&invitation.email);
        let Some(svc) = &self.email_service else {
            warn!(%recipient, "Email service not configured — skipping invitation email");
            return false;
        };
        let Some(frontend_url) = self.frontend_url.as_deref() else {
            warn!(%recipient, "No frontend URL configured — skipping invitation email");
            return false;
        };
        let accept_url = invitation.url(frontend_url);
        // A coach-seat invitation says the seat is ready; its link is the same
        // single-use accept link, locked to the same address. An alpha
        // invitation reads as an account's: its cohort is granted on
        // redemption.
        let sent = match invitation.kind {
            InvitationKind::Account | InvitationKind::Alpha => {
                svc.send_invitation(&invitation.email, &accept_url, INVITATION_TTL_DAYS)
                    .await
            }
            InvitationKind::CoachSeat => {
                svc.send_coach_seat_invitation(&invitation.email, &accept_url, INVITATION_TTL_DAYS)
                    .await
            }
        };
        match sent {
            Ok(()) => {
                info!(%recipient, "Invitation email sent");
                true
            }
            Err(e) => {
                warn!(%recipient, error = %e, "Failed to send invitation email");
                false
            }
        }
    }
}

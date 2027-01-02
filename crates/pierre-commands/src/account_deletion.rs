// ABOUTME: Handler for /deleteaccount — the messaging path to self-serve account deletion, behind a typed-email step
// ABOUTME: Runs the same removal as the app (grants revoked upstream, every owned row gone) with the same refusals
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `/deleteaccount` and `/deleteaccount <email>`.
//!
//! The bare command is the warning: what a delete erases, which providers it
//! disconnects, what blocks it, and the exact confirmation to send. The
//! confirmation names the account's email, typed in a direct message so it is
//! never posted to a shared room. A messaging channel authenticates its sender
//! by a verified channel link, so the typed email is the deliberate step a
//! password is in the app — a password is never asked for in a chat
//! transcript. Neither form runs for an outside client, such as an API key:
//! the account is deleted from Dravr's own app or a linked chat.
//!
//! Deletion is [`user_removal::remove_user`], the path the app's
//! `POST /api/user/account-deletion` and the admin console run, so the
//! refusals are the same: the platform's last active admin is refused (an
//! admin deletes its own account otherwise, carnet#1589), and rows other
//! people rely on refuse the delete naming each, with nothing touched.

use async_trait::async_trait;
use dravr_canot::commands::CommandResponse;
use pierre_auth::apple_oidc::AppleOidcClient;
use pierre_auth::firebase_identity::FirebaseIdentityDeleter;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_DELETE_ACCOUNT_BLOCKED,
    KEY_DELETE_ACCOUNT_BLOCKER_ADMIN_CONFIG_AUDIT,
    KEY_DELETE_ACCOUNT_BLOCKER_ADMIN_CONFIG_OVERRIDE, KEY_DELETE_ACCOUNT_BLOCKER_APPROVED_USER,
    KEY_DELETE_ACCOUNT_BLOCKER_AUTHORED_AGENT, KEY_DELETE_ACCOUNT_BLOCKER_BILLING_SUBSCRIPTION,
    KEY_DELETE_ACCOUNT_BLOCKER_COACHES_COACHING_GROUP,
    KEY_DELETE_ACCOUNT_BLOCKER_CREATED_GROUP_INVITE, KEY_DELETE_ACCOUNT_BLOCKER_LLM_CREDENTIALS,
    KEY_DELETE_ACCOUNT_BLOCKER_OWNS_COACHING_GROUP, KEY_DELETE_ACCOUNT_BLOCKER_OWNS_TENANT,
    KEY_DELETE_ACCOUNT_BLOCKER_TENANT_OAUTH_CREDENTIALS, KEY_DELETE_ACCOUNT_DM_ONLY,
    KEY_DELETE_ACCOUNT_DONE, KEY_DELETE_ACCOUNT_EMAIL_MISMATCH, KEY_DELETE_ACCOUNT_FAILED,
    KEY_DELETE_ACCOUNT_PROVIDERS, KEY_DELETE_ACCOUNT_WARNING,
};
use pierre_core::errors::AppError;
use pierre_core::models::{normalize_email, UserReference, UserReferenceKind};
use pierre_providers::ai_scope;
use pierre_services::admin_ops::AccountCaller;
use pierre_services::oauth_flow::OAuthService;
use pierre_services::product_update_contacts::ProductUpdateContacts;
use pierre_services::user_removal::{self, ExternalIdentities, UserRemoval};
use std::collections::BTreeSet;
use tracing::{info, warn};

use crate::dispatch::outside_command_refused;
use crate::{CommandHandler, PlatformCommandContext};

/// The catalogue key a blocker's line reads as.
const fn blocker_key(kind: UserReferenceKind) -> &'static str {
    match kind {
        UserReferenceKind::OwnsCoachingGroup => KEY_DELETE_ACCOUNT_BLOCKER_OWNS_COACHING_GROUP,
        UserReferenceKind::CoachesCoachingGroup => {
            KEY_DELETE_ACCOUNT_BLOCKER_COACHES_COACHING_GROUP
        }
        UserReferenceKind::CreatedGroupInvite => KEY_DELETE_ACCOUNT_BLOCKER_CREATED_GROUP_INVITE,
        UserReferenceKind::AdminConfigOverride => KEY_DELETE_ACCOUNT_BLOCKER_ADMIN_CONFIG_OVERRIDE,
        UserReferenceKind::AdminConfigAudit => KEY_DELETE_ACCOUNT_BLOCKER_ADMIN_CONFIG_AUDIT,
        UserReferenceKind::TenantOAuthCredentials => {
            KEY_DELETE_ACCOUNT_BLOCKER_TENANT_OAUTH_CREDENTIALS
        }
        UserReferenceKind::LlmCredentials => KEY_DELETE_ACCOUNT_BLOCKER_LLM_CREDENTIALS,
        UserReferenceKind::ApprovedUser => KEY_DELETE_ACCOUNT_BLOCKER_APPROVED_USER,
        UserReferenceKind::OwnsTenant => KEY_DELETE_ACCOUNT_BLOCKER_OWNS_TENANT,
        UserReferenceKind::AuthoredAgent => KEY_DELETE_ACCOUNT_BLOCKER_AUTHORED_AGENT,
        UserReferenceKind::BillingSubscription => KEY_DELETE_ACCOUNT_BLOCKER_BILLING_SUBSCRIPTION,
    }
}

/// The refusal naming each blocker, one line each.
fn blocked_text(
    reg: &MessagingStringsRegistry,
    locale: &str,
    blockers: &[UserReference],
) -> String {
    let lines: Vec<String> = blockers
        .iter()
        .map(|b| {
            format!(
                "• {}",
                reg.render(blocker_key(b.kind), locale, &[&b.detail])
            )
        })
        .collect();
    reg.render(KEY_DELETE_ACCOUNT_BLOCKED, locale, &[&lines.join("\n")])
}

/// Handler for `/deleteaccount` — warn, then delete on the typed email. The
/// account's Firebase identity goes with it, deleted server-side, since a chat
/// channel holds no Firebase session.
#[derive(Debug)]
pub struct DeleteAccountHandler;

#[async_trait]
impl CommandHandler for DeleteAccountHandler {
    /// Deleting the account is the owner's decision alone: an admin deletes
    /// through the admin console, never from a support session's chat
    /// (carnet#1634). The bare warning deletes nothing, so it is still read.
    fn outlives_support_session(&self, args: &[String]) -> bool {
        !args.is_empty()
    }

    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        // The warning hands over the confirmation to type. An outside client
        // is refused that step, so it is refused the warning too.
        if ai_scope::served_outside(false) {
            return Err(outside_command_refused());
        }
        let repos = ctx.ctx.repos();
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();
        let user = repos
            .users
            .get_global(ctx.user_id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("User {}", ctx.user_id)))?;

        let blockers = repos.users.deletion_blockers(user.id).await?;
        if !blockers.is_empty() {
            return Ok(CommandResponse::text(blocked_text(reg, locale, &blockers)));
        }

        let Some(typed) = ctx.args.first() else {
            let providers: BTreeSet<String> = user_removal::held_providers(repos, user.id)
                .await?
                .into_iter()
                .map(|held| held.provider)
                .collect();
            let mut text = reg.render(KEY_DELETE_ACCOUNT_WARNING, locale, &[&user.email]);
            if !providers.is_empty() {
                let names: Vec<String> = providers.into_iter().collect();
                text.push_str("\n\n");
                text.push_str(&reg.render(
                    KEY_DELETE_ACCOUNT_PROVIDERS,
                    locale,
                    &[&names.join(", ")],
                ));
            }
            return Ok(CommandResponse::rich_text(text));
        };

        if !ctx.is_direct_message {
            return Ok(CommandResponse::rich_text(reg.render(
                KEY_DELETE_ACCOUNT_DM_ONLY,
                locale,
                &[],
            )));
        }
        if normalize_email(typed) != normalize_email(&user.email) {
            return Ok(CommandResponse::rich_text(reg.render(
                KEY_DELETE_ACCOUNT_EMAIL_MISMATCH,
                locale,
                &[],
            )));
        }

        let runtime = &ctx.tool_runtime;
        let disconnector = OAuthService::new(runtime.data(), runtime.config().clone());
        let firebase = FirebaseIdentityDeleter::from_config(&runtime.config().firebase);
        let apple = AppleOidcClient::from_config(&runtime.config().oauth2_server);
        let contacts = ProductUpdateContacts::from_config(runtime.config());
        let user_id = user.id;
        let holder = AccountCaller::account_holder_on_messaging(user_id);
        let outcome = user_removal::remove_user(
            repos,
            Some(&disconnector),
            &ExternalIdentities {
                firebase: firebase.as_ref(),
                apple: apple.as_ref(),
            },
            contacts.as_ref(),
            Some(runtime.data().cache().as_ref()),
            &holder.acting_on(user)?,
        )
        .await?;
        let text = match outcome {
            UserRemoval::Removed(report) => {
                info!(
                    user_id = %user_id,
                    channel = %ctx.channel_type,
                    disconnected = report.disconnected.len(),
                    "Account deleted by its owner from a chat command"
                );
                reg.render(KEY_DELETE_ACCOUNT_DONE, locale, &[])
            }
            UserRemoval::Blocked(blockers) => blocked_text(reg, locale, &blockers),
            UserRemoval::Interrupted(interruption) => {
                warn!(
                    user_id = %user_id,
                    error = %interruption.error,
                    "Account deletion from a chat command was interrupted"
                );
                reg.render(KEY_DELETE_ACCOUNT_FAILED, locale, &[])
            }
        };
        Ok(CommandResponse::text(text))
    }
}

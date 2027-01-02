// ABOUTME: What proving an address does to credentials set before it was proven: a password chosen elsewhere ends, with all it opened
// ABOUTME: The one door the confirmation link, the in-chat code and a federated sign-in take when they prove an address

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Anyone can register an address they do not hold. Proving the address
//! therefore never vouches for the password already on the account: it is kept
//! only when the person proving it does so from the browser that chose it.
//!
//! The register form leaves a secret in the browser and its hash on the
//! account ([`AuthService::bind_password_to_browser`]); every other
//! stranger's door records that no browser is known. An account opened by an
//! invitation, an admin or a seeder carries neither, and keeps its password.

use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use pierre_auth::apple_oidc::APPLE_PROVIDER;
use pierre_auth::google_oidc::GOOGLE_PROVIDER;
use pierre_core::constant_time::secrets_equal;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{GrantActor, TenantId, User, UserStatus, FEDERATED_ONLY_PASSWORD_HASH};
use serde_json::Value;
use tokio::time::sleep;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::AuthService;

/// What an account records when no browser is known to have chosen its
/// password; no hash reads like it.
const UNBOUND: &str = "unbound";

/// How far ahead the session cut-off is set. Sessions are dated to the
/// second, and a sign-in that read the old password just before it was
/// replaced may still be minting one.
const SESSION_CUTOFF_LEAD_SECS: i64 = 2;

/// What proving an address came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressProof {
    /// The status the account now holds
    pub status: UserStatus,
    /// Whether the password was replaced, so the person needs a new one
    pub password_discarded: bool,
}

/// What an account's password is known about.
#[derive(Debug, Clone, Copy)]
struct PasswordStanding<'a> {
    /// What the account recorded of the browser that chose it
    chosen_in: Option<&'a str>,
    /// The browser proving the address, when it holds a secret
    proven_in: Option<&'a str>,
    status: UserStatus,
}

impl PasswordStanding<'_> {
    /// Whether whoever proves the address may not be who chose the password:
    /// another browser than the recorded one, or a waiting account that
    /// recorded none. An account already in use that recorded none was not
    /// opened by a stranger's sign-up and keeps its password.
    fn is_strangers(self) -> bool {
        self.chosen_in
            .map_or(self.status == UserStatus::Pending, |chosen_in| {
                self.proven_in.is_none_or(|proven_in| {
                    !secrets_equal(proven_in.as_bytes(), chosen_in.as_bytes())
                })
            })
    }
}

impl AuthService {
    /// Record that the password of `user_id`, just registered, was chosen in
    /// the browser whose secret hashes to `browser`: proving the address
    /// from there keeps it.
    ///
    /// # Errors
    ///
    /// The repository error when the write fails; the account then asks for
    /// a new password once its address is proven.
    pub async fn bind_password_to_browser(&self, user_id: Uuid, browser: &str) -> AppResult<()> {
        self.data
            .repos()
            .account_access
            .set_password_browser(user_id, browser)
            .await
    }

    /// Record that no browser is known to have chosen the password of an
    /// account a stranger's door just opened. A failed write is logged: the
    /// account exists, and while it waits it is read the same way.
    pub(super) async fn mark_password_unbound(&self, user_id: Uuid) {
        if let Err(e) = self.record_password_unbound(user_id).await {
            error!(user_id = %user_id, error = %e, "Account created but its password not recorded as unbound");
        }
    }

    /// Record that no browser is known to have chosen the password of
    /// `user_id`, for a door whose account would read as proven without it.
    ///
    /// # Errors
    ///
    /// The repository error when the write fails.
    pub(super) async fn record_password_unbound(&self, user_id: Uuid) -> AppResult<()> {
        self.bind_password_to_browser(user_id, UNBOUND).await
    }

    /// Record that `user_id`, just opened from a chat with a random secret
    /// nobody was told, has no password, so proving its address is not said
    /// to replace one. No browser is known for it either.
    ///
    /// # Errors
    ///
    /// The repository error when the write fails.
    pub async fn record_no_password(&self, user_id: Uuid) -> AppResult<()> {
        self.data
            .repos()
            .account_access
            .discard_password(user_id, FEDERATED_ONLY_PASSWORD_HASH, Some(UNBOUND))
            .await
    }

    /// Record that the password just set on `user_id` with a reset code was
    /// chosen in the browser whose secret hashes to `browser`, when the
    /// account still waits, its address is unproven and no browser is recorded:
    /// confirming the address from there then keeps it. Returns whether it was
    /// recorded.
    ///
    /// A proven account is left alone: a browser recorded on one that Google or
    /// Apple proved would have [`Self::email_already_proven`] read it as unproven.
    ///
    /// # Errors
    ///
    /// Not-found for an account that no longer exists, and the repository
    /// error when a read or write fails.
    pub async fn bind_reset_password(&self, user_id: Uuid, browser: &str) -> AppResult<bool> {
        let repos = self.data.repos();
        let user = repos
            .users
            .get_global(user_id)
            .await?
            .ok_or_else(|| AppError::not_found("User"))?;
        if user.user_status != UserStatus::Pending
            || self.email_already_proven(&user).await?
            || repos
                .account_access
                .password_browser(user_id)
                .await?
                .is_some()
        {
            return Ok(false);
        }
        self.bind_password_to_browser(user_id, browser).await?;
        Ok(true)
    }

    /// Record that the address of `user_id` is proven by a person whose
    /// browser secret hashes to `browser`, if it holds one, then apply the
    /// approval decision.
    ///
    /// On a first proof, credentials that may be a stranger's end before the
    /// proof is written ([`Self::discard_unproven_credentials`]), so the
    /// account never activates with them. An address already proven changes
    /// nothing.
    ///
    /// An approval that fails leaves the account waiting: the proof stands,
    /// and the next sign-in applies the same decision.
    ///
    /// # Errors
    ///
    /// Not-found for an account that no longer exists, and the repository
    /// error when a credential cannot be ended or the proof written.
    pub async fn prove_address(
        &self,
        user_id: Uuid,
        browser: Option<&str>,
    ) -> AppResult<AddressProof> {
        let password_discarded = self.discard_unproven_credentials(user_id, browser).await?;
        let first_proof = self
            .data
            .repos()
            .email_verification
            .mark_verified(user_id)
            .await?;
        let status = self
            .apply_approval_after_verification(user_id, first_proof)
            .await
            .unwrap_or_else(|e| {
                warn!(error = %e, user_id = %user_id, "Approval decision failed after the address was proven");
                UserStatus::Pending
            });
        Ok(AddressProof {
            status,
            password_discarded,
        })
    }

    /// End every credential of `user_id` when its address is unproven and
    /// its password may be a stranger's to the person now at `browser`.
    /// Returns whether it did.
    ///
    /// # Errors
    ///
    /// Not-found for an account that no longer exists, and the repository
    /// error when a read or write fails.
    pub async fn discard_unproven_credentials(
        &self,
        user_id: Uuid,
        browser: Option<&str>,
    ) -> AppResult<bool> {
        let repos = self.data.repos();
        let user = repos
            .users
            .get_global(user_id)
            .await?
            .ok_or_else(|| AppError::not_found("User"))?;
        if self.email_already_proven(&user).await? {
            return Ok(false);
        }
        let chosen_in = repos.account_access.password_browser(user_id).await?;
        let standing = PasswordStanding {
            chosen_in: chosen_in.as_deref(),
            proven_in: browser,
            status: user.user_status,
        };
        if !standing.is_strangers() {
            return Ok(false);
        }
        self.retire_credentials(user_id).await?;
        Ok(true)
    }

    /// Whether `user`'s holder had proven the account's email already: the
    /// confirmation link was followed, or the account was created or attached
    /// by a Firebase Google or Apple sign-in that verified the address it
    /// carries. An account like that is the athlete's own, so proving the
    /// address again retires nothing. One such a sign-in opened on an address
    /// it did not verify is marked unbound, and is not taken for proven.
    pub(super) async fn email_already_proven(&self, user: &User) -> AppResult<bool> {
        let repos = self.data.repos();
        if user.firebase_uid.is_some()
            && (user.auth_provider == GOOGLE_PROVIDER || user.auth_provider == APPLE_PROVIDER)
            && repos
                .account_access
                .password_browser(user.id)
                .await?
                .is_none()
        {
            return Ok(true);
        }
        repos.email_verification.is_verified(user.id).await
    }

    /// End every credential an account held before its email was proven: its
    /// password and Firebase link, its sessions, and everything they could
    /// have issued.
    ///
    /// The password goes first, then what mints a session without it, then
    /// the sessions, and this waits for their cut-off to pass, so a session
    /// minted for the person proving the address is never refused. What is
    /// revoked after that cannot be issued again; what mints a session is
    /// revoked once more there, over a sign-in that was under way. So is the
    /// password, over a change that was.
    ///
    /// The account reads as bound to no browser until the last write, so a
    /// retirement cut short is done again by the next proof.
    pub(super) async fn retire_credentials(&self, user_id: Uuid) -> AppResult<()> {
        let repos = self.data.repos();
        let access = &repos.account_access;

        access
            .discard_password(user_id, FEDERATED_ONLY_PASSWORD_HASH, Some(UNBOUND))
            .await?;
        let renewals = self.end_renewals(user_id).await?;
        self.end_sessions(user_id).await?;
        let late_renewals = self.end_renewals(user_id).await?;

        repos.password_reset.invalidate_tokens(user_id).await?;
        let grants = self.revoke_grants(user_id).await?;
        let keys = self.revoke_keys(user_id).await?;
        access.spend_pairing_codes(user_id).await?;
        let chat_links = self.remove_chat_links(user_id).await?;

        access
            .discard_password(user_id, FEDERATED_ONLY_PASSWORD_HASH, None)
            .await?;
        info!(
            user_id = %user_id,
            renewals = renewals + late_renewals,
            grants,
            keys,
            chat_links,
            "Retired the credentials an account held before its address was proven"
        );
        Ok(())
    }

    /// Revoke what mints a session without a password: the device refresh
    /// tokens, the authorization codes not yet redeemed, and the Google and
    /// Apple accounts that sign in to this one. Returns how many there were.
    async fn end_renewals(&self, user_id: Uuid) -> AppResult<u64> {
        let repos = self.data.repos();
        let tokens = repos
            .session_refresh_tokens
            .revoke_user_tokens(user_id, Timestamp::now())
            .await?;
        let codes = repos.account_access.spend_auth_codes(user_id).await?;
        let mut ended = tokens + codes;
        let identities = &repos.federated_identities;
        for provider in [GOOGLE_PROVIDER, APPLE_PROVIDER] {
            // One Firebase account may have signed in with several of them.
            while let Some(subject) = identities.subject_for_user(user_id, provider).await? {
                let unlinked = identities
                    .unlink_subject(provider, &subject, Timestamp::now())
                    .await?;
                // A link no older than this instant stays; never spin on it.
                if unlinked.is_none() {
                    break;
                }
                ended += 1;
            }
        }
        Ok(ended)
    }

    /// Refuse the account's sessions issued so far, and return once the
    /// cut-off has passed.
    async fn end_sessions(&self, user_id: Uuid) -> AppResult<()> {
        let now = Timestamp::now();
        let cutoff = now.epoch_seconds() + SESSION_CUTOFF_LEAD_SECS;
        self.data
            .repos()
            .account_access
            .end_sessions_before(user_id, cutoff)
            .await?;
        let wait = (cutoff * 1_000).saturating_sub(Timestamp::now().epoch_millis());
        sleep(Duration::from_millis(u64::try_from(wait).unwrap_or(0))).await;
        Ok(())
    }

    /// Revoke the connectors' refresh tokens and grants in every tenant of
    /// `user_id`, with the standing policies that would renew them. Returns
    /// how many grants ended.
    async fn revoke_grants(&self, user_id: Uuid) -> AppResult<usize> {
        let repos = self.data.repos();
        let standings = self.grant_standings();
        let user = user_id.to_string();
        let mut revoked = 0_usize;
        for tenant in repos.tenants.list_for_user(user_id).await? {
            let tenant_id = tenant.id.to_string();
            repos
                .oauth2_server
                .revoke_user_refresh_tokens(&user, &tenant_id)
                .await?;
            for grant in repos
                .oauth2_server
                .list_client_grants(&user, &tenant_id)
                .await?
            {
                if repos
                    .oauth2_server
                    .revoke_client_grant(&grant.id, &user, &tenant_id, GrantActor::Auto)
                    .await?
                {
                    revoked += 1;
                }
                standings
                    .forget(user_id, &tenant_id, &grant.client_id)
                    .await;
            }
        }
        Ok(revoked)
    }

    /// Revoke the MCP tokens, API keys and agent clients of `user_id`.
    /// Returns how many were live.
    async fn revoke_keys(&self, user_id: Uuid) -> AppResult<usize> {
        let repos = self.data.repos();
        let mut revoked = 0_usize;
        for token in repos.user_mcp_tokens.list_tokens(user_id).await? {
            if !token.is_revoked {
                repos
                    .user_mcp_tokens
                    .revoke_token(&token.id, user_id)
                    .await?;
                revoked += 1;
            }
        }
        for key in repos.api_keys.get_for_user(user_id).await? {
            if key.is_active {
                repos.api_keys.deactivate(&key.id, user_id).await?;
                revoked += 1;
            }
        }
        for client in repos.a2a.list_clients(&user_id).await? {
            if client.is_active {
                repos.a2a.deactivate_client(&client.id).await?;
                repos.a2a.invalidate_client_sessions(&client.id).await?;
                revoked += 1;
            }
        }
        Ok(revoked)
    }

    /// Remove every chat identity linked to `user_id`: a message from one is
    /// answered as the account. Returns how many there were.
    async fn remove_chat_links(&self, user_id: Uuid) -> AppResult<usize> {
        let messaging = &self.data.repos().messaging;
        let user = user_id.to_string();
        let links = messaging.list_channel_links_for_user(&user).await?;
        for link in &links {
            let field = |name: &str| link.get(name).and_then(Value::as_str);
            let (Some(tenant_id), Some(channel)) = (
                field("tenant_id").and_then(|raw| TenantId::parse_str(raw).ok()),
                field("channel_type"),
            ) else {
                return Err(AppError::internal(
                    "A channel link carries no tenant or channel",
                ));
            };
            messaging
                .delete_channel_link(tenant_id, &user, channel)
                .await?;
        }
        Ok(links.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_strangers(chosen_in: Option<&str>, proven_in: Option<&str>, status: UserStatus) -> bool {
        PasswordStanding {
            chosen_in,
            proven_in,
            status,
        }
        .is_strangers()
    }

    #[test]
    fn a_password_is_kept_only_from_the_browser_that_chose_it() {
        for status in [UserStatus::Pending, UserStatus::Active] {
            assert!(
                !is_strangers(Some("a"), Some("a"), status),
                "the same browser keeps it"
            );
            assert!(
                is_strangers(Some("a"), Some("b"), status),
                "another browser replaces it"
            );
            assert!(
                is_strangers(Some("a"), None, status),
                "so does one that holds no secret"
            );
            assert!(
                is_strangers(Some(UNBOUND), Some("a"), status),
                "and any browser, when none was recorded at sign-up"
            );
        }
    }

    #[test]
    fn an_account_that_recorded_nothing_keeps_its_password_once_in_use() {
        assert!(
            is_strangers(None, Some("a"), UserStatus::Pending),
            "a waiting account is not vouched for"
        );
        assert!(
            !is_strangers(None, None, UserStatus::Active),
            "an account an admin opened is"
        );
    }
}

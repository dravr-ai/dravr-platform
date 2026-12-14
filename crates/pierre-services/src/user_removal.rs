// ABOUTME: Removal of a user, and of one provider grant: every grant revoked upstream, then one transaction
// ABOUTME: The account, every provider's data, the tombstones and a chained receipt commit together or not at all

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Removing a user completely, from an admin surface.
//!
//! A user delete used to be `DELETE FROM users` and whatever the foreign keys
//! did with it. The token rows cascaded, so our own seat count dropped, but the
//! grant at the provider was never withdrawn: the athlete stayed authorized on
//! the Strava application and kept counting against Strava's athlete cap. And a
//! user referenced by a row that does not cascade — a group they own, an invite
//! they created — failed the delete outright, surfaced as a 500.
//!
//! This is the admin half of the disconnect chokepoint
//! (`OAuthService::disconnect_provider`), and it never re-implements a
//! disconnect. The admin routes reach the chokepoint through
//! [`ProviderDisconnector`], which [`OAuthService`] implements, so an admin's
//! disconnect revokes upstream, deletes the token and connection rows, purges
//! every row the provider contributed and raises `provider.disconnected`
//! exactly as the athlete's own does. What the provider answered is reported
//! per grant: the local rows go either way, so "disconnected" never stands in
//! for "revoked".
//!
//! A whole-account removal ([`remove_user`]) withdraws every grant at the
//! provider first ([`ProviderDisconnector::withdraw_upstream`]: network calls,
//! best-effort, each outcome recorded), then deletes everything in ONE
//! database transaction (`AccountDeletionRepository::delete_account`): every
//! provider's data, every row the user owns in a table no foreign key
//! cascades to, the account row, a tombstone per provider-side id and for
//! the email, and a hash-chained deletion receipt. The device logins it
//! approved as an admin are retired there too, as rows that stay and name
//! no account. It refuses to commit while a purged table still holds a row,
//! or a kept one still names the account. A delete that fails rolls all of that
//! back and comes back as an [`Interruption`], since the grants were already
//! withdrawn upstream. After the commit, the user's cache entries and their
//! cached email are evicted, and each provider raises `provider.disconnected`.
//!
//! A single-provider disconnect ([`disconnect_user_provider`]) still goes
//! through the chokepoint, and a failed one comes back as an [`Interruption`]
//! naming what was already done, its own grant included, since it may have
//! been revoked before the failure.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_auth::apple_oidc::{AppleOidcClient, AppleRevocation, APPLE_PROVIDER};
use pierre_auth::firebase_identity::{FirebaseIdentityDeleter, FirebaseIdentityRemoval};
use pierre_cache::Cache;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TenantId, UserReference};
use pierre_database::repositories::{
    AccountDeletion, AccountDeletionPlan, DeletionActor, PlannedBackend, DELETION_RETAINED,
};
use pierre_database::RepositoryRegistry;
use pierre_providers::backend_resolver;
use secrecy::SecretString;
use serde::Serialize;
use serde_json::json;
use tracing::{info, warn};
use uuid::Uuid;

use crate::admin_ops::{ActingOn, WithdrawnAdminCredentials};
use crate::analytics::{evict_user_cohort, evict_user_email};
use crate::calendar_sources::{withdraw_all_grants, GOOGLE_REVOKE_ENDPOINT};
use crate::firebase_identity_outbox;
use crate::oauth_flow::OAuthService;
use crate::product_update_contacts::ProductUpdateContacts;
use crate::provider_revocation::{self, DisconnectReason, RevocationOutcome};

/// How many blocking references a refusal names before summarising the rest.
const BLOCKERS_NAMED: usize = 10;

/// The disconnect chokepoint, as an admin surface reaches it.
///
/// The admin route crate holds neither the `DataContext` nor the server config
/// the chokepoint needs, so the composition root injects this seam instead —
/// the same shape as the approval notifier beside it.
#[async_trait]
pub trait ProviderDisconnector: Send + Sync {
    /// Disconnect `provider` for `user_id` within `tenant_id` through the
    /// user's own disconnect chokepoint: the grant is revoked at the provider,
    /// the token and connection rows are deleted (both halves of a coalesced
    /// pair for an athlete or an admin, the named grant alone for a seat
    /// reclaim or a revocation), every row they contributed is purged, and
    /// success is refused while any of them survives. `reason` names who asked on the
    /// `provider.disconnected` event. Returns what the provider said about
    /// the grant, since the local deletion never waits on it.
    async fn disconnect(
        &self,
        user_id: Uuid,
        provider: &str,
        tenant_id: TenantId,
        reason: DisconnectReason,
    ) -> AppResult<RevocationOutcome>;

    /// Withdraw every grant `provider` holds for `user_id` in `tenant_id` at
    /// the provider (the revocation, and the signed-in session's drop), deleting
    /// nothing here: the account deletion deletes the rows afterwards, in one
    /// transaction. Best-effort, so never an error: returns what the provider
    /// said.
    async fn withdraw_upstream(
        &self,
        user_id: Uuid,
        provider: &str,
        tenant_id: TenantId,
    ) -> RevocationOutcome;

    /// Whether this server can disconnect `provider` at all. A provider this
    /// build does not register has no revocation path here; the account
    /// delete clears its token and connection rows itself.
    fn supports(&self, provider: &str) -> bool;
}

#[async_trait]
impl ProviderDisconnector for OAuthService {
    async fn disconnect(
        &self,
        user_id: Uuid,
        provider: &str,
        tenant_id: TenantId,
        reason: DisconnectReason,
    ) -> AppResult<RevocationOutcome> {
        self.disconnect_provider(user_id, provider, Some(tenant_id.as_uuid()), reason)
            .await
    }

    async fn withdraw_upstream(
        &self,
        user_id: Uuid,
        provider: &str,
        tenant_id: TenantId,
    ) -> RevocationOutcome {
        provider_revocation::withdraw_upstream(self, user_id, tenant_id, provider).await
    }

    fn supports(&self, provider: &str) -> bool {
        self.data.provider_registry().is_supported(provider)
    }
}

/// One provider a user holds in one tenant, named as the athlete sees it
/// (`strava` for a `sciotte` mirror row), since that is the name the
/// disconnect chokepoint clears a whole coalesced pair by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldProvider {
    /// Tenant the token or connection row lives under.
    pub tenant_id: TenantId,
    /// User-facing provider name.
    pub provider: String,
}

impl HeldProvider {
    /// `strava (tenant …)`, as an admin reads it.
    #[must_use]
    pub fn describe(&self) -> String {
        format!("{} (tenant {})", self.provider, self.tenant_id)
    }
}

/// One provider disconnected through the chokepoint, and what the provider
/// said about its grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DisconnectedProvider {
    /// Tenant the token or connection row lived under.
    pub tenant_id: TenantId,
    /// User-facing provider name.
    pub provider: String,
    /// Whether the provider confirmed the revocation. Anything but `revoked`
    /// means the grant may still be authorized there, which an admin
    /// freeing a seat needs to know.
    pub revocation: RevocationOutcome,
}

impl DisconnectedProvider {
    /// The provider and tenant with the revocation's outcome, as an admin
    /// reads it.
    #[must_use]
    pub fn describe(&self) -> String {
        let held = format!("{} (tenant {})", self.provider, self.tenant_id);
        match &self.revocation {
            RevocationOutcome::Revoked => format!("{held} revoked at the provider"),
            RevocationOutcome::NoGrant => format!("{held} held no grant at the provider"),
            RevocationOutcome::Unconfirmed(reason) => format!(
                "{held} disconnected here, but the provider did not confirm the revocation ({reason}); the grant may still be authorized there"
            ),
        }
    }
}

/// Everything a user delete did, for the admin's response.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RemovalReport {
    /// Providers disconnected through the chokepoint, each with what the
    /// provider said about its grant.
    pub disconnected: Vec<DisconnectedProvider>,
    /// Providers this build cannot disconnect: nothing was revoked upstream
    /// for them, and the account delete cleared their token and connection
    /// rows itself.
    pub not_revocable: Vec<HeldProvider>,
    /// Coaching-group membership rows deleted.
    pub memberships_removed: u64,
    /// Every row the account delete removed itself, by table: the tables no
    /// foreign key cascades to on both engines.
    pub rows_removed: BTreeMap<String, u64>,
    /// What became of the account's Firebase identity at Google, deleted
    /// after the account itself.
    pub firebase_identity: FirebaseIdentityRemoval,
    /// What Apple answered each revocation of the account's Sign in with
    /// Apple authorization, asked before the account was deleted (App Store
    /// guideline 5.1.1(v)). Empty for an account that never signed in with
    /// Apple.
    pub apple_sign_in: Vec<AppleSignInRevocation>,
    /// The receipt and tombstones the deletion committed, and what the
    /// post-commit evictions did.
    pub ledger: DeletionLedger,
    /// The device logins the account approved as an admin that were still
    /// live: retired in the account's own transaction, with the ones already
    /// withdrawn, as rows that name no account. Empty for an account that
    /// held none. The
    /// impersonations it had open went with its row and are not counted. The
    /// caller records it (`admin_ops::record_withdrawn_admin_credentials`).
    pub admin_credentials: WithdrawnAdminCredentials,
}

/// What Apple answered the revocation of one Sign in with Apple
/// authorization an account held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppleSignInRevocation {
    /// `revoked`; Apple's error code; `unreachable`; `not_configured` when
    /// this server holds no Services ID to revoke with; `unreadable` when the
    /// stored token could not be read
    pub outcome: String,
    /// Whether the revocation was queued for the sweep to retry.
    ///
    /// Apple refused or could not be reached, and the deletion kept the
    /// token sealed in the outbox until Apple confirms
    pub queued_for_retry: bool,
    /// What Apple answered, when it was asked
    #[serde(skip)]
    answer: Option<AppleRevocation>,
}

impl AppleSignInRevocation {
    fn new(outcome: &str) -> Self {
        Self {
            outcome: outcome.to_owned(),
            queued_for_retry: false,
            answer: None,
        }
    }

    fn answered(revocation: AppleRevocation) -> Self {
        Self {
            outcome: revocation.outcome().to_owned(),
            queued_for_retry: revocation != AppleRevocation::Revoked,
            answer: Some(revocation),
        }
    }

    /// Whether Apple confirmed the authorization is gone.
    #[must_use]
    pub fn confirmed(&self) -> bool {
        self.outcome == AppleRevocation::Revoked.outcome()
    }
}

/// The identity providers an account's deletion reaches beyond this server.
///
/// Firebase, whose identity it deletes, and Apple, whose authorization it
/// revokes. Each is `None` when this server has none configured.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExternalIdentities<'a> {
    /// Deletes the account's Firebase Authentication user
    pub firebase: Option<&'a FirebaseIdentityDeleter>,
    /// Revokes the account's Sign in with Apple authorization
    pub apple: Option<&'a AppleOidcClient>,
}

/// What an account deletion left on the record, and the evictions after it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DeletionLedger {
    /// The deletion receipt's id.
    pub receipt_id: String,
    /// Its position in the receipt chain.
    pub receipt_seq: i64,
    /// Its hash, the chain's new head.
    pub receipt_hash: String,
    /// The tombstones left live: one per provider-side id and the email.
    pub tombstone_ids: Vec<String>,
    /// The copies the deletion could not delete, as the receipt records them.
    pub not_deleted: Vec<String>,
    /// Cache entries removed after the commit; `None` when no cache was
    /// given or it could not be reached (logged).
    pub cache_entries_removed: Option<u64>,
    /// Whether this process held the account's email for notify events and
    /// evicted it.
    pub identity_cache_evicted: bool,
}

/// A removal that failed part-way.
///
/// A disconnect the chokepoint accepted runs its revocation before the local
/// deletes, so one that fails may already have revoked its grant at the
/// provider: any failed disconnect is one of these, never a plain error that
/// would read as "nothing happened". A provider this build cannot disconnect
/// is refused before the chokepoint is called, so no failure here is one it
/// turned away up front.
#[derive(Debug, Clone)]
pub struct Interruption {
    /// Providers disconnected before the failure; their grants stay withdrawn.
    pub disconnected: Vec<DisconnectedProvider>,
    /// The provider whose disconnect failed; `None` when every disconnect
    /// completed and the account delete itself failed (it rolled back whole).
    pub failed: Option<HeldProvider>,
    /// The failing step's error.
    pub error: AppError,
}

impl Interruption {
    /// What already happened and what did not, as an admin reads it;
    /// `cause` is the failure as the caller may show it.
    #[must_use]
    pub fn describe(&self, cause: &str) -> String {
        let done = self.describe_disconnected();
        self.failed.as_ref().map_or_else(
            || {
                format!(
                    "The account delete failed: {cause}. {done}. The account, its provider data, its memberships and its other rows were left in place."
                )
            },
            |failed| {
                format!(
                    "Disconnecting {} failed: {cause}. Its grant may already have been revoked at the provider. {done}. The account was left in place.",
                    failed.describe()
                )
            },
        )
    }

    /// The providers disconnected before the failure, as an admin reads
    /// them; the sentence every interrupted admin action opens its account
    /// of what was already done with.
    #[must_use]
    pub fn describe_disconnected(&self) -> String {
        if self.disconnected.is_empty() {
            if self.failed.is_some() {
                "No other provider was disconnected".to_owned()
            } else {
                "No provider was disconnected".to_owned()
            }
        } else {
            let each: Vec<String> = self
                .disconnected
                .iter()
                .map(DisconnectedProvider::describe)
                .collect();
            format!("Already disconnected: {}", each.join("; "))
        }
    }
}

/// The outcome of a removal attempt that reached the database.
#[derive(Debug, Clone)]
pub enum UserRemoval {
    /// Nothing was touched: these rows reference the user without cascading
    /// and an admin must reassign them first.
    Blocked(Vec<UserReference>),
    /// The user is gone, every supported grant withdrawn first.
    Removed(RemovalReport),
    /// A disconnect or the account delete failed; what was done first stands.
    Interrupted(Interruption),
}

/// The outcome of disconnecting one provider in every tenant that holds it.
#[derive(Debug, Clone)]
pub enum ProviderDisconnection {
    /// Every tenant's grant was disconnected; empty when the user held none.
    Disconnected(Vec<DisconnectedProvider>),
    /// This build cannot disconnect the provider (its registry does not carry
    /// it), so nothing was called and nothing changed; these are the rows it
    /// holds. Only the account delete clears them.
    NotRevocable(Vec<HeldProvider>),
    /// A tenant's disconnect failed, after whichever were disconnected first.
    Interrupted(Interruption),
}

/// Disconnect each target in turn through the chokepoint, `reason` naming who
/// asked on each `provider.disconnected` event. The first failure stops the
/// walk and comes back as an [`Interruption`] naming what was disconnected
/// before it, since the failed one may have revoked upstream.
pub(crate) async fn disconnect_each(
    disconnector: &dyn ProviderDisconnector,
    user_id: Uuid,
    targets: Vec<HeldProvider>,
    reason: DisconnectReason,
) -> Result<Vec<DisconnectedProvider>, Box<Interruption>> {
    let mut disconnected = Vec::with_capacity(targets.len());
    for target in targets {
        match disconnector
            .disconnect(user_id, &target.provider, target.tenant_id, reason)
            .await
        {
            Ok(revocation) => {
                info!(
                    user_id = %user_id,
                    tenant_id = %target.tenant_id,
                    provider = %target.provider,
                    revocation = ?revocation,
                    reason = reason.as_str(),
                    "Disconnected a provider before removing the user"
                );
                disconnected.push(DisconnectedProvider {
                    tenant_id: target.tenant_id,
                    provider: target.provider,
                    revocation,
                });
            }
            Err(error) => {
                return Err(Box::new(Interruption {
                    disconnected,
                    failed: Some(target),
                    error,
                }))
            }
        }
    }
    Ok(disconnected)
}

/// Every provider a user holds, across every tenant, from both sources of
/// truth: the token rows (read without decrypting) and the connection rows.
///
/// Either can exist without the other — an orphaned connection, or a token
/// registered before connections were — and a disconnect clears both, so both
/// are enumerated. Named by user-facing provider and deduplicated, sorted by
/// tenant then provider.
///
/// # Errors
///
/// Returns a database error when either listing fails, or an internal error
/// when a stored `tenant_id` is not a tenant id.
pub async fn held_providers(
    repos: &RepositoryRegistry,
    user_id: Uuid,
) -> AppResult<Vec<HeldProvider>> {
    let mut held: BTreeSet<(String, String)> = BTreeSet::new();
    for (tenant_id, backend) in repos.oauth_tokens.list_token_providers(user_id).await? {
        held.insert((
            tenant_id,
            backend_resolver::user_facing_name(&backend).to_owned(),
        ));
    }
    for connection in repos
        .provider_connections
        .get_for_user(user_id, None)
        .await?
    {
        held.insert((
            connection.tenant_id,
            backend_resolver::user_facing_name(&connection.provider).to_owned(),
        ));
    }

    held.into_iter()
        .map(|(tenant_id, provider)| {
            let tenant_id = TenantId::parse_str(&tenant_id).map_err(|e| {
                AppError::internal(format!(
                    "Stored provider row carries an invalid tenant_id {tenant_id}: {e}"
                ))
            })?;
            Ok(HeldProvider {
                tenant_id,
                provider,
            })
        })
        .collect()
}

/// Disconnect one provider for a user in every tenant `targets` names,
/// through the chokepoint, and report each grant's revocation.
///
/// `acting` is the user and who disconnects for them
/// ([`AccountCaller::acting_on`](crate::admin_ops::AccountCaller::acting_on),
/// which holds an admin account to a platform caller). `targets` comes from
/// [`held_providers`], narrowed by the caller to the provider (and the
/// tenants it may act in). An empty `Disconnected` means
/// there was nothing to disconnect and nothing was called; the caller turns
/// that into its own refusal. A provider this build cannot disconnect is
/// `NotRevocable`, before the chokepoint is called. A failed disconnect — a
/// failed delete, or a row that survived — is `Interrupted`, naming the
/// tenants disconnected before it.
pub async fn disconnect_user_provider(
    disconnector: &dyn ProviderDisconnector,
    acting: &ActingOn<'_>,
    targets: Vec<HeldProvider>,
) -> ProviderDisconnection {
    let user_id = acting.id();
    if targets
        .iter()
        .any(|target| !disconnector.supports(&target.provider))
    {
        return ProviderDisconnection::NotRevocable(targets);
    }
    match disconnect_each(disconnector, user_id, targets, DisconnectReason::Admin).await {
        Ok(disconnected) => ProviderDisconnection::Disconnected(disconnected),
        Err(interruption) => ProviderDisconnection::Interrupted(*interruption),
    }
}

/// The held providers that are `provider` by its user-facing name.
#[must_use]
pub fn providers_named(held: Vec<HeldProvider>, provider: &str) -> Vec<HeldProvider> {
    let wanted = backend_resolver::user_facing_name(provider);
    held.into_iter().filter(|h| h.provider == wanted).collect()
}

/// Remove a user completely, on an admin surface's request or the user's own.
///
/// `acting` is the account and who asked
/// ([`AccountCaller::acting_on`](crate::admin_ops::AccountCaller::acting_on),
/// which holds an admin account to a platform caller); the caller's
/// [`deletion_actor`](crate::admin_ops::AccountCaller::deletion_actor) is
/// named on the receipt and as the reason of every `provider.disconnected`
/// event.
///
/// In order: refuse the last active admin, whoever asks, their own
/// self-serve deletion included (the platform always keeps one admin);
/// refuse while any row references the user without cascading
/// (nothing touched); withdraw every held grant at the provider
/// ([`ProviderDisconnector::withdraw_upstream`], best-effort, each outcome
/// kept); then delete in ONE transaction every provider's data, every row
/// the user owns, the account row, with a tombstone per provider-side id and
/// for the email and a chained deletion receipt, proving no purged table
/// still holds a row before it commits. A row written between the blocker
/// read and the delete fails it with `ErrorCode::ResourceLocked`, and the
/// whole transaction rolls back: the account and its provider data stay,
/// while the grants were already withdrawn upstream, which the
/// [`Interruption`] reports.
///
/// After the commit, the user's entries in `cache` (every tenant, every
/// provider) and their cached email are evicted, each disconnected provider
/// raises `provider.disconnected`, and the account's Firebase identity
/// (queued in `firebase_identity_deletions` by the transaction) is deleted
/// through `firebase`, so Firebase being unreachable can never keep or
/// resurrect an account the user asked to delete, and never loses the
/// identity either: a failure stays queued for the retry sweep
/// ([`crate::firebase_identity_outbox`]) and is reported in
/// [`RemovalReport::firebase_identity`]. `identities.firebase` is `None` when
/// this server has no Firebase project configured; nothing is queued then.
///
/// Before the transaction, every Sign in with Apple authorization the account
/// holds is revoked at Apple through `identities.apple` (App Store guideline
/// 5.1.1(v)), while its stored refresh token still exists. Apple failing or
/// being unconfigured never keeps the account: the outcome is logged with the
/// user id alone, reported in [`RemovalReport::apple_sign_in`], and an
/// unconfirmed revocation is named on the receipt. One Apple refused or
/// could not be reached is queued in the transaction, its token sealed, for
/// the sweep to retry ([`crate::firebase_identity_outbox`]).
///
/// The account's What's New contact at Resend is deleted through
/// `contacts` after the commit (carnet#2017), best effort: a failure is
/// logged with the user id alone. `contacts` is `None` when this server sends
/// no What's New email.
///
/// # Errors
///
/// Returns a database error from the reads, an `InvalidInput` error for the
/// last active admin, and a `ResourceUnavailable`
/// error when the user holds providers and no disconnector is wired
/// (deleting would strand the grants upstream); nothing was touched then. A
/// failed account delete is `UserRemoval::Interrupted`, not an error, since
/// the grants were withdrawn before it.
pub async fn remove_user(
    repos: &RepositoryRegistry,
    disconnector: Option<&dyn ProviderDisconnector>,
    identities: &ExternalIdentities<'_>,
    contacts: Option<&ProductUpdateContacts>,
    cache: Option<&Cache>,
    acting: &ActingOn<'_>,
) -> AppResult<UserRemoval> {
    let user_id = acting.id();
    let actor = acting.caller().deletion_actor();
    let user = repos.users.get_global(user_id).await?;
    // Refused here, before any grant is withdrawn upstream. The account
    // delete decides again in its own transaction, under the lock that makes
    // two admin removals wait for each other: an admin who became the last
    // one in between is refused there, and that refusal is an interruption
    // naming the grants already withdrawn.
    if let Some(user) = &user {
        if repos.users.is_last_active_admin(user).await? {
            return Err(AppError::invalid_input(
                "Cannot delete the last active admin",
            ));
        }
    }
    let blockers = repos.users.deletion_blockers(user_id).await?;
    if !blockers.is_empty() {
        return Ok(UserRemoval::Blocked(blockers));
    }
    let email = user.as_ref().map(|user| user.email.clone());
    let firebase_uid = user.and_then(|user| user.firebase_uid);
    // The device logins the account approved, live or withdrawn: the delete
    // keeps their rows, and the receipt says so. Read here, where a failed
    // read still touches nothing.
    let approved_device_logins = repos
        .admin
        .list_tokens(true)
        .await?
        .iter()
        .any(|token| token.operator_user_id == Some(user_id));

    let held = held_providers(repos, user_id).await?;
    let mut report = RemovalReport::default();
    if !held.is_empty() {
        let Some(disconnector) = disconnector else {
            return Err(AppError::resource_unavailable(
                "Provider disconnect is not wired on this server; deleting would leave the user's grants authorized at the provider",
            ));
        };
        let (disconnected, not_revocable) =
            withdraw_held(disconnector, user_id, &held, actor).await;
        report.disconnected = disconnected;
        report.not_revocable = not_revocable;
    }
    let apple_outcomes = revoke_apple_sign_in(repos, identities.apple, user_id).await;
    report.apple_sign_in = apple_outcomes
        .iter()
        .map(|(_, outcome)| outcome.clone())
        .collect();
    let apple_revocations = identities.apple.and_then(|apple| {
        let answered: Vec<(String, AppleRevocation)> = apple_outcomes
            .into_iter()
            .filter_map(|(subject, outcome)| Some((subject?, outcome.answer?)))
            .collect();
        firebase_identity_outbox::apple_revocations_to_queue(apple, &answered, Timestamp::now())
    });
    // The calendars Dravr reads are not fitness grants: their rows go with the
    // account, and their Google grants are withdrawn first (carnet#2035).
    withdraw_all_grants(repos, GOOGLE_REVOKE_ENDPOINT, user_id).await;

    let firebase = identities.firebase;
    let firebase_project = firebase.map(|deleter| deleter.project_id().to_owned());
    let not_deleted = copies_not_deleted(
        &report,
        firebase_uid.is_some(),
        firebase.is_some(),
        approved_device_logins,
    );
    let plan = AccountDeletionPlan {
        user_id,
        actor,
        firebase_project,
        apple_revocations,
        backends: planned_backends(&held),
        revocations: revocations_json(&report)?,
        not_deleted: not_deleted.clone(),
    };
    let deletion = match repos.account_deletion.delete_account(&plan).await {
        Ok(deletion) => deletion,
        Err(error) => {
            return Ok(UserRemoval::Interrupted(Interruption {
                disconnected: report.disconnected,
                failed: None,
                error,
            }))
        }
    };
    report.memberships_removed = deletion.removed_from("coaching_group_members");
    report.ledger = ledger_of(&deletion, not_deleted);
    report.rows_removed = deletion.rows_removed;
    report.admin_credentials = WithdrawnAdminCredentials {
        device_tokens: deletion.device_logins_revoked,
        impersonations: 0,
    };

    evict_after_commit(cache, user_id, &mut report.ledger).await;
    announce_disconnects(&report, user_id, actor);
    let elsewhere = Elsewhere {
        firebase_uid,
        email,
    };
    forget_identities_elsewhere(repos, firebase, contacts, user_id, elsewhere, &mut report).await;

    info!(
        user_id = %user_id,
        disconnected = report.disconnected.len(),
        not_revocable = report.not_revocable.len(),
        memberships_removed = report.memberships_removed,
        tables_cleared = report.rows_removed.len(),
        receipt_seq = report.ledger.receipt_seq,
        tombstones = report.ledger.tombstone_ids.len(),
        firebase_identity = ?report.firebase_identity,
        apple_sign_in = report.apple_sign_in.len(),
        actor = actor.as_str(),
        "User removed completely"
    );
    Ok(UserRemoval::Removed(report))
}

/// Withdraw every grant in `held` at its provider, through `disconnector`.
///
/// Returns the providers withdrawn, each with what its provider said, and
/// those this build cannot revoke (warned, left to the account delete).
async fn withdraw_held(
    disconnector: &dyn ProviderDisconnector,
    user_id: Uuid,
    held: &[HeldProvider],
    actor: DeletionActor,
) -> (Vec<DisconnectedProvider>, Vec<HeldProvider>) {
    let (revocable, not_revocable): (Vec<HeldProvider>, Vec<HeldProvider>) = held
        .iter()
        .cloned()
        .partition(|target| disconnector.supports(&target.provider));
    for target in &not_revocable {
        warn!(
            user_id = %user_id,
            tenant_id = %target.tenant_id,
            provider = %target.provider,
            "Provider not registered in this build; the account delete clears its rows, nothing revoked upstream"
        );
    }
    let mut disconnected = Vec::with_capacity(revocable.len());
    for target in revocable {
        let revocation = disconnector
            .withdraw_upstream(user_id, &target.provider, target.tenant_id)
            .await;
        info!(
            user_id = %user_id,
            tenant_id = %target.tenant_id,
            provider = %target.provider,
            revocation = ?revocation,
            actor = actor.as_str(),
            "Withdrew a provider's grant upstream before deleting the user"
        );
        disconnected.push(DisconnectedProvider {
            tenant_id: target.tenant_id,
            provider: target.provider,
            revocation,
        });
    }
    (disconnected, not_revocable)
}

/// The reason each `provider.disconnected` event of an account deletion
/// carries: an athlete deleting from the app or a channel is the athlete's.
const fn disconnect_reason(actor: DeletionActor) -> DisconnectReason {
    match actor {
        DeletionActor::Admin => DisconnectReason::Admin,
        DeletionActor::Athlete | DeletionActor::Messaging => DisconnectReason::Athlete,
    }
}

/// Every backend whose data the deletion purges: both halves of each held
/// provider's coalesced pair, in the tenant holding it.
fn planned_backends(held: &[HeldProvider]) -> Vec<PlannedBackend> {
    held.iter()
        .flat_map(|target| {
            backend_resolver::backend_pair_for(&target.provider)
                .into_iter()
                .map(|backend| PlannedBackend {
                    tenant_id: target.tenant_id,
                    backend,
                })
        })
        .collect()
}

/// What each provider said about its grant, as the receipt stores it.
fn revocations_json(report: &RemovalReport) -> AppResult<String> {
    let mut entries: Vec<serde_json::Value> = report
        .disconnected
        .iter()
        .map(|d| json!({ "provider": d.provider, "tenant_id": d.tenant_id, "revocation": d.revocation }))
        .collect();
    entries.extend(report.not_revocable.iter().map(|h| {
        json!({ "provider": h.provider, "tenant_id": h.tenant_id, "revocation": { "status": "not_revocable" } })
    }));
    entries.extend(report.apple_sign_in.iter().map(|a| {
        json!({ "provider": APPLE_PROVIDER, "kind": "sign_in", "revocation": { "status": a.outcome } })
    }));
    serde_json::to_string(&entries)
        .map_err(|e| AppError::internal(format!("Failed to encode the revocations: {e}")))
}

/// The copies an account deletion cannot delete, each named with why, as its
/// receipt records them. Decided before the transaction, so it names what is
/// known then: grants the provider did not confirm withdrawn, the copies no
/// deletion here reaches, and the rows the delete keeps on purpose
/// (`approved_device_logins`: the account approved a device login as an
/// admin, live or since withdrawn; `DELETION_RETAINED`: the legal receipts,
/// named whether or not the account has any, as the other standing copies
/// are).
fn copies_not_deleted(
    report: &RemovalReport,
    has_firebase_identity: bool,
    firebase_configured: bool,
    approved_device_logins: bool,
) -> Vec<String> {
    let mut copies = Vec::new();
    for d in &report.disconnected {
        if let RevocationOutcome::Unconfirmed(reason) = &d.revocation {
            copies.push(format!(
                "provider_grant:{}: the provider did not confirm the revocation ({reason}); the grant may still be authorized there",
                d.provider
            ));
        }
    }
    for h in &report.not_revocable {
        copies.push(format!(
            "provider_grant:{}: this build cannot revoke it; the grant may still be authorized at the provider",
            h.provider
        ));
    }
    for apple in report.apple_sign_in.iter().filter(|a| !a.confirmed()) {
        copies.push(if apple.queued_for_retry {
            format!(
                "apple_sign_in_grant: Apple did not confirm the revocation ({}); the refresh token is kept sealed in the identity deletion outbox, with no account id, and the revocation is retried until Apple confirms, which the receipt cannot attest",
                apple.outcome
            )
        } else {
            format!(
                "apple_sign_in_grant: Apple did not confirm the revocation ({}); the authorization may still be listed in the person's Apple Account",
                apple.outcome
            )
        });
    }
    if has_firebase_identity {
        copies.push(if firebase_configured {
            "firebase_identity: queued in this transaction and deleted at Google after the commit; the receipt cannot attest Google's answer".to_owned()
        } else {
            "firebase_identity: no Firebase project is configured here, so the sign-in identity at Google was left there".to_owned()
        });
    }
    if approved_device_logins {
        // The receipt's rescan lists `admin_tokens` and
        // `admin_provisioned_keys` with nothing removed; this is what says
        // rows were there and stayed.
        copies.push(
            "admin_device_logins: the device logins the account approved as an admin are kept as inactive rows that name no account and no address; the record of the keys they provisioned and the log of the requests they made stay under them, the log with each request's action, target and time and without its IP address or user agent".to_owned(),
        );
    }
    // The receipts a legal claim may need stay behind on purpose, under the
    // account's id alone (`DELETION_RETAINED`).
    for (table, why) in DELETION_RETAINED {
        copies.push(format!("{table}: {why}"));
    }
    copies.push(
        "posthog_person: no PostHog person-deletion call is wired; events already captured under the account's hashed id stay in PostHog".to_owned(),
    );
    copies.push(
        "kept_originals: where this deployment keeps a blob store, the files the account uploaded and the recordings its imports kept live in it, which this transaction cannot reach; the account is queued for their erasure there and they are deleted after the commit, retried until the store confirms, which the receipt cannot attest. Uploaded files still held in the database go with the account's rows in this transaction".to_owned(),
    );
    // The coach's thread about the account, their flags and corrections, the
    // account's room transcript, and the rows of a coach's own group chat that
    // name the account go with it (`SQLITE_USER_PURGE`); the rows naming no
    // single member do not.
    // LIMITATION(registre#1255): `coach_group_chats` — a reply from a turn that read several members, a reply restating the group prompt's member summaries, the agent's replies copied into the room transcript, and rows written before the chat recorded which member a row is about name no member, so the deletion cannot find them.
    copies.push(
        "coach_group_chats: in a human coach's own copy of a group's chat, the rows drawn from the account alone go with it; the coach's own questions stay, and four kinds of copy name no single member and stay until removed on request: a reply from a turn that read several members, a reply restating the member summaries the coach's group prompt carries, the agent's replies to the coach as copied into the group's room transcript, and rows written before the chat recorded which member a row is about".to_owned(),
    );
    copies.push(
        "process_caches: the response cache and the notify-event email cache are evicted after the commit, the email cache on this instance only; other instances keep their copy until they restart".to_owned(),
    );
    copies.push(
        "server_logs: log lines naming the account id stay in the log store until its retention expires".to_owned(),
    );
    copies.push(
        "database_backups: backups taken before the deletion keep the account until they rotate out".to_owned(),
    );
    copies
}

/// The ledger the committed deletion left.
fn ledger_of(deletion: &AccountDeletion, not_deleted: Vec<String>) -> DeletionLedger {
    DeletionLedger {
        receipt_id: deletion.receipt.id.clone(),
        receipt_seq: deletion.receipt.seq,
        receipt_hash: deletion.receipt.hash.clone(),
        tombstone_ids: deletion.tombstone_ids.clone(),
        not_deleted,
        cache_entries_removed: None,
        identity_cache_evicted: false,
    }
}

/// Evict what this process caches about the deleted user, recording it on
/// `ledger`: every response cached under their id, and their email. Their
/// cohort, which an account reset keeps, goes here too.
async fn evict_after_commit(cache: Option<&Cache>, user_id: Uuid, ledger: &mut DeletionLedger) {
    let (removed, evicted) = evict_user_caches(cache, user_id).await;
    evict_user_cohort(&user_id.to_string());
    ledger.cache_entries_removed = removed;
    ledger.identity_cache_evicted = evicted;
}

/// Evict what this process caches about a user whose rows just went (a
/// delete or a reset): every response cached under their id in every tenant,
/// and their email held for notify events. Returns the cache entries removed
/// (`None` when no cache was given or it could not be reached, which is
/// logged) and whether this process held the email.
pub(crate) async fn evict_user_caches(cache: Option<&Cache>, user_id: Uuid) -> (Option<u64>, bool) {
    let mut removed = None;
    if let Some(cache) = cache {
        match cache.invalidate_user(user_id).await {
            Ok(count) => removed = Some(count),
            Err(e) => warn!(
                user_id = %user_id,
                error = %e,
                "Could not evict the user's cache entries; they expire with their TTL"
            ),
        }
    }
    (removed, evict_user_email(&user_id.to_string()))
}

/// Raise `provider.disconnected` for each provider the deletion withdrew,
/// as the chokepoint raises it for a single disconnect, so a deleted
/// account's providers count in the same funnel.
fn announce_disconnects(report: &RemovalReport, user_id: Uuid, actor: DeletionActor) {
    let reason = disconnect_reason(actor);
    for d in &report.disconnected {
        info!(
            target: "notify",
            event = "provider.disconnected",
            provider = %d.provider,
            user_id = %user_id,
            tenant_id = %d.tenant_id,
            reason = reason.as_str(),
            "user disconnected fitness provider"
        );
    }
}

/// Revoke at Apple, through `apple`, every Sign in with Apple authorization
/// `user_id` holds.
///
/// Never an error: each outcome is logged with the user id alone and
/// returned with the Apple account id it was for (`None` when the tokens
/// could not be read), and an account whose tokens cannot be read or revoked
/// is deleted all the same.
async fn revoke_apple_sign_in(
    repos: &RepositoryRegistry,
    apple: Option<&AppleOidcClient>,
    user_id: Uuid,
) -> Vec<(Option<String>, AppleSignInRevocation)> {
    let held = match repos
        .federated_identities
        .refresh_tokens_for_user(user_id)
        .await
    {
        Ok(held) => held,
        Err(e) => {
            warn!(
                user_id = %user_id,
                provider = APPLE_PROVIDER,
                error_code = ?e.code,
                "Deleting the account without revoking its sign-in tokens: they could not be read"
            );
            return vec![(None, AppleSignInRevocation::new("unreadable"))];
        }
    };
    let mut outcomes = Vec::new();
    for held in held.iter().filter(|held| held.provider == APPLE_PROVIDER) {
        let outcome = revoke_at_apple(apple, &held.token, user_id).await;
        outcomes.push((Some(held.subject.clone()), outcome));
    }
    outcomes
}

/// Revoke one Sign in with Apple refresh token of `user_id` through `apple`,
/// logging the outcome with the user id alone.
async fn revoke_at_apple(
    apple: Option<&AppleOidcClient>,
    token: &SecretString,
    user_id: Uuid,
) -> AppleSignInRevocation {
    let Some(apple) = apple else {
        warn!(
            user_id = %user_id,
            provider = APPLE_PROVIDER,
            "Sign in with Apple is not configured here; the account's Apple authorization was left at Apple"
        );
        return AppleSignInRevocation::new("not_configured");
    };
    let revocation = apple.revoke(token).await;
    if revocation == AppleRevocation::Revoked {
        info!(user_id = %user_id, provider = APPLE_PROVIDER, "Revoked the account's Sign in with Apple authorization");
    } else {
        warn!(
            user_id = %user_id,
            provider = APPLE_PROVIDER,
            outcome = revocation.outcome(),
            "Apple did not confirm the revocation of the account's authorization; the account is deleted regardless and the revocation is queued for retry"
        );
    }
    AppleSignInRevocation::answered(revocation)
}

/// Where the deleted account is still known outside this database.
struct Elsewhere {
    /// Its Firebase identity, when it signed in with one.
    firebase_uid: Option<String>,
    /// Its address, which names its What's New contact at Resend.
    email: Option<String>,
}

/// Delete the just-deleted account's identities outside this database: its
/// Firebase identity, reported in `report`, and its What's New contact at
/// Resend (carnet#2017), best effort and logged with the user id alone.
async fn forget_identities_elsewhere(
    repos: &RepositoryRegistry,
    firebase: Option<&FirebaseIdentityDeleter>,
    contacts: Option<&ProductUpdateContacts>,
    user_id: Uuid,
    elsewhere: Elsewhere,
    report: &mut RemovalReport,
) {
    if let Some(uid) = elsewhere.firebase_uid {
        report.firebase_identity = delete_firebase_identity(repos, firebase, user_id, &uid).await;
    }
    let (Some(contacts), Some(email)) = (contacts, elsewhere.email) else {
        return;
    };
    if let Err(e) = contacts.forget(&email).await {
        warn!(user_id = %user_id, error = %e, "Account deleted; its What's New contact is still held at Resend");
    }
}

/// Delete the Firebase identity of the just-deleted account `user_id`, the
/// first attempt on the row its delete queued, and settle that row. Never an
/// error: the account is already gone, and a row that cannot be settled
/// stays due for the sweep.
async fn delete_firebase_identity(
    repos: &RepositoryRegistry,
    firebase: Option<&FirebaseIdentityDeleter>,
    user_id: Uuid,
    firebase_uid: &str,
) -> FirebaseIdentityRemoval {
    let Some(deleter) = firebase else {
        warn!(
            user_id = %user_id,
            firebase_uid = %firebase_uid,
            "Firebase is not configured; the deleted account's Firebase identity was left at Google"
        );
        return FirebaseIdentityRemoval::NotConfigured;
    };
    let project = deleter.project_id();
    let removal = deleter.delete_user(project, firebase_uid).await;
    if let Err(error) = firebase_identity_outbox::settle(
        repos.firebase_identity_deletions.as_ref(),
        project,
        firebase_uid,
        &removal,
        0,
        Timestamp::now(),
    )
    .await
    {
        warn!(
            user_id = %user_id,
            firebase_uid = %firebase_uid,
            error = %error,
            "Could not settle the queued Firebase identity deletion; the sweep retries it"
        );
    }
    removal
}

/// The admin-facing refusal naming each blocking reference, capped at
/// [`BLOCKERS_NAMED`] with a count of the rest.
#[must_use]
pub fn blockers_message(blockers: &[UserReference]) -> String {
    format!(
        "User cannot be deleted until these are reassigned or removed: {}",
        name_blockers(blockers)
    )
}

/// Each blocking reference as an admin reads it, capped at
/// [`BLOCKERS_NAMED`] with a count of the rest, joined by `; `.
pub(crate) fn name_blockers(blockers: &[UserReference]) -> String {
    let mut named: Vec<String> = blockers
        .iter()
        .take(BLOCKERS_NAMED)
        .map(UserReference::describe)
        .collect();
    if blockers.len() > BLOCKERS_NAMED {
        named.push(format!("and {} more", blockers.len() - BLOCKERS_NAMED));
    }
    named.join("; ")
}

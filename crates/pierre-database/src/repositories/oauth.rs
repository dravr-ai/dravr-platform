// ABOUTME: Repository trait definitions for the OAuth tokens, OAuth2 server, client state, provider connections domain
// ABOUTME: Split out of repositories.rs as part of Finding B (per-domain repository modules)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;

use pierre_core::models::TenantId;
use pierre_core::models::{
    ChildGrant, ClientGrantStanding, ConnectionType, DeviceAuthorization, GrantActor,
    GrantApproval, OAuth2AuthCode, OAuth2Client, OAuth2ClientSweep, OAuth2PushedRequest,
    OAuth2RefreshToken, OAuth2State, OAuthClientGrant, OAuthClientState, PendingClientLimits,
    PendingClientStore, ProviderAccountRole, ProviderConnection, ReauthMark, StravaPoolApp,
    StravaSeatHolder, StravaTokenApp, UserOAuthApp, UserOAuthToken, WriteChildGrant,
};
use uuid::Uuid;

use super::UngrantedRefreshFamilies;
use crate::keyed_lock::KeyedLock;

/// When a `needs_reauth` connection was flagged and its athlete last told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReauthNoticeState {
    /// When the connection was flagged; `None` on a row whose status was
    /// written before the transition was stamped.
    pub flagged_at: Option<Timestamp>,
    /// When the last reconnect notice for this flag was claimed, if any was.
    pub notified_at: Option<Timestamp>,
}

/// OAuth token storage repository (tenant-scoped, includes OAuth apps and sync tracking)
#[async_trait]
pub trait OAuthTokenRepository: Send + Sync {
    /// Store or update user OAuth token for a tenant-provider combination
    async fn upsert_token(&self, token: &UserOAuthToken) -> AppResult<()>;
    /// Store `token` only while the row it replaces is still the one the
    /// caller read: none at all when `expected_id` is `None`, else the row
    /// whose `id` is `expected_id` (every store writes a fresh `id`, so a row
    /// another writer stored since carries a different one). Returns whether
    /// the token was stored; `false` means another write landed first and
    /// nothing changed.
    async fn replace_token_if_current(
        &self,
        token: &UserOAuthToken,
        expected_id: Option<&str>,
    ) -> AppResult<bool>;
    /// Record the provider-side owner id of the token row `stored` (a WHOOP
    /// user id read from the profile after a refresh), and only that: the
    /// token pair and `updated_at` stay as they are, so a refresh that landed
    /// since `stored` was read keeps its pair, and one still in flight keeps
    /// the row it will swap over.
    ///
    /// Returns `false`, writing nothing, when the row stored for that user,
    /// tenant and provider no longer carries `stored`'s `id`: a reconnect
    /// replaced it, and the id read for the old grant is not the new one's.
    async fn record_provider_user_id(
        &self,
        stored: &UserOAuthToken,
        provider_user_id: &str,
    ) -> AppResult<bool>;
    /// Get user OAuth token for a specific tenant-provider combination
    async fn get_token(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<Option<UserOAuthToken>>;
    /// Get all OAuth tokens for a user, optionally scoped to a specific tenant
    async fn get_tokens(
        &self,
        user_id: Uuid,
        tenant_id: Option<TenantId>,
    ) -> AppResult<Vec<UserOAuthToken>>;
    /// Every holder of a token for a provider-side account id.
    ///
    /// Maps a provider's own user identifier (e.g. a Strava athlete id delivered
    /// in a webhook `owner_id`) back to the `(user_id, tenant_id)` of each
    /// stored token carrying it, newest token first. Nothing keeps two
    /// tokens from naming one provider account — one person linked in two
    /// tenants, or two Dravr accounts linking the same athlete — so the
    /// caller decides what more than one holder means; an empty list is
    /// "unknown owner", never a signal to fan out to every connected user.
    async fn list_users_by_provider_user_id(
        &self,
        provider: &str,
        provider_user_id: &str,
    ) -> AppResult<Vec<(Uuid, String)>>;
    /// List Strava shared-app pool apps — the extra DB-configured apps beside
    /// the env `STRAVA_CLIENT_ID` app. Secrets are never included. When
    /// `only_enabled` is true, disabled apps are omitted (the connect-selection
    /// path); otherwise all rows are returned (admin listing).
    async fn list_strava_pool_apps(&self, only_enabled: bool) -> AppResult<Vec<StravaPoolApp>>;

    /// Decrypt and return a pool app's `client_secret`, or `None` when the
    /// `client_id` is not in the pool. Used at token exchange and refresh to use
    /// the same app that minted the token.
    async fn get_strava_pool_app_secret(&self, client_id: &str) -> AppResult<Option<String>>;

    /// Distinct-user seat usage grouped by the issuing Strava app. Each entry
    /// is `(oauth_app_client_id, distinct_user_count)`; the `None` key is the
    /// env-default app (NULL attribution + legacy tokens).
    ///
    /// A "seat" is one athlete whose grant on the platform's shared Strava
    /// application is still authorized. Users who registered their own (BYO)
    /// OAuth app run on their own athlete quota and hold none, and neither does
    /// a token whose connection is `revoked` or is `needs_reauth` for any
    /// reason but our own client credentials; a `needs_reauth` over those
    /// leaves the grant live at Strava and keeps its seat. The
    /// count is intentionally cross-tenant: the shared app's athlete cap is a
    /// single global limit enforced upstream across every tenant that uses it.
    /// `excluded_user`, when set, is left out of every bucket, so the authorize
    /// path can score an athlete's reconnect against everyone else.
    async fn count_strava_seat_usage_by_app(
        &self,
        excluded_user: Option<Uuid>,
    ) -> AppResult<Vec<(Option<String>, u32)>>;

    /// The Strava app each of a user's stored tokens names, the tenant it is
    /// stored in and whether it holds a seat, read from the attribution column
    /// without decrypting the tokens: tokens holding a seat first, then the
    /// one stored in `tenant_id`, then the most recently written, since Strava
    /// counts the athlete per app whatever our tenant. Empty when the user
    /// holds no Strava token.
    ///
    /// `holds_seat` is the seat counts' own filter, so an athlete this names
    /// as holding a seat is one those counts include.
    async fn list_strava_token_apps(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
    ) -> AppResult<Vec<StravaTokenApp>>;

    /// Every stored Strava token with its holder's email, the issuing app, the
    /// matching connection's status and whether it holds a shared-app seat —
    /// the per-athlete view behind [`Self::count_strava_seat_usage_by_app`].
    ///
    /// `counts_as_seat` is computed by the same filter those counts apply, so
    /// the listing and the counts agree on every athlete. Cross-tenant, like
    /// the counts: the seat cap is one limit across every tenant.
    async fn list_strava_seat_holders(&self) -> AppResult<Vec<StravaSeatHolder>>;

    /// The `(tenant_id, provider)` of every token a user holds, across every
    /// tenant, read without decrypting the tokens.
    ///
    /// The enumeration a complete removal walks: a token that no longer
    /// decrypts is still listed, so the disconnect that clears it still runs.
    async fn list_token_providers(&self, user_id: Uuid) -> AppResult<Vec<(String, String)>>;

    /// Insert or update a pool app, encrypting `client_secret` at rest with the
    /// same AES-256-GCM envelope used for user tokens.
    async fn upsert_strava_pool_app(
        &self,
        client_id: &str,
        client_secret: &str,
        seat_cap: u32,
        label: Option<&str>,
    ) -> AppResult<()>;

    /// Enable or disable a pool app; disabled apps are skipped for new connects.
    async fn set_strava_pool_app_enabled(&self, client_id: &str, enabled: bool) -> AppResult<()>;

    /// Remove a pool app. Tokens it already issued keep their attribution and
    /// their refresh will fail once the secret is gone — only delete an app
    /// whose athletes have migrated or disconnected.
    async fn delete_strava_pool_app(&self, client_id: &str) -> AppResult<()>;

    /// Delete user OAuth token for a tenant-provider combination
    async fn delete_token(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<()>;
    /// Store a refreshed access and refresh token over `stored`, the row the
    /// refresh read; the row keeps its `id` and every other column.
    ///
    /// A compare-and-swap on `stored` exactly as it was read (its `id` and
    /// `updated_at`), so `stored` must be a row [`Self::get_token`] returned,
    /// not one built in memory: Postgres stores microseconds.
    ///
    /// Returns `false`, writing nothing, when that row is no longer the one
    /// stored for its user, tenant and provider: a reconnect replaced it
    /// (every store writes a fresh `id`) while the refresh was in flight, and
    /// the refreshed pair belongs to the grant the reconnect superseded; or
    /// another refresh of the same row landed first (a new `updated_at`), and
    /// its pair is the one the provider now honours.
    async fn refresh_token(
        &self,
        stored: &UserOAuthToken,
        access_token: &str,
        refresh_token: Option<&str>,
        expires_at: Option<Timestamp>,
    ) -> AppResult<bool>;
    /// Store user OAuth app credentials (`client_id`, `client_secret`)
    async fn store_user_oauth_app(
        &self,
        user_id: Uuid,
        provider: &str,
        client_id: &str,
        client_secret: &str,
        redirect_uri: &str,
    ) -> AppResult<()>;
    /// Get user OAuth app credentials for a provider
    async fn get_user_oauth_app(
        &self,
        user_id: Uuid,
        provider: &str,
    ) -> AppResult<Option<UserOAuthApp>>;
    /// List all OAuth app providers configured for a user
    async fn list_user_oauth_apps(&self, user_id: Uuid) -> AppResult<Vec<UserOAuthApp>>;
    /// Remove user OAuth app credentials for a provider
    async fn remove_user_oauth_app(&self, user_id: Uuid, provider: &str) -> AppResult<()>;
    /// Get last sync timestamp for a provider within a specific tenant
    async fn get_provider_last_sync(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<Option<Timestamp>>;
    /// Update last sync timestamp for a provider within a specific tenant
    async fn update_provider_last_sync(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        sync_time: Timestamp,
    ) -> AppResult<()>;
}

/// OAuth 2.0 server repository (RFC 7591)
#[async_trait]
pub trait OAuth2ServerRepository: Send + Sync {
    /// Store an OAuth 2.0 client registration within `limits`.
    ///
    /// A registration is pending while it carries an `expires_at` (every row
    /// dynamic registration writes does) and no refresh token has ever been
    /// issued through it. Two bounds apply, in one transaction:
    ///
    /// - `limits.origin`, when it names an address, admits its `daily_limit` of
    ///   clients a UTC day that no user authorizes. The count outlives the
    ///   clients deleted unused, and the first refresh token issued through a
    ///   client gives its place back. The address is stored as a keyed digest.
    /// - `limits.ceiling` bounds the pending registrations. At the ceiling the
    ///   new one takes the place of the oldest of the address holding the most,
    ///   among those made over [`EVICTABLE_AFTER_MINS`] minutes ago with no code waiting
    ///   to be redeemed; with none, it is refused. Registrations of no known
    ///   address are held to it as one address's.
    ///
    /// The ceiling is exact on `SQLite`, whose writers are serialized; on
    /// `PostgreSQL` registrations racing for the last slot can each see it
    /// free, and the next one at the ceiling evicts the excess. Registrations
    /// arriving together at the ceiling make room one after the other. A
    /// ceiling of `0` refuses every registration. Nothing is stored, counted or
    /// evicted for a refused one.
    ///
    /// [`EVICTABLE_AFTER_MINS`]: pierre_core::constants::oauth2_client_retention::EVICTABLE_AFTER_MINS
    async fn store_pending_client(
        &self,
        client: &OAuth2Client,
        limits: &PendingClientLimits,
    ) -> AppResult<PendingClientStore>;
    /// Whether a public client is stored whose `client_id` is a metadata
    /// document URL on `host`.
    async fn has_metadata_document_client(&self, host: &str) -> AppResult<bool>;
    /// Store a client registration the server provisions itself, such as an
    /// A2A client's `client_credentials` registration: no pending ceiling
    /// applies. A row stored with no `expires_at` is never touched by
    /// [`delete_stale_clients`](Self::delete_stale_clients).
    async fn store_client(&self, client: &OAuth2Client) -> AppResult<()>;
    /// Rewrite the metadata of the public client `client.client_id` names —
    /// redirect URIs, grant and response types, name, URI, scope ceiling and
    /// expiry — from a client metadata document fetched again. Only a row
    /// holding no client secret (a public client) is touched, so a
    /// confidential registration is never rewritten by a URL's content.
    /// Returns `false` when no such public client is stored.
    async fn update_public_client_metadata(&self, client: &OAuth2Client) -> AppResult<bool>;
    /// Move the expiry of `client_id` forward to `expires_at`, never back and
    /// never onto a row that has none: a registration that expires on
    /// inactivity stays alive while its users keep authorizing through it.
    async fn extend_client_expiry(&self, client_id: &str, expires_at: Timestamp) -> AppResult<()>;
    /// Delete the client registration `client_id` names, with the codes,
    /// refresh tokens and states issued through it and the consent grants that
    /// name it. Each live grant gets its ending receipt first, by the client
    /// (every caller acts for an A2A client's owner). Returns `true` when a
    /// registration was deleted, `false` when none matched.
    async fn delete_client(&self, client_id: &str) -> AppResult<bool>;
    /// Delete the client registrations retention no longer keeps: those whose
    /// `expires_at` is before `expired_before`, and those still pending (see
    /// [`store_pending_client`](Self::store_pending_client))
    /// that were created before `unauthorized_before`. A row without an
    /// `expires_at` was not written by dynamic registration and is never
    /// deleted here. Codes, refresh tokens and states go with their client by
    /// cascade; consent grants naming a client that no longer exists, and
    /// the RFC 9126 pushed requests past their expiry at `now`, are deleted
    /// in the same transaction. Before the orphan delete, every un-revoked
    /// grant past its expiry at `now` with no ending receipt gets its
    /// `expire` receipt (the row stays, listed as expired); each live grant
    /// the orphan delete removes gets its ending receipt, by the AS.
    async fn delete_stale_clients(
        &self,
        expired_before: Timestamp,
        unauthorized_before: Timestamp,
        now: Timestamp,
    ) -> AppResult<OAuth2ClientSweep>;
    /// Get OAuth 2.0 client by `client_id`
    async fn get_client(&self, client_id: &str) -> AppResult<Option<OAuth2Client>>;
    /// Store OAuth 2.0 authorization code
    async fn store_auth_code(&self, auth_code: &OAuth2AuthCode) -> AppResult<()>;
    /// Store OAuth 2.0 refresh token, and stamp its client's
    /// `last_authorized_at` with the token's `created_at` in the same
    /// transaction — a refresh token is only ever issued for a user, so this is
    /// the record that a user authorized the client, and what takes the client
    /// out of the pending set.
    async fn store_refresh_token(&self, refresh_token: &OAuth2RefreshToken) -> AppResult<()>;
    /// Atomically consume OAuth 2.0 authorization code (check-and-set in single operation)
    async fn consume_auth_code(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: &str,
        now: Timestamp,
    ) -> AppResult<Option<OAuth2AuthCode>>;
    /// Read the authorization code [`consume_auth_code`](Self::consume_auth_code)
    /// would exchange with these arguments, without consuming it: `None` when
    /// it is unknown, spent, expired, or bound to another client or redirect.
    /// A check before a costly step the exchange is gated on; the exchange
    /// itself still consumes atomically.
    async fn peek_auth_code(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: &str,
        now: Timestamp,
    ) -> AppResult<Option<OAuth2AuthCode>>;
    /// Atomically consume OAuth 2.0 refresh token (check-and-revoke in single operation)
    async fn consume_refresh_token(
        &self,
        token: &str,
        client_id: &str,
        now: Timestamp,
    ) -> AppResult<Option<OAuth2RefreshToken>>;
    /// Revoke every live token in the rotation chain `token` belongs to,
    /// returning how many were revoked — zero when the token is unknown.
    async fn revoke_refresh_token_family(&self, token: &str) -> AppResult<u64>;
    /// Revoke every live refresh token issued to `user_id` in `tenant_id`,
    /// through any client, and return how many were revoked: the connectors
    /// a person authorized stop refreshing once their account's sign-ins are
    /// retired.
    async fn revoke_user_refresh_tokens(&self, user_id: &str, tenant_id: &str) -> AppResult<u64>;
    /// Look up a refresh token by its value (without `client_id` constraint)
    async fn get_refresh_token_by_value(
        &self,
        token: &str,
    ) -> AppResult<Option<OAuth2RefreshToken>>;
    /// Store `OAuth2` state for CSRF protection
    async fn store_state(&self, state: &OAuth2State) -> AppResult<()>;
    /// Consume `OAuth2` state (atomically check and mark as used)
    async fn consume_state(
        &self,
        state_value: &str,
        client_id: &str,
        now: Timestamp,
    ) -> AppResult<Option<OAuth2State>>;
    /// Persist a user's consent to an MCP OAuth client.
    ///
    /// Inserts a new active grant with `granted_at = now` and `revoked_at = NULL`.
    /// The caller supplies `grant.id` (a uuid string). If an active grant for the
    /// same `(user_id, tenant_id, client_id, scope)` already exists, that row
    /// keeps its id, details and expiry and takes the new consent text (the
    /// active partial-unique index makes re-consent idempotent).
    ///
    /// Every other live grant the user gave the client in the tenant, whatever
    /// its scope, is revoked in the same transaction, as
    /// [`revoke_client_grant`](Self::revoke_client_grant) revokes one, but
    /// the client's standing policies stay: an approval leaves the client one
    /// live grant.
    ///
    /// Returns the id of the row that holds the grant: `grant.id` for a new
    /// one, the existing row's on a re-consent. That id is what the codes it
    /// mints carry.
    ///
    /// The grant's `issue` receipt is written in the same transaction, stating
    /// the stored row and `approval` (who approved it, and the standing policy
    /// that renewed it, whose id is stored in `standing_policy_id`).
    async fn store_client_grant(
        &self,
        grant: &OAuthClientGrant,
        approval: &GrantApproval,
    ) -> AppResult<String>;
    /// Replace the live grant `live_id` with `grant`, whose details differ:
    /// in one transaction the live row is revoked as
    /// [`revoke_client_grant`](Self::revoke_client_grant) revokes one (the
    /// client's refresh tokens and unredeemed codes for the user in the
    /// tenant, and the support sessions bound to them, end with it) and
    /// `grant` is inserted. A grant's details never change under it, so a
    /// re-consent to other details, or onto an expired row, is a new grant.
    /// The client's other live grants are revoked with it, as
    /// [`store_client_grant`](Self::store_client_grant) revokes them. The
    /// client's standing policies stay: a policy's renewal replaces through
    /// here.
    /// Returns the id of the grant stored, `grant.id`. Each grant ended gets
    /// its ending receipt, by `approval.actor`, and the new one its `issue`.
    async fn replace_client_grant(
        &self,
        live_id: &str,
        grant: &OAuthClientGrant,
        approval: &GrantApproval,
    ) -> AppResult<String>;
    /// One grant by its id, live or revoked, when `user_id` holds it in
    /// `tenant_id`; `None` otherwise.
    async fn get_client_grant(
        &self,
        id: &str,
        user_id: &str,
        tenant_id: &str,
    ) -> AppResult<Option<OAuthClientGrant>>;
    /// Find the active grant for a `(user, tenant, client, scope)` tuple.
    ///
    /// Returns the un-revoked grant matching all four fields, or `None` when no
    /// active grant exists — the authorize path treats `None` as "show the
    /// consent screen".
    async fn find_active_client_grant(
        &self,
        user_id: &str,
        tenant_id: &str,
        client_id: &str,
        scope: &str,
    ) -> AppResult<Option<OAuthClientGrant>>;
    /// List a user's active (un-revoked) client grants within a tenant.
    ///
    /// Ordered by `granted_at` descending (most recent first). Backs the user's
    /// "connected apps" view.
    async fn list_client_grants(
        &self,
        user_id: &str,
        tenant_id: &str,
    ) -> AppResult<Vec<OAuthClientGrant>>;
    /// Revoke a client grant, verifying ownership via `user_id` + `tenant_id`.
    ///
    /// Soft-deletes by setting `revoked_at = now` only when the grant is owned by
    /// the caller and still active. Returns `Ok(true)` when a row changed,
    /// `Ok(false)` when nothing matched (unknown id, wrong owner, or already
    /// revoked).
    ///
    /// In the same transaction, revokes every live refresh token the user
    /// holds in that tenant through the grant's client, so the client's next
    /// refresh is `invalid_grant` rather than a silent extension of a consent
    /// the user withdrew. Unredeemed authorization codes go with them.
    ///
    /// The grant's ending receipt is written in the same transaction, caused
    /// by `actor` (or, for a grant already past its expiry, an `expire` by
    /// the AS at its expiry), and the user's standing policies for the
    /// grant's client are revoked with it: nothing renews a revoked grant.
    async fn revoke_client_grant(
        &self,
        id: &str,
        user_id: &str,
        tenant_id: &str,
        actor: GrantActor,
    ) -> AppResult<bool>;

    /// Store an RFC 9126 pushed authorization request, keyed by the SHA-256
    /// of the `request_uri` handed to its client.
    async fn store_pushed_request(&self, request: &OAuth2PushedRequest) -> AppResult<()>;
    /// The pushed request `request_uri_hash` names, when `client_id` pushed
    /// it and it is unused and unexpired at `now`; `None` otherwise.
    async fn find_pushed_request(
        &self,
        request_uri_hash: &str,
        client_id: &str,
        now: Timestamp,
    ) -> AppResult<Option<OAuth2PushedRequest>>;
    /// Move an unused pushed request's expiry forward to `expires_at`, never
    /// back: the first resolve gives the athlete time to sign in and consent.
    async fn extend_pushed_request(
        &self,
        request_uri_hash: &str,
        client_id: &str,
        expires_at: Timestamp,
    ) -> AppResult<()>;
    /// Spend a pushed request: mark it used at `now` when `client_id` pushed
    /// it and it is unused and unexpired. One statement, so a request mints
    /// at most one code (RFC 9126 §4). Returns whether it was spent here.
    async fn consume_pushed_request(
        &self,
        request_uri_hash: &str,
        client_id: &str,
        now: Timestamp,
    ) -> AppResult<bool>;

    /// The live refresh-token families in `tenant_id`, unexpired at `now`,
    /// that name no grant.
    ///
    /// Grouped by client and user: what the one-time grant backfill
    /// (migration `20261126001550`, carnet#1550) left `NULL`, read for the
    /// boot log, which asks each tenant in turn. Never a token or family id.
    async fn refresh_families_without_grant(
        &self,
        tenant_id: &str,
        now: Timestamp,
    ) -> AppResult<Vec<UngrantedRefreshFamilies>>;

    /// Record the Host Profile client `client_id`'s metadata document
    /// declares (owl §6.2 carrier A, `{"tier_max", "version"}` as JSON), or
    /// `None` when it declares none. Only the metadata document resolver
    /// calls it, so a client registered by DCR never has one.
    async fn set_client_host_profile(
        &self,
        client_id: &str,
        host_profile: Option<&str>,
    ) -> AppResult<()>;

    /// The Host Profile `client_id`'s metadata document declared; `None` for
    /// a client that declared none, and for every client registered by DCR.
    async fn client_host_profile(&self, client_id: &str) -> AppResult<Option<String>>;

    /// Record a step-up child grant under the live parent its terms name
    /// (carnet#1544 slice 4b, owl §7.6): the parent's previous live child is
    /// revoked, the child inserted and its `step_up` receipt written, in one
    /// transaction. The parent and the client's tokens are not touched.
    ///
    /// Returns the child's id, or `None`, storing nothing, when the parent is
    /// not a live grant of the same user, tenant and client.
    async fn store_child_grant(
        &self,
        child: &ChildGrant,
        approval: &GrantApproval,
    ) -> AppResult<Option<String>>;

    /// Record agent-write child `child` under the live read grant it names
    /// (carnet#1544 slice 4c binding B2): the parent's previous live write
    /// child is revoked, the child inserted and its `issue` receipt written,
    /// in one transaction. The parent, its step-up child and the client's
    /// tokens are not touched.
    ///
    /// Returns the child's id, or `None`, storing nothing, when the parent is
    /// not a live read grant of the same user, tenant and client.
    async fn store_write_child_grant(
        &self,
        child: &WriteChildGrant,
        approval: &GrantApproval,
    ) -> AppResult<Option<String>>;

    /// Record a read grant and an agent-write child under it, approved on
    /// one consent screen (binding B1), in one transaction.
    ///
    /// `parent` is stored as [`store_client_grant`](Self::store_client_grant)
    /// stores one, after revoking `replaces` (a live grant of other terms) as
    /// [`replace_client_grant`](Self::replace_client_grant) does; then
    /// `write`, whose `parent_grant_id` is ignored, is stored as the write
    /// child of the row that holds the parent. Each gets its `issue` receipt.
    /// Returns the parent's id, the grant the code names.
    async fn store_package_grant(
        &self,
        parent: &OAuthClientGrant,
        replaces: Option<&str>,
        write: &OAuthClientGrant,
        approval: &GrantApproval,
    ) -> AppResult<String>;

    /// Consume single-use child grant `id`, held by `user_id` in
    /// `tenant_id`, with its `consume` receipt. One statement decides, so two
    /// calls racing consume it once; returns whether this call did.
    async fn consume_child_grant(
        &self,
        id: &str,
        user_id: &str,
        tenant_id: &str,
    ) -> AppResult<bool>;

    /// The agent-write child (scope `pdpp:agent_write`) of package
    /// `parent_grant_id` that is not revoked, else the newest revoked one,
    /// when `user_id` holds it in
    /// `tenant_id`: what binding B's write tool is authorised by.
    async fn find_write_child_grant(
        &self,
        user_id: &str,
        tenant_id: &str,
        parent_grant_id: &str,
    ) -> AppResult<Option<OAuthClientGrant>>;

    /// A user's live step-up children within a tenant, newest first: what
    /// Connected apps lists under each parent.
    async fn list_live_child_grants(
        &self,
        user_id: &str,
        tenant_id: &str,
    ) -> AppResult<Vec<ChildGrant>>;

    /// Where the user's consent to `client_id` stands in `tenant_id`, across
    /// every scope set they granted it. The resource servers' question about a
    /// self-contained access token; read through
    /// `pierre_auth::oauth2_server::grant_standing`, which bounds how often.
    async fn client_grant_standing(
        &self,
        user_id: &str,
        tenant_id: &str,
        client_id: &str,
    ) -> AppResult<ClientGrantStanding>;
    /// End a client's access at the client's own request: every active grant
    /// the user gave it in the tenant, its live refresh tokens and its
    /// unredeemed codes, in one transaction.
    ///
    /// A client that has no grant row at all gets a revoked one carrying
    /// `scope`, so a token it holds reads as withdrawn rather than as a consent
    /// that was never recorded, which runs to its expiry. Each grant ended,
    /// and a row born revoked, gets its ending receipt, by the client.
    async fn withdraw_client_access(
        &self,
        user_id: &str,
        tenant_id: &str,
        client_id: &str,
        scope: &str,
    ) -> AppResult<()>;

    /// Revoke the live refresh tokens a user holds in a tenant through a client
    /// whose consent they withdrew, and say whether any was. A rotation calls
    /// this after writing the successor, which a revocation running at that
    /// moment cannot see.
    async fn revoke_refresh_tokens_of_withdrawn_grant(
        &self,
        user_id: &str,
        tenant_id: &str,
        client_id: &str,
    ) -> AppResult<bool>;

    /// Store a new pending device authorization (RFC 8628), after deleting
    /// every authorization that expired at or before its `created_at`:
    /// nothing else removes a login its device stopped polling for.
    async fn create_device_authorization(&self, da: &DeviceAuthorization) -> AppResult<()>;
    /// Look up a device authorization by the SHA-256 hash of its `device_code`.
    async fn get_device_authorization_by_code_hash(
        &self,
        device_code_hash: &str,
    ) -> AppResult<Option<DeviceAuthorization>>;
    /// Look up a device authorization by its `user_code` (admin-entered code).
    async fn get_device_authorization_by_user_code(
        &self,
        user_code: &str,
    ) -> AppResult<Option<DeviceAuthorization>>;
    /// Mark a pending device authorization approved by an admin.
    ///
    /// Returns `true` when a still-pending row was updated; `false` when nothing
    /// matched (unknown `user_code`, or already approved/denied).
    async fn approve_device_authorization(
        &self,
        user_code: &str,
        approved_by: &str,
    ) -> AppResult<bool>;
    /// Mark a pending device authorization denied. Returns `true` if a pending
    /// row was updated.
    async fn deny_device_authorization(&self, user_code: &str) -> AppResult<bool>;
    /// Delete a device authorization by `device_code` hash (single-use consume).
    ///
    /// Returns `true` if a row was deleted — the token endpoint mints the admin
    /// token only when this returns `true`, so a duplicate poll can never mint
    /// twice.
    async fn delete_device_authorization(&self, device_code_hash: &str) -> AppResult<bool>;
}

/// OAuth client-side state management repository
#[async_trait]
pub trait OAuthClientStateRepository: Send + Sync {
    /// Store OAuth client-side state for CSRF protection and PKCE verifier storage
    async fn store_oauth_client_state(&self, state: &OAuthClientState) -> AppResult<()>;
    /// Read the OAuth client state a callback could still consume, leaving it
    /// unspent: `None` when it is unknown, used, expired or another provider's
    async fn find_live_oauth_client_state(
        &self,
        state_value: &str,
        provider: &str,
        now: Timestamp,
    ) -> AppResult<Option<OAuthClientState>>;
    /// Consume OAuth client state atomically (verify and mark as used)
    async fn consume_oauth_client_state(
        &self,
        state_value: &str,
        provider: &str,
        now: Timestamp,
    ) -> AppResult<Option<OAuthClientState>>;
    /// Delete the client states that expired without ever being consumed, and
    /// report how many went per provider.
    ///
    /// An OAuth launch the athlete never completed leaves exactly one such row —
    /// `expires_at` in the past with `used` still false — so the per-provider
    /// counts are the abandoned-launch signal. A row that expired *after* being
    /// consumed is the ordinary residue of a flow that succeeded and is left
    /// alone, as is an unexpired row a callback may still redeem.
    ///
    /// Entries are `(provider, deleted_rows)` sorted by provider name, so the
    /// output is stable across calls and backends; an empty vec means nothing was
    /// reaped, never that a provider reaped zero.
    async fn reap_expired_oauth_client_states(
        &self,
        now: Timestamp,
    ) -> AppResult<Vec<(String, u64)>>;
}

/// Provider connection management repository
#[async_trait]
pub trait ProviderConnectionRepository: Send + Sync {
    /// Register a provider connection (upsert)
    async fn register_connection(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        connection_type: &ConnectionType,
        metadata: Option<&str>,
    ) -> AppResult<()>;
    /// Remove a provider connection
    async fn remove_connection(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<()>;
    /// Hold the clear of `provider` (the user-facing name) for `user_id` in
    /// `tenant_id` until the returned lock drops, waiting for a holder.
    ///
    /// Serialises disconnects of one pair, on every instance: taken across
    /// the read of what is held and its clear, so a disconnect racing a
    /// finished one reads nothing held (carnet#1838). See
    /// [`keyed_lock`](crate::keyed_lock) for its two layers.
    ///
    /// # Errors
    /// Returns a database error when the advisory lock cannot be taken.
    async fn lock_clear(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<KeyedLock>;
    /// Remove a provider connection only when its type is
    /// [`ConnectionType::Delegated`]: ending a delegated link can never delete
    /// the member's own connection to the same provider. Returns whether a
    /// row went.
    async fn remove_delegated_connection(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<bool>;
    /// Record the kind of account the connection signed in with, as the
    /// provider reported it. Returns whether a connection row was updated;
    /// `false` when the user has no such connection.
    async fn set_account_role(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        role: ProviderAccountRole,
    ) -> AppResult<bool>;
    /// Record the data-sharing permissions the provider last reported for the
    /// connection (Garmin's `userPermissionsChange`), replacing any recorded
    /// before. Returns whether a connection row was updated; `false` when the
    /// user has no such connection.
    async fn set_provider_grants(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        grants: &[String],
    ) -> AppResult<bool>;
    /// The data-sharing permissions the provider last reported for the
    /// connection, or `None` when it reported none since the connection was
    /// made (or there is no connection): read as every permission granted.
    async fn provider_grants(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<Option<Vec<String>>>;
    /// Get all provider connections for a user
    async fn get_for_user(
        &self,
        user_id: Uuid,
        tenant_id: Option<TenantId>,
    ) -> AppResult<Vec<ProviderConnection>>;
    /// Mark a provider connection as just-used, updating `last_used_at = now()`.
    ///
    /// Called from the read path (chat tool execution, REST activity fetches) so the
    /// resolver can pick the most-recently-active backend when a subsequent tool call
    /// omits the provider argument. Best-effort: a failure to write should not abort
    /// the user's request — log and continue. No-op when the (user, tenant, provider)
    /// row does not exist.
    async fn touch_last_used(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<()>;
    /// The user's provider connections in election order, best first.
    ///
    /// Health first: a connection whose `status` requires re-auth ranks after every
    /// `active` one, so a dead connection never shadows a healthy sibling that can
    /// still answer. Then a connection whose `account_role` is
    /// [`ProviderAccountRole::Coach`] goes after the others: a coach account has no
    /// calendar of its own, so a coach who also connected another provider gets
    /// their own workouts from it. Among equally ranked rows, the freshest
    /// `last_used_at` (NULLs last) leads, falling back to the freshest `connected_at`
    /// when no row has been touched yet. Tenant scope is honored when `tenant_id` is
    /// provided; otherwise the lookup is cross-tenant. Empty when the user has no
    /// provider connections at all.
    ///
    /// The order knows health and recency but not what each provider is *for* —
    /// that lives on the provider descriptors, which this crate cannot see. The
    /// election that reads both is `pierre_providers::activity_source`, and every
    /// caller choosing a primary goes through it rather than taking the head of
    /// this list.
    async fn rank_for_election(
        &self,
        user_id: Uuid,
        tenant_id: Option<TenantId>,
    ) -> AppResult<Vec<ProviderConnection>>;
    /// Mark a connection as needing re-authentication after an attempt that
    /// began at `attempt_started_at` found its credential or session dead.
    ///
    /// Transitions `status` to `needs_reauth` and records the token-free error class in
    /// `last_error`. Guarded so the transition timestamp reflects the first failure, not
    /// every retry, and so a connection reconnected or re-armed after the attempt began
    /// is left as it is: the attempt's verdict is on the credential it read, not on the
    /// one that replaced it. `error_code` is a short OAuth error class (e.g.
    /// `invalid_request`) — NEVER token material. No-op when the row does not exist.
    ///
    /// Returns what the connection is now, so a caller that follows the flag with a
    /// reconnect prompt sends it only to a connection that needs one:
    /// [`ReauthMark::ReconnectedSince`] is a connection the guard left active.
    async fn mark_needs_reauth(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        error_code: Option<&str>,
        attempt_started_at: Timestamp,
    ) -> AppResult<ReauthMark>;
    /// Flip the connection `token` belongs to to `needs_reauth` for a refresh
    /// of `token` the provider refused, only while `token` is still its stored
    /// row exactly as the refresh read it: the same `id` and `updated_at`.
    ///
    /// A reconnect stores its token under a fresh `id` and re-arms the
    /// connection, and a refresh that landed meanwhile rewrote the row under the
    /// same `id`, so a refusal of the grant a reconnect replaced, or of a
    /// refresh token a concurrent refresh already spent, leaves the connection
    /// as it is. Returns whether the connection flipped: `false` when it was
    /// already `needs_reauth`, has no row, or its token changed since the read.
    async fn mark_needs_reauth_if_token_current(
        &self,
        token: &UserOAuthToken,
        error_code: &str,
    ) -> AppResult<bool>;
    /// Re-arm a connection after a successful (re)connect or token refresh.
    ///
    /// Transitions `status` back to `active` and clears the disconnect notification
    /// marker so a future disconnect notifies again. No-op when already active or when
    /// the row does not exist.
    async fn mark_active(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<()>;
    /// Re-arm a connection flagged `needs_reauth` after a read its stored
    /// credential served.
    ///
    /// Transitions `status` back to `active`, stamps the transition and clears
    /// `last_error` and the disconnect notification marker, as
    /// [`Self::mark_active`] does, but only from `needs_reauth`. A `revoked`
    /// connection is left as it is: access that was withdrawn is restored by a
    /// reconnect, never by a credential that still answers.
    ///
    /// Returns whether the connection flipped: `false` when it was `active` or
    /// `revoked`, or when the row does not exist.
    async fn mark_active_if_needs_reauth(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<bool>;
    /// Re-arm a connection flagged `needs_reauth` only while `reason` is the
    /// one its flag recorded (`last_error`), as [`Self::mark_active_if_needs_reauth`]
    /// re-arms it otherwise: a remedy for that reason (the athlete restoring a
    /// withdrawn permission) never clears a flag raised for another, such as a
    /// refused refresh.
    ///
    /// Returns whether the connection flipped.
    async fn mark_active_if_flagged_for(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        reason: &str,
    ) -> AppResult<bool>;
    /// Re-arm a connection as [`Self::mark_active`] does, unless its flag
    /// recorded `reason` (`last_error`): a credential that answers proves the
    /// grant alive, which says nothing about a permission the athlete
    /// withdrew at the provider. Such a flag stands until a reconnect, or
    /// the remedy for that reason ([`Self::mark_active_if_flagged_for`]).
    ///
    /// Returns whether the connection flipped.
    async fn mark_active_unless_flagged_for(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        reason: &str,
    ) -> AppResult<bool>;
    /// Atomically claim the one-time disconnect notification for a `needs_reauth`
    /// connection.
    ///
    /// Sets `notified_at` only when the connection is `needs_reauth` and not yet notified,
    /// returning whether this call won the claim. Drives a single out-of-band reconnect
    /// nudge per disconnect; the marker is cleared on reconnect via [`Self::mark_active`].
    async fn claim_reauth_notification(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<bool>;
    /// When a connection was flagged and when its athlete was last told, while
    /// it is `needs_reauth`; `None` for any other status, or no row.
    async fn reauth_notice_state(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<Option<ReauthNoticeState>>;
    /// Atomically claim one reconnect notice of a `needs_reauth` connection.
    ///
    /// Writes `at` over the stamp `replaces`, the [`ReauthNoticeState`] value
    /// the caller decided on, and returns whether this call won: of the callers
    /// that read the same stamp exactly one does, and none once the connection
    /// was re-armed or told. Which notice is owed is the caller's decision;
    /// [`Self::claim_reauth_notification`] claims the first one only.
    async fn claim_reauth_notice(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        replaces: Option<Timestamp>,
        at: Timestamp,
    ) -> AppResult<bool>;
    /// Give back a claim that reached nobody, restoring the stamp it replaced.
    ///
    /// Only while the connection is `needs_reauth` and still carries the
    /// claim's `at`, so a reconnect, another flag and a queued copy
    /// ([`Self::restamp_reauth_notice`]) all stand. Returns whether it did.
    async fn release_reauth_notice(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        restores: Option<Timestamp>,
        at: Timestamp,
    ) -> AppResult<bool>;
    /// Stamp a claimed notice as told now, for a copy queued for a later send:
    /// the claim that queued it can no longer be given back, so the queued copy
    /// is not sent beside a second one. No-op on a connection that is not
    /// `needs_reauth` or whose notice nobody claimed.
    async fn restamp_reauth_notice(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<()>;
    /// Atomically claim one retry of a connection flagged `needs_reauth`.
    ///
    /// Stamps the retry and returns `true` only when the connection is
    /// `needs_reauth` and both its flag and its previous retry are at or before
    /// `due_before` (the caller's `now` minus its retry interval): one retry per
    /// connection per interval, whichever caller or replica asks first. A flag
    /// older than a day is retried once a day whatever `due_before` says. Which
    /// connections are worth retrying is the caller's decision, so this claims
    /// whatever it is asked about: the capture sweep and Home retry a signed-in
    /// session, which can outlive the one failed read that flagged it, and the
    /// scheduled health sync visits a flagged OAuth grant or API key once a day.
    async fn claim_reauth_retry(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        due_before: Timestamp,
    ) -> AppResult<bool>;
    /// Every connection flagged `needs_reauth` whose retry is due at
    /// `due_before`, under the condition [`Self::claim_reauth_retry`] claims,
    /// and which was flagged within two weeks, longest-flagged first, at most
    /// `limit` of them. Crosses users and tenants: it feeds the admin capture
    /// sweep, which claims each row before touching it.
    async fn list_reauth_retry_due(
        &self,
        due_before: Timestamp,
        limit: i64,
    ) -> AppResult<Vec<ProviderConnection>>;
    /// Atomically claim the one-time sync-failure notification for an `active`
    /// connection.
    ///
    /// Sets the same `notified_at` marker [`Self::claim_reauth_notification`]
    /// claims, only while the connection is `active` and not yet notified, and
    /// returns whether this call won the claim: one notice per failing provider
    /// per athlete, however many syncs fail before one lands. A connection that
    /// needs re-authorizing is left alone, so a failure the disconnect notice
    /// already covers is never told twice. Re-armed by
    /// [`Self::rearm_sync_failure_notification`] when a sync lands, and cleared
    /// by the flip to `needs_reauth` so the disconnect notice is still sent.
    async fn claim_sync_failure_notification(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<bool>;
    /// Re-arm the sync-failure notification after a sync of the connection
    /// landed, so its next failure notifies again. No-op on a connection that
    /// is not `active` or holds no claim.
    async fn rearm_sync_failure_notification(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<()>;
    /// The provider athletes whose OAuth connection to `provider` the
    /// server-level app signs, and whose grant is still authorized there:
    /// what sizes an app's request budget at a provider that limits each app
    /// by the athletes who granted it (Intervals.icu).
    ///
    /// A grant is a stored token that is no pasted API key
    /// (`API_KEY_TOKEN_TYPE`), live while its connection is, under the rule
    /// a Strava seat is counted by. The server-level app signs every grant
    /// but those of a tenant with an active app of its own for the provider
    /// and of a user with a BYO app, the order `issuing_client` resolves a
    /// client in, so neither is counted. An athlete counts once (distinct
    /// `provider_user_id`), however many accounts or tenants hold their
    /// grant, and a grant whose provider id was never read counts for none,
    /// so neither rule can lift the count past the provider's. A grant the
    /// athlete revoked at the provider still counts until a refused call
    /// marks its connection, as a Strava seat does, and the provider's own
    /// 429 then stops whatever the larger pool admits past its limit.
    ///
    /// Cross-tenant on purpose, as the Strava seat counts are: the
    /// server-level app is one client at the provider, whose limit is one
    /// pool across every tenant that signs with it.
    async fn count_server_level_grants(&self, provider: &str) -> AppResult<u32>;

    /// Every user in `tenant_id` whose own `provider` connection is `active`:
    /// the grants a periodic refresh keeps alive (Garmin's daily token
    /// refresh, carnet#1454). A delegated connection is someone else's
    /// account, and a connection flagged for reconnect has been found dead
    /// already; neither is listed.
    async fn list_active_connection_users(
        &self,
        tenant_id: TenantId,
        provider: &str,
    ) -> AppResult<Vec<Uuid>>;
}

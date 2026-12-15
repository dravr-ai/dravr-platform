// ABOUTME: Athletes who owe the legal acceptance, bumped requirements with a notice window, and activity reads for the legal gate suites
// ABOUTME: Shared by the MCP, OAuth refresh and validate-and-refresh suites of the legal gate (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use base64::{engine::general_purpose, Engine as _};
use dravr_tronc::dates::{Elapsed, Timestamp};
use jsonwebtoken::dangerous::insecure_decode;
use jsonwebtoken::{encode, Algorithm, Header};
use pierre_auth::auth::{Claims, DelegatedGrant, TokenLineage};
use pierre_auth::oauth2_server::authorization_details::AGENT_WRITE_TYPE;
use pierre_auth::oauth2_server::client_registration::ClientRegistrationManager;
use pierre_auth::oauth2_server::endpoints::{OAuth2AuthorizationServer, OAuth2Repositories};
use pierre_auth::oauth2_server::models::{
    AuthorizeRequest, ClientRegistrationRequest, ClientRegistrationResponse, OAuth2RefreshToken,
    TokenRequest,
};
use pierre_core::constants::legal::{
    LegalVersions, PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION,
};
use pierre_core::constants::oauth2_client_retention::MAX_PENDING_REGISTRATIONS;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    GrantApproval, LegalAcceptance, LegalAcceptanceSource, LegalAcceptanceSurface,
    LegalRequirement, OAuthClientGrant, Tenant, TenantId, User, UserStatus, AGENT_WRITE_SCOPE,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{LegalAcceptanceRepository, LegalStanding};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::auth::McpAuthMiddleware;
use pierre_test_support::account::accept_current_terms;
use pierre_test_support::dpop::{Key, A};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use uuid::Uuid;

use crate::common::{self, TEST_BCRYPT_COST};

/// An active athlete owning a tenant.
pub(crate) struct Athlete {
    pub(crate) user: User,
    pub(crate) tenant_id: TenantId,
}

/// An active athlete owning a tenant, created now, who never accepted any
/// legal version: what an account made through a door with no box looks
/// like. Created after the existing-account cutoff, so the gate refuses it.
pub(crate) async fn owing_athlete(resources: &ServerContext, label: &str) -> Athlete {
    owing_athlete_created_at(resources, label, Timestamp::now()).await
}

/// An active athlete owning a tenant, created on 2026-11-01, before the
/// existing-account cutoff, who never accepted any legal version: asked for
/// the acceptance, never refused for it (`ChefFamille`, 2026-12-14).
pub(crate) async fn existing_owing_athlete(resources: &ServerContext, label: &str) -> Athlete {
    let before_the_gate = Timestamp::parse_from_rfc3339("2026-11-01T12:00:00Z").unwrap();
    owing_athlete_created_at(resources, label, before_the_gate).await
}

async fn owing_athlete_created_at(
    resources: &ServerContext,
    label: &str,
    created_at: Timestamp,
) -> Athlete {
    let email = format!("legal-gate-{label}-{}@example.com", Uuid::new_v4());
    let password_hash = bcrypt::hash("password123", TEST_BCRYPT_COST).unwrap();
    let mut user = User::new(email, password_hash, Some("Legal Gate".to_owned()));
    user.created_at = created_at;
    user.user_status = UserStatus::Active;
    user.approved_by = Some(user.id);
    user.approved_at = Some(Timestamp::now());
    let repos = &resources.common.repos;
    repos.users.create(&user).await.unwrap();
    let tenant_id = TenantId::generate();
    repos
        .tenants
        .create(&Tenant {
            id: tenant_id,
            name: "Legal gate tenant".to_owned(),
            slug: format!("legal-gate-{tenant_id}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user.id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    repos
        .users
        .update_tenant_id(user.id, tenant_id)
        .await
        .unwrap();
    Athlete { user, tenant_id }
}

/// An athlete who accepted the current versions.
pub(crate) async fn accepting_athlete(resources: &ServerContext, label: &str) -> Athlete {
    let athlete = owing_athlete(resources, label).await;
    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    athlete
}

/// A requirement bumped past the current versions, which become the previous
/// pair, blocking from `effective_at`: a date in the future opens the notice
/// window, one in the past has closed it.
pub(crate) const fn bumped(effective_at: &'static str) -> LegalRequirement {
    LegalRequirement {
        terms_version: "2099-01-01",
        privacy_version: "2099-01-02",
        effective_at,
        previous: Some(LegalVersions {
            terms_version: TERMS_ACCEPTANCE_VERSION,
            privacy_version: PRIVACY_ACCEPTANCE_VERSION,
        }),
        ..LegalRequirement::CURRENT
    }
}

/// A bump whose notice has not run out: the previous versions are in force.
pub(crate) const NOTICE_OPEN: LegalRequirement = bumped("2999-01-01");

/// A bump whose notice ran out: only the new versions are in force.
pub(crate) const NOTICE_OVER: LegalRequirement = bumped("2000-01-01");

/// The web app's origin on [`server_with_web_app`], which a legal refusal
/// names as where to accept.
pub(crate) const WEB_APP: &str = "https://app.legal-gate.test";

/// A server whose web app is [`WEB_APP`]: the default test config names
/// none, so a refusal there names an empty origin no assert can tell apart.
pub(crate) async fn server_with_web_app() -> Arc<ServerContext> {
    let mut config = common::test_server_config();
    config.frontend_url = Some(WEB_APP.to_owned());
    common::create_test_server_resources_with_config(config)
        .await
        .unwrap()
}

/// Where a legal refusal tells the person to accept: the web app's origin.
pub(crate) fn accept_url(resources: &ServerContext) -> String {
    let config = &resources.common.config;
    config
        .frontend_url
        .as_deref()
        .unwrap_or(&config.base_url)
        .trim_end_matches('/')
        .to_owned()
}

/// The middleware the server builds, holding accounts to `required`: a
/// bump and its notice window, for a suite that cannot wait for one.
pub(crate) fn gate_under(
    resources: &ServerContext,
    required: LegalRequirement,
) -> McpAuthMiddleware {
    McpAuthMiddleware::new(
        (*resources.auth.auth_manager).clone(),
        Arc::clone(&resources.common.repos),
        Arc::clone(&resources.auth.jwks_manager),
        accept_url(resources),
    )
    .with_legal_requirement(required)
}

/// Move `user_id`'s `users.last_active` a month back, past the window inside
/// which an authenticated request does not write it again.
pub(crate) async fn backdate_last_active(resources: &ServerContext, user_id: Uuid) {
    const SQL: &str = "UPDATE users SET last_active = $1 WHERE id = $2";
    let at = Timestamp::now() - Elapsed::days(30);
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(SQL)
                .bind(at)
                .bind(user_id.to_string())
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(SQL)
                .bind(at)
                .bind(user_id)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}

/// Whether `user_id`'s `users.last_active` was written within the last minute.
pub(crate) async fn active_just_now(resources: &ServerContext, user_id: Uuid) -> bool {
    let seen = resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .unwrap()
        .unwrap()
        .last_active;
    Timestamp::now() - seen < Elapsed::minutes(1)
}

const REDIRECT: &str = "https://app.example.com/callback";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const SCOPE: &str = "fitness:read profile:read";

/// The authorization server the routes build, holding accounts to `required`.
pub(crate) fn server_under(
    resources: &ServerContext,
    required: LegalRequirement,
) -> OAuth2AuthorizationServer {
    let repos = &resources.common.repos;
    OAuth2AuthorizationServer::from_config(
        &resources.common.config.oauth2_server,
        OAuth2Repositories::from(&**repos),
        resources.auth.auth_manager.clone(),
        resources.auth.jwks_manager.clone(),
        30,
    )
    .with_legal_requirement(required)
}

/// A legal acceptance store whose every read and write fails: the database
/// gone mid-request.
struct UnreadableAcceptances;

#[async_trait]
impl LegalAcceptanceRepository for UnreadableAcceptances {
    async fn get_legal_standing(&self, _user_id: Uuid) -> AppResult<LegalStanding> {
        Err(AppError::database("legal_acceptances is unreachable"))
    }

    async fn record_legal_acceptance(
        &self,
        _user_id: Uuid,
        _terms_version: &str,
        _privacy_version: &str,
        _source: LegalAcceptanceSource,
        _surface: LegalAcceptanceSurface,
        _locale: Option<&str>,
    ) -> AppResult<LegalAcceptance> {
        Err(AppError::database("legal_acceptances is unreachable"))
    }
}

/// The authorization server the token routes build, whose legal acceptance
/// reads fail.
pub(crate) fn server_with_unreadable_acceptances(
    resources: &ServerContext,
) -> OAuth2AuthorizationServer {
    let repos = OAuth2Repositories {
        legal_acceptances: Arc::new(UnreadableAcceptances),
        ..OAuth2Repositories::from(&*resources.common.repos)
    };
    OAuth2AuthorizationServer::from_config(
        &resources.common.config.oauth2_server,
        repos,
        resources.auth.auth_manager.clone(),
        resources.auth.jwks_manager.clone(),
        30,
    )
}

/// A client the athlete connected: its credentials and the refresh token
/// the code exchange issued.
pub(crate) struct Connection {
    pub(crate) client_id: String,
    pub(crate) client_secret: String,
    pub(crate) refresh_token: String,
    pub(crate) access_token: String,
}

/// Register a client and run the code exchange for `athlete`: the state
/// after "Connect" in an MCP client.
pub(crate) async fn connect(resources: &ServerContext, athlete: &Athlete) -> Connection {
    connect_bound(resources, athlete, None).await
}

/// [`connect`], the grant bound to `resource` (RFC 8707): an A2A agent's
/// connection names the A2A resource.
pub(crate) async fn connect_bound(
    resources: &ServerContext,
    athlete: &Athlete,
    resource: Option<&str>,
) -> Connection {
    let registered = register(resources).await;
    let server = server_under(resources, LegalRequirement::CURRENT);
    let code = server
        .authorize(
            AuthorizeRequest {
                response_type: "code".to_owned(),
                client_id: registered.client_id.clone(),
                redirect_uri: REDIRECT.to_owned(),
                scope: Some(SCOPE.to_owned()),
                state: None,
                code_challenge: Some(
                    general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes())),
                ),
                code_challenge_method: Some("S256".to_owned()),
                resource: resource.map(str::to_owned),
                request_uri: None,
                authorization_details: None,
                dpop_jkt: None,
            },
            Some(athlete.user.id),
            Some(athlete.tenant_id.to_string()),
        )
        .await
        .unwrap()
        .code;
    let client_secret = registered.client_secret.expose_secret().to_owned();
    let token = server
        .token(TokenRequest {
            grant_type: "authorization_code".to_owned(),
            code: Some(code),
            redirect_uri: Some(REDIRECT.to_owned()),
            client_id: registered.client_id.clone(),
            client_secret: SecretString::from(client_secret.clone()),
            scope: None,
            refresh_token: None,
            code_verifier: Some(VERIFIER.to_owned()),
            resource: resource.map(str::to_owned),
        })
        .await
        .unwrap();
    Connection {
        client_id: registered.client_id,
        client_secret,
        refresh_token: token.refresh_token.unwrap().expose_secret().to_owned(),
        access_token: token.access_token.expose_secret().to_owned(),
    }
}

/// Register the client an athlete connects.
async fn register(resources: &ServerContext) -> ClientRegistrationResponse {
    ClientRegistrationManager::new(resources.common.repos.oauth2_server.clone())
        .register_client(
            ClientRegistrationRequest {
                redirect_uris: vec![REDIRECT.to_owned()],
                client_name: Some("Legal gate client".to_owned()),
                client_uri: None,
                grant_types: None,
                response_types: None,
                scope: Some(SCOPE.to_owned()),
            },
            MAX_PENDING_REGISTRATIONS,
        )
        .await
        .expect("test setup: the client registers")
}

/// The `DPoP` key an agent-write connection is bound to.
pub(crate) const AGENT_WRITE_KEY: Key = A;

/// A binding A agent-write connection of `athlete` (owl PDPP §4.5): the
/// profile grant of scope `pdpp:agent_write`, its refresh family bound to the
/// agent-write resource and to [`AGENT_WRITE_KEY`], and the access token its
/// code exchange mints, as the approval and the redemption store them.
///
/// Stored straight through the repository: the hosted consent needs a fresh
/// sign-in and a worded write section, which `agent_write_grant_test` covers
/// end to end; the legal gate reads only the rows they leave.
pub(crate) async fn connect_agent_write(
    resources: &ServerContext,
    athlete: &Athlete,
) -> Connection {
    let registered = register(resources).await;
    let repos = &resources.common.repos;
    let tenant_id = athlete.tenant_id.to_string();
    let resource = resources
        .common
        .config
        .oauth2_server
        .agent_write_resource_url();
    let jkt = AGENT_WRITE_KEY
        .thumbprint()
        .expect("test setup: the DPoP key has a thumbprint");
    let detail = json!([{
        "type": AGENT_WRITE_TYPE,
        "critical": true,
        "token_kind": "agent_write",
        "targets": [{
            "stream": "health.vault.recovery.daily.summary",
            "fields": ["local_date", "soreness", "fatigue"],
        }],
        "max_tier": "T1",
        "rate": {"records_per_day": 5},
        "lifetime": "P30D",
        "review": "owner_confirm",
        "sender_constraint": "dpop",
    }]);
    let grant_id = repos
        .oauth2_server
        .store_client_grant(
            &OAuthClientGrant {
                id: Uuid::new_v4().to_string(),
                user_id: athlete.user.id.to_string(),
                tenant_id: tenant_id.clone(),
                client_id: registered.client_id.clone(),
                scope: AGENT_WRITE_SCOPE.to_owned(),
                granted_at: Timestamp::now(),
                revoked_at: None,
                consent_version: Some("digest".to_owned()),
                consent_locale: Some("en".to_owned()),
                authorization_details: Some(detail.to_string()),
                expires_at: Some(Timestamp::now() + Elapsed::days(30)),
            },
            &GrantApproval::by_user(),
        )
        .await
        .expect("test setup: the profile grant is stored");
    let family_id = Uuid::new_v4().to_string();
    let refresh_token = format!("agent-write-{}", Uuid::new_v4());
    repos
        .oauth2_server
        .store_refresh_token(&OAuth2RefreshToken {
            token: SecretString::from(refresh_token.clone()),
            client_id: registered.client_id.clone(),
            user_id: athlete.user.id,
            tenant_id: tenant_id.clone(),
            scope: Some(AGENT_WRITE_SCOPE.to_owned()),
            expires_at: Timestamp::now() + Elapsed::days(30),
            created_at: Timestamp::now(),
            revoked: false,
            family_id: family_id.clone(),
            resource: Some(resource.clone()),
            family_created_at: Some(Timestamp::now()),
            client_grant_id: Some(grant_id.clone()),
            dpop_jkt: Some(jkt.clone()),
        })
        .await
        .expect("test setup: the agent-write refresh family is stored");
    let scopes = vec![AGENT_WRITE_SCOPE.to_owned()];
    let access_token = resources
        .auth
        .auth_manager
        .generate_oauth_access_token_in_grant(
            &resources.auth.jwks_manager,
            &DelegatedGrant {
                client_id: &registered.client_id,
                scopes: &scopes,
                audience: Some(&resource),
            },
            &TokenLineage {
                family_id: &family_id,
                client_grant_id: Some(&grant_id),
                dpop_jkt: Some(&jkt),
                agent_write: true,
            },
            &athlete.user.id,
            Some(tenant_id),
        )
        .expect("test setup: the agent-write access token is minted");
    Connection {
        client_id: registered.client_id,
        client_secret: registered.client_secret.expose_secret().to_owned(),
        refresh_token,
        access_token,
    }
}

/// `token` as it reads once expired, re-signed with the server's active key.
pub(crate) fn expired(resources: &ServerContext, token: &str) -> String {
    let mut claims = insecure_decode::<Claims>(token).unwrap().claims;
    claims.iat -= 7200;
    claims.exp = Timestamp::now().epoch_seconds() - 3600;
    let key = resources.auth.jwks_manager.get_active_key().unwrap();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(key.kid.clone());
    encode(&header, &claims, &key.encoding_key().unwrap()).unwrap()
}

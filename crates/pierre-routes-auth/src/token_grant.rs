// ABOUTME: The first-party OAuth2 token endpoint (POST /oauth/token): the authorization-code grant and the refresh grant
// ABOUTME: Dravr's own apps redeem the code the hosted login page issued, with PKCE, for a first-party session
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::{
    extract::{rejection::FormRejection, Form, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use secrecy::{ExposeSecret, SecretString};
use tracing::{debug, field, field::Empty, warn, Span};
use uuid::Uuid;

use crate::token_errors::{grant_error_response, oauth2_error};
use crate::AuthRoutesContext;
use pierre_auth::oauth2_server::endpoints::{OAuth2AuthorizationServer, OAuth2Repositories};
use pierre_auth::oauth2_server::first_party::{
    MOBILE_APP_ATTEST_APP_ID, MOBILE_CLIENT_ID, OFFLINE_ACCESS_SCOPE,
};
use pierre_auth::oauth2_server::mobile_attestation::{
    record_evidence, verify_evidence, AppAttestEvidence, VerifiedEvidence,
};
use pierre_auth::oauth2_server::models::OAuth2Error;
use pierre_auth::security::cookies::{set_auth_cookie, set_csrf_cookie};
use pierre_core::errors::AppError;
use pierre_logging::record_identity;

use pierre_auth::dto::auth::{
    LoginResponse, OAuth2ErrorResponse, OAuth2TokenRequest, OAuth2TokenResponse,
};

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_services::auth::AuthService;

/// The header a browser says where a request comes from in.
const SEC_FETCH_SITE: &str = "sec-fetch-site";

/// Its value for a page of another site.
const CROSS_SITE: &str = "cross-site";

/// Handle the first-party `OAuth2` token request.
///
/// Two grants, both for Dravr's own web and mobile apps. RFC 6749 §4.1.3,
/// the authorization-code grant, is how they sign in (carnet#787): the
/// athlete typed the password on the hosted login page, never into the app,
/// and the app redeems the code it was issued with its PKCE verifier. The
/// request names the app as `client_id` (`dravr-web`, `dravr-mobile`), the
/// `redirect_uri` the code was sent to, and `code_verifier`; adding
/// `scope=offline_access` asks for a refresh token alongside the JWT. RFC
/// 6749 §6, the refresh grant, exchanges that token for a fresh JWT and a
/// successor token once the JWT has lapsed. It names no client: a refresh
/// token is only ever issued here, so it is already bound to a first-party
/// client by the sign-in that issued it.
///
/// The iOS app adds App Attest evidence to its code exchange (carnet#810):
/// `app_attest_key_id` with `app_attest_attestation` on an install's first
/// sign-in, or `app_attest_assertion` on every later one, both signed over
/// the code. Evidence that is present must verify; see
/// [`check_device_evidence`].
///
/// The answer signs a browser in, so a request another site's page made is
/// refused before its grant is read ([`sent_by_another_site`]).
///
/// The password grant (RFC 6749 §4.3) is not served: RFC 9700 §2.4 forbids
/// it, and it let anything holding a password become Dravr's own app.
///
/// Request format: `application/x-www-form-urlencoded`
/// ```text
/// grant_type=authorization_code&client_id=dravr-mobile&code=...&redirect_uri=dravr%3A%2F%2Fauth%2Fcallback&code_verifier=...&scope=offline_access
/// grant_type=refresh_token&refresh_token=...
/// ```
///
/// Response format: RFC 6749 Section 5.1 compliant JSON
#[tracing::instrument(
    skip(resources, headers, request),
    fields(
        route = "oauth2_token",
        grant_type = Empty,
        client_id = Empty,
        user_id = Empty,
        tenant_id = Empty,
        app_attest = Empty,
        success = Empty,
    )
)]
pub(crate) async fn handle_oauth2_token(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    request: Result<Form<OAuth2TokenRequest>, FormRejection>,
) -> Result<Response, AppError> {
    if sent_by_another_site(
        &headers,
        &resources
            .config
            .oauth2_server
            .first_party_redirects
            .web_origins,
    ) {
        warn!("OAuth2 token request refused: another site's page sent it");
        return Ok(oauth2_error(
            "invalid_request",
            "This endpoint does not answer a request another site's page makes.",
        ));
    }
    // RFC 6749 §5.2: a malformed or missing-parameter token request must be
    // answered with an `invalid_request` JSON error, not the framework's bare
    // 422 text body (which also leaks internal field names like `username`).
    let Form(request) = match request {
        Ok(form) => form,
        Err(rejection) => {
            debug!(%rejection, "OAuth2 token request rejected: malformed form body");
            return Ok(oauth2_error(
                "invalid_request",
                "The request is missing a required parameter or is otherwise malformed. \
                 Expected form fields: grant_type, then client_id, code, redirect_uri \
                 and code_verifier, or refresh_token.",
            ));
        }
    };
    Span::current().record("grant_type", field::display(&request.grant_type));
    if let Some(client_id) = request.client_id.as_deref() {
        Span::current().record("client_id", field::display(&client_id));
    }

    let auth_service = AuthService::new(
        resources.auth_manager.clone(),
        resources.jwks_manager.clone(),
        resources.config.clone(),
        resources.data.clone(),
    )
    .with_signup_safeguards(resources.signup_safeguards());

    // Each grant resolves to the login-shaped response plus the refresh token
    // the client walks away with, or to the service error the tail maps to
    // an RFC 6749 §5.2 error body.
    let outcome = match request.grant_type.as_str() {
        "authorization_code" => {
            let (Some(client_id), Some(code), Some(redirect_uri)) = (
                request.client_id.as_deref(),
                request.code.as_deref(),
                request.redirect_uri.as_deref(),
            ) else {
                return Ok(oauth2_error(
                    "invalid_request",
                    "The authorization_code grant needs client_id, code, redirect_uri and \
                     code_verifier.",
                ));
            };
            let attested = match check_device_evidence(&resources, &request, client_id, code).await
            {
                Ok(attested) => attested,
                Err(refusal) => return Ok(refused_evidence(&refusal)),
            };
            let redeemed = match authorization_server(&resources)
                .redeem_first_party_code(
                    client_id,
                    code,
                    redirect_uri,
                    request.code_verifier.as_deref(),
                )
                .await
            {
                Ok(redeemed) => redeemed,
                Err(refusal) => return Ok(refused_code(&refusal)),
            };
            if let Some(verified) = attested {
                // The code is spent by now, so a refusal here would cost the
                // athlete the whole sign-in. Attestation is observe-only
                // (feature-phases.yaml `mobile-attestation-enforcement`): a
                // record that fails is logged and the sign-in goes on, the
                // span reading `unrecorded`.
                if let Err(refusal) = record_evidence(
                    resources.repos.app_attest_keys.as_ref(),
                    verified,
                    Timestamp::now(),
                )
                .await
                {
                    warn!(
                        error = %refusal.error,
                        "App Attest evidence verified but not recorded; signing in (observe mode)"
                    );
                    Span::current().record("app_attest", "unrecorded");
                }
            }
            // A refresh token only for the client that asked for one. The
            // web app never does: its session is the cookie, and a token it
            // would discard is a live credential in a table. Its family is
            // named before the session is minted, so the session's JWT
            // carries it (carnet#1857).
            let session_family = requests_offline_access(request.scope.as_deref())
                .then(|| Uuid::new_v4().to_string());
            match auth_service
                .sign_in_with_code(
                    redeemed.user_id,
                    &redeemed.tenant_id,
                    &redeemed.client_id,
                    session_family.as_deref(),
                )
                .await
            {
                Err(e) => Err(e),
                Ok(response) => {
                    record_signed_in_user(&response);
                    // A refresh token that cannot be stored fails the grant
                    // with the same RFC 6749 body as every other failure.
                    match session_family {
                        Some(family_id) => auth_service
                            .issue_refresh_token(
                                redeemed.user_id,
                                response.user.tenant_id.clone(),
                                redeemed.client_id,
                                family_id,
                            )
                            .await
                            .map(|token| (response, Some(SecretString::from(token)))),
                        None => Ok((response, None)),
                    }
                }
            }
        }
        "refresh_token" => {
            let Some(presented) = request.refresh_token else {
                return Ok(oauth2_error(
                    "invalid_request",
                    "The refresh_token grant needs refresh_token.",
                ));
            };
            auth_service
                .refresh_session(presented.expose_secret())
                .await
                .map(|session| (session.login, Some(session.refresh_token)))
        }
        other => {
            return Ok(oauth2_error(
                "unsupported_grant_type",
                &format!(
                    "Grant type '{other}' is not supported. Use 'authorization_code' or \
                     'refresh_token'."
                ),
            ));
        }
    };

    match outcome {
        Ok((response, refresh_token)) => {
            issue_tokens(&resources, response, refresh_token, request.scope)
        }
        Err(e) => Ok(grant_error_response(e)),
    }
}

/// Whether another site's page made this request: one that is not the web app
/// or this server on one of `own_origins`.
///
/// The endpoint takes a form and answers with the session cookie, so without
/// this a page elsewhere could sign a browser in to an account its holder never
/// chose. `Sec-Fetch-Site` is the browser's own word, which no page can set. A
/// browser too old to send it still names the page in `Origin`, as `null` when
/// it will not say which; an app or a tool sends neither.
fn sent_by_another_site(headers: &HeaderMap, own_origins: &[String]) -> bool {
    let origin = headers.get(header::ORIGIN);
    let from_elsewhere = headers
        .get(SEC_FETCH_SITE)
        .map_or_else(|| origin.is_some(), |site| site == CROSS_SITE);
    let is_own = origin.is_some_and(|origin| {
        own_origins
            .iter()
            .any(|own| origin == own.trim_end_matches('/'))
    });
    from_elsewhere && !is_own
}

/// Whether a sign-in asked for a refresh token.
fn requests_offline_access(scope: Option<&str>) -> bool {
    scope.is_some_and(|scope| {
        scope
            .split_ascii_whitespace()
            .any(|part| part == OFFLINE_ACCESS_SCOPE)
    })
}

/// Turn a login-shaped response into the RFC 6749 §5.1 token response, with
/// the CSRF token and cookies a web client needs. The code and refresh
/// grants both end here, so a session minted either way looks the same.
fn issue_tokens(
    resources: &AuthRoutesContext,
    response: LoginResponse,
    refresh_token: Option<SecretString>,
    scope: Option<String>,
) -> Result<Response, AppError> {
    let jwt_token = response
        .jwt_token
        .ok_or_else(|| AppError::internal("JWT token missing from login response"))?;

    // Parse expiration to calculate expires_in
    let expires_at = Timestamp::parse_from_rfc3339(&response.expires_at)
        .unwrap_or_else(|_| Timestamp::now() + Elapsed::hours(24));
    let expires_in = (expires_at - Timestamp::now()).num_seconds();

    // Generate CSRF token for web clients (stateless HMAC — no server storage)
    let user_id = Uuid::parse_str(&response.user.user_id)
        .map_err(|e| AppError::internal(format!("Invalid user ID format: {e}")))?;
    let csrf_token = resources
        .csrf_manager
        .generate_token(user_id)
        .map_err(|e| AppError::internal(format!("Failed to generate CSRF token: {e}")))?;

    // Build response with secure cookies for web clients
    let mut headers = HeaderMap::new();
    set_auth_cookie(&mut headers, jwt_token.expose_secret(), 24 * 60 * 60);
    set_csrf_cookie(&mut headers, &csrf_token, 24 * 60 * 60);

    let oauth2_response = OAuth2TokenResponse {
        access_token: jwt_token,
        token_type: "Bearer".to_owned(),
        expires_in,
        refresh_token,
        scope,
        // Pierre extensions for frontend compatibility
        user: Some(response.user),
        csrf_token: Some(SecretString::from(csrf_token)),
    };

    Span::current().record("success", true);
    Ok((StatusCode::OK, headers, Json(oauth2_response)).into_response())
}

/// The authorization server that issued the code, serving this deployment's
/// first-party redirects.
pub(crate) fn authorization_server(resources: &AuthRoutesContext) -> OAuth2AuthorizationServer {
    let repos = &resources.repos;
    OAuth2AuthorizationServer::from_config(
        &resources.config.oauth2_server,
        OAuth2Repositories::from_registry(repos),
        resources.auth_manager.clone(),
        resources.jwks_manager.clone(),
        resources.config.auth.refresh_token_expiry_days,
    )
}

/// Verify the App Attest evidence a code exchange carried, before the code
/// is redeemed (carnet#810).
///
/// Only Dravr's iOS app attests, so evidence from any other client is a
/// malformed request. Verified evidence comes back to be recorded once the
/// code is redeemed. A refusal here leaves the code unspent, so the app can
/// retry with fresh evidence. Recording the key once the code is redeemed
/// never refuses the exchange: while attestation is observe-only, a record
/// that fails is logged as `app_attest=unrecorded` and the session issued.
/// The span records which kind of evidence the mobile sign-in carried,
/// `absent` included: absence is accepted until
/// enforcement is switched on, and the span is where its share is read.
async fn check_device_evidence(
    resources: &AuthRoutesContext,
    request: &OAuth2TokenRequest,
    client_id: &str,
    code: &str,
) -> Result<Option<VerifiedEvidence>, OAuth2Error> {
    let evidence = AppAttestEvidence::from_request(
        request.app_attest_key_id.as_deref(),
        request.app_attest_attestation.as_deref(),
        request.app_attest_assertion.as_deref(),
    )
    .inspect_err(|_| {
        if client_id == MOBILE_CLIENT_ID {
            Span::current().record("app_attest", "refused");
        }
    })?;
    if client_id != MOBILE_CLIENT_ID {
        return match evidence {
            None => Ok(None),
            Some(_) => Err(OAuth2Error::invalid_request(
                "Device attestation evidence is accepted from dravr-mobile only.",
            )),
        };
    }
    match evidence {
        None => {
            Span::current().record("app_attest", "absent");
            Ok(None)
        }
        Some(evidence) => check_app_attest_evidence(resources, &evidence, code)
            .await
            .map(Some),
    }
}

/// Verify the iOS app's App Attest evidence over `code`, recording its kind
/// on the span.
async fn check_app_attest_evidence(
    resources: &AuthRoutesContext,
    evidence: &AppAttestEvidence,
    code: &str,
) -> Result<VerifiedEvidence, OAuth2Error> {
    let verified = verify_evidence(
        resources.repos.app_attest_keys.as_ref(),
        evidence,
        code,
        MOBILE_APP_ATTEST_APP_ID,
        Timestamp::now(),
    )
    .await
    .inspect_err(|_| {
        Span::current().record("app_attest", "refused");
    })?;
    Span::current().record("app_attest", verified.kind());
    Ok(verified)
}

/// The answer to device attestation evidence that was refused or malformed:
/// the error's own status, so `invalid_client` is a 400. RFC 6749 §5.2 asks for
/// a 401 only when the client authenticated through the `Authorization`
/// header, which evidence never travels in, and the apps read any 401 as a
/// session that lapsed — clearing it and announcing a sign-out in the middle
/// of a sign-in.
fn refused_evidence(refusal: &OAuth2Error) -> Response {
    let body = OAuth2ErrorResponse {
        error: refusal.error.clone(),
        error_description: refusal.error_description.clone(),
        reason: None,
    };
    (refusal.http_status(), Json(body)).into_response()
}

/// The RFC 6749 §5.2 answer to a code the authorization server refused:
/// 401 for `invalid_client`, 500 for its own fault, 400 otherwise.
fn refused_code(refusal: &OAuth2Error) -> Response {
    let status = match refusal.error.as_str() {
        "invalid_client" => StatusCode::UNAUTHORIZED,
        "server_error" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    };
    let body = OAuth2ErrorResponse {
        error: refusal.error.clone(),
        error_description: refusal.error_description.clone(),
        reason: None,
    };
    (status, Json(body)).into_response()
}

/// Record the account a completed sign-in opened on the request span.
///
/// The `user.login` notify event itself is raised by
/// [`AuthService::sign_in_with_code`], which also carries the user and tenant
/// on the event; the span keeps them for the request's own log lines.
fn record_signed_in_user(response: &LoginResponse) {
    // tenant_id is optional on UserInfo; only record when present so the
    // span shows an empty field rather than a literal "None".
    record_identity(&response.user.user_id, response.user.tenant_id.as_deref());
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    /// Whether a request saying `site` and `origin` counts as another site's.
    fn refused(site: Option<&'static str>, origin: Option<&'static str>) -> bool {
        let mut headers = HeaderMap::new();
        if let Some(site) = site {
            headers.insert(SEC_FETCH_SITE, HeaderValue::from_static(site));
        }
        if let Some(origin) = origin {
            headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
        }
        sent_by_another_site(
            &headers,
            &[
                "https://app.dravr.test".to_owned(),
                "https://api.dravr.test/".to_owned(),
            ],
        )
    }

    #[test]
    fn a_browser_that_names_no_site_is_judged_by_its_origin() {
        for foreign in [
            "https://elsewhere.example",
            "https://app.dravr.test.elsewhere.example",
            "http://app.dravr.test",
            "null",
        ] {
            assert!(refused(None, Some(foreign)), "bug: {foreign} is admitted");
        }
        for own in ["https://app.dravr.test", "https://api.dravr.test"] {
            assert!(!refused(None, Some(own)), "bug: {own} is refused");
        }
    }

    #[test]
    fn an_app_or_a_tool_names_neither_and_is_admitted() {
        assert!(!refused(None, None), "bug: a native client is locked out");
    }

    #[test]
    fn a_browser_that_names_a_site_is_taken_at_its_word() {
        for unnamed in [None, Some("null")] {
            assert!(
                refused(Some("cross-site"), unnamed),
                "bug: another site's page is admitted with the origin {unnamed:?}"
            );
        }
        for site in ["cross-site", "same-origin"] {
            assert!(
                !refused(Some(site), Some("https://app.dravr.test")),
                "bug: the web app is refused when the browser says {site}"
            );
        }
    }
}

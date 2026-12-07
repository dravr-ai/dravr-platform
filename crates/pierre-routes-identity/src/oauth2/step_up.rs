// ABOUTME: The step-up approval of a one-off T2 question: a fresh sign-in on Dravr's own page, then a child grant
// ABOUTME: The child sits under the client's live grant, never edits it, and records owner_verified and its Host Profile basis
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Step-up (carnet#1544 slice 4b, owl PDPP §6.1, §7.6)
//!
//! A request whose details name a step-up preset (`one_off_question`) is
//! approved only by an athlete who signed in on Dravr's own hosted page
//! (`/oauth2/login`, password or Google verified by Dravr) at most
//! [`STEP_UP_MAX_AGE_SECS`] before they approve: the sign-in token's
//! `auth_time` says when. A password sign-in records the moment the form
//! checked the credential; a Google sign-in records the `auth_time` Google's
//! ID token names (asked for on a fresh-sign-in request), never the callback's
//! time, and is refused at the callback without one in the window: a Google
//! session of any age must not pass for a fresh sign-in. The web app's
//! session cookie never satisfies it,
//! and neither does a sign-in older than that: the authorize step sends the
//! athlete to sign in again, and the consent submission refuses.
//!
//! The approval records a **child** of the client's live parent grant
//! ([`ChildGrant`]): the most recent live, non-child read grant the athlete
//! gave the client in the tenant, whatever its scope, never an agent-write
//! profile grant. None: refused, "step-up
//! needs a live grant"; a plain parent, which no ceiling governs, and a
//! request asking a scope the parent does not hold are refused too. The
//! code is minted naming the parent, so the client's token keeps the
//! parent's reach plus the child's.
//!
//! The Host Profile basis ([`step_up_basis`]) is the client's metadata
//! declaration (`mcp_host_profile`, `declared_cimd`) or, for a client
//! registered by DCR with no metadata document, its own T2 claim `/mcp` saw
//! on the call that asked for the step-up (`declared_request`, JF
//! 2026-11-26); a client with neither is refused. The per-request claim is
//! checked on every call besides (the stricter carrier wins), and the
//! athlete's `sensitive_t2` switch at every read. T3 never opens.

use std::collections::HashMap;

use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Redirect, Response};
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_auth::oauth2_server::authorization_details::{
    parse_authorization_details, ResolvedDetails,
};
use pierre_auth::oauth2_server::endpoints::CheckedAuthorization;
use pierre_auth::oauth2_server::host_profile::step_up_basis;
use pierre_auth::oauth2_server::models::{AuthorizeRequest, OAuth2Error};
use pierre_auth::oauth2_server::step_up_scope;
use pierre_auth::security::cookies::auth_cookie_name_on;
use pierre_contremaitre::consent_strings::KEY_SIGN_IN_STEP_UP_REASON;
use pierre_core::errors::AppError;
use pierre_core::models::{
    ChildGrant, GrantApproval, HostProfileBasis, HostProfileClaim, OAuthClientGrant, StepUpTerms,
    OWNER_VERIFIED_ACR, STEP_UP_MAX_AGE_SECS,
};
use tracing::{error, info, warn};
use uuid::Uuid;

use super::consent_copy::{client_label, client_span};
use super::consent_text::ConsentText;
use super::session::SignInCookie;
use super::{OAuth2Context, OAuth2Routes};

/// The hosted sign-in's query parameter marking a sign-in a step-up sent the
/// athlete to, so the page says why it asks ([`OAuth2Routes::step_up_sign_in_reason`]).
/// It only asks the page to look: the page says so only for a request it
/// resolves to a step-up itself.
pub(super) const STEP_UP_SIGN_IN_PARAM: &str = "step_up";

/// `login_url`, the hosted sign-in for a pending request, marked as a sign-in
/// a step-up asks for when `checked` is one.
pub(super) fn mark_step_up_sign_in(login_url: &mut String, checked: &CheckedAuthorization) {
    if asks_step_up(checked.details.as_ref()) {
        login_url.push('&');
        login_url.push_str(STEP_UP_SIGN_IN_PARAM);
        login_url.push_str("=1");
    }
}

/// The refusal of a step-up whose client holds no live grant to step up.
pub(super) const STEP_UP_NEEDS_A_GRANT: &str = "step-up needs a live grant";

/// The refusal of a step-up under a plain grant, which no ceiling governs.
const STEP_UP_NEEDS_A_PRESET: &str =
    "step-up needs a live grant to a preset such as training_coach; connect again choosing one";

/// The refusal of a step-up asking a scope the live grant does not hold.
const STEP_UP_WIDER_SCOPE: &str = "a step-up asks for no scope beyond the live grant's";

/// The refusal of a step-up whose host declares no Host Profile T2: neither
/// in a metadata document nor, lately, on its own requests.
const HOST_PROFILE_MISSING: &str =
    "this application declares no Host Profile T2, so it is never given health records";

/// The refusal of a step-up approved without a fresh sign-in on Dravr's page.
pub(super) const STEP_UP_SIGN_IN_STALE: &str =
    "approving health records needs a sign-in on Dravr within the last five minutes";

/// The hosts Dravr has assessed for Host Profile T2 (owl §6.2, `assessed`).
///
/// Each is a client id and the tier it was assessed at. None is listed:
/// who assesses a host and signs its entry is JF's open question
/// (carnet#1544), and until an entry is listed every step-up stands on the
/// host's own declaration (`declared_cimd` or `declared_request`).
const ASSESSED_HOSTS: &[(&str, &str)] = &[];

/// The Host Profile a step-up of `client_id` stands on at `now`, and its
/// tier: Dravr's assessment when `assessed` lists the client at T2, else the
/// T2 its metadata document `declared`, else, for a client with no metadata
/// document, its own per-request `claim` ([`step_up_basis`]); `None` when
/// none reaches T2.
fn host_basis(
    assessed: &[(&str, &str)],
    client_id: &str,
    declared: Option<&str>,
    claim: Option<&HostProfileClaim>,
    now: Timestamp,
) -> Option<(HostProfileBasis, String)> {
    let t2 = |tier: &str| tier.eq_ignore_ascii_case("T2");
    if let Some((_, tier)) = assessed
        .iter()
        .find(|(listed, tier)| *listed == client_id && t2(tier))
    {
        return Some((HostProfileBasis::Assessed, tier.to_ascii_uppercase()));
    }
    step_up_basis(client_id, declared, claim, now)
}

/// Whether `details` ask for a step-up: a one-off question.
pub(super) fn asks_step_up(details: Option<&ResolvedDetails>) -> bool {
    details.is_some_and(|details| details.preset().requires_step_up())
}

/// Whether approving `checked` needs a sign-in on Dravr's hosted page at most
/// [`STEP_UP_MAX_AGE_SECS`] old.
///
/// A step-up, and every agent-write grant under either binding (the 2026-11-26 directive, owl
/// PDPP §4.5).
pub(super) fn asks_fresh_sign_in(checked: &CheckedAuthorization) -> bool {
    asks_step_up(checked.details.as_ref()) || checked.agent_write.is_some()
}

/// Whether a sign-in at `auth_time` is inside the step-up window at `now`.
///
/// Both are Unix seconds. The sign-in is not in the future and at most
/// [`STEP_UP_MAX_AGE_SECS`] old; the age saturates, so no signed value
/// overflows into the window.
pub(super) fn within_step_up_window(auth_time: i64, now: i64) -> bool {
    (0..=STEP_UP_MAX_AGE_SECS).contains(&now.saturating_sub(auth_time))
}

/// A step-up approval to record.
pub(super) struct StepUpApproval<'req> {
    /// The client approved
    pub(super) client_id: &'req str,
    /// The scope the code carries: never wider than the parent's
    pub(super) scope: &'req str,
    /// The one-off details approved: the request's, narrowed to the
    /// streams the athlete left ticked
    pub(super) details: ResolvedDetails,
    /// The review digest the approval was given under
    pub(super) review_digest: String,
    /// The language of the consent text it was given under
    pub(super) consent_locale: String,
    /// The athlete's zone, which the window is frozen in
    pub(super) zone: Zone,
}

impl OAuth2Routes {
    /// When the athlete signed in on Dravr's hosted page, if the sign-in
    /// cookie is the authorization server's own and that sign-in is at most
    /// [`STEP_UP_MAX_AGE_SECS`] old at `now`; `None` otherwise (the web
    /// app's cookie, a refreshed session, a sign-in too old).
    pub(super) async fn fresh_sign_in(
        headers: &HeaderMap,
        context: &OAuth2Context,
        now: Timestamp,
    ) -> Option<Timestamp> {
        let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
        let (cookie, token) = Self::extract_session_token(
            cookies,
            &Self::session_cookie_name(context),
            &auth_cookie_name_on(Self::cookies_secure(context)),
        )?;
        if cookie != SignInCookie::AuthorizationServer {
            return None;
        }
        let claims = Self::sign_in_claims(cookie, &token, context).await.ok()?;
        let auth_time = claims.auth_time?;
        if !within_step_up_window(auth_time, now.epoch_seconds()) {
            return None;
        }
        Timestamp::from_epoch_seconds(auth_time).ok()
    }

    /// The redirect to the hosted sign-in a step-up request needs while the
    /// browser holds no sign-in on this page at most
    /// [`STEP_UP_MAX_AGE_SECS`] old; `None` for any other request, or once
    /// it does.
    pub(super) async fn step_up_sign_in(
        context: &OAuth2Context,
        checked: &CheckedAuthorization,
        request: &AuthorizeRequest,
        headers: &HeaderMap,
    ) -> Option<Response> {
        if !asks_fresh_sign_in(checked)
            || Self::fresh_sign_in(headers, context, Timestamp::now())
                .await
                .is_some()
        {
            return None;
        }
        info!("Step-up authorization without a fresh sign-in, redirecting to login");
        let mut login_url = Self::build_login_url_with_oauth_params(request);
        mark_step_up_sign_in(&mut login_url, checked);
        Some(Redirect::to(&login_url).into_response())
    }

    /// What the hosted sign-in says above its form for `params`, in
    /// `locale`: that the app asked for sensitive health data, so the athlete
    /// signs in again to confirm it is them. Markup, the app's name escaped.
    ///
    /// Only for a page marked as a step-up's sign-in
    /// ([`STEP_UP_SIGN_IN_PARAM`]) whose request names a step-up preset, for
    /// a client Dravr has stored (a step-up needs a live grant, so its client
    /// always is): the mark alone names no app and claims nothing. Read from
    /// stored data only, so a page anyone can open with the mark never makes
    /// the server fetch a client's metadata. `None` otherwise, and while the
    /// catalogue does not word the line.
    pub(super) async fn step_up_sign_in_reason(
        context: &OAuth2Context,
        params: &HashMap<String, String>,
        locale: &str,
    ) -> Option<String> {
        params.get(STEP_UP_SIGN_IN_PARAM)?;
        let text = ConsentText::new(&context.strings, locale);
        if text.line(KEY_SIGN_IN_STEP_UP_REASON).is_empty() {
            return None;
        }
        let resolved = Self::resolve_authorize_params(context, params.clone())
            .await
            .ok()?;
        let request = Self::parse_authorize_request(&resolved.params).ok()?;
        // Asked by its own details, or by the scope `/mcp`'s challenge names
        // (`pdpp:preset:one_off_question pdpp:stream:<name>`), which carries
        // none. Only a read asks for a step-up: an agent-write detail alone,
        // or a `health:write:` scope, never does.
        let reads_step_up = match request.authorization_details.as_deref() {
            Some(raw) => parse_authorization_details(raw)
                .ok()?
                .data_access
                .is_some_and(|read| read.preset().requires_step_up()),
            None => step_up_scope::split(request.scope.as_deref())
                .ok()
                .flatten()
                .is_some_and(|asked| !asked.streams.is_empty()),
        };
        if !reads_step_up {
            warn!(
                client_id = %request.client_id,
                "sign-in marked as a step-up's for a request that is not one"
            );
            return None;
        }
        let client = context
            .oauth2_server
            .get_client(&request.client_id)
            .await
            .ok()
            .flatten()?;
        let client = client_span(client_label(
            client.client_name.as_deref(),
            &request.client_id,
        ));
        Some(text.html(KEY_SIGN_IN_STEP_UP_REASON, &[&client]))
    }

    /// Record `approval` as a child of the client's live grant for
    /// `user_id` in `tenant_id`, the athlete having signed in on the hosted
    /// page at `auth_time` ([`Self::fresh_sign_in`]). Returns the
    /// **parent's** id, the grant the code and its tokens name.
    ///
    /// # Errors
    /// `access_denied` when the sign-in is not fresh, the client holds no
    /// live grant, or declares no Host Profile T2; `server_error` when the
    /// grant cannot be read or written.
    pub(super) async fn record_step_up(
        context: &OAuth2Context,
        approval: StepUpApproval<'_>,
        auth_time: Timestamp,
        user_id: Uuid,
        tenant_id: &str,
    ) -> Result<String, OAuth2Error> {
        let StepUpApproval {
            client_id,
            scope,
            details,
            review_digest,
            consent_locale,
            zone,
        } = approval;
        let now = Timestamp::now();
        if now.epoch_seconds() - auth_time.epoch_seconds() > STEP_UP_MAX_AGE_SECS {
            return Err(OAuth2Error::access_denied(STEP_UP_SIGN_IN_STALE));
        }
        let failed = |e: AppError| {
            error!(user_id = %user_id, client_id, error = %e, "Failed to record a step-up grant");
            OAuth2Error::server_error(super::consent::CONSENT_NOT_RECORDED)
        };
        let user = user_id.to_string();
        // Never an agent-write profile grant: it reads nothing to step up.
        let parent = Self::authorization_server(context)
            .live_read_parent(&user, tenant_id, client_id, now)
            .await
            .map_err(failed)?
            .ok_or_else(|| OAuth2Error::access_denied(STEP_UP_NEEDS_A_GRANT))?;
        // A plain grant runs under no ceiling, so a child of it would open
        // nothing: a step-up stands on a preset grant.
        if parent.authorization_details.is_none() {
            return Err(OAuth2Error::access_denied(STEP_UP_NEEDS_A_PRESET));
        }
        // The code carries the request's scope, and its tokens name the
        // parent: a step-up never widens the parent's scope.
        let held: Vec<&str> = parent.scope.split_whitespace().collect();
        if !scope.split_whitespace().all(|asked| held.contains(&asked)) {
            return Err(OAuth2Error::access_denied(STEP_UP_WIDER_SCOPE));
        }
        let declared = context
            .oauth2_server
            .client_host_profile(client_id)
            .await
            .map_err(failed)?;
        let claim = context
            .host_profile_claims
            .host_profile_claim(tenant_id, &user, &parent.id)
            .await
            .map_err(failed)?;
        let (host_basis, host_tier) = host_basis(
            ASSESSED_HOSTS,
            client_id,
            declared.as_deref(),
            claim.as_ref(),
            now,
        )
        .ok_or_else(|| {
            warn!(
                client_id,
                "step-up refused: the client declares no Host Profile T2"
            );
            OAuth2Error::access_denied(HOST_PROFILE_MISSING)
        })?;
        let (frozen, expires_at) = details.freeze(now, &zone).map_err(failed)?;
        let child = ChildGrant {
            grant: OAuthClientGrant {
                id: Uuid::new_v4().to_string(),
                user_id: user.clone(),
                tenant_id: tenant_id.to_owned(),
                client_id: client_id.to_owned(),
                scope: step_up_scope::child_grant_scope(&parent.scope),
                granted_at: now,
                revoked_at: None,
                consent_version: Some(review_digest),
                consent_locale: Some(consent_locale),
                authorization_details: Some(frozen.to_document().map_err(failed)?),
                expires_at: Some(expires_at),
            },
            terms: StepUpTerms {
                parent_grant_id: parent.id.clone(),
                auth_time,
                // LIMITATION(registre#1849): `acr` OWNER_VERIFIED_ACR is recorded for a password or Google sign-in, not a passkey.
                acr: OWNER_VERIFIED_ACR.to_owned(),
                host_profile_basis: host_basis,
                host_profile_tier: host_tier,
            },
        };
        let stored = context
            .oauth2_server
            .store_child_grant(&child, &GrantApproval::by_user())
            .await
            .map_err(failed)?
            .ok_or_else(|| OAuth2Error::access_denied(STEP_UP_NEEDS_A_GRANT))?;
        // The token about to be minted reads the parent's standing: drop the
        // cached one so the child is in it.
        context
            .accounts
            .grant_standings()
            .forget(user_id, tenant_id, client_id)
            .await;
        info!(user_id = %user_id, client_id, child_grant_id = %stored, parent_grant_id = %parent.id, "Step-up grant recorded");
        Ok(parent.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_auth::oauth2_server::authorization_details::{preset_defaults, Preset};

    #[test]
    fn an_assessment_outranks_the_declaration_and_nothing_below_t2_stands() {
        let now = Timestamp::now();
        let declared_t2 = r#"{"tier_max":"t2","version":1}"#;
        let declared_t1 = r#"{"tier_max":"T1","version":1}"#;
        let assessed = [("https://assessed.example/cimd", "T2")];
        let basis = |assessed: &[(&str, &str)], client: &str, declared, claim| {
            host_basis(assessed, client, declared, claim, now)
        };
        assert_eq!(
            basis(
                &assessed,
                "https://assessed.example/cimd",
                Some(declared_t1),
                None
            ),
            Some((HostProfileBasis::Assessed, "T2".to_owned())),
            "bug: an assessed host"
        );
        assert_eq!(
            basis(
                &assessed,
                "https://other.example/cimd",
                Some(declared_t2),
                None
            ),
            Some((HostProfileBasis::DeclaredCimd, "T2".to_owned())),
            "bug: a declared host"
        );
        assert_eq!(
            basis(
                &assessed,
                "https://other.example/cimd",
                Some(declared_t1),
                None
            ),
            None,
            "bug: a T1 host stood for a step-up"
        );
        assert_eq!(
            basis(ASSESSED_HOSTS, "https://other.example/cimd", None, None),
            None,
            "bug: a host declaring nothing stood for a step-up"
        );
        let claimed = HostProfileClaim {
            client_grant_id: "parent".to_owned(),
            tier_max: "T2".to_owned(),
            seen_at: now,
        };
        assert_eq!(
            basis(ASSESSED_HOSTS, "dcr-client", None, Some(&claimed)),
            Some((HostProfileBasis::DeclaredRequest, "T2".to_owned())),
            "bug: a DCR client's own T2 claim did not stand"
        );
    }

    #[test]
    fn the_step_up_window_holds_at_its_edges_and_at_extreme_values() {
        const NOW: i64 = 1_800_000_000;
        assert!(within_step_up_window(NOW, NOW));
        assert!(within_step_up_window(NOW - STEP_UP_MAX_AGE_SECS, NOW));
        assert!(!within_step_up_window(NOW - STEP_UP_MAX_AGE_SECS - 1, NOW));
        assert!(
            !within_step_up_window(NOW + 1, NOW),
            "bug: a sign-in in the future passed"
        );
        // `now - auth_time` overflows for these: it panicked under
        // overflow checks and wrapped into the window in release.
        assert!(
            !within_step_up_window(i64::MIN, NOW),
            "bug: a sign-in at i64::MIN passed"
        );
        assert!(
            !within_step_up_window(i64::MAX, -NOW),
            "bug: a sign-in at i64::MAX passed"
        );
    }

    #[test]
    fn every_agent_write_approval_asks_a_fresh_sign_in() {
        use pierre_auth::oauth2_server::authorization_details::{ResolvedAgentWrite, Stream};
        let mcp = "https://mcp.example.test/mcp";
        let mut checked = CheckedAuthorization {
            scope: "fitness:read".to_owned(),
            resource: Some(mcp.to_owned()),
            client_name: None,
            consent_every_time: false,
            unstored_client: None,
            client_host_profile: None,
            admin_grantable: false,
            details: Some(preset_defaults(Preset::TrainingCoach, mcp)),
            agent_write: None,
            preset_source: Some(mcp.to_owned()),
        };
        assert!(
            !asks_fresh_sign_in(&checked),
            "bug: a T1 preset asked a sign-in"
        );
        checked.agent_write =
            Some(ResolvedAgentWrite::for_write_scope(&[Stream::Sleep], None).unwrap());
        assert!(
            asks_fresh_sign_in(&checked),
            "bug: a combined write asked none"
        );
        checked.details = None;
        assert!(
            asks_fresh_sign_in(&checked),
            "bug: a write alone asked none"
        );
    }

    #[test]
    fn only_a_one_off_question_asks_step_up() {
        let mcp = "https://mcp.example.test/mcp";
        assert!(
            !asks_step_up(Some(&preset_defaults(Preset::TrainingCoach, mcp))),
            "bug: a T1 preset asked step-up"
        );
        assert!(
            asks_step_up(Some(&preset_defaults(Preset::OneOffQuestion, mcp))),
            "bug: a one-off question did not ask step-up"
        );
        assert!(!asks_step_up(None), "bug: a plain grant asked step-up");
    }
}

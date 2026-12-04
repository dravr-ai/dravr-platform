// ABOUTME: Integration tests for the hosted connect picker routes (page, oauth-init, success)
// ABOUTME: Pins connect-token gating, picker render, the Strava-OAuth connected merge, and the channel each page names
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::sync::Arc;

use dravr_canot::channels::descriptor_for;
use dravr_tronc::dates::{Elapsed, Timestamp};
use helpers::axum_test::AxumTestRequest;
use helpers::hosted_signin::embedded_page_token;
use pierre_auth::connect_order::{set_connect_order, ConnectOrder};
use pierre_config::environment::ServerConfig;
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::constants::oauth::providers::provider_terms_version;
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::messaging::{channel_label, ChannelType};
use pierre_core::models::{ActivityBuilder, ConnectionType, SportType, TenantId, UserOAuthToken};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::provider_link_token::{
    mint_connect_link_token, mint_link_token, MintProviderLinkTokenArgs, HOSTED_SIGNIN_PATH,
};
use pierre_routes_auth::AuthRoutes;
use pierre_services::provider_notice::grant_consent;
use uuid::Uuid;

/// Where the hosted sign-in lands once the account is connected: a wire path
/// the sign-in page's script navigates to.
const HOSTED_SIGNIN_SUCCESS_PATH: &str = "/providers/signin/success";

/// The backend TrainingPeaks' exposure notice guards.
const TP_NOTICE_BACKEND: &str = "sciotte_trainingpeaks";

/// TrainingPeaks' current exposure-notice version.
fn tp_terms_version() -> &'static str {
    provider_terms_version(TP_NOTICE_BACKEND).expect("TrainingPeaks carries a notice")
}

async fn test_setup() -> (Arc<ServerContext>, Uuid, TenantId) {
    // The hosted login's own pages are under test, not the move to Garmin's
    // OAuth, so no Garmin seat is offered (carnet#1454).
    setup_with(common::test_server_config_usr_pwd_garmin()).await
}

/// [`test_setup`] over `config`.
async fn setup_with(config: ServerConfig) -> (Arc<ServerContext>, Uuid, TenantId) {
    let resources = common::create_test_server_resources_with_config(config)
        .await
        .unwrap();
    let (user_id, _) = common::create_test_user(&resources.agent.database)
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .expect("list tenants")
        .first()
        .expect("user has a tenant")
        .id;
    // These tests pin the pages against their English text; an athlete's own
    // language is `connect_hosted_locale_test`'s subject.
    resources
        .common
        .repos
        .users
        .update_locale(user_id, "en")
        .await
        .expect("store the athlete's locale");
    (resources, user_id, tenant_id)
}

/// Arm the `provider_exposure_notice` flag for `user_id`, as an admin
/// onboarding the athlete does; it is off by default.
async fn arm_notice(resources: &Arc<ServerContext>, user_id: Uuid) {
    resources
        .common
        .repos
        .feature_flags
        .set_user_override(user_id, FeatureKey::ProviderExposureNotice, true, None)
        .await
        .expect("arm the exposure notice flag");
}

fn connect_token(resources: &Arc<ServerContext>, user_id: Uuid, tenant_id: TenantId) -> String {
    mint_connect_link_token(
        user_id,
        tenant_id.as_uuid(),
        "telegram",
        None,
        &resources.auth.admin_jwt_secret,
    )
    .expect("mint connect token")
}

/// `compute_providers_status` reads connected state from `provider_connections`
/// (the single source of truth), so the merge test registers a real connection
/// row rather than seeding a bare oauth token.
async fn register_connection(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) {
    resources
        .common
        .repos
        .provider_connections
        .register_connection(user_id, tenant_id, provider, &ConnectionType::OAuth, None)
        .await
        .expect("register test connection");
}

// ============================================================================
// GET /providers/connect — token gating + picker render
// ============================================================================

#[tokio::test]
async fn connect_page_without_token_renders_error_page() {
    let (resources, _, _) = test_setup().await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let resp = AxumTestRequest::get("/providers/connect")
        .header("accept-language", "en")
        .send(app)
        .await;

    assert_eq!(resp.status(), 200, "error page is a friendly 200 HTML page");
    let body = resp.text();
    assert!(
        body.contains("This link is incomplete. Please request a fresh link from your chat."),
        "missing-token copy expected: {body}"
    );
    assert!(
        !body.contains("\"provider\""),
        "no provider cards may render without a token"
    );
    assert!(
        body.contains("@media (prefers-color-scheme: dark)")
            && body.contains(
                r#"<div class="status-icon status-icon-error" aria-hidden="true">!</div>"#
            ),
        "the error page draws with the shared Boreal sheet, in both schemes"
    );
    assert!(!body.contains("{{"), "no placeholder survives the render");
}

#[tokio::test]
async fn connect_page_rejects_garbage_token() {
    let (resources, _, _) = test_setup().await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let resp = AxumTestRequest::get("/providers/connect?token=not-a-jwt")
        .header("accept-language", "en")
        .send_opening_link(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("invalid or has expired"),
        "invalid-token copy expected: {body}"
    );
    assert!(!body.contains("\"provider\""));
}

/// A narrow per-provider token (the Canot-minted `provider:sciotte:login`) must
/// never open the connect picker — only the connect superset scope may.
#[tokio::test]
async fn connect_page_rejects_narrow_sciotte_token() {
    let (resources, user_id, tenant_id) = test_setup().await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let narrow = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant_id.as_uuid(),
            provider: "sciotte",
            target: "strava",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .unwrap();

    let resp = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&narrow)
    ))
    .header("accept-language", "en")
    .send_opening_link(app)
    .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("invalid or has expired"),
        "narrow scope must be rejected: {body}"
    );
    assert!(!body.contains("\"provider\""));
}

#[tokio::test]
async fn connect_page_renders_picker_for_valid_connect_token() {
    let (resources, user_id, tenant_id) = test_setup().await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let token = connect_token(&resources, user_id, tenant_id);
    let resp = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(app)
    .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    // The cards are serialized as JSON into the page; the Strava-path and
    // Garmin-path cards must both be offered, and with no connection seeded
    // nothing may render as already connected.
    assert!(
        body.contains("\"target\":\"strava\""),
        "Strava-path card expected: {body}"
    );
    assert!(
        body.contains("\"target\":\"garmin\""),
        "Garmin-path card expected: {body}"
    );
    assert!(
        !body.contains("\"connected\":true"),
        "no card may show connected without a seeded connection"
    );
    // The credential cards are routed by a kind that names no backend, and
    // the page's own comments and script name none either; only the provider
    // ids (and the shared stylesheet's glyph selectors keyed on them) and the
    // credential API the script calls still carry it.
    assert!(
        body.contains("\"kind\":\"credentials\""),
        "the Garmin-path card opens the credential form: {body}"
    );
    let shown = without_stylesheet(&body)
        .replace("/api/providers/sciotte/", "")
        .replace("\"provider\":\"sciotte", "")
        .replace("provider === 'sciotte'", "");
    assert!(
        !shown.to_lowercase().contains("sciotte"),
        "the picker page names the backend: {shown}"
    );
}

/// Regression: the raw `strava` OAuth row is hidden from the picker, but its
/// connected state must merge into the Strava-path card — an already-connected
/// user must not be offered a needless re-consent (web
/// `ProviderConnectionCards` parity).
#[tokio::test]
async fn connect_page_merges_strava_oauth_connection_into_card() {
    let (resources, user_id, tenant_id) = test_setup().await;
    register_connection(&resources, user_id, tenant_id, oauth_providers::STRAVA).await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let token = connect_token(&resources, user_id, tenant_id);
    let resp = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(app)
    .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("\"connected\":true"),
        "the Strava-path card must show connected when a strava OAuth row exists: {body}"
    );
}

/// carnet#352 kept a row that routing never reads from lighting a card. Since
/// carnet#1155 a `garmin` API row is what every Garmin read of its holder
/// resolves to, so the hosted picker shows the Garmin card connected on it.
#[tokio::test]
async fn connect_page_shows_garmin_connected_on_an_api_row_alone() {
    let (resources, user_id, tenant_id) = test_setup().await;
    register_connection(&resources, user_id, tenant_id, oauth_providers::GARMIN).await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let token = connect_token(&resources, user_id, tenant_id);
    let resp = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(app)
    .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("\"connected\":true"),
        "a garmin API row serves every Garmin read, so the Garmin card must render connected: {body}"
    );
}

/// The other half of the pair: the usr/pwd connection's row serves too, and
/// must read as connected.
#[tokio::test]
async fn connect_page_shows_garmin_connected_on_the_mirror_row() {
    let (resources, user_id, tenant_id) = test_setup().await;
    register_connection(
        &resources,
        user_id,
        tenant_id,
        oauth_providers::SCIOTTE_GARMIN,
    )
    .await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let token = connect_token(&resources, user_id, tenant_id);
    let resp = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(app)
    .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("\"connected\":true"),
        "the sciotte_garmin row is the backend every Garmin fetch uses, so the card must show connected: {body}"
    );
}

// ============================================================================
// GET /api/providers/connect/oauth-init/{provider} — token gating
// ============================================================================

#[tokio::test]
async fn oauth_init_rejects_missing_token() {
    let (resources, _, _) = test_setup().await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let resp = AxumTestRequest::get("/api/providers/connect/oauth-init/strava")
        .send(app)
        .await;

    assert_ne!(resp.status(), 302, "no redirect without a token");
    assert!(
        resp.status() >= 400,
        "missing token must be an auth error, got {}",
        resp.status()
    );
}

#[tokio::test]
async fn oauth_init_rejects_narrow_sciotte_token() {
    let (resources, user_id, tenant_id) = test_setup().await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let narrow = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant_id.as_uuid(),
            provider: "sciotte",
            target: "strava",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .unwrap();

    let resp = AxumTestRequest::get(&format!(
        "/api/providers/connect/oauth-init/strava?token={}",
        urlencoding::encode(&narrow)
    ))
    .send(app)
    .await;

    assert_ne!(resp.status(), 302, "narrow scope must not initiate OAuth");
    assert!(
        resp.status() >= 400,
        "narrow token must be an auth error, got {}",
        resp.status()
    );
}

/// An unknown provider path param must never 302 — the provider registry is
/// the allowlist, and the failure renders the friendly error page.
#[tokio::test]
async fn oauth_init_rejects_unknown_provider() {
    let (resources, user_id, tenant_id) = test_setup().await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let token = connect_token(&resources, user_id, tenant_id);
    let resp = AxumTestRequest::get(&format!(
        "/api/providers/connect/oauth-init/not_a_provider?token={}",
        urlencoding::encode(&token)
    ))
    .send(app)
    .await;

    assert_ne!(resp.status(), 302, "unknown provider must not redirect");
    let body = resp.text();
    assert!(
        body.contains("We couldn&#x27;t start the connection for this provider."),
        "unknown provider renders the error path: {body}"
    );
}

// ============================================================================
// GET /providers/connect/success
// ============================================================================

#[tokio::test]
async fn success_page_renders_with_channel_and_target() {
    let (resources, _, _) = test_setup().await;
    let app = AuthRoutes::routes(resources.auth_routes_context());

    let resp = AxumTestRequest::get("/providers/connect/success?channel=telegram&target=strava")
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.to_lowercase().contains("telegram"),
        "success page should reference the originating channel: {body}"
    );
}

/// TrainingPeaks has only the sign-in path, so the picker offers it as a
/// credential card, and its mirror row is what lights it.
#[tokio::test]
async fn connect_page_offers_trainingpeaks_and_lights_it_on_the_mirror_row() {
    let (resources, user_id, tenant_id) = test_setup().await;
    // Each open burns its link: every GET opens a fresh one.
    let url = || {
        format!(
            "/providers/connect?token={}",
            urlencoding::encode(&connect_token(&resources, user_id, tenant_id))
        )
    };

    let before = AxumTestRequest::get(&url())
        .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    assert_eq!(before.status(), 200);
    let body = before.text();
    assert!(
        body.contains("\"provider\":\"sciotte_trainingpeaks\"")
            && body.contains("\"target\":\"trainingpeaks\""),
        "a TrainingPeaks credential card is offered: {body}"
    );
    assert!(!body.contains("\"connected\":true"));

    register_connection(
        &resources,
        user_id,
        tenant_id,
        oauth_providers::SCIOTTE_TRAININGPEAKS,
    )
    .await;
    let after = AxumTestRequest::get(&url())
        .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
        .await
        .text();
    assert!(
        after.contains("\"connected\":true"),
        "the sciotte_trainingpeaks row must show the TrainingPeaks card connected: {after}"
    );
}

#[tokio::test]
async fn success_page_names_trainingpeaks() {
    let (resources, _, _) = test_setup().await;
    let resp =
        AxumTestRequest::get("/providers/connect/success?channel=telegram&target=trainingpeaks")
            .send(AuthRoutes::routes(resources.auth_routes_context()))
            .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("TrainingPeaks"),
        "the success page names the provider just connected, not a generic label: {body}"
    );
}

// ============================================================================
// The TrainingPeaks exposure notice on the hosted pages
// ============================================================================

/// The hosted login page for `target`, rendered from a freshly minted link
/// token (each render burns its token).
async fn hosted_login_page(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    target: &str,
) -> String {
    let token = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant_id.as_uuid(),
            provider: "sciotte",
            target,
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .expect("mint hosted-login token");
    let resp = AxumTestRequest::get(&format!(
        "{HOSTED_SIGNIN_PATH}?token={}",
        urlencoding::encode(&token)
    ))
    .send(AuthRoutes::routes(resources.auth_routes_context()))
    .await;
    assert_eq!(resp.status(), 200);
    resp.text()
}

/// The hosted TrainingPeaks login states the exposure above the credentials
/// and holds Log In until the box is ticked — until this account has accepted
/// the notice, after which a reconnect goes straight to the form. Garmin never
/// shows it.
#[tokio::test]
async fn hosted_login_shows_the_trainingpeaks_notice_until_the_account_accepts_it() {
    let (resources, user_id, tenant_id) = test_setup().await;
    arm_notice(&resources, user_id).await;

    let page = hosted_login_page(&resources, user_id, tenant_id, "trainingpeaks").await;
    assert!(
        page.contains("TrainingPeaks could suspend my account"),
        "the acceptance is stated on the page: {page}"
    );
    assert!(page.contains("Terms of Use (section 13)"));
    assert!(
        page.contains(
            // The page HTML-escapes the apostrophe.
            "If yours is a human coach&#x27;s account, Dravr also uses it to read the \
             calendars of the athletes who confirm a link in a group you oversee."
        ),
        "the notice says a coach's account reads the athletes who confirm a link: {page}"
    );
    assert!(
        page.contains("id=\"consent-block\">"),
        "the notice starts visible"
    );
    // The notice opens with its title, as the web and mobile modals show it,
    // on the warning callout with the acceptance as its outlined checkbox.
    assert!(
        page.contains(r#"<div class="callout" role="note" id="consent-block">"#)
            && page.contains(r#"<p class="callout-title">Before you connect TrainingPeaks</p>"#),
        "the hosted notice carries its title: {page}"
    );
    assert!(
        page.find("Before you connect TrainingPeaks").unwrap()
            < page.find("Terms of Use (section 13)").unwrap(),
        "the title heads the notice body"
    );
    assert!(page.contains(r#"<label class="check"><input type="checkbox" id="tos-consent">"#));
    assert!(
        page.contains("@media (prefers-color-scheme: dark)"),
        "the login page draws with the shared Boreal sheet, in both schemes"
    );
    assert!(!page.contains("{{"), "no placeholder survives the render");
    assert!(page.contains("consentRequired: true"));
    // TrainingPeaks signs in with a username; an email-typed field would
    // refuse the account before it was ever sent.
    assert!(
        page.contains("<label for=\"email\">Username</label>")
            && page.contains("type=\"text\" id=\"email\"")
            && page.contains("autocomplete=\"username\""),
        "the TrainingPeaks login asks for a username"
    );
    let notice_at = page.find("id=\"consent-block\"").unwrap();
    let form_at = page.find("id=\"login-form\"").unwrap();
    assert!(
        notice_at < form_at,
        "the notice comes before the credentials, not after them"
    );

    resources
        .common
        .repos
        .users
        .record_provider_terms(user_id, TP_NOTICE_BACKEND, tp_terms_version())
        .await
        .unwrap();
    let accepted = hosted_login_page(&resources, user_id, tenant_id, "trainingpeaks").await;
    assert!(accepted.contains("consentRequired: false"));
    assert!(accepted.contains("id=\"consent-block\" hidden>"));

    let garmin = hosted_login_page(&resources, user_id, tenant_id, "garmin").await;
    assert!(garmin.contains("consentRequired: false"));
    // A Garmin Connect account from before email sign-in has a username, so
    // the field takes either and is not typed `email` (carnet#873).
    assert!(
        garmin.contains("<label for=\"email\">Email or username</label>")
            && garmin.contains("type=\"text\" id=\"email\""),
        "Garmin's login takes an email or a username"
    );
    assert!(garmin.contains("id=\"consent-block\" hidden>"));
}

/// The COROS hosted login states COROS' own notice before an email field, and
/// asks until this account accepts that notice.
#[tokio::test]
async fn hosted_coros_login_asks_for_the_coros_notice_until_accepted() {
    let (resources, user_id, tenant_id) = test_setup().await;
    arm_notice(&resources, user_id).await;
    let page = hosted_login_page(&resources, user_id, tenant_id, "coros").await;
    assert!(page.contains("consentRequired: true"));
    assert!(
        page.contains(r#"<p class="callout-title">Before you connect COROS</p>"#),
        "the page shows COROS' notice, not another provider's: {page}"
    );
    assert!(page.contains("Terms of Service (sections 4 and 7)"));
    assert!(
        !page.contains("Before you connect TrainingPeaks")
            && !page.contains("TrainingPeaks could suspend my account"),
        "the COROS page carries no TrainingPeaks notice"
    );
    assert!(
        page.contains("<label for=\"email\">Email</label>")
            && page.contains("type=\"email\" id=\"email\""),
        "COROS signs in with an email"
    );

    resources
        .common
        .repos
        .users
        .record_provider_terms(
            user_id,
            "sciotte_coros",
            provider_terms_version("sciotte_coros").unwrap(),
        )
        .await
        .unwrap();
    let accepted = hosted_login_page(&resources, user_id, tenant_id, "coros").await;
    assert!(accepted.contains("consentRequired: false"));
    assert!(accepted.contains("id=\"consent-block\" hidden>"));
}

/// How every block of offered consent boxes opens: the neutral frame, never
/// the warning callout a required notice wears (carnet#1953 F3).
const CONSENT_BLOCK_OPEN: &str = r#"<div class="scopes connect-consents" role="group""#;
/// Garmin's AI box, by the key it sends.
const GARMIN_AI_BOX: &str = r#"data-consent-key="garmin""#;
/// Garmin's workout-transfer box, by the key it sends.
const GARMIN_TRANSFER_BOX: &str = r#"data-consent-key="garmin_workout_transfer""#;
/// The marker every offered block carries beside its title.
const OPTIONAL_MARKER: &str = r#"-optional">Optional</span>"#;

/// The opening tag of each block of offered boxes on `page`, in page order.
fn consent_blocks(page: &str) -> Vec<&str> {
    page.match_indices(CONSENT_BLOCK_OPEN)
        .map(|(at, _)| {
            let tag = &page[at..];
            &tag[..=tag.find('>').expect("the block's tag closes")]
        })
        .collect()
}

/// Whether a block's opening tag starts it hidden.
fn starts_hidden(tag: &str) -> bool {
    tag.ends_with(" hidden>")
}

/// The page without its script, whose templates carry slots for the browser.
fn markup(page: &str) -> &str {
    page.split("<script>").next().unwrap_or(page)
}

/// No slot of either kind reaches the athlete: the hosted `{0}` and the
/// app's `{{provider}}` (carnet#1953 F1).
fn assert_no_raw_slot(page: &str, what: &str) {
    assert!(
        !page.contains("{{"),
        "{what}: a placeholder survived: {page}"
    );
    assert!(
        !markup(page).contains("{0}"),
        "{what}: an unfilled {{0}} slot: {page}"
    );
}

/// carnet#1953: TrainingPeaks and Strava relay a Garmin watch's recordings,
/// so each one's hosted sign-in offers Garmin's AI box alone, in a neutral
/// frame marked Optional, its title and intro naming the service, its label
/// Garmin's own and its hint the relay's: never Garmin's two-box block, whose
/// transfer box the sign-in would refuse. A Garmin sign-in keeps its two
/// boxes, and COROS offers none.
#[tokio::test]
async fn a_relay_sign_in_offers_the_garmin_ai_box_alone() {
    let (resources, user_id, tenant_id) = test_setup().await;

    for (target, brand) in [("trainingpeaks", "TrainingPeaks"), ("strava", "Strava")] {
        let page = hosted_login_page(&resources, user_id, tenant_id, target).await;
        assert_no_raw_slot(&page, target);
        let blocks = consent_blocks(&page);
        assert_eq!(
            blocks.len(),
            1,
            "bug: the {target} sign-in shows no single consent block: {page}"
        );
        assert!(!starts_hidden(blocks[0]), "{}", blocks[0]);
        assert!(
            blocks[0].contains(&format!(r#"data-relay="{target}""#)),
            "{}",
            blocks[0]
        );
        assert_eq!(page.matches(GARMIN_AI_BOX).count(), 1, "{page}");
        assert!(
            !page.contains(GARMIN_TRANSFER_BOX),
            "bug: the {target} sign-in offers the transfer to Garmin, which it refuses: {page}"
        );
        assert!(
            page.contains(&format!(">Garmin workouts through {brand}</h2>")),
            "bug: the relay's box does not name {brand}: {page}"
        );
        assert!(
            page.contains(&format!("{brand} passes those workouts on to Dravr"))
                && page.contains(&format!("{brand} connects either way.")),
            "bug: the relay's intro does not name {brand}: {page}"
        );
        assert!(
            page.contains("<span>Let my AI agent read my Garmin data</span>"),
            "one consent, one name: the relay's box reads as Garmin's own: {page}"
        );
        assert!(
            page.contains(
                "Without it, you still see these workouts in Dravr, but your agent leaves \
                 them out of its answers."
            ),
            "bug: the hint does not say what an unticked box costs: {page}"
        );
        assert!(page.contains(OPTIONAL_MARKER), "{page}");
        assert!(!page.contains("Before you connect Garmin"), "{page}");
    }

    let garmin = hosted_login_page(&resources, user_id, tenant_id, "garmin").await;
    assert_no_raw_slot(&garmin, "garmin");
    let blocks = consent_blocks(&garmin);
    assert_eq!(blocks.len(), 1, "{garmin}");
    assert!(
        !starts_hidden(blocks[0]) && !blocks[0].contains("data-relay"),
        "{}",
        blocks[0]
    );
    assert!(
        garmin.contains(GARMIN_AI_BOX) && garmin.contains(GARMIN_TRANSFER_BOX),
        "bug: the Garmin sign-in lost one of its two boxes: {garmin}"
    );
    assert!(garmin.contains(OPTIONAL_MARKER), "{garmin}");
    assert!(!garmin.contains("Garmin workouts through"), "{garmin}");

    let coros = hosted_login_page(&resources, user_id, tenant_id, "coros").await;
    assert!(
        !coros.contains("data-consent-key="),
        "COROS relays no Garmin recordings and offers no box: {coros}"
    );
}

/// The opening tag of the option holding `box_marker` on `page`.
fn option_tag<'page>(page: &'page str, box_marker: &str) -> &'page str {
    let box_at = page
        .find(box_marker)
        .unwrap_or_else(|| panic!("bug: the page carries no {box_marker}: {page}"));
    let open = page[..box_at]
        .rfind(r#"<div class="consent-option""#)
        .unwrap_or_else(|| panic!("bug: {box_marker} sits in no option: {page}"));
    let tag = &page[open..];
    &tag[..=tag.find('>').expect("the option's tag closes")]
}

/// carnet#1953 F5: the hosted sign-in asks only the boxes the athlete's card
/// still offers, as `/api/providers` serves them. A reconnect asks none; once
/// Garmin's AI consent is given, a relay's sign-in shows no block and
/// Garmin's shows its transfer box alone; with both given, none.
#[tokio::test]
async fn a_hosted_sign_in_asks_no_consent_already_given() {
    let (resources, user_id, tenant_id) = test_setup().await;
    register_connection(&resources, user_id, tenant_id, "sciotte_trainingpeaks").await;

    let reconnect = hosted_login_page(&resources, user_id, tenant_id, "trainingpeaks").await;
    assert!(
        consent_blocks(&reconnect).is_empty() && !reconnect.contains(GARMIN_AI_BOX),
        "bug: the TrainingPeaks reconnect asks the Garmin AI consent: {reconnect}"
    );
    let strava = hosted_login_page(&resources, user_id, tenant_id, "strava").await;
    assert_eq!(
        consent_blocks(&strava).len(),
        1,
        "bug: the Strava sign-in lost the relay box the athlete has not answered: {strava}"
    );

    give_consent(
        &resources,
        user_id,
        tenant_id,
        oauth_providers::GARMIN,
        oauth_providers::NoticeKind::AiConsent,
    )
    .await;
    for target in ["strava", "trainingpeaks"] {
        let page = hosted_login_page(&resources, user_id, tenant_id, target).await;
        assert_no_raw_slot(&page, target);
        assert!(
            consent_blocks(&page).is_empty() && !page.contains(GARMIN_AI_BOX),
            "bug: the {target} sign-in asks the Garmin AI consent the athlete already gave: {page}"
        );
    }

    let garmin = hosted_login_page(&resources, user_id, tenant_id, "garmin").await;
    assert_no_raw_slot(&garmin, "garmin");
    let blocks = consent_blocks(&garmin);
    assert_eq!(
        blocks.len(),
        1,
        "bug: the Garmin sign-in no longer offers its transfer box: {garmin}"
    );
    assert!(
        !starts_hidden(blocks[0]) && !blocks[0].contains("data-relay"),
        "bug: the Garmin sign-in hides its block or words it for a relay: {}",
        blocks[0]
    );
    assert_eq!(
        option_tag(&garmin, GARMIN_AI_BOX),
        r#"<div class="consent-option" hidden>"#,
        "bug: the Garmin sign-in asks the AI consent the athlete already gave: {garmin}"
    );
    assert_eq!(
        option_tag(&garmin, GARMIN_TRANSFER_BOX),
        r#"<div class="consent-option">"#,
        "bug: the Garmin sign-in hides the transfer box still to answer: {garmin}"
    );

    give_consent(
        &resources,
        user_id,
        tenant_id,
        oauth_providers::GARMIN_WORKOUT_TRANSFER,
        oauth_providers::NoticeKind::TransferConsent,
    )
    .await;
    let answered = hosted_login_page(&resources, user_id, tenant_id, "garmin").await;
    assert!(
        consent_blocks(&answered).is_empty(),
        "bug: the Garmin sign-in shows a block with both boxes answered: {answered}"
    );
}

/// carnet#1953 F10: one order on every page. The TrainingPeaks sign-in asks
/// its required notice first, on the warning callout, then the optional
/// relay box in its own neutral frame, then the credentials.
#[tokio::test]
async fn a_relay_sign_in_asks_its_required_notice_before_the_optional_box() {
    let (resources, user_id, tenant_id) = test_setup().await;
    arm_notice(&resources, user_id).await;

    let page = hosted_login_page(&resources, user_id, tenant_id, "trainingpeaks").await;
    let notice_at = page
        .find(r#"<div class="callout" role="note" id="consent-block">"#)
        .expect("the required notice shows");
    let offered_at = page
        .find(CONSENT_BLOCK_OPEN)
        .expect("the optional box shows");
    let form_at = page.find(r#"id="login-form""#).unwrap();
    assert!(
        notice_at < offered_at && offered_at < form_at,
        "bug: the optional box is asked before the required notice: {page}"
    );
    // The required notice keeps its warning tint and its required box; the
    // optional one never wears either.
    assert_eq!(page.matches(r#"class="callout""#).count(), 1, "{page}");
}

/// The declarations of `selector`'s own rule in the sheet `page` embeds.
fn css_rule<'page>(page: &'page str, selector: &str) -> &'page str {
    let start = page
        .find(&format!("\n{selector} {{"))
        .unwrap_or_else(|| panic!("the page's sheet styles {selector}"));
    let end = page[start..].find('}').map_or(page.len(), |at| start + at);
    &page[start..end]
}

/// carnet#1953 F3 and F4, as the sheet draws them: the offered boxes sit in
/// the scope box's neutral frame, never on the warning tint; the Optional
/// marker is a quiet line of ink, and each hint sits left-aligned under its
/// box, indented to the label (16px box + 12px gap) rather than centred fine
/// print.
#[tokio::test]
async fn the_offered_boxes_draw_on_the_neutral_frame_with_each_hint_under_its_box() {
    let (resources, user_id, tenant_id) = test_setup().await;
    let page = hosted_login_page(&resources, user_id, tenant_id, "trainingpeaks").await;

    let frame = css_rule(&page, ".scopes");
    assert!(
        frame.contains("border: 1px solid var(--ghost-border);")
            && frame.contains("text-align: left;"),
        "{frame}"
    );
    let block = css_rule(&page, ".connect-consents");
    assert!(
        !block.contains("--color-warning"),
        "bug: the optional boxes wear the warning tint: {block}"
    );
    let hint = css_rule(&page, ".consent-hint");
    assert!(hint.contains("margin: 4px 0 0 28px;"), "{hint}");
    assert!(!hint.contains("text-align: center"), "{hint}");
    let marker = css_rule(&page, ".consent-optional");
    assert!(
        marker.contains("color: rgb(var(--color-outline));"),
        "{marker}"
    );
}

/// The picker holds one hidden block per set of boxes a card offers: Garmin's
/// two, and the AI box worded for each relay. Each card names the boxes it
/// still offers and whether they are a relay's; the page shows the card's
/// block, the relay's own for a relay card, with only those boxes.
#[tokio::test]
async fn the_picker_holds_a_block_for_each_card_offering_boxes() {
    let (resources, user_id, tenant_id) = test_setup().await;
    let body = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&connect_token(&resources, user_id, tenant_id))
    ))
    .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
    .await
    .text();
    assert_no_raw_slot(&body, "picker");
    let blocks = consent_blocks(&body);
    assert!(
        blocks.iter().all(|tag| starts_hidden(tag)),
        "bug: the picker shows a block before a card is picked: {blocks:?}"
    );
    assert_eq!(
        blocks
            .iter()
            .filter(|tag| !tag.contains("data-relay"))
            .count(),
        1,
        "the picker holds Garmin's own block once: {blocks:?}"
    );
    assert_eq!(body.matches(GARMIN_TRANSFER_BOX).count(), 1, "{body}");
    assert_eq!(body.matches(GARMIN_AI_BOX).count(), blocks.len(), "{body}");
    assert!(
        body.contains(r#"<div id="offered-consents">"#),
        "the blocks sit in the one container the script moves: {body}"
    );

    let cards = picker_cards(&body);
    for target in ["strava", "trainingpeaks"] {
        let card = picker_card(&cards, target);
        assert_eq!(
            card["consents"],
            serde_json::json!(["garmin"]),
            "bug: the {target} card does not offer the Garmin AI box alone"
        );
        assert_eq!(
            card["consents_as_relay"], true,
            "bug: the {target} card's box is not worded for the Garmin recordings it relays"
        );
        let relay = format!(r#"data-relay="{target}""#);
        assert_eq!(
            blocks.iter().filter(|tag| tag.contains(&relay)).count(),
            1,
            "bug: no block is worded for the {target} card: {blocks:?}"
        );
        let brand = card["display_name"].as_str().unwrap();
        assert!(
            body.contains(&format!(">Garmin workouts through {brand}</h2>")),
            "bug: the {target} block does not name {brand}: {body}"
        );
    }
    assert_eq!(
        picker_card(&cards, "garmin")["consents"],
        serde_json::json!(["garmin", "garmin_workout_transfer"])
    );
    assert_eq!(
        picker_card(&cards, "garmin")["consents_as_relay"],
        false,
        "bug: the Garmin card's boxes are worded for a relay"
    );
    assert_eq!(
        picker_card(&cards, "coros")["consents"],
        serde_json::json!([])
    );
    assert_eq!(
        picker_card(&cards, "coros")["consents_as_relay"],
        false,
        "bug: a card offering no box says its boxes are a relay's"
    );
}

/// The hosted picker for a freshly opened connect link.
async fn picker_page(resources: &Arc<ServerContext>, user_id: Uuid, tenant_id: TenantId) -> String {
    AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&connect_token(resources, user_id, tenant_id))
    ))
    .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
    .await
    .text()
}

/// Give the athlete's `kind` consent recorded under `key`, as the Privacy &
/// Data toggle does.
async fn give_consent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    key: &str,
    kind: oauth_providers::NoticeKind,
) {
    grant_consent(
        &resources.common.repos,
        tenant_id.as_uuid(),
        user_id,
        key,
        kind,
        "Garmin",
    )
    .await
    .unwrap_or_else(|e| panic!("bug: the {key} consent cannot be given: {e}"));
}

/// carnet#1953 F5: the picker's cards carry the boxes `/api/providers`
/// serves, so the hosted page never asks a consent twice. Once the athlete
/// gave Garmin's AI consent, a relay card offers no box and the Garmin card
/// offers its transfer box alone, in Garmin's own block; a connected card
/// offers none.
#[tokio::test]
async fn the_picker_cards_carry_only_the_boxes_still_offered() {
    let (resources, user_id, tenant_id) = test_setup().await;
    register_connection(&resources, user_id, tenant_id, "sciotte_trainingpeaks").await;

    let cards = picker_cards(&picker_page(&resources, user_id, tenant_id).await);
    let strava = picker_card(&cards, "strava");
    assert_eq!(
        (&strava["consents"], &strava["consents_as_relay"]),
        (&serde_json::json!(["garmin"]), &serde_json::json!(true)),
        "bug: the Strava card does not offer the Garmin AI box worded for its relay: {strava}"
    );
    let trainingpeaks = picker_card(&cards, "trainingpeaks");
    assert_eq!(
        trainingpeaks["connected"], true,
        "bug: the TrainingPeaks row does not connect its card: {trainingpeaks}"
    );
    assert_eq!(
        trainingpeaks["consents"],
        serde_json::json!([]),
        "bug: a connected card offers a box at its reconnect: {trainingpeaks}"
    );

    give_consent(
        &resources,
        user_id,
        tenant_id,
        oauth_providers::GARMIN,
        oauth_providers::NoticeKind::AiConsent,
    )
    .await;
    let cards = picker_cards(&picker_page(&resources, user_id, tenant_id).await);
    let strava = picker_card(&cards, "strava");
    assert_eq!(
        (&strava["consents"], &strava["consents_as_relay"]),
        (&serde_json::json!([]), &serde_json::json!(false)),
        "bug: the Strava card asks the Garmin AI consent the athlete already gave: {strava}"
    );
    let garmin = picker_card(&cards, "garmin");
    assert_eq!(
        (&garmin["consents"], &garmin["consents_as_relay"]),
        (
            &serde_json::json!(["garmin_workout_transfer"]),
            &serde_json::json!(false)
        ),
        "bug: the Garmin card asks the given AI consent again, or lost its transfer box: {garmin}"
    );
}

/// The cards the picker page embeds, as the page's script reads them.
fn picker_cards(body: &str) -> Vec<serde_json::Value> {
    let start = body.find("providers: ").expect("the page embeds its cards") + "providers: ".len();
    let json = &body[start..];
    let end = json.find(",\n").expect("the card list ends its line");
    serde_json::from_str(&json[..end]).expect("the embedded cards are JSON")
}

fn picker_card<'a>(cards: &'a [serde_json::Value], target: &str) -> &'a serde_json::Value {
    cards
        .iter()
        .find(|c| c["target"] == target)
        .unwrap_or_else(|| panic!("the picker offers a {target} card"))
}

/// The picker carries the notice block hidden and empty, and each card
/// carries its own notice and whether to show it: TrainingPeaks and COROS ask,
/// each with its own text and each until accepted; Garmin asks nothing.
#[tokio::test]
async fn picker_asks_each_provider_for_its_own_notice() {
    let (resources, user_id, tenant_id) = test_setup().await;
    arm_notice(&resources, user_id).await;
    // Each open burns its link: every GET opens a fresh one.
    let url = || {
        format!(
            "/providers/connect?token={}",
            urlencoding::encode(&connect_token(&resources, user_id, tenant_id))
        )
    };

    let body = AxumTestRequest::get(&url())
        .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
        .await
        .text();
    assert!(body.contains("id=\"consent-block\" hidden>"));
    assert!(
        body.contains(r#"<p class="callout-title"></p>"#),
        "the block starts empty; a picked card fills it"
    );
    // A card's glyph takes its provider's ink per scheme, from PROVIDER_GLYPH_INK.
    assert!(body.contains(r#".pc-glyph[data-provider="sciotte_trainingpeaks"]"#));
    assert!(body.contains(r#".pc-glyph[data-provider="sciotte_coros"]"#));

    let cards = picker_cards(&body);
    let trainingpeaks = picker_card(&cards, "trainingpeaks");
    assert_eq!(trainingpeaks["consent_required"], true);
    assert_eq!(
        trainingpeaks["notice"]["title"],
        "Before you connect TrainingPeaks"
    );
    assert!(trainingpeaks["notice"]["consent"]
        .as_str()
        .unwrap()
        .contains("TrainingPeaks could suspend my account"));
    assert_eq!(trainingpeaks["login_identifier"], "username");

    let coros = picker_card(&cards, "coros");
    assert_eq!(coros["provider"], "sciotte_coros");
    assert_eq!(coros["display_name"], "COROS");
    assert_eq!(coros["consent_required"], true);
    assert_eq!(coros["notice"]["title"], "Before you connect COROS");
    assert!(coros["notice"]["body"]
        .as_str()
        .unwrap()
        .contains("sections 4 and 7"));
    assert_eq!(coros["login_identifier"], "email");

    let garmin = picker_card(&cards, "garmin");
    assert_eq!(garmin["consent_required"], false);
    assert!(garmin.get("notice").is_none(), "Garmin has no notice");
    // A Garmin Connect account from before Garmin moved to email sign-in
    // still has a username (carnet#873), so the card takes either.
    assert_eq!(garmin["login_identifier"], "email_or_username");
    assert!(
        cards.iter().all(|c| c["provider"] != "coros"),
        "COROS' raw OAuth card, which Pierre cannot complete, is never offered"
    );
    assert!(
        body.contains(r#""tagUsernamePassword":"Username / password""#),
        "the picker names the username a TrainingPeaks card asks for"
    );
    assert!(
        body.contains(r#""tagEmailOrUsernamePassword":"Email or username / password""#),
        "the picker names the email or username a Garmin card takes"
    );

    // Accepting one provider's notice answers that provider alone.
    resources
        .common
        .repos
        .users
        .record_provider_terms(user_id, TP_NOTICE_BACKEND, tp_terms_version())
        .await
        .unwrap();
    let accepted = AxumTestRequest::get(&url())
        .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
        .await
        .text();
    let cards = picker_cards(&accepted);
    assert_eq!(
        picker_card(&cards, "trainingpeaks")["consent_required"],
        false,
        "an account that accepted is not asked again"
    );
    assert_eq!(
        picker_card(&cards, "coros")["consent_required"],
        true,
        "the TrainingPeaks answer says nothing about COROS"
    );
}

// ============================================================================
// GET /r/{code} — the expired short-link page
// ============================================================================

/// A lapsed short link lands on a hosted page like the others: the shared
/// Boreal sheet in both schemes, the lockup, and the copy in the browser's
/// language.
#[tokio::test]
async fn expired_short_link_page_draws_with_the_boreal_sheet() {
    let (resources, _, _) = test_setup().await;
    let resp = AxumTestRequest::get("/r/0123456789abcdef0123456789abcdef")
        .header("accept-language", "en-CA,en;q=0.9")
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;

    assert_eq!(resp.status(), 404);
    let body = resp.text();
    assert!(
        body.contains("<h1>This link has expired</h1>"),
        "the page speaks the browser's language: {body}"
    );
    assert!(body.contains(r#"<div class="lockup" role="img" aria-label="Dravr"></div>"#));
    let dark_at = body
        .find("@media (prefers-color-scheme: dark)")
        .expect("the page carries the dark scheme");
    assert!(body[..dark_at].contains("--color-primary: 37 95 77;"));
    assert!(body[dark_at..].contains("--color-primary: 163 208 190;"));
    assert!(
        !body.contains("style=\""),
        "no inline style is left on the page"
    );
}

/// Left at its default, the `provider_exposure_notice` flag asks for no
/// notice: neither the picker's TrainingPeaks and COROS cards nor their hosted
/// login pages show it, which is how a demo account connects.
#[tokio::test]
async fn an_unarmed_account_is_asked_for_no_notice() {
    let (resources, user_id, tenant_id) = test_setup().await;

    // Each open burns its link: every GET opens a fresh one.
    let url = || {
        format!(
            "/providers/connect?token={}",
            urlencoding::encode(&connect_token(&resources, user_id, tenant_id))
        )
    };
    let body = AxumTestRequest::get(&url())
        .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
        .await
        .text();
    let cards = picker_cards(&body);
    for target in ["trainingpeaks", "coros"] {
        assert_eq!(
            picker_card(&cards, target)["consent_required"],
            false,
            "the {target} card asks nothing of an unarmed account"
        );
        let page = hosted_login_page(&resources, user_id, tenant_id, target).await;
        assert!(
            page.contains("consentRequired: false"),
            "the {target} hosted login asks nothing of an unarmed account"
        );
        assert!(
            page.contains("id=\"consent-block\" hidden>"),
            "the {target} notice block stays hidden"
        );
    }
}

/// Each picker card carries the description `/api/providers` serves, in the
/// user's own locale, and the page renders it under the name (carnet#574).
#[tokio::test]
async fn picker_cards_carry_the_served_description() {
    let (resources, user_id, tenant_id) = test_setup().await;
    resources
        .common
        .repos
        .users
        .update_locale(user_id, "fr")
        .await
        .expect("set the user's locale");
    // Each open burns its link: every GET opens a fresh one.
    let url = || {
        format!(
            "/providers/connect?token={}",
            urlencoding::encode(&connect_token(&resources, user_id, tenant_id))
        )
    };

    let body = AxumTestRequest::get(&url())
        .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
        .await
        .text();
    let cards = picker_cards(&body);
    assert_eq!(
        picker_card(&cards, "coros")["description"],
        "Activités et indicateurs de récupération des montres COROS"
    );
    assert_eq!(
        picker_card(&cards, "strava")["description"],
        "Activités de course, de vélo et de natation"
    );
    assert!(
        body.contains("description.className = 'pc-desc'"),
        "the page renders each card's description under its name"
    );
}

// ============================================================================
// The chat each hosted page says the athlete came from
// ============================================================================

/// Every channel canot declares. The match is exhaustive, so a channel canot
/// adds stops this file compiling until it is listed here, rather than going
/// untested.
fn every_channel() -> [ChannelType; 5] {
    let channels = [
        ChannelType::WhatsApp,
        ChannelType::Messenger,
        ChannelType::Discord,
        ChannelType::Slack,
        ChannelType::Telegram,
    ];
    for channel in channels {
        match channel {
            ChannelType::WhatsApp
            | ChannelType::Messenger
            | ChannelType::Discord
            | ChannelType::Slack
            | ChannelType::Telegram => {}
        }
    }
    channels
}

/// The body of a GET on an unauthenticated hosted page, from a browser that
/// reads English: a page with no token to name its athlete follows it.
async fn page(resources: &Arc<ServerContext>, url: &str) -> String {
    let resp = AxumTestRequest::get(url)
        .header("accept-language", "en")
        .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    assert_eq!(resp.status(), 200, "{url} renders");
    resp.text()
}

/// Every hosted page names the chat by the name its canot descriptor declares
/// — the login and picker pills and both success pages — with no platform
/// spelling of its own beside it.
#[tokio::test]
async fn every_hosted_page_names_the_channel_by_its_canot_display_name() {
    let (resources, user_id, tenant_id) = test_setup().await;

    for channel in every_channel() {
        let slug = channel.to_string();
        let name = descriptor_for(channel)
            .unwrap_or_else(|| panic!("the server build compiles the {slug} adapter"))
            .display_name();
        assert_eq!(channel_label(&slug), name, "{slug} is labelled by canot");

        for success in ["/providers/connect/success", HOSTED_SIGNIN_SUCCESS_PATH] {
            let body = page(
                &resources,
                &format!("{success}?channel={slug}&target=strava"),
            )
            .await;
            assert!(
                body.contains(&format!("You can return to {name} to continue")),
                "{success} names {slug} as {name}: {body}"
            );
        }

        let connect = mint_connect_link_token(
            user_id,
            tenant_id.as_uuid(),
            &slug,
            None,
            &resources.auth.admin_jwt_secret,
        )
        .expect("mint connect token");
        let picker = page(
            &resources,
            &format!("/providers/connect?token={}", urlencoding::encode(&connect)),
        )
        .await;
        assert!(
            picker.contains(&format!("Linked from {name}</span>")),
            "the picker names {slug} as {name}: {picker}"
        );

        let login = mint_link_token(
            &MintProviderLinkTokenArgs {
                user_id,
                tenant_id: tenant_id.as_uuid(),
                provider: "sciotte",
                target: "strava",
                channel: &slug,
                channel_thread: None,
            },
            &resources.auth.admin_jwt_secret,
        )
        .expect("mint hosted-login token");
        let login_page = page(
            &resources,
            &format!(
                "/providers/sciotte/login?token={}",
                urlencoding::encode(&login)
            ),
        )
        .await;
        assert!(
            login_page.contains(&format!("Linked from {name}</span>")),
            "the hosted login names {slug} as {name}: {login_page}"
        );
    }
}

/// A link minted on an in-app surface, or a success URL with no channel,
/// names no messaging channel, so the page says "your chat app" instead of
/// capitalizing the slug into `Web_chat`.
#[tokio::test]
async fn a_surface_that_is_not_a_channel_reads_as_your_chat_app() {
    let (resources, _, _) = test_setup().await;

    for slug in ["web_chat", "mobile_chat", "", "carrier-pigeon"] {
        assert_eq!(channel_label(slug), "your chat app", "{slug:?}");
        let body = page(
            &resources,
            &format!("/providers/connect/success?channel={slug}&target=strava"),
        )
        .await;
        assert!(
            body.contains("You can return to your chat app to continue"),
            "{slug:?} reads as the generic label: {body}"
        );
        assert!(
            !body.contains("Web_chat") && !body.contains("Mobile_chat"),
            "no slug is capitalized into a name: {body}"
        );
    }
}

/// A freshly minted hosted sign-in token for `user_id`, read from `channel`.
fn signin_token(resources: &Arc<ServerContext>, user_id: Uuid, tenant_id: TenantId) -> String {
    mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant_id.as_uuid(),
            provider: "sciotte",
            target: "garmin",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .expect("mint hosted-login token")
}

/// The hosted sign-in, success and error pages are served at paths that name
/// no backend, and serve exactly what the earlier `/providers/sciotte/*`
/// paths serve — which still answer, since links already sent carry them.
#[tokio::test]
async fn the_signin_paths_serve_the_pages_the_earlier_paths_still_serve() {
    let (resources, user_id, tenant_id) = test_setup().await;

    // Each login render burns its token and embeds a fresh session, so each
    // path gets its own; the pages are compared with that session masked out.
    let mut logins = Vec::new();
    for path in [HOSTED_SIGNIN_PATH, "/providers/sciotte/login"] {
        let token = signin_token(&resources, user_id, tenant_id);
        let body = page(
            &resources,
            &format!("{path}?token={}", urlencoding::encode(&token)),
        )
        .await;
        assert!(
            body.contains("id=\"phase-credentials\""),
            "{path} renders the sign-in form: {body}"
        );
        logins.push(body.replace(embedded_page_token(&body), "<token>"));
    }
    assert_eq!(logins[0], logins[1], "both login paths render one page");

    // Once connected, the page goes on to the success page at the new path.
    let login = &logins[0];
    assert!(
        login.contains(&format!(
            "window.location.assign('{HOSTED_SIGNIN_SUCCESS_PATH}?'"
        )),
        "the sign-in lands on the new success path: {login}"
    );
    // Only the credential API the script calls, and the shared stylesheet's
    // glyph selectors keyed on the provider ids, still carry the backend.
    assert!(
        !without_stylesheet(login)
            .replace("/api/providers/sciotte/", "")
            .to_lowercase()
            .contains("sciotte"),
        "the sign-in page names the backend: {login}"
    );

    let query = "?channel=telegram&target=garmin";
    let success = page(&resources, &format!("{HOSTED_SIGNIN_SUCCESS_PATH}{query}")).await;
    assert!(success.contains("Garmin"), "{success}");

    // A link the page cannot serve answers with the error page in place.
    let error = page(&resources, HOSTED_SIGNIN_PATH).await;
    assert!(
        error.contains("link") && !error.contains("action=\"/api/providers/sciotte/login\""),
        "a link without its token renders the error page: {error}"
    );
    for body in [&success, &error] {
        assert!(
            !without_stylesheet(body).to_lowercase().contains("sciotte"),
            "{body}"
        );
    }
}

/// `body` without its embedded `<style>` sheet: the shared Boreal sheet keys
/// each provider's glyph colour on the provider id, which stays as it is.
fn without_stylesheet(body: &str) -> String {
    match (body.find("<style"), body.find("</style>")) {
        (Some(start), Some(end)) if start < end => {
            format!("{}{}", &body[..start], &body[end + "</style>".len()..])
        }
        _ => body.to_owned(),
    }
}

/// The picker's Garmin card, as `GET /providers/connect` embeds it for
/// `user_id`.
async fn garmin_picker_card(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
) -> serde_json::Value {
    let token = connect_token(resources, user_id, tenant_id);
    let resp = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
    .await;
    assert_eq!(
        resp.status(),
        200,
        "bug: the picker renders for a valid link"
    );
    picker_card(&picker_cards(&resp.text()), "garmin").clone()
}

/// A live Garmin grant for `user_id`: its token row and its connection.
async fn hold_garmin_grant(resources: &Arc<ServerContext>, user_id: Uuid, tenant_id: TenantId) {
    let mut token = UserOAuthToken::new(
        user_id,
        tenant_id.to_string(),
        oauth_providers::GARMIN.to_owned(),
        "garmin-access".to_owned(),
        Some("garmin-refresh".to_owned()),
        Some(Timestamp::now() + Elapsed::hours(12)),
        None,
    );
    // A seat is one Garmin user, counted by the id Garmin knows them by.
    token.provider_user_id = Some(format!("garmin-{user_id}"));
    resources
        .common
        .repos
        .oauth_tokens
        .upsert_token(&token)
        .await
        .unwrap();
    register_connection(resources, user_id, tenant_id, oauth_providers::GARMIN).await;
}

/// A usr/pwd-only Garmin card is connected and asks nothing, though a seat is
/// free; a dead Garmin grant's card is offered as its sign-in first
/// (carnet#1494), and a failed sign-in falls back to Garmin's OAuth after the
/// extension step while a seat is free, so the reconnect never dead-ends
/// (carnet#1617).
#[tokio::test]
async fn picker_offers_a_dead_garmin_grant_its_sign_in_and_asks_a_session_nothing() {
    let (resources, user_id, tenant_id) = setup_with(common::test_server_config()).await;
    register_connection(
        &resources,
        user_id,
        tenant_id,
        oauth_providers::SCIOTTE_GARMIN,
    )
    .await;
    let card = garmin_picker_card(&resources, user_id, tenant_id).await;
    assert_eq!(card["connected"], true, "{card}");
    assert!(
        card.get("migrate").is_none(),
        "bug: a move is asked: {card}"
    );

    let (resources, user_id, tenant_id) = setup_with(common::test_server_config()).await;
    hold_garmin_grant(&resources, user_id, tenant_id).await;
    resources
        .common
        .repos
        .provider_connections
        .mark_needs_reauth(
            user_id,
            tenant_id,
            oauth_providers::GARMIN,
            Some("refresh_refused"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let card = garmin_picker_card(&resources, user_id, tenant_id).await;
    assert_eq!(
        card["connected"], false,
        "bug: a dead grant's card cannot be picked: {card}"
    );
    assert_eq!(
        card["kind"], "credentials",
        "bug: a dead grant's card is not its sign-in: {card}"
    );
    assert_eq!(
        card["oauth_fallback"], true,
        "bug: a dead grant's failed sign-in has no OAuth to fall back to: {card}"
    );
}

/// By default (the sign-in first) and with a seat free, the picker's Garmin
/// card is the credential sign-in and carries `oauth_fallback`, so a failed
/// sign-in offers Garmin's OAuth after the extension step (carnet#1477,
/// carnet#1617). With the OAuth
/// first the card is the OAuth and needs no fallback, and with the pool full
/// there is no OAuth to fall back to.
#[tokio::test]
async fn a_sign_in_first_card_falls_back_to_its_oauth_only_while_a_seat_is_free() {
    let (resources, user_id, tenant_id) = setup_with(common::test_server_config()).await;
    let card = garmin_picker_card(&resources, user_id, tenant_id).await;
    assert_eq!(
        card["kind"], "credentials",
        "the sign-in goes first by default: {card}"
    );
    assert_eq!(
        card["oauth_fallback"], true,
        "bug: a sign-in-first card with a seat free cannot fall back to Garmin's OAuth: {card}"
    );

    set_connect_order(
        resources.common.repos.system_settings.as_ref(),
        oauth_providers::GARMIN,
        ConnectOrder::OAuthFirst,
    )
    .await
    .unwrap();
    let card = garmin_picker_card(&resources, user_id, tenant_id).await;
    assert_eq!(
        card["kind"], "oauth",
        "OAuth first with a seat free: {card}"
    );
    assert_eq!(
        card["oauth_fallback"], false,
        "bug: an OAuth card carries a sign-in fallback: {card}"
    );

    let (resources, user_id, tenant_id) =
        setup_with(common::test_server_config_usr_pwd_garmin()).await;
    let card = garmin_picker_card(&resources, user_id, tenant_id).await;
    assert_eq!(
        card["oauth_fallback"], false,
        "bug: with no Garmin seat the card falls back to an OAuth that cannot start: {card}"
    );
}

/// The Strava card follows the same rule (carnet#1477): by default its
/// sign-in goes first and falls back to the Strava OAuth while seats are
/// free; with the OAuth first it is the OAuth with no fallback.
#[tokio::test]
async fn a_sign_in_first_strava_card_falls_back_to_the_strava_oauth() {
    let (resources, user_id, tenant_id) = setup_with(common::test_server_config()).await;
    let strava = |resources: Arc<ServerContext>| async move {
        let token = connect_token(&resources, user_id, tenant_id);
        let resp = AxumTestRequest::get(&format!(
            "/providers/connect?token={}",
            urlencoding::encode(&token)
        ))
        .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
        picker_card(&picker_cards(&resp.text()), "strava").clone()
    };
    let card = strava(resources.clone()).await;
    assert_eq!(
        card["kind"], "credentials",
        "the sign-in goes first by default: {card}"
    );
    assert_eq!(
        card["oauth_fallback"], true,
        "bug: a sign-in-first Strava card with a seat free cannot fall back to the Strava OAuth: {card}"
    );

    set_connect_order(
        resources.common.repos.system_settings.as_ref(),
        oauth_providers::STRAVA,
        ConnectOrder::OAuthFirst,
    )
    .await
    .unwrap();
    let card = strava(resources.clone()).await;
    assert_eq!(
        card["kind"], "oauth",
        "OAuth first with a seat free: {card}"
    );
    assert_eq!(
        card["oauth_fallback"], false,
        "bug: an OAuth card carries a sign-in fallback: {card}"
    );
}

/// A Garmin grant whose history the usr/pwd session copied reads `imported`
/// on the picker.
#[tokio::test]
async fn picker_reads_an_imported_garmin_history_on_a_grant() {
    let (resources, user_id, tenant_id) = setup_with(common::test_server_config()).await;
    hold_garmin_grant(&resources, user_id, tenant_id).await;
    let copied = ActivityBuilder::new(
        "garmin-history-1".to_owned(),
        "Sortie".to_owned(),
        SportType::Run,
        Timestamp::now() - Elapsed::days(60),
        3_600,
        oauth_providers::SCIOTTE_GARMIN.to_owned(),
    )
    .build();
    resources
        .common
        .repos
        .activity_cache
        .upsert_activities(
            user_id,
            &tenant_id,
            oauth_providers::SCIOTTE_GARMIN,
            &[copied],
        )
        .await
        .unwrap();

    let card = garmin_picker_card(&resources, user_id, tenant_id).await;
    assert_eq!(card["connected"], true, "{card}");
    assert_eq!(
        card["history_state"], "imported",
        "bug: what the session copied is the history: {card}"
    );
}

/// A fresh Garmin grant holds no history yet: its card reads `needed` with the
/// sign-in that copies it, and the page carries no step that asks the athlete
/// to choose how to bring it in (carnet#1472).
#[tokio::test]
async fn a_garmin_grant_with_no_history_names_its_sign_in_and_offers_no_choice() {
    let (resources, user_id, tenant_id) = setup_with(common::test_server_config()).await;
    hold_garmin_grant(&resources, user_id, tenant_id).await;
    let card = garmin_picker_card(&resources, user_id, tenant_id).await;
    assert_eq!(card["connected"], true, "{card}");
    assert_eq!(
        card["history_state"], "needed",
        "bug: a fresh grant has received no past workouts: {card}"
    );
    assert_eq!(
        card["history_sign_in"], true,
        "bug: the Garmin sign-in copies a grant's history: {card}"
    );

    let token = connect_token(&resources, user_id, tenant_id);
    let body = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
    .await
    .text();
    // The page's script, which opens that sign-in on the return and on a tap,
    // runs in frontend/src/__tests__/hostedLoginCodeStep.test.ts; here, the
    // served markup carries no step that asks the athlete to choose.
    for gone in ["phase-history", "history-not-now", "history-export"] {
        assert!(
            !body.contains(gone),
            "bug: the page still carries the history choice step ({gone})"
        );
    }
}

// ABOUTME: The hosted import page and its import link-token: start, follow and cancel only, never the report or the delete
// ABOUTME: Foreign, expired and out-of-tenant tokens are refused; the connect picker offers the page beside its provider cards

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The hosted import page (carnet#1221).
//!
//! A chat's connect picker opens `/providers/connect/import` from its connect
//! session; the page narrows it into an import link-token and calls
//! `/providers/connect/import/{source}` with it. These tests drive those
//! routes on barrage's memory stores and the synthetic export the archive
//! import tests serve, as the page's script does.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::http::StatusCode;
use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers::STRAVA_ARCHIVE;
use pierre_core::models::TenantId;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::archive_import::ArchiveImports;
use pierre_middleware::provider_link_token::{
    mint_connect_link_token, mint_import_link_token, mint_link_token, verify_import_link_token,
    verify_link_token, MintProviderLinkTokenArgs, CONNECT_PROVIDER,
};
use pierre_routes_auth::AuthRoutes;
use serde_json::{json, Value};
use tokio::time;
use uuid::Uuid;

use crate::archive_import_test::{
    call, imports_serving, seed_athlete, strava_export, Athlete, LINK, REFUSED_LINK,
};
use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::hosted_signin::opened_connect_page;

/// Where the page's script starts an import of the Strava export.
const START: &str = "/providers/connect/import/strava_archive";

/// Where the page's script follows it.
const CURRENT: &str = "/providers/connect/import/strava_archive/current";

/// A server context whose imports serve the synthetic Strava export.
async fn importing_server() -> Arc<ServerContext> {
    let (imports, _) = imports_serving(strava_export());
    common::create_test_server_resources_with_archive_imports(imports)
        .await
        .expect("a server context")
}

/// The connect link-token a chat would send `athlete`.
fn connect_token(resources: &ServerContext, user_id: Uuid, tenant: TenantId) -> String {
    mint_connect_link_token(
        user_id,
        tenant.as_uuid(),
        "telegram",
        None,
        &resources.auth.admin_jwt_secret,
    )
    .expect("a connect token")
}

/// The import link-token the hosted page mints from `connect`, with `exp`
/// overriding the connect token's expiry when given.
fn import_token_from(resources: &ServerContext, connect: &str, exp: Option<i64>) -> String {
    let mut claims = verify_link_token(connect, &resources.auth.admin_jwt_secret, CONNECT_PROVIDER)
        .expect("the connect token verifies");
    if let Some(exp) = exp {
        claims.exp = exp;
    }
    mint_import_link_token(&claims, STRAVA_ARCHIVE, &resources.auth.admin_jwt_secret)
        .expect("an import token")
}

/// The import token `athlete`'s hosted page holds.
fn import_token(resources: &ServerContext, athlete: &Athlete) -> String {
    let connect = connect_token(resources, athlete.user_id, athlete.tenant);
    import_token_from(resources, &connect, None)
}

/// Follow the import with `token` until it is final.
async fn follow_until_final(resources: &Arc<ServerContext>, token: &str) -> Value {
    for _ in 0..200 {
        let (status, body) = call(resources, "GET", CURRENT, token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let state = body["import"]["status"].as_str().unwrap_or_default();
        if ["completed", "failed", "cancelled"].contains(&state) {
            return body["import"].clone();
        }
        time::sleep(StdDuration::from_millis(25)).await;
    }
    panic!("the import did not finish");
}

#[tokio::test]
async fn an_import_link_token_starts_and_follows_an_import() {
    let resources = importing_server().await;
    let athlete = seed_athlete(&resources, "hosted-import").await;
    let token = import_token(&resources, &athlete);

    let (status, started) = call(
        &resources,
        "POST",
        START,
        &token,
        Some(json!({ "url": LINK })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    assert!(
        started.get("url").is_none(),
        "the link is never served back"
    );

    let finished = follow_until_final(&resources, &token).await;
    assert_eq!(finished["status"], "completed", "{finished}");
    assert_eq!(finished["imported"], 2, "{finished}");
    assert_eq!(finished["history_held"], true, "{finished}");

    // The import is the athlete's own: their session in the app sees it.
    let (_, current) = call(
        &resources,
        "GET",
        "/api/imports/strava_archive/current",
        &athlete.token,
        None,
    )
    .await;
    assert_eq!(current["import"]["id"], finished["id"], "{current}");
}

#[tokio::test]
async fn an_import_link_token_waits_for_the_link_and_cancels() {
    let resources = importing_server().await;
    let athlete = seed_athlete(&resources, "hosted-await").await;
    let token = import_token(&resources, &athlete);

    let (status, waiting) = call(&resources, "POST", START, &token, None).await;
    assert_eq!(status, StatusCode::CREATED, "{waiting}");
    assert_eq!(waiting["status"], "awaiting_link", "{waiting}");
    let id = waiting["id"].as_str().expect("an id").to_owned();

    let (status, cancelled) = call(
        &resources,
        "POST",
        &format!("{START}/{id}/cancel"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["cancelled"], true, "{cancelled}");
    let (_, current) = call(&resources, "GET", CURRENT, &token, None).await;
    assert_eq!(current["import"]["status"], "cancelled", "{current}");
}

#[tokio::test]
async fn an_import_link_token_reads_no_report_and_deletes_nothing() {
    let resources = importing_server().await;
    let athlete = seed_athlete(&resources, "hosted-scope").await;
    let token = import_token(&resources, &athlete);
    let (status, started) = call(
        &resources,
        "POST",
        START,
        &token,
        Some(json!({ "url": LINK })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let finished = follow_until_final(&resources, &token).await;
    let id = finished["id"].as_str().expect("an id");

    let (report, body) = call(
        &resources,
        "GET",
        &format!("/api/imports/strava_archive/{id}/report"),
        &token,
        None,
    )
    .await;
    assert!(
        matches!(report, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "the import token reads no report: {report} {body}"
    );

    let (delete, body) = call(
        &resources,
        "DELETE",
        "/api/imports/strava_archive/data",
        &token,
        None,
    )
    .await;
    assert!(
        matches!(delete, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "the import token deletes nothing: {delete} {body}"
    );
    let held = resources
        .common
        .repos
        .activity_cache
        .held_user_provided(athlete.user_id, &athlete.tenant)
        .await
        .expect("the cache reads");
    assert_eq!(held, [STRAVA_ARCHIVE], "the imported history is still held");

    let (list, body) = call(&resources, "GET", "/api/imports", &token, None).await;
    assert!(
        matches!(list, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "no /api/imports route takes the import token: {list} {body}"
    );
    let (report, body) = call(
        &resources,
        "GET",
        &format!("/api/imports/strava_archive/{id}/report"),
        &athlete.token,
        None,
    )
    .await;
    assert_eq!(report, StatusCode::OK, "the session still reads it: {body}");
}

#[tokio::test]
async fn connect_provider_expired_and_other_source_tokens_are_refused() {
    let resources = importing_server().await;
    let athlete = seed_athlete(&resources, "hosted-foreign").await;
    let secret = &resources.auth.admin_jwt_secret;
    let connect = connect_token(&resources, athlete.user_id, athlete.tenant);
    let provider = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id: athlete.user_id,
            tenant_id: athlete.tenant.as_uuid(),
            provider: "sciotte",
            target: "strava",
            channel: "telegram",
            channel_thread: None,
        },
        secret,
    )
    .expect("a provider token");
    let expired = import_token_from(
        &resources,
        &connect,
        Some(Timestamp::now().epoch_seconds() - 3600),
    );
    let claims = verify_link_token(&connect, secret, CONNECT_PROVIDER).expect("verify");
    let other_source = mint_import_link_token(&claims, "garmin_archive", secret).expect("mint");

    for (what, token) in [
        ("connect", &connect),
        ("provider", &provider),
        ("expired", &expired),
        ("other source", &other_source),
        ("session", &athlete.token),
    ] {
        let (status, body) = call(
            &resources,
            "POST",
            START,
            token,
            Some(json!({ "url": LINK })),
        )
        .await;
        assert!(
            matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
            "a {what} token starts no hosted import: {status} {body}"
        );
        let (status, body) = call(&resources, "GET", CURRENT, token, None).await;
        assert!(
            matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
            "a {what} token follows no hosted import: {status} {body}"
        );
    }
    let (_, current) = call(
        &resources,
        "GET",
        "/api/imports/strava_archive/current",
        &athlete.token,
        None,
    )
    .await;
    assert_eq!(current["import"], Value::Null, "nothing started: {current}");

    let token = import_token(&resources, &athlete);
    let (status, body) = call(
        &resources,
        "POST",
        "/providers/connect/import/garmin_archive",
        &token,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a token minted for Strava's export starts no Garmin import: {body}"
    );
    let (status, _) = call(
        &resources,
        "POST",
        "/providers/connect/import/fitbit_archive",
        &token,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "only offered sources are importable"
    );
}

#[tokio::test]
async fn an_import_link_token_reaches_only_its_own_athletes_import() {
    let resources = importing_server().await;
    let owner = seed_athlete(&resources, "hosted-owner").await;
    let other = seed_athlete(&resources, "hosted-other").await;
    let owner_token = import_token(&resources, &owner);
    let other_token = import_token(&resources, &other);
    let (_, waiting) = call(&resources, "POST", START, &owner_token, None).await;
    let id = waiting["id"].as_str().expect("an id").to_owned();

    let (status, body) = call(
        &resources,
        "POST",
        &format!("{START}/{id}/cancel"),
        &other_token,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another athlete's import is not found: {body}"
    );
    let (_, theirs) = call(&resources, "GET", CURRENT, &other_token, None).await;
    assert_eq!(theirs["import"], Value::Null, "{theirs}");
    let (_, mine) = call(&resources, "GET", CURRENT, &owner_token, None).await;
    assert_eq!(mine["import"]["status"], "awaiting_link", "{mine}");

    // A link naming the athlete in a tenant they do not belong to acts there
    // on nothing.
    let foreign = connect_token(
        &resources,
        owner.user_id,
        TenantId::from_uuid(Uuid::new_v4()),
    );
    let foreign = import_token_from(&resources, &foreign, None);
    let (status, body) = call(&resources, "POST", START, &foreign, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn a_refused_link_answers_with_its_refusal_code() {
    let resources = importing_server().await;
    let athlete = seed_athlete(&resources, "hosted-refused").await;
    let token = import_token(&resources, &athlete);

    let (status, body) = call(
        &resources,
        "POST",
        START,
        &token,
        Some(json!({ "url": REFUSED_LINK })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("link_host_not_allowed:")),
        "the page reads the code the message leads with: {body}"
    );
}

/// A reason as `ArchiveImports::from_env` words a malformed fetch allowlist.
const DISABLED_REASON: &str = "export fetch client: ARCHIVE_FETCH_HOSTS: allowlist entry \
                               `s3.amazonaws.com/a/../b/` has an invalid path prefix";

#[tokio::test]
async fn a_server_without_imports_says_so_to_the_hosted_page() {
    let resources = common::create_test_server_resources_with_archive_imports(
        ArchiveImports::disabled(DISABLED_REASON),
    )
    .await
    .expect("a server context");
    let athlete = seed_athlete(&resources, "hosted-disabled").await;
    resources
        .common
        .repos
        .users
        .update_locale(athlete.user_id, "en")
        .await
        .expect("store the athlete's locale");
    let token = import_token(&resources, &athlete);

    let (status, body) = call(&resources, "GET", CURRENT, &token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false, "{body}");

    // Starting one is refused, and the admin's configuration that disabled
    // imports stays in the boot log: the athlete reads no part of it.
    let (status, body) = call(&resources, "POST", START, &token, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        !body.to_string().contains("ARCHIVE_FETCH_HOSTS"),
        "the disabled reason reached the athlete: {body}"
    );

    // The picker offers no import, and the page says imports do not run here.
    let connect = connect_token(&resources, athlete.user_id, athlete.tenant);
    let picker = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&connect)
    ))
    .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
    .await
    .text();
    assert!(
        !picker.contains("\"archive_url\""),
        "no card links an export: {picker}"
    );
    let (url, cookie) = opened_import_page(&resources, &athlete, None);
    let page = AxumTestRequest::get(&url)
        .header("cookie", &cookie)
        .header("accept-language", "en")
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await
        .text();
    assert!(
        page.contains("Importing your own data isn&#x27;t available here yet."),
        "the page says imports do not run here: {page}"
    );
    assert!(
        !page.contains("token: \""),
        "no import token is minted: {page}"
    );
}

#[tokio::test]
async fn the_picker_offers_the_import_beside_the_credential_connect() {
    let resources = importing_server().await;
    let athlete = seed_athlete(&resources, "hosted-picker").await;
    resources
        .common
        .repos
        .users
        .update_locale(athlete.user_id, "en")
        .await
        .expect("store the athlete's locale");
    let connect = connect_token(&resources, athlete.user_id, athlete.tenant);

    let picker = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&connect)
    ))
    .header("accept-language", "en")
    .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
    .await;
    assert_eq!(
        picker.status(),
        200,
        "the picker renders for a valid connect token"
    );
    let picker = picker.text();
    // Each card whose provider's export is imported here links the import
    // page by its source alone: the page opens from the session cookie, and
    // no URL the picker builds carries a token (carnet#1881).
    assert!(
        !picker.contains("token="),
        "no URL the picker builds carries a token: {picker}"
    );
    for source in ["strava_archive", "garmin_archive"] {
        let cards = picker_cards_of(&picker);
        let archive_url = cards
            .iter()
            .find_map(|card| {
                card["archive_url"]
                    .as_str()
                    .filter(|url| url.ends_with(&format!("&source={source}")))
            })
            .unwrap_or_default();
        assert!(
            archive_url.starts_with("/providers/connect/import?p="),
            "the {source} card links its export's import page: {picker}"
        );
    }
    assert!(
        picker.contains("\"importExportLink\":\"Have an export? Import it\""),
        "{picker}"
    );
    // Session reads are never retired: the Strava and Garmin cards stay, and the
    // credential sign-in stays offered beside the import.
    assert!(picker.contains("\"target\":\"strava\""), "{picker}");
    assert!(picker.contains("\"target\":\"garmin\""), "{picker}");
    assert!(picker.contains("\"kind\":\"credentials\""), "{picker}");
    assert!(picker.contains("id=\"phase-credentials\""), "{picker}");
}

#[tokio::test]
async fn the_import_page_carries_an_import_token_and_never_the_connect_token_to_its_script() {
    let resources = importing_server().await;
    let athlete = seed_athlete(&resources, "hosted-page").await;
    let connect = connect_token(&resources, athlete.user_id, athlete.tenant);
    let (url, cookie) = opened_connect_page(
        "/providers/connect/import",
        &connect,
        &resources.auth.admin_jwt_secret,
    );

    let page = AxumTestRequest::get(&url)
        .header("cookie", &cookie)
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    assert_eq!(
        page.status(),
        200,
        "the import page renders for a valid connect token"
    );
    let page = page.text();
    assert!(
        page.contains("<meta name=\"referrer\" content=\"no-referrer\">"),
        "the page sends no referrer carrying its link: {page}"
    );
    assert!(page.contains("source: \"strava_archive\""), "{page}");

    let script_token = page
        .split("token: \"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the script carries a token");
    assert_ne!(
        script_token, connect,
        "the script never holds the connect token"
    );
    let (status, body) = call(&resources, "GET", CURRENT, script_token, None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the page's token follows the import: {body}"
    );
    // The connect token appears nowhere: the Back link returns to the
    // picker, which re-opens from the session cookie.
    assert!(
        !page.contains(&connect),
        "the import page never embeds the connect link-token: {page}"
    );
    assert!(
        page.contains(r#"href="/providers/connect?p="#),
        "the Back link returns to the picker with no token: {page}"
    );

    // No page id, a page id this browser holds no session for, a cookie
    // holding the raw connect link: no import token.
    let page_id = url.split("?p=").nth(1).expect("a page id").to_owned();
    for (url, cookie) in [
        ("/providers/connect/import".to_owned(), cookie.clone()),
        (
            format!("/providers/connect/import?p={}", Uuid::new_v4()),
            cookie.clone(),
        ),
        (url.clone(), format!("dravr_connect_{page_id}={connect}")),
    ] {
        let page = AxumTestRequest::get(&url)
            .header("cookie", &cookie)
            .header("accept-language", "en")
            .send(AuthRoutes::routes(resources.auth_routes_context()))
            .await
            .text();
        assert!(
            !page.contains("token: \""),
            "no import token for {url}: {page}"
        );
    }
}

/// The page a card's export link opens is that source's: `?source=` names
/// it, its import token is minted for it alone, and the lines that name the
/// service are its own. An upload-only source, an unknown one, and a link
/// with none keep their pages: unavailable, unavailable, Strava's.
#[tokio::test]
async fn the_import_page_takes_its_source_from_the_link() {
    let resources = importing_server().await;
    let athlete = seed_athlete(&resources, "hosted-source").await;
    resources
        .common
        .repos
        .users
        .update_locale(athlete.user_id, "en")
        .await
        .expect("store the athlete's locale");
    let open = |source: Option<&str>| {
        let (url, cookie) = opened_import_page(&resources, &athlete, source);
        let resources = Arc::clone(&resources);
        async move {
            AxumTestRequest::get(&url)
                .header("cookie", &cookie)
                .send(AuthRoutes::routes(resources.auth_routes_context()))
                .await
                .text()
        }
    };
    let script_token = |page: &str| {
        page.split("token: \"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .map(str::to_owned)
    };

    let garmin = open(Some("garmin_archive")).await;
    assert!(garmin.contains("source: \"garmin_archive\""), "{garmin}");
    assert!(
        garmin.contains("https://www.garmin.com/account/datamanagement/exportdata/"),
        "the Garmin page opens Garmin's export request: {garmin}"
    );
    assert!(
        garmin.contains("Step 1 of 3 · Request your Garmin export"),
        "the Garmin page speaks of Garmin: {garmin}"
    );
    assert!(
        !garmin.contains("strava.com"),
        "the Garmin page never sends the athlete to Strava: {garmin}"
    );
    let token = script_token(&garmin).expect("the Garmin page carries an import token");
    let secret = &resources.auth.admin_jwt_secret;
    assert!(
        verify_import_link_token(&token, secret, "garmin_archive").is_ok(),
        "the token is minted for Garmin's export"
    );
    assert!(
        verify_import_link_token(&token, secret, "strava_archive").is_err(),
        "the Garmin page's token starts no Strava import"
    );
    let (status, body) = call(
        &resources,
        "GET",
        "/providers/connect/import/garmin_archive/current",
        &token,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the token follows the Garmin import: {body}"
    );

    let strava = open(None).await;
    assert!(strava.contains("source: \"strava_archive\""), "{strava}");
    assert!(strava.contains("Request your Strava export"), "{strava}");

    for refused in ["coros_archive", "fitbit_archive"] {
        let page = open(Some(refused)).await;
        assert!(
            script_token(&page).is_none(),
            "no import token for {refused}: {page}"
        );
        assert!(
            page.contains("available here yet"),
            "the {refused} page says it is not imported here: {page}"
        );
    }
}

/// The cards the picker page embeds, as its script reads them.
fn picker_cards_of(page: &str) -> Vec<Value> {
    let start = page.find("providers: ").expect("the page embeds its cards") + "providers: ".len();
    let json = &page[start..];
    let end = json.find(",\n").expect("the card list ends its line");
    serde_json::from_str(&json[..end]).expect("the embedded cards are JSON")
}

/// The import page for `source` (none: the link names no source) as the
/// browser that opened `athlete`'s fresh connect link reaches it: its URL,
/// naming the picker page by `?p=`, and that page's session cookie.
fn opened_import_page(
    resources: &ServerContext,
    athlete: &Athlete,
    source: Option<&str>,
) -> (String, String) {
    let connect = connect_token(resources, athlete.user_id, athlete.tenant);
    let path = source.map_or_else(
        || "/providers/connect/import".to_owned(),
        |source| format!("/providers/connect/import?source={source}"),
    );
    opened_connect_page(&path, &connect, &resources.auth.admin_jwt_secret)
}

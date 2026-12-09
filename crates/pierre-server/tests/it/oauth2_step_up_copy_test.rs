// ABOUTME: The step-up screen's own lines: its lifetime in the singular, its express consent naming its streams
// ABOUTME: And the hosted sign-in's reason before a step-up, on the plain, pushed and failed-password paths

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # Step-up copy (owl phase 5, slice 4b)
//!
//! The lines the step-up screen and the sign-in before it read: a one-hour
//! or one-day lifetime in the singular, an express-consent line naming only
//! the requested streams, and why the sign-in asks before a step-up.

use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::oauth2_grant_details_test::{
    app, challenge, fresh_state, register, request_query, world, World, REDIRECT,
};
use crate::oauth2_step_up_test::{
    approve_parent, authorize_details, authorize_one_off, declare_t2_host, hosted_sign_in,
    light_step_up, one_off_details, param,
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

// ============================================================================
// The step-up screen's own lines: its lifetime in the singular, its express
// consent naming its streams, and why the sign-in asks again (owl-finish
// LANDING items 4a, 4b and 13)
// ============================================================================

/// The singular lifetimes and the express line, as this section words them.
const STEP_UP_OWN_LINES: [(&str, &str); 3] = [
    (
        "oauth.stepUp.lastsHour",
        "Ends {0} hour after approval (test wording).",
    ),
    (
        "oauth.stepUp.lastsDay",
        "Ends {0} day after approval (test wording).",
    ),
    (
        "oauth.stepUp.express",
        "Requested (test wording): {2}. Choosing {0} consents to sharing it with {1}.",
    ),
];

/// The hosted sign-in's reason before a step-up, as this section words it.
const SIGN_IN_REASON: (&str, &str) = (
    "oauth.signIn.stepUpReason",
    "{0} asked for sensitive health data (test wording).",
);

/// Word `lines` in English and in the athlete's language.
fn word(world: &World, lines: &[(&str, &str)]) {
    let strings = &world.resources.mcp.messaging_strings_registry;
    for (key, line) in lines {
        let sha = format!("{:x}", Sha256::digest(line.as_bytes()));
        strings.update(key, "en", (*line).to_owned(), sha.clone());
        strings.update(key, &world.user.locale, (*line).to_owned(), sha);
    }
}

/// A one-off question about the athlete's labs, lasting `lifetime`.
fn one_off_details_lasting(world: &World, lifetime: &str) -> String {
    let details: Value = serde_json::from_str(&one_off_details(world)).unwrap();
    let mut details = details.as_array().unwrap().clone();
    details[1]["lifetime"] = json!(lifetime);
    Value::Array(details).to_string()
}

/// The step-up screen for `details`, the parent approved and the client a
/// T2 host, read under a hosted sign-in, with this section's lines
/// worded.
async fn step_up_screen(details: &(dyn Fn(&World) -> String + Sync)) -> (World, String) {
    let world = world().await;
    let client = register(&world).await;
    approve_parent(&world, &client).await;
    declare_t2_host(&world, &client).await;
    light_step_up(&world);
    word(&world, &STEP_UP_OWN_LINES);
    let screen =
        authorize_details(&world, &client, &hosted_sign_in(&world), &details(&world)).await;
    assert_eq!(screen.status(), 200, "{}", screen.body_text());
    let page = screen.body_text();
    assert!(
        page.contains("asks for a one-off look at your health records"),
        "bug: the step-up screen is not shown: {page}"
    );
    (world, page)
}

#[tokio::test]
async fn a_one_off_lasting_an_hour_says_one_hour() {
    let (_world, page) = step_up_screen(&one_off_details).await;
    assert!(
        page.contains("Ends 1 hour after approval (test wording)."),
        "bug: an hour-long one-off does not read in the singular: {page}"
    );
    assert!(!page.contains("1 hours"), "bug: \"1 hours\": {page}");
}

#[tokio::test]
async fn a_one_off_lasting_two_hours_keeps_the_plural() {
    let (world, page) = step_up_screen(&|world| one_off_details_lasting(world, "PT2H")).await;
    let plural = world.resources.mcp.messaging_strings_registry.render(
        "oauth.consent.grantLastsHours",
        &world.user.locale,
        &["2"],
    );
    assert!(!plural.is_empty(), "the pinned catalogue words the plural");
    assert!(
        page.contains(&plural),
        "bug: a two-hour one-off does not read the plural {plural:?}: {page}"
    );
    assert!(
        !page.contains("hour after approval (test wording)"),
        "bug: two hours read in the singular: {page}"
    );
}

#[tokio::test]
async fn a_one_off_lasting_a_day_says_one_day() {
    let (_world, page) = step_up_screen(&|world| one_off_details_lasting(world, "P1D")).await;
    assert!(
        page.contains("Ends 1 day after approval (test wording)."),
        "bug: a day-long one-off does not read in the singular: {page}"
    );
}

#[tokio::test]
async fn the_step_up_express_consent_names_only_the_streams_it_lists() {
    let (world, page) = step_up_screen(&one_off_details).await;
    let allow = world
        .resources
        .mcp
        .messaging_strings_registry
        .get("oauth.consent.allow", &world.user.locale);
    let express = format!(
        r#"Requested (test wording): Lab results (test wording). Choosing {allow} consents to sharing it with <span class="client">Grant details client</span>."#
    );
    assert!(
        page.contains(&express),
        "bug: the step-up's express consent does not name its streams ({express:?}): {page}"
    );
    // The general preset line names training, sleep and recovery data the
    // one-off does not ask for: the step-up screen never shows it.
    let general = world
        .resources
        .mcp
        .messaging_strings_registry
        .get("oauth.consent.expressPreset", &world.user.locale);
    let general_lead = general.split(". ").next().unwrap();
    assert!(!general_lead.is_empty(), "the pinned catalogue words it");
    assert!(
        !page.contains(general_lead),
        "bug: the step-up screen shows the general express line {general_lead:?}: {page}"
    );
}

#[tokio::test]
async fn an_unworded_step_up_express_line_leaves_the_general_one_and_the_step_up_on() {
    let world = world().await;
    let client = register(&world).await;
    approve_parent(&world, &client).await;
    declare_t2_host(&world, &client).await;
    light_step_up(&world);
    let strings = &world.resources.mcp.messaging_strings_registry;
    for (key, _) in STEP_UP_OWN_LINES {
        strings.update(key, "en", String::new(), String::new());
        strings.update(key, &world.user.locale, String::new(), String::new());
    }
    let screen = authorize_one_off(&world, &client, &hosted_sign_in(&world)).await;
    assert_eq!(
        screen.status(),
        200,
        "bug: the step-up went dark: {}",
        screen.body_text()
    );
    let page = screen.body_text();
    let general = strings.get("oauth.consent.expressPreset", &world.user.locale);
    let general_lead = general.split(". ").next().unwrap();
    assert!(
        page.contains(general_lead),
        "bug: an unworded step-up line left the screen without express consent: {page}"
    );
}

/// The hosted sign-in page the redirect `to_login` points at.
async fn follow_to_login(world: &World, to_login: &AxumTestResponse) -> String {
    let location = to_login
        .header("location")
        .unwrap_or_else(|| panic!("a redirect: {}", to_login.body_text()))
        .to_owned();
    assert!(location.starts_with("/oauth2/login"), "bug: {location}");
    let page = AxumTestRequest::get(&location)
        .send(app(&world.resources))
        .await;
    assert_eq!(page.status(), 200, "{}", page.body_text());
    page.body_text()
}

#[tokio::test]
async fn the_sign_in_before_a_step_up_says_the_app_asked_for_health_data() {
    let world = world().await;
    let client = register(&world).await;
    approve_parent(&world, &client).await;
    light_step_up(&world);
    word(&world, &[SIGN_IN_REASON]);
    // A browser signed in nowhere: a signed-in one goes straight to the
    // consent screen, where the passkey confirms (carnet#1849).
    let to_login = authorize_one_off(&world, &client, "").await;
    assert_eq!(to_login.status(), 303, "{}", to_login.body_text());
    let page = follow_to_login(&world, &to_login).await;
    assert!(
        page.contains(
            r#"<span class="client">Grant details client</span> asked for sensitive health data (test wording)."#
        ),
        "bug: the sign-in before a step-up does not say why it asks: {page}"
    );
    assert!(
        page.contains(r#"<input type="hidden" name="step_up" value="1">"#),
        "bug: the form drops the step-up's mark: {page}"
    );
}

#[tokio::test]
async fn a_sign_in_marked_as_a_step_ups_for_a_plain_request_says_nothing() {
    let world = world().await;
    let client = register(&world).await;
    light_step_up(&world);
    word(&world, &[SIGN_IN_REASON]);
    let query = request_query(&client, &fresh_state(), &[("step_up", "1")]);
    let page = AxumTestRequest::get(&format!("/oauth2/login?{query}"))
        .send(app(&world.resources))
        .await;
    assert_eq!(page.status(), 200, "{}", page.body_text());
    let page = page.body_text();
    assert!(
        !page.contains("asked for sensitive health data"),
        "bug: a mark alone made the page claim a step-up: {page}"
    );
    assert!(!page.contains(r#"name="step_up""#), "bug: {page}");
}

#[tokio::test]
async fn a_failed_password_before_a_step_up_comes_back_with_its_details_and_reason() {
    let world = world().await;
    let client = register(&world).await;
    light_step_up(&world);
    let details = one_off_details(&world);
    let challenge = challenge();
    let state = fresh_state();
    let form: Vec<(&str, &str)> = vec![
        ("client_id", client.id.as_str()),
        ("redirect_uri", REDIRECT),
        ("response_type", "code"),
        ("state", state.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("authorization_details", details.as_str()),
        ("step_up", "1"),
        ("email", world.user.email.as_str()),
        ("password", "not the password"),
    ];
    let refused = AxumTestRequest::post("/oauth2/login")
        .form(&form)
        .send(app(&world.resources))
        .await;
    assert_eq!(refused.status(), 401, "{}", refused.body_text());
    let page = refused.body_text();
    let href = page
        .split("href=\"")
        .filter_map(|rest| rest.split('"').next())
        .find(|href| href.starts_with("/oauth2/login?"))
        .unwrap_or_else(|| panic!("a retry link: {page}"))
        .replace("&amp;", "&");
    let retry = Url::parse(&format!("https://base.test{href}")).unwrap();
    let param = |name: &str| {
        retry
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    assert_eq!(
        param("authorization_details").as_deref(),
        Some(details.as_str()),
        "bug: the retry drops the request's details, so the one-off comes back as a plain request: {href}"
    );
    assert_eq!(
        param("step_up").as_deref(),
        Some("1"),
        "bug: the retry drops the step-up's mark: {href}"
    );
}

#[tokio::test]
async fn a_browser_signed_in_nowhere_is_told_why_before_a_step_up_too() {
    let world = world().await;
    let client = register(&world).await;
    light_step_up(&world);
    word(&world, &[SIGN_IN_REASON]);
    let to_login = authorize_one_off(&world, &client, "").await;
    assert_eq!(to_login.status(), 303, "{}", to_login.body_text());
    let page = follow_to_login(&world, &to_login).await;
    assert!(
        page.contains("asked for sensitive health data (test wording)."),
        "bug: the first sign-in before a step-up does not say why it asks: {page}"
    );
}

#[tokio::test]
async fn a_pushed_step_up_is_resolved_from_the_store_for_its_sign_in_reason() {
    let world = world().await;
    let client = register(&world).await;
    approve_parent(&world, &client).await;
    light_step_up(&world);
    word(&world, &[SIGN_IN_REASON]);
    let details = one_off_details(&world);
    let challenge = challenge();
    let state = fresh_state();
    let pushed = AxumTestRequest::post("/oauth2/par")
        .form(&[
            ("client_id", client.id.as_str()),
            ("client_secret", client.secret.as_str()),
            ("response_type", "code"),
            ("redirect_uri", REDIRECT),
            ("state", state.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("authorization_details", details.as_str()),
        ])
        .send(app(&world.resources))
        .await;
    assert_eq!(pushed.status(), 201, "{}", pushed.body_text());
    let request_uri = serde_json::from_str::<Value>(&pushed.body_text()).unwrap()["request_uri"]
        .as_str()
        .unwrap()
        .to_owned();
    // A pushed request names only its client and request_uri (RFC 9126).
    let query = format!(
        "client_id={}&request_uri={}",
        urlencoding::encode(&client.id),
        urlencoding::encode(&request_uri)
    );
    let to_login = AxumTestRequest::get(&format!("/oauth2/authorize?{query}"))
        .send(app(&world.resources))
        .await;
    assert_eq!(to_login.status(), 303, "{}", to_login.body_text());
    assert_eq!(
        param(&to_login, "request_uri"),
        request_uri,
        "bug: the sign-in redirect drops the pushed request_uri"
    );
    let page = follow_to_login(&world, &to_login).await;
    assert!(
        page.contains(
            r#"<span class="client">Grant details client</span> asked for sensitive health data (test wording)."#
        ),
        "bug: a pushed step-up's sign-in does not say why it asks: {page}"
    );
}

// ABOUTME: Pins GET /.well-known/apple-app-site-association: its JSON, its content type, no redirect (carnet#2062)
// ABOUTME: And that the claim matches the athlete-room link the coach's morning brief carries, and nothing else
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::helpers::axum_test::AxumTestRequest;

use axum::http::StatusCode;
use serde_json::{json, Value};

use pierre_mcp_server::routes::app_site_association::AppSiteAssociationRoutes;

async fn served() -> (Option<String>, Value) {
    let response = AxumTestRequest::get("/.well-known/apple-app-site-association")
        .send(AppSiteAssociationRoutes::routes())
        .await
        .assert_status(StatusCode::OK);
    let content_type = response.header("content-type").map(str::to_owned);
    (content_type, response.json())
}

/// The bytes iOS reads: the team and bundle of Dravr's app, the room only.
#[tokio::test]
async fn the_document_claims_the_athlete_room_for_the_ios_app() {
    let (content_type, body) = served().await;
    assert_eq!(content_type.as_deref(), Some("application/json"));
    assert_eq!(
        body,
        json!({
            "applinks": {
                "details": [{
                    "appIDs": ["RGDD7MLAK7.ai.dravr.app"],
                    "components": [{
                        "/": "/",
                        "#": "home/athlete/*",
                        "comment": "An athlete's room, as the coach's morning brief links it"
                    }]
                }]
            }
        })
    );
}

/// Apple's `components` matching for the one entry: the path equals `/` and
/// the fragment starts with the claimed prefix (`*` is any run of characters).
fn claimed(body: &Value, url: &str) -> bool {
    let component = &body["applinks"]["details"][0]["components"][0];
    let fragment_glob = component["#"].as_str().expect("a fragment matcher");
    let prefix = fragment_glob
        .strip_suffix('*')
        .expect("a trailing wildcard");
    let rest = url
        .strip_prefix("https://app.dravr.ai")
        .expect("a link on the web host");
    let (path, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    path == component["/"].as_str().expect("a path matcher") && fragment.starts_with(prefix)
}

/// The brief's link (`{frontend_url}/#home/athlete/<id>`, pinned in the
/// routine brief suite) opens the app; the rest of the web app does not.
#[tokio::test]
async fn only_the_briefs_athlete_links_are_claimed() {
    let (_, body) = served().await;
    let athlete = "5f0c7f4e-2d4b-4b8e-9f7a-0b6a3c1d2e3f";
    assert!(claimed(
        &body,
        &format!("https://app.dravr.ai/#home/athlete/{athlete}")
    ));
    assert!(claimed(
        &body,
        &format!("https://app.dravr.ai/#home/athlete/{athlete}/plan")
    ));
    assert!(!claimed(&body, "https://app.dravr.ai/#home"));
    assert!(!claimed(&body, "https://app.dravr.ai/#settings"));
    assert!(!claimed(&body, "https://app.dravr.ai/"));
    assert!(!claimed(
        &body,
        &format!("https://app.dravr.ai/dashboard#home/athlete/{athlete}")
    ));
}

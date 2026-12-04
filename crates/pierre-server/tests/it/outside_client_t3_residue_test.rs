// ABOUTME: Over REST an outside client reads no title of an in-app thread and no onboarding coverage drawn from memory
// ABOUTME: The athlete's own app session is the control: it reads both, unchanged
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#1982, residue of carnet#1966: the agent's memory (T3) is first-party
//! only, so an outside client (an API key here) reads nothing built from it.
//! An in-app thread's title is drawn from turns built on that memory, so the
//! conversation list shows an outside client the row with an empty title;
//! its own API-key thread keeps its title. Onboarding status reports pillar
//! coverage read from that memory, which an outside client would read as a
//! zero, so the route refuses it as Home does.

use std::sync::Arc;

use axum::http::StatusCode;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_mcp_server::routes::onboarding::OnboardingRoutes;
use serde_json::Value;

use crate::common::{self, create_api_key_thread, create_test_server_resources};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::coach_roster_fixtures::{person, Person};

/// The in-app thread's title: never shown to an outside client.
const APP_TITLE: &str = "Knee pain after the long run";

/// The thread the API key opened: its own, title and all.
const KEY_TITLE: &str = "Script thread";

struct World {
    res: Arc<ServerContext>,
    athlete: Person,
    /// The whole `authorization` value of an API key the athlete holds.
    api_key: String,
    app_thread: String,
    key_thread: String,
}

impl World {
    async fn new() -> Self {
        let res = create_test_server_resources().await.unwrap();
        let athlete = person(&res, "ada@outside-residue.test", "Ada Athlete").await;
        let api_key = common::issue_test_api_key(&res.agent.database, athlete.id, "script")
            .await
            .unwrap();
        let tenant = athlete.tenant;
        let app_thread = res
            .common
            .repos
            .chat
            .create_conversation(
                &athlete.id.to_string(),
                tenant,
                APP_TITLE,
                "mock-model",
                None,
                None,
            )
            .await
            .unwrap()
            .id;
        let key_thread = create_api_key_thread(&res, athlete.id, tenant, KEY_TITLE)
            .await
            .unwrap();
        Self {
            res,
            athlete,
            api_key,
            app_thread,
            key_thread,
        }
    }

    /// Each listed thread's title, by id, as `authorization` reads the list.
    async fn titles(&self, authorization: &str) -> Vec<(String, String)> {
        let response = AxumTestRequest::get("/api/chat/conversations?limit=50")
            .header("authorization", authorization)
            .send(ChatRoutes::routes(Arc::clone(&self.res)))
            .await;
        let status = response.status_code();
        let body: Value = serde_json::from_str(&response.body_text()).unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        body["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|conv| {
                (
                    conv["id"].as_str().unwrap().to_owned(),
                    conv["title"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn title_of<'a>(titles: &'a [(String, String)], id: &str) -> &'a str {
        titles.iter().find(|(listed, _)| listed == id).map_or_else(
            || panic!("thread {id} is not listed: {titles:?}"),
            |(_, title)| title.as_str(),
        )
    }

    async fn onboarding_status(&self, authorization: &str) -> (StatusCode, Value) {
        let response = AxumTestRequest::get("/api/me/onboarding-status")
            .header("authorization", authorization)
            .send(OnboardingRoutes::routes(Arc::clone(&self.res)))
            .await;
        let status = response.status_code();
        let text = response.body_text();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }
}

#[tokio::test]
async fn an_outside_client_reads_no_title_of_an_in_app_thread() {
    let w = World::new().await;

    let app = w.titles(&w.athlete.auth).await;
    assert_eq!(
        World::title_of(&app, &w.app_thread),
        APP_TITLE,
        "the athlete's app reads its thread's title"
    );

    let outside = w.titles(&w.api_key).await;
    assert_eq!(
        World::title_of(&outside, &w.app_thread),
        "",
        "bug: an API key read the title of a thread opened in the app"
    );
    assert_eq!(
        World::title_of(&outside, &w.key_thread),
        KEY_TITLE,
        "the API key reads its own thread's title"
    );
}

#[tokio::test]
async fn onboarding_status_is_refused_to_an_outside_client() {
    let w = World::new().await;

    let (status, body) = w.onboarding_status(&w.athlete.auth).await;
    assert_eq!(status, StatusCode::OK, "the app reads its status: {body}");
    assert!(body["pillars_covered"].is_u64(), "{body}");

    let (status, body) = w.onboarding_status(&w.api_key).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "bug: an API key read coverage drawn from the agent's memory: {body}"
    );
    assert!(
        body.to_string().contains("UnavailableOverTransport"),
        "refused as Home refuses it: {body}"
    );
}

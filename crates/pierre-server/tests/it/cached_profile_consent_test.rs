// ABOUTME: A profile served from the cache answers to the athlete's AI consent and names its source, as a live read does
// ABOUTME: A Garmin profile from the cache marks what is derived from it, and is refused once the consent is withdrawn

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `get_athlete` on a cached Garmin profile (carnet#2141).
//!
//! A reply names the provider data it drew on, and that is how a members-only
//! answer is kept out of a Slack channel. The cache is read before any
//! provider is asked, so it asks for the consent, and records it, itself.

#![cfg(all(feature = "provider-garmin", feature = "provider-sciotte"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::collections::BTreeSet;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use dravr_tronc::mcp::schema::ToolResponse;
use dravr_tronc::mcp::tool::{McpTool, ToolContext};
use pierre_cache::{CacheKey, CacheResource};
use pierre_core::constants::oauth::providers::{GARMIN, SCIOTTE_GARMIN};
use pierre_core::models::{Athlete, UserOAuthToken};
use pierre_core::transport::Transport;
use pierre_providers::ai_scope::{
    ai_read, names_members_only, serve_over, tracking, with_ai_consent, Provenance,
};
use pierre_tool_runtime::implementations::athlete_stats::GetAthleteTool;
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::json;

use crate::common::create_test_server_resources;
use crate::helpers::coach_roster_fixtures::person;

const USERNAME: &str = "cached_garmin_rider";

/// A model's `get_athlete` on a Garmin profile held in the cache, with the AI
/// consent of `withheld` withheld; the result and what it was derived from.
async fn cached_profile_read(withheld: BTreeSet<String>) -> (ToolResponse, Provenance) {
    let resources = create_test_server_resources().await.unwrap();
    let rider = person(&resources, "rider@cached-profile.example.com", "Riley").await;
    resources
        .common
        .repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken::new(
            rider.id,
            rider.tenant.to_string(),
            SCIOTTE_GARMIN.to_owned(),
            "test_access_token".to_owned(),
            None,
            Some(Timestamp::now() + Elapsed::hours(1)),
            None,
        ))
        .await
        .unwrap();
    let state: Arc<dyn ToolRuntime> = resources.clone();
    state
        .cache()
        .set(
            &CacheKey::new(
                rider.tenant,
                rider.id,
                SCIOTTE_GARMIN.to_owned(),
                CacheResource::AthleteProfile,
            ),
            &Athlete {
                active_streak: None,
                created_at: None,
                id: "2141".to_owned(),
                username: USERNAME.to_owned(),
                firstname: None,
                lastname: None,
                profile_picture: None,
                provider: SCIOTTE_GARMIN.to_owned(),
                sex: None,
            },
            CacheResource::AthleteProfile.recommended_ttl(),
        )
        .await
        .unwrap();

    let caller = ToolContext::new()
        .with_user(rider.id.to_string())
        .with_tenant(rider.tenant.to_string())
        .with_auth_method("jwt_bearer");
    let derived = Provenance::new();
    let read = GetAthleteTool.execute(&state, &caller, json!({ "provider": GARMIN }));
    let (response, _) = serve_over(
        Transport::WebApp,
        with_ai_consent(withheld, tracking(derived.clone(), ai_read(read))),
    )
    .await;
    (response, derived)
}

/// What a turn derives from a cached Garmin profile names Garmin, so a
/// private answer drawn from it alone is known to be members-only.
#[tokio::test]
async fn a_cached_garmin_profile_names_its_source() {
    let (response, derived) = cached_profile_read(BTreeSet::new()).await;

    let served = format!("{:?}", response.structured_content);
    assert!(
        !response.is_error && served.contains(USERNAME),
        "test setup bug: the cached profile was not served: {served}"
    );
    let sources = derived.consent_sources();
    assert!(
        names_members_only(&sources),
        "bug: what is derived from a cached Garmin profile does not say it is members-only: {sources:?}"
    );
}

/// A profile cached before the athlete withdrew their Garmin AI consent is
/// not handed to a model from the cache.
#[tokio::test]
async fn a_cached_profile_is_withheld_once_its_ai_consent_is_withdrawn() {
    let (response, _) = cached_profile_read(BTreeSet::from([GARMIN.to_owned()])).await;

    let served = format!("{response:?}");
    assert!(
        response.is_error && !served.contains(USERNAME),
        "bug: a model read a cached Garmin profile with no Garmin AI consent: {served}"
    );
}

// ABOUTME: Shared test helpers and utilities for integration tests
// ABOUTME: Exports synthetic data generation and common test utilities
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

/// An admin confirming a console action with a passkey.
pub(crate) mod admin_step_up;
pub(crate) mod agent_fixtures;
/// A local Sign in with Apple: token, key and revocation endpoints
pub(crate) mod apple_oidc;
pub(crate) mod axum_test;
/// The billing switch, opened or closed as an admin does.
pub(crate) mod billing_switch;
/// Workspaces, the messaging bots they hold and the chats linked through them.
#[cfg(feature = "client-messaging")]
pub(crate) mod channel_bots;
pub(crate) mod chat_scenario;
/// A local stand-in for the Cloud Tasks API that records every task it is handed.
pub(crate) mod cloud_tasks_stub;
/// Coaches, athletes, coached groups, cached sessions and plans for the coach roster suites.
#[cfg(feature = "tools-groups")]
pub(crate) mod coach_roster_fixtures;
#[cfg(feature = "client-messaging")]
pub(crate) mod command_e2e;
/// The consent screen's hidden fields and the review digest an approval echoes.
pub(crate) mod consent_form;
/// The dravr-contremaitre tree the build compiled against, found without cargo.
pub(crate) mod contremaitre_checkout;
/// Every date in a response body with its path, and the seeding the response date goldens share.
pub(crate) mod date_golden;
/// An admin approving a CLI login on its page, with a passkey.
pub(crate) mod device_approval;
/// Providers that hang, a `WhatsApp` athlete and the outbound ledger, for the
/// suites that interrupt a live turn (drain, watchdog).
#[cfg(feature = "client-messaging")]
pub(crate) mod drained_turn;
/// The first-party sign-in: authorization code + PKCE through the hosted login page.
#[cfg(feature = "protocol-rest")]
pub(crate) mod first_party_sign_in;
/// The athlete's Garmin AI consent, without which no model reads Garmin data.
pub(crate) mod garmin_consent;
/// Google's OpenID Connect token endpoint and signing keys, for the hosted Google sign-in.
pub(crate) mod google_oidc;
/// A Google-shaped signing identity: openssl key + certificate, tokens minted with it.
pub(crate) mod google_token;
/// History-walk rows written straight into the job ledger, owed or walked.
pub(crate) mod history_walk_ledger;
pub(crate) mod hosted_signin;
/// Identity Toolkit and the metadata token endpoint, for the account-deletion suites.
pub(crate) mod identity_toolkit_stub;
/// An admin's live support session on the athlete an ordinary session names.
pub(crate) mod impersonation;
/// Answers the turn's language-classification call so a scripted mock keeps
/// its script for the turn.
pub(crate) mod language_classification;
/// The chat link page past its sign-in: the link of the reader's own it starts.
pub(crate) mod link_page;
/// The offline adapter factory with its linking origin at a stand-in.
#[cfg(feature = "client-messaging")]
pub(crate) mod linking_at;
/// The live lanes' waits and per-turn usage reads (contremaitre overlay, turn wait, `llm_usage`).
pub(crate) mod live_lane;
/// The live lanes' seeding mechanics (athletes, onboarding, recipes, groups, run schedules).
pub(crate) mod live_seed;
pub(crate) mod messaging_eval;
#[cfg(feature = "client-messaging")]
pub(crate) mod messaging_webhooks;
pub(crate) mod notify_capture;
/// A test athlete's soft passkey, and the consent screen's passkey
/// confirmation of a step-up or agent-write approval (carnet#1849).
pub(crate) mod passkey;
/// A group's room transcript read as one viewer, under the one read rule.
#[allow(dead_code)]
pub(crate) mod room_reads;
/// A real adapter with only its outbound sends captured, for tests that
/// drive the webhook route and must not depend on reaching a channel's API.
/// It lives in `common`, which builds every test context on it.
#[cfg(feature = "client-messaging")]
pub(crate) use crate::common::offline_channel;
/// A model that records every request it is sent, for tests that assert on
/// what a turn put on the wire.
pub(crate) mod recording_llm;
pub(crate) mod sciotte_mock;
/// A bot check that answers as told, the account an address holds, the work a route leaves behind.
pub(crate) mod sign_up;
/// A provider key stood in by an account answering from memory, served over
/// every transport.
pub(crate) mod stand_in_provider;
/// The session cookie of the browser a connect was started from.
pub(crate) mod starter_browser;
/// A live Strava API grant (token row and connection) for a seeded athlete.
pub(crate) mod strava_grant;
pub(crate) mod synthetic_data;
/// A served tool list with every `def_hash` checked, then set aside for comparison.
pub(crate) mod tool_def_hash;

// ABOUTME: GitHub webhook handler for push events with HMAC-SHA256 verification
// ABOUTME: Queues the selective prompt sync a push owes as its own Cloud Tasks delivery, or runs it in-process locally
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Contremaitre push webhook
//!
//! GitHub pushes each commit to the dravr-contremaitre repository here, and
//! wants an answer within ten seconds. The push is verified, its changed
//! catalogue paths collected, and the answer sent before any of them is read.
//!
//! The API has CPU only while a request is in flight (ADR-037), so the
//! selective sync a push owes cannot run on a task spawned past the answer:
//! it would stall, and die with a reaped instance. Where turns run on Cloud
//! Tasks it is queued as one task per push, named for the push's head commit
//! so a GitHub redelivery is the same task, and Cloud Tasks delivers
//! `POST /internal/contremaitre/sync`, which syncs inside that request
//! (carnet#1920). In-process (locally), or when the queue refuses the task,
//! the sync runs on the drain-tracked spawner. Either way the sync updates
//! the instance it runs on; the contremaitre poll brings every other instance
//! to the same head.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use pierre_core::constant_time::{is_unset_secret, matches_configured_secret};
use pierre_core::errors::AppResult;
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;
use crate::services::cloud_tasks::TaskCreated;
use crate::services::turn_runner::CloudTasksRunner;

use pierre_contremaitre::config::ContremaitreConfig;
use pierre_contremaitre::errors::ContremaitreError;
use pierre_contremaitre::sync::{selective_sync, ContremaitreRegistries};

/// The path Cloud Tasks delivers a queued selective sync to.
const SYNC_PATH: &str = "/internal/contremaitre/sync";

/// The longest piece of the head commit a task id carries: a SHA-1 commit id
/// is 40 hex characters, a SHA-256 one 64.
const TASK_HEAD_MAX: usize = 64;

/// Mount the contremaitre webhook route and, where Cloud Tasks delivers, the
/// request each queued sync runs in.
pub fn routes(resources: Arc<ServerContext>) -> Router {
    let router = Router::new().route("/webhooks/contremaitre", post(handle_contremaitre_webhook));
    let router = if resources.common.turn_runner.cloud_tasks().is_some() {
        // `SYNC_PATH`, spelled out: the route scan reads only literal paths.
        router.route("/internal/contremaitre/sync", post(deliver_sync))
    } else {
        router
    };
    router.with_state(resources)
}

/// GitHub push event payload (only the fields we need).
#[derive(Deserialize)]
struct PushEvent {
    /// The full git ref (e.g., "refs/heads/main")
    #[serde(rename = "ref")]
    git_ref: String,
    /// The commit the ref points to after the push: the same in every
    /// delivery of one push, GitHub's redeliveries included.
    #[serde(default)]
    after: String,
    /// List of commits in this push
    #[serde(default)]
    commits: Vec<PushCommit>,
}

/// A single commit in a push event.
#[derive(Deserialize)]
struct PushCommit {
    /// Files added in this commit
    #[serde(default)]
    added: Vec<String>,
    /// Files modified in this commit
    #[serde(default)]
    modified: Vec<String>,
    /// Files removed in this commit
    #[serde(default)]
    removed: Vec<String>,
}

/// Helper to verify HMAC signature and extract payload.
fn verify_and_parse_event(
    secret: &str,
    signature: &str,
    body: &[u8],
) -> Result<PushEvent, StatusCode> {
    if let Err(e) = verify_github_signature(secret, signature, body) {
        warn!(error = %e, "Contremaitre webhook signature verification failed");
        return Err(StatusCode::UNAUTHORIZED);
    }

    match serde_json::from_slice(body) {
        Ok(e) => Ok(e),
        Err(e) => {
            warn!(error = %e, "Failed to parse contremaitre webhook payload");
            Err(StatusCode::BAD_REQUEST)
        }
    }
}

/// One push's selective sync, as it is queued and delivered: the changed
/// catalogue paths it reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct QueuedSync {
    /// The changed paths under the synced catalogue folders.
    paths: Vec<String>,
}

/// The task id of the sync a push whose head commit is `head` owes.
///
/// Every delivery of one push names one task, so a GitHub redelivery is
/// deduplicated by the queue. Cloud Tasks ids take letters, digits, `-` and
/// `_`; a push naming no usable head commit gets a task of its own.
fn sync_task_id(head: &str) -> String {
    let head: String = head
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(TASK_HEAD_MAX)
        .collect();
    if head.is_empty() {
        format!("contremaitre-sync-{}", Uuid::new_v4().simple())
    } else {
        format!("contremaitre-sync-{head}")
    }
}

/// Helper to filter and collect changed prompt paths.
fn collect_changed_paths(event: &PushEvent) -> Vec<String> {
    let mut changed_paths = HashSet::new();
    for commit in &event.commits {
        changed_paths.extend(commit.added.iter().cloned());
        changed_paths.extend(commit.modified.iter().cloned());
        changed_paths.extend(commit.removed.iter().cloned());
    }

    changed_paths
        .into_iter()
        .filter(|p| {
            p.starts_with("prompts/")
                || p.starts_with("tools/")
                || p.starts_with("evidence/")
                || p.starts_with("config/")
                || p.starts_with("strings/")
        })
        .collect()
}

/// Handle an incoming GitHub webhook push event.
///
/// 1. Verifies the HMAC-SHA256 signature from the `X-Hub-Signature-256` header
/// 2. Parses the push event payload
/// 3. Filters: only processes pushes to the configured branch
/// 4. Extracts changed file paths from all commits
/// 5. Queues the selective sync as its own delivery, or runs it in-process
///    locally (see the module docs)
/// 6. Returns 200 OK without awaiting the sync (GitHub webhook timeout is 10
///    seconds)
///
/// # Errors
///
/// Returns an error if the webhook is not properly configured.
/// Check that the push event targets the configured branch.
/// Returns `Ok(())` if it does, or `Err(status)` to short-circuit the handler.
fn check_branch_match(event: &PushEvent, expected_branch: &str) -> Result<(), StatusCode> {
    let expected_ref = format!("refs/heads/{expected_branch}");
    if event.git_ref == expected_ref {
        Ok(())
    } else {
        info!(
            "Contremaitre webhook ignored (ref: {}, expected: {})",
            event.git_ref, expected_ref
        );
        Err(StatusCode::OK)
    }
}

/// Sync `paths` from `config`'s store into this instance's registries,
/// logging the outcome.
async fn run_selective_sync(
    resources: &ServerContext,
    config: &ContremaitreConfig,
    paths: &[String],
) -> Result<(), ContremaitreError> {
    let store = config.store();
    let synced = selective_sync(
        ContremaitreRegistries {
            registry: &resources.mcp.prompt_registry,
            tool_desc_registry: &resources.mcp.tool_description_registry,
            evidence_registry: &resources.mcp.evidence_registry,
            cageux_config_registry: &resources.fitness.cageux_config_registry,
            messaging_strings_registry: &resources.mcp.messaging_strings_registry,
            persona_contract_registry: &resources.fitness.persona_contract_registry,
            training_catalogue_registry: &resources.mcp.training_catalogue_registry,
        },
        store.as_ref(),
        paths,
    )
    .await;
    match &synced {
        Ok(_) => info!(
            backend = store.backend_label(),
            "Contremaitre selective sync completed"
        ),
        Err(e) => warn!(error = %e, "Contremaitre selective sync failed"),
    }
    synced.map(drop)
}

/// Run the sync of `paths` in this process, on the drain-tracked spawner,
/// after the answer: where turns run in-process, and where the queue refused
/// the task. With CPU only while a request is in flight it may stall until
/// the next request; the contremaitre poll reaches the same head regardless.
fn spawn_selective_sync(resources: &Arc<ServerContext>, paths: Vec<String>) {
    let spawned = Arc::clone(resources);
    resources.common.turns.clone().spawn(Box::pin(async move {
        if let Some(config) = spawned.mcp.contremaitre_config.as_ref() {
            // The outcome is logged inside; nothing awaits it here.
            drop(run_selective_sync(&spawned, config, &paths).await);
        }
    }));
}

/// Queue the sync of `paths` as the task of the push whose head commit is
/// `head`, delivered to [`SYNC_PATH`]; a task the queue refuses runs in this
/// process instead.
async fn enqueue_selective_sync(
    resources: &Arc<ServerContext>,
    runner: &CloudTasksRunner,
    head: &str,
    paths: Vec<String>,
) {
    let task = sync_task_id(head);
    let body = json!(QueuedSync {
        paths: paths.clone()
    });
    match runner.enqueue_internal(&task, SYNC_PATH, body, None).await {
        Ok(TaskCreated::Created) => info!(task = %task, "Contremaitre selective sync queued"),
        Ok(TaskCreated::AlreadyQueued) => {
            info!(task = %task, "Contremaitre selective sync already queued for this push");
        }
        Err(e) => {
            warn!(task = %task, error = %e, "Cloud Tasks refused the contremaitre sync; running it in this process");
            spawn_selective_sync(resources, paths);
        }
    }
}

/// Extract the `X-Hub-Signature-256` header value, or empty string if missing.
fn extract_signature_header(headers: &HeaderMap) -> &str {
    headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// Verify signature, parse event, check branch, and return the push's head
/// commit with its changed paths.
/// Returns `Err(status)` to short-circuit the handler.
fn prepare_sync_paths(
    config: &ContremaitreConfig,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<(String, Vec<String>), StatusCode> {
    let signature = extract_signature_header(headers);
    let event = verify_and_parse_event(&config.webhook_secret, signature, body)?;
    check_branch_match(&event, &config.branch)?;
    let paths = collect_changed_paths(&event);
    Ok((event.after, paths))
}

/// Process the webhook after configuration has been verified.
/// Returns the status code to send back to GitHub.
async fn process_webhook(
    resources: &Arc<ServerContext>,
    config: &ContremaitreConfig,
    headers: &HeaderMap,
    body: &Bytes,
) -> StatusCode {
    let (head, filtered_paths) = match prepare_sync_paths(config, headers, body) {
        Ok(push) => push,
        Err(status) => return status,
    };

    if filtered_paths.is_empty() {
        info!("Contremaitre webhook ignored (no prompt files changed)");
        return StatusCode::OK;
    }

    info!(
        changed_count = filtered_paths.len(),
        "Contremaitre webhook triggered selective sync"
    );

    match resources.common.turn_runner.cloud_tasks() {
        Some(runner) => enqueue_selective_sync(resources, runner, &head, filtered_paths).await,
        None => spawn_selective_sync(resources, filtered_paths),
    }
    StatusCode::OK
}

async fn handle_contremaitre_webhook(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let start = Instant::now();

    let Some(config) = resources.mcp.contremaitre_config.as_ref() else {
        warn!("Contremaitre webhook received but not configured");
        return StatusCode::SERVICE_UNAVAILABLE;
    };

    let status = process_webhook(&resources, config, &headers, &body).await;

    info!(
        elapsed_ms = start.elapsed().as_millis(),
        "Contremaitre webhook processed"
    );

    status
}

/// `POST /internal/contremaitre/sync`: sync the changed paths the body names
/// into this instance's registries, inside this request.
///
/// Answers 200 whatever the sync did, so the task closes: a failed sync is
/// logged, and the contremaitre poll reaches the same head without the queue
/// repeating a read that just failed; an instance with contremaitre off has
/// nothing to sync.
///
/// # Errors
///
/// 401 for a missing or refused token; 400 for a body that is not a queued
/// sync.
async fn deliver_sync(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(queued): Json<QueuedSync>,
) -> AppResult<impl IntoResponse> {
    verified_runner(&resources, &headers, "contremaitre sync").await?;
    let Some(config) = resources.mcp.contremaitre_config.as_ref() else {
        warn!("Contremaitre sync delivered but contremaitre is not configured; nothing synced");
        return Ok((StatusCode::OK, Json(json!({ "status": "unconfigured" }))));
    };
    let status = match run_selective_sync(&resources, config, &queued.paths).await {
        Ok(()) => "synced",
        Err(_) => "failed",
    };
    Ok((StatusCode::OK, Json(json!({ "status": status }))))
}

/// Verify GitHub webhook HMAC-SHA256 signature.
///
/// GitHub sends `X-Hub-Signature-256: sha256=<hex_encoded_hmac>`. This function
/// computes the HMAC-SHA256 of the request body using the webhook secret and
/// verifies it matches using constant-time comparison.
///
/// An unset `secret` (empty or whitespace only, `is_unset_secret`) rejects
/// every request, as the startup warning for an unset
/// `CONTREMAITRE_WEBHOOK_SECRET` says: anyone can compute an HMAC under the
/// empty key or a lone newline, so a signature made with it proves no one.
///
/// # Errors
///
/// Returns an error if the secret is unset, or the signature is invalid or
/// malformed.
pub fn verify_github_signature(
    secret: &str,
    signature: &str,
    body: &[u8],
) -> Result<(), ContremaitreError> {
    if is_unset_secret(secret.as_bytes()) {
        return Err(ContremaitreError::SignatureVerification);
    }

    // Signature format: "sha256=<hex>"
    let hex_sig = signature
        .strip_prefix("sha256=")
        .ok_or(ContremaitreError::SignatureVerification)?;

    // Compute HMAC-SHA256
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let expected_sig = hmac::sign(&key, body);
    let expected_hex = hex::encode(expected_sig.as_ref());

    matches_configured_secret(expected_hex.as_bytes(), hex_sig.as_bytes())
        .ok_or(ContremaitreError::SignatureVerification)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "6113728f27ae82c7b1a177c8d03f9e96e0adf246";

    /// Every delivery of one push names one task, so the queue drops a
    /// GitHub redelivery; another push is a task of its own.
    #[test]
    fn one_push_names_one_task() {
        assert_eq!(
            sync_task_id(HEAD),
            format!("contremaitre-sync-{HEAD}"),
            "bug: the task id does not name the push's head commit"
        );
        assert_eq!(
            sync_task_id(HEAD),
            sync_task_id(HEAD),
            "bug: a redelivery of one push names another task"
        );
        assert_ne!(
            sync_task_id(HEAD),
            sync_task_id("0d1e7a5c3b0f4b1e9a8c7d6e5f4a3b2c1d0e9f8a"),
            "bug: two pushes share one task"
        );
    }

    /// A push naming no usable head still gets a task Cloud Tasks accepts,
    /// one of its own each time.
    #[test]
    fn a_push_without_a_head_gets_a_task_of_its_own() {
        let first = sync_task_id("");
        assert_ne!(
            first,
            sync_task_id("/// ..."),
            "bug: two pushes without a head share one task"
        );
        for id in [first, sync_task_id(&"ab/".repeat(100))] {
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "bug: a task id holds a character Cloud Tasks refuses: {id}"
            );
            assert!(
                id.len() <= "contremaitre-sync-".len() + TASK_HEAD_MAX,
                "bug: a task id is not bounded: {id}"
            );
        }
    }

    /// The head commit is read off the push, and the changed paths keep only
    /// the synced catalogue folders.
    #[test]
    fn a_push_names_its_head_and_its_catalogue_paths() {
        let event: PushEvent = serde_json::from_value(json!({
            "ref": "refs/heads/main",
            "after": HEAD,
            "commits": [
                { "added": ["prompts/a.md"], "modified": ["README.md"], "removed": [] },
                { "added": [], "modified": ["strings/en.json"], "removed": ["tools/x.md"] },
            ],
        }))
        .unwrap();
        assert_eq!(event.after, HEAD, "bug: the push's head commit is not read");
        let mut paths = collect_changed_paths(&event);
        paths.sort();
        assert_eq!(
            paths,
            vec!["prompts/a.md", "strings/en.json", "tools/x.md"],
            "bug: a path outside the catalogue is synced, or one inside is dropped"
        );
    }

    /// What the delivery route receives is what was queued.
    #[test]
    fn a_queued_sync_round_trips_through_its_body() {
        let queued = QueuedSync {
            paths: vec!["prompts/a.md".to_owned()],
        };
        let received: QueuedSync = serde_json::from_value(json!(&queued)).unwrap();
        assert_eq!(received, queued, "bug: the sync body does not round-trip");
    }
}

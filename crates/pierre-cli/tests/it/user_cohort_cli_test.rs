// ABOUTME: `user cohort set|unset|list|backfill` through the real binary, against a stand-in server (carnet#2026)
// ABOUTME: Pins the request each verb sends — method, path, body — and what the listing prints

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The cohort commands are thin clients of the admin API, so what they owe
//! is the request. Each test runs the binary against the one-request
//! stand-in of the signup-code suite, naming the account by id so no lookup
//! request comes first.

use serde_json::{json, Value};
use uuid::Uuid;

use super::signup_code_cli_test::{run, ServerStandIn};

#[test]
fn set_posts_the_end_and_note_to_the_membership_path() {
    let user_id = Uuid::new_v4();
    let server = ServerStandIn::serve(json!({
        "success": true,
        "message": "a@example.com is in the alpha cohort through 2027-02-28",
        "data": { "user_id": user_id, "cohort": "alpha", "until": "2027-02-28", "active": true }
    }));
    let output = run(
        &server,
        &[
            "user",
            "cohort",
            "set",
            &user_id.to_string(),
            "alpha",
            "--until",
            "2027-02-28",
            "--note",
            "beta list",
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = server.sent();
    assert_eq!(
        sent.request_line,
        format!("POST /admin/users/{user_id}/cohorts/alpha HTTP/1.1")
    );
    let body = sent.body.expect("set sends a body");
    assert_eq!(body["until"], "2027-02-28");
    assert_eq!(body["note"], "beta list");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("through 2027-02-28"),
        "the server's sentence is printed"
    );
}

#[test]
fn set_without_until_leaves_the_end_to_the_server() {
    let user_id = Uuid::new_v4();
    let server = ServerStandIn::serve(json!({ "success": true, "message": "ok" }));
    let output = run(
        &server,
        &["user", "cohort", "set", &user_id.to_string(), "alpha"],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = server.sent().body.expect("set sends a body");
    assert_eq!(
        body["until"],
        Value::Null,
        "no --until: the server takes the cohort's configured end date"
    );
}

#[test]
fn unset_deletes_the_membership_path() {
    let user_id = Uuid::new_v4();
    let server = ServerStandIn::serve(json!({
        "success": true,
        "message": format!("User {user_id} removed from the alpha cohort"),
        "data": { "removed": true }
    }));
    let output = run(
        &server,
        &["user", "cohort", "unset", &user_id.to_string(), "alpha"],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        server.sent().request_line,
        format!("DELETE /admin/users/{user_id}/cohorts/alpha HTTP/1.1")
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("removed from the alpha cohort"));
}

#[test]
fn list_reads_the_cohort_and_prints_each_member() {
    let server = ServerStandIn::serve(json!({
        "success": true,
        "message": "2 member(s) of the alpha cohort, 1 active",
        "data": {
            "cohort": "alpha",
            "members": [
                { "email": "a@example.com", "user_id": "u1", "until": "2027-01-31", "active": true },
                { "email": "b@example.com", "user_id": "u2", "until": null, "active": false }
            ],
            "total": 2,
            "active": 1
        }
    }));
    let output = run(&server, &["user", "cohort", "list", "alpha"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        server.sent().request_line,
        "GET /admin/cohorts/alpha HTTP/1.1"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("a@example.com"), "{stdout}");
    assert!(stdout.contains("2027-01-31"), "{stdout}");
    assert!(stdout.contains("no end"), "{stdout}");
}

#[test]
fn backfill_posts_the_segment_and_the_dry_run_flag() {
    let server = ServerStandIn::serve(json!({
        "success": true,
        "message": "Dry run: 3 account(s) active since 2026-09-01 would join the alpha cohort",
        "data": { "eligible": 4, "already_members": 1, "would_grant": 3, "granted": null }
    }));
    let output = run(
        &server,
        &[
            "user",
            "cohort",
            "backfill",
            "--cohort",
            "alpha",
            "--until",
            "2027-01-31",
            "--active-since",
            "2026-09-01",
            "--created-before",
            "2026-12-15",
            "--dry-run",
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = server.sent();
    assert_eq!(
        sent.request_line,
        "POST /admin/cohorts/alpha/backfill HTTP/1.1"
    );
    let body = sent.body.expect("backfill sends a body");
    assert_eq!(body["until"], "2027-01-31");
    assert_eq!(body["active_since"], "2026-09-01");
    assert_eq!(body["created_before"], "2026-12-15");
    assert_eq!(body["dry_run"], true);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("would join the alpha cohort"),
        "the server's sentence is printed"
    );
}

#[test]
fn backfill_without_dry_run_or_created_before_sends_a_real_run() {
    let server = ServerStandIn::serve(json!({ "success": true, "message": "ok" }));
    let output = run(
        &server,
        &[
            "user",
            "cohort",
            "backfill",
            "--cohort",
            "alpha",
            "--until",
            "none",
            "--active-since",
            "2026-09-01",
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = server.sent().body.expect("backfill sends a body");
    assert_eq!(body["until"], "none");
    assert_eq!(body["created_before"], Value::Null);
    assert_eq!(
        body["include_pending"], false,
        "no --include-pending: Active accounts only"
    );
    assert_eq!(body["dry_run"], false, "no --dry-run: the server writes");
}

#[test]
fn backfill_include_pending_sends_the_flag() {
    let server = ServerStandIn::serve(json!({
        "success": true,
        "message": "Dry run: 5 account(s) active since 2025-01-01, pending included (2 pending)",
        "data": { "eligible": 5, "pending": 2, "include_pending": true, "granted": null }
    }));
    let output = run(
        &server,
        &[
            "user",
            "cohort",
            "backfill",
            "--cohort",
            "alpha",
            "--until",
            "2027-01-31",
            "--active-since",
            "2025-01-01",
            "--created-before",
            "2026-12-20",
            "--include-pending",
            "--dry-run",
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = server.sent().body.expect("backfill sends a body");
    assert_eq!(
        body["include_pending"], true,
        "bug: --include-pending is not sent to the server"
    );
    assert_eq!(
        body["created_before"], "2026-12-20",
        "bug: the created-before day is not sent with --include-pending"
    );
    assert_eq!(
        body["active_since"], "2025-01-01",
        "bug: the active-since day is not sent"
    );
    assert_eq!(body["dry_run"], true, "bug: --dry-run is not sent");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("pending included"),
        "the server's sentence is printed"
    );
}

// ABOUTME: PostgreSQL-lane test for who reaches an agent — the reach predicates bind uuid and boolean columns there
// ABOUTME: Runs the same matrix the SQLite lane runs, so the two engines cannot answer a reader differently
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `PostgreSQL` agent-reach test.
//
// This `//!` must precede the crate-level `#![cfg]`: when the feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so without
// a surviving crate doc the command-line `-D warnings` trips `missing_docs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "postgresql")]

use pierre_test_support::db::create_test_db;

use crate::agent_access_regression_test::assert_reach_matrix;

/// `agent_assignments.user_id` is a `uuid` on PG and `is_member` a boolean:
/// the reach predicate, the readability predicate and every write behind them
/// answer each reader as they do on `SQLite`.
#[tokio::test]
async fn test_pg_only_the_owner_and_an_assigned_mate_reach_a_private_agent() {
    let database = create_test_db().await.unwrap();
    assert_reach_matrix(&database).await;
}

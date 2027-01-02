// ABOUTME: What the sign-up suites share: a bot check that answers as told, the account an address holds, the mails a route leaves behind
// ABOUTME: POST /api/auth/register names no account that waits on something, so a test reads it from the database by address
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(dead_code)]

use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use pierre_auth::human_check::{HumanCheck, HumanCheckVerdict};
use pierre_core::models::User;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::resources::ServerContext;

/// The site key of [`FakeCheck`].
pub(crate) const TEST_SITE_KEY: &str = "1x00000000000000000000AA";

/// A bot check whose every token gets `verdict`.
struct FakeCheck {
    verdict: HumanCheckVerdict,
}

#[async_trait]
impl HumanCheck for FakeCheck {
    fn site_key(&self) -> &str {
        TEST_SITE_KEY
    }

    async fn verify(&self, _token: &str, _remote_ip: Option<IpAddr>) -> HumanCheckVerdict {
        self.verdict
    }
}

/// `resources` with a bot check answering `verdict` on its sign-up form: what
/// activation on a proven address needs.
pub(crate) fn with_bot_check(
    resources: &ServerContext,
    verdict: HumanCheckVerdict,
) -> Arc<ServerContext> {
    let mut checked = resources.clone();
    checked.auth.human_check = Some(Arc::new(FakeCheck { verdict }));
    Arc::new(checked)
}

/// The account registered at `email`.
pub(crate) async fn account_at(resources: &ServerContext, email: &str) -> User {
    resources
        .common
        .repos
        .users
        .get_by_email(email)
        .await
        .expect("the users table reads")
        .expect("the address has an account")
}

/// Wait until the work the auth routes left behind their answers is done:
/// the mails, and the links and codes stored for them.
pub(crate) async fn settle(resources: &ServerContext) {
    let background = resources.auth_routes_context().background;
    background.close();
    background.wait().await;
    background.reopen();
}

/// Run one schema statement, so a test can have the store fail a read and
/// then recover.
pub(crate) async fn alter_store(resources: &ServerContext, statement: &'static str) {
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(statement)
                .execute(db.pool())
                .await
                .expect("the statement runs");
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(statement)
                .execute(db.pool())
                .await
                .expect("the statement runs");
        }
    }
}

/// Makes every read of an account's session cut-off fail.
pub(crate) const HIDE_SESSION_CUTOFF: &str =
    "ALTER TABLE users RENAME COLUMN sessions_end_before TO sessions_end_hidden";

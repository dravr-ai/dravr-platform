// ABOUTME: The request budget an athlete's scheduled health sync is counted in, resolved without a refresh
// ABOUTME: Read before a pass so a spent background share stands the pass down before it asks for anything

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_providers::request_budget::RequestBudget;
use uuid::Uuid;

use super::{token_tenant_id, PierreSyncStorage, Serving};

impl PierreSyncStorage {
    /// The request budget `user_id`'s `provider` sync is counted in: the
    /// budget of the token row that serves the provider for them, read
    /// through the runtime's refresher without refreshing the token
    /// (carnet#2112).
    ///
    /// `None` when that cannot be told: a user id that is not a UUID, no row
    /// of their own (a coach's link serves them, or nothing does), a row the
    /// pushes feed, no refresher installed yet, a store that cannot be read,
    /// or a token nothing counts. The pass then runs as it always did, every
    /// request admitted on its own.
    pub(crate) async fn request_budget_of(
        &self,
        user_id: &str,
        provider: &str,
    ) -> Option<RequestBudget> {
        let user_uuid = user_id.parse::<Uuid>().ok()?;
        let refresher = self.refresher.get()?;
        let Ok(Serving::Token(token)) = self.serving_token(user_uuid, provider).await else {
            return None;
        };
        let tenant = token_tenant_id(&token).ok()?;
        refresher
            .request_budget(user_uuid, tenant, &token.provider)
            .await
    }
}

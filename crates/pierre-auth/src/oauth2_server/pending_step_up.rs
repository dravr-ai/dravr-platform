// ABOUTME: Records the in-app step-up ask a curable refusal leaves for the athlete: one recorder every refusal site calls
// ABOUTME: A failure is logged and never changes the refusal; the caller links the ask only when one was recorded (carnet#1833)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The in-app step-up ask (carnet#1833).
//!
//! An outside app refused a call the athlete could cure (a one-off read of
//! T2 streams, or an agent write to a stream it has no live write child
//! for) leaves an ask the athlete approves in the Dravr app with a passkey.
//! Each of the four refusal sites (`/mcp`'s auth hook and the dispatch
//! chokepoint, for reads and writes) records it here, under the token's own
//! parent grant. A refused retry records the same ask again: the store
//! unions the streams and moves its expiry.
//!
//! Recording is best-effort: an ask that could not be stored leaves the
//! refusal exactly as it was without one, and the caller then offers no
//! link to it.

use dravr_tronc::dates::Timestamp;
use pierre_database::repositories::{NewPendingStepUp, PendingStepUpRepository};
use tracing::{debug, info, warn};

/// What a refusal records: the store's own [`NewPendingStepUp`].
pub type PendingAsk<'ask> = NewPendingStepUp<'ask>;

/// Record `ask`, refused at `now`; the ask's id when it is stored.
///
/// `None` when the store refused it (the parent is not a live read grant of
/// the same user, tenant and client) or failed, which is logged: the caller
/// then refuses as it would with no in-app path, never linking an ask that
/// does not exist.
pub async fn record_ask(
    repository: &dyn PendingStepUpRepository,
    ask: &PendingAsk<'_>,
    now: Timestamp,
) -> Option<String> {
    match repository.record_pending_step_up(ask, now).await {
        Ok(Some(id)) => {
            info!(
                ask_id = %id,
                user_id = ask.user_id,
                client_id = ask.client_id,
                kind = ask.kind.as_str(),
                tool_name = ask.tool_name,
                "In-app step-up ask recorded"
            );
            Some(id)
        }
        Ok(None) => {
            debug!(
                user_id = ask.user_id,
                client_id = ask.client_id,
                kind = ask.kind.as_str(),
                "In-app step-up ask not recorded: the parent is not a live read grant of this app"
            );
            None
        }
        Err(error) => {
            warn!(
                user_id = ask.user_id,
                client_id = ask.client_id,
                kind = ask.kind.as_str(),
                %error,
                "In-app step-up ask could not be recorded; the refusal offers no in-app approval"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{Mutex, PoisonError};

    use async_trait::async_trait;
    use pierre_core::errors::{AppError, AppResult};
    use pierre_core::models::PendingStepUpKind;
    use pierre_database::repositories::PendingStepUp;

    /// A store that records the asks it is given, or fails every call.
    #[derive(Default)]
    struct Store {
        failing: bool,
        recorded: Mutex<Vec<(String, Vec<String>, String)>>,
    }

    #[async_trait]
    impl PendingStepUpRepository for Store {
        async fn record_pending_step_up(
            &self,
            ask: &NewPendingStepUp<'_>,
            _now: Timestamp,
        ) -> AppResult<Option<String>> {
            if self.failing {
                return Err(AppError::database("the store is down"));
            }
            let mut recorded = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
            recorded.push((
                ask.parent_grant_id.to_owned(),
                ask.streams.to_vec(),
                ask.tool_name.to_owned(),
            ));
            Ok(Some(format!("ask-{}", recorded.len())))
        }

        async fn list_live_pending_step_ups(
            &self,
            _user_id: &str,
            _tenant_id: &str,
            _now: Timestamp,
        ) -> AppResult<Vec<PendingStepUp>> {
            Ok(Vec::new())
        }

        async fn get_pending_step_up(
            &self,
            _id: &str,
            _user_id: &str,
            _tenant_id: &str,
            _now: Timestamp,
        ) -> AppResult<Option<PendingStepUp>> {
            Ok(None)
        }

        async fn delete_pending_step_up(
            &self,
            _id: &str,
            _user_id: &str,
            _tenant_id: &str,
        ) -> AppResult<bool> {
            Ok(false)
        }

        async fn delete_pending_step_ups_for_client(
            &self,
            _user_id: &str,
            _tenant_id: &str,
            _client_id: &str,
            _kind: PendingStepUpKind,
        ) -> AppResult<u64> {
            Ok(0)
        }
    }

    fn ask(streams: &[String]) -> PendingAsk<'_> {
        PendingAsk {
            tenant_id: "tenant",
            user_id: "user",
            client_id: "client",
            parent_grant_id: "parent",
            kind: PendingStepUpKind::OneOffRead,
            streams,
            tool_name: "get_health_records",
        }
    }

    #[tokio::test]
    async fn a_refusal_records_its_ask_under_the_parent() {
        let store = Store::default();
        let streams = vec!["labs.summary".to_owned()];
        let id = record_ask(&store, &ask(&streams), Timestamp::now()).await;
        assert_eq!(
            id.as_deref(),
            Some("ask-1"),
            "bug: the ask was not recorded"
        );
        let recorded = store
            .recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(
            recorded,
            vec![(
                "parent".to_owned(),
                streams,
                "get_health_records".to_owned(),
            )],
            "bug: the ask was recorded with other terms"
        );
    }

    #[tokio::test]
    async fn a_store_failure_is_swallowed_and_names_no_ask() {
        let store = Store {
            failing: true,
            ..Store::default()
        };
        let streams = vec!["labs.summary".to_owned()];
        assert_eq!(
            record_ask(&store, &ask(&streams), Timestamp::now()).await,
            None,
            "bug: a failed record named an ask the athlete could not find"
        );
    }
}

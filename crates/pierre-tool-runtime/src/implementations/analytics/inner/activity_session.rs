// ABOUTME: The whole session an analysed activity is a piece of, merged from the athlete's stored rows
// ABOUTME: An activity recorded in one stays as it was read; one a device split carries its other pieces
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::iter;
use std::sync::Arc;

use dravr_tronc::dates::Elapsed;
use pierre_core::models::{Activity, TenantId};
use pierre_providers::ai_scope;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use tracing::warn;
use uuid::Uuid;

use crate::activity_detail_store::keep_asked_read;
use crate::runtime::ToolRuntime;

/// How far on either side of an activity its session's other pieces and
/// copies are read: pieces follow each other within minutes, so half a day
/// holds any session around the one asked for.
const SESSION_REACH: Elapsed = Elapsed::hours(12);

/// The most stored rows read around one activity.
const ROW_LIMIT: i64 = 200;

/// Whose stored rows an activity's session is read from.
#[derive(Clone, Copy)]
pub(super) struct StoredRows<'req> {
    /// The runtime holding the store.
    resources: &'req Arc<dyn ToolRuntime>,
    /// The athlete.
    user_uuid: Uuid,
    /// The tenant they are read in.
    tenant: TenantId,
}

impl<'req> StoredRows<'req> {
    /// The stored rows of `user_uuid` in `tenant`; `None` for a request naming
    /// no tenant, under which no row is read.
    pub(super) fn of(
        resources: &'req Arc<dyn ToolRuntime>,
        user_uuid: Uuid,
        tenant: Option<&str>,
    ) -> Option<Self> {
        let tenant = TenantId::parse_str(tenant?).ok()?;
        Some(Self {
            resources,
            user_uuid,
            tenant,
        })
    }

    /// Keep what the analysis read of `activity` from `provider` found, and
    /// score the athlete's stored days again when the keep changed the
    /// figures its row is scored on (`activity_detail_store::keep_asked_read`).
    pub(super) async fn keep_read(self, provider: &str, activity: &Activity) {
        keep_asked_read(
            self.resources,
            self.tenant,
            self.user_uuid,
            provider,
            activity,
        )
        .await;
    }

    /// The session `activity` belongs to when it was recorded in pieces,
    /// `activity` itself when it was recorded in one.
    ///
    /// A device that splits a ride leaves one row per piece, and the activity
    /// list and the training load show the session they make
    /// ([`merge_duplicates`]). An analysis asked for by one of their ids reads
    /// that session too, so the ride has one distance and one TSS wherever the
    /// athlete meets it. `activity` is the copy just read, so it stands for
    /// its own stored row.
    ///
    /// A store that cannot be read is logged and leaves `activity` as it is.
    pub(super) async fn whole_session(self, activity: Activity) -> Activity {
        let length = i64::try_from(activity.duration_seconds()).unwrap_or(i64::MAX);
        let start = activity.start_date();
        let stored = self
            .resources
            .repos()
            .activity_cache
            .get_cached_activities(
                self.user_uuid,
                &self.tenant,
                None,
                start - SESSION_REACH,
                start + Elapsed::seconds(length.min(SESSION_REACH.num_seconds())) + SESSION_REACH,
                ROW_LIMIT,
            )
            .await;
        let rows = match stored {
            Ok(rows) => rows,
            Err(e) => {
                warn!(
                    user_id = %self.user_uuid,
                    error = %e,
                    "activity analysis: the rows around the activity are unreadable; \
                     reading it as one recording"
                );
                return activity;
            }
        };
        // The rows reach the model through the session, so each provider's AI
        // terms hold on them before the merge, as on every list read.
        let others = ai_scope::filter_activities(self.resources.provider_registry().as_ref(), rows)
            .into_iter()
            .filter(|row| row.id() != activity.id() || row.provider() != activity.provider());
        let (sessions, report) = merge_duplicates(
            iter::once(activity.clone()).chain(others).collect(),
            &DedupConfig::from_env(),
        );
        report
            .groups
            .iter()
            .find(|group| group.fragment_ids.iter().any(|id| id == activity.id()))
            .and_then(|group| {
                sessions
                    .into_iter()
                    .find(|session| session.id() == group.canonical_id)
            })
            .filter(|session| !session.pieces().is_empty())
            .unwrap_or(activity)
    }
}

// ABOUTME: The two activity deletions of the barrage-backed store, run once owed: a provider's erase and an upload's discard
// ABOUTME: The platform's rows go in one transaction, then barrage's record; a re-run finds what the last run left (carnet#2034)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::slice;

use dravr_barrage::{ActivityId, Scope, SourceKey};
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use tracing::warn;
use uuid::Uuid;

use super::{bare_record, record_of, store_error, BarrageLiveStore};
use crate::activity_cache_sink::erase_activities;

impl BarrageLiveStore {
    /// [`LiveActivityStore::erase`]'s deletion itself, once it is owed:
    /// `provider`'s `activity_id_text`, which the store names `source`'s `id`.
    pub(super) async fn erase_now(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        activity_id_text: &str,
        source: SourceKey,
        id: &ActivityId,
    ) -> AppResult<bool> {
        let scope = Scope::new(tenant_id.as_uuid(), user_id);
        let held = self
            .records
            .get(&scope, source, id)
            .await
            .map_err(|e| store_error(source, &e))?;
        // A copy the cache served before barrage held the provider's reads
        // is remembered all the same, so no later read brings it back. A
        // cached row that cannot be read (it no longer decodes) is
        // remembered from the bare id below and erased all the same: the
        // provider's deletion never needs the row to decode.
        let remembered = match &held {
            Some(record) => Some(record.clone()),
            None => match self
                .repos
                .activity_cache
                .get_cached_activity(user_id, &tenant_id, provider, activity_id_text)
                .await
            {
                Ok(cached) => cached
                    .and_then(|activity| record_of(scope, source, &activity, Timestamp::now())),
                Err(e) => {
                    warn!(%user_id, source = provider, activity_id = activity_id_text, error = %e, "deleted activity's cached row unreadable; remembered from its bare id");
                    None
                }
            },
        };
        let found = remembered.is_some();
        // A deletion that arrives before any read of the activity — a
        // webhook outrunning the sync — is remembered from the bare id, so
        // the read that follows is refused too.
        let record = match remembered {
            Some(record) => record,
            None => bare_record(scope, source, id.clone(), provider)?,
        };
        // Remembered first, as barrage's own erasure does: from here no read
        // stores it again, so what the erasure stops serving stays stopped.
        self.records
            .remember_erased(&scope, &record, &[])
            .await
            .map_err(|e| store_error(source, &e))?;
        // The provider deleted it: its cached row and what is kept beside it
        // go in one transaction. A failure leaves it served whole, best and
        // all, and a repeated erase of the same key, finding the row, erases
        // it; past it, nothing of the activity is served.
        erase_activities(&self.repos, tenant_id, user_id, source, slice::from_ref(id))
            .await
            .map_err(|e| store_error(source, &e))?;
        if held.is_some() {
            self.ingest
                .delete(&scope, source, slice::from_ref(id))
                .await
                .map_err(|e| store_error(source, &e))?;
        }
        Ok(found)
    }

    /// [`LiveActivityStore::discard`]'s deletion itself: `source`'s activity
    /// `id`.
    pub(super) async fn discard_now(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        source: SourceKey,
        id: &ActivityId,
    ) -> AppResult<bool> {
        let scope = Scope::new(tenant_id.as_uuid(), user_id);
        // The athlete deleted the file: its cached row and what is kept
        // beside it go in one transaction, after its gear, whose failed
        // release stops it before anything goes. A failure leaves the
        // activity whole for the athlete's retry. A write taken back or a
        // window evicted keeps its rows for the read that brings the
        // activity again (`discard_record`).
        erase_activities(&self.repos, tenant_id, user_id, source, slice::from_ref(id))
            .await
            .map_err(|e| store_error(source, &e))?;
        let held = self
            .records
            .get(&scope, source, id)
            .await
            .map_err(|e| store_error(source, &e))?
            .is_some();
        if held {
            self.ingest
                .delete(&scope, source, slice::from_ref(id))
                .await
                .map_err(|e| store_error(source, &e))?;
        }
        Ok(held)
    }
}

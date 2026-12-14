// ABOUTME: Intervals.icu record of a planned session done, and import of another service's recordings — manual activities through the bulk create
// ABOUTME: Inherent methods on IntervalsIcuProvider; a create that comes back unpaired is paired by a second call (carnet#2013, carnet#2104)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The requests behind
//! [`FitnessProvider::record_completed_session`](crate::core::FitnessProvider::record_completed_session)
//! for Intervals.icu: `POST /activities/manual/bulk` at the athlete's path,
//! keyed by the activity's `external_id` so a second record of a session
//! updates the first, with `paired_event_id`; and `PUT /activity/{id}` when
//! the create comes back unpaired. Verified live on 2026-12-06: the create
//! pairs on its own.
//!
//! [`FitnessProvider::import_activities`](crate::core::FitnessProvider::import_activities)
//! goes through the same bulk create, every recording in one call, each keyed
//! by the source it came from and its id there (carnet#2104).

use reqwest::StatusCode;
use serde_json::json;

use super::{brand, send_traced, CallAuth, IntervalsIcuProvider, Target};
use crate::core::CredentialKind;
use crate::errors::{AppError, AppResult, ErrorCode};
use crate::intervals_icu_calendar::{
    completed_activity_body, event_id_segment, imported_activity_body, RecordedActivity,
};
use crate::models::{CompletedSession, ImportedActivity};

impl IntervalsIcuProvider {
    /// [`FitnessProvider::record_completed_session`](crate::core::FitnessProvider::record_completed_session):
    /// one manual activity through the bulk create, which upserts on the
    /// activity's `external_id`, paired with its planned event. When the
    /// create comes back unpaired, a second call pairs it.
    ///
    /// # Errors
    ///
    /// Returns the delegated-write refusal, a malformed event id, the
    /// transport failure, [`Self::record_refusal`] for a refused call, or the
    /// decode failure.
    pub(super) async fn record_completed(&self, session: &CompletedSession) -> AppResult<String> {
        self.refuse_delegated_write()?;
        let event_id = event_id_segment(&session.planned_event_id)?;
        let auth = self.require_credentials().await?;
        let url = self.athlete_url(&auth, "/activities/manual/bulk");
        let req = auth
            .authorize(self.http.post(&url))?
            .header("Accept", "application/json")
            .json(&json!([completed_activity_body(session, event_id)]));
        self.admit_request().await?;
        let response = send_traced(req, "record_completed_session", &url)
            .await
            .map_err(|e| {
                AppError::external_service(
                    "intervals_icu",
                    format!("record_completed_session: {e}"),
                )
            })?;
        if !response.status().is_success() {
            return Err(self.record_refusal(&auth, response.status(), "record_completed_session"));
        }
        let created: Vec<RecordedActivity> = response.json().await.map_err(|e| {
            AppError::external_service(
                "intervals_icu",
                format!("record_completed_session decode: {e}"),
            )
        })?;
        let activity = created.into_iter().next().ok_or_else(|| {
            AppError::external_service(
                "intervals_icu",
                "record_completed_session: the create returned no activity",
            )
        })?;
        if activity.paired_event_id != Some(event_id) {
            self.pair_activity(&auth, &activity.id, event_id).await?;
        }
        Ok(activity.id)
    }

    /// [`FitnessProvider::import_activities`](crate::core::FitnessProvider::import_activities):
    /// every recording in one bulk create, which upserts on each activity's
    /// `external_id`, each paired with the planned event it names. One that
    /// comes back unpaired is paired by a second call.
    ///
    /// # Errors
    ///
    /// Returns the delegated-write refusal, a malformed event id, the
    /// transport failure, [`Self::record_refusal`] for a refused call, the
    /// decode failure, or an answer that leaves a recording out.
    pub(super) async fn import_recorded(
        &self,
        activities: &[ImportedActivity],
    ) -> AppResult<Vec<String>> {
        self.refuse_delegated_write()?;
        if activities.is_empty() {
            return Ok(Vec::new());
        }
        let mut bodies = Vec::with_capacity(activities.len());
        let mut events = Vec::with_capacity(activities.len());
        for activity in activities {
            let event_id = activity
                .planned_event_id
                .as_deref()
                .map(event_id_segment)
                .transpose()?;
            bodies.push(imported_activity_body(activity, event_id));
            events.push(event_id);
        }
        let auth = self.require_credentials().await?;
        let url = self.athlete_url(&auth, "/activities/manual/bulk");
        let req = auth
            .authorize(self.http.post(&url))?
            .header("Accept", "application/json")
            .json(&bodies);
        self.admit_request().await?;
        let response = send_traced(req, "import_activities", &url)
            .await
            .map_err(|e| {
                AppError::external_service("intervals_icu", format!("import_activities: {e}"))
            })?;
        if !response.status().is_success() {
            return Err(self.record_refusal(&auth, response.status(), "import_activities"));
        }
        let created: Vec<RecordedActivity> = response.json().await.map_err(|e| {
            AppError::external_service("intervals_icu", format!("import_activities decode: {e}"))
        })?;
        let mut ids = Vec::with_capacity(activities.len());
        let sent = activities.iter().zip(events).enumerate();
        for (index, (activity, event_id)) in sent {
            // Each answer is matched by its key, or by its place when the
            // answer leaves keys out: the bulk create answers in order.
            let key = activity.record_key();
            let recorded: &RecordedActivity = created
                .iter()
                .find(|made| made.external_id.as_deref() == Some(key.as_str()))
                .or_else(|| created.get(index).filter(|made| made.external_id.is_none()))
                .ok_or_else(|| {
                    AppError::external_service(
                        "intervals_icu",
                        format!("import_activities: the create returned no activity for {key}"),
                    )
                })?;
            if let Some(event_id) = event_id {
                if recorded.paired_event_id != Some(event_id) {
                    self.pair_activity(&auth, &recorded.id, event_id).await?;
                }
            }
            ids.push(recorded.id.clone());
        }
        Ok(ids)
    }

    /// A refused record of a session done or import. A 403 to the athlete's own OAuth
    /// grant is Dravr's grant asking no permission to write activities
    /// (`INTERVALS_ICU_DEFAULT_SCOPES` holds no `ACTIVITY:WRITE`), which
    /// reconnecting does not change: the athlete is told who can record it.
    /// Anything else is [`Self::refusal`].
    fn record_refusal(&self, auth: &CallAuth, status: StatusCode, op: &str) -> AppError {
        if self.subject.is_none()
            && status == StatusCode::FORBIDDEN
            && matches!(auth.kind, CredentialKind::OAuthBearer)
        {
            let brand = brand();
            return AppError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "{brand} kept Dravr from adding an activity: Dravr's {brand} connection does \
                     not ask to write activities. Your coach can record the session, or connect \
                     {brand} with your API key"
                ),
            );
        }
        self.refusal(op, status, Target::Calendar)
    }

    /// Pair activity `activity_id` with planned event `event_id`
    /// (`PUT /api/v1/activity/{id}`), for a create that came back unpaired.
    async fn pair_activity(
        &self,
        auth: &CallAuth,
        activity_id: &str,
        event_id: i64,
    ) -> AppResult<()> {
        let url = self.activity_url(activity_id, "");
        let req = auth
            .authorize(self.http.put(&url))?
            .header("Accept", "application/json")
            .json(&json!({ "paired_event_id": event_id }));
        self.admit_request().await?;
        let response = send_traced(req, "pair_activity", &url).await.map_err(|e| {
            AppError::external_service("intervals_icu", format!("pair_activity: {e}"))
        })?;
        if !response.status().is_success() {
            return Err(self.refusal("pair_activity", response.status(), Target::Calendar));
        }
        Ok(())
    }
}

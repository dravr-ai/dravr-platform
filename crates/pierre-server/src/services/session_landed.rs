// ABOUTME: The server's one SessionLandedSink — what happens when a live write lands a workout for an athlete
// ABOUTME: Records each landing before the write returns, then runs it on the routine engine and the per-session digest

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Where a landing goes (carnet#1486).
//!
//! The activity store decides a landing inside its own ingest
//! ([`pierre_services::live_activities::landed_session`]); every live writer
//! — a chat turn's read, the capture sweep, a webhook, a Garmin push — hands
//! it here, through the runtime's
//! [`SessionLandedSink`](pierre_tool_runtime::runtime::SessionLandedSink) or
//! the push worker. This router is that sink, in every build:
//!
//! - with the routine engine installed
//!   ([`crate::services::routine_engine::install_routine_engine`]), the
//!   landing runs on it first: the routines the athlete built to run after an
//!   activity, then the reaction to the workout. A post either of them
//!   stored replaces the athlete's per-session digest unless
//!   `activity_landed.digest` says `keep_digest`;
//! - once that and the digest are settled, and never before, what the
//!   athlete's human coaches built to run after an activity of theirs
//!   ([`SessionLandedRouter::land_for_coaches`], carnet#1906). It is a step
//!   apart: nothing it does can change the athlete's landing;
//! - otherwise — every test resource, a build without messaging, an athlete
//!   with no coach thread, a landing the reaction skipped or withheld — the
//!   per-session digest is sent as it always was, so the notifications the
//!   athlete's persona held back return.
//!
//! A writer never waits on that reaction, and never leaves it on a task
//! nothing waits for either (carnet#1352): `record_landing` writes the
//! landing to the ledger before it returns and starts its run where a
//! request holds it — a Cloud Tasks delivery, or the in-process tracker
//! locally ([`crate::services::session_landing_jobs`]). That run calls
//! [`SessionLandedRouter::land`].

use std::fmt;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use pierre_core::models::TenantId;
use pierre_providers::request_budget::keep_scope;
use pierre_services::live_activities::LandedSession;
use pierre_tool_runtime::runtime::SessionLandedSink;
use tracing::{debug, warn};
use uuid::Uuid;

#[cfg(feature = "client-messaging")]
use std::sync::OnceLock;

#[cfg(feature = "client-notifications")]
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
#[cfg(feature = "client-notifications")]
use pierre_database::RepositoryRegistry;
#[cfg(feature = "client-notifications")]
use pierre_notifications::NotificationService;
#[cfg(feature = "client-notifications")]
use pierre_services::notification_digest_scheduler;

#[cfg(feature = "client-messaging")]
use crate::services::post_delivery::PostAthlete;
#[cfg(feature = "client-messaging")]
use crate::services::routine_engine::RoutineEngine;
use crate::services::session_landing_jobs::{
    enqueue_landing, run_landing_job, LandingJobs, Recorded,
};

/// The per-session digest's handles: what the digest reads and sends with.
#[cfg(feature = "client-notifications")]
pub struct SessionDigest {
    /// The athlete's notifications and persona policy; the context's own
    /// registry, shared with every other reader.
    pub repos: Arc<RepositoryRegistry>,
    /// Sends the digest; `None` when no notification backend is wired. The
    /// context's service, shared with every other sender.
    pub notifications: Option<Arc<NotificationService>>,
    /// The digest's words: the context's hot-reloaded registry, shared so a
    /// contremaitre sync reaches the digest too.
    pub strings: Arc<MessagingStringsRegistry>,
}

#[cfg(feature = "client-notifications")]
impl fmt::Debug for SessionDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionDigest")
            .field("notifications", &self.notifications.is_some())
            .finish_non_exhaustive()
    }
}

/// The server's one [`SessionLandedSink`]. It always exists; the routine
/// engine is layered on at install.
pub struct SessionLandedRouter {
    /// The per-session digest a landing sends when no post replaced it.
    #[cfg(feature = "client-notifications")]
    digest: Option<SessionDigest>,
    /// The routine engine, installed once the composition root exists;
    /// shared with every landing task the router runs on it.
    #[cfg(feature = "client-messaging")]
    engine: OnceLock<Arc<RoutineEngine>>,
    /// The landing ledger and where its runs start.
    jobs: LandingJobs,
    /// This router, for the in-process runs it spawns.
    me: Weak<Self>,
}

impl fmt::Debug for SessionLandedRouter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionLandedRouter")
            .finish_non_exhaustive()
    }
}

impl SessionLandedRouter {
    /// A router recording its landings in `jobs`, sending the per-session
    /// digest through `digest` when one is given.
    #[must_use]
    pub fn new(
        jobs: LandingJobs,
        #[cfg(feature = "client-notifications")] digest: Option<SessionDigest>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            #[cfg(feature = "client-notifications")]
            digest,
            #[cfg(feature = "client-messaging")]
            engine: OnceLock::new(),
            jobs,
            me: me.clone(),
        })
    }

    /// The landing ledger this router records in.
    #[must_use]
    pub(crate) const fn jobs(&self) -> &LandingJobs {
        &self.jobs
    }

    /// Layer the routine engine on, so a landing fires the routines an
    /// activity fires and the reaction to it. A second install is a startup
    /// logic bug; the first engine stays and `false` says so.
    #[cfg(feature = "client-messaging")]
    pub fn install(&self, engine: Arc<RoutineEngine>) -> bool {
        self.engine.set(engine).is_ok()
    }

    /// Send the athlete's per-session digest, best-effort.
    #[cfg(feature = "client-notifications")]
    async fn send_digest(&self, user_id: Uuid, tenant_id: TenantId) {
        let Some(digest) = &self.digest else {
            return;
        };
        let Some(service) = &digest.notifications else {
            return;
        };
        if let Err(e) = notification_digest_scheduler::session_landed(
            &digest.repos,
            service,
            &digest.strings,
            user_id,
            tenant_id,
        )
        .await
        {
            warn!(
                user_id = %user_id,
                error = %e,
                "per-session persona digest failed (best-effort)"
            );
        }
    }

    /// Run the reaction to `session`, landed for the athlete: the routine
    /// engine's when one is installed, then the per-session digest unless a
    /// post replaced it. Awaited by the run that claimed the landing's row.
    ///
    /// This is the athlete's whole side of the landing. What their coaches
    /// asked for runs after it, apart ([`Self::land_for_coaches`]).
    pub async fn land(&self, user_id: Uuid, tenant_id: TenantId, session: &LandedSession) {
        debug!(
            user_id = %user_id,
            tenant_id = %tenant_id,
            provider = %session.provider,
            first_in_store = session.first_in_store,
            "a live write landed a session"
        );
        #[cfg(feature = "client-messaging")]
        if let Some(engine) = self.engine.get() {
            let report = engine
                .activity_landed(PostAthlete { user_id, tenant_id }, session.clone())
                .await;
            if !report.sends_digest() {
                return;
            }
        }
        // A build without notifications has no digest to send.
        #[cfg(feature = "client-notifications")]
        self.send_digest(user_id, tenant_id).await;
    }

    /// Run what the athlete's human coaches built to fire on `session`.
    ///
    /// Called after [`Self::land`] returned, so the athlete's reaction is
    /// decided and their digest sent before any coach's turn starts, and
    /// inside the same request, so nothing is left on a task nobody waits
    /// for. A recorded landing's row is finished first: this step runs
    /// outside its lease, and each routine's own claims are what keep a
    /// landing that runs twice from costing a second turn. A build without
    /// the routine engine has nothing to fire.
    pub async fn land_for_coaches(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        session: &LandedSession,
    ) {
        debug!(
            user_id = %user_id,
            tenant_id = %tenant_id,
            provider = %session.provider,
            "a landed session reaches the athlete's coaches"
        );
        #[cfg(feature = "client-messaging")]
        if let Some(engine) = self.engine.get() {
            engine
                .coaches_landed(PostAthlete { user_id, tenant_id }, session.clone())
                .await;
        }
    }

    /// Start the run of the recorded row `id`: a Cloud Tasks delivery, or a
    /// spawn on the in-process tracker.
    async fn start_run(&self, tenant_id: TenantId, id: String) {
        if let Some(runner) = self.jobs.runner().cloud_tasks() {
            // A refusal is logged; the row is on file and the sweep
            // enqueues it again.
            enqueue_landing(runner, tenant_id, &id, 0).await;
            return;
        }
        let Some(me) = self.me.upgrade() else {
            return;
        };
        self.jobs.turns().spawn(keep_scope(async move {
            if let Err(e) = run_landing_job(&me, tenant_id, &id).await {
                warn!(landing_id = %id, error = %e, "landed session run failed; the sweep runs it again");
            }
        }));
    }

    /// Run a landing nothing could record. Inline where turns run on Cloud
    /// Tasks, so the request that saw it land holds it: nothing would ever
    /// run it again. Spawned on the tracker in-process, as a recorded one is.
    async fn land_unrecorded(&self, user_id: Uuid, tenant_id: TenantId, session: LandedSession) {
        if self.jobs.runner().cloud_tasks().is_some() {
            self.land(user_id, tenant_id, &session).await;
            self.land_for_coaches(user_id, tenant_id, &session).await;
            return;
        }
        let Some(me) = self.me.upgrade() else {
            return;
        };
        self.jobs.turns().spawn(keep_scope(async move {
            me.land(user_id, tenant_id, &session).await;
            me.land_for_coaches(user_id, tenant_id, &session).await;
        }));
    }
}

#[async_trait]
impl SessionLandedSink for SessionLandedRouter {
    async fn record_landing(&self, user_id: Uuid, tenant_id: TenantId, session: LandedSession) {
        match self.jobs.record(user_id, tenant_id, &session).await {
            Recorded::New(id) => self.start_run(tenant_id, id).await,
            Recorded::Already => debug!(
                user_id = %user_id,
                provider = %session.provider,
                "the landed session is already on file"
            ),
            Recorded::Failed => self.land_unrecorded(user_id, tenant_id, session).await,
        }
    }
}

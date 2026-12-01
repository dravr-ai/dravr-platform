// ABOUTME: How a messaging turn is started — in this process, or as a Cloud Tasks request the backend receives
// ABOUTME: Runner selection from the environment at boot, and the Cloud Tasks enqueuer with the OIDC verifier its route uses
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The one place a messaging turn is started.
//!
//! A turn that runs detached from any request is invisible to Cloud Run's
//! liveness accounting: the webhook answered 200, so the instance reads as
//! idle and a scaledown may take the turn (registre#126). The
//! [`TurnRunner`] is the one place a turn is started, and on GCP it does not
//! run the turn at all — it enqueues a Cloud Tasks task whose HTTP target is
//! this service's own `/internal/turns/{id}/run`. Cloud Tasks delivers that
//! as a real request, the turn runs inside it, and an instance processing a
//! request is one Cloud Run waits for. Locally and in tests the runner is
//! [`TurnRunner::InProcess`], which spawns the turn through the in-flight
//! tracker exactly as the webhook used to.
//!
//! The runner is chosen once at boot from the environment and never per
//! turn: a deployment either has a queue or it does not. A turn the queue
//! refuses is left on file for the sweep to enqueue again; it is never run in
//! this process instead.
//!
//! An in-app chat turn served on this runner is recorded the same way and
//! reaches the same route when its athlete hangs up (carnet#1352): it is
//! handed off with [`CloudTasksRunner::enqueue`], and a watch delivery queued
//! while the stream was live ([`CloudTasksRunner::enqueue_watch`]) answers it
//! should even the hand-off never run.

use std::env;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use dravr_tronc::iam::GOOGLE_OIDC_JWKS_URL;
use pierre_config::timeouts::ServerTimeouts;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::gcp_token::{MetadataTokenProvider, TokenProvider};
use pierre_core::models::TenantId;
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::services::cloud_tasks::{
    create_http_task, DeliveryVerifier, HttpTask, TaskCreated, CLOUD_TASKS_API_BASE,
    CLOUD_TASKS_MAX_DISPATCH_DEADLINE,
};

/// Default wall-clock ceiling on one turn, in the web chat or on a messaging channel.
///
/// Not a latency target — it is the ceiling above every bound the turn runs
/// under, so that reaching it means the turn found something with no bound of
/// its own. The deepest of those is a subprocess tier's whole-turn prompt cap
/// (`EMBACLE_SDK_PROMPT_TIMEOUT_SECS`, 300s on dev), and a turn legitimately
/// opens more than one session: the tool loop runs in one, the final answer
/// in another, and embacle retries an empty answer on a third. Three
/// full-length prompts plus delivery is the honest worst case a healthy turn
/// can reach, so the ceiling sits just above it.
///
/// The cost of setting it too low is worse than setting it too high: too low
/// replaces an answer that was still coming with a notice saying it is not,
/// while too high only delays a placeholder that was already going to close.
const DEFAULT_TURN_WATCHDOG_SECS: u64 = 960;

/// The per-turn watchdog, as the server's config holds it
/// (`MESSAGING_TURN_WATCHDOG_SECS`, else [`DEFAULT_TURN_WATCHDOG_SECS`]).
///
/// Admin-set for the same reason its siblings under it are
/// (`EMBACLE_SDK_PROMPT_TIMEOUT_SECS`, `EMBACLE_SDK_SESSION_TIMEOUT_SECS`):
/// the number that is right depends on the deployed provider chain, and
/// re-tuning it should not need a binary. Zero or unparseable is read as unset
/// rather than disarming the watchdog — an unbounded turn is the defect this
/// exists to end.
#[must_use]
pub fn turn_watchdog(timeouts: &ServerTimeouts) -> Duration {
    Duration::from_secs(
        timeouts
            .turn_watchdog_secs
            .unwrap_or(DEFAULT_TURN_WATCHDOG_SECS),
    )
}

/// Selects the runner: `in_process` (the default when absent) or `cloud_tasks`.
pub const ENV_TURN_RUNNER: &str = "PIERRE_TURN_RUNNER";
/// The queue, as `projects/{p}/locations/{l}/queues/{q}`.
pub const ENV_TURN_QUEUE: &str = "PIERRE_TURN_QUEUE";
/// This service's own `run.app` origin, with no path: the task target and
/// the token audience.
pub const ENV_TURN_TARGET_URL: &str = "PIERRE_TURN_TARGET_URL";
/// The service account each task's OIDC token is minted on behalf of.
pub const ENV_TURN_OIDC_SERVICE_ACCOUNT: &str = "PIERRE_TURN_OIDC_SERVICE_ACCOUNT";
/// How long the run route waits, inside the request, for a blocked claim.
pub const ENV_TURN_CLAIM_WAIT_SECS: &str = "PIERRE_TURN_CLAIM_WAIT_SECS";

/// Default for [`ENV_TURN_CLAIM_WAIT_SECS`]: long enough for a predecessor
/// turn in the same conversation to finish an ordinary answer, short enough
/// that a task never sits in a request for the whole dispatch deadline.
const DEFAULT_CLAIM_WAIT: Duration = Duration::from_mins(4);

/// Slack added to the claim wait plus the turn watchdog for the task's
/// dispatch deadline, so the deadline never cuts a delivery that is still
/// inside every bound it runs under.
const DISPATCH_DEADLINE_MARGIN: Duration = Duration::from_mins(1);

/// Everything the Cloud Tasks runner needs to know.
#[derive(Debug, Clone)]
pub struct CloudTasksConfig {
    /// The queue, as `projects/{p}/locations/{l}/queues/{q}`.
    pub queue: String,
    /// This service's `run.app` origin, no path.
    pub target_url: String,
    /// The service account the tasks' OIDC tokens are minted on behalf of.
    pub service_account: String,
    /// How long the run route waits for a blocked claim.
    pub claim_wait: Duration,
    /// Cloud Tasks API base; overridden by tests to a local listener.
    pub api_base: String,
    /// Google JWK set the verifier reads its signing keys from; overridden
    /// by tests to a local listener.
    pub jwks_url: String,
}

/// Where a messaging turn runs.
pub enum TurnRunner {
    /// Spawned through the in-flight tracker in this process.
    InProcess,
    /// Enqueued on Cloud Tasks and run inside the request it delivers.
    /// Shared: the routine waker and the sign-in follow-ups queue through
    /// this same runner (`CloudTasksRunner::enqueue_internal`).
    CloudTasks(Arc<CloudTasksRunner>),
}

impl TurnRunner {
    /// The runner the environment selects, minting Cloud Tasks credentials
    /// from the metadata server.
    ///
    /// # Errors
    ///
    /// Returns an error when `cloud_tasks` is selected without its queue,
    /// target URL or service account, when the claim wait is not a number,
    /// or when the turn watchdog plus its margin exceeds what Cloud Tasks
    /// accepts as a dispatch deadline.
    pub fn from_env(turn_watchdog: Duration) -> AppResult<Self> {
        Self::parse(
            |key| env::var(key).ok(),
            turn_watchdog,
            Arc::new(MetadataTokenProvider::default()),
        )
    }

    /// The runner a set of settings selects. `lookup` answers the
    /// [`ENV_TURN_RUNNER`] family of names; absent means in-process.
    ///
    /// # Errors
    ///
    /// See [`Self::from_env`].
    pub fn parse(
        lookup: impl Fn(&str) -> Option<String>,
        turn_watchdog: Duration,
        token_provider: Arc<dyn TokenProvider>,
    ) -> AppResult<Self> {
        let selected = lookup(ENV_TURN_RUNNER).unwrap_or_else(|| "in_process".to_owned());
        match selected.as_str() {
            "in_process" => Ok(Self::InProcess),
            "cloud_tasks" => {
                let required = |name: &str| {
                    lookup(name).filter(|v| !v.trim().is_empty()).ok_or_else(|| {
                        AppError::internal(format!(
                            "{ENV_TURN_RUNNER}=cloud_tasks needs {name}; unset {ENV_TURN_RUNNER} to run turns in-process"
                        ))
                    })
                };
                let claim_wait = match lookup(ENV_TURN_CLAIM_WAIT_SECS) {
                    None => DEFAULT_CLAIM_WAIT,
                    Some(raw) => {
                        raw.trim()
                            .parse::<u64>()
                            .map(Duration::from_secs)
                            .map_err(|_| {
                                AppError::internal(format!(
                            "{ENV_TURN_CLAIM_WAIT_SECS} must be a number of seconds, got {raw:?}"
                        ))
                            })?
                    }
                };
                let config = CloudTasksConfig {
                    queue: required(ENV_TURN_QUEUE)?,
                    target_url: required(ENV_TURN_TARGET_URL)?
                        .trim_end_matches('/')
                        .to_owned(),
                    service_account: required(ENV_TURN_OIDC_SERVICE_ACCOUNT)?,
                    claim_wait,
                    api_base: CLOUD_TASKS_API_BASE.to_owned(),
                    jwks_url: GOOGLE_OIDC_JWKS_URL.to_owned(),
                };
                Ok(Self::CloudTasks(Arc::new(CloudTasksRunner::new(
                    config,
                    token_provider,
                    turn_watchdog,
                )?)))
            }
            other => Err(AppError::internal(format!(
                "{ENV_TURN_RUNNER} must be in_process or cloud_tasks, got {other:?}"
            ))),
        }
    }

    /// The Cloud Tasks runner, when that is the runner in use.
    #[must_use]
    pub const fn cloud_tasks(&self) -> Option<&Arc<CloudTasksRunner>> {
        match self {
            Self::InProcess => None,
            Self::CloudTasks(runner) => Some(runner),
        }
    }

    /// Stable label for logs.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::InProcess => "in_process",
            Self::CloudTasks(_) => "cloud_tasks",
        }
    }
}

impl fmt::Debug for TurnRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InProcess => f.write_str("TurnRunner::InProcess"),
            Self::CloudTasks(runner) => f
                .debug_struct("TurnRunner::CloudTasks")
                .field("queue", &runner.config.queue)
                .field("target_url", &runner.config.target_url)
                .field("service_account", &runner.config.service_account)
                .field("dispatch_deadline", &runner.dispatch_deadline)
                .finish(),
        }
    }
}

/// Enqueues turns on Cloud Tasks and verifies the tokens their deliveries carry.
pub struct CloudTasksRunner {
    config: CloudTasksConfig,
    /// Bearer token source for the Cloud Tasks API — the metadata server in
    /// production, a stub in tests.
    token_provider: Arc<dyn TokenProvider>,
    verifier: DeliveryVerifier,
    dispatch_deadline: Duration,
}

impl fmt::Debug for CloudTasksRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudTasksRunner")
            .field("config", &self.config)
            .field("dispatch_deadline", &self.dispatch_deadline)
            .finish_non_exhaustive()
    }
}

impl CloudTasksRunner {
    /// A runner over `config`, with the dispatch deadline derived from the
    /// turn watchdog.
    ///
    /// # Errors
    ///
    /// Returns an error when the watchdog plus its margin exceeds the
    /// deadline Cloud Tasks accepts.
    pub fn new(
        config: CloudTasksConfig,
        token_provider: Arc<dyn TokenProvider>,
        turn_watchdog: Duration,
    ) -> AppResult<Self> {
        // The claim wait is spent INSIDE the delivery, before the turn starts:
        // the route waits there for an older turn of the same conversation.
        // So one request can legitimately hold claim_wait + watchdog, and a
        // deadline sized on the watchdog alone would cut a turn that is still
        // within every bound it runs under.
        let dispatch_deadline = config.claim_wait + turn_watchdog + DISPATCH_DEADLINE_MARGIN;
        if dispatch_deadline > CLOUD_TASKS_MAX_DISPATCH_DEADLINE {
            return Err(AppError::internal(format!(
                "the claim wait ({}s) plus the turn watchdog ({}s) plus {}s of margin exceeds the {}s dispatch deadline Cloud Tasks accepts; lower MESSAGING_TURN_WATCHDOG_SECS or PIERRE_TURN_CLAIM_WAIT_SECS",
                config.claim_wait.as_secs(),
                turn_watchdog.as_secs(),
                DISPATCH_DEADLINE_MARGIN.as_secs(),
                CLOUD_TASKS_MAX_DISPATCH_DEADLINE.as_secs()
            )));
        }
        // The audience is this service's own origin and the one caller
        // allowed is the service account the tasks are minted on behalf of:
        // a token for another service, or from any other identity, is
        // refused before anything is read from the database.
        let verifier = DeliveryVerifier::new(
            &config.target_url,
            &config.service_account,
            &config.jwks_url,
        );
        Ok(Self {
            config,
            token_provider,
            verifier,
            dispatch_deadline,
        })
    }

    /// Check the bearer token a delivery carries.
    ///
    /// The route has no other gate — the backend runs with invoker IAM off —
    /// so this is the whole authentication of a delivery. A refusal is logged
    /// at WARN and its reason at DEBUG, and the reason is never returned: a
    /// verifier that says which claim failed is a claim-guessing oracle.
    ///
    /// # Errors
    ///
    /// `AppError::auth_invalid` (401) when the token is malformed, not signed
    /// by a key Google publishes, not issued by Google, expired, minted for
    /// another audience, or minted on behalf of any identity but the
    /// configured service account. `AppError::internal` when Google's signing
    /// keys could not be fetched, so an outage is not recorded as somebody
    /// presenting a bad token.
    pub async fn verify_delivery(&self, token: &str) -> AppResult<()> {
        self.verifier.verify(token).await
    }

    /// How long the run route waits, inside the request, for a blocked claim.
    #[must_use]
    pub const fn claim_wait(&self) -> Duration {
        self.config.claim_wait
    }

    /// The URL a task for `turn_id` is delivered to.
    #[must_use]
    pub fn run_url(&self, turn_id: &str) -> String {
        format!("{}{}", self.config.target_url, run_path(turn_id))
    }

    /// The task name for the `seq`th enqueue of `turn_id`.
    #[must_use]
    pub fn task_name(&self, turn_id: &str, seq: i64) -> String {
        self.task_path(&sequenced_task_id(turn_id, seq))
    }

    /// `task_id`'s full name under the queue.
    fn task_path(&self, task_id: &str) -> String {
        format!("{}/tasks/{task_id}", self.config.queue)
    }

    /// The task [`Self::enqueue_internal`] creates: named `task_id` on the
    /// queue, posting `body` to `path` on this service with the service's own
    /// OIDC identity and audience, under the runner's dispatch deadline.
    fn internal_task(
        &self,
        task_id: &str,
        path: &str,
        body: Value,
        schedule_time: Option<Timestamp>,
    ) -> HttpTask<'_> {
        HttpTask {
            queue: &self.config.queue,
            name: self.task_path(task_id),
            url: format!("{}{path}", self.config.target_url),
            body,
            service_account: &self.config.service_account,
            audience: &self.config.target_url,
            dispatch_deadline: self.dispatch_deadline,
            schedule_time,
        }
    }

    /// Queue `body` for delivery to this service's own `path` (an
    /// `/internal/*` route) as the task named `task_id`, delivered now, or at
    /// `schedule_time` when one is given.
    ///
    /// The one way work is put on this runner's queue: turns, routine wakes
    /// and sign-in follow-ups all go through it, so every delivery carries
    /// the same identity, audience and dispatch deadline, and the route it
    /// reaches verifies it with [`Self::verify_delivery`]. The task id is what
    /// deduplicates: a create under a name the queue already holds answers
    /// [`TaskCreated::AlreadyQueued`]. Cloud Tasks ids take letters, digits,
    /// `-` and `_`. The caller logs the outcome under its own name.
    ///
    /// # Errors
    ///
    /// Returns an error when the bearer token cannot be minted, the API is
    /// unreachable, or it answers anything but success or `ALREADY_EXISTS`.
    pub async fn enqueue_internal(
        &self,
        task_id: &str,
        path: &str,
        body: Value,
        schedule_time: Option<Timestamp>,
    ) -> AppResult<TaskCreated> {
        let task = self.internal_task(task_id, path, body, schedule_time);
        create_http_task(self.token_provider.as_ref(), &self.config.api_base, &task).await
    }

    /// Enqueue the `seq`th delivery of `turn_id` for `tenant_id`.
    ///
    /// A task that already exists under this name is success: the same
    /// enqueue was retried. Any other refusal is an error the caller logs
    /// and leaves for the sweep, which enqueues again under the next
    /// sequence.
    ///
    /// # Errors
    ///
    /// Returns an error when the bearer token cannot be minted, the API is
    /// unreachable, or it answers anything but success or `ALREADY_EXISTS`.
    pub async fn enqueue(&self, tenant_id: TenantId, turn_id: &str, seq: i64) -> AppResult<()> {
        let created = self
            .enqueue_internal(
                &sequenced_task_id(turn_id, seq),
                &run_path(turn_id),
                turn_body(tenant_id, false),
                None,
            )
            .await;
        match created {
            Ok(TaskCreated::Created) => {
                info!(turn_id, seq, "turn enqueued on Cloud Tasks");
                Ok(())
            }
            Ok(TaskCreated::AlreadyQueued) => {
                info!(
                    turn_id,
                    seq, "turn already enqueued on Cloud Tasks under this sequence"
                );
                Ok(())
            }
            Err(e) => {
                warn!(turn_id, seq, error = %e, "Cloud Tasks refused the turn");
                Err(e)
            }
        }
    }
}

impl CloudTasksRunner {
    /// Enqueue the watch over the recorded in-app turn `turn_id`, delivered
    /// at `at`.
    ///
    /// Queued while the athlete's stream is live, so it exists whatever
    /// becomes of the instance after they hang up. The delivery acts only on
    /// a turn still on file once its lease could have lapsed, and answers at
    /// once rather than waiting in the request while the live run holds it.
    ///
    /// # Errors
    ///
    /// Returns an error when the bearer token cannot be minted, the API is
    /// unreachable, or it answers anything but success or `ALREADY_EXISTS`.
    pub async fn enqueue_watch(
        &self,
        tenant_id: TenantId,
        turn_id: &str,
        at: Timestamp,
    ) -> AppResult<TaskCreated> {
        self.enqueue_internal(
            &watch_task_id(turn_id),
            &run_path(turn_id),
            turn_body(tenant_id, true),
            Some(at),
        )
        .await
    }
}

/// The instant `delay` from now, as a task's schedule time; `None` only past
/// the representable range.
#[must_use]
pub fn schedule_after(delay: Duration) -> Option<Timestamp> {
    let delay_ms = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
    Timestamp::from_epoch_millis(Timestamp::now().epoch_millis().saturating_add(delay_ms)).ok()
}

/// The body a turn's delivery carries: the session tenant its row lives
/// under, and whether it is the watch over a live in-app turn.
fn turn_body(tenant_id: TenantId, watch: bool) -> Value {
    json!({ "tenant_id": tenant_id.to_string(), "watch": watch })
}

/// The run route's path for `turn_id`.
fn run_path(turn_id: &str) -> String {
    format!("/internal/turns/{turn_id}/run")
}

/// The task id for the `seq`th enqueue of the work `key` names: a turn's
/// row id, or a kind-prefixed row id for the other deliveries on this queue
/// (`landing-{id}`, `garmin-push-{id}`).
///
/// A hashed prefix, as Google recommends for create latency; the key; and
/// the enqueue sequence, because a task name the queue has executed or
/// deleted stays unusable for up to a day, and a re-enqueue under the old
/// name would read as already done.
pub(crate) fn sequenced_task_id(key: &str, seq: i64) -> String {
    format!("{}-e{seq}", task_stem(key))
}

/// The task id of the watch over the in-app turn `turn_id`: one per turn,
/// never a name an enqueue under a sequence takes.
fn watch_task_id(turn_id: &str) -> String {
    format!("{}-w", task_stem(turn_id))
}

/// The hashed prefix and the key every task of one piece of work is named
/// from.
fn task_stem(key: &str) -> String {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    format!("{:016x}-{key}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    const QUEUE: &str = "projects/p/locations/l/queues/q";
    const TARGET: &str = "https://api.example.run.app";
    const SERVICE_ACCOUNT: &str = "turns@p.iam.gserviceaccount.com";

    fn runner() -> AppResult<CloudTasksRunner> {
        CloudTasksRunner::new(
            CloudTasksConfig {
                queue: QUEUE.to_owned(),
                target_url: TARGET.to_owned(),
                service_account: SERVICE_ACCOUNT.to_owned(),
                claim_wait: Duration::from_mins(4),
                api_base: "http://127.0.0.1:9".to_owned(),
                jwks_url: "http://127.0.0.1:9/jwks".to_owned(),
            },
            Arc::new(MetadataTokenProvider::default()),
            Duration::from_mins(16),
        )
    }

    /// The Cloud Tasks runner a full set of settings selects.
    fn parsed(settings: &[(&str, &str)]) -> AppResult<Arc<CloudTasksRunner>> {
        let runner = TurnRunner::parse(
            |key| {
                settings
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| (*value).to_owned())
            },
            Duration::from_mins(16),
            Arc::new(MetadataTokenProvider::default()),
        )?;
        runner
            .cloud_tasks()
            .map(Arc::clone)
            .ok_or_else(|| AppError::internal("bug: cloud_tasks selected the in-process runner"))
    }

    #[test]
    fn the_parsed_settings_are_the_ones_the_runner_mints_and_verifies_with() -> TestResult {
        let runner = parsed(&[
            (ENV_TURN_RUNNER, "cloud_tasks"),
            (ENV_TURN_QUEUE, QUEUE),
            (ENV_TURN_TARGET_URL, "https://api.example.run.app/"),
            (ENV_TURN_OIDC_SERVICE_ACCOUNT, SERVICE_ACCOUNT),
        ])?;
        // The trailing slash on the configured target is dropped, so the task
        // URL and the token audience are one exact string.
        assert_eq!(
            runner.config.target_url, TARGET,
            "bug: the target keeps its trailing slash, so the audience never matches"
        );
        assert_eq!(
            runner.config.service_account, SERVICE_ACCOUNT,
            "bug: the verifier allows another caller than the configured service account"
        );
        assert_eq!(
            runner.config.queue, QUEUE,
            "bug: the queue is not the configured one"
        );
        assert_eq!(
            runner.config.jwks_url, "https://www.googleapis.com/oauth2/v3/certs",
            "bug: the signing keys are not read from Google's published OIDC key set"
        );
        // Claim wait plus watchdog plus a minute. The claim wait counts because
        // it is spent INSIDE the delivery, before the turn starts, so a deadline
        // sized on the watchdog alone would cut a delivery still inside every
        // bound it runs under.
        assert_eq!(
            runner.dispatch_deadline,
            Duration::from_mins(21),
            "bug: the dispatch deadline is not claim wait + watchdog + a minute"
        );
        Ok(())
    }

    #[test]
    fn an_internal_task_is_named_on_the_queue_and_posts_to_the_service_itself() -> TestResult {
        let runner = runner()?;
        let at = Timestamp::parse_from_rfc3339("2026-12-01T09:00:00Z")?;
        let task = runner.internal_task(
            "landing-42-e0",
            "/internal/landings/42/run",
            json!({ "tenant_id": "t" }),
            Some(at),
        );
        assert_eq!(
            task.name,
            format!("{QUEUE}/tasks/landing-42-e0"),
            "bug: the task is not named by its id under the queue"
        );
        assert_eq!(
            task.queue, QUEUE,
            "bug: the task is created on another queue"
        );
        assert_eq!(
            task.url,
            format!("{TARGET}/internal/landings/42/run"),
            "bug: the task is not delivered to the path on this service"
        );
        assert_eq!(
            task.audience, TARGET,
            "bug: the token is audienced for an origin the verifier refuses"
        );
        assert_eq!(
            task.service_account, SERVICE_ACCOUNT,
            "bug: the token is minted on behalf of an identity the verifier refuses"
        );
        assert_eq!(
            task.dispatch_deadline, runner.dispatch_deadline,
            "bug: an internal task does not carry the runner's dispatch deadline"
        );
        assert_eq!(
            task.schedule_time,
            Some(at),
            "bug: the schedule time is dropped"
        );
        assert_eq!(
            task.body,
            json!({ "tenant_id": "t" }),
            "bug: the body is not the one queued"
        );
        Ok(())
    }

    #[test]
    fn a_turn_task_is_the_internal_task_for_its_run_route() -> TestResult {
        let runner = runner()?;
        let task = runner.internal_task(
            &sequenced_task_id("row-7", 2),
            &run_path("row-7"),
            json!({}),
            None,
        );
        assert_eq!(
            task.name,
            runner.task_name("row-7", 2),
            "bug: the name a turn is queued under is not the name task_name reports"
        );
        assert_eq!(
            task.url,
            runner.run_url("row-7"),
            "bug: a turn is not delivered to its run route"
        );
        assert!(
            task.name.ends_with("-row-7-e2"),
            "bug: the enqueue sequence is not in the turn's task name: {}",
            task.name
        );
        assert_eq!(task.schedule_time, None, "bug: a turn is delayed");
        Ok(())
    }

    #[test]
    fn a_watch_is_its_own_task_on_the_run_route_and_says_it_is_one() {
        let watch = watch_task_id("row-7");
        assert!(
            watch.ends_with("-row-7-w"),
            "bug: the watch is not named after its turn: {watch}"
        );
        for seq in 0..3 {
            assert_ne!(
                watch,
                sequenced_task_id("row-7", seq),
                "bug: a watch and an enqueue share a task name, so one reads as already done"
            );
        }
        let tenant = TenantId::generate();
        assert_eq!(
            turn_body(tenant, true),
            json!({ "tenant_id": tenant.to_string(), "watch": true }),
            "bug: a watch delivery does not say it is one"
        );
        assert_eq!(
            turn_body(tenant, false)["watch"],
            json!(false),
            "bug: an ordinary delivery reads as a watch"
        );
    }

    #[test]
    fn a_schedule_after_a_delay_lands_that_far_out() -> TestResult {
        let before = Timestamp::now().epoch_millis();
        let at = schedule_after(Duration::from_secs(5)).ok_or("no schedule time")?;
        let delta = at.epoch_millis() - before;
        assert!(
            (5_000..6_000).contains(&delta),
            "bug: a five-second delay is scheduled {delta} ms out"
        );
        Ok(())
    }
}

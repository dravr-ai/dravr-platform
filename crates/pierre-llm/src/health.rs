// ABOUTME: LLM startup probe health state, read by the chat pipeline before it serves a turn
// ABOUTME: Pure value types — no pierre-server coupling — written by the probe, read by the turn gate
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # LLM Health Probe Types
//!
//! Shared types for the LLM startup probe and runtime health snapshot. The
//! chat pipeline reads [`LlmHealthState`] before it serves a turn, refusing
//! one while no tier answers; the chat provider factory writes to it after
//! every probe round-trip.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dravr_tronc::dates::{Elapsed, Timestamp};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

/// Monotonic base for the lock-free last-success clock. `Instant` cannot be
/// stored in an atomic, so successes are recorded as milliseconds elapsed
/// since this process-wide base.
static PROCESS_START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Milliseconds elapsed since [`PROCESS_START`], saturating instead of
/// truncating (the value would only exceed `u64` after ~584 million years).
fn elapsed_ms() -> u64 {
    u64::try_from(PROCESS_START.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Status reported by the LLM startup probe.
///
/// `Unknown` is the boot default — a turn is served in that window, so a
/// slow LLM round-trip does not hold back the first turns. Once the probe finishes, the status flips to `Healthy` or
/// `Unhealthy`. `Unhealthy` means no tier of the chain answers: a dead tier
/// in front of a live one is benched ([`crate::tier_bench`]) and the chain
/// reads `Healthy`. While the chain reads `Unhealthy`, the turn gate asks it
/// again, at most once per [`crate::tier_bench::BENCH_REPROBE_INTERVAL`],
/// inside the turn that claims the pass ([`LlmHealthState::claim_recovery`]).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LlmHealthStatus {
    /// Probe has not finished yet (boot grace period).
    #[default]
    Unknown,
    /// Probe round-trip succeeded.
    Healthy,
    /// Probe round-trip failed; the recorded error is in [`LlmHealthSnapshot`].
    Unhealthy,
}

impl fmt::Display for LlmHealthStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => write!(f, "unknown"),
            Self::Healthy => write!(f, "healthy"),
            Self::Unhealthy => write!(f, "unhealthy"),
        }
    }
}

/// What one tier of the runtime-fallback chain did when asked, on its own, for
/// a completion.
///
/// The chain-level probe is healthy as long as any tier answers, so it
/// exercises only the first one that does. This is the per-tier view: a dead
/// tier is named here at boot instead of being discovered when it is the only
/// one left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierProbe {
    /// The tier's provider name.
    pub provider: &'static str,
    /// Zero-based position in the chain; `0` is the primary.
    pub position: usize,
    /// The model the tier answered under, or the reason it did not.
    pub outcome: Result<String, String>,
}

/// Why the boot probe did not ask a tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Serving it starts a process ([`crate::EmbacleProvider::probes_at_boot`]).
    /// It starts in the first turn that reaches it.
    StartsAProcess,
    /// Its account is known to be out and is not due to be asked again
    /// ([`crate::account_ledger`]).
    AccountEmpty,
}

/// A tier the boot probe did not ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedTier {
    /// The tier's provider name.
    pub provider: &'static str,
    /// Zero-based position in the chain; `0` is the primary.
    pub position: usize,
    /// Why it was not asked.
    pub reason: SkipReason,
}

/// What the boot probe found: every tier it asked, and every tier it left for
/// a turn to start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootProbe {
    /// The tiers asked, in chain order.
    pub probed: Vec<TierProbe>,
    /// The tiers not asked, in chain order.
    pub skipped: Vec<SkippedTier>,
}

/// The status a [`BootProbe`] supports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootVerdict {
    /// A tier answered.
    Healthy {
        /// The model the first answering tier answered under.
        served_by: String,
    },
    /// Every tier of the chain was asked and none answered.
    Unhealthy {
        /// Each tier's reason, in chain order.
        error: String,
    },
    /// Nothing answered, but a tier was left unasked (or none was asked at
    /// all): the first turn is the probe, and the gate admits it.
    Unknown,
}

impl BootProbe {
    /// The status this probe supports.
    ///
    /// `Unhealthy` refuses every turn, so it is reached only when nothing was
    /// left unasked: a tier the probe skipped may well serve, and the turn
    /// that reaches it finds out inside a request. A tier skipped because its
    /// account is empty is not one of those.
    #[must_use]
    pub fn verdict(&self) -> BootVerdict {
        if let Some(served_by) = self
            .probed
            .iter()
            .find_map(|probe| probe.outcome.as_ref().ok())
        {
            return BootVerdict::Healthy {
                served_by: served_by.clone(),
            };
        }
        let may_serve = |tier: &SkippedTier| tier.reason == SkipReason::StartsAProcess;
        if self.skipped.iter().any(may_serve) || self.probed.is_empty() {
            return BootVerdict::Unknown;
        }
        let error = self
            .probed
            .iter()
            .filter_map(|probe| {
                probe
                    .outcome
                    .as_ref()
                    .err()
                    .map(|reason| format!("{}: {reason}", probe.provider))
            })
            .collect::<Vec<_>>()
            .join("; ");
        BootVerdict::Unhealthy { error }
    }
}

/// Snapshot of the most recent LLM probe result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmHealthSnapshot {
    /// Probe status — defaults to [`LlmHealthStatus::Unknown`] until the
    /// boot probe has reported.
    pub status: LlmHealthStatus,
    /// The chain head's provider name (`PIERRE_LLM_CHAIN`), or `None` when
    /// the probe has not yet run.
    pub provider: Option<String>,
    /// The tier that answered the probe's round-trip, as that runner names
    /// itself in its response (`claude-code`, `gemini`, or the served model
    /// id for the Copilot SDK runner). The chain reports healthy as long as
    /// any tier answers, so without this field a broken primary served by a
    /// later tier reads as healthy — which hid a signed-out Claude for five
    /// hours on 2026-09-21. `None` when the probe failed or has not run.
    pub served_by: Option<String>,
    /// First-line error reason when `status == Unhealthy`; `None` otherwise.
    pub error: Option<String>,
    /// Timestamp of the last probe result, or `None` before the first probe.
    pub checked_at: Option<Timestamp>,
}

impl Default for LlmHealthSnapshot {
    fn default() -> Self {
        Self {
            status: LlmHealthStatus::Unknown,
            provider: None,
            served_by: None,
            error: None,
            checked_at: None,
        }
    }
}

/// Shared LLM health state populated by the startup probe and read by the
/// chat pipeline, which refuses a turn while `status == Unhealthy`.
///
/// Cloud Run's startup probe hits `/health` (matched by the Docker
/// `HEALTHCHECK`), which this state never gates.
#[derive(Debug)]
pub struct LlmHealthState {
    inner: RwLock<LlmHealthSnapshot>,
    /// Milliseconds (since [`PROCESS_START`]) of the last successful LLM
    /// round-trip recorded by a real chat turn; `0` means none yet. Kept
    /// lock-free so the chat hot path can stamp it without contending on the
    /// snapshot `RwLock`. Read by the periodic health probe to skip its own
    /// (billed) round-trip when real traffic has already proven liveness.
    last_success_ms: AtomicU64,
    /// Milliseconds (since [`PROCESS_START`]) of the last recovery pass a
    /// turn claimed ([`Self::claim_recovery`]); `0` means none yet.
    last_recovery_ms: AtomicU64,
}

impl Default for LlmHealthState {
    fn default() -> Self {
        Self::new()
    }
}

impl LlmHealthState {
    /// Build a fresh state with `Unknown` status.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(LlmHealthSnapshot::default()),
            last_success_ms: AtomicU64::new(0),
            last_recovery_ms: AtomicU64::new(0),
        }
    }

    /// Claim the next recovery pass: `true` for exactly one caller once
    /// `every` has passed since the last claim (the first claim of a process
    /// always succeeds), `false` for every other.
    ///
    /// The turn gate runs the pass inline, holding its request's CPU
    /// (carnet#1352), so this is what keeps it single-flight and spaced
    /// without a timer. Lock-free, like [`Self::note_success`].
    pub fn claim_recovery(&self, every: Duration) -> bool {
        self.claim_recovery_at(elapsed_ms().max(1), every)
    }

    /// [`Self::claim_recovery`] at `now_ms` on the process clock.
    fn claim_recovery_at(&self, now_ms: u64, every: Duration) -> bool {
        let every_ms = u64::try_from(every.as_millis()).unwrap_or(u64::MAX);
        let last = self.last_recovery_ms.load(Ordering::Acquire);
        if last != 0 && now_ms.saturating_sub(last) < every_ms {
            return false;
        }
        self.last_recovery_ms
            .compare_exchange(last, now_ms, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Record that a real chat turn just completed a live LLM round-trip.
    ///
    /// The periodic health probe reads [`Self::since_last_success`] and skips
    /// its own billed probe when a real turn has proven the provider live
    /// within the probe interval. Lock-free and cheap — safe on the hot path.
    pub fn note_success(&self) {
        self.last_success_ms
            .store(elapsed_ms().max(1), Ordering::Relaxed);
    }

    /// Time since the last real successful round-trip, or `None` if none has
    /// been recorded yet this process.
    #[must_use]
    pub fn since_last_success(&self) -> Option<Duration> {
        match self.last_success_ms.load(Ordering::Relaxed) {
            0 => None,
            recorded => Some(Duration::from_millis(elapsed_ms().saturating_sub(recorded))),
        }
    }

    /// Record a successful probe round-trip together with the tier that
    /// answered it (see [`LlmHealthSnapshot::served_by`]). Returns the
    /// previous status so callers can detect transitions.
    pub async fn record_healthy_served(
        &self,
        provider: impl Into<String>,
        served_by: impl Into<String>,
    ) -> LlmHealthStatus {
        self.set_healthy(provider.into(), Some(served_by.into()), Timestamp::now())
            .await
    }

    /// Record health inferred from a real chat turn that succeeded
    /// `observed_ago` before now, stamping `checked_at` with that turn's actual
    /// time rather than `now`.
    ///
    /// The periodic probe piggybacks on real traffic to skip its billed
    /// round-trip, but that traffic proves liveness as of the *last real
    /// success* — up to a full probe interval old — not the moment the tick
    /// observed it. Stamping the real time keeps the snapshot's `checked_at`
    /// honest instead of reporting a freshly-checked snapshot backed by a stale
    /// success.
    pub async fn record_healthy_observed(
        &self,
        provider: impl Into<String>,
        observed_ago: Duration,
    ) -> LlmHealthStatus {
        let ago = Elapsed::from_std(observed_ago).unwrap_or_default();
        let checked_at = Timestamp::now() - ago;
        self.set_healthy(provider.into(), None, checked_at).await
    }

    /// Shared healthy-snapshot write for [`Self::record_healthy_served`] and
    /// [`Self::record_healthy_observed`]; they differ in `served_by` and
    /// `checked_at`.
    async fn set_healthy(
        &self,
        provider: String,
        served_by: Option<String>,
        checked_at: Timestamp,
    ) -> LlmHealthStatus {
        let mut guard = self.inner.write().await;
        let previous = guard.status;
        *guard = LlmHealthSnapshot {
            status: LlmHealthStatus::Healthy,
            provider: Some(provider),
            served_by,
            error: None,
            checked_at: Some(checked_at),
        };
        previous
    }

    /// Record a failed probe result. The error message is truncated to a
    /// single line so it stays grep-able in the readiness JSON payload.
    /// Returns the previous status so callers can detect transitions.
    pub async fn record_unhealthy(
        &self,
        provider: impl Into<String>,
        error: impl Into<String>,
    ) -> LlmHealthStatus {
        let provider = provider.into();
        let raw = error.into();
        let first_line = raw.lines().next().unwrap_or(raw.as_str()).to_owned();
        let mut guard = self.inner.write().await;
        let previous = guard.status;
        *guard = LlmHealthSnapshot {
            status: LlmHealthStatus::Unhealthy,
            provider: Some(provider),
            served_by: None,
            error: Some(first_line),
            checked_at: Some(Timestamp::now()),
        };
        previous
    }

    /// Copy the current snapshot for a readiness/JSON response.
    pub async fn snapshot(&self) -> LlmHealthSnapshot {
        self.inner.read().await.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::{BootProbe, BootVerdict, LlmHealthState, SkipReason, SkippedTier, TierProbe};

    const EVERY: Duration = Duration::from_mins(5);

    fn probe(provider: &'static str, position: usize, outcome: Result<&str, &str>) -> TierProbe {
        TierProbe {
            provider,
            position,
            outcome: outcome.map(str::to_owned).map_err(str::to_owned),
        }
    }

    #[test]
    fn a_recovery_claim_is_spaced_by_the_interval() {
        let state = LlmHealthState::new();
        assert!(state.claim_recovery_at(1_000, EVERY), "nothing claimed yet");
        assert!(
            !state.claim_recovery_at(61_000, EVERY),
            "a minute later is inside the interval"
        );
        assert!(
            state.claim_recovery_at(301_000, EVERY),
            "a claim succeeds again once the interval has passed"
        );
        assert!(
            !state.claim_recovery_at(301_001, EVERY),
            "a claim right after a successful one is refused"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn exactly_one_of_concurrent_recovery_claims_succeeds() {
        let state = Arc::new(LlmHealthState::new());
        let claims: Vec<_> = (0..8)
            .map(|_| {
                let state = Arc::clone(&state);
                tokio::spawn(async move { state.claim_recovery(EVERY) })
            })
            .collect();
        let mut won = 0;
        for claim in claims {
            if claim.await.expect("claim task") {
                won += 1;
            }
        }
        assert_eq!(won, 1, "one turn runs the pass, the others are refused");
    }

    #[test]
    fn any_answering_tier_makes_the_boot_healthy() {
        let boot = BootProbe {
            probed: vec![
                probe("anthropic", 0, Err("credit balance is too low")),
                probe("gemini", 2, Ok("gemini-model")),
            ],
            skipped: vec![SkippedTier {
                provider: "copilot_sdk",
                position: 1,
                reason: SkipReason::StartsAProcess,
            }],
        };
        assert_eq!(
            boot.verdict(),
            BootVerdict::Healthy {
                served_by: "gemini-model".to_owned()
            },
            "one answering tier makes the boot healthy despite a dead head"
        );
    }

    #[test]
    fn a_boot_is_unhealthy_only_when_every_tier_was_asked_and_none_answered() {
        let all_asked = BootProbe {
            probed: vec![
                probe("anthropic", 0, Err("credit balance is too low")),
                probe("gemini", 1, Err("overloaded")),
            ],
            skipped: Vec::new(),
        };
        let BootVerdict::Unhealthy { error } = all_asked.verdict() else {
            panic!("every tier was asked and none answered");
        };
        assert!(
            error.contains("anthropic: credit balance is too low"),
            "the unhealthy error names the head tier and its reason"
        );
        assert!(
            error.contains("gemini: overloaded"),
            "the unhealthy error names every tier that failed"
        );

        let one_skipped = BootProbe {
            probed: vec![probe("anthropic", 0, Err("credit balance is too low"))],
            skipped: vec![SkippedTier {
                provider: "copilot_sdk",
                position: 1,
                reason: SkipReason::StartsAProcess,
            }],
        };
        assert_eq!(
            one_skipped.verdict(),
            BootVerdict::Unknown,
            "a tier left for the first turn may serve; the gate admits that turn"
        );
        assert_eq!(
            BootProbe::default().verdict(),
            BootVerdict::Unknown,
            "a boot that probed nothing leaves the verdict unknown"
        );
    }

    #[test]
    fn an_empty_account_left_alone_is_not_a_tier_that_may_serve() {
        let boot = BootProbe {
            probed: vec![probe("gemini", 1, Err("overloaded"))],
            skipped: vec![SkippedTier {
                provider: "anthropic",
                position: 0,
                reason: SkipReason::AccountEmpty,
            }],
        };
        let BootVerdict::Unhealthy { error } = boot.verdict() else {
            panic!("the only tier that could serve was asked and failed");
        };
        assert!(
            error.contains("gemini: overloaded"),
            "the unhealthy error names the tier that failed: {error}"
        );
    }
}

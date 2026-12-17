// ABOUTME: The platform's FallbackObserver: drives the chain guard and emits the catalogued notify events
// ABOUTME: One copy of the policy that complete(), complete_stream() and complete_with_tools() used to inline
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What the platform adds to embacle's fallback chain.
//!
//! The chain itself — which errors move a request to the next tier, what an
//! empty completion is, when the forwarded request drops the primary's model —
//! is [`embacle::FallbackProvider`] under [`embacle::ResponsePolicy::strict`].
//! This observer contributes the two things embacle cannot know: the
//! process-wide [`ChainGuard`] (GitHub budget headroom written by a probe in
//! pierre-services, plus the circuit breaker on the primary), and the three
//! `notify` events admins page on. Every callback runs on the calling task,
//! so `user_id` / `tenant_id` reach the events from the enclosing span.
//!
//! The two guards measure different things, so they veto different tiers.
//! The GitHub budget is the budget of the Copilot token, so it passes over a
//! tier that spends that token — wherever it sits — and never another one:
//! a chain led by Claude Code keeps asking Claude Code however low Copilot's
//! budget is. The breaker measures the primary, so it passes over the primary
//! only.
//!
//! Only the outermost chain is guarded: the breaker measures the primary, so
//! the tail chain the headless tool loop re-runs against must not count a
//! Cohere failure as a primary failure.

use embacle::types::{ErrorKind, RunnerError};
use embacle::{Attempt, FallbackObserver, FallthroughReason, Tier, QUOTA_COOLDOWN_SKIP};
use tracing::{info, warn};

use crate::account_ledger::{says_account_is_out, AccountLedger};
use crate::chain_guard::{ChainGuard, CircuitTransition, CHAIN_GUARD};
use crate::served_tier::{record_reached_tier, record_served_tier, ServedTier};

/// Position of the primary tier, the only one the guard measures.
const PRIMARY: usize = 0;

/// The platform-side observer a chain is built with.
pub(crate) struct ChainObserver {
    /// `Some` on the outermost chain; `None` on the tail a headless re-run
    /// walks, so its hops are reported but never counted against the primary.
    guard: Option<&'static ChainGuard>,
    /// By position, whether that tier spends the Copilot GitHub token — the
    /// only tiers a low budget may pass over.
    copilot_tiers: Vec<bool>,
    /// Where a tier whose account is out is recorded, and closed once it
    /// answers again.
    ledger: AccountLedger,
}

impl ChainObserver {
    /// The observer for the chain the chat pipeline calls: consults and
    /// records on [`CHAIN_GUARD`]. `copilot_tiers` says, by position, which
    /// tiers spend the Copilot GitHub token.
    #[must_use]
    pub(crate) fn guarded(copilot_tiers: Vec<bool>, ledger: AccountLedger) -> Self {
        Self {
            guard: Some(&CHAIN_GUARD),
            copilot_tiers,
            ledger,
        }
    }

    /// The observer for a tail chain: reports every hop, touches no guard.
    #[must_use]
    pub(crate) const fn unguarded(ledger: AccountLedger) -> Self {
        Self {
            guard: None,
            copilot_tiers: Vec::new(),
            ledger,
        }
    }

    /// Whether the guard passes `tier` over: it spends the Copilot token
    /// while that budget is low or unreadable, or it is the primary while
    /// the breaker is open.
    fn vetoes(&self, tier: Tier<'_>) -> bool {
        let Some(guard) = self.guard else {
            return false;
        };
        let spends_copilot_token = self
            .copilot_tiers
            .get(tier.position)
            .copied()
            .unwrap_or(false);
        (spends_copilot_token && guard.is_github_budget_low())
            || (tier.position == PRIMARY && guard.is_circuit_open())
    }

    /// The guard, when this observer is the one that records on it and
    /// `tier` is the primary, the one tier the breaker measures.
    fn guard_for(&self, tier: Tier<'_>) -> Option<&'static ChainGuard> {
        self.guard.filter(|_| tier.position == PRIMARY)
    }

    /// The chain passed over `from`; the request goes straight to `to`.
    ///
    /// A skip for the head's quota cooldown is not the guard's: nothing
    /// failed (the tier was not asked) and the refusal that started the
    /// window was already reported, so it logs one info line and emits no
    /// `embacle.fallback_triggered` — the shared book would otherwise page
    /// the fallthrough alert on every chain call for the whole window. It
    /// matches what the tool loops log for the same skip.
    fn note_skipped(&self, from: Tier<'_>, to: Tier<'_>, reason: &'static str) {
        if reason == QUOTA_COOLDOWN_SKIP {
            info!(
                tier = from.provider.name(),
                next = to.provider.name(),
                "chain head is in a quota cooldown; the request goes to the next tier"
            );
            return;
        }
        warn!(
            from = from.provider.name(),
            to = to.provider.name(),
            budget_low = self.guard.is_some_and(ChainGuard::is_github_budget_low),
            circuit_open = self.guard.is_some_and(ChainGuard::is_circuit_open),
            "Chain skipping a tier preemptively; using the next tier directly"
        );
        info!(
            target: "notify",
            event = "embacle.fallback_triggered",
            from_provider = from.provider.name(),
            to_provider = to.provider.name(),
            reason = reason,
            "Runtime LLM fallback engaged preemptively (guard)"
        );
    }

    /// Count a primary fault on the breaker, and announce the transition that
    /// opens the circuit.
    fn count_failure(&self, from: Tier<'_>, error: &RunnerError) {
        let Some(guard) = self.guard_for(from) else {
            return;
        };
        if matches!(guard.record_primary_failure(), CircuitTransition::Opened) {
            info!(
                target: "notify",
                event = "llm.circuit_opened",
                provider = from.provider.name(),
                reason = ?error.kind,
                "Chain circuit opened after consecutive primary failures"
            );
        }
    }

    /// `from` failed with a fault the chain moves past, counted on the breaker
    /// ([`Self::count_failure`]). An account that is out is the ledger's to
    /// announce, once, and the cooldown already passes it over: its refusals
    /// are logged here, and neither count on the breaker, which would open
    /// again at each re-ask, nor emit a fallback event.
    fn note_provider_fault(&self, from: Tier<'_>, to: Tier<'_>, error: &RunnerError) {
        let account_out = error.kind == ErrorKind::RateLimit && says_account_is_out(&error.message);
        warn!(
            from = from.provider.name(),
            to = to.provider.name(),
            error = %error,
            "LLM tier failed with a provider fault; falling back"
        );
        if account_out {
            self.ledger
                .note_refused(from.provider.name(), &error.message);
            return;
        }
        self.count_failure(from, error);
        info!(
            target: "notify",
            event = "embacle.fallback_triggered",
            from_provider = from.provider.name(),
            to_provider = to.provider.name(),
            reason = ?error.kind,
            "Runtime LLM fallback engaged on a provider fault"
        );
    }
}

/// `from` answered with nothing deliverable.
///
/// Records NEITHER success nor failure on the breaker, deliberately. Recording
/// success is the bug this arm exists to fix (an empty `Ok` used to count as
/// primary health). Recording failure would open the circuit after a few
/// empties and route every later turn to the paid secondary, including the
/// ones the free primary would have answered. The breaker keeps judging on
/// errors, which is what it measures well.
fn note_empty_completion(from: Tier<'_>, to: Tier<'_>) {
    warn!(
        from = from.provider.name(),
        to = to.provider.name(),
        "LLM tier returned an empty completion; falling back"
    );
    info!(
        target: "notify",
        event = "embacle.fallback_triggered",
        from_provider = from.provider.name(),
        to_provider = to.provider.name(),
        reason = "empty_completion",
        "Runtime LLM fallback engaged on an empty completion"
    );
}

impl FallbackObserver for ChainObserver {
    fn before_attempt(&self, tier: Tier<'_>) -> Attempt {
        if self.vetoes(tier) {
            Attempt::Skip("preemptive_guard")
        } else {
            Attempt::Try
        }
    }

    fn on_fallthrough(&self, from: Tier<'_>, to: Tier<'_>, reason: FallthroughReason<'_>) {
        // The tier now being asked: the one a rejection after this came from.
        record_reached_tier(to.position);
        match reason {
            FallthroughReason::Skipped(reason) => self.note_skipped(from, to, reason),
            FallthroughReason::EmptyCompletion => note_empty_completion(from, to),
            FallthroughReason::Error(error) => self.note_provider_fault(from, to, error),
        }
    }

    fn on_success(&self, tier: Tier<'_>) {
        self.ledger.note_answered(tier.provider.name());
        // Tell the caller who answered: the chain's own name is its head, so
        // without this a fallback is logged and costed as the primary.
        record_served_tier(ServedTier {
            provider: tier.provider.name(),
            position: tier.position,
            capabilities: tier.provider.capabilities(),
        });

        // A stream counts on OPEN — the breaker tracks transport-level
        // establishment, which is what auth and rate-limit failures hit first.
        if let Some(guard) = self.guard_for(tier) {
            if matches!(guard.record_primary_success(), CircuitTransition::Closed) {
                info!(
                    target: "notify",
                    event = "llm.circuit_closed",
                    provider = tier.provider.name(),
                    "Chain circuit closed on primary recovery"
                );
            }
        }
    }

    fn on_exhausted(&self, last: Tier<'_>, error: &RunnerError) {
        if error.kind == ErrorKind::RateLimit {
            self.ledger
                .note_refused(last.provider.name(), &error.message);
        }
        warn!(
            tier = last.provider.name(),
            position = last.position,
            error = %error,
            "Every LLM tier failed; returning the last tier's error"
        );
    }
}

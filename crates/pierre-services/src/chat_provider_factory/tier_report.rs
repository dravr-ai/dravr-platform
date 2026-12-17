// ABOUTME: What the LLM probes log and announce about one tier: healthy, failed, benched, left alone, back
// ABOUTME: Split from probe.rs, which decides when a tier is asked and what its answer changes
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_llm::account_ledger::says_account_is_out;
use pierre_llm::health::{SkipReason, SkippedTier, TierProbe};
use tracing::{debug, error, info, warn};

/// A tier the boot probe left alone, and what will ask it.
pub(super) fn log_skipped_tier(skipped: &SkippedTier) {
    match skipped.reason {
        SkipReason::StartsAProcess => info!(
            tier = skipped.provider,
            position = skipped.position,
            "LLM chain tier not probed at boot; it starts in the first turn that reaches it"
        ),
        SkipReason::AccountEmpty => info!(
            tier = skipped.provider,
            position = skipped.position,
            "LLM chain tier not probed at boot; its account is known to be empty"
        ),
    }
}

/// A benched tier that answers again is an `info!`; one that stays dead is a
/// `debug!`, since its bench was already reported once.
pub(super) fn log_tier_reprobe(probe: &TierProbe) {
    match &probe.outcome {
        Ok(served_by) => info!(
            tier = probe.provider,
            position = probe.position,
            served_by,
            "LLM chain tier answers the probe again; back in the chain"
        ),
        Err(error) => debug!(
            tier = probe.provider,
            position = probe.position,
            error,
            "LLM chain tier still cannot answer the probe; stays benched"
        ),
    }
}

/// A healthy tier is an `info!` naming who answered. One that failed its
/// probe is reported with the `llm.tier_unhealthy` notify event and a log
/// line that says whether it was `benched` (see [`log_failed_tier`]).
pub(super) fn log_tier_probe(probe: &TierProbe, benched: bool) {
    match &probe.outcome {
        Ok(served_by) => info!(
            tier = probe.provider,
            position = probe.position,
            served_by,
            "LLM chain tier healthy"
        ),
        Err(error) => {
            log_failed_tier(probe, error, benched);
            // An empty account is announced once, by `llm.account_empty`, not
            // at each start.
            if says_account_is_out(error) {
                return;
            }
            info!(
                target: "notify",
                event = "llm.tier_unhealthy",
                provider = probe.provider,
                position = probe.position,
                error = error,
                "LLM chain tier failed its startup probe"
            );
        }
    }
}

/// The log line for a tier that failed its startup probe.
///
/// A tier that failed with a provider fault stays in the chain, which falls
/// through it on that fault: a `warn!`, as a slow cold start must not page on
/// every instance start. A benched tier rejected the probe itself and is
/// passed over until it answers: a `warn!` behind the head, and an `error!`,
/// which pages, for the head, since every turn is then served by a fallback.
fn log_failed_tier(probe: &TierProbe, error: &str, benched: bool) {
    if !benched {
        warn!(
            tier = probe.provider,
            position = probe.position,
            error,
            "LLM chain tier failed its startup probe; the chain is shallower than configured"
        );
        return;
    }
    log_benched_tier(probe, error);
}

fn log_benched_tier(probe: &TierProbe, error: &str) {
    if probe.position == 0 {
        error!(
            tier = probe.provider,
            position = probe.position,
            error,
            "LLM chain tier failed its startup probe; it is the head, benched: later tiers serve every turn until it answers"
        );
    } else {
        warn!(
            tier = probe.provider,
            position = probe.position,
            error,
            "LLM chain tier failed its startup probe; benched, the chain is shallower than configured"
        );
    }
}

#[cfg(test)]
mod tests {
    use pierre_llm::health::TierProbe;
    use pierre_test_support::log_capture::capture_events;

    use super::log_tier_probe;

    /// How many `llm.tier_unhealthy` events the boot probe's report of a head
    /// that failed with `error` emits.
    fn unhealthy_events(error: &str) -> usize {
        let probe = TierProbe {
            provider: "anthropic",
            position: 0,
            outcome: Err(error.to_owned()),
        };
        let (log, _guard) = capture_events();
        log_tier_probe(&probe, false);
        log.drain()
            .iter()
            .filter(|event| event.field("event") == Some("llm.tier_unhealthy"))
            .count()
    }

    #[test]
    fn a_failed_tier_is_announced_unless_its_account_is_empty() {
        assert_eq!(
            unhealthy_events("LLM provider timed out: no answer to the boot probe"),
            1,
            "a tier that failed its probe is announced"
        );
        assert_eq!(
            unhealthy_events(
                "LLM provider rate limited or out of quota: anthropic: Your credit balance is too low"
            ),
            0,
            "an empty account is announced by llm.account_empty, not at each start"
        );
    }
}

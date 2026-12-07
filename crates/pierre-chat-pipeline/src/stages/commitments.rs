// ABOUTME: Prompt-assembly stage that renders the athlete's open commitments into the agent's system prompt
// ABOUTME: State only — the discipline for recording a new one lives in the commitment_create tool description
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Open-commitment prompt block.
//!
//! Renders the promises the athlete has made and not yet been held to, so the
//! agent can reference them, and so it has the ids it needs to retract one.
//!
//! The block carries *state* and nothing else. The rule for when a new
//! commitment may be recorded — the athlete named a count and a deadline in
//! their own words, not a bare "ok" to the agent's suggestion — lives in
//! `commitment_create`'s tool description, which is already in the prompt for
//! every turn the tool is offered. Repeating it here would spend tokens on
//! every turn to say something the model has already been told, and prompt
//! budget in this harness is not free.
//!
//! Dates render in the athlete's own calendar. A commitment due "Sunday" that
//! the prompt calls Monday is worse than no block at all.

use pierre_providers::ai_scope;
use pierre_services::memory_tier::MemoryReach;
use std::fmt::Write as _;

use dravr_tronc::date_pattern;
use dravr_tronc::dates::civil_clock::resolve_zone;
use dravr_tronc::dates::{Elapsed, Pattern, Timestamp};
use pierre_core::untrusted::{cap, flatten_line};
use pierre_memory::commitments::Commitment;
use pierre_runtime_context::DataContext;

/// How many open commitments to render. Beyond a handful the athlete has not
/// made promises, they have made a training plan, and the block would crowd out
/// the rest of the prompt.
const MAX_COMMITMENTS_RENDERED: usize = 5;

/// Ceiling on the rows fetched before truncation.
const COMMITMENT_FETCH_LIMIT: i64 = 20;

/// Longest statement echoed into the prompt.
///
/// The stored value is already bounded at write time; this is the second line
/// of defense, alongside the shared whitespace and control-character collapse
/// (`flatten_line`), so a stored statement can never open what looks like a new
/// prompt section.
const MAX_RENDERED_STATEMENT: usize = 120;

/// Render one commitment as a prompt bullet.
fn render_line(commitment: &Commitment, timezone: Option<&str>) -> String {
    let target = commitment.target_sessions;
    let what = commitment.sport.as_deref().map_or_else(
        || format!("{target} sessions"),
        |sport| format!("{target} × {sport}"),
    );
    let due = local_date(commitment.window_end, timezone);
    format!(
        "- {what} by {due} — \"{}\" [id: {}]",
        cap(&flatten_line(&commitment.statement), MAX_RENDERED_STATEMENT),
        commitment.id
    )
}

/// Format an instant as the athlete's civil date.
///
/// `window_end` is local midnight *after* the due day, so a second is
/// subtracted to land back on the day the athlete was actually given.
fn local_date(window_end: Timestamp, timezone: Option<&str>) -> String {
    resolve_zone(timezone).format_with(window_end - Elapsed::seconds(1), &DUE_DAY)
}

/// `Tue 3 Nov`: the due day a commitment line names.
const DUE_DAY: Pattern<Timestamp> = date_pattern!(Timestamp, "%a %-d %b");

/// Build the block for a set of commitments, or `None` when there are none.
///
/// Split from the repository read so it can be asserted on directly.
#[must_use]
pub fn render_commitments_block(
    commitments: &[Commitment],
    timezone: Option<&str>,
) -> Option<String> {
    if commitments.is_empty() {
        return None;
    }
    let mut block = String::from("\n\n## Commitments the athlete made\n\n");
    for commitment in commitments.iter().take(MAX_COMMITMENTS_RENDERED) {
        let _ = writeln!(block, "{}", render_line(commitment, timezone));
    }
    block.push_str(
        "\nThese are their words, not your prescriptions. Each is counted against their real \
         activity data when its window closes, and they hear the result — so do not pre-empt it \
         with a verdict of your own. If they are dropping one, call `commitment_cancel` with its id.",
    );
    Some(block)
}

/// Append the athlete's open commitments to the system prompt.
///
/// Scoped to the TOOL tenant — the one the commitment was written under and the
/// one the athlete's activity data lives in. Best-effort: a repository failure
/// logs and leaves the prompt untouched rather than failing the turn.
pub async fn inject_commitments(
    data: &DataContext,
    tool_tenant_id: &str,
    user_id: &str,
    timezone: Option<&str>,
    base_prompt: String,
) -> String {
    let commitments = match data
        .repos()
        .commitments
        .list_open_commitments(
            tool_tenant_id,
            user_id,
            COMMITMENT_FETCH_LIMIT,
            ai_scope::readable_policy(),
        )
        .await
    {
        // A commitment recorded from first-party-only data stays out of an
        // external turn, and stamps a first-party one (carnet#769); one drawn
        // from data whose AI consent the athlete withdrew, or never gave,
        // stays out of every prompt (carnet#1157).
        Ok(mut list) => {
            // An open commitment is a promise the agent recorded from the
            // conversation: its memory (T3), which never reaches an outside
            // app, `sensitive_t3` given or not (carnet#1966). Over an outside
            // transport the memory gate refuses every one and tallies it; on
            // Dravr's own surfaces the reads below decide, and none reaches
            // the prompt without the athlete's `sensitive_t3` (JF 2026-11-25,
            // "Gate on tier consent", carnet#1544).
            if ai_scope::memory_withheld_outside() {
                ai_scope::retain_memory_by_stamp(
                    &mut list,
                    |commitment| commitment.transport_policy,
                    |commitment| &commitment.ai_consent_sources,
                );
            }
            ai_scope::retain_admitted(&mut list, |commitment| commitment.transport_policy);
            ai_scope::retain_consented(
                &mut list,
                |commitment| &commitment.ai_consent_sources,
                false,
            );
            MemoryReach::now().retain_memory(&mut list);
            list
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to list open commitments");
            return base_prompt;
        }
    };

    match render_commitments_block(&commitments, timezone) {
        Some(block) => format!("{base_prompt}{block}"),
        None => base_prompt,
    }
}

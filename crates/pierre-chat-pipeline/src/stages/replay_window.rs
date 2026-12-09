// ABOUTME: The replay window a turn's history and its member reads are bounded by: the newest rows, reaching back over spliced summaries
// ABOUTME: A read holds while the row it began at is in the window; a summary splices only over rows the window holds (carnet#2041)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The replay window (carnet#2041)
//!
//! A turn's history load reads the newest rows of its conversation, and a
//! compaction summary stands in for older rows it covers. The window is
//! what both reach: the newest [`history_load_limit`] rows under the filters
//! that read no member's data (W), extended back to the first row covered
//! by every summary that would be spliced over a row in it (W'). Nothing
//! before W' replays.
//!
//! The window is also what ends a hold. A row records, beside each read it
//! carries, where the read was first made: its origin. A read holds the
//! owner's free-text writes while its origin is in the window, and a row
//! whose read, or unknown mark, began before W', or at a row no longer on
//! file, replays no more: what it restates left with its origin.
//!
//! A summary whose first covered row is not on file is not spliced, and
//! neither is one that would cover a row the window drops
//! ([`covers_an_excluded_row`]): a summary restates every row it covers.

use std::collections::BTreeSet;

use pierre_core::errors::AppResult;
use pierre_core::models::{RowPlace, TenantId};
use pierre_database::repositories::WindowCount;
use pierre_database::RepositoryRegistry;
use pierre_memory::CompactionBlock;

use crate::ChatPipelineContext;

/// How many rows a turn's history load reads, which is also how many the
/// replay window counts: a generous multiple of the compaction message cap,
/// clamped to 80–500, so a long thread loads its recent working set and not
/// its full history. The multiple leaves headroom above `max_messages` for
/// compaction-block reconstruction; compaction still governs the final
/// in-prompt size.
pub(crate) fn history_load_limit(ctx: &ChatPipelineContext) -> i64 {
    i64::try_from(
        ctx.harness_config_registry
            .current_compaction()
            .max_messages
            .saturating_mul(4)
            .clamp(80, 500),
    )
    .unwrap_or(160)
}

/// A summary the window may splice, with the places of the first and last
/// rows it covers.
#[derive(Debug, Clone)]
struct CoveredSpan {
    /// The summary.
    block_id: String,
    /// Its first covered row.
    first: RowPlace,
    /// Its last covered row.
    last: RowPlace,
}

/// The window a turn replays from (W'), and the summaries it may splice.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReplayWindow {
    /// The window's oldest row; `None` when it holds the whole conversation.
    floor: Option<RowPlace>,
    /// The summaries whose every covered row is in the window.
    spans: Vec<CoveredSpan>,
}

impl ReplayWindow {
    /// The window of the conversation `conversation_id` for its participant
    /// `reader`, counted as `count` says, with the summaries `blocks` it may
    /// splice.
    ///
    /// # Errors
    ///
    /// The repository error when the window's edge or a summary's rows
    /// cannot be placed.
    pub(crate) async fn resolve(
        repos: &RepositoryRegistry,
        conversation_id: &str,
        reader: &str,
        tenant: TenantId,
        count: WindowCount<'_>,
        blocks: &[CompactionBlock],
    ) -> AppResult<Self> {
        let edge = repos
            .chat
            .prompt_window_floor(conversation_id, reader, tenant, count)
            .await?;
        if blocks.is_empty() {
            return Ok(Self {
                floor: edge,
                spans: Vec::new(),
            });
        }
        let covered: Vec<&str> = blocks
            .iter()
            .flat_map(|block| {
                [
                    block.first_message_id.as_str(),
                    block.last_message_id.as_str(),
                ]
            })
            .collect();
        let places = repos
            .chat
            .row_places(conversation_id, reader, tenant, &covered)
            .await?;
        Ok(Self::over(edge, blocks, &places))
    }

    /// The window from the newest rows' edge `edge` (W), reaching back to
    /// the first row of every summary of `blocks` that covers a row in it,
    /// until none reaches further (W'); `places` are where the summaries'
    /// rows are, and a row with none is not on file.
    fn over(edge: Option<RowPlace>, blocks: &[CompactionBlock], places: &[RowPlace]) -> Self {
        let place = |id: &str| places.iter().find(|place| place.id == id).cloned();
        let spans: Vec<CoveredSpan> = blocks
            .iter()
            .filter_map(|block| {
                let first = place(&block.first_message_id)?;
                let last = place(&block.last_message_id)?;
                (first <= last).then(|| CoveredSpan {
                    block_id: block.id.clone(),
                    first,
                    last,
                })
            })
            .collect();
        let mut floor = edge;
        // Each pass moves the edge strictly back to a summary's first row,
        // so it ends: there are finitely many.
        while let Some(reach) = floor.as_ref().and_then(|floor| {
            spans
                .iter()
                .filter(|span| span.last >= *floor && span.first < *floor)
                .map(|span| span.first.clone())
                .min()
        }) {
            floor = Some(reach);
        }
        let spans = spans
            .into_iter()
            .filter(|span| floor.as_ref().is_none_or(|floor| span.first >= *floor))
            .collect();
        Self { floor, spans }
    }

    /// The window's oldest row, `None` when it holds the whole conversation.
    pub(crate) fn floor_id(&self) -> Option<&str> {
        self.floor.as_ref().map(|floor| floor.id.as_str())
    }

    /// Whether the row at `origin` is in the window.
    pub(crate) fn holds(&self, origin: &RowPlace) -> bool {
        self.floor.as_ref().is_none_or(|floor| origin >= floor)
    }

    /// Whether the summary `block` may be spliced: every row it covers is in
    /// the window and on file, and none of them is `excluded`.
    pub(crate) fn splices(&self, block: &CompactionBlock, excluded: &BTreeSet<RowPlace>) -> bool {
        self.spans
            .iter()
            .find(|span| span.block_id == block.id)
            .is_some_and(|span| !covers_an_excluded_row(&span.first, &span.last, excluded))
    }
}

/// Whether a summary over the rows from `first` to `last` covers one of
/// `excluded`: a summary restates every row it covers, so one over a row a
/// replay drops is dropped with it. The one rule, for the turn's replay and
/// for any narrower one.
pub(crate) fn covers_an_excluded_row(
    first: &RowPlace,
    last: &RowPlace,
    excluded: &BTreeSet<RowPlace>,
) -> bool {
    first <= last
        && excluded
            .range(first.clone()..=last.clone())
            .next()
            .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::Timestamp;
    use pierre_core::transport::TransportPolicy;

    fn row(n: i64) -> RowPlace {
        RowPlace {
            at: Timestamp::from_epoch_millis(n * 1_000).expect("test setup bug: a valid instant"),
            id: format!("row-{n:03}"),
        }
    }

    fn block(id: &str, first: i64, last: i64) -> CompactionBlock {
        CompactionBlock {
            id: id.to_owned(),
            tenant_id: String::new(),
            conversation_id: String::new(),
            summary: String::new(),
            summary_tokens: 0,
            original_tokens: 0,
            first_message_id: row(first).id,
            last_message_id: row(last).id,
            created_at: Timestamp::now(),
            transport_policy: TransportPolicy::AnyTransport,
            about_user_id: None,
            audience_recorded: true,
            ai_consent_sources: Vec::new(),
        }
    }

    fn places(rows: &[i64]) -> Vec<RowPlace> {
        rows.iter().map(|n| row(*n)).collect()
    }

    // carnet#2041: a summary over a row in the window pulls the edge back
    // to its first row, and one over a row that pull reached pulls it again;
    // a summary wholly before the edge pulls nothing and splices nothing.
    #[test]
    fn the_edge_reaches_back_over_every_summary_that_covers_a_row_in_the_window() {
        let blocks = [
            block("over-the-edge", 8, 12),
            block("over-its-first-row", 4, 8),
            block("before-everything", 1, 2),
        ];
        let window = ReplayWindow::over(Some(row(10)), &blocks, &places(&[1, 2, 4, 8, 12]));
        assert_eq!(
            window.floor_id(),
            Some(row(4).id.as_str()),
            "bug: the edge did not reach the first row of the summaries over it"
        );
        let none = BTreeSet::new();
        assert!(
            window.splices(&blocks[0], &none),
            "the summary over the edge splices"
        );
        assert!(
            window.splices(&blocks[1], &none),
            "the summary it reached splices"
        );
        assert!(
            !window.splices(&blocks[2], &none),
            "bug: a summary wholly before the window was spliced"
        );
        assert!(
            window.holds(&row(4)) && !window.holds(&row(3)),
            "the edge is W'"
        );
    }

    // carnet#2041: a summary whose first covered row is not on file is not
    // spliced, and pulls the edge nowhere.
    #[test]
    fn a_summary_whose_first_row_is_gone_is_not_spliced() {
        let blocks = [block("first-row-gone", 5, 12)];
        let window = ReplayWindow::over(Some(row(10)), &blocks, &places(&[12]));
        assert_eq!(
            window.floor_id(),
            Some(row(10).id.as_str()),
            "bug: a summary whose first row is not on file moved the edge"
        );
        assert!(
            !window.splices(&blocks[0], &BTreeSet::new()),
            "bug: a summary whose first row is not on file was spliced"
        );
    }

    // carnet#2041: a summary over a row the window drops is dropped with it.
    #[test]
    fn a_summary_over_an_excluded_row_is_not_spliced() {
        let blocks = [block("covers-a-dropped-row", 4, 8)];
        let window = ReplayWindow::over(None, &blocks, &places(&[4, 8]));
        assert!(
            window.splices(&blocks[0], &BTreeSet::from([row(9)])),
            "a summary that covers no dropped row splices"
        );
        assert!(
            !window.splices(&blocks[0], &BTreeSet::from([row(6)])),
            "bug: a summary over a dropped row was spliced"
        );
        assert!(
            covers_an_excluded_row(&row(4), &row(8), &BTreeSet::from([row(8)])),
            "the last covered row is covered"
        );
    }
}

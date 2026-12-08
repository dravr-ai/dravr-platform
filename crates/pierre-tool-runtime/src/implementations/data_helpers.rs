// ABOUTME: Shared vocabulary for the data tools — coverage notes, cache eligibility
// ABOUTME: Split out of data.rs, which was frozen over the size ceiling and could not grow
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Helpers shared by the data-access tools.
//!
//! These were defined inside `data.rs` next to `GetActivitiesTool`, but most of
//! them are read from other files, so they were already a shared vocabulary
//! living in one tool's implementation.
//! Splitting them out is what the file-size gate asks for when a frozen file
//! needs to change, and it puts each item where its callers can see it.

use std::env;
use std::sync::Arc;

use dravr_tronc::dates::{CivilDate, Timestamp};

use serde_json::{json, Value};
#[cfg(feature = "tools-data")]
use tracing::debug;
use tracing::warn;

#[cfg(feature = "tools-data")]
use pierre_core::errors::{AppError, AppResult};
#[cfg(feature = "tools-data")]
use pierre_core::models::coverage::Pending;
use pierre_core::models::coverage::{
    Completeness, Coverage, CoverageWindow, IncompleteReason, WindowScope, WindowTotals,
};
#[cfg(feature = "tools-data")]
use pierre_core::models::Activity;
use pierre_core::models::TenantId;
use pierre_formatters::OutputFormat;
use pierre_providers::backend_resolver::user_facing_name;
#[cfg(feature = "tools-data")]
use pierre_providers::core::ActivityQueryParams;
#[cfg(feature = "tools-data")]
use pierre_providers::deduplication::{merge_duplicates, DedupConfig, FragmentReport};
use pierre_providers::request_budget;
#[cfg(feature = "tools-data")]
use pierre_providers::request_budget::session_read_cap;
#[cfg(feature = "tools-data")]
use pierre_services::provider_refresh::dead_connections;
use pierre_services::provider_refresh::UNREAD_PROVIDER_DIRECTIVE;
use uuid::Uuid;

#[cfg(feature = "tools-data")]
use crate::activity_fetch::{grant_window, serve_stale_activities, serve_without_primary};
use crate::activity_fetch::{FallbackServe, StaleReason};
use crate::activity_query::{count_served_list, ServedList};
#[cfg(feature = "tools-data")]
use crate::capture_sweep::FLAG_REASON;
#[cfg(feature = "tools-data")]
use crate::context::ToolExecutionContext;
use crate::implementations::stored_copy::caveat;
#[cfg(feature = "tools-data")]
use crate::protocol::reauth_notice::{flag_refused, refused_backend};
use crate::runtime::ToolRuntime;

/// How far forward the coverage probe looks from `after`.
///
/// When a historical `get_activities` query leaves `before` open, the backfill
/// gate checks cache coverage over `[after, after + 1 year]` so recent rows in
/// `[after, now]` don't mask a missing historical season.
pub const HISTORICAL_COVERAGE_BOUND_SECS: i64 = 365 * 24 * 60 * 60;

pub use crate::activity_fetch::HISTORICAL_WINDOW_READ_LIMIT;

/// Read limit (as `usize`) for the historical backfill window read.
#[must_use]
pub const fn historical_window_read_limit() -> usize {
    HISTORICAL_WINDOW_READ_LIMIT
}

/// Default fetch limit a background backfill passes to the provider so the read
/// pages the WHOLE requested window instead of stopping at the user's display
/// limit. The session's date-bounded read stops on `in_window_count >= limit`
/// OR `oldest <= after`; with a small (display) limit it caps at the recent tail
/// and never reaches the window start. A generous limit makes `oldest <= after`
/// the binding condition, so the read pages the full season.
const DEFAULT_HISTORICAL_BACKFILL_FETCH_LIMIT: usize = 2_000;

/// Fetch limit a background backfill requests.
///
/// Read from `PIERRE_HISTORICAL_BACKFILL_FETCH_LIMIT`, falling back to
/// [`DEFAULT_HISTORICAL_BACKFILL_FETCH_LIMIT`]. Admins raise this for
/// athletes with very deep histories; zero or unparseable values fall back to
/// the default.
#[must_use]
pub fn historical_backfill_fetch_limit() -> usize {
    env::var("PIERRE_HISTORICAL_BACKFILL_FETCH_LIMIT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_HISTORICAL_BACKFILL_FETCH_LIMIT)
}

/// How many activities to ask the provider for.
///
/// A window bounded on both ends ("my 2011 rides") is read whole: `limit` only
/// bounds what is shown, and the provider is asked for up to
/// [`historical_backfill_fetch_limit`]. Asking for `limit` instead returned the
/// newest `limit` activities of every sport, so a sport filter left a 63-ride
/// year as its last three December rides (carnet#874). A paged read (an
/// `offset`) and an open-ended window keep `limit`.
#[must_use]
pub fn window_fetch_limit(
    limit: usize,
    after: Option<i64>,
    before: Option<i64>,
    offset: Option<usize>,
) -> usize {
    if after.is_some() && before.is_some() && offset.unwrap_or(0) == 0 {
        historical_backfill_fetch_limit().max(limit)
    } else {
        limit
    }
}

/// Whether more activities exist than the response shows.
///
/// True when the window held more than is shown, or when the provider filled
/// the page it was asked for, so the window may extend past it. Judged on the
/// shown count alone, a sport filter that left three of twenty rows read as
/// "nothing more" (carnet#874).
#[must_use]
pub const fn pagination_has_more(
    returned_count: usize,
    window_total: usize,
    provider_filled_page: bool,
) -> bool {
    window_total > returned_count || provider_filled_page
}

/// The coverage of a read that asked the provider for `fetch_limit` rows and
/// got `page`: short of the ask (`ReadCapped`) only when rows of the asked
/// window may be left unread.
///
/// That happens in two cases: a whole-window read hit the durable row cap
/// (`fetch_limit` above the display `limit`, carnet#1481), or an `after` was
/// asked and the oldest row read is still newer than it. A full page for a
/// "latest N" read is exactly the N that were asked for, so it is complete
/// (carnet#2027).
///
/// Pagination still reports `has_more` on a full page
/// ([`pagination_has_more`]): there may be older rows, but none the read
/// asked for.
#[cfg(feature = "tools-data")]
#[must_use]
pub(crate) fn read_completeness(
    page: &[Activity],
    fetch_limit: usize,
    limit: usize,
    after: Option<i64>,
) -> Completeness {
    let filled = page.len() >= fetch_limit;
    let hit_row_cap = fetch_limit > limit;
    let short_of_after = after.is_some_and(|after| {
        page.iter()
            .map(|activity| activity.start_date().epoch_seconds())
            .min()
            .is_none_or(|oldest| oldest > after)
    });
    if filled && (hit_row_cap || short_of_after) {
        Completeness::Incomplete(IncompleteReason::ReadCapped)
    } else {
        Completeness::Complete
    }
}

/// Whether `provider`'s connection is in an unusable state (`NeedsReauth` /
/// `Revoked`) and so needs an interactive reconnect.
///
/// The historical gate consults this BEFORE spawning a background backfill: a
/// dead session would just fail the read and leave the user looping on
/// "fetching, ask again shortly". When true, `get_activities` returns
/// `provider_auth_required` instead, so the chat pipeline hands back the
/// reconnect link this turn.
///
/// Re-exported from [`pierre_core::models::connection_needs_reauth`] — the
/// single home for the scan, shared with `AuthService`. Kept re-exported here
/// so the reconnect-gate integration test can exercise the decision via this
/// module.
pub use pierre_core::models::connection_needs_reauth;

/// Whether a `get_activities` query may use the `CacheKey` response cache.
///
/// One decision governs BOTH the read short-circuit and the write-through, so
/// the two never diverge. The cache holds summaries only; a hit details the
/// recent window from the stored details, and reads no provider. Three query
/// shapes must bypass it:
///
/// * `explicit_detail` — an explicit `mode=detailed` reads the detail of the
///   older rows from the provider, which a hit never does, and the cache key
///   omits `mode`, so a summary call's entry would answer it without them.
/// * `is_historical` — a deep historical window must route through the
///   coverage-aware gate, never a TTL'd response that could keep serving a stale
///   slice after the coverage was purged. Excluding it from the WRITE too keeps
///   the cache from accumulating historical entries that are never read back.
/// * `is_custom_sort` — the cache key omits `sort_by`, and the cached-serve path
///   re-orders by date, so a cached entry cannot satisfy a "longest/oldest/…"
///   ask. A non-default sort therefore bypasses the cache on both read and write.
///
/// `pub` so the read/write contract is exercisable by the integration test suite.
#[must_use]
pub const fn response_cache_eligible(
    explicit_detail: bool,
    is_historical: bool,
    is_custom_sort: bool,
) -> bool {
    !explicit_detail && !is_historical && !is_custom_sort
}

/// The window a `get_activities` call asked for, as epoch seconds.
#[derive(Debug, Clone, Copy, Default)]
pub struct AskedWindow {
    /// The call's `after`, when it set one.
    pub after: Option<i64>,
    /// The call's `before`, when it set one.
    pub before: Option<i64>,
}

/// What a served list's coverage counts: the store's count of the window it
/// served ([`count_served_list`]), beside how many rows the list itself read.
#[derive(Debug, Clone, Default)]
pub struct WindowCount {
    /// Activities the window holds, before any display limit; `None` when
    /// nothing counted them.
    pub total: Option<usize>,
    /// Rows the list read, before its display limit. A read that filled the
    /// durable read cap may have left older activities unread, so its count
    /// is framed as a lower bound.
    pub fetched: usize,
    /// The oldest and newest day, in the athlete's zone, a counted activity
    /// started on.
    pub span: Option<(CivilDate, CivilDate)>,
    /// Count, distance, duration and climb summed over the window.
    pub totals: Option<WindowTotals>,
    /// Served rows the store does not hold, left out of `total` and `totals`.
    pub unstored: u64,
}

impl WindowCount {
    /// The store's count of `list`, which read `list.served.len()` rows
    /// before its display limit (carnet#1485, OQ6). A store that cannot be
    /// read counts nothing, and is logged: the list is still served, with no
    /// total, rather than a total the store did not make.
    pub async fn of_served(
        runtime: &Arc<dyn ToolRuntime>,
        user_id: Uuid,
        tenant_id: TenantId,
        list: ServedList<'_>,
    ) -> Self {
        let fetched = list.served.len();
        match count_served_list(runtime, user_id, tenant_id, list).await {
            Ok(counted) => Self {
                total: Some(usize::try_from(counted.totals.count).unwrap_or(usize::MAX)),
                fetched,
                span: counted.span,
                totals: Some(counted.totals),
                unstored: counted.unstored,
            },
            Err(e) => {
                warn!(%user_id, error = %e, "the served window could not be counted from the store; served with no total");
                Self {
                    fetched,
                    ..Self::default()
                }
            }
        }
    }
}

/// Build the LLM-facing `coverage` sidecar for a served activity window.
///
/// Present whenever the window's total is known and differs from what is
/// shown, the window was asked by date, a shown row is not stored, or the
/// window is incomplete. It says what was asked (`window.asked_from`/
/// `asked_to`), what the window holds (`window.oldest`/`newest`,
/// `window.total` and `totals`, the store's count), what this payload
/// returns (`returned`, and `unstored` of those the store does not hold),
/// and whether that is the whole truth for the ask (`complete`, with
/// `incomplete_reason` when it is not). A window that would be complete but
/// for shown rows the store does not hold is incomplete for that reason
/// ([`IncompleteReason::UnstoredRows`]), so a reply quoting its count is
/// re-asked; a window already short for another reason keeps that reason,
/// and its note still names the unstored rows. A count stated from an incomplete
/// window is not a fact: the note says so in the words a model acts on
/// (carnet#1481: 43 trail runs since 2020, counted from a 151-row cached
/// window, were stated as fact). A list whose read filled the durable read
/// cap frames its count as a lower bound.
///
/// Lives in the tool RESULT, not the tool's `input_schema`/description, so it
/// adds no contremaitre drift; the model renders it in the user's language,
/// so it needs no localized `messaging_strings` key.
#[must_use]
pub fn activity_coverage(
    count: WindowCount,
    returned: usize,
    asked: AskedWindow,
    completeness: Completeness,
) -> Option<Coverage> {
    let WindowCount {
        total,
        fetched,
        span,
        totals,
        unstored,
    } = count;
    let completeness = match completeness {
        Completeness::Complete if unstored > 0 => {
            Completeness::Incomplete(IncompleteReason::UnstoredRows)
        }
        other => other,
    };
    let whole = completeness.is_complete();
    if total.is_none() && whole {
        return None;
    }
    let total = total.unwrap_or(returned);
    if total <= returned && whole && asked.after.is_none() {
        return None;
    }
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let day = |epoch: Option<i64>| {
        epoch
            .and_then(|e| Timestamp::from_epoch_seconds(e).ok())
            .map(Timestamp::utc_date)
    };
    Some(Coverage {
        completeness,
        window: CoverageWindow {
            scope: WindowScope::Asked,
            asked_from: day(asked.after),
            asked_to: day(asked.before),
            oldest: span.map(|(oldest, _)| oldest),
            newest: span.map(|(_, newest)| newest),
            total: Some(count(total)),
            total_is_lower_bound: fetched >= HISTORICAL_WINDOW_READ_LIMIT,
            returned: count(returned),
            totals,
            unstored,
        },
        trustworthy_from: None,
        pending: None,
    })
}

/// Build the `coverage` a `get_segment_history` answer carries
/// ([`WindowScope::SegmentsRead`]).
///
/// The window asked, `[asked_from, asked_to]`, with `window.total` the
/// activities in it and `window.returned` those whose segment efforts were
/// read. Always present, unlike
/// [`activity_coverage`]: a segment's efforts are never more than the
/// activities read, so a model must always see how many those were.
#[cfg(feature = "tools-data")]
#[must_use]
pub(crate) fn segments_read_coverage(
    activities: usize,
    read: usize,
    asked: (CivilDate, CivilDate),
    completeness: Completeness,
    pending: Option<Pending>,
) -> Coverage {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    Coverage {
        completeness,
        window: CoverageWindow {
            scope: WindowScope::SegmentsRead,
            asked_from: Some(asked.0),
            asked_to: Some(asked.1),
            total: Some(count(activities)),
            returned: count(read),
            ..CoverageWindow::default()
        },
        trustworthy_from: None,
        pending,
    }
}

/// Build the `reconnect_required` sidecar for a window that was served WITHOUT
/// a connection the athlete has to re-authorize.
///
/// A multi-source aggregator serves what it holds and prompts for the dead
/// source alongside: an athlete with years of Strava behind a healthy connection
/// is owed that answer even while their watch token is expired. This sidecar is
/// how the reconnect signal survives the merge instead of being the only thing
/// the turn manages to say.
///
/// Lives in the tool RESULT, not the tool's `input_schema`/description, so it
/// adds no SDK or contremaitre drift. `pub` so the caveat's shape is
/// exercisable by the integration test suite.
///
/// Two readers, and they need different halves. `provider` and `note` address
/// the model, in the vocabulary an athlete uses: `reconnect_required` is on
/// `tool_results::ACTIVITIES_ENVELOPE_KEPT`, so the whole sidecar survives the
/// projection the tool loop runs the payload through, and the prefetch, which
/// keeps the prose alone, appends the note after it
/// (`tool_results::served_without_notes`). Either way the agent reads that the
/// window it is about to answer from is missing a source.
/// `provider_slug` is the backend key `tool_results::reconnect_offer_in_responses`
/// lifts out for the chat pipeline to mint a reconnect URL from —
/// `sciotte_garmin` takes the Dravr-hosted login page and `garmin` takes an
/// OAuth authorization round-trip, so the display name cannot stand in for it.
/// The projection drops it before the model reads the sidecar
/// (`reconnect::RECONNECT_BACKEND_KEY`): the backend is never the athlete's word.
#[must_use]
pub fn provider_reconnect_note(display_name: &str, backend: &str) -> Value {
    json!({
        "provider": display_name,
        "provider_slug": backend,
        "note": format!(
            "The activities above were served WITHOUT {display_name}: that connection expired and the athlete must re-authorize it. Answer the question from the activities shown, then add one short sentence that {display_name} is disconnected and that reconnecting it restores the sessions only it records."
        ),
    })
}

/// Build the `reconnect_required` sidecar for a window served from the cache
/// of a connection the athlete has to re-authorize.
///
/// The rows are that provider's own, up to where its data stops: the note says
/// the connection is dead and that nothing newer is in them, and
/// `last_synced_at` beside it says since when ([`attach_stand_in_caveat`]). The
/// shape is [`provider_reconnect_note`]'s, read by the same two readers.
#[must_use]
pub fn provider_disconnected_note(display_name: &str, backend: &str) -> Value {
    json!({
        "provider": display_name,
        "provider_slug": backend,
        "note": format!(
            "{display_name} is disconnected: its sign-in expired and the athlete must reconnect it. The {display_name} activities above are what was synced before that, and stop at `last_synced_at`: nothing newer from {display_name} is in them. Say plainly that {display_name} is disconnected and the date its data stops, before anything you state from it, and never present it as current."
        ),
    })
}

/// Build the `provider_unavailable` sidecar for a window served WITHOUT a
/// connection that could not answer just now.
///
/// Its grant stands: a rate-limited or failing token refresh over a connection
/// no refusal flagged (a flagged one is reported dead instead), a provider
/// outage. The window is as partial as one served without a dead connection,
/// so the agent is told so, but nothing here is the athlete's to fix: the note
/// says the connection is intact, and carries no `provider_slug`, since no
/// reconnect link is owed. It reaches the model by both routes
/// `reconnect_required` does: kept by the tool-loop projection on
/// `tool_results::ACTIVITIES_ENVELOPE_KEPT`, and appended to the prose by the
/// prefetch.
#[must_use]
pub fn provider_unavailable_note(display_name: &str) -> Value {
    json!({
        "provider": display_name,
        "note": format!(
            "The activities above were served WITHOUT {display_name}: its data could not be fetched just now, so sessions only {display_name} records may be missing, and its connection is intact, so do not ask the athlete to reconnect it. Answer the question from the activities shown. {UNREAD_PROVIDER_DIRECTIVE}"
        ),
    })
}

/// Build the `provider_unavailable` sidecar for a window served from the
/// elected provider's own cache after its live read failed.
///
/// The rows are the provider's, as the platform last synced them, so nothing
/// is missing but what it recorded since: the note says that, keeps the
/// connection intact (no reconnect is owed), and tells the agent not to read
/// the window's end as the athlete's last session. Same key and shape as
/// [`provider_unavailable_note`], so it reaches the model by the same routes.
#[must_use]
pub fn provider_stale_note(display_name: &str) -> Value {
    json!({
        "provider": display_name,
        "note": format!(
            "{display_name} could not be read just now, so the activities above are what was last synced from it: sessions recorded since may be missing, and its connection is intact, so do not ask the athlete to reconnect it. Answer the question from the activities shown. {UNREAD_PROVIDER_DIRECTIVE}"
        ),
    })
}

/// Log a live activity read of `provider` that failed with `error`: a
/// warning, except for a session-read cap's refusal (carnet#1661), which the
/// limiter has logged once already, on the usage target.
#[cfg(feature = "tools-data")]
pub(crate) fn log_failed_live_read(provider: &str, error: &AppError) {
    if session_read_cap(error).is_some() {
        debug!(provider = %provider, error = %error, "live activity read refused by the session-read cap");
    } else {
        warn!(provider = %provider, error = %error, "live activity read failed");
    }
}

/// The note on `what` (activities, a profile) `name` served as it was `when`
/// because the athlete's live reads of it are used up for now (carnet#1661),
/// resuming after `retry_after_secs`.
#[must_use]
pub(crate) fn read_limit_note(name: &str, what: &str, when: &str, retry_after_secs: u64) -> String {
    let minutes = request_budget::minutes_until(retry_after_secs);
    format!(
        "{name} was not read live: the athlete's live {name} reads are used up for now and \
         resume in about {minutes} min. What is above ({what}) is the copy {when}: anything \
         that changed since is missing. Its connection is intact, so do not ask the athlete \
         to reconnect it. Answer from it. {UNREAD_PROVIDER_DIRECTIVE}"
    )
}

/// The answer to an older-history read of `name` a request budget refused.
///
/// The refusal came before anything was sent (a session-read cap included,
/// carnet#1661): live reads resume at `until_ms` (unix ms), and the
/// connection is intact.
#[cfg(feature = "tools-data")]
#[must_use]
pub(crate) fn read_paused_note(name: &str, until_ms: i64) -> String {
    let wait_ms = until_ms
        .saturating_sub(Timestamp::now().epoch_millis())
        .max(0);
    let minutes = request_budget::minutes_until(u64::try_from(wait_ms / 1_000).unwrap_or(0));
    format!(
        "Older {name} history could not be fetched: the athlete's live {name} reads are used \
         up for now and resume in about {minutes} min. Its connection is intact, so do not ask \
         the athlete to reconnect it; say when the history can be fetched."
    )
}

/// Build the `provider_unavailable` sidecar for a window the provider's own
/// OAuth grant served in place of the athlete's usr/pwd session
/// (carnet#1494).
///
/// Nothing is missing: the grant is the same provider, read through its API,
/// and it vouched for the window. The note says so, so the agent neither
/// treats the window as partial nor asks for a reconnect; the session's own
/// sign-in, when it died, is asked for by the reconnect notice, not here.
#[must_use]
fn provider_served_by_grant_note(display_name: &str) -> Value {
    json!({
        "provider": display_name,
        "note": format!(
            "{display_name} could not be read through the athlete's sign-in just now, so the activities above came from its API connection instead: they are current and complete. Do not ask the athlete to reconnect it. Answer the question from the activities shown. {UNREAD_PROVIDER_DIRECTIVE}"
        ),
    })
}

/// Why the elected provider's window was not its own live read, keyed by
/// that provider's backend.
///
/// Its grant served it in its session's place, the athlete's other
/// connections served it, or its own cached window did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrimaryStandIn {
    /// Its session could not answer and the provider's own OAuth grant
    /// served the window in its place (carnet#1494).
    ServedByGrant(String),
    /// Its grant or session is dead and the window was served without it: the
    /// athlete must reconnect it.
    Dead(String),
    /// Its grant or session is dead, and its own cached window answered: the
    /// athlete must reconnect it, and its data stops where it last synced.
    DeadFromCache(String),
    /// It could not answer just now, and its connection stands.
    Unreachable(String),
    /// Its live read failed, timed out or is held back, or answered nothing
    /// over a window the cache holds its activities in, and its own cached
    /// window answered instead.
    Stale(String, StaleReason),
}

impl PrimaryStandIn {
    /// Whether the elected provider itself answered the window — its own
    /// cache, or its grant in its session's place — which counts as that
    /// connection serving the athlete.
    ///
    /// `CaptureFreshness::last_used_at` promises "live fetch or cache
    /// alike", and the active-athlete sweep selects on it. Touching only a
    /// live answer let a session read that outlives every turn's 15 s budget freeze
    /// the mark on 2026-10-19, and the sweep passed the athlete over for ten
    /// days while chat served him daily (carnet#1278). A sibling's answer
    /// (`Dead`, `Unreachable`) is still not the primary's serve.
    #[must_use]
    pub const fn served_by_the_provider(&self) -> bool {
        matches!(
            self,
            Self::Stale(..) | Self::ServedByGrant(_) | Self::DeadFromCache(_)
        )
    }

    /// The sidecar the served window carries for it, and the key it rides
    /// under: `reconnect_required` for a dead provider, `provider_unavailable`
    /// for one that could not answer or was served from its cache.
    #[must_use]
    pub fn caveat(&self) -> (&'static str, Value) {
        let (key, mut note, reason) = match self {
            Self::ServedByGrant(backend) => (
                "provider_unavailable",
                provider_served_by_grant_note(user_facing_name(backend)),
                "grant",
            ),
            Self::Dead(backend) => (
                "reconnect_required",
                provider_reconnect_note(user_facing_name(backend), backend),
                "auth",
            ),
            Self::DeadFromCache(backend) => (
                "reconnect_required",
                provider_disconnected_note(user_facing_name(backend), backend),
                "auth",
            ),
            Self::Unreachable(backend) => (
                "provider_unavailable",
                provider_unavailable_note(user_facing_name(backend)),
                "error",
            ),
            Self::Stale(backend, reason @ StaleReason::ReadLimit { .. }) => (
                "provider_unavailable",
                caveat(backend, "activities", *reason, None),
                reason.as_str(),
            ),
            Self::Stale(backend, reason) => (
                "provider_unavailable",
                provider_stale_note(user_facing_name(backend)),
                reason.as_str(),
            ),
        };
        if let Some(object) = note.as_object_mut() {
            object.insert("reason".to_owned(), Value::String(reason.to_owned()));
        }
        (key, note)
    }

    /// How complete a window this stand-in served is, or `None` when the
    /// stand-in says nothing about it: a grant that served in its session's
    /// place vouched for the window. A read past the turn's budget is still
    /// running; any other stand-in is the provider unavailable.
    #[must_use]
    pub const fn completeness(&self) -> Option<Completeness> {
        match self {
            Self::ServedByGrant(_) => None,
            Self::Stale(_, StaleReason::Timeout) => {
                Some(Completeness::Incomplete(IncompleteReason::LiveReadRunning))
            }
            Self::Dead(_) | Self::DeadFromCache(_) | Self::Unreachable(_) | Self::Stale(..) => {
                Some(Completeness::Incomplete(
                    IncompleteReason::ProviderUnavailable,
                ))
            }
        }
    }

    /// The stand-in for a window [`serve_in_place`] served: the grant's, when
    /// it answered first, else `otherwise`.
    #[must_use]
    pub fn of_fallback(fallback: &FallbackServe, primary: &str, otherwise: Self) -> Self {
        if fallback.served_by_grant.is_some() {
            Self::ServedByGrant(primary.to_owned())
        } else {
            otherwise
        }
    }

    /// The backend this stand-in is about.
    #[must_use]
    pub fn backend(&self) -> &str {
        match self {
            Self::ServedByGrant(backend)
            | Self::Dead(backend)
            | Self::DeadFromCache(backend)
            | Self::Unreachable(backend)
            | Self::Stale(backend, _) => backend,
        }
    }
}

/// The window served in place of a primary that cannot answer: for a read
/// pinned to the provider, its grant alone ([`grant_window`]: the same
/// provider, so the pin still holds), else the grant first and the athlete's
/// other connections after it ([`serve_without_primary`]). `None` when
/// nothing served a row.
#[cfg(feature = "tools-data")]
pub(super) async fn serve_in_place(
    context: &ToolExecutionContext,
    primary: &str,
    pinned: bool,
    is_historical: bool,
    params: &ActivityQueryParams,
) -> Option<FallbackServe> {
    if !pinned {
        return serve_without_primary(context, primary, is_historical, params).await;
    }
    let tenant = TenantId::from_uuid(context.tenant_id?);
    let (grant, rows) = Box::pin(grant_window(
        &context.resources,
        primary,
        context.user_id,
        tenant,
        params,
    ))
    .await?;
    if rows.is_empty() {
        return None;
    }
    let (activities, merge_report) = merge_duplicates(rows, &DedupConfig::from_env());
    Some(FallbackServe {
        activities,
        merge_report,
        served_by: vec![user_facing_name(&grant).to_owned()],
        served_by_grant: Some(grant),
    })
}

/// What answers a live read the provider refused ([`serve_refused_read`]).
#[cfg(feature = "tools-data")]
pub(super) struct RefusedServe {
    /// The rows that answer it.
    pub(super) activities: Vec<Activity>,
    /// Why they are not the provider's own live read.
    pub(super) stand_in: PrimaryStandIn,
    /// The connections they came from when the provider is not one of them,
    /// and the merge that already ran over them; nothing otherwise.
    pub(super) beside: (Vec<String>, Option<FragmentReport>),
}

/// Answer a live read of `primary` refused with `error` with what the athlete
/// still has, the reconnect riding along: the provider's own cached window,
/// which the caller merges with their other connections as it does any read of
/// it, else what those connections and the grant behind the session serve
/// ([`serve_in_place`]). The connection that refused is flagged first, as a
/// list read's refusal is everywhere else, so the next election passes over
/// it and its reconnect notice goes out.
///
/// # Errors
///
/// The typed reconnect error, naming the connection that refused, when
/// nothing answers in its place.
#[cfg(feature = "tools-data")]
pub(super) async fn serve_refused_read(
    context: &ToolExecutionContext,
    (primary, pinned, attempt_started_at): (&str, bool, Timestamp),
    params: &ActivityQueryParams,
    error: &AppError,
) -> AppResult<RefusedServe> {
    let dead = refused_backend(error, primary).unwrap_or_else(|| primary.to_owned());
    if let Some(tenant) = context.tenant_id.map(TenantId::from_uuid) {
        let (runtime, user) = (&context.resources, context.user_id);
        flag_refused(
            runtime,
            user,
            tenant,
            &dead,
            FLAG_REASON,
            attempt_started_at,
        )
        .await;
        if let Some(activities) =
            serve_stale_activities(runtime, primary, user, tenant, params).await
        {
            return Ok(RefusedServe {
                activities,
                stand_in: PrimaryStandIn::DeadFromCache(dead),
                beside: (Vec::new(), None),
            });
        }
    }
    let fallback = serve_in_place(context, primary, pinned, false, params)
        .await
        .ok_or_else(|| AppError::provider_auth_required(dead.clone()))?;
    Ok(RefusedServe {
        stand_in: PrimaryStandIn::of_fallback(&fallback, primary, PrimaryStandIn::Dead(dead)),
        activities: fallback.activities,
        beside: (fallback.served_by, Some(fallback.merge_report)),
    })
}

/// `stand_in`, worded as the dead connection it is when `provider` is one of
/// the athlete's ([`dead_connections`]): a window of its stored rows otherwise
/// goes out uncaveated, or under a note that its connection is intact.
///
/// A provider that answered live cleared its flag as it did, so a window it
/// served carries nothing.
#[cfg(feature = "tools-data")]
async fn flagged_stand_in(
    context: &ToolExecutionContext,
    tenant: TenantId,
    provider: &str,
    stand_in: Option<PrimaryStandIn>,
) -> Option<PrimaryStandIn> {
    let dead = match &stand_in {
        None => PrimaryStandIn::DeadFromCache(provider.to_owned()),
        Some(PrimaryStandIn::Stale(backend, _)) => PrimaryStandIn::DeadFromCache(backend.clone()),
        Some(PrimaryStandIn::Unreachable(backend)) => PrimaryStandIn::Dead(backend.clone()),
        Some(_) => return stand_in,
    };
    let disconnected = dead_connections(
        context.resources.repos(),
        context.resources.provider_registry(),
        context.user_id,
        tenant,
    )
    .await
    .iter()
    .any(|connection| connection.names(dead.backend()));
    if disconnected {
        Some(dead)
    } else {
        stand_in
    }
}

/// Put on a window's payload why it is not `provider`'s own live answer: the
/// caveat of what stood in for it, or of the dead connection whose stored
/// rows it is ([`flagged_stand_in`]).
#[cfg(feature = "tools-data")]
pub(super) async fn attach_caveats(
    context: &ToolExecutionContext,
    payload: Option<&mut Value>,
    provider: &str,
    stand_in: Option<PrimaryStandIn>,
) {
    let Some(tenant) = context.tenant_id.map(TenantId::from_uuid) else {
        return;
    };
    let Some(stand_in) = flagged_stand_in(context, tenant, provider, stand_in).await else {
        return;
    };
    let (runtime, user) = (&context.resources, context.user_id);
    attach_stand_in_caveat(payload, &stand_in, runtime, user, &tenant).await;
}

/// Put a stand-in's caveat on a served window's payload.
///
/// The caveat says when that provider was last synced (`last_synced_at`,
/// RFC 3339, `null` when never), so a reader knows how old "what was last
/// synced" is instead of guessing.
pub async fn attach_stand_in_caveat(
    result: Option<&mut Value>,
    stand_in: &PrimaryStandIn,
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: &TenantId,
) {
    let Some(object) = result.and_then(Value::as_object_mut) else {
        return;
    };
    let (key, mut caveat) = stand_in.caveat();
    let last_synced = runtime
        .repos()
        .activity_cache
        .latest_activity_sync(user_id, tenant_id, stand_in.backend())
        .await
        .ok()
        .flatten();
    if let Some(note) = caveat.as_object_mut() {
        note.insert(
            "last_synced_at".to_owned(),
            last_synced.map_or(Value::Null, |at| Value::String(at.to_rfc3339())),
        );
    }
    object.insert(key.to_owned(), caveat);
}

/// Pull the `format` arg, defaulting to JSON.
pub fn parse_output_format(args: &Value) -> OutputFormat {
    args.get("format")
        .and_then(Value::as_str)
        .map_or(OutputFormat::Json, OutputFormat::from_str_param)
}

// ============================================================================
// GetActivitiesTool - Retrieve user activities
// ============================================================================

/// The `message` a still-fetching historical window carries back to the model.
///
/// Two axes, because two different things are true on different paths.
///
/// `started` distinguishes the first ask from a re-ask while the same window is
/// already in flight. Repeating "I'm pulling it now" on the second one reads as
/// no progress, so that branch says the fetch is already running and never
/// repeats the ask-again line.
///
/// `followed_up` is whether anything will carry the finished window back on its
/// own: a chat turn gets it delivered into the same conversation, through the
/// channel's adapter or as a persisted turn, while a direct MCP or A2A caller
/// has no such path. Telling an athlete to ask again when the answer is already
/// on its way is the defect this exists to prevent — and telling a caller that
/// nothing will notify to sit and wait would be the mirror of it.
#[must_use]
pub fn backfill_placeholder_message(
    display_provider: &str,
    started: bool,
    followed_up: bool,
) -> String {
    if started {
        let delivery = if followed_up {
            "The finished window comes back into this conversation on its own — tell \
             the athlete it is on its way here, and do not ask them to repeat the \
             question."
        } else {
            "Ask me again shortly and it'll be ready."
        };
        format!(
            "I'm pulling your older {display_provider} history now — this can take a \
             minute. {delivery}"
        )
    } else {
        let delivery = if followed_up {
            " It comes back into this conversation on its own when it lands."
        } else {
            ""
        };
        format!(
            "Your older {display_provider} history is still being fetched from an \
             earlier request — it is not ready yet. Say so plainly, do not promise it \
             for a specific moment, and answer with the data already available.\
             {delivery}"
        )
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "tools-data")]
    use dravr_tronc::dates::Timestamp;
    #[cfg(feature = "tools-data")]
    use pierre_core::models::{Activity, ActivityBuilder, SportType};

    #[cfg(feature = "tools-data")]
    use super::read_paused_note;
    use super::{
        provider_reconnect_note, provider_stale_note, provider_unavailable_note, PrimaryStandIn,
        StaleReason, UNREAD_PROVIDER_DIRECTIVE,
    };

    /// An older-history read a request budget refused says when live reads
    /// resume, and never asks for a reconnect: it is a wait, not a failure.
    #[cfg(feature = "tools-data")]
    #[test]
    fn a_paused_history_read_says_when_live_reads_resume() {
        let until_ms = Timestamp::now().epoch_millis() + 600_000;
        let note = read_paused_note("Garmin", until_ms);
        assert!(
            note.contains("about 10 min"),
            "bug: the paused read does not name its wait: {note}"
        );
        assert!(
            note.contains("do not ask the athlete to reconnect"),
            "bug: a paused read reads as a dead connection: {note}"
        );
        let past = read_paused_note("Garmin", Timestamp::now().epoch_millis() - 5_000);
        assert!(
            past.contains("about 1 min"),
            "bug: a wait already over reads as no wait at all: {past}"
        );
    }

    /// A window served from the cache because the athlete's live reads are
    /// used up (carnet#1661) says so, and when they resume: it is not worded
    /// as a provider that failed.
    #[test]
    fn a_read_limited_window_says_its_reads_are_used_up_and_when_they_resume() {
        let stand_in = PrimaryStandIn::Stale(
            "sciotte".to_owned(),
            StaleReason::ReadLimit {
                retry_after_secs: 90,
            },
        );
        let (key, caveat) = stand_in.caveat();
        assert_eq!(
            key, "provider_unavailable",
            "bug: a read-limited window is sidecarred as a dead connection"
        );
        assert_eq!(
            caveat["reason"], "read_limit",
            "bug: a read-limited window is not tagged read_limit: {caveat}"
        );
        assert_eq!(
            caveat["retry_after_secs"], 90,
            "bug: the sidecar does not carry the refusal's wait: {caveat}"
        );
        let note = caveat["note"].as_str().unwrap_or_default();
        assert!(
            note.contains("used up for now"),
            "bug: the note does not say live reads are used up: {note}"
        );
        assert!(
            note.contains("about 2 min"),
            "bug: the note does not say when live reads resume: {note}"
        );
        assert!(
            note.contains(UNREAD_PROVIDER_DIRECTIVE),
            "bug: the note drops the unread-provider directive: {note}"
        );
        assert!(
            !note.contains("could not be read"),
            "bug: a read-limited window is worded as a failed read: {note}"
        );
    }

    /// A provider that could not answer this turn is the agent's to know and
    /// not the athlete's to hear about: on 2026-10-23 and 2026-10-27 the
    /// "add one short sentence" these notes asked for read as a broken sync.
    #[test]
    fn an_unread_provider_is_not_narrated_to_the_athlete() {
        for note in [
            provider_stale_note("Garmin"),
            provider_unavailable_note("Garmin"),
        ] {
            let text = note["note"].as_str().unwrap_or_default();
            assert!(text.contains(UNREAD_PROVIDER_DIRECTIVE), "{text}");
            assert!(text.contains("may be missing"), "{text}");
            assert!(!text.contains("add one short sentence"), "{text}");
        }
    }

    /// A dead connection is the athlete's to fix, so that one is still told.
    #[test]
    fn a_dead_connections_own_rows_say_its_data_stops_and_name_the_link_to_mint() {
        let (key, caveat) = PrimaryStandIn::DeadFromCache("sciotte_garmin".to_owned()).caveat();
        assert_eq!(
            key, "reconnect_required",
            "bug: rows of a dead connection went out without the reconnect"
        );
        assert_eq!(caveat["provider_slug"], "sciotte_garmin");
        let note = caveat["note"].as_str().unwrap_or_default();
        assert!(
            note.contains("garmin is disconnected") && note.contains("last_synced_at"),
            "bug: the note does not say the provider is disconnected, and since when: {note}"
        );
        assert!(
            !note.contains("WITHOUT") && !note.contains("intact") && !note.contains("sciotte"),
            "bug: the provider's own rows are worded as missing, intact or a backend's: {note}"
        );
    }

    #[test]
    fn a_dead_connection_is_still_told_to_the_athlete() {
        let note = provider_reconnect_note("Garmin", "sciotte_garmin");
        let text = note["note"].as_str().unwrap_or_default();
        assert!(text.contains("is disconnected"), "{text}");
        assert!(!text.contains(UNREAD_PROVIDER_DIRECTIVE), "{text}");
    }

    /// Rides starting `days_ago` days before 2026-12-01 06:00 UTC, newest first.
    #[cfg(feature = "tools-data")]
    fn rides(days_ago: &[i64]) -> Vec<Activity> {
        days_ago
            .iter()
            .map(|days| {
                let start = Timestamp::from_epoch_seconds(DEC_1_06H - days * 86_400)
                    .expect("test bug: the ride's start is a valid instant");
                ActivityBuilder::new(
                    format!("r{days}"),
                    "Ride",
                    SportType::Ride,
                    start,
                    3_600,
                    "strava",
                )
                .build()
            })
            .collect()
    }

    /// 2026-12-01T06:00:00Z.
    #[cfg(feature = "tools-data")]
    const DEC_1_06H: i64 = 1_796_104_800;

    /// A "latest five" read (no `after`, no `before`) that returns five rows
    /// got exactly what it asked for: a full page is not a short window
    /// (carnet#2027, 42 of 44 re-asked check-ins).
    #[cfg(feature = "tools-data")]
    #[test]
    fn a_full_page_for_the_latest_n_is_complete() {
        use pierre_core::models::coverage::Completeness;

        let page = rides(&[0, 1, 2, 3, 4]);
        let completeness = super::read_completeness(&page, 5, 5, None);
        assert_eq!(
            completeness,
            Completeness::Complete,
            "coverage bug: a latest-5 read that returned 5 rows was marked short"
        );
    }

    /// A dated window whose page filled before reaching its `after` may hold
    /// unread rows: it stays incomplete, and a count over it is re-asked.
    #[cfg(feature = "tools-data")]
    #[test]
    fn a_dated_window_that_stops_short_of_after_stays_incomplete() {
        use pierre_core::models::coverage::{Completeness, IncompleteReason};

        let page = rides(&[0, 1, 2, 3, 4]);
        let ten_days_back = DEC_1_06H - 10 * 86_400;
        assert_eq!(
            super::read_completeness(&page, 5, 5, Some(ten_days_back)),
            Completeness::Incomplete(IncompleteReason::ReadCapped),
            "coverage bug: a page that ended four days into a ten-day window read as complete"
        );
        assert_eq!(
            super::read_completeness(&page, 5, 5, Some(DEC_1_06H - 4 * 86_400)),
            Completeness::Complete,
            "coverage bug: a page whose oldest row reaches `after` was marked short"
        );
        assert_eq!(
            super::read_completeness(&page[..3], 5, 5, Some(ten_days_back)),
            Completeness::Complete,
            "coverage bug: a page the provider did not fill was marked short"
        );
    }

    /// The durable row cap (carnet#1481), in miniature: a whole-window read
    /// that asked the provider for more rows than it shows (2,000 against a
    /// display limit of 200 live; 3 against 2 here) and filled them stays
    /// short, whatever `after` says.
    #[cfg(feature = "tools-data")]
    #[test]
    fn a_whole_window_read_that_hits_the_row_cap_stays_incomplete() {
        use pierre_core::models::coverage::{Completeness, IncompleteReason};

        let page = rides(&[0, 1, 2]);
        assert_eq!(
            super::read_completeness(&page, 3, 2, None),
            Completeness::Incomplete(IncompleteReason::ReadCapped),
            "coverage bug: a read that filled the durable row cap read as complete"
        );
    }
}

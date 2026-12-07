// ABOUTME: The ordered DELETE statements every provider-data purge and retention expiry runs, and the move of a replaced activity's rows
// ABOUTME: One table per entry, children before the data sources they reference; both engines share them

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The statements of [`super`]'s purges, as data: which table each deletes
//! from and under which scope. See the parent module for what each purge
//! owes and why the order matters.

use crate::repositories::activity_cache::sql::CARRY_REPLACED_ROW_SQL;
use crate::repositories::activity_streams::MOVE_REPLACED_ACTIVITY_STREAMS_SQL;

/// One user's rows for one provider under one tenant, on a table whose ids
/// are `TEXT` on both engines: `$1` user id, `$2` tenant id, `$3` provider.
macro_rules! user_rows {
    () => {
        "user_id = $1 AND tenant_id = $2 AND provider = $3"
    };
}

/// [`user_rows!`] on a table whose ids are `uuid` on Postgres.
macro_rules! user_rows_cast {
    () => {
        "CAST(user_id AS TEXT) = $1 AND CAST(tenant_id AS TEXT) = $2 AND provider = $3"
    };
}

/// One user's rows for one provider on a table the person owns whichever
/// tenant they are signed in to, whose `user_id` is `uuid` on Postgres: `$1`
/// user id and `$3` provider. `$2` is bound with every other statement's and
/// read by none here: the gear ledger has no tenant to narrow it to.
macro_rules! person_rows_cast {
    () => {
        "CAST(user_id AS TEXT) = $1 AND provider = $3"
    };
}

/// The `activity_streams` rows a provider purge reaches: only those the
/// provider pushed. Uploaded and imported samples are the athlete's own
/// record, deleted with the athlete or their account, never with a provider.
macro_rules! pushed_streams {
    () => {
        "origin = 'push'"
    };
}

/// The data sources a user's purge reaches, for the time-series tables that
/// reference them.
macro_rules! user_sources {
    () => {
        concat!(
            "data_source_id IN (SELECT id FROM data_sources WHERE ",
            user_rows!(),
            ")"
        )
    };
}

/// One user's lab documents under one tenant, when the purged provider is
/// `lab_document` (`LAB_DOCUMENT_PROVIDER`): the table keeps no provider
/// column, every row being that provider's. `$1` user id, `$2` tenant id,
/// `$3` provider; the ids are `uuid` on Postgres. Their PDFs are deleted by
/// the purge service before these rows go.
macro_rules! user_lab_documents {
    () => {
        "CAST(user_id AS TEXT) = $1 AND CAST(tenant_id AS TEXT) = $2 AND $3 = 'lab_document'"
    };
}

/// Every provider row, across every user and tenant: `$1` provider.
macro_rules! provider_rows {
    () => {
        "provider = $1"
    };
}

/// The data sources a whole-provider purge reaches.
macro_rules! provider_sources {
    () => {
        "data_source_id IN (SELECT id FROM data_sources WHERE provider = $1)"
    };
}

/// A user's wellness rows for one provider, in order: `(table, statement)`,
/// each binding `$1` user id, `$2` tenant id and `$3` provider. They are
/// everything the health sync writes: the time-series points, the sleep,
/// recovery, health and daily activity rows, then the data sources all of
/// them reference. A user's purge runs them first, then
/// [`USER_ACTIVITY_ROWS_SQL`]; a wellness purge runs them alone, with the
/// sync's cursors ([`USER_SYNC_CURSORS_SQL`]).
pub(crate) const USER_WELLNESS_ROWS_SQL: [(&str, &str); 10] = [
    (
        "data_point_series",
        concat!("DELETE FROM data_point_series WHERE ", user_sources!()),
    ),
    (
        "sleep_sessions",
        concat!("DELETE FROM sleep_sessions WHERE ", user_rows!()),
    ),
    (
        "recovery_metrics",
        concat!("DELETE FROM recovery_metrics WHERE ", user_rows!()),
    ),
    (
        "health_snapshots",
        concat!("DELETE FROM health_snapshots WHERE ", user_rows!()),
    ),
    (
        "daily_activity",
        concat!("DELETE FROM daily_activity WHERE ", user_rows!()),
    ),
    // The health records an import filed (carnet#1544), uuid-keyed on
    // Postgres like feedback_messages.
    (
        "self_reports",
        concat!("DELETE FROM self_reports WHERE ", user_rows_cast!()),
    ),
    (
        "clinical_records",
        concat!("DELETE FROM clinical_records WHERE ", user_rows_cast!()),
    ),
    (
        "lab_documents",
        concat!("DELETE FROM lab_documents WHERE ", user_lab_documents!()),
    ),
    // The records outside clients proposed under an agent-write grant
    // (carnet#1544), pending or decided: purged as provider `agent_write`.
    // No data source files them, so the source-scoped purge never reaches
    // them.
    (
        "agent_written_records",
        "DELETE FROM agent_written_records WHERE CAST(user_id AS TEXT) = $1 \
         AND tenant_id = $2 AND $3 = 'agent_write'",
    ),
    (
        "data_sources",
        concat!("DELETE FROM data_sources WHERE ", user_rows!()),
    ),
];

/// The data sources of one provider a user's source-scoped purge reaches:
/// those whose `source` marker is `$4`.
macro_rules! user_marked_sources {
    () => {
        concat!(
            "data_source_id IN (SELECT id FROM data_sources WHERE ",
            user_rows!(),
            " AND source = $4)"
        )
    };
}

/// A user's wellness rows for one provider filed under its data sources
/// marked `$4`, in order, binding `$1` user id, `$2` tenant id, `$3`
/// provider and `$4` the source marker: [`USER_WELLNESS_ROWS_SQL`] narrowed
/// to one connection when two connections store wellness under the same
/// provider key (the Garmin API and the connection using usr/pwd from Dravr
/// both under `garmin`). The rows the other connection filed under its own
/// data source, and the health sync's cursors over them, stay.
pub(crate) const USER_SOURCE_WELLNESS_ROWS_SQL: [(&str, &str); 9] = [
    (
        "data_point_series",
        concat!(
            "DELETE FROM data_point_series WHERE ",
            user_marked_sources!()
        ),
    ),
    (
        "sleep_sessions",
        concat!(
            "DELETE FROM sleep_sessions WHERE ",
            user_rows!(),
            " AND ",
            user_marked_sources!()
        ),
    ),
    (
        "recovery_metrics",
        concat!(
            "DELETE FROM recovery_metrics WHERE ",
            user_rows!(),
            " AND ",
            user_marked_sources!()
        ),
    ),
    (
        "health_snapshots",
        concat!(
            "DELETE FROM health_snapshots WHERE ",
            user_rows!(),
            " AND ",
            user_marked_sources!()
        ),
    ),
    (
        "daily_activity",
        concat!(
            "DELETE FROM daily_activity WHERE ",
            user_rows!(),
            " AND ",
            user_marked_sources!()
        ),
    ),
    (
        "self_reports",
        concat!(
            "DELETE FROM self_reports WHERE ",
            user_rows_cast!(),
            " AND ",
            user_marked_sources!()
        ),
    ),
    (
        "clinical_records",
        concat!(
            "DELETE FROM clinical_records WHERE ",
            user_rows_cast!(),
            " AND ",
            user_marked_sources!()
        ),
    ),
    // A lab document is filed under the source marked `upload`.
    (
        "lab_documents",
        concat!(
            "DELETE FROM lab_documents WHERE ",
            user_lab_documents!(),
            " AND $4 = 'upload'"
        ),
    ),
    (
        "data_sources",
        concat!(
            "DELETE FROM data_sources WHERE ",
            user_rows!(),
            " AND source = $4"
        ),
    ),
];

/// A user's activity rows for one provider, which a user's purge deletes
/// after [`USER_WELLNESS_ROWS_SQL`], in order: `(table, statement)`, each
/// binding `$1` user id, `$2` tenant id and `$3` provider. The sync state
/// describing them, [`USER_SYNC_STATE_SQL`], goes after.
///
/// A route summary keeps no provider column, so it goes first, while the
/// provider's cached rows still name the activities it was read from, and
/// only when no other provider's cached row of the user holds the same id
/// (the summary may be that activity's).
pub(crate) const USER_ACTIVITY_ROWS_SQL: [(&str, &str); 10] = [
    (
        "route_summaries",
        "DELETE FROM route_summaries WHERE CAST(user_id AS TEXT) = $1 \
         AND CAST(tenant_id AS TEXT) = $2 \
         AND activity_id IN (SELECT c.activity_id FROM cached_activities c \
         WHERE c.user_id = $1 AND c.tenant_id = $2 AND c.provider = $3) \
         AND NOT EXISTS (SELECT 1 FROM cached_activities o WHERE o.user_id = $1 \
         AND o.tenant_id = $2 AND o.provider <> $3 \
         AND o.activity_id = route_summaries.activity_id)",
    ),
    (
        "cached_activities",
        concat!("DELETE FROM cached_activities WHERE ", user_rows!()),
    ),
    (
        "activity_route_tracks",
        concat!("DELETE FROM activity_route_tracks WHERE ", user_rows!()),
    ),
    (
        "activity_streams",
        concat!(
            "DELETE FROM activity_streams WHERE ",
            user_rows_cast!(),
            " AND ",
            pushed_streams!()
        ),
    ),
    (
        "pushed_activity_files",
        concat!("DELETE FROM pushed_activity_files WHERE ", user_rows!()),
    ),
    (
        "activity_conversations",
        concat!("DELETE FROM activity_conversations WHERE ", user_rows!()),
    ),
    (
        "personal_best_efforts",
        concat!(
            "DELETE FROM personal_best_efforts WHERE ",
            user_rows_cast!()
        ),
    ),
    (
        "best_effort_scans",
        concat!("DELETE FROM best_effort_scans WHERE ", user_rows_cast!()),
    ),
    (
        "personal_best_seeds",
        concat!("DELETE FROM personal_best_seeds WHERE ", user_rows_cast!()),
    ),
    (
        "activity_gear",
        concat!("DELETE FROM activity_gear WHERE ", person_rows_cast!()),
    ),
];

/// The health sync's cursors over a user's provider rows, binding `$1` user
/// id, `$2` tenant id and `$3` provider. Every `sync_state` row is one of
/// them (the sync writes no other), whichever data type it walks. Left behind
/// by a wellness purge, a cursor would tell a later sync that the emptied
/// history was already read.
pub(crate) const USER_SYNC_CURSORS_SQL: (&str, &str) = (
    "sync_state",
    concat!("DELETE FROM sync_state WHERE ", user_rows!()),
);

/// The sync state describing a user's provider rows, deleted after them by a
/// purge, binding `$1` user id, `$2` tenant id and `$3`
/// provider. Left behind, it would tell the next read that a cache emptied of
/// those rows is fresh and fully backfilled, and nothing would read them
/// again.
pub(crate) const USER_SYNC_STATE_SQL: [(&str, &str); 5] = [
    USER_SYNC_CURSORS_SQL,
    (
        "activity_fetch_freshness",
        concat!(
            "DELETE FROM activity_fetch_freshness WHERE ",
            user_rows_cast!()
        ),
    ),
    (
        "activity_fetch_failures",
        concat!(
            "DELETE FROM activity_fetch_failures WHERE ",
            user_rows_cast!()
        ),
    ),
    (
        "activity_backfill_coverage",
        concat!(
            "DELETE FROM activity_backfill_coverage WHERE ",
            user_rows_cast!()
        ),
    ),
    (
        "activity_backfill_jobs",
        concat!(
            "DELETE FROM activity_backfill_jobs WHERE ",
            user_rows_cast!()
        ),
    ),
];

/// A history walk of the user's whose API phase read the purged provider no
/// longer claims that phase, binding `$1` user id, `$2` tenant id, `$3`
/// provider, `$4` the history-walk kind and `$5` the purged-phase outcome.
///
/// The phase's rows are filed under the grant's key and go with its purge,
/// while the walk's row stays under its session's key, naming the grant in
/// `walk_backend`. Left as it was, the row would tell a reconnect that the
/// grant was walked, or is being walked, below rows that are gone.
///
/// - A walk whose API phase ended (walked, or incomplete) keeps its outcome
///   and reads as a session walked alone (`walk_backend` NULL), owed
///   nothing: no step holds it, and a grant connected beside it reopens the
///   phase.
/// - A walk still owed in its API phase is kept as owed a reopen (`$5`),
///   naming the grant still. A step of the phase may be running, its lease
///   left as it stands: the row stays the walk of the pair, so no walk of
///   the grant starts beside it on any instance. The step records nothing
///   on the row (each of its row writes requires an owed row). It writes
///   its page only while the row is owed under its lease, and takes its
///   whole page back when it reads, after the write, that this purge landed
///   during it, reading again a few times in process when that read fails.
///   When the ledger stays unreadable through those reads, it takes nothing
///   back and fails: the page its write landed after this purge's delete
///   then stays, since the step's retry stops at its check before writing.
///   Once no step holds the lease the phase is reopened below the session's
///   own rows, or the row is kept as walked when no grant is live — by the
///   step that stopped, a reconnect, or the resume sweep when the step died.
///
/// Not a removal: it is never counted as one.
pub(crate) const USER_WALK_PHASE_RESET_SQL: &str = "UPDATE activity_backfill_jobs \
     SET outcome = CASE WHEN outcome IS NULL THEN $5 ELSE outcome END, \
         walk_backend = CASE WHEN outcome IS NULL THEN walk_backend ELSE NULL END \
     WHERE CAST(user_id AS TEXT) = $1 AND CAST(tenant_id AS TEXT) = $2 \
       AND kind = $4 AND walk_backend = $3";

/// The whole-provider purge's release of every walk whose API phase read the
/// terminated provider, across every user and tenant, binding `$1` provider,
/// `$2` the history-walk kind, `$3` the walked outcome and `$4` the
/// purged-phase outcome. Same isolation exemption as [`PROVIDER_PURGE_SQL`].
///
/// Unlike [`USER_WALK_PHASE_RESET_SQL`], no walk is owed a reopen: the
/// purge deletes data, never tokens, so the terminated provider's grants
/// still stand, and a reopen would page them again. A walk still owed in its
/// API phase, or one a purge of its grant had already left owed a reopen,
/// is kept as walked; every walk reads as a session walked alone
/// (`walk_backend` NULL), owed nothing. Neither the step that stops nor the
/// resume sweep reopens it: both resolve only a row still owed a reopen. A
/// step still running keeps its lease; it records nothing on the row, and
/// lands nothing in the store once it sees the row settled. Like any session
/// walked alone, it is reopened by the next ask for the walk (a connect, a
/// first sync, a depth miss, the personal-best seed) while a grant of the
/// provider stands live beside it.
pub(crate) const PROVIDER_WALK_PHASE_RESET_SQL: &str = "UPDATE activity_backfill_jobs \
     SET walk_backend = NULL, \
         outcome = CASE WHEN outcome IS NULL OR outcome = $4 THEN $3 ELSE outcome END \
     WHERE kind = $2 AND walk_backend = $1";

/// The sync state describing a user's provider activities alone: every
/// [`USER_SYNC_STATE_SQL`] statement but the health sync's cursors, which an
/// activity purge leaves to the wellness it walks.
pub(crate) const USER_ACTIVITY_SYNC_STATE_SQL: [(&str, &str); 4] = [
    USER_SYNC_STATE_SQL[1],
    USER_SYNC_STATE_SQL[2],
    USER_SYNC_STATE_SQL[3],
    USER_SYNC_STATE_SQL[4],
];

/// One expired activity's route read, binding `$1` user id, `$2` tenant id,
/// `$3` provider and `$4` the activity id: the activity store expires the
/// activity itself, and its route goes with it, as the cache expiry's did.
pub(crate) const USER_EXPIRED_ROUTE_TRACK_SQL: (&str, &str) = (
    "activity_route_tracks",
    concat!(
        "DELETE FROM activity_route_tracks WHERE ",
        user_rows!(),
        " AND activity_id = $4"
    ),
);

/// [`user_rows!`] on the row a replacing activity already holds, aliased
/// `k` inside a move's `NOT EXISTS`.
macro_rules! held_rows {
    () => {
        "k.user_id = $1 AND k.tenant_id = $2 AND k.provider = $3"
    };
}

/// [`held_rows!`] on a table whose ids are `uuid` on Postgres.
macro_rules! held_rows_cast {
    () => {
        "CAST(k.user_id AS TEXT) = $1 AND CAST(k.tenant_id AS TEXT) = $2 AND k.provider = $3"
    };
}

/// One user's rows under one tenant, whichever provider they name, on a
/// table whose ids are `uuid` on Postgres: `$1` user id, `$2` tenant id. On
/// `route_summaries`, which keeps no provider column (an activity id names
/// its provider), `$3` is bound with every other statement's and read by
/// none here.
macro_rules! user_summary_rows {
    () => {
        "CAST(user_id AS TEXT) = $1 AND CAST(tenant_id AS TEXT) = $2"
    };
}

/// A route summary keeps no provider column, so the activity id `$4` alone
/// names whose summary it is. When another provider's cached row of the same
/// user and tenant (`$1`, `$2`) holds that id string, the summary may be that
/// activity's, and a statement of provider `$3` leaves it alone.
macro_rules! summary_unclaimed {
    () => {
        "NOT EXISTS (SELECT 1 FROM cached_activities c WHERE c.user_id = $1 \
         AND c.tenant_id = $2 AND c.provider <> $3 AND c.activity_id = $4)"
    };
}

/// The replacing activity's (`$5`) conversation link yields: the replaced
/// one (`$4`) holds a link at least as old.
macro_rules! yielding_link {
    () => {
        concat!(
            user_rows!(),
            " AND activity_id = $5 \
             AND EXISTS (SELECT 1 FROM activity_conversations l WHERE \
             l.user_id = $1 AND l.tenant_id = $2 AND l.provider = $3 \
             AND l.activity_id = $4 AND l.created_at <= activity_conversations.created_at)"
        )
    };
}

/// What a replacing activity holds of its own that yields to the replaced
/// activity's row, deleted before [`USER_REPLACED_ACTIVITY_MOVE_SQL`] runs so
/// the replaced row moves in its place. Each binds `$1` user id, `$2` tenant
/// id, `$3` provider, `$4` the replaced activity's id and `$5` the
/// replacing one's.
///
/// The replacing id can hold a row before the move only when a projection
/// stopped between caching the replacing row and moving (a failed move, a
/// process that died), and something wrote under the replacing id before the
/// retry. Those two tables are the athlete's, so a bare "the replacing id
/// keeps its own" would let that window win:
///
/// - a route read that drew no line yields to a drawn one, as the route
///   store's own writer ranks them (`activity_track::store_route_read`): a
///   drawn track proves the miss lost it;
/// - a conversation link yields to an older one: the thread the athlete
///   opened first stays the one the activity opens. Only the link goes; the
///   conversation is the athlete's and stays, its marks
///   (`chat_conversations.first_party_only` and `opened_from_activity`)
///   raised from the link first, in the same transaction
///   (`activity_conversations::RAISE_ACTIVITY_LINK_MARKS_SQL`), so a link
///   whose writer left no mark holds its thread once it is gone.
pub(crate) const USER_REPLACED_ACTIVITY_YIELD_SQL: [(&str, &str); 2] = [
    (
        "activity_route_tracks",
        concat!(
            "DELETE FROM activity_route_tracks WHERE ",
            user_rows!(),
            " AND activity_id = $5 AND track_json IS NULL \
             AND EXISTS (SELECT 1 FROM activity_route_tracks l WHERE \
             l.user_id = $1 AND l.tenant_id = $2 AND l.provider = $3 \
             AND l.activity_id = $4 AND l.track_json IS NOT NULL)"
        ),
    ),
    (
        "activity_conversations",
        concat!(
            "DELETE FROM activity_conversations WHERE ",
            yielding_link!()
        ),
    ),
];

/// What the platform keeps beside an activity, re-filed under the activity
/// that replaced it: `(table, statement)`, each binding `$1` user id, `$2`
/// tenant id, `$3` provider, `$4` the replaced activity's id and `$5` the
/// replacing one's (`ProviderDataRepository::move_replaced_activities`).
///
/// A row moves only when the replacing activity holds none of its own in
/// that table, which it keeps, once the rows of its own that yield went
/// ([`USER_REPLACED_ACTIVITY_YIELD_SQL`]);
/// [`USER_REPLACED_ACTIVITY_LEFTOVER_SQL`] then deletes what stayed under the
/// replaced id. A route summary another provider's activity may own (the
/// table keeps no provider column) neither moves nor goes. The cached row itself is not
/// moved: the replacing record's projection wrote its own, which takes the
/// replaced row's place and stored detail ([`CARRY_REPLACED_ROW_SQL`]), and
/// the activity store retracts the replaced row, releasing its gear to the
/// replacing copy (`gear_release::release_activity_gear`). A personal best
/// is one row per distance naming the run that set it, so its pointer moves
/// whatever else the replacing run holds.
pub(crate) const USER_REPLACED_ACTIVITY_MOVE_SQL: [(&str, &str); 8] = [
    ("cached_activities", CARRY_REPLACED_ROW_SQL),
    ("activity_streams", MOVE_REPLACED_ACTIVITY_STREAMS_SQL),
    (
        "activity_route_tracks",
        concat!(
            "UPDATE activity_route_tracks SET activity_id = $5 WHERE ",
            user_rows!(),
            " AND activity_id = $4 AND NOT EXISTS (SELECT 1 FROM activity_route_tracks k WHERE ",
            held_rows!(),
            " AND k.activity_id = $5)"
        ),
    ),
    (
        "pushed_activity_files",
        concat!(
            "UPDATE pushed_activity_files SET activity_id = $5 WHERE ",
            user_rows!(),
            " AND activity_id = $4 AND NOT EXISTS (SELECT 1 FROM pushed_activity_files k WHERE ",
            held_rows!(),
            " AND k.activity_id = $5)"
        ),
    ),
    (
        "activity_conversations",
        concat!(
            "UPDATE activity_conversations SET activity_id = $5 WHERE ",
            user_rows!(),
            " AND activity_id = $4 AND NOT EXISTS (SELECT 1 FROM activity_conversations k WHERE ",
            held_rows!(),
            " AND k.activity_id = $5)"
        ),
    ),
    (
        "personal_best_efforts",
        concat!(
            "UPDATE personal_best_efforts SET activity_id = $5 WHERE ",
            user_rows_cast!(),
            " AND activity_id = $4"
        ),
    ),
    (
        "best_effort_scans",
        concat!(
            "UPDATE best_effort_scans SET activity_id = $5 WHERE ",
            user_rows_cast!(),
            " AND activity_id = $4 AND NOT EXISTS (SELECT 1 FROM best_effort_scans k WHERE ",
            held_rows_cast!(),
            " AND k.activity_id = $5)"
        ),
    ),
    (
        "route_summaries",
        concat!(
            "UPDATE route_summaries SET activity_id = $5 WHERE ",
            user_summary_rows!(),
            " AND activity_id = $4 AND NOT EXISTS (SELECT 1 FROM route_summaries k WHERE \
             CAST(k.user_id AS TEXT) = $1 AND CAST(k.tenant_id AS TEXT) = $2 \
             AND k.activity_id = $5) AND ",
            summary_unclaimed!()
        ),
    ),
];

/// What stayed under a replaced activity's id once
/// [`USER_REPLACED_ACTIVITY_MOVE_SQL`] ran, deleted: the replacing activity
/// held its own row in that table. Each binds `$1` user id, `$2` tenant id,
/// `$3` provider and `$4` the activity's id. A conversation's link goes,
/// never the conversation, which is the athlete's and keeps its marks
/// (`chat_conversations.first_party_only` and `opened_from_activity`), raised
/// from the link before it goes, in the same transaction
/// (`activity_conversations::RAISE_ACTIVITY_LINK_MARKS_SQL`), so neither a
/// replaced nor an erased activity opens its thread to external readers or
/// to personal-thread adoption, even when the link's writer left no mark. An
/// erased activity's rows go through the same statements
/// (`ProviderDataRepository::erase_provider_activities`).
pub(crate) const USER_REPLACED_ACTIVITY_LEFTOVER_SQL: [(&str, &str); 6] = [
    (
        "activity_streams",
        concat!(
            "DELETE FROM activity_streams WHERE ",
            user_rows_cast!(),
            " AND activity_id = $4"
        ),
    ),
    (
        "activity_route_tracks",
        concat!(
            "DELETE FROM activity_route_tracks WHERE ",
            user_rows!(),
            " AND activity_id = $4"
        ),
    ),
    (
        "pushed_activity_files",
        concat!(
            "DELETE FROM pushed_activity_files WHERE ",
            user_rows!(),
            " AND activity_id = $4"
        ),
    ),
    (
        "activity_conversations",
        concat!(
            "DELETE FROM activity_conversations WHERE ",
            user_rows!(),
            " AND activity_id = $4"
        ),
    ),
    (
        "best_effort_scans",
        concat!(
            "DELETE FROM best_effort_scans WHERE ",
            user_rows_cast!(),
            " AND activity_id = $4"
        ),
    ),
    (
        "route_summaries",
        concat!(
            "DELETE FROM route_summaries WHERE ",
            user_summary_rows!(),
            " AND activity_id = $4 AND ",
            summary_unclaimed!()
        ),
    ),
];

/// The run `$3` stands under no other key than the erased one (`$4`): no
/// other cached row of the user (`$1`) in the tenant (`$2`) holds its id. A
/// mirror's copy, the grant's and the athlete's imported export of the same
/// service share the id, so erasing one copy leaves what the run set while
/// another is served.
macro_rules! run_unserved_elsewhere {
    () => {
        "NOT EXISTS (SELECT 1 FROM cached_activities c WHERE c.user_id = $1 \
         AND c.tenant_id = $2 AND c.provider <> $4 AND c.activity_id = $3)"
    };
}

/// What an erased activity's run set, deleted: `(table, statement)`, each
/// binding `$1` user id, `$2` tenant id, `$3` the erased activity's id, `$4`
/// the key it was erased under and `$5` one of the keys the run's service
/// records it under. A best it set stops being served, unless another copy
/// of the run is still served (`run_unserved_elsewhere!`);
/// [`USER_BEST_EFFORTS_REMEASURE_SQL`] then lets the athlete's other runs set
/// it again.
///
/// Run once per key of the erased copy's service: the grant's copy, its
/// mirror's and the imported export's each record the run under their own
/// key (`strava`, `strava_archive`), and the copy erased last is not always
/// the one whose key the best names. Never another service's key: a run of
/// another service may carry the same id string, and its best is its own.
pub(crate) const USER_ERASED_ACTIVITY_BEST_SQL: [(&str, &str); 2] = [
    (
        "personal_best_efforts",
        concat!(
            "DELETE FROM personal_best_efforts WHERE ",
            user_summary_rows!(),
            " AND activity_id = $3 AND provider = $5 AND ",
            run_unserved_elsewhere!()
        ),
    ),
    (
        "best_effort_scans",
        concat!(
            "DELETE FROM best_effort_scans WHERE ",
            user_summary_rows!(),
            " AND activity_id = $3 AND provider = $5 AND ",
            run_unserved_elsewhere!()
        ),
    ),
];

/// An erased activity's cached row, deleted in the erasure's transaction
/// before what is kept beside it, so the row and its kept rows go together
/// or not at all. Binds `$1` user id, `$2` tenant id, `$3` provider and `$4`
/// the activity's id, as [`USER_REPLACED_ACTIVITY_LEFTOVER_SQL`] does.
pub(crate) const USER_ERASED_CACHED_ROW_SQL: (&str, &str) = (
    "cached_activities",
    concat!(
        "DELETE FROM cached_activities WHERE ",
        user_rows!(),
        " AND activity_id = $4"
    ),
);

/// Every run of one user under one tenant measured again, run when an erased
/// activity held one of their personal bests: the next best at that distance
/// is one of their other runs, and each was recorded scanned, so nothing
/// would measure it again. Their scans go, and the walk of each provider's
/// history starts over, measuring every run silently, as a first walk does:
/// until it completes nothing is announced. Each binds `$1` user id and `$2`
/// tenant id; a best is per user and tenant, whichever provider's run set it.
pub(crate) const USER_BEST_EFFORTS_REMEASURE_SQL: [(&str, &str); 2] = [
    (
        "best_effort_scans",
        "DELETE FROM best_effort_scans WHERE CAST(user_id AS TEXT) = $1 \
         AND CAST(tenant_id AS TEXT) = $2",
    ),
    (
        "personal_best_seeds",
        "DELETE FROM personal_best_seeds WHERE CAST(user_id AS TEXT) = $1 \
         AND CAST(tenant_id AS TEXT) = $2",
    ),
];

/// A user's wellness copies of a provider held past its retention, in order:
/// `(table, statement)`, each binding `$1` user id, `$2` tenant id, `$3`
/// provider and `$4` the cutoff instant.
///
/// A copy's age is when it was last written from the provider: `synced_at`,
/// which every writer refreshes on each re-sync. A point stored before
/// `data_point_series` had a sync time cannot show its age and counts as
/// expired. The provider's activities are not here: the activity store
/// (dravr-barrage) expires them under the same policy, by when each was last
/// read, and retracts what it expires from the cache.
pub(crate) const USER_EXPIRED_WELLNESS_SQL: [(&str, &str); 5] = [
    (
        "data_point_series",
        concat!(
            "DELETE FROM data_point_series WHERE ",
            user_sources!(),
            " AND (synced_at IS NULL OR synced_at < $4)"
        ),
    ),
    (
        "sleep_sessions",
        concat!(
            "DELETE FROM sleep_sessions WHERE ",
            user_rows!(),
            " AND synced_at < $4"
        ),
    ),
    (
        "recovery_metrics",
        concat!(
            "DELETE FROM recovery_metrics WHERE ",
            user_rows!(),
            " AND synced_at < $4"
        ),
    ),
    (
        "health_snapshots",
        concat!(
            "DELETE FROM health_snapshots WHERE ",
            user_rows!(),
            " AND synced_at < $4"
        ),
    ),
    (
        "daily_activity",
        concat!(
            "DELETE FROM daily_activity WHERE ",
            user_rows!(),
            " AND synced_at < $4"
        ),
    ),
];

/// Every `(user_id, tenant_id)` holding a wellness copy of `$1`'s data
/// written before `$2`, across the tables [`USER_EXPIRED_WELLNESS_SQL`]
/// expires from.
///
/// ISOLATION EXEMPTION: this read spans every tenant on purpose. It serves
/// the retention sweep, a system worker that enforces the retention policy
/// wherever a provider's data is held, and returns only ids; every delete it
/// leads to is scoped to one user in one tenant.
pub(crate) const EXPIRED_WELLNESS_SCOPES_SQL: &str = "\
    SELECT user_id, tenant_id FROM sleep_sessions WHERE provider = $1 AND synced_at < $2 \
    UNION SELECT user_id, tenant_id FROM recovery_metrics WHERE provider = $1 AND synced_at < $2 \
    UNION SELECT user_id, tenant_id FROM health_snapshots WHERE provider = $1 AND synced_at < $2 \
    UNION SELECT user_id, tenant_id FROM daily_activity WHERE provider = $1 AND synced_at < $2 \
    UNION SELECT ds.user_id, ds.tenant_id FROM data_sources ds \
        JOIN data_point_series p ON p.data_source_id = ds.id \
        WHERE ds.provider = $1 AND (p.synced_at IS NULL OR p.synced_at < $2)";

/// The attestation row every purge writes in its own transaction: `$1` id,
/// `$2` tenant id and `$3` user id (both NULL on a whole-provider purge), `$4`
/// provider, `$5` reason, `$6` rows removed, `$7` when.
pub(crate) const INSERT_PURGE_RECORD_SQL: &str = "INSERT INTO provider_data_purges \
     (id, tenant_id, user_id, provider, reason, rows_removed, purged_at) \
     VALUES ($1, $2, $3, $4, $5, $6, $7)";

/// A provider's attestation rows, newest first: `$1` provider, `$2` limit.
///
/// ISOLATION EXEMPTION: the attestation a provider's terms ask for covers the
/// whole platform, so this read spans every tenant. It is reachable only from
/// the super-admin route, and the rows hold ids, counts and times, never
/// provider data.
pub(crate) const LIST_PURGE_RECORDS_SQL: &str = "SELECT id, tenant_id, user_id, provider, \
     reason, rows_removed, purged_at FROM provider_data_purges WHERE provider = $1 \
     ORDER BY purged_at DESC LIMIT $2";

/// The reasons of the purges of `$1`'s data that reached the user `$3` in
/// the tenant `$4`, theirs or the admin's whole-provider purge (both ids
/// NULL), committed at or after `$2`.
pub(crate) const PURGE_REASONS_SINCE_SQL: &str = "SELECT reason FROM provider_data_purges \
     WHERE provider = $1 AND purged_at >= $2 \
       AND ((user_id = $3 AND tenant_id = $4) OR (user_id IS NULL AND tenant_id IS NULL))";

/// What a whole-provider purge deletes, in the same order as
/// [`USER_WELLNESS_ROWS_SQL`], [`USER_ACTIVITY_ROWS_SQL`] then
/// [`USER_SYNC_STATE_SQL`], each statement binding `$1` provider.
///
/// ISOLATION EXEMPTION: these statements carry neither `tenant_id` nor
/// `user_id` on purpose. They serve the admin's termination purge, which a
/// provider's terms can require across the whole platform (WHOOP API Terms
/// §7), and are reachable only from the super-admin route that audits the
/// call. No tenant- or user-facing path may run them.
pub(crate) const PROVIDER_PURGE_SQL: [(&str, &str); 25] = [
    (
        "data_point_series",
        concat!("DELETE FROM data_point_series WHERE ", provider_sources!()),
    ),
    (
        "sleep_sessions",
        concat!("DELETE FROM sleep_sessions WHERE ", provider_rows!()),
    ),
    (
        "recovery_metrics",
        concat!("DELETE FROM recovery_metrics WHERE ", provider_rows!()),
    ),
    (
        "health_snapshots",
        concat!("DELETE FROM health_snapshots WHERE ", provider_rows!()),
    ),
    (
        "daily_activity",
        concat!("DELETE FROM daily_activity WHERE ", provider_rows!()),
    ),
    (
        "self_reports",
        concat!("DELETE FROM self_reports WHERE ", provider_rows!()),
    ),
    (
        "clinical_records",
        concat!("DELETE FROM clinical_records WHERE ", provider_rows!()),
    ),
    // Every row is the `lab_document` provider's; their PDFs are deleted by
    // the purge service first.
    (
        "lab_documents",
        "DELETE FROM lab_documents WHERE $1 = 'lab_document'",
    ),
    (
        "agent_written_records",
        "DELETE FROM agent_written_records WHERE $1 = 'agent_write'",
    ),
    (
        "data_sources",
        concat!("DELETE FROM data_sources WHERE ", provider_rows!()),
    ),
    (
        "route_summaries",
        "DELETE FROM route_summaries WHERE EXISTS (SELECT 1 FROM cached_activities c \
         WHERE c.provider = $1 AND c.user_id = CAST(route_summaries.user_id AS TEXT) \
         AND c.tenant_id = CAST(route_summaries.tenant_id AS TEXT) \
         AND c.activity_id = route_summaries.activity_id) \
         AND NOT EXISTS (SELECT 1 FROM cached_activities o WHERE o.provider <> $1 \
         AND o.user_id = CAST(route_summaries.user_id AS TEXT) \
         AND o.tenant_id = CAST(route_summaries.tenant_id AS TEXT) \
         AND o.activity_id = route_summaries.activity_id)",
    ),
    (
        "cached_activities",
        concat!("DELETE FROM cached_activities WHERE ", provider_rows!()),
    ),
    (
        "activity_route_tracks",
        concat!("DELETE FROM activity_route_tracks WHERE ", provider_rows!()),
    ),
    (
        "activity_streams",
        concat!(
            "DELETE FROM activity_streams WHERE ",
            provider_rows!(),
            " AND ",
            pushed_streams!()
        ),
    ),
    (
        "pushed_activity_files",
        concat!("DELETE FROM pushed_activity_files WHERE ", provider_rows!()),
    ),
    (
        "activity_conversations",
        concat!(
            "DELETE FROM activity_conversations WHERE ",
            provider_rows!()
        ),
    ),
    (
        "personal_best_efforts",
        concat!("DELETE FROM personal_best_efforts WHERE ", provider_rows!()),
    ),
    (
        "best_effort_scans",
        concat!("DELETE FROM best_effort_scans WHERE ", provider_rows!()),
    ),
    (
        "personal_best_seeds",
        concat!("DELETE FROM personal_best_seeds WHERE ", provider_rows!()),
    ),
    (
        "activity_gear",
        concat!("DELETE FROM activity_gear WHERE ", provider_rows!()),
    ),
    (
        "sync_state",
        concat!("DELETE FROM sync_state WHERE ", provider_rows!()),
    ),
    (
        "activity_fetch_freshness",
        concat!(
            "DELETE FROM activity_fetch_freshness WHERE ",
            provider_rows!()
        ),
    ),
    (
        "activity_fetch_failures",
        concat!(
            "DELETE FROM activity_fetch_failures WHERE ",
            provider_rows!()
        ),
    ),
    (
        "activity_backfill_coverage",
        concat!(
            "DELETE FROM activity_backfill_coverage WHERE ",
            provider_rows!()
        ),
    ),
    (
        "activity_backfill_jobs",
        concat!(
            "DELETE FROM activity_backfill_jobs WHERE ",
            provider_rows!()
        ),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repositories::agent_written_records::AGENT_WRITE_PROVIDER;
    use crate::repositories::health_records::{LAB_DOCUMENT_PROVIDER, LAB_DOCUMENT_SOURCE_MARKER};

    #[test]
    fn the_agent_write_purges_name_the_agent_write_provider() {
        let provider = format!("'{AGENT_WRITE_PROVIDER}'");
        for set in [&USER_WELLNESS_ROWS_SQL[..], &PROVIDER_PURGE_SQL[..]] {
            let statement = set
                .iter()
                .find(|(table, _)| *table == "agent_written_records")
                .map(|(_, statement)| *statement)
                .expect("bug: a purge leaves the agent_written_records rows");
            assert!(statement.contains(&provider), "bug: {statement}");
        }
    }

    #[test]
    fn the_purge_statements_name_the_lab_document_provider_and_source() {
        let lab = |set: &[(&str, &str)]| -> String {
            set.iter()
                .find(|(table, _)| *table == "lab_documents")
                .map(|(_, statement)| (*statement).to_owned())
                .expect("bug: a purge leaves the lab_documents rows")
        };
        let provider = format!("'{LAB_DOCUMENT_PROVIDER}'");
        for statement in [
            lab(&USER_WELLNESS_ROWS_SQL),
            lab(&USER_SOURCE_WELLNESS_ROWS_SQL),
            lab(&PROVIDER_PURGE_SQL),
        ] {
            assert!(
                statement.contains(&provider),
                "bug: a lab_documents purge names another provider: {statement}"
            );
        }
        assert!(
            lab(&USER_SOURCE_WELLNESS_ROWS_SQL)
                .contains(&format!("'{LAB_DOCUMENT_SOURCE_MARKER}'")),
            "bug: the source-scoped purge names another marker"
        );
    }
}

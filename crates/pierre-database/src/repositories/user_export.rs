// ABOUTME: The tables an athlete's own data export reads, the columns it never reads, and the tables it leaves out with a reason each
// ABOUTME: One list drives both backends' page statements, so what is exported and what is withheld cannot drift apart
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What `GET /api/user/export` reads (carnet#1346, ADR-011).
//!
//! Law 25 s.27 and GDPR Article 20 give a person the personal information
//! they supplied, in a structured and commonly used format. The export is a
//! single JSON document of table name to rows, built from
//! [`USER_EXPORT_TABLES`]; it is **not** the OKF context bundle ADR-011
//! describes (`render_okf_bundle` renders what the assistant is shown, a
//! digest of the athlete's data), and it replaces nothing in the prompt path.
//! ADR-011's "the same export doubles as the Article 20 artifact" is satisfied
//! by this document instead: the stored rows themselves, not a rendering.
//!
//! # Included
//!
//! Every table that holds the athlete as the data subject:
//!
//! - the account and its settings (`users`, profile, preferences, units,
//!   onboarding, physiology, fitness configuration, consents, notification
//!   preferences, tenant memberships, federated identities);
//! - what providers delivered (connections, data sources, activities and their
//!   streams and routes, sleep, recovery, health snapshots, daily activity,
//!   personal bests, gear, uploaded-file records);
//! - what the athlete built or said (training plans and weeks, workouts,
//!   recipes, commitments, facts, notes, follow-ups, conversations and their
//!   messages, feedback, group membership and room transcript, messaging
//!   links, sessions and messages, agents they authored, the tasks their
//!   connected agents ran);
//! - what the service recorded about the account in their name (notifications,
//!   LLM usage, usage counters, subscription, consent and purge records, and
//!   the names and creation dates of their API keys and MCP tokens).
//!
//! # Excluded, and why
//!
//! - **What the athlete's own screen withholds**: of `chat_messages` and
//!   `compaction_blocks`, a row about a group member the athlete may no
//!   longer read, every platform row after it in its topic, and a summary
//!   covering one (carnet#1422, carnet#1511). Of `messaging_messages`, an
//!   outbound row copying such a reply, or naming no reply at all; of
//!   `a2a_tasks`, a task about such a member, or one that cannot be decided
//!   (carnet#1511 design call 7). The route leaves them out row by row
//!   (`pierre_routes_auth::data_export`), by the rule the transcript route
//!   serves (`pierre_services::transcript_reading`).
//! - **Credentials**: password hash, OAuth access and refresh tokens, API-key
//!   and MCP-token hashes, session and refresh tokens, authorization codes,
//!   one-time codes, verification and reset tokens, push tokens, bring-your-own
//!   LLM and OAuth-app secrets, signing keys. Whole tables where the table is
//!   only a credential ([`USER_EXPORT_EXCLUDED_TABLES`]), named columns where
//!   the row is the athlete's ([`UserExportTable::excluded`]).
//! - **Raw bytes**: the original uploaded and pushed activity files. Their
//!   parsed content is exported (`cached_activities`, `activity_streams`); the
//!   bytes would make the response unbounded in size. The kept originals of
//!   archive imports, the uploaded files and the feedback screenshots come as
//!   the originals bundle the same document names in `originals`, built on
//!   request. A pushed file's bytes (`pushed_activity_files.file_bytes`) are
//!   in neither: the row is a retry buffer of at most 24 hours, deleted once
//!   its samples land in `activity_streams`, so nothing is kept to hand out.
//! - **Operational state with no meaning outside the service**: sync cursors,
//!   backfill jobs and leases, queues, delivery receipts, rate-limit and tier
//!   overrides an admin set, worker bookkeeping.
//! - **Other people's records**: what a human coach wrote about the athlete
//!   (their thread, flags and dismissals), shared groups and their invites, an
//!   admin's own audit trail. Law 25 s.27 covers information collected
//!   from the person; these are the coach's and the admin's records.
//! - **Security and request logs** (`audit_events`, `jwt_usage`,
//!   `request_logs`): retained for abuse investigation; whether an access
//!   request must include them is a counsel question, not decided here.
//!
//! Every table a query reads is filtered by the athlete (`user_id`, or the
//! column naming them) and, where it has a `tenant_id`, by the tenants the
//! athlete belongs to. `tests/it/user_export_test.rs` holds this list
//! against the live schema: a table with a user-keyed column that is in
//! neither list, a column that looks like a credential and is not withheld, or
//! a binary column that is not withheld, fails the build.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;

use super::tenants::member_tenant_ids_sql;
use serde_json::Value;
use uuid::Uuid;

/// One table the export reads.
#[derive(Debug, Clone, Copy)]
pub struct UserExportTable {
    /// The table, which is also the key its rows take in the export.
    pub name: &'static str,
    /// The column that scopes the table by tenant, when it has one. Rows in a
    /// tenant the athlete does not belong to are never read; a row with no
    /// tenant at all is the athlete's own and is.
    pub tenant_column: Option<&'static str>,
    /// Columns the export never carries: credentials, raw bytes, and a figure
    /// its owner is never shown.
    pub excluded: &'static [&'static str],
    /// Rows read per page. Tables whose rows carry a document (streams, route
    /// tracks) read few at a time so one page stays small.
    pub page_rows: i64,
    /// The table's primary key, which orders its pages. Unlike a row's position
    /// it does not move when the row is updated, so a row changed during an
    /// export is neither dropped nor repeated.
    pub key_columns: &'static [&'static str],
    /// The type of each column of [`Self::key_columns`], which the `PostgreSQL`
    /// statement casts a page's start to: `uuid`, `date` or `text`.
    pub key_kinds: &'static [&'static str],
    /// One page on `SQLite`: `$1` the athlete's id as text, `$2` the limit,
    /// `$3` the key the page starts after.
    pub sqlite_page_sql: &'static str,
    /// One page on `PostgreSQL`: `$1` the athlete's id as text, `$2` the limit,
    /// `$3` the key the page starts after, `$4` the columns to drop, each row
    /// as one `jsonb`. The page starts at its key through the primary key's
    /// index, and only the rows of the page are turned into documents, so a
    /// page costs the same however many rows the athlete has.
    pub postgres_page_sql: &'static str,
}

/// The alias of the page key a page statement returns beside each row's columns.
pub(crate) const USER_EXPORT_KEY_ALIAS_SQL: &str = "export_key";

/// One page of a table's rows.
#[derive(Debug, Default)]
pub struct UserExportPage {
    /// The rows, each a JSON object of its columns.
    pub rows: Vec<Value>,
    /// The key of the last row, which the next page starts after.
    pub last_key: Option<String>,
}

/// Whether the person `$1` ever had a member's data within reach by `$2`
/// (carnet#1511 design §6.3): a group membership joined by then, left or
/// not; a group they coach; coach access held or once granted; a granted
/// coach-access request; a coach read or a reply review made as coach; or a
/// place in a conversation someone else owns. Each one is a way another
/// member's data could have reached them; none of these rows is ever deleted
/// by the repositories but with the account or by its reset, which the
/// design states as the residual.
pub(crate) const MEMBER_HISTORY_SQL: &str = "SELECT \
    EXISTS (SELECT 1 FROM coaching_group_members gm WHERE gm.user_id = $1 AND gm.joined_at <= $2) \
    OR EXISTS (SELECT 1 FROM coaching_groups g WHERE g.coach_user_id = $1) \
    OR EXISTS (SELECT 1 FROM users u WHERE u.id = $1 \
               AND (u.manages_roster = TRUE OR u.manages_roster_granted_at IS NOT NULL)) \
    OR EXISTS (SELECT 1 FROM coach_access_requests r WHERE r.user_id = $1 AND r.status = 'granted') \
    OR EXISTS (SELECT 1 FROM coach_data_reads d WHERE d.coach_user_id = $1) \
    OR EXISTS (SELECT 1 FROM coach_reply_reviews v WHERE v.coach_user_id = $1) \
    OR EXISTS (SELECT 1 FROM conversation_participants p \
               JOIN chat_conversations c ON c.id = p.conversation_id \
               WHERE p.user_id = $1 AND p.role = 'member' AND c.user_id <> $1) \
    AS member_history";

/// Read an athlete's rows one page at a time.
///
/// A page is read and serialized, then dropped before the next is read, so the
/// export holds one page of rows in memory however much data the athlete has.
#[async_trait]
pub trait UserExportRepository: Send + Sync {
    /// The rows of `table` that belong to `user_id`, `table.page_rows` at a
    /// time, starting after the key `after` (empty for the first page), each a
    /// JSON object of its columns without [`UserExportTable::excluded`]. Empty
    /// past the last row.
    async fn export_page(
        &self,
        table: &UserExportTable,
        user_id: Uuid,
        after: &str,
    ) -> AppResult<UserExportPage>;

    /// Whether `user_id` ever had another member's data within reach by
    /// `at` (a membership joined by then, a group coached, coach access, a
    /// coach read or review, a place in another's conversation): what the
    /// export's legacy rule asks
    /// before keeping a row it cannot attribute (carnet#1511 design §6.2).
    async fn has_member_history(&self, user_id: Uuid, at: Timestamp) -> AppResult<bool>;
}

/// `$1`, the athlete's id, written so it compares to a column of `$kind`
/// directly and the column's index stays usable. `SQLite` keeps every id as
/// text; `PostgreSQL` holds `uuid` and text id columns side by side.
macro_rules! athlete_id {
    (sqlite, $kind:tt) => {
        "$1"
    };
    (postgres, uuid) => {
        "CAST($1 AS uuid)"
    };
    (postgres, text) => {
        "$1"
    };
}

/// The tenants an athlete belongs to, as text: their memberships and the
/// tenant their account names.
macro_rules! member_tenants {
    ($backend:tt) => {
        member_tenant_ids_sql!(athlete_id!($backend, uuid))
    };
}

/// A column held to the athlete's tenants; a null tenant is the athlete's own.
macro_rules! within_member_tenants {
    ($backend:tt, $column:literal) => {
        concat!(
            "(",
            $column,
            " IS NULL OR CAST(",
            $column,
            " AS TEXT) IN (",
            member_tenants!($backend),
            "))"
        )
    };
}

/// The athlete's rows of a table: by a column naming them, of the type named,
/// or through a parent table the athlete owns inside their tenants.
macro_rules! athlete_rows {
    ($backend:tt, [uuid $column:literal]) => {
        concat!($column, " = ", athlete_id!($backend, uuid))
    };
    ($backend:tt, [text $column:literal]) => {
        concat!($column, " = ", athlete_id!($backend, text))
    };
    ($backend:tt, [conversations]) => {
        concat!(
            "conversation_id IN (SELECT c.id FROM chat_conversations c WHERE c.user_id = ",
            athlete_id!($backend, uuid),
            " AND ",
            within_member_tenants!($backend, "c.tenant_id"),
            ")"
        )
    };
    // A task carries no user column: `session_token` holds the athlete's own
    // key, or the id of a client they registered.
    ($backend:tt, [a2a_tasks]) => {
        concat!(
            "session_token = 'user:' || ",
            athlete_id!($backend, text),
            " OR session_token IN (SELECT c.client_id FROM a2a_clients c WHERE c.user_id = ",
            athlete_id!($backend, uuid),
            ")"
        )
    };
    ($backend:tt, [sessions]) => {
        concat!(
            "session_id IN (SELECT s.id FROM messaging_sessions s WHERE s.user_id = ",
            athlete_id!($backend, uuid),
            " AND ",
            within_member_tenants!($backend, "s.tenant_id"),
            ")"
        )
    };
    ($backend:tt, [sources]) => {
        concat!(
            "data_source_id IN (SELECT d.id FROM data_sources d WHERE d.user_id = ",
            athlete_id!($backend, text),
            " AND ",
            within_member_tenants!($backend, "d.tenant_id"),
            ")"
        )
    };
    ($backend:tt, [recipes]) => {
        concat!(
            "recipe_id IN (SELECT r.id FROM recipes r WHERE r.user_id = ",
            athlete_id!($backend, uuid),
            " AND ",
            within_member_tenants!($backend, "r.tenant_id"),
            ")"
        )
    };
}

/// The tenant filter for a table: none, or its column held to the athlete's
/// tenants.
macro_rules! tenant_filter {
    ($backend:tt, none) => {
        ""
    };
    ($backend:tt, $column:literal) => {
        concat!(" AND ", within_member_tenants!($backend, $column))
    };
}

/// The tenant column a filter names, if any.
macro_rules! tenant_column {
    (none) => {
        None
    };
    ($column:literal) => {
        Some($column)
    };
}

/// A primary-key column as text, in the `SQLite` page key.
macro_rules! key_column {
    ($column:literal) => {
        concat!("COALESCE(CAST(export_row.", $column, " AS TEXT), '')")
    };
}

/// A row's `SQLite` page key: its primary-key columns as one text value, joined
/// by a unit separator so two different keys cannot read the same.
macro_rules! sqlite_row_key {
    ($only:literal) => {
        key_column!($only)
    };
    ($first:literal, $($rest:literal),+) => {
        concat!(key_column!($first), " || char(31) || ", sqlite_row_key!($($rest),+))
    };
}

/// The primary-key columns of a `PostgreSQL` page, in key order.
macro_rules! postgres_key_columns {
    ($only:literal) => {
        concat!("export_row.", $only)
    };
    ($first:literal, $($rest:literal),+) => {
        concat!("export_row.", $first, ", ", postgres_key_columns!($($rest),+))
    };
}

/// The part of `$3`, a JSON array of the key columns, at position `$at` as the
/// column's own type, so the comparison reaches the column's index. `$3` is
/// empty on the first page, where the comparison is never decided by this.
macro_rules! postgres_key_part {
    (text, $at:literal) => {
        concat!("NULLIF($3, '')::jsonb->>", $at)
    };
    ($kind:ident, $at:literal) => {
        concat!(
            "CAST(NULLIF($3, '')::jsonb->>",
            $at,
            " AS ",
            stringify!($kind),
            ")"
        )
    };
}

/// What a `PostgreSQL` page's key columns compare to, in key order.
macro_rules! postgres_key_after {
    ($a:ident) => {
        postgres_key_part!($a, 0)
    };
    ($a:ident, $b:ident) => {
        concat!(postgres_key_part!($a, 0), ", ", postgres_key_part!($b, 1))
    };
    ($a:ident, $b:ident, $c:ident) => {
        concat!(
            postgres_key_part!($a, 0),
            ", ",
            postgres_key_part!($b, 1),
            ", ",
            postgres_key_part!($c, 2)
        )
    };
    ($a:ident, $b:ident, $c:ident, $d:ident) => {
        concat!(
            postgres_key_part!($a, 0),
            ", ",
            postgres_key_part!($b, 1),
            ", ",
            postgres_key_part!($c, 2),
            ", ",
            postgres_key_part!($d, 3)
        )
    };
}

/// Declares [`USER_EXPORT_TABLES`], building each table's page statements at
/// compile time from its predicate, so no statement is assembled at run time.
macro_rules! user_export_tables_sql {
    ($(
        $name:literal {
            rows: $rows:tt,
            tenant: $tenant:tt,
            except: [$($excluded:literal),*],
            page: $page:literal,
            key: [$($kind:ident $key:literal),+] $(,)?
        }
    ),+ $(,)?) => {
        /// Every table the export reads, in the order it writes them.
        pub const USER_EXPORT_TABLES: &[UserExportTable] = &[$(
            UserExportTable {
                name: $name,
                tenant_column: tenant_column!($tenant),
                excluded: &[$($excluded),*],
                page_rows: $page,
                key_columns: &[$($key),+],
                key_kinds: &[$(stringify!($kind)),+],
                sqlite_page_sql: concat!(
                    "SELECT export_row.*, ", sqlite_row_key!($($key),+), " AS ", "export_key",
                    " FROM ", $name, " AS export_row WHERE (", athlete_rows!(sqlite, $rows), ")",
                    tenant_filter!(sqlite, $tenant),
                    " AND ", sqlite_row_key!($($key),+), " > $3",
                    " ORDER BY export_key LIMIT $2"
                ),
                // The inner statement picks the page and carries each row's
                // columns as stored; only the outer one reads their documents.
                // In one statement the database builds a document for every
                // row it sorts, every page.
                postgres_page_sql: concat!(
                    "SELECT to_jsonb(page) - $4::text[] - 'export_key' AS row, page.export_key",
                    " FROM (SELECT export_row.*, jsonb_build_array(",
                    postgres_key_columns!($($key),+), ")::text AS export_key",
                    " FROM ", $name, " AS export_row WHERE (", athlete_rows!(postgres, $rows), ")",
                    tenant_filter!(postgres, $tenant),
                    " AND ($3 = '' OR (", postgres_key_columns!($($key),+), ") > (",
                    postgres_key_after!($($kind),+), "))",
                    " ORDER BY ", postgres_key_columns!($($key),+), " LIMIT $2) AS page"
                ),
            }
        ),+];
    };
}

user_export_tables_sql!(
    // The account. The row is the athlete's by its id alone: the tenant it names
    // may be null, and a null must not drop the account from its own export.
    "users" { rows: [uuid "id"], tenant: none, except: ["password_hash", "password_browser_hash", "sessions_end_before"], page: 5, key: [uuid "id"] },
    "tenant_users" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "id"] },
    "user_profiles" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "user_configurations" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "user_home_preferences" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "user_unit_preferences" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "user_workout_preferences" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "user_reaction_preferences" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "user_check_in_preferences" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 5, key: [uuid "tenant_id", uuid "user_id"] },
    "check_in_answers" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "id"] },
    "athlete_notice_claims" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "tenant_id", uuid "user_id", text "kind", text "subject"] },
    "own_plan_changes_untold" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "tenant_id", uuid "user_id", text "plan_date"] },
    "notification_doors" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 50, key: [uuid "tenant_id", uuid "user_id", text "room_key"] },
    "routines" { rows: [uuid "owner_user_id"], tenant: "tenant_id", except: [], page: 50, key: [uuid "id"] },
    "routine_runs" { rows: [uuid "owner_user_id"], tenant: "tenant_id", except: ["missed_unreadable", "missed_off"], page: 100, key: [uuid "id"] },
    "user_onboarding" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "user_id", text "step_id"] },
    "calendar_preferences" { rows: [uuid "user_id"], tenant: "tenant_id", except: ["set_by"], page: 5, key: [text "tenant_id", uuid "user_id"] },
    "calendar_sources" { rows: [uuid "user_id"], tenant: "tenant_id", except: ["access_token", "access_expires_at", "refresh_token", "link_url", "revision"], page: 20, key: [text "id"] },
    "coach_data_reads" { rows: [uuid "user_id"], tenant: "tenant_id", except: ["coach_user_id", "impersonator_user_id"], page: 200, key: [uuid "id"] },
    "peer_data_reads" { rows: [uuid "user_id"], tenant: "tenant_id", except: ["peer_user_id", "impersonator_user_id"], page: 200, key: [uuid "id"] },
    "user_physiological_profiles" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 5, key: [uuid "tenant_id", uuid "user_id"] },
    "user_physiology_sport_anchors" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 50, key: [uuid "tenant_id", uuid "user_id", text "sport", text "anchor"] },
    "fitness_configurations" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 20, key: [text "id"] },
    "goals" { rows: [uuid "user_id"], tenant: none, except: [], page: 50, key: [uuid "id"] },
    "user_agent_preferences" { rows: [uuid "user_id"], tenant: none, except: [], page: 100, key: [text "id"] },
    "first_run_progress" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "tenant_id", uuid "user_id", text "flow_id", text "local_date"] },
    "use_case_exposures" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "tenant_id", uuid "user_id", text "use_case_id"] },
    "user_federated_identities" { rows: [uuid "user_id"], tenant: none, except: ["refresh_token"], page: 20, key: [text "provider", text "subject"] },
    "user_passkeys" { rows: [uuid "user_id"], tenant: none, except: [], page: 20, key: [text "id"] },
    "provider_terms_consents" { rows: [uuid "user_id"], tenant: none, except: [], page: 50, key: [uuid "user_id", text "provider"] },
    "provider_consent_events" { rows: [uuid "user_id"], tenant: none, except: [], page: 100, key: [bigint "id"] },
    "routine_consent_events" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [bigint "id"] },
    "product_update_preferences" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "product_update_consent_events" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [bigint "id"] },
    "legal_acceptances" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "legal_acceptance_events" { rows: [uuid "user_id"], tenant: none, except: [], page: 100, key: [bigint "id"] },
    "signup_code_redemptions" { rows: [uuid "user_id"], tenant: none, except: [], page: 20, key: [uuid "user_id"] },
    "group_invite_holds" { rows: [uuid "user_id"], tenant: none, except: [], page: 5, key: [uuid "user_id"] },
    "notification_preferences" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "scheduled_notifications" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "oauth_client_grants" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "oauth_grant_events" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "oauth_standing_policies" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "oauth_host_profile_claims" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "client_grant_id"] },
    // The admin and the credential they acted through are theirs, not the user's.
    "impersonation_sessions" { rows: [uuid "target_user_id"], tenant: none, except: ["impersonator_id", "grant_id", "api_key_id"], page: 50, key: [text "id"] },
    "permission_delegations" { rows: [uuid "grantor_id"], tenant: none, except: [], page: 50, key: [text "id"] },
    // What providers delivered.
    "provider_connections" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "provider_data_purges" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "data_sources" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "synthetic_activities" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "activity_gear" { rows: [uuid "user_id"], tenant: none, except: [], page: 200, key: [uuid "user_id", text "provider", text "activity_id"] },
    "athlete_gear" { rows: [uuid "user_id"], tenant: none, except: [], page: 100, key: [uuid "id"] },
    "personal_best_efforts" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "user_id", uuid "tenant_id", text "distance"] },
    "uploaded_activity_files" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "tenant_id", text "user_id", text "file_sha256"] },
    "user_export_bundles" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "pushed_activity_files" { rows: [text "user_id"], tenant: "tenant_id", except: ["file_bytes"], page: 200, key: [text "tenant_id", text "user_id", text "provider", text "activity_id"] },
    "sleep_sessions" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "recovery_metrics" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "id"] },
    "health_snapshots" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "id"] },
    "daily_activity" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "id"] },
    // The T2–T3 records imports and lab documents yielded (carnet#1544): the export is their own.
    "self_reports" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "id"] },
    "clinical_records" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "lab_documents" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    // What outside clients proposed under an agent-write grant, pending or decided (carnet#1544).
    "agent_written_records" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "tenant_id", uuid "user_id", text "id"] },
    "activity_conversations" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "tenant_id", text "user_id", text "provider", text "activity_id"] },
    // The places the athlete trains from, centroids included: the export is their own.
    "athlete_places" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "id"] },
    "athlete_place_runs" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "tenant_id", text "user_id"] },
    // The declared state and its date; the seed is withheld: a downloaded export is a file that gets shared.
    "athlete_declared_home" { rows: [text "user_id"], tenant: "tenant_id", except: ["seed_lat", "seed_lon"], page: 50, key: [text "tenant_id", text "user_id"] },
    // Training.
    "training_history" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 200, key: [uuid "tenant_id", uuid "user_id", date "date"] },
    "training_plans" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 10, key: [text "id"] },
    "training_plan_weeks" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 25, key: [text "id"] },
    "plan_change_events" { rows: [uuid "athlete_user_id"], tenant: "tenant_id", except: ["coach_user_id"], page: 200, key: [uuid "id"] },
    "prescribed_workouts" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 50, key: [uuid "id"] },
    "workout_templates" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 25, key: [uuid "id"] },
    "recipes" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "recipe_ingredients" { rows: [recipes], tenant: none, except: [], page: 200, key: [text "id"] },
    // What the athlete said and what the agents kept about them.
    "agents" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 10, key: [text "id"] },
    "agent_authors" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 5, key: [text "id"] },
    "agent_assignments" { rows: [uuid "user_id"], tenant: none, except: [], page: 100, key: [text "id"] },
    "agent_sessions" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "agent_notes" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "agent_followups" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "athlete_commitments" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "pending_advice" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "coaching_playbooks" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "claim_verdicts" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "user_facts" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "id"] },
    "chat_conversations" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "chat_message_feedback" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "id"] },
    "conversation_participants" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 200, key: [text "conversation_id", uuid "user_id"] },
    "group_transcript_entries" { rows: [uuid "author_user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "id"] },
    "coaching_group_members" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [uuid "id"] },
    "coach_access_requests" { rows: [uuid "user_id"], tenant: none, except: [], page: 100, key: [text "id"] },
    "data_access_requests" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    "delegated_connections" { rows: [uuid "member_user_id"], tenant: "member_tenant_id", except: [], page: 100, key: [uuid "id"] },
    "feedback_messages" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    // Messaging.
    "messaging_channel_links" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "messaging_sessions" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    // What the service recorded in their name.
    "notifications" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 200, key: [uuid "id"] },
    "oauth_notifications" { rows: [uuid "user_id"], tenant: none, except: [], page: 200, key: [text "id"] },
    // The phone's APNs token is a delivery address, never the person's data.
    "apns_devices" { rows: [text "user_id"], tenant: "tenant_id", except: ["token"], page: 50, key: [text "id"] },
    "usage_counters" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 500, key: [text "tenant_id", text "user_id", text "counter_key", text "period"] },
    // The replies the athlete asked for. Whose allowance one drew on may be
    // their coach's account, and the overage columns are billing plumbing.
    "reply_ledger" { rows: [uuid "asker_user_id"], tenant: none, except: ["payer_user_id", "due_at", "attempts", "last_error", "sent_at", "first_attempt_at"], page: 500, key: [text "turn_id"] },
    // Their choice of extra replies and the period they are billed over; the
    // provider's ids, the open's key, the last error and refusal are billing
    // plumbing.
    "reply_overage_settings" { rows: [uuid "user_id"], tenant: none, except: ["provider_customer_id", "provider_subscription_id", "decision_id", "closed_subscription_id", "close_requested_at", "last_error", "refused_for"], page: 5, key: [uuid "user_id"] },
    "subscriptions" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 20, key: [uuid "id"] },
    "user_llm_credentials_audit" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 100, key: [text "id"] },
    // The names and dates of the athlete's keys; never the keys.
    "api_keys" { rows: [uuid "user_id"], tenant: none, except: ["key_hash"], page: 50, key: [text "id"] },
    "user_mcp_tokens" { rows: [uuid "user_id"], tenant: none, except: ["token_hash"], page: 50, key: [text "id"] },
    "a2a_clients" { rows: [uuid "user_id"], tenant: none, except: [], page: 50, key: [text "client_id"] },
    // The tables that grow with the athlete's history, last, in rough order of
    // how much each row weighs.
    // The file stops at its size or time limit, so everything above is written
    // before these, however long that history is: per-activity terrain,
    // conversation summaries, messaging and chat turns, one row per model call,
    // what an agent the athlete connected asked and was answered (each row
    // holds the task's whole input and output, and unlike `mcp_tasks` a row
    // does not expire; a tool task is in no conversation), provider sample
    // series, the activities themselves, then their route tracks and
    // per-second streams, the largest rows the export reads.
    "route_summaries" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 25, key: [uuid "tenant_id", uuid "user_id", text "activity_id"] },
    "compaction_blocks" { rows: [conversations], tenant: "tenant_id", except: [], page: 50, key: [text "id"] },
    "messaging_messages" { rows: [sessions], tenant: "tenant_id", except: ["raw_payload"], page: 100, key: [text "id"] },
    "llm_usage" { rows: [text "user_id"], tenant: "tenant_id", except: ["subject_user_id", "impersonator_user_id"], page: 500, key: [text "id"] },
    "a2a_tasks" { rows: [a2a_tasks], tenant: none, except: ["session_token"], page: 25, key: [text "task_id"] },
    "chat_messages" { rows: [conversations], tenant: none, except: [], page: 50, key: [text "id"] },
    "data_point_series" { rows: [sources], tenant: none, except: [], page: 500, key: [text "id"] },
    "cached_activities" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 25, key: [text "id"] },
    "activity_route_tracks" { rows: [text "user_id"], tenant: "tenant_id", except: [], page: 5, key: [text "tenant_id", text "user_id", text "provider", text "activity_id"] },
    "activity_streams" { rows: [uuid "user_id"], tenant: "tenant_id", except: [], page: 5, key: [text "tenant_id", uuid "user_id", text "provider", text "activity_id"] },
);

/// Tables holding a user-keyed column that the export does not read, each with
/// the reason. A table with such a column is in this list or in
/// [`USER_EXPORT_TABLES`]; the catalog test fails otherwise.
pub const USER_EXPORT_EXCLUDED_TABLES: &[(&str, &str)] = &[
    (
        "group_transcript_entry_members",
        "an index of the group members a room entry drew on, read by the transcript rule: the \
         entries themselves are exported to their author",
    ),
    (
        "chat_message_members",
        "an index of the group members a chat row is about, read by the replay: the rows \
         themselves are exported with their conversations, and a member named in a coach's \
         thread is the coach's record",
    ),
    // Credentials.
    (
        "user_oauth_tokens",
        "credential: provider access and refresh tokens",
    ),
    (
        "user_oauth_app_credentials",
        "credential: the athlete's own OAuth app secret",
    ),
    (
        "user_llm_credentials",
        "credential: the athlete's own LLM API key",
    ),
    (
        "session_refresh_tokens",
        "credential: session refresh tokens",
    ),
    ("oauth2_refresh_tokens", "credential: OAuth refresh tokens"),
    (
        "oauth2_auth_codes",
        "credential: single-use authorization codes",
    ),
    ("oauth2_states", "credential: in-flight OAuth state"),
    (
        "passkey_ceremonies",
        "credential: in-flight WebAuthn ceremony state, single-use and minutes long",
    ),
    (
        "passkey_enrolment_links",
        "credential: the hash of an emailed single-use passkey enrolment token",
    ),
    (
        "oauth2_pushed_requests",
        "an AS protocol table: written before any user is known, holds no user",
    ),
    (
        "oauth_client_states",
        "credential: in-flight provider OAuth state and PKCE verifier",
    ),
    (
        "email_verification_tokens",
        "credential: verification tokens",
    ),
    ("password_reset_tokens", "credential: reset tokens"),
    (
        "website_sign_in_tokens",
        "credential: single-use sign-in tokens",
    ),
    (
        "messaging_link_states",
        "credential: link codes and one-time passwords",
    ),
    ("a2a_sessions", "credential: session tokens"),
    // Operational state.
    ("activity_backfill_coverage", "operational: sync progress"),
    (
        "activity_backfill_jobs",
        "operational: queued jobs and leases",
    ),
    (
        "activity_write_intents",
        "operational: walk writes awaiting their purge check",
    ),
    (
        "activity_fetch_failures",
        "operational: sync failure counters",
    ),
    (
        "activity_fetch_freshness",
        "operational: sync freshness stamps",
    ),
    ("backfill_push_log", "operational: sync log"),
    ("best_effort_scans", "operational: scan markers"),
    ("personal_best_seeds", "operational: scan cursors"),
    ("sync_state", "operational: sync cursors"),
    (
        "guardian_pending_actions",
        "operational: transient agent drafts awaiting confirmation",
    ),
    ("mcp_tasks", "operational: transient protocol tasks"),
    ("messaging_outbound_queue", "operational: delivery queue"),
    ("messaging_resumable_turns", "operational: turn queue"),
    ("short_links", "operational: transient links"),
    ("persona_digest_returns", "operational: digest bookkeeping"),
    ("platform_post_claims", "operational: post claims"),
    (
        "session_landing_jobs",
        "operational: landed workouts awaiting their reaction",
    ),
    (
        "upload_name_leases",
        "operational: a short lease serializing the writes of one uploaded file",
    ),
    (
        "strava_seat_reclaim_warnings",
        "operational: seat-reclaim bookkeeping",
    ),
    (
        "grant_member_reads",
        "operational: when a connection last read another member, timing its writes",
    ),
    (
        "pending_step_ups",
        "a refused app request the athlete has not answered, not athlete data",
    ),
    (
        "user_cohorts",
        "admin configuration, not collected from the athlete",
    ),
    (
        "user_feature_overrides",
        "admin configuration, not collected from the athlete",
    ),
    (
        "user_rate_limit_overrides",
        "admin configuration, not collected from the athlete",
    ),
    (
        "user_tier_overrides",
        "admin configuration, not collected from the athlete",
    ),
    (
        "user_tool_overrides",
        "admin configuration, not collected from the athlete",
    ),
    // Logs.
    (
        "audit_events",
        "security log: counsel decides whether access requests include it",
    ),
    (
        "jwt_usage",
        "request log: counsel decides whether access requests include it",
    ),
    (
        "request_logs",
        "request log: counsel decides whether access requests include it",
    ),
    // Admin records.
    ("admin_config_audit", "admin audit trail"),
    ("admin_config_overrides", "admin configuration"),
    // Other people's records.
    (
        "coach_reply_reviews",
        "a human coach's flags and corrections of replies",
    ),
    (
        "coach_attention_dismissals",
        "a human coach's own dismissals",
    ),
    (
        "routine_run_items",
        "a human coach's own record of the athletes their morning brief listed",
    ),
    (
        "coaching_groups",
        "a shared room; its members are other people",
    ),
    (
        "group_chat_invite_prompts",
        "a chat sender told once how to join a connected group: its channel_user_id is the chat platform's sender id, not the athlete's data",
    ),
    (
        "agents_orphaned",
        "PostgreSQL only: agents quarantined for naming no tenant",
    ),
    ("admin_tokens", "credential: admin service tokens"),
    ("tenant_tool_overrides", "admin configuration of a tenant"),
];

/// Column-name fragments that mark a likely credential. The catalog test fails
/// a column carrying one that the export neither withholds nor lists in
/// [`NOT_CREDENTIAL_COLUMNS`].
pub const CREDENTIAL_MARKERS: &[&str] = &[
    "password",
    "secret",
    "token",
    "hash",
    "key",
    "credential",
    "otp",
    "nonce",
    "salt",
    "pem",
    "verifier",
    "encrypted",
];

/// Columns that match [`CREDENTIAL_MARKERS`] and are not credentials: token
/// counts, a key's public prefix, an idempotency key.
pub const NOT_CREDENTIAL_COLUMNS: &[&str] = &[
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "cached_tokens",
    "cached_write_tokens",
    "cached_write_1h_tokens",
    "reasoning_tokens",
    "token_count",
    "token_prefix",
    "key_prefix",
    "idempotency_key",
    // Content digests and ids of records, not secrets.
    "gpx_hash",
    "payload_hash",
    "content_hash",
    "trigger_hash",
    "intervention_hash",
    "summary_tokens",
    "original_tokens",
    "counter_key",
    // The room a notification door is chosen for: `personal` or a group id.
    "room_key",
    "credential_id",
    // The kind of credential a call came through (`oauth_grant`, `api_key`),
    // a label from a closed list, never the credential itself.
    "credential_kind",
    // Whether an uploaded file is kept under its keyed name (carnet#1701): a
    // flag the originals bundle reads to name the file, never a key.
    "blob_keyed",
    // Whether an LLM call ran on the user's own provider key (carnet#2025): a
    // flag the usage ledger bills by, never the key.
    "byo_key",
    // A registered passkey (carnet#1849): the public key, its signature
    // counter and flags. The private key never leaves the authenticator.
    "passkey",
    // The catalogue lookup key an extra replies subscription was opened at
    // (`reply_overage`, carnet#1062): a price name, never a credential.
    "price_key",
];

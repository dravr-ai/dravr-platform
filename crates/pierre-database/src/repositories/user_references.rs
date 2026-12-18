// ABOUTME: The rows that reference a user: those that block deleting the account, read in one statement,
// ABOUTME: and those the delete clears itself where no foreign key cascades, proven gone before it commits

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What stands between an admin and a user delete.
//!
//! Most rows referencing `users(id)` cascade or set NULL, and a delete takes
//! them along. The ones in [`DELETION_BLOCKERS_SQL`] do neither: deleting the
//! user while one exists fails in the database. They are group ownership and
//! coaching, invites, and admin or audit attribution: things an admin
//! reassigns deliberately rather than things a delete should decide. The
//! statement names each one so the refusal can say what to reassign.
//!
//! `coaching_group_members` is deliberately absent: a plain membership is the
//! user's own row and the delete clears it (see below), where a group they own
//! is somebody else's room.
//!
//! Three more refuse the delete although a foreign key would let it through,
//! because it would take something from other people or leave it running
//! elsewhere: a tenant the user alone owns while others belong to it (every
//! tenant read joins the owner's membership, so the tenant would vanish for
//! them), an agent the user authored that other users rely on (its rows
//! cascade with its author, or fail on another user's conversation or group
//! after the grants were already withdrawn), and a billing subscription the
//! provider may still charge (the row going cancels nothing there).
//!
//! The rest of what a user owns is keyed by a `user_id` column. Where that
//! column's foreign key cascades on both engines the account delete takes the
//! row along. Where it does not on one engine or the other — most were created
//! as `TEXT` beside a `uuid` `users.id` on Postgres, where no foreign key can
//! bind them, and `SQLite` leaves several unbound too — the row would outlive
//! the account. Each engine's [`UserPurge`] names every such table on that
//! engine ([`SQLITE_USER_PURGE`], [`POSTGRES_USER_PURGE`]), and a delete clears
//! each of them in the same transaction as the account row, then reads them
//! again and refuses to commit while any row survives. A table only the
//! `PostgreSQL` schema carries is named apart
//! ([`POSTGRES_ONLY_USER_OWNED_TABLES`]) and cleared and read back on that
//! engine alone.
//!
//! Two tables hold a record the delete keeps and takes the account out of:
//! the device logins it approved as an admin (`admin_tokens`) and the keys
//! those provisioned (`admin_provisioned_keys`). The trail keeps that an
//! action happened, never whom a deleted account was, so the rows stay, with
//! the request log under them, renamed and acting as no account. The log
//! (`admin_token_usage`) keeps what each request did, to what and when, and
//! loses where it came from: its address and user agent are the admin's,
//! and are set `NULL` in the same transaction, after the logins are retired
//! (`SCRUB_DEVICE_LOGIN_REQUESTS_SQL`). Each engine's purge names the two
//! tables apart ([`UserPurge::kept`]), and the same survivor read refuses to
//! commit while one still carries the id.
//!
//! A row can also be the user's through a parent the account delete cascades
//! to, under a foreign key that does not cascade from that parent: a
//! messaging session goes with its user, while its messages (and their
//! delivery receipts and outbound retries) reference it with no `ON DELETE`,
//! so the cascade itself would fail. And a key can be the user's in effect
//! while another row owns it: an A2A client's API key belongs to the client's
//! system user, so it outlives the client that carried it. The list names
//! those tables too, each with the predicate that reaches the user's rows, in
//! an order that clears a referencing row before the row it references.
//!
//! Every id column compared here is `uuid` on Postgres and `TEXT` on `SQLite`,
//! matching the codec the shell binds `$1` through, and `$1` is bound once on
//! both engines however often it appears. `users.approved_by` carries no
//! foreign key on `SQLite`, and is listed on both so the two engines refuse the
//! same deletes. `SQLite`'s `user_llm_credentials_audit.changed_by` has no
//! Postgres counterpart and no writer; a violation on it still reaches the
//! caller as the conflict [`delete_user_error`] builds.

use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{UserReference, UserReferenceKind};
use sqlx::error::DatabaseError;
use uuid::Uuid;

/// The rows of a table a user owns by its own `user_id` column: the predicate
/// every [`UserPurge`] entry takes unless it names one.
macro_rules! owned_rows {
    () => {
        "CAST(user_id AS TEXT) = $1"
    };
    ($predicate:literal) => {
        $predicate
    };
}

/// The tables one engine's user delete clears itself, and the statements it
/// runs over them, in the order it clears them.
#[derive(Debug, Clone, Copy)]
pub struct UserPurge {
    /// Every table cleared, in order.
    pub tables: &'static [&'static str],
    /// One `DELETE` per entry of [`Self::tables`], in its order.
    pub statements: &'static [&'static str],
    /// The tables the delete keeps the user's rows in, rewritten to name no
    /// one, in the order the survivor read covers them after
    /// [`Self::tables`]. No statement here clears them.
    pub kept: &'static [&'static str],
    /// The tables of [`Self::tables`] and [`Self::kept`] that still hold a
    /// row for the user, with the count, read inside the delete's
    /// transaction before it commits.
    pub surviving: &'static str,
}

impl UserPurge {
    /// Every table the survivor read covers: the ones cleared, then the
    /// ones kept.
    #[must_use]
    pub(crate) fn rescanned(&self) -> Vec<&'static str> {
        self.tables.iter().chain(self.kept).copied().collect()
    }
}

/// One engine's [`UserPurge`], built from `table [where predicate]` entries
/// for the tables it clears and `table where predicate` entries, after a
/// `;`, for the ones it keeps: those get no `DELETE`, and the survivor read
/// covers them with the others.
macro_rules! user_purge {
    (
        $($table:literal $(where $predicate:literal)?),+;
        $($kept:literal where $kept_predicate:literal),+
    ) => {
        UserPurge {
            tables: &[$($table),+],
            statements: &[$(
                concat!("DELETE FROM ", $table, " WHERE ", owned_rows!($($predicate)?))
            ),+],
            kept: &[$($kept),+],
            surviving: concat!(
                "SELECT tbl, n FROM (SELECT '' AS tbl, 0 AS n WHERE 1 = 0",
                $(
                    " UNION ALL SELECT '", $table, "', COUNT(*) FROM ", $table,
                    " WHERE ", owned_rows!($($predicate)?)
                ),+,
                $(
                    " UNION ALL SELECT '", $kept, "', COUNT(*) FROM ", $kept,
                    " WHERE ", $kept_predicate
                ),+,
                ") survivors WHERE n > 0"
            ),
        }
    };
}

/// Declares the tables a user delete clears itself and the statements it runs
/// over them, from one list, so the delete, the survivor check and the list a
/// schema test holds against the live catalog cannot name different tables.
///
/// `both` holds the tables both schemas carry; `postgres_only` the ones only
/// the `PostgreSQL` migrations create, which the `SQLite` delete must not name
/// (its statement would fail on a missing table). Each engine's
/// [`UserPurge`] is derived here: `SQLite`'s from `both`, `PostgreSQL`'s from
/// `both` followed by `postgres_only`.
///
/// An entry is a table, optionally followed by `where` and the predicate that
/// reaches the user's rows in it; without one the rows are the table's own
/// `user_id`'s ([`owned_rows`]). `user_id`'s type differs per table and per
/// engine (`uuid`, `TEXT`, `VARCHAR`), so each comparison casts the column to
/// text and binds the id as its hyphenated text, which every one of those
/// types renders it as.
///
/// `kept` holds the tables the delete keeps the user's rows in and rewrites
/// to name no one, each with the predicate that finds a row still carrying
/// the id: no statement clears them, and both engines' survivor read covers
/// them.
macro_rules! user_owned_tables {
    (
        both: [$($table:literal $(where $predicate:literal)?),+ $(,)?],
        postgres_only: [$($pg_table:literal $(where $pg_predicate:literal)?),+ $(,)?],
        kept: [$($kept:literal where $kept_predicate:literal),+ $(,)?] $(,)?
    ) => {
        /// The tables only the `PostgreSQL` schema carries that keep a user's
        /// rows past the account delete, cleared after the tables both engines
        /// carry ([`SQLITE_USER_PURGE`]'s) on that engine alone.
        ///
        /// `agents_orphaned` is the quarantine a `PostgreSQL`-only migration
        /// moved agents whose `tenant_id` was not a tenant into, with the
        /// columns of `agents` and none of its constraints: the live
        /// `agents.user_id` cascades from the account, its quarantined copies
        /// keep the author's id with no foreign key to take them along.
        pub const POSTGRES_ONLY_USER_OWNED_TABLES: &[&str] = &[$($pg_table),+];

        /// What the `SQLite` user delete clears: every table both engines'
        /// user delete clears itself, in the order it clears them.
        ///
        /// Each holds a user's own rows without a foreign key that cascades the
        /// account delete to them on both engines: by its `user_id`, or through
        /// a row the user owns (a messaging session's messages, an A2A
        /// client's `OAuth2` registration). A table whose rows reference
        /// another listed table's, or a row the account delete cascades to,
        /// without cascading comes before it (`sleep_sessions`,
        /// `recovery_metrics`, `health_snapshots` and `daily_activity` before
        /// `data_sources`; the messaging rows before the account row takes
        /// their sessions; the A2A clients' `OAuth2` registrations before
        /// `a2a_clients` takes the ids naming them). `chat_conversations`
        /// cascades from the account, and is cleared first anyway: a
        /// conversation with an agent the user authored references that agent
        /// with no `ON DELETE`, and on Postgres the agent's cascade can run
        /// before the conversation's and find it still there.
        ///
        /// Each is the user's own data: memberships, provider tokens and
        /// connections, health and activity rows, plans (and the drafts a coach
        /// wrote of their athletes' plans, which live beside those athletes'
        /// seasons), facts, notifications, messaging history, device tokens,
        /// OAuth server grants, the registrations of the A2A clients they
        /// registered, usage records. A row attributing an act to the user in
        /// someone else's record is not here: those that do not cascade block
        /// the delete instead ([`DELETION_BLOCKERS_SQL`]).
        ///
        /// One kind of someone else's record goes with the account by design
        /// (carnet#1168): what a human coach's records say about their
        /// athlete. The coach's thread about the athlete (`subject_user_id`)
        /// with every message and tool result in it, the coach's flags and
        /// corrections of replies to the athlete (`coach_reply_reviews`), and
        /// the athlete's room transcript, the agent's replies to them included
        /// (`group_transcript_entries`), all cascade from the account; they
        /// are named here so the delete states it, the survivor read proves
        /// it, and the receipt counts them. So do the rows of a coach's own
        /// group chat about the athlete (carnet#1174): each tool round that
        /// read them, the reply drawn from it, and a summary of those
        /// (`chat_messages` and `compaction_blocks` by `about_user_id`, and
        /// every summary in a conversation holding a row that drew on them,
        /// before those rows go, since a summary is read by its covered
        /// rows' reads), and
        /// a row about several members, which goes with each one's account
        /// (`chat_messages` named in `chat_message_members`, before its
        /// links, carnet#1422). A room entry that drew on the user goes the
        /// same way (`group_transcript_entries` named in
        /// `group_transcript_entry_members`): its link has no foreign key,
        /// so the entry never outlives the member as carrying fewer members.
        ///
        /// A routine a human coach built about the athlete goes the same way
        /// (carnet#1886): `routines.scope_ref` names the athlete as text,
        /// with no foreign key, so the row would outlive them and keep
        /// firing at nobody. Its runs cascade with it. It is the one case a
        /// routine is deleted for whom it is about, and it is erasure: an
        /// athlete who only stops sharing or leaves the group changes
        /// nothing here.
        ///
        /// The admin audit trail's rows that name the user as the *target* of
        /// an admin's action, by id or by email, go too (carnet#1391): the
        /// trail keeps that an action happened, never whom a deleted account
        /// was. The email is matched as a whole quoted JSON string with its
        /// `LIKE` wildcards escaped, so deleting `bob@x.com` or `j_doe@x.com`
        /// leaves the rows about `jimbob@x.com` and `jxdoe@x.com`. The rows the
        /// user wrote *as* an admin stay, their `user_id` set NULL by its
        /// foreign key: the delete first takes the account out of them, its
        /// address, user agent and name in the metadata included
        /// (`SQLITE_SCRUB_ACTOR_AUDIT_EVENTS_SQL`, carnet#1589), so this
        /// purge no longer finds them.
        ///
        /// The device logins the user approved as an admin are kept, under
        /// the same rule (carnet#1574): what they did stays, whose they were
        /// does not. `admin_tokens.operator_user_id` names the admin a token
        /// acts as, with no foreign key, and deleting the row would cascade
        /// away its request log (`admin_token_usage`, which says which token
        /// ran a provider-data purge) and its ledger of the keys it
        /// provisioned (`admin_provisioned_keys`: the record, never the
        /// keys, which stay with their users). So the account delete
        /// rewrites each such row instead (`RETIRE_DEVICE_LOGINS_SQL`):
        /// inactive, named as no one's, acting as an admin that is no
        /// account. Never as none: a row scrubbed to `NULL` would read as a
        /// service credential, which no admin's standing guards. The log
        /// under each row keeps its requests and loses the address and
        /// user agent each came from (`SCRUB_DEVICE_LOGIN_REQUESTS_SQL`).
        /// The two tables are named apart ([`UserPurge::kept`]): nothing clears
        /// them, and the survivor read refuses the delete while a row of
        /// either still carries the id, as an admin or inside a name.
        ///
        /// The `pierre-cli` logins the user approved as an admin and nobody
        /// has collected yet go too (`device_authorization`, by its
        /// `approved_by`, the approver's id as text; carnet#1589). An
        /// approved row is a token waiting to be minted in its approver's
        /// name: left behind, its poll would be refused only by the read of
        /// an account that no longer exists, and the row would name the
        /// deleted account until it expired. It is deleted, never cleared
        /// to `NULL`: an approved row with no approver mints a service
        /// token. A login still pending, or one another admin approved, is
        /// not the account's.
        ///
        /// A coaching group the user owns and archived goes too (carnet#1161),
        /// once their own conversations are gone and while no other user's
        /// conversation is bound to it: its members, invites, transcript and
        /// digests cascade with it. Archiving already took it off every group
        /// listing (each filters on `is_active`) and released its members.
        pub const SQLITE_USER_PURGE: UserPurge = user_purge!(
            $($table $(where $predicate)?),+;
            $($kept where $kept_predicate),+
        );

        /// What the `PostgreSQL` user delete clears: [`SQLITE_USER_PURGE`]'s
        /// tables, then [`POSTGRES_ONLY_USER_OWNED_TABLES`].
        pub const POSTGRES_USER_PURGE: UserPurge = user_purge!(
            $($table $(where $predicate)?),+,
            $($pg_table $(where $pg_predicate)?),+;
            $($kept where $kept_predicate),+
        );
    };
}

user_owned_tables!(
    both: [
    "coaching_group_members",
    "user_oauth_tokens",
    "provider_connections",
    "provider_data_purges",
    "oauth_client_states",
    "oauth_client_grants",
    "oauth_grant_events",
    "oauth_standing_policies",
    "oauth_host_profile_claims",
    "pending_step_ups",
    "oauth2_auth_codes",
    "oauth2_refresh_tokens",
    "oauth2_states",
    "device_authorization" where "approved_by = $1",
    "oauth2_clients" where "client_id IN (SELECT c.client_id FROM a2a_clients c WHERE CAST(c.user_id AS TEXT) = $1)",
    "a2a_tasks" where "session_token = 'user:' || $1 OR session_token IN (SELECT c.client_id FROM a2a_clients c WHERE CAST(c.user_id AS TEXT) = $1)",
    "a2a_clients",
    "apns_devices",
    "notifications",
    "notification_preferences",
    "scheduled_notifications",
    "messaging_outbound_queue" where "CAST(user_id AS TEXT) = $1 OR message_id IN (SELECT m.id FROM messaging_messages m JOIN messaging_sessions s ON s.id = m.session_id WHERE CAST(s.user_id AS TEXT) = $1)",
    "messaging_delivery_receipts" where "message_id IN (SELECT m.id FROM messaging_messages m JOIN messaging_sessions s ON s.id = m.session_id WHERE CAST(s.user_id AS TEXT) = $1)",
    "messaging_messages" where "session_id IN (SELECT s.id FROM messaging_sessions s WHERE CAST(s.user_id AS TEXT) = $1)",
    "messaging_resumable_turns",
    "activity_conversations",
    "chat_conversations" where "CAST(user_id AS TEXT) = $1 OR CAST(subject_user_id AS TEXT) = $1",
    "compaction_blocks" where "CAST(about_user_id AS TEXT) = $1 OR conversation_id IN (SELECT m.conversation_id FROM chat_messages m JOIN chat_message_members mm ON mm.message_id = m.id WHERE CAST(mm.member_user_id AS TEXT) = $1)",
    "chat_messages" where "CAST(about_user_id AS TEXT) = $1 OR id IN (SELECT mm.message_id FROM chat_message_members mm WHERE CAST(mm.member_user_id AS TEXT) = $1)",
    "chat_message_members" where "CAST(member_user_id AS TEXT) = $1",
    "coach_reply_reviews" where "CAST(athlete_user_id AS TEXT) = $1 OR CAST(coach_user_id AS TEXT) = $1",
    "routines" where "scope = 'athlete' AND scope_ref = $1",
    "group_transcript_entries" where "CAST(author_user_id AS TEXT) = $1 OR id IN (SELECT em.entry_id FROM group_transcript_entry_members em WHERE CAST(em.member_user_id AS TEXT) = $1)",
    "group_transcript_entry_members" where "CAST(member_user_id AS TEXT) = $1",
    "coaching_groups" where "CAST(owner_id AS TEXT) = $1 AND is_active = FALSE AND NOT EXISTS (SELECT 1 FROM chat_conversations c WHERE c.group_id = coaching_groups.id OR c.subject_group_id = coaching_groups.id)",
    "short_links",
    "mcp_tasks",
    "guardian_pending_actions",
    "agent_followups",
    "agent_notes",
    "agent_sessions",
    "athlete_commitments",
    "chat_message_feedback",
    "claim_verdicts",
    "coaching_playbooks",
    "pending_advice",
    "user_facts",
    "user_onboarding",
    "user_physiology_sport_anchors",
    "user_physiological_profiles",
    "user_llm_credentials_audit",
    "audit_events" where "CAST(metadata AS TEXT) LIKE '%' || $1 || '%' OR CAST(metadata AS TEXT) LIKE (SELECT '%\"' || REPLACE(REPLACE(REPLACE(u.email, '\\', '\\\\'), '%', '\\%'), '_', '\\_') || '\"%' FROM users u WHERE CAST(u.id AS TEXT) = $1) ESCAPE '\\'",
    "fitness_configurations",
    "training_plan_weeks" where "CAST(user_id AS TEXT) = $1 OR plan_id IN (SELECT p.id FROM training_plans p WHERE p.drafted_by_user_id = $1)",
    "training_plans" where "CAST(user_id AS TEXT) = $1 OR drafted_by_user_id = $1",
    "training_history",
    "prescribed_workouts",
    "workout_templates",
    "route_summaries",
    "cached_activities",
    "uploaded_activity_files",
    "upload_name_leases",
    "user_export_bundles",
    "activity_route_tracks",
    "athlete_places",
    "athlete_place_runs",
    "athlete_declared_home",
    "activity_streams",
    "pushed_activity_files",
    "activity_backfill_coverage",
    "activity_backfill_jobs",
    "activity_write_intents",
    "activity_fetch_freshness",
    "activity_fetch_failures",
    "backfill_push_log",
    "sleep_sessions",
    "recovery_metrics",
    "health_snapshots",
    "daily_activity",
    "data_sources",
    "sync_state",
    "llm_usage",
    "usage_counters",
    "subscriptions",
    ],
    postgres_only: ["agents_orphaned"],
    kept: [
    "admin_tokens" where "operator_user_id = $1 OR REPLACE(service_name, $1, '') <> service_name",
    "admin_provisioned_keys" where "REPLACE(provisioned_by_service, $1, '') <> provisioned_by_service",
    ],
);

/// The tables an account delete leaves the account's rows in, untouched and
/// still carrying its id, each with why.
///
/// Each holds a record a legal claim may need after the account is gone,
/// kept for the establishment or defence of legal claims (GDPR Art. 17(3)(e))
/// and holding nothing that names the person but the account's id: no
/// email, no name. No foreign key ties its `user_id` to `users`, so the
/// account row goes without it, and the delete neither clears it nor reads
/// it back. The deletion receipt names each one as a copy it did not delete.
pub const DELETION_RETAINED: &[(&str, &str)] = &[(
    "legal_acceptance_events",
    "the receipts of each acceptance of the Terms of Service and the Privacy Policy with the 16+ confirmation (carnet#1081), kept after the account for the establishment or defence of legal claims (GDPR Art. 17(3)(e)); each holds the account id, the versions accepted, where and when, and no email or name",
)];

/// Retire every device login a deleted account approved, live or already
/// withdrawn, and take the account out of it, naming the logins retired:
/// `$1` the admin that is no account (`DELETED_ACCOUNT_ADMIN`, as
/// text), `$2` the name that names no one, `$3` the account's id as text.
/// The row stays, inactive, so the request log and the record of the keys
/// it provisioned stay under it; the address its admin last used it from
/// does not, since that is the admin's and nothing reads it off a retired
/// row. `operator_user_id` is text on both engines.
///
/// It runs before the log is scrubbed. From this statement on the login
/// takes no caller, and a log write that reads the row waits for this
/// transaction to end (`admin_statements_sql!`'s `$share`), so every log
/// row that can carry a caller was committed before this ran, where
/// [`SCRUB_DEVICE_LOGIN_REQUESTS_SQL`] finds it.
pub(crate) const RETIRE_DEVICE_LOGINS_SQL: &str = "UPDATE admin_tokens \
     SET is_active = FALSE, operator_user_id = $1, service_name = $2, last_used_ip = NULL \
     WHERE operator_user_id = $3 RETURNING id";

/// Take the caller out of the request log one retired device login keeps:
/// `$1` the login's token id, as [`RETIRE_DEVICE_LOGINS_SQL`] returned it.
/// Each `admin_token_usage` row stays with its action, its target and its
/// time, which is the record of what the login did; the IP address and the
/// user agent the request came from are the admin's own, and nothing reads
/// them off a retired login's log.
///
/// It runs after the retirement, in the same transaction and by the ids the
/// retirement named: the retirement rewrote the `operator_user_id` the
/// account's logins were found by, and a log row committed just before it
/// is one this must see. Both columns are nullable on both engines (`INET`
/// and `TEXT` on Postgres, `TEXT` on `SQLite`); `admin_token_id` is text.
pub(crate) const SCRUB_DEVICE_LOGIN_REQUESTS_SQL: &str = "UPDATE admin_token_usage \
     SET ip_address = NULL, user_agent = NULL WHERE admin_token_id = $1";

/// The trail rows a deleted account wrote as an admin, kept with what they
/// say and without who said it, as its device logins' request log is
/// ([`SCRUB_DEVICE_LOGIN_REQUESTS_SQL`], carnet#1589): `$1` the account's id
/// as text, `$2` what stands in its place (`DELETED_ACCOUNT_LABEL`), `$3` its
/// email.
///
/// Each row the account wrote (`audit_events.user_id`, which its foreign key
/// sets `NULL` once the account row goes) stays, with its action, outcome,
/// time and target. The IP address and user agent it was written from are
/// the admin's and go. So does the account inside the row's metadata, where
/// the credential that wrote it names it: a console session's token id
/// carries the admin's id (`cookie:<id>`) and its service is the admin's
/// email, and a device login's service is `device-cli:<email>`. The id is
/// replaced wherever it stands, and the email where it is a whole JSON
/// string or follows a `:`, the two ways a service name carries it; an
/// address that only contains it is left alone.
///
/// It runs before the purge (`audit_events` in [`SQLITE_USER_PURGE`]), which
/// deletes the rows that name the account anywhere in their metadata: the
/// rows another admin wrote about it. Rewritten first, the account's own
/// rows no longer name it, so the purge keeps them and the survivor read
/// counts none. `metadata` is `TEXT` here.
pub(crate) const SQLITE_SCRUB_ACTOR_AUDIT_EVENTS_SQL: &str = "UPDATE audit_events \
     SET ip_address = NULL, user_agent = NULL, \
     metadata = REPLACE(REPLACE(REPLACE(metadata, $1, $2), \
         '\"' || $3 || '\"', '\"' || $2 || '\"'), \
         ':' || $3 || '\"', ':' || $2 || '\"') \
     WHERE user_id = $1";

/// [`SQLITE_SCRUB_ACTOR_AUDIT_EVENTS_SQL`] on `PostgreSQL`, where `user_id`
/// is `uuid` and `metadata` is `JSONB`: the rewrite runs on the document's
/// text and is read back as `JSONB`. The id and the label hold no character
/// JSON escapes, so the text stays a document; an address JSON would escape
/// is not found in it, as the purge's match does not find it either.
#[cfg(feature = "postgresql")]
pub(crate) const POSTGRES_SCRUB_ACTOR_AUDIT_EVENTS_SQL: &str = "UPDATE audit_events \
     SET ip_address = NULL, user_agent = NULL, \
     metadata = CAST(REPLACE(REPLACE(REPLACE(CAST(metadata AS TEXT), CAST($1 AS TEXT), CAST($2 AS TEXT)), \
         '\"' || CAST($3 AS TEXT) || '\"', '\"' || CAST($2 AS TEXT) || '\"'), \
         ':' || CAST($3 AS TEXT) || '\"', ':' || CAST($2 AS TEXT) || '\"') AS JSONB) \
     WHERE CAST(user_id AS TEXT) = $1";

/// Take a deleted account's id out of every token name that carries it:
/// `$1` what stands in its place (`DELETED_ACCOUNT_LABEL`), `$2` the
/// account's id as text. A name is free text, so the id can be anywhere in
/// one, and only the id is rewritten. The account's own logins are renamed
/// with their retirement ([`RETIRE_DEVICE_LOGINS_SQL`]); what is left is
/// someone else's: the replacement another admin rotated a device login
/// into, which acts as no admin and becomes the device-login name of a
/// deleted account, or a service token someone named after the account. Its
/// activity is not touched, so a live one stays live and a revoked one stays
/// revoked (a revoked token does not rotate either).
///
/// The rows it rewrites are the rows the survivor read counts
/// ([`UserPurge::kept`]), by the same test on both engines: the name differs
/// from itself without the id. `LIKE` would not do for either side: it
/// ignores ASCII case on `SQLite` where `REPLACE` does not, and a name the
/// read counted and the rewrite left would refuse the deletion.
pub(crate) const SCRUB_TOKEN_NAME_SQL: &str =
    "UPDATE admin_tokens SET service_name = REPLACE(service_name, $2, $1) \
     WHERE REPLACE(service_name, $2, '') <> service_name";

/// Take a deleted account out of the usage rows of the outside clients' calls
/// that read its data under someone else's account (carnet#1543): `$1` the
/// account's id. A coach's call reading the athlete stays the coach's usage
/// row, as the coach's request log does, and names the athlete no longer. The
/// account's own rows go with the purge.
///
/// ISOLATION EXEMPTION: every tenant's rows on purpose, selected by the
/// deleted account's id alone: the account is gone from each tenant it was
/// read under, and the statement only clears that id.
pub(crate) const SCRUB_SUBJECT_LLM_USAGE_SQL: &str =
    "UPDATE llm_usage SET subject_user_id = NULL WHERE subject_user_id = $1";

/// The same rewrite on the copy of that name each key a token provisioned
/// was recorded under, the account's own retired logins' keys included.
pub(crate) const SCRUB_PROVISIONED_BY_NAME_SQL: &str = "UPDATE admin_provisioned_keys \
     SET provisioned_by_service = REPLACE(provisioned_by_service, $2, $1) \
     WHERE REPLACE(provisioned_by_service, $2, '') <> provisioned_by_service";

/// The device logins `$1` (the account's id as text) approved that are still
/// live, by token id: what the account delete reports as revoked. Read before
/// the delete retires them with the ones already withdrawn.
pub(crate) const LIVE_DEVICE_LOGINS_SQL: &str =
    "SELECT id FROM admin_tokens WHERE operator_user_id = $1 AND is_active = TRUE ORDER BY id";

/// Clear a user completely on an already open `TransactionGuard` (`$guard`),
/// which the account deletion (`super::account_deletion`) commits: the user's
/// rows in every table the engine's [`UserPurge`] (`$purge`) names, the
/// queued erasure of their imported history, the queued Firebase identity, the account row (whose foreign keys cascade to
/// the rest), then the survivor read that refuses while a listed table still
/// holds a row. A foreign-key violation anywhere is the conflict
/// [`delete_user_error`] builds. Evaluates to
/// the rows removed per table; a failure returns the enclosing function's
/// error, and the transaction rolls back when the guard drops uncommitted.
macro_rules! clear_user_in_transaction {
    ($guard:ident, $ids:ident, $user_id:expr, $purge:ident, $firebase_project:expr) => {{
        let user_id: Uuid = $user_id;
        let firebase_project: Option<&str> = $firebase_project;
        let owner = user_id.to_string();
        let guard = &mut $guard;
        let mut rows_removed = BTreeMap::new();
        for (table, statement) in $purge.tables.iter().zip($purge.statements) {
            let removed = sqlx::query(*statement)
                .bind(&owner)
                .execute(guard.executor()?)
                .await
                .map_err(|e| delete_user_error(user_id, &e))?
                .rows_affected();
            if removed > 0 {
                rows_removed.insert((*table).to_owned(), removed);
            }
        }
        // Barrage's records and originals are outside this transaction's
        // reach; the erasure sweep removes them once this commits.
        sqlx::query(QUEUE_ARCHIVE_ERASURE_SQL)
            .bind(&owner)
            .bind(Timestamp::now())
            .execute(guard.executor()?)
            .await
            .map_err(|e| delete_user_error(user_id, &e))?;
        if let Some(project) = firebase_project {
            sqlx::query(QUEUE_FIREBASE_DELETION_SQL)
                .bind($ids::bind(user_id))
                .bind(project)
                .bind(Timestamp::now())
                .execute(guard.executor()?)
                .await
                .map_err(|e| delete_user_error(user_id, &e))?;
        }
        let deleted = sqlx::query(DELETE_USER_SQL)
            .bind($ids::bind(user_id))
            .execute(guard.executor()?)
            .await
            .map_err(|e| delete_user_error(user_id, &e))?;
        if deleted.rows_affected() == 0 {
            return Err(AppError::not_found(format!("User {user_id} not found")));
        }
        let survivors = sqlx::query($purge.surviving)
            .bind(&owner)
            .fetch_all(guard.executor()?)
            .await
            .map_err(|e| AppError::database(format!("Failed to verify the user delete: {e}")))?;
        if !survivors.is_empty() {
            let tables = survivors
                .iter()
                .map(|row| {
                    row.try_get::<String, _>("tbl").map_err(|e| {
                        AppError::database(format!("Failed to read a surviving table: {e}"))
                    })
                })
                .collect::<AppResult<Vec<String>>>()?;
            return Err(AppError::internal(format!(
                "User {user_id} delete left rows behind in {}; nothing was committed",
                tables.join(", ")
            )));
        }
        rows_removed
    }};
}
pub(crate) use clear_user_in_transaction;

/// Every reference onto one user the delete refuses over, as `(kind, detail)`
/// rows: the non-cascading foreign keys, and what the delete would take from
/// other people or leave live elsewhere.
///
/// A row the delete takes along anyway is excluded: an override or LLM
/// credential scoped to the user themselves cascades on `user_id`, and a
/// self-approval disappears with the user's own row. A tenant blocks only while
/// the user is its sole owner and someone else belongs to it; one the user is
/// alone in goes with its last member's row. An agent blocks while it is shared
/// beyond its author (tenant or global visibility) or another user's
/// conversation, a group, or another user's team membership is bound to it (a
/// usage-only row does not block); a
/// private agent only its author used goes with them. A subscription blocks in
/// every status the provider may still bill in; a `canceled` or
/// `incomplete_expired` one is the user's own record and the delete clears it.
///
/// A group blocks only while someone could still lose it (carnet#1161). One
/// the user owns and archived, that no other user's conversation is bound to,
/// goes with the account ([`SQLITE_USER_PURGE`] names it), and neither it, nor
/// the user's invites to it, nor their coaching of it, nor an agent bound only
/// to it blocks: `taken_groups` names those groups once for every clause. An
/// archived group a former member's conversation still names keeps blocking:
/// deleting it would fail on that conversation.
/// The `kind` literals are [`UserReferenceKind::as_str`].
pub const DELETION_BLOCKERS_SQL: &str = r"
            WITH taken_groups AS (
                SELECT g.id
                FROM coaching_groups g
                WHERE g.owner_id = $1
                  AND g.is_active = FALSE
                  AND NOT EXISTS (
                      SELECT 1 FROM chat_conversations c
                      WHERE (c.group_id = g.id OR c.subject_group_id = g.id)
                        AND c.user_id <> $1
                        AND (c.subject_user_id IS NULL OR c.subject_user_id <> $1)))
            SELECT 'owns_coaching_group' AS kind, g.name AS detail
            FROM coaching_groups g
            WHERE g.owner_id = $1
              AND g.id NOT IN (SELECT t.id FROM taken_groups t)
            UNION ALL
            SELECT 'coaches_coaching_group', g.name
            FROM coaching_groups g
            WHERE g.coach_user_id = $1
              AND g.id NOT IN (SELECT t.id FROM taken_groups t)
            UNION ALL
            SELECT 'created_group_invite', g.name
            FROM group_invites i
            JOIN coaching_groups g ON g.id = i.group_id
            WHERE i.created_by = $1
              AND g.id NOT IN (SELECT t.id FROM taken_groups t)
            UNION ALL
            SELECT 'admin_config_override', o.category || '.' || o.config_key
            FROM admin_config_overrides o
            WHERE o.created_by = $1
              AND (o.user_id IS NULL OR o.user_id <> $1)
            UNION ALL
            SELECT 'admin_config_audit', a.category || '.' || a.config_key
            FROM admin_config_audit a
            WHERE a.admin_user_id = $1
            UNION ALL
            SELECT 'tenant_oauth_credentials',
                   c.provider || ' in tenant ' || CAST(c.tenant_id AS TEXT)
            FROM tenant_oauth_credentials c
            WHERE c.configured_by = $1
            UNION ALL
            SELECT 'llm_credentials', l.provider || ' in tenant ' || l.tenant_id
            FROM user_llm_credentials l
            WHERE l.created_by = $1
              AND (l.user_id IS NULL OR l.user_id <> $1)
            UNION ALL
            SELECT 'approved_user', u.email
            FROM users u
            WHERE u.approved_by = $1
              AND u.id <> $1
            UNION ALL
            SELECT 'owns_tenant', t.name
            FROM tenant_users tu
            JOIN tenants t ON t.id = tu.tenant_id
            WHERE tu.user_id = $1 AND tu.role = 'owner'
              AND EXISTS (
                  SELECT 1 FROM tenant_users m
                  WHERE m.tenant_id = tu.tenant_id AND m.user_id <> $1)
              AND NOT EXISTS (
                  SELECT 1 FROM tenant_users o
                  WHERE o.tenant_id = tu.tenant_id AND o.role = 'owner'
                    AND o.user_id <> $1)
            UNION ALL
            SELECT 'authored_agent', a.title
            FROM agents a
            WHERE a.user_id = $1
              AND (a.visibility <> 'private'
                   OR EXISTS (
                       SELECT 1 FROM chat_conversations c
                       WHERE c.agent_id = a.id AND c.user_id <> $1)
                   OR EXISTS (
                       SELECT 1 FROM coaching_groups g
                       WHERE g.agent_id = a.id
                         AND g.id NOT IN (SELECT t.id FROM taken_groups t))
                   OR EXISTS (
                       SELECT 1 FROM agent_assignments s
                       WHERE s.agent_id = a.id AND s.user_id <> $1
                         AND s.is_member = TRUE))
            UNION ALL
            SELECT 'billing_subscription',
                   s.plan_tier || ' plan with ' || s.provider || ' (' || s.status
                       || ') in tenant ' || CAST(s.tenant_id AS TEXT)
            FROM subscriptions s
            WHERE s.user_id = $1
              AND s.status NOT IN ('canceled', 'incomplete_expired')
            UNION ALL
            SELECT 'billing_subscription',
                   'extra replies with ' || COALESCE(r.provider, 'no provider') || ' ('
                       || r.state || ')'
            FROM reply_overage_settings r
            WHERE r.user_id = $1
              AND r.carrier = 'extras' AND r.state <> 'off'
            UNION ALL
            SELECT 'billing_subscription', 'extra replies not yet reported for billing'
            FROM reply_ledger l
            WHERE l.payer_user_id = $1 AND l.due_at IS NOT NULL
            GROUP BY l.payer_user_id
            ORDER BY kind, detail
            ";

/// Decode one [`DELETION_BLOCKERS_SQL`] row.
///
/// # Errors
/// Returns a database error when a column cannot be decoded, or an internal
/// error for a `kind` the model does not know (the statement and the enum
/// drifted apart).
pub(crate) fn user_reference_from_row<R>(row: &R) -> AppResult<UserReference>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let kind: String = row
        .try_get("kind")
        .map_err(|e| AppError::database(format!("Failed to get kind: {e}")))?;
    let detail: String = row
        .try_get("detail")
        .map_err(|e| AppError::database(format!("Failed to get detail: {e}")))?;
    Ok(UserReference {
        kind: kind.parse::<UserReferenceKind>()?,
        detail,
    })
}

/// The error a failed user delete reports.
///
/// A foreign-key violation means a row still references the user — one
/// [`DELETION_BLOCKERS_SQL`] could not see, or one written between that read
/// and the delete. That is a conflict the admin resolves by reassigning the
/// row, so it maps to [`ErrorCode::ResourceLocked`] (409), never to the 500 a
/// database fault gets. Both drivers classify the violation, so this reads
/// the same on either engine.
pub(crate) fn delete_user_error(user_id: Uuid, error: &sqlx::Error) -> AppError {
    let is_reference = error
        .as_database_error()
        .is_some_and(DatabaseError::is_foreign_key_violation);
    if is_reference {
        AppError::new(
            ErrorCode::ResourceLocked,
            format!("User {user_id} is still referenced by a row that does not cascade: {error}"),
        )
    } else {
        AppError::database(format!("Failed to delete user: {error}"))
    }
}

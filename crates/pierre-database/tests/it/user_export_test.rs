// ABOUTME: Holds the athlete data export against the live schema: every user-keyed table is read or withheld, no credential or binary column is read
// ABOUTME: And against rows: one athlete's export holds no other athlete's rows, nothing from a tenant they are not in, and never a secret

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `GET /api/user/export` reads [`USER_EXPORT_TABLES`] (carnet#1346). The list
//! is only worth what holds it to the schema, so the first half of this file
//! reads the catalog of whichever backend `DATABASE_URL` names; the second half
//! writes rows for two athletes through the repositories and reads them back
//! through the export.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use dravr_arpenteur::HomeDeclaration;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::models::{ApiKey, ApiKeyTier, Tenant, TenantId, User};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::{
    UserExportTable, CREDENTIAL_MARKERS, NOT_CREDENTIAL_COLUMNS, USER_EXPORT_EXCLUDED_TABLES,
    USER_EXPORT_TABLES,
};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use serde_json::{json, Value};
use uuid::Uuid;

/// A column as the catalog reports it.
struct CatalogColumn {
    name: String,
    declared_type: String,
}

/// Every table of the live schema with its columns.
async fn catalog(db: &Database) -> BTreeMap<String, Vec<CatalogColumn>> {
    const SQLITE: &str = "SELECT m.name AS tbl, c.name AS col, c.type AS ty \
        FROM sqlite_master m, pragma_table_info(m.name) c WHERE m.type = 'table'";
    #[cfg(feature = "postgresql")]
    const POSTGRES: &str =
        "SELECT CAST(c.relname AS TEXT) AS tbl, CAST(a.attname AS TEXT) AS col, \
        CAST(format_type(a.atttypid, a.atttypmod) AS TEXT) AS ty \
        FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
        WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind = 'r' \
          AND pg_catalog.pg_table_is_visible(c.oid)";
    use sqlx::Row;
    let rows = match db.backend() {
        DatabaseBackend::SQLite(sqlite) => sqlx::query(SQLITE)
            .fetch_all(sqlite.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.get::<String, _>("tbl"),
                    r.get::<String, _>("col"),
                    r.get::<String, _>("ty"),
                )
            })
            .collect::<Vec<_>>(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => sqlx::query(POSTGRES)
            .fetch_all(pg.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.get::<String, _>("tbl"),
                    r.get::<String, _>("col"),
                    r.get::<String, _>("ty"),
                )
            })
            .collect::<Vec<_>>(),
    };
    let mut tables: BTreeMap<String, Vec<CatalogColumn>> = BTreeMap::new();
    for (table, name, declared_type) in rows {
        tables.entry(table).or_default().push(CatalogColumn {
            name,
            declared_type: declared_type.to_ascii_lowercase(),
        });
    }
    tables
}

/// A column naming a person: `user_id`, or a role-prefixed `*_user_id`.
fn is_user_keyed(column: &str) -> bool {
    column == "user_id" || column.ends_with("_user_id")
}

#[tokio::test]
async fn every_user_keyed_table_is_exported_or_withheld_with_a_reason() {
    let db = create_test_db().await.unwrap();
    let tables = catalog(&db).await;
    let exported: BTreeSet<&str> = USER_EXPORT_TABLES.iter().map(|t| t.name).collect();
    let withheld: BTreeSet<&str> = USER_EXPORT_EXCLUDED_TABLES
        .iter()
        .map(|(t, _)| *t)
        .collect();

    assert!(
        exported.is_disjoint(&withheld),
        "a table is both exported and withheld: {:?}",
        exported.intersection(&withheld).collect::<Vec<_>>()
    );
    let unclassified: Vec<&String> = tables
        .iter()
        .filter(|(table, columns)| {
            columns.iter().any(|c| is_user_keyed(&c.name))
                && !exported.contains(table.as_str())
                && !withheld.contains(table.as_str())
        })
        .map(|(table, _)| table)
        .collect();
    assert!(
        unclassified.is_empty(),
        "these tables hold a user-keyed column and are neither in USER_EXPORT_TABLES nor in \
         USER_EXPORT_EXCLUDED_TABLES with a reason: {unclassified:?}"
    );
    let missing: Vec<&&str> = exported
        .iter()
        .filter(|t| !tables.contains_key(**t))
        .collect();
    assert!(
        missing.is_empty(),
        "exported tables absent from the schema: {missing:?}"
    );
    for (table, reason) in USER_EXPORT_EXCLUDED_TABLES {
        assert!(!reason.is_empty(), "{table} is withheld without a reason");
    }
}

#[tokio::test]
async fn no_credential_or_binary_column_is_read() {
    let db = create_test_db().await.unwrap();
    let tables = catalog(&db).await;
    let mut leaks = Vec::new();
    for table in USER_EXPORT_TABLES {
        let columns = &tables[table.name];
        let names: BTreeSet<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        for withheld in table.excluded {
            assert!(
                names.contains(withheld),
                "{} withholds {withheld}, which is not a column of it: the withholding does nothing",
                table.name
            );
        }
        for column in columns {
            if table.excluded.contains(&column.name.as_str()) {
                continue;
            }
            let looks_secret = CREDENTIAL_MARKERS.iter().any(|m| column.name.contains(m))
                && !NOT_CREDENTIAL_COLUMNS.contains(&column.name.as_str());
            let is_binary =
                column.declared_type.contains("blob") || column.declared_type.contains("bytea");
            if looks_secret || is_binary {
                leaks.push(format!(
                    "{}.{} ({})",
                    table.name, column.name, column.declared_type
                ));
            }
        }
    }
    assert!(
        leaks.is_empty(),
        "these columns look like credentials or bytes and the export reads them: {leaks:?}"
    );
}

/// A coach is shown one count of athletes whose missed sessions went
/// unchecked, never which of them switched the check off (carnet#1797): the
/// two stored counts that tell them apart stay out of the coach's own export.
#[test]
fn a_brief_runs_two_unchecked_counts_are_never_exported() {
    let runs = USER_EXPORT_TABLES
        .iter()
        .find(|table| table.name == "routine_runs")
        .expect("bug: routine_runs left the export without a decision");
    for column in ["missed_unreadable", "missed_off"] {
        assert!(
            runs.excluded.contains(&column),
            "bug: the export hands a coach routine_runs.{column}, which tells a switched-off check from an unreadable calendar"
        );
    }
}

#[tokio::test]
async fn a_table_with_a_tenant_column_is_filtered_by_tenant() {
    let db = create_test_db().await.unwrap();
    let tables = catalog(&db).await;
    let mut unscoped = Vec::new();
    for table in USER_EXPORT_TABLES {
        let has_tenant = tables[table.name].iter().any(|c| c.name == "tenant_id");
        // The account row is the athlete's by its id; its tenant may be null.
        if has_tenant && table.tenant_column.is_none() && table.name != "users" {
            unscoped.push(table.name);
        }
        if let Some(column) = table.tenant_column {
            assert!(
                tables[table.name].iter().any(|c| c.name == column),
                "{} filters on {column}, which it does not have",
                table.name
            );
            assert!(
                table.sqlite_page_sql.contains(column) && table.postgres_page_sql.contains(column),
                "{} names a tenant column its statements do not use",
                table.name
            );
        }
    }
    assert!(
        unscoped.is_empty(),
        "tables with a tenant_id the export does not filter on: {unscoped:?}"
    );
}

/// The primary-key columns of every table of the live schema.
async fn primary_keys(db: &Database) -> BTreeMap<String, BTreeSet<String>> {
    const SQLITE: &str = "SELECT m.name AS tbl, c.name AS col \
        FROM sqlite_master m, pragma_table_info(m.name) c WHERE m.type = 'table' AND c.pk > 0";
    #[cfg(feature = "postgresql")]
    const POSTGRES: &str = "SELECT CAST(c.relname AS TEXT) AS tbl, CAST(a.attname AS TEXT) AS col \
        FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid = i.indrelid \
        JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = ANY(i.indkey) \
        WHERE i.indisprimary AND pg_catalog.pg_table_is_visible(c.oid)";
    use sqlx::Row;
    let rows = match db.backend() {
        DatabaseBackend::SQLite(sqlite) => sqlx::query(SQLITE)
            .fetch_all(sqlite.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get::<String, _>("tbl"), r.get::<String, _>("col")))
            .collect::<Vec<_>>(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => sqlx::query(POSTGRES)
            .fetch_all(pg.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get::<String, _>("tbl"), r.get::<String, _>("col")))
            .collect::<Vec<_>>(),
    };
    let mut keys: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (table, column) in rows {
        keys.entry(table).or_default().insert(column);
    }
    keys
}

#[tokio::test]
async fn every_table_pages_by_its_primary_key() {
    let db = create_test_db().await.unwrap();
    let keys = primary_keys(&db).await;
    for table in USER_EXPORT_TABLES {
        let named: BTreeSet<String> = table.key_columns.iter().map(|c| (*c).to_owned()).collect();
        assert_eq!(
            Some(&named),
            keys.get(table.name),
            "{} pages by a key that is not its primary key: a page could skip or repeat a row",
            table.name
        );
    }
}

// A page's start is cast to the type its key column is declared with here, so a
// column retyped by a migration would fail its table on every export.
#[cfg(feature = "postgresql")]
#[tokio::test]
async fn every_key_column_is_declared_with_its_type() {
    let db = create_test_db().await.unwrap();
    if !matches!(db.backend(), DatabaseBackend::PostgreSQL(_)) {
        return;
    }
    let columns = catalog(&db).await;
    for table in USER_EXPORT_TABLES {
        assert_eq!(
            table.key_columns.len(),
            table.key_kinds.len(),
            "{} declares a type for each key column",
            table.name
        );
        for (column, kind) in table.key_columns.iter().zip(table.key_kinds) {
            let declared = &columns[table.name]
                .iter()
                .find(|c| c.name == *column)
                .unwrap()
                .declared_type;
            let holds = match *kind {
                "text" => declared == "text" || declared.starts_with("character varying"),
                other => declared == other,
            };
            assert!(
                holds,
                "{}.{column} is {declared}, and its key says {kind}",
                table.name
            );
        }
    }
}

/// The tables whose rows grow with the athlete's history: activities and
/// their samples, routes and terrain, conversations, model calls, and what an
/// agent the athlete connected asked and was answered.
const HEAVY_TABLES: [&str; 10] = [
    "cached_activities",
    "activity_streams",
    "activity_route_tracks",
    "route_summaries",
    "data_point_series",
    "chat_messages",
    "compaction_blocks",
    "messaging_messages",
    "llm_usage",
    "a2a_tasks",
];

// The export writes the tables in list order and stops at its size or time
// limit, naming what it did not reach. A heavy table written early would push
// every small one past the limit: the account, consents and plans would be the
// part a long history leaves out.
#[test]
fn heavy_tables_come_after_every_other_table() {
    let position = |name: &str| {
        USER_EXPORT_TABLES
            .iter()
            .position(|table| table.name == name)
            .unwrap_or_else(|| panic!("{name} is not exported"))
    };
    let first_heavy = HEAVY_TABLES
        .iter()
        .map(|name| position(name))
        .min()
        .unwrap();
    let tail: BTreeSet<&str> = USER_EXPORT_TABLES[first_heavy..]
        .iter()
        .map(|table| table.name)
        .collect();
    assert_eq!(
        tail,
        HEAVY_TABLES.into_iter().collect::<BTreeSet<_>>(),
        "a light table is written among the heavy ones"
    );
}

/// An API key row for `user_id` named `name`.
fn api_key(user_id: Uuid, name: &str) -> ApiKey {
    ApiKey {
        id: Uuid::new_v4().to_string(),
        user_id,
        name: name.to_owned(),
        key_prefix: format!("pk_{}", &Uuid::new_v4().to_string()[..8]),
        key_hash: format!("hash-{}", Uuid::new_v4()),
        description: None,
        tier: ApiKeyTier::Starter,
        rate_limit_requests: 100,
        rate_limit_window_seconds: 3600,
        is_active: true,
        last_used_at: None,
        expires_at: None,
        created_at: Timestamp::now(),
    }
}

#[tokio::test]
async fn a_row_updated_during_an_export_is_neither_dropped_nor_repeated() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = fresh_user(repos, "paging").await;
    own_tenant(repos, ana.id).await;
    for name in ["one", "two", "three", "four"] {
        repos.api_keys.create(&api_key(ana.id, name)).await.unwrap();
    }
    let table = USER_EXPORT_TABLES
        .iter()
        .find(|t| t.name == "api_keys")
        .unwrap();
    let one_at_a_time = UserExportTable {
        page_rows: 1,
        ..*table
    };

    let mut seen = Vec::new();
    let mut after = String::new();
    loop {
        let page = repos
            .user_export
            .export_page(&one_at_a_time, ana.id, &after)
            .await
            .unwrap();
        let Some(last_key) = page.last_key else {
            break;
        };
        seen.extend(
            page.rows
                .iter()
                .map(|r| r["id"].as_str().unwrap().to_owned()),
        );
        // Rewriting every row moves it on disk: an order by position, with an
        // offset, would then skip the rows that shifted under it.
        rewrite_api_keys(&db, ana.id).await;
        after = last_key;
    }

    assert_eq!(seen.len(), 4, "each row once: {seen:?}");
    assert_eq!(seen.iter().collect::<BTreeSet<_>>().len(), 4);
}

/// Update every API key `user_id` holds.
async fn rewrite_api_keys(db: &Database, user_id: Uuid) {
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query("UPDATE api_keys SET description = 'rewritten' WHERE user_id = $1")
                .bind(user_id.to_string())
                .execute(sqlite.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            sqlx::query("UPDATE api_keys SET description = 'rewritten' WHERE user_id = $1")
                .bind(user_id)
                .execute(pg.pool())
                .await
                .unwrap();
        }
    }
}

async fn fresh_user(repos: &RepositoryRegistry, label: &str) -> User {
    let user = User::new(
        format!("{label}-{}@example.com", Uuid::new_v4()),
        "argon2-hash-secret-do-not-export".to_owned(),
        Some(label.to_owned()),
    );
    repos.users.create(&user).await.unwrap();
    user
}

async fn own_tenant(repos: &RepositoryRegistry, owner: Uuid) -> TenantId {
    let tenant = Tenant::new(
        "Export Tenant".to_owned(),
        format!("export-tenant-{}", Uuid::new_v4()),
        None,
        "starter".to_owned(),
        owner,
    );
    repos.tenants.create(&tenant).await.unwrap();
    tenant.id
}

/// Every row the export reads for `user_id`, by table.
async fn export(repos: &RepositoryRegistry, user_id: Uuid) -> BTreeMap<&'static str, Vec<Value>> {
    let mut out = BTreeMap::new();
    for table in USER_EXPORT_TABLES {
        let mut after = String::new();
        let mut rows = Vec::new();
        loop {
            let page = repos
                .user_export
                .export_page(table, user_id, &after)
                .await
                .unwrap();
            let done = i64::try_from(page.rows.len()).unwrap() < table.page_rows;
            rows.extend(page.rows);
            match page.last_key {
                Some(last_key) if !done => after = last_key,
                _ => break,
            }
        }
        if !rows.is_empty() {
            out.insert(table.name, rows);
        }
    }
    out
}

fn day(d: u32) -> CivilDate {
    CivilDate::from_ymd(2026, 10, d).unwrap()
}

#[tokio::test]
async fn an_export_holds_the_athletes_rows_and_no_one_elses() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = fresh_user(repos, "ana").await;
    let ben = fresh_user(repos, "ben").await;
    let ana_tenant = own_tenant(repos, ana.id).await;
    let ben_tenant = own_tenant(repos, ben.id).await;
    // A tenant Ana is not a member of: a row written under it is not hers to carry.
    let foreign_tenant = TenantId::generate();

    for (tenant, user, flow) in [
        (ana_tenant, ana.id, "flow-ana"),
        (foreign_tenant, ana.id, "flow-foreign-tenant"),
        (ben_tenant, ben.id, "flow-ben"),
    ] {
        repos
            .first_run_progress
            .record_first_run_day(tenant, user, flow, day(1), Timestamp::now())
            .await
            .unwrap();
    }
    repos
        .profiles
        .create_goal(ana.id, json!({"title": "ana-goal"}))
        .await
        .unwrap();
    repos
        .profiles
        .create_goal(ben.id, json!({"title": "ben-goal"}))
        .await
        .unwrap();

    let exported = export(repos, ana.id).await;
    let body = serde_json::to_string(&exported).unwrap();

    let users = &exported["users"];
    assert_eq!(users.len(), 1, "the account row, once: {users:?}");
    assert_eq!(users[0]["email"], json!(ana.email));

    let flows: Vec<&str> = exported["first_run_progress"]
        .iter()
        .map(|r| r["flow_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        flows,
        ["flow-ana"],
        "only the row in a tenant she belongs to"
    );

    assert!(
        body.contains("ana-goal"),
        "her own goal is exported: {body}"
    );
    for other in [
        "flow-ben",
        "flow-foreign-tenant",
        "ben-goal",
        ben.email.as_str(),
    ] {
        assert!(
            !body.contains(other),
            "{other} is not Ana's and is in her export"
        );
    }
    assert!(
        !body.contains(&ben.id.to_string()),
        "Ben's id is in Ana's export"
    );
}

#[tokio::test]
async fn an_export_never_carries_a_credential() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = fresh_user(repos, "cred").await;
    own_tenant(repos, ana.id).await;
    let secret_hash = format!("hash-{}", Uuid::new_v4());
    repos
        .api_keys
        .create(&ApiKey {
            key_hash: secret_hash.clone(),
            ..api_key(ana.id, "my laptop")
        })
        .await
        .unwrap();

    let exported = export(repos, ana.id).await;
    let body = serde_json::to_string(&exported).unwrap();

    assert_eq!(
        exported["api_keys"][0]["name"],
        json!("my laptop"),
        "the key's name is hers"
    );
    assert!(
        !body.contains(&secret_hash),
        "the API key hash is in the export"
    );
    assert!(
        !body.contains("argon2-hash-secret-do-not-export"),
        "the password hash is in the export"
    );
    assert!(
        exported["users"][0].get("password_hash").is_none(),
        "password_hash is a column of the row"
    );
    for internal in ["password_browser_hash", "sessions_end_before"] {
        assert!(
            exported["users"][0].get(internal).is_none(),
            "{internal} is a column of the row"
        );
    }
}

#[tokio::test]
async fn an_export_carries_the_declared_home_state_and_never_its_seed() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = fresh_user(repos, "home").await;
    let tenant = own_tenant(repos, ana.id).await;
    repos
        .athlete_places
        .store_home_declaration(
            &tenant,
            ana.id,
            HomeDeclaration::At {
                lat: 46.812_345,
                lon: -71.208_765,
            },
            Timestamp::now(),
        )
        .await
        .unwrap();

    let exported = export(repos, ana.id).await;
    let rows = &exported["athlete_declared_home"];
    assert_eq!(
        rows.len(),
        1,
        "bug: the declared home is not exported once: {rows:?}"
    );
    assert_eq!(
        rows[0]["state"],
        json!("at"),
        "bug: the declared state is not exported"
    );
    let columns: BTreeSet<&str> = rows[0]
        .as_object()
        .expect("bug: an exported row is not an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        columns,
        BTreeSet::from(["tenant_id", "user_id", "state", "declared_at"]),
        "bug: the declared home row exports other than its state and date"
    );
}

/// What `PostgreSQL` read to serve one page, from its own plan.
#[cfg(feature = "postgresql")]
struct PageCost {
    /// Blocks touched, the documents' out-of-line storage among them.
    blocks: u64,
    /// The most rows any step of the plan looked at.
    rows_examined: u64,
}

#[cfg(feature = "postgresql")]
fn most_rows_examined(node: &Value) -> u64 {
    let rows = node["Actual Rows"].as_f64().unwrap_or(0.0)
        + node["Rows Removed by Filter"].as_f64().unwrap_or(0.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let own = (rows * node["Actual Loops"].as_f64().unwrap_or(1.0)) as u64;
    node["Plans"].as_array().map_or(own, |plans| {
        plans.iter().map(most_rows_examined).fold(own, u64::max)
    })
}

/// Run a page statement of `table` under `EXPLAIN ANALYZE`.
#[cfg(feature = "postgresql")]
async fn page_cost(
    pool: &sqlx::PgPool,
    table: &UserExportTable,
    user_id: Uuid,
    after: &str,
) -> PageCost {
    use sqlx::Row;
    let statement = format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
        table.postgres_page_sql
    );
    let excluded: Vec<String> = table.excluded.iter().map(|c| (*c).to_owned()).collect();
    let row = sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
        .bind(user_id.to_string())
        .bind(table.page_rows)
        .bind(after)
        .bind(excluded)
        .fetch_one(pool)
        .await
        .unwrap();
    let plan: Value = row.get(0);
    let root = &plan[0]["Plan"];
    PageCost {
        blocks: root["Shared Hit Blocks"].as_u64().unwrap()
            + root["Shared Read Blocks"].as_u64().unwrap(),
        rows_examined: most_rows_examined(root),
    }
}

#[cfg(feature = "postgresql")]
fn export_table(name: &str) -> &'static UserExportTable {
    USER_EXPORT_TABLES.iter().find(|t| t.name == name).unwrap()
}

// A document past a few KB lives outside its row, so reading it is what costs,
// and a statement that builds a document for every row it sorts reads them all.
#[cfg(feature = "postgresql")]
#[tokio::test]
async fn a_page_reads_the_documents_of_its_own_rows_only() {
    let db = create_test_db().await.unwrap();
    let DatabaseBackend::PostgreSQL(pg) = db.backend() else {
        return;
    };
    let repos = db.repositories();
    let ana = fresh_user(repos, "documents").await;
    let tenant = own_tenant(repos, ana.id).await;
    sqlx::query(
        "INSERT INTO activity_streams
             (tenant_id, user_id, provider, activity_id, origin, format_version, streams_json)
         SELECT $1, $2, 'strava', 'activity-' || i, 'upload', 1,
                (SELECT string_agg(md5(i::text || ':' || j::text), '') FROM generate_series(1, 1250) j)
         FROM generate_series(1, 60) i",
    )
    .bind(tenant.to_string())
    .bind(ana.id)
    .execute(pg.pool())
    .await
    .unwrap();
    let table = export_table("activity_streams");

    let page = repos
        .user_export
        .export_page(table, ana.id, "")
        .await
        .unwrap();
    assert_eq!(
        i64::try_from(page.rows.len()).unwrap(),
        table.page_rows,
        "the athlete's rows are what the statement reads"
    );

    let cost = page_cost(pg.pool(), table, ana.id, "").await;
    // A document takes several blocks: 60 of them cannot fit under this, and
    // the page's 5 and the scan of the rows themselves do.
    assert!(
        cost.blocks < 150,
        "a page of {} rows read {} blocks: it built a document for rows outside the page",
        table.page_rows,
        cost.blocks
    );
}

// With a page's start compared as text, the database reads and sorts every row
// the athlete has for every page, so the time an export takes grows with the
// square of its rows: an athlete twice as large runs out of time, not of room.
#[cfg(feature = "postgresql")]
#[tokio::test]
async fn a_page_starts_at_its_key_rather_than_sorting_every_row() {
    const ROWS: u64 = 3_000;
    let db = create_test_db().await.unwrap();
    let DatabaseBackend::PostgreSQL(pg) = db.backend() else {
        return;
    };
    let repos = db.repositories();
    let ana = fresh_user(repos, "keyset").await;
    let tenant = own_tenant(repos, ana.id).await;
    sqlx::query(
        "INSERT INTO cached_activities
             (id, user_id, tenant_id, provider, activity_id, start_date, synced_at, data_json)
         SELECT md5(i::text), $1, $2, 'strava', 'activity-' || i, now(), now(), '{}'
         FROM generate_series(1, $3::bigint) i",
    )
    .bind(ana.id.to_string())
    .bind(tenant.to_string())
    .bind(i64::try_from(ROWS).unwrap())
    .execute(pg.pool())
    .await
    .unwrap();
    sqlx::query("ANALYZE cached_activities")
        .execute(pg.pool())
        .await
        .unwrap();
    let table = export_table("cached_activities");

    let first = repos
        .user_export
        .export_page(table, ana.id, "")
        .await
        .unwrap();
    let after = first.last_key.unwrap();
    let cost = page_cost(pg.pool(), table, ana.id, &after).await;

    assert!(
        cost.rows_examined < ROWS / 10,
        "a page of {} rows looked at {} of {ROWS}: it sorted them all to find its place",
        table.page_rows,
        cost.rows_examined
    );
}

// Every key shape, walked to its end: a uuid, a date and several columns all
// come back from the page key as what the column holds, and text that could be
// mistaken for a separator stays one column.
#[cfg(feature = "postgresql")]
#[tokio::test]
async fn a_key_with_any_column_type_walks_every_row_once() {
    let db = create_test_db().await.unwrap();
    let DatabaseBackend::PostgreSQL(pg) = db.backend() else {
        return;
    };
    let repos = db.repositories();
    let ana = fresh_user(repos, "keys").await;
    let tenant = own_tenant(repos, ana.id).await;
    sqlx::query(
        "INSERT INTO activity_gear (user_id, provider, activity_id, source, start_date, attributed_at)
         SELECT $1, 'strava', 'run' || chr(31) || 'x\"' || i, 'declared', now(), now()
         FROM generate_series(1, 7) i",
    )
    .bind(ana.id)
    .execute(pg.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO training_history (tenant_id, user_id, date)
         SELECT $1, $2, DATE '2026-01-01' + i FROM generate_series(1, 7) i",
    )
    .bind(tenant.as_uuid())
    .bind(ana.id)
    .execute(pg.pool())
    .await
    .unwrap();

    for name in ["activity_gear", "training_history"] {
        let table = UserExportTable {
            page_rows: 2,
            ..*export_table(name)
        };
        let mut seen = 0;
        let mut after = String::new();
        loop {
            let page = repos
                .user_export
                .export_page(&table, ana.id, &after)
                .await
                .unwrap();
            seen += page.rows.len();
            let Some(last_key) = page.last_key else {
                break;
            };
            assert!(seen <= 7, "{name} repeated a row");
            after = last_key;
        }
        assert_eq!(seen, 7, "{name} walks every row once");
    }
}

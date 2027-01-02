// ABOUTME: HTTP and service tests for What's New: the email choice and its receipts, the posts, the publish, the sign-up answer
// ABOUTME: Dark behind FeatureKey::WhatsNew, every receipt read back from the table, coach-only entries for coaches (carnet#2015, carnet#2016)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::admin_token_routes_test::{bearer, mint, mint_bound};
use crate::common;
use crate::helpers;

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::Router;
use common::{create_test_server_resources, create_test_user_with_email, generate_test_token};
use helpers::axum_test::AxumTestRequest;
use pierre_auth::dto::auth::RegisterRequest;
use pierre_core::admin::models::AdminPermission;
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::{
    InvitationKind, IsoWeek, ProductUpdateEmailFrequency, TenantId, WhatsNewAudience,
    WhatsNewContent, WhatsNewEntry, WhatsNewLocaleContent, WhatsNewPostKind, WhatsNewSurface,
    WhatsNewWeight, PRODUCT_UPDATES_WORDING_VERSION,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::account_reset::AccountResetCommit;
use pierre_database::repositories::NewWhatsNewPost;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::whats_new::WhatsNewRoutes;
use pierre_routes_admin::auth::service::AdminAuthService;
use pierre_services::invitation::{self, InviteOutcome};
use secrecy::SecretString;
use serde_json::{json, Value};
use tokio::time;
use uuid::Uuid;

const PASSWORD: &str = "a-long-enough-passw0rd";

/// One stored consent receipt, as its columns hold it.
#[derive(Debug, PartialEq, Eq)]
struct Receipt {
    email_frequency: String,
    source: String,
    surface: String,
    locale: Option<String>,
    wording_version: Option<String>,
    tenant_id: String,
}

const RECEIPTS_SQL: &str = "SELECT email_frequency, source, surface, locale, wording_version, \
     CAST(tenant_id AS TEXT) AS tenant_id FROM product_update_consent_events \
     WHERE CAST(user_id AS TEXT) = $1 ORDER BY id";

/// Every receipt of `user_id`, oldest first, read straight from the table: the
/// proof of consent is what the table holds, not what a route answers.
async fn receipts(resources: &ServerContext, user_id: Uuid) -> Vec<Receipt> {
    use sqlx::Row;
    macro_rules! read {
        ($pool:expr) => {
            sqlx::query(RECEIPTS_SQL)
                .bind(user_id.to_string())
                .fetch_all($pool)
                .await
                .unwrap()
                .iter()
                .map(|row| Receipt {
                    email_frequency: row.get("email_frequency"),
                    source: row.get("source"),
                    surface: row.get("surface"),
                    locale: row.get("locale"),
                    wording_version: row.get("wording_version"),
                    tenant_id: row.get("tenant_id"),
                })
                .collect()
        };
    }
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => read!(db.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => read!(db.pool()),
    }
}

/// A signed-in person with What's New armed or not.
struct Reader {
    id: Uuid,
    email: String,
    tenant: String,
    auth: String,
}

async fn reader(resources: &Arc<ServerContext>, email: &str, armed: bool) -> Reader {
    let (id, user) = create_test_user_with_email(&resources.agent.database, email)
        .await
        .unwrap();
    if armed {
        resources
            .common
            .repos
            .feature_flags
            .set_user_override(id, FeatureKey::WhatsNew, true, None)
            .await
            .unwrap();
    }
    let tenant = resources
        .common
        .repos
        .tenants
        .first_for_user(id)
        .await
        .unwrap()
        .expect("the test user owns a tenant")
        .to_string();
    let auth = format!("Bearer {}", generate_test_token(resources, &user).await);
    Reader {
        id,
        email: email.to_owned(),
        tenant,
        auth,
    }
}

fn routes(resources: &Arc<ServerContext>) -> Router {
    WhatsNewRoutes::routes(Arc::clone(resources))
}

async fn read_choice(router: &Router, who: &Reader) -> Value {
    AxumTestRequest::get("/api/me/product-updates")
        .header("Authorization", &who.auth)
        .send(router.clone())
        .await
        .assert_status(StatusCode::OK)
        .json::<Value>()
}

async fn put_choice(router: &Router, who: &Reader, body: &Value) -> (StatusCode, Value) {
    let response = AxumTestRequest::put("/api/me/product-updates")
        .header("Authorization", &who.auth)
        .json(body)
        .send(router.clone())
        .await;
    let status = response.status_code();
    let body = if status.is_success() {
        response.json::<Value>()
    } else {
        Value::Null
    };
    (status, body)
}

async fn dismiss(router: &Router, who: &Reader, surface: &str) -> (StatusCode, Value) {
    let response = AxumTestRequest::post("/api/me/product-updates/ask/dismiss")
        .header("Authorization", &who.auth)
        .json(&json!({ "surface": surface }))
        .send(router.clone())
        .await;
    let status = response.status_code();
    let body = if status.is_success() {
        response.json::<Value>()
    } else {
        Value::Null
    };
    (status, body)
}

fn entry(id: &str, audience: &[WhatsNewAudience], weight: WhatsNewWeight) -> WhatsNewEntry {
    WhatsNewEntry {
        id: id.to_owned(),
        audience: audience.to_vec(),
        surface: vec![WhatsNewSurface::Web, WhatsNewSurface::Iphone],
        weight,
        title: format!("{id} title"),
        body: format!("{id} body"),
        cta: None,
    }
}

fn locale(intro: &str, entries: Vec<WhatsNewEntry>) -> WhatsNewLocaleContent {
    WhatsNewLocaleContent {
        subject: format!("{intro} subject"),
        preview: format!("{intro} preview"),
        notice: format!("{intro} notice"),
        intro: intro.to_owned(),
        signoff: "Phil et JF".to_owned(),
        entries,
    }
}

/// A post read in French or English, with one entry for everyone and one for
/// coaches only in each.
fn content(week: &str) -> WhatsNewContent {
    let entries = |prefix: &str| {
        vec![
            entry(
                &format!("{prefix}-all"),
                &[WhatsNewAudience::Athlete],
                WhatsNewWeight::Headline,
            ),
            entry(
                &format!("{prefix}-coaches"),
                &[WhatsNewAudience::Coach],
                WhatsNewWeight::Normal,
            ),
        ]
    };
    WhatsNewContent {
        fr: locale(&format!("Semaine {week}"), entries("fr")),
        en: locale(&format!("Week {week}"), entries("en")),
        es: None,
        de: None,
        pt: None,
    }
}

/// Store a post published now. Each waits a millisecond after its insert, so
/// posts stored one after another never share the microsecond a page orders
/// them by.
async fn store_post(resources: &ServerContext, slug: &str, week: &str) -> Uuid {
    let id = resources
        .common
        .repos
        .whats_new_posts
        .insert(&NewWhatsNewPost {
            slug,
            kind: WhatsNewPostKind::Weekly,
            week: IsoWeek::parse(week).unwrap(),
            content: &content(week),
            published_by: None,
        })
        .await
        .unwrap()
        .id;
    time::sleep(Duration::from_millis(1)).await;
    id
}

async fn read_posts(router: &Router, who: &Reader, query: &str) -> (StatusCode, Value) {
    let response = AxumTestRequest::get(&format!("/api/whats-new{query}"))
        .header("Authorization", &who.auth)
        .send(router.clone())
        .await;
    let status = response.status_code();
    let body = if status.is_success() {
        response.json::<Value>()
    } else {
        Value::Null
    };
    (status, body)
}

// ============================================================================
// The email choice
// ============================================================================

/// Dark: the read answers `enabled: false` and asks nothing, every other route
/// does not exist for the caller, and nothing is written.
#[tokio::test]
async fn with_the_flag_off_the_choice_reads_disabled_and_every_other_route_is_404() {
    let resources = create_test_server_resources().await.unwrap();
    let router = routes(&resources);
    let dark = reader(&resources, "dark@whats-new.test", false).await;

    assert_eq!(
        read_choice(&router, &dark).await,
        json!({
            "enabled": false,
            "email_frequency": "off",
            "ask_pending": false,
            "email": dark.email,
        }),
        "bug: a person What's New is off for is asked, or reads another shape"
    );
    let (status, _) = put_choice(
        &router,
        &dark,
        &json!({ "email_frequency": "weekly", "source": "settings", "surface": "web" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "bug: a dark write exists");
    let (status, _) = dismiss(&router, &dark, "web").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "bug: a dark dismiss exists");
    let (status, _) = read_posts(&router, &dark, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "bug: dark posts are served");
    assert!(
        receipts(&resources, dark.id).await.is_empty(),
        "bug: a refused write left a receipt"
    );
}

/// The ask's yes turns the weekly email on, stops the asking, and leaves one
/// receipt naming the source, the surface, the language and the wording.
#[tokio::test]
async fn a_yes_to_the_ask_turns_the_weekly_email_on_with_its_receipt() {
    let resources = create_test_server_resources().await.unwrap();
    let router = routes(&resources);
    let armed = reader(&resources, "yes@whats-new.test", true).await;

    let before = read_choice(&router, &armed).await;
    assert_eq!(
        (&before["enabled"], &before["ask_pending"]),
        (&json!(true), &json!(true)),
        "bug: an armed person who never answered is not asked: {before}"
    );

    let (status, answered) = put_choice(
        &router,
        &armed,
        &json!({ "email_frequency": "weekly", "source": "in_app_ask", "surface": "web" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the yes is stored");
    let expected = json!({
        "enabled": true,
        "email_frequency": "weekly",
        "ask_pending": false,
        "email": armed.email,
    });
    assert_eq!(
        answered, expected,
        "bug: the write does not answer the stored choice"
    );
    assert_eq!(
        read_choice(&router, &armed).await,
        expected,
        "bug: the read does not hold what was written"
    );
    assert_eq!(
        receipts(&resources, armed.id).await,
        vec![Receipt {
            email_frequency: "weekly".to_owned(),
            source: "in_app_ask".to_owned(),
            surface: "web".to_owned(),
            locale: Some("fr".to_owned()),
            wording_version: Some(PRODUCT_UPDATES_WORDING_VERSION.to_owned()),
            tenant_id: armed.tenant.clone(),
        }],
        "bug: the yes left no receipt, or the wrong one"
    );
}

/// Settings changes the email without answering the ask; "not now" answers it
/// with an `off` receipt; and "not now" on an email chosen in Settings keeps
/// that email and appends nothing.
#[tokio::test]
async fn settings_and_not_now_each_leave_the_receipt_of_what_they_did() {
    let resources = create_test_server_resources().await.unwrap();
    let router = routes(&resources);
    let armed = reader(&resources, "settings@whats-new.test", true).await;

    let (_, launches) = put_choice(
        &router,
        &armed,
        &json!({ "email_frequency": "launches", "source": "settings", "surface": "ios" }),
    )
    .await;
    assert_eq!(
        (&launches["email_frequency"], &launches["ask_pending"]),
        (&json!("launches"), &json!(false)),
        "bug: an email chosen in Settings still has Home asking: {launches}"
    );
    let (_, off) = put_choice(
        &router,
        &armed,
        &json!({ "email_frequency": "off", "source": "settings", "surface": "web" }),
    )
    .await;
    assert_eq!(
        off["ask_pending"],
        json!(true),
        "bug: Settings answered an ask it never showed: {off}"
    );

    let (status, dismissed) = dismiss(&router, &armed, "web").await;
    assert_eq!(status, StatusCode::OK, "the dismiss is stored");
    assert_eq!(
        (&dismissed["email_frequency"], &dismissed["ask_pending"]),
        (&json!("off"), &json!(false)),
        "bug: not now left Home asking: {dismissed}"
    );
    let sources: Vec<(String, String, String)> = receipts(&resources, armed.id)
        .await
        .into_iter()
        .map(|r| (r.email_frequency, r.source, r.surface))
        .collect();
    let owned = |f: &str, s: &str, w: &str| (f.to_owned(), s.to_owned(), w.to_owned());
    assert_eq!(
        sources,
        vec![
            owned("launches", "settings", "ios"),
            owned("off", "settings", "web"),
            owned("off", "in_app_ask", "web"),
        ],
        "bug: the receipts do not tell what happened, in order"
    );

    // A stale ask dismissed after the email was chosen keeps the email.
    let subscribed = reader(&resources, "subscribed@whats-new.test", true).await;
    put_choice(
        &router,
        &subscribed,
        &json!({ "email_frequency": "weekly", "source": "settings", "surface": "web" }),
    )
    .await;
    let (_, kept) = dismiss(&router, &subscribed, "ios").await;
    assert_eq!(
        kept["email_frequency"],
        json!("weekly"),
        "bug: not now turned off an email chosen in Settings: {kept}"
    );
    assert_eq!(
        receipts(&resources, subscribed.id).await.len(),
        1,
        "bug: a dismiss that changed nothing appended a receipt"
    );
}

/// Only Settings and the ask are sources a signed-in person writes from, and
/// only the web and the iPhone are surfaces: anything else is refused and
/// nothing is stored.
#[tokio::test]
async fn a_source_or_surface_a_person_cannot_write_from_is_refused() {
    let resources = create_test_server_resources().await.unwrap();
    let router = routes(&resources);
    let armed = reader(&resources, "refused@whats-new.test", true).await;
    for body in [
        json!({ "email_frequency": "weekly", "source": "signup", "surface": "web" }),
        json!({ "email_frequency": "weekly", "source": "settings", "surface": "server" }),
        json!({ "email_frequency": "daily", "source": "settings", "surface": "web" }),
        json!({ "email_frequency": "weekly" }),
    ] {
        let (status, _) = put_choice(&router, &armed, &body).await;
        assert!(
            status.is_client_error(),
            "bug: {body} was accepted: {status}"
        );
    }
    assert!(
        receipts(&resources, armed.id).await.is_empty(),
        "bug: a refused write left a receipt"
    );
    assert_eq!(
        read_choice(&router, &armed).await["email_frequency"],
        json!("off"),
        "bug: a refused write changed the choice"
    );
}

// ============================================================================
// The posts
// ============================================================================

/// Posts read newest first, a page at a time, each in the reader's language
/// (English when the post leaves it out), without the coach-only entries for
/// a reader who does not coach.
#[tokio::test]
async fn posts_read_newest_first_in_the_readers_language_a_page_at_a_time() {
    let resources = create_test_server_resources().await.unwrap();
    let router = routes(&resources);
    let armed = reader(&resources, "posts@whats-new.test", true).await;
    store_post(&resources, "2026-W47", "2026-W47").await;
    store_post(&resources, "2026-W48", "2026-W48").await;
    let newest = store_post(&resources, "2026-W49", "2026-W49").await;

    let (status, first) = read_posts(&router, &armed, "?limit=2").await;
    assert_eq!(status, StatusCode::OK, "an armed reader reads the posts");
    let slugs: Vec<&str> = first["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|post| post["slug"].as_str().unwrap())
        .collect();
    assert_eq!(
        slugs,
        ["2026-W49", "2026-W48"],
        "bug: not newest first: {first}"
    );
    let top = &first["posts"][0];
    assert_eq!(
        top["id"],
        json!(newest.to_string()),
        "bug: the post's id moved"
    );
    assert_eq!(
        (
            &top["locale"],
            &top["intro"],
            &top["signoff"],
            &top["week"],
            &top["kind"]
        ),
        (
            &json!("fr"),
            &json!("Semaine 2026-W49"),
            &json!("Phil et JF"),
            &json!("2026-W49"),
            &json!("weekly")
        ),
        "bug: a French reader does not read the French post: {top}"
    );
    let entry_ids: Vec<&str> = top["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        entry_ids,
        ["fr-all"],
        "bug: a reader who does not coach got the coach-only entry: {top}"
    );

    let cursor = first["next_cursor"]
        .as_str()
        .expect("a page short of the end names the next");
    let (_, last) = read_posts(&router, &armed, &format!("?limit=2&cursor={cursor}")).await;
    assert_eq!(
        last["posts"].as_array().map(Vec::len),
        Some(1),
        "bug: the second page does not hold the oldest post: {last}"
    );
    assert_eq!(last["posts"][0]["slug"], json!("2026-W47"), "{last}");
    assert!(
        last["next_cursor"].is_null(),
        "bug: the last page names a next: {last}"
    );

    resources
        .common
        .repos
        .users
        .update_locale(armed.id, "de")
        .await
        .unwrap();
    let (_, german) = read_posts(&router, &armed, "?limit=1").await;
    assert_eq!(
        (&german["posts"][0]["locale"], &german["posts"][0]["intro"]),
        (&json!("en"), &json!("Week 2026-W49")),
        "bug: a language the post leaves out is not read in English: {german}"
    );
}

/// A reader who coaches gets the coach-only entries a reader who does not
/// never sees.
#[cfg(feature = "tools-groups")]
#[tokio::test]
async fn coach_only_entries_reach_the_people_who_coach() {
    use helpers::coach_roster_fixtures::{coach, coached_group, group_agent};

    let resources = create_test_server_resources().await.unwrap();
    let router = routes(&resources);
    let casey = coach(&resources, "casey@whats-new.test", "Casey Coach").await;
    let agent = group_agent(&resources, &casey).await;
    coached_group(&resources, casey.tenant, casey.id, &agent, "Squad").await;
    resources
        .common
        .repos
        .feature_flags
        .set_user_override(casey.id, FeatureKey::WhatsNew, true, None)
        .await
        .unwrap();
    store_post(&resources, "2026-W49", "2026-W49").await;

    let coach_reader = Reader {
        id: casey.id,
        email: String::new(),
        tenant: casey.tenant.to_string(),
        auth: casey.auth,
    };
    let (status, page) = read_posts(&router, &coach_reader, "").await;
    assert_eq!(status, StatusCode::OK, "an armed coach reads the posts");
    let entry_ids: Vec<&str> = page["posts"][0]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        entry_ids,
        ["fr-all", "fr-coaches"],
        "bug: a coach did not get the coach-only entry: {page}"
    );
    assert_eq!(
        page["posts"][0]["entries"][1]["audience"],
        json!(["coach"]),
        "bug: the entry's audience is not served for the page to group it"
    );
}

// ============================================================================
// The admin publish
// ============================================================================

/// A super-admin token's header: publishing takes the whole platform.
async fn platform_token(resources: &Arc<ServerContext>) -> String {
    let token = mint(
        resources,
        "whats-new",
        vec![AdminPermission::ManageConfiguration],
        true,
    )
    .await
    .unwrap();
    bearer(&token)
}

fn admin_routes(resources: &Arc<ServerContext>) -> Router {
    let auth = AdminAuthService::new(
        Arc::clone(&resources.common.repos.admin),
        Arc::clone(&resources.common.repos.users),
        Arc::clone(&resources.auth.jwks_manager),
    );
    WhatsNewRoutes::admin_routes(Arc::clone(resources), auth)
}

async fn publish(router: &Router, token: &str, body: &Value) -> (StatusCode, Value) {
    let response = AxumTestRequest::post("/admin/whats-new/posts")
        .header("Authorization", token)
        .json(body)
        .send(router.clone())
        .await;
    let status = response.status_code();
    let body = response.json::<Value>();
    (status, body)
}

fn publication(slug: &str, dry_run: bool) -> Value {
    json!({
        "kind": "weekly",
        "slug": slug,
        "week": "2026-W49",
        "content": content("2026-W49"),
        "send_email": false,
        "dry_run": dry_run,
    })
}

/// A dry run checks and stores nothing; the publish stores the post once, and
/// the same slug again is a conflict.
#[tokio::test]
async fn an_admin_publishes_a_post_once_and_a_taken_slug_is_a_conflict() {
    let resources = create_test_server_resources().await.unwrap();
    let router = admin_routes(&resources);
    let token = platform_token(&resources).await;
    let posts = &resources.common.repos.whats_new_posts;

    let (status, dry) = publish(&router, &token, &publication("2026-W49", true)).await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(
        dry,
        json!({ "post_id": null, "notified": 0, "skipped": 0, "email": null }),
        "bug: a dry run named a post or counted a notice"
    );
    assert!(
        posts.get_by_slug("2026-W49").await.unwrap().is_none(),
        "bug: a dry run stored the post"
    );

    let (status, published) = publish(&router, &token, &publication("2026-W49", false)).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let stored = posts
        .get_by_slug("2026-W49")
        .await
        .unwrap()
        .expect("the publish stored the post");
    assert_eq!(
        published["post_id"],
        json!(stored.id.to_string()),
        "bug: the answer names another post"
    );
    assert_eq!(
        stored.content,
        content("2026-W49"),
        "bug: the content was not stored whole"
    );
    assert_eq!(
        stored.published_by, None,
        "bug: a service token named a publisher"
    );

    let (status, _) = publish(&router, &token, &publication("2026-W49", false)).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "bug: a taken slug was stored twice"
    );
    let (status, _) = publish(&router, &token, &publication("2026-W49", true)).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "bug: a dry run of a taken slug passed"
    );

    let listed = AxumTestRequest::get("/admin/whats-new/posts")
        .header("Authorization", &token)
        .send(router.clone())
        .await
        .assert_status(StatusCode::OK)
        .json::<Value>();
    assert_eq!(
        listed["posts"][0]["slug"],
        json!("2026-W49"),
        "bug: the admin list does not hold the post: {listed}"
    );
    assert_eq!(
        listed["posts"][0]["content"]["en"]["entries"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "bug: the admin list does not show the post whole: {listed}"
    );
}

/// A post that would not draw, a token that does not reach every tenant, and an
/// email this build cannot send are all refused before anything is stored.
#[tokio::test]
async fn a_bad_post_a_scoped_token_and_an_undeliverable_email_are_refused() {
    let resources = create_test_server_resources().await.unwrap();
    let router = admin_routes(&resources);
    let token = platform_token(&resources).await;

    let mut two_headlines = publication("two-headlines", false);
    two_headlines["content"]["en"]["entries"][1]["weight"] = json!("headline");
    let mut bad_week = publication("bad-week", false);
    bad_week["week"] = json!("2026-W60");
    let mut bad_slug = publication("bad slug", false);
    bad_slug["slug"] = json!("bad slug");
    let mut nowhere = publication("nowhere", false);
    nowhere["content"]["fr"]["entries"][0]["cta"] =
        json!({ "label": "Ouvrir", "screen": "admin-console" });
    let mut email = publication("email", false);
    email["send_email"] = json!(true);
    for (what, body) in [
        ("two headlines", two_headlines),
        ("a week past 53", bad_week),
        ("a slug with a space", bad_slug),
        ("a link to a gated screen", nowhere),
        ("an email send", email),
    ] {
        let (status, answer) = publish(&router, &token, &body).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "bug: {what} was not refused: {answer}"
        );
    }

    let tenant = reader(&resources, "tenant-admin@whats-new.test", false).await;
    let manage = || vec![AdminPermission::ManageConfiguration];
    let scoped = mint_bound(
        &resources,
        "whats-new-tenant",
        manage(),
        TenantId::parse_str(&tenant.tenant).unwrap(),
    )
    .await
    .unwrap();
    let unbound = mint(&resources, "whats-new-unbound", manage(), false)
        .await
        .unwrap();
    for (who, token) in [("one tenant", &scoped), ("no tenant", &unbound)] {
        let (status, answer) =
            publish(&router, &bearer(token), &publication("out-of-reach", false)).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "bug: a token that reaches {who} published to every tenant: {answer}"
        );
    }

    let page = resources
        .common
        .repos
        .whats_new_posts
        .list(None, 10)
        .await
        .unwrap();
    assert!(
        page.items.is_empty(),
        "bug: a refused publish stored a post"
    );
}

// ============================================================================
// The sign-up box, and an account reset
// ============================================================================

fn registration(email: &str, product_updates_email: Option<bool>) -> RegisterRequest {
    RegisterRequest {
        email: email.to_owned(),
        password: SecretString::from(PASSWORD.to_owned()),
        display_name: None,
        analytics_consent: None,
        product_updates_email,
        legal_acceptance: None,
    }
}

/// A ticked box turns the weekly email on with a sign-up receipt; an unticked
/// one answers the ask with no receipt; a door with no box leaves Home asking.
#[tokio::test]
async fn the_signup_box_records_its_answer_and_a_door_without_it_leaves_the_ask() {
    let resources = create_test_server_resources().await.unwrap();
    let service = resources.account_service();
    let product_updates = &resources.common.repos.product_updates;

    let ticked = service
        .self_register(registration("ticked@whats-new.test", Some(true)))
        .await
        .unwrap();
    let ticked_id: Uuid = ticked.user_id.parse().unwrap();
    let choice = product_updates.get(ticked_id).await.unwrap();
    assert_eq!(
        (choice.email_frequency, choice.ask_seen_at.is_some()),
        (ProductUpdateEmailFrequency::Weekly, true),
        "bug: a ticked box did not turn the weekly email on and answer the ask"
    );
    let stored = receipts(&resources, ticked_id).await;
    assert_eq!(stored.len(), 1, "bug: the ticked box left no receipt");
    assert_eq!(
        (stored[0].source.as_str(), stored[0].surface.as_str()),
        ("signup", "web"),
        "bug: the receipt does not name the sign-up form"
    );
    assert_eq!(
        stored[0].tenant_id,
        ticked.tenant_id.to_string(),
        "bug: the receipt names another tenant than the new account's"
    );

    let unticked = service
        .self_register(registration("unticked@whats-new.test", Some(false)))
        .await
        .unwrap();
    let unticked_id: Uuid = unticked.user_id.parse().unwrap();
    let choice = product_updates.get(unticked_id).await.unwrap();
    assert_eq!(
        (choice.email_frequency, choice.ask_pending()),
        (ProductUpdateEmailFrequency::Off, false),
        "bug: an unticked box sent email or left Home asking"
    );
    assert!(
        receipts(&resources, unticked_id).await.is_empty(),
        "bug: an unticked box left a receipt"
    );

    let boxless = service
        .self_register(registration("boxless@whats-new.test", None))
        .await
        .unwrap();
    let choice = product_updates
        .get(boxless.user_id.parse().unwrap())
        .await
        .unwrap();
    assert!(
        choice.ask_pending(),
        "bug: a door with no box answered the ask for the person"
    );
}

/// The box on the invitation form records its yes from `invitation`.
#[tokio::test]
async fn the_invitation_box_records_its_yes_from_the_invitation() {
    let resources = create_test_server_resources().await.unwrap();
    let issued = match invitation::issue(
        &resources.common.repos,
        "invited@whats-new.test",
        None,
        InvitationKind::Account,
    )
    .await
    .unwrap()
    {
        InviteOutcome::Issued(issued) => issued,
        other => panic!("the address has no account and a fresh budget: {other:?}"),
    };
    let (response, _) = resources
        .account_service()
        .accept_invitation(
            &issued.token,
            PASSWORD.to_owned(),
            None,
            None,
            Some(true),
            None,
        )
        .await
        .unwrap();
    let user_id: Uuid = response.user_id.parse().unwrap();
    let stored = receipts(&resources, user_id).await;
    assert_eq!(
        stored
            .iter()
            .map(|r| (r.email_frequency.as_str(), r.source.as_str()))
            .collect::<Vec<_>>(),
        [("weekly", "invitation")],
        "bug: the invitation's yes left no receipt, or the wrong one"
    );
}

/// An account reset wipes the choice and keeps every receipt, appending an
/// `off` from the server first for an email that was on.
#[tokio::test]
async fn an_account_reset_keeps_the_receipts_and_ends_them_on_off() {
    let resources = create_test_server_resources().await.unwrap();
    let router = routes(&resources);
    let armed = reader(&resources, "reset@whats-new.test", true).await;
    put_choice(
        &router,
        &armed,
        &json!({ "email_frequency": "weekly", "source": "in_app_ask", "surface": "web" }),
    )
    .await;

    let commit = resources
        .common
        .repos
        .account_reset
        .reset_account(armed.id)
        .await
        .unwrap();
    assert!(
        matches!(commit, AccountResetCommit::Reset(_)),
        "the reset ran: {commit:?}"
    );
    let choice = resources
        .common
        .repos
        .product_updates
        .get(armed.id)
        .await
        .unwrap();
    assert!(
        choice.ask_pending(),
        "bug: the reset kept the choice, so Home does not ask the fresh account"
    );
    let stored = receipts(&resources, armed.id).await;
    assert_eq!(
        stored
            .iter()
            .map(|r| (
                r.email_frequency.as_str(),
                r.source.as_str(),
                r.surface.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("weekly", "in_app_ask", "web"),
            ("off", "account_reset", "server")
        ],
        "bug: the reset lost a receipt or did not end them on off"
    );
    assert_eq!(
        (
            stored[1].locale.as_deref(),
            stored[1].wording_version.as_deref()
        ),
        (None, None),
        "bug: a receipt no person gave names a language or a wording"
    );
    assert_eq!(
        stored[1].tenant_id, armed.tenant,
        "bug: the reset's receipt names another tenant"
    );
}

// ============================================================================
// The in-app notice a publish sends
// ============================================================================

#[cfg(feature = "client-notifications")]
mod in_app_notice {
    use super::{admin_routes, content, platform_token, publication, publish, reader};

    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use axum::http::StatusCode;
    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{IsoWeek, Tenant, TenantId};
    use pierre_database::backends::factory::DatabaseBackend;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_notifications::models::{
        Notification, NotificationCategory, UpsertNotificationPreferenceParams,
    };
    use pierre_notifications::{
        DispatchRequest, NotificationChannelSink, NotificationService, TenantId as CommTenantId,
    };
    use pierre_services::whats_new_notice::{NoticeAudience, NoticeReach};
    use serde_json::{json, Value};
    use uuid::Uuid;

    use crate::common::create_test_server_resources;

    /// Stands in for a linked chat every person has, recording what reached
    /// it. A What's New notice is for the app alone, so it must stay empty.
    #[derive(Default)]
    struct LinkedChat {
        sent: Mutex<Vec<Uuid>>,
    }

    #[async_trait]
    impl NotificationChannelSink for LinkedChat {
        async fn deliver(&self, request: &DispatchRequest) -> usize {
            self.sent.lock().unwrap().push(request.user_id);
            1
        }
    }

    /// The notification pipeline over the test database, with every person's
    /// linked chat as its sink.
    fn service_with_chat(resources: &ServerContext) -> (NotificationService, Arc<LinkedChat>) {
        let chat = Arc::new(LinkedChat::default());
        let service = match resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => NotificationService::from_sqlite(db.pool().clone()),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                NotificationService::from_postgres(db.pool().clone())
            }
        }
        .with_channel_sink(Arc::<LinkedChat>::clone(&chat));
        (service, chat)
    }

    /// Every notification `user_id` holds in `tenant`.
    async fn notifications(
        service: &NotificationService,
        user_id: Uuid,
        tenant: &str,
    ) -> Vec<Notification> {
        let tenant = TenantId::parse_str(tenant).unwrap();
        service
            .list_notifications(user_id, CommTenantId(tenant.as_uuid()), 20, 0, None, false)
            .await
            .unwrap()
            .0
    }

    /// A second tenant `owner` belongs to, beside their own.
    async fn second_tenant(resources: &ServerContext, owner: Uuid) -> String {
        let tenant_id = TenantId::generate();
        resources
            .common
            .repos
            .tenants
            .create(&Tenant {
                id: tenant_id,
                name: "second tenant".to_owned(),
                slug: format!("second-{tenant_id}"),
                domain: None,
                plan: "starter".to_owned(),
                owner_user_id: owner,
                created_at: Timestamp::now(),
                updated_at: Timestamp::now(),
            })
            .await
            .unwrap();
        tenant_id.to_string()
    }

    /// The notice reaches every person What's New is on for, once even when
    /// they belong to two tenants, in their own language and under the
    /// product updates category; skips the person it is off for and the one
    /// who switched product updates off; and never reaches a linked chat.
    #[tokio::test]
    async fn the_notice_reaches_who_it_is_on_for_once_and_never_a_linked_chat() {
        let resources = create_test_server_resources().await.unwrap();
        let armed = reader(&resources, "armed@notice.test", true).await;
        let dark = reader(&resources, "dark@notice.test", false).await;
        let muted = reader(&resources, "muted@notice.test", true).await;
        let twice = reader(&resources, "twice@notice.test", true).await;
        let other_tenant = second_tenant(&resources, twice.id).await;
        resources
            .common
            .repos
            .users
            .update_locale(twice.id, "en")
            .await
            .unwrap();
        let (service, chat) = service_with_chat(&resources);
        let muted_tenant = TenantId::parse_str(&muted.tenant).unwrap();
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: muted.id,
                tenant_id: CommTenantId(muted_tenant.as_uuid()),
                category: NotificationCategory::ProductUpdates.as_str().to_owned(),
                enabled: false,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: None,
            })
            .await
            .unwrap();

        let audience = NoticeAudience::resolve(&resources.common.repos)
            .await
            .unwrap();
        let would = audience.reach();
        assert_eq!(
            would.notified, 3,
            "bug: the armed people are not each counted once: {would:?}"
        );
        let week = IsoWeek::parse("2026-W49").unwrap();
        let reach = audience.notify(&service, week, &content("2026-W49")).await;
        assert_eq!(
            reach,
            NoticeReach {
                notified: 2,
                skipped: would.skipped + 1,
            },
            "bug: the muted person was told, or someone was counted twice"
        );
        assert!(
            chat.sent.lock().unwrap().is_empty(),
            "bug: a What's New notice reached a linked chat"
        );

        let told = notifications(&service, armed.id, &armed.tenant).await;
        assert_eq!(told.len(), 1, "bug: the armed person was not told once");
        assert_eq!(
            (told[0].category, told[0].notification_type.as_str()),
            (NotificationCategory::ProductUpdates, "whats_new_published"),
            "bug: the notice is not a product update"
        );
        let data = told[0].data.as_ref().expect("the notice carries its data");
        assert_eq!(
            (
                &data["screen"],
                &data["params"]["week"],
                &data["params"]["notice"]
            ),
            (
                &json!("whats_new"),
                &json!("49"),
                &json!("Semaine 2026-W49 notice")
            ),
            "bug: the notice does not open the page with the week and the French notice"
        );
        assert!(
            notifications(&service, dark.id, &dark.tenant)
                .await
                .is_empty(),
            "bug: a person What's New is off for was told"
        );
        assert!(
            notifications(&service, muted.id, &muted.tenant)
                .await
                .is_empty(),
            "bug: a person who switched product updates off was told"
        );

        let in_own = notifications(&service, twice.id, &twice.tenant).await;
        let in_other = notifications(&service, twice.id, &other_tenant).await;
        assert_eq!(
            in_own.len() + in_other.len(),
            1,
            "bug: a person in two tenants was told twice, or not at all"
        );
        let notice = in_own.iter().chain(&in_other).next().unwrap();
        assert_eq!(
            notice.data.as_ref().unwrap()["params"]["notice"],
            json!("Week 2026-W49 notice"),
            "bug: an English reader was not told in English"
        );
    }

    /// Through the admin route: a dry run counts who would be told and stores
    /// and sends nothing; the publish stores the post and tells them.
    #[tokio::test]
    async fn a_dry_run_counts_the_notice_and_the_publish_sends_it() {
        let resources = create_test_server_resources().await.unwrap();
        let router = admin_routes(&resources);
        let token = platform_token(&resources).await;
        let armed = reader(&resources, "armed@publish.test", true).await;
        reader(&resources, "dark@publish.test", false).await;
        let (service, _) = service_with_chat(&resources);
        let mut body = publication("2026-W49", true);
        body["notify_in_app"] = json!(true);

        let (status, dry) = publish(&router, &token, &body).await;
        assert_eq!(status, StatusCode::OK, "{dry}");
        assert_eq!(
            (&dry["post_id"], &dry["notified"]),
            (&Value::Null, &json!(1)),
            "bug: the dry run did not count the one armed person: {dry}"
        );
        assert!(
            dry["skipped"].as_u64().unwrap() >= 1,
            "bug: the dry run did not count the dark person as skipped: {dry}"
        );
        assert!(
            notifications(&service, armed.id, &armed.tenant)
                .await
                .is_empty(),
            "bug: a dry run sent the notice"
        );
        assert!(
            resources
                .common
                .repos
                .whats_new_posts
                .get_by_slug("2026-W49")
                .await
                .unwrap()
                .is_none(),
            "bug: a dry run stored the post"
        );

        body["dry_run"] = json!(false);
        let (status, published) = publish(&router, &token, &body).await;
        assert_eq!(status, StatusCode::OK, "{published}");
        assert_eq!(
            (&published["notified"], &published["skipped"]),
            (&dry["notified"], &dry["skipped"]),
            "bug: the publish reached other people than its dry run counted: {published}"
        );
        assert!(
            published["post_id"].is_string(),
            "bug: the publish names no post: {published}"
        );
        let told = notifications(&service, armed.id, &armed.tenant).await;
        assert_eq!(
            told.len(),
            1,
            "bug: the publish did not tell the armed person once"
        );
    }
}

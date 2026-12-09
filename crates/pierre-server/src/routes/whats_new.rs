// ABOUTME: What's New routes: a person's email choice and the posts in their language, and the admin publish (carnet#2015, carnet#2016)
// ABOUTME: Dark behind FeatureKey::WhatsNew: every user route but the choice's read answers 404 while the flag is off for the caller

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What's New.
//!
//! User routes (a session, no admin gate):
//!
//! - `GET /api/me/product-updates` — `{ "enabled", "email_frequency",
//!   "ask_pending", "email" }`: whether What's New is on for the caller, how
//!   often they want it by email, whether Home should ask, and the address it
//!   would be sent to. With the flag off it still answers, `enabled: false`
//!   and `ask_pending: false`, so a client can hide everything from one read.
//! - `PUT /api/me/product-updates` with `{ "email_frequency":
//!   "off|launches|weekly", "source": "settings|in_app_ask", "surface":
//!   "web|ios" }` — store the choice and its consent receipt; an answer from
//!   the ask also stops Home asking. Answers the `GET` shape.
//! - `POST /api/me/product-updates/ask/dismiss` with `{ "surface":
//!   "web|ios" }` — "not now" to the ask. Answers the `GET` shape.
//! - `GET /api/whats-new?cursor=&limit=` — the posts, newest first, each in
//!   the caller's language (English when the post leaves theirs out), with
//!   the coach-only entries kept for people who coach. `next_cursor` is `null`
//!   on the last page.
//!
//! Admin routes (admin token with `ManageConfiguration`, not scoped to one
//! tenant, since a post reaches every tenant):
//!
//! - `POST /admin/whats-new/posts` with `{ "kind", "slug", "week", "content",
//!   "notify_in_app", "send_email", "dry_run" }` — validate and store a post;
//!   a slug already taken answers 409. With `notify_in_app`, every active
//!   person What's New is on for is told once, in the app alone
//!   (`pierre_services::whats_new_notice`). With `send_email`, the post is
//!   rendered in French and in English and sent as one Resend broadcast per
//!   segment its kind reaches (`pierre_services::whats_new_email`); missing
//!   email configuration answers 400 naming it, before anything is stored.
//!   Answers `{ "post_id", "notified", "skipped", "email" }`, `email` being
//!   `{ "broadcasts": [{ "segment", "id" }] }` or `null` without
//!   `send_email`. `dry_run` stores and sends nothing, names no post (and no
//!   broadcast id), and counts who the notice would reach.
//! - `GET /admin/whats-new/posts?cursor=&limit=` — every post, newest first.
//! - `POST /admin/whats-new/contacts/sync` — bring every Resend contact in
//!   line with its person's choice; answers `{ "subscribed", "removed",
//!   "not_held", "failed" }`.
//!
//! And Resend's webhook, `POST /webhooks/resend` (`resend_webhook`): an
//! unsubscribe through an email's link turns that person's email off.
//!
//! Every user route but the choice's read answers 404 while
//! `FeatureKey::WhatsNew` is off for the caller. The admin routes and the
//! webhook are not gated by it: a publish's in-app notice reaches only the
//! people the flag is on for, and an unsubscribe is honoured whatever the flag
//! says.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::middleware;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_core::admin::models::{AdminPermission, ValidatedAdminToken};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::{
    validate_whats_new_slug, IsoWeek, ProductUpdateConsentSource, ProductUpdateEmailFrequency,
    ProductUpdatePreferences, ProductUpdateSurface, TenantId, User, WhatsNewBroadcast,
    WhatsNewContent, WhatsNewEntry, WhatsNewPost, WhatsNewPostKind,
};
use pierre_core::pagination::{Cursor, CursorPage};
use pierre_database::repositories::NewWhatsNewPost;
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_routes_admin::auth::middleware::admin_auth_middleware;
use pierre_routes_admin::auth::service::AdminAuthService;
use pierre_runtime_context::{require_tenant, resolve_tenant, TenantMode};
use pierre_services::product_update_contacts::{sync_contact, ContactSync, ProductUpdateContacts};
use pierre_services::whats_new_email::{OutgoingPost, PlannedBroadcast, WhatsNewMailer};
use pierre_services::whats_new_notice::{NoticeAudience, NoticeReach};
use pierre_tool_runtime::tool_access::is_human_coach;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::resend_webhook;

/// Posts a page holds when the caller names no `limit`.
const DEFAULT_POSTS_PER_PAGE: usize = 10;
/// Most posts one page may hold.
const MAX_POSTS_PER_PAGE: usize = 50;

/// The What's New routes.
#[derive(Debug)]
pub struct WhatsNewRoutes;

impl WhatsNewRoutes {
    /// The user routes: a valid session, no admin gate.
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        Router::new()
            .route(
                "/api/me/product-updates",
                get(get_product_updates).put(put_product_updates),
            )
            .route("/api/me/product-updates/ask/dismiss", post(dismiss_ask))
            .route("/api/whats-new", get(list_posts))
            .route("/webhooks/resend", post(resend_webhook::receive))
            .with_state(resources)
    }

    /// The admin routes, behind the admin-token middleware.
    pub fn admin_routes(resources: Arc<ServerContext>, auth_service: AdminAuthService) -> Router {
        Router::new()
            .route(
                "/admin/whats-new/posts",
                post(publish_post).get(list_posts_admin),
            )
            .route("/admin/whats-new/contacts/sync", post(sync_contacts))
            .with_state(resources)
            .layer(middleware::from_fn_with_state(
                auth_service,
                admin_auth_middleware,
            ))
    }
}

/// Body of `GET /api/me/product-updates`, and the answer to every write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ProductUpdatesBody {
    /// Whether What's New is on for the caller (`FeatureKey::WhatsNew`).
    enabled: bool,
    /// How often they want What's New by email.
    email_frequency: ProductUpdateEmailFrequency,
    /// Whether Home should ask: enabled, never answered, and the email off.
    ask_pending: bool,
    /// The address an email would go to: the account's own.
    email: String,
}

impl ProductUpdatesBody {
    fn new(enabled: bool, preferences: ProductUpdatePreferences, user: &User) -> Self {
        Self {
            enabled,
            email_frequency: preferences.email_frequency,
            ask_pending: enabled && preferences.ask_pending(),
            email: user.email.clone(),
        }
    }
}

/// Where a person answered, as a client names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClientSurface {
    /// The web app.
    Web,
    /// The iPhone app.
    Ios,
}

impl From<ClientSurface> for ProductUpdateSurface {
    fn from(surface: ClientSurface) -> Self {
        match surface {
            ClientSurface::Web => Self::Web,
            ClientSurface::Ios => Self::Ios,
        }
    }
}

/// How a person changed their choice, as a client names it: the two places
/// a signed-in person can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClientSource {
    /// The choice in Settings.
    Settings,
    /// The ask on Home.
    InAppAsk,
}

impl From<ClientSource> for ProductUpdateConsentSource {
    fn from(source: ClientSource) -> Self {
        match source {
            ClientSource::Settings => Self::Settings,
            ClientSource::InAppAsk => Self::InAppAsk,
        }
    }
}

/// Body of `PUT /api/me/product-updates`.
#[derive(Debug, Deserialize)]
struct ProductUpdatesUpdate {
    /// The frequency chosen.
    email_frequency: ProductUpdateEmailFrequency,
    /// Where it was chosen.
    source: ClientSource,
    /// On which app.
    surface: ClientSurface,
}

/// Body of `POST /api/me/product-updates/ask/dismiss`.
#[derive(Debug, Deserialize)]
struct DismissAsk {
    /// On which app the ask was set aside.
    surface: ClientSurface,
}

/// `?cursor=&limit=` on both post lists.
#[derive(Debug, Deserialize)]
struct PageQuery {
    /// The `next_cursor` of the previous page.
    cursor: Option<String>,
    /// Posts per page, 1 to 50; 10 when absent.
    limit: Option<usize>,
}

impl PageQuery {
    fn cursor(&self) -> Option<Cursor> {
        self.cursor
            .as_ref()
            .filter(|cursor| !cursor.is_empty())
            .map(|cursor| Cursor::from_string(cursor.clone()))
    }

    fn limit(&self) -> usize {
        self.limit
            .unwrap_or(DEFAULT_POSTS_PER_PAGE)
            .clamp(1, MAX_POSTS_PER_PAGE)
    }
}

/// One post as `GET /api/whats-new` serves it: in one language, holding the
/// entries its reader is meant to read.
#[derive(Debug, Serialize)]
struct ReaderPost {
    id: Uuid,
    slug: String,
    kind: WhatsNewPostKind,
    week: String,
    published_at: String,
    /// The language the post is served in.
    locale: &'static str,
    intro: String,
    signoff: String,
    entries: Vec<WhatsNewEntry>,
}

/// Body of `GET /api/whats-new`.
#[derive(Debug, Serialize)]
struct ReaderPage {
    posts: Vec<ReaderPost>,
    next_cursor: Option<String>,
}

/// The account behind a session.
async fn account(resources: &ServerContext, user_id: Uuid) -> AppResult<User> {
    resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await?
        .ok_or_else(|| AppError::auth_invalid("user no longer exists"))
}

/// Whether What's New is on for `user_id` acting in `tenant`. A caller tied
/// to no tenant reads the flag's default, which is off.
async fn whats_new_enabled(
    resources: &ServerContext,
    tenant: Option<TenantId>,
    user_id: Uuid,
) -> AppResult<bool> {
    let Some(tenant) = tenant else {
        return Ok(FeatureKey::WhatsNew.default_enabled());
    };
    let flags = resources
        .common
        .repos
        .feature_flags
        .resolve_for_user(tenant.as_uuid(), user_id)
        .await?;
    Ok(flags.get(&FeatureKey::WhatsNew).copied().unwrap_or(false))
}

/// The caller's tenant when What's New is on for them; 404 otherwise, so a
/// route of a dark feature does not exist for who it is dark to.
async fn require_whats_new(
    resources: &Arc<ServerContext>,
    auth: &AuthenticatedUser,
) -> AppResult<TenantId> {
    let tenant = require_tenant(resources, auth).await?;
    if whats_new_enabled(resources, Some(tenant), auth.user_id).await? {
        Ok(tenant)
    } else {
        Err(AppError::not_found("What's New"))
    }
}

/// `GET /api/me/product-updates`.
async fn get_product_updates(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<ProductUpdatesBody>> {
    let tenant = resolve_tenant(&resources, &auth, TenantMode::Optional).await?;
    let enabled = whats_new_enabled(&resources, tenant, auth.user_id).await?;
    let user = account(&resources, auth.user_id).await?;
    let preferences = resources
        .common
        .repos
        .product_updates
        .get(auth.user_id)
        .await?;
    Ok(Json(ProductUpdatesBody::new(enabled, preferences, &user)))
}

/// `PUT /api/me/product-updates`.
async fn put_product_updates(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(update): Json<ProductUpdatesUpdate>,
) -> AppResult<Json<ProductUpdatesBody>> {
    let tenant = require_whats_new(&resources, &auth).await?;
    let user = account(&resources, auth.user_id).await?;
    let stored = resources
        .common
        .repos
        .product_updates
        .set(
            auth.user_id,
            tenant,
            update.email_frequency,
            update.source.into(),
            update.surface.into(),
            &user.locale,
        )
        .await?;
    sync_contact(
        &resources.common.config,
        &resources.common.repos,
        auth.user_id,
    )
    .await;
    Ok(Json(ProductUpdatesBody::new(true, stored, &user)))
}

/// `POST /api/me/product-updates/ask/dismiss`.
async fn dismiss_ask(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(body): Json<DismissAsk>,
) -> AppResult<Json<ProductUpdatesBody>> {
    let tenant = require_whats_new(&resources, &auth).await?;
    let user = account(&resources, auth.user_id).await?;
    let stored = resources
        .common
        .repos
        .product_updates
        .dismiss_ask(auth.user_id, tenant, body.surface.into(), &user.locale)
        .await?;
    sync_contact(
        &resources.common.config,
        &resources.common.repos,
        auth.user_id,
    )
    .await;
    Ok(Json(ProductUpdatesBody::new(true, stored, &user)))
}

/// `GET /api/whats-new`.
async fn list_posts(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Query(query): Query<PageQuery>,
) -> AppResult<Json<ReaderPage>> {
    require_whats_new(&resources, &auth).await?;
    let user = account(&resources, auth.user_id).await?;
    let page = resources
        .common
        .repos
        .whats_new_posts
        .list(query.cursor().as_ref(), query.limit())
        .await?;
    let coaches = is_human_coach(&resources.common.repos, auth.user_id).await;
    Ok(Json(ReaderPage {
        posts: page
            .items
            .iter()
            .filter_map(|post| reader_post(post, &user.locale, coaches))
            .collect(),
        next_cursor: page.next_cursor.map(|cursor| cursor.as_str().to_owned()),
    }))
}

/// `post` as one reader reads it: in `locale` (English when the post leaves
/// it out), without the coach-only entries unless the reader `coaches`.
/// `None` when nothing in it is for them.
fn reader_post(post: &WhatsNewPost, locale: &str, coaches: bool) -> Option<ReaderPost> {
    let (served, content) = post.content.for_locale(locale);
    let entries: Vec<WhatsNewEntry> = content
        .entries
        .iter()
        .filter(|entry| coaches || !entry.coach_only())
        .cloned()
        .collect();
    if entries.is_empty() {
        return None;
    }
    Some(ReaderPost {
        id: post.id,
        slug: post.slug.clone(),
        kind: post.kind,
        week: post.week.to_string(),
        published_at: post.published_at.to_rfc3339(),
        locale: served,
        intro: content.intro.clone(),
        signoff: content.signoff.clone(),
        entries,
    })
}

/// Body of `POST /admin/whats-new/posts`.
#[derive(Debug, Deserialize)]
struct PublishRequest {
    /// The week's digest or a launch.
    kind: WhatsNewPostKind,
    /// Its unique slug (`2026-W49`, `2026-12-06-launch-routines`).
    slug: String,
    /// The ISO week it belongs to (`2026-W49`).
    week: String,
    /// Its words in every language it is written in.
    content: WhatsNewContent,
    /// Tell every person What's New is on for, in the app.
    #[serde(default)]
    notify_in_app: bool,
    /// Send the email.
    #[serde(default)]
    send_email: bool,
    /// Check and count, and store nothing.
    #[serde(default)]
    dry_run: bool,
}

/// Body of the answer to `POST /admin/whats-new/posts`.
#[derive(Debug, Serialize)]
struct PublishOutcome {
    /// The stored post; `null` on a dry run.
    post_id: Option<Uuid>,
    /// People told in the app (on a dry run, who would be); 0 without
    /// `notify_in_app`.
    notified: usize,
    /// Active people not told: What's New is off for them, their own
    /// notification settings held the notice back, or its send failed; 0
    /// without `notify_in_app`.
    skipped: usize,
    /// The email broadcasts, one per segment; `null` without `send_email`.
    email: Option<EmailOutcome>,
}

impl PublishOutcome {
    const fn new(post_id: Option<Uuid>, reach: NoticeReach, email: Option<EmailOutcome>) -> Self {
        Self {
            post_id,
            notified: reach.notified,
            skipped: reach.skipped,
            email,
        }
    }
}

/// What a publish's email did: `{ "broadcasts": [{ "segment", "id" }] }`.
#[derive(Debug, Serialize)]
struct EmailOutcome {
    /// One per segment, in the order they were created.
    broadcasts: Vec<BroadcastRow>,
}

/// One broadcast: the segment and Resend's id, `null` on a dry run.
#[derive(Debug, Serialize)]
struct BroadcastRow {
    segment: String,
    id: Option<String>,
}

impl EmailOutcome {
    /// The broadcasts a dry run would create.
    fn planned(plan: &[PlannedBroadcast]) -> Self {
        Self {
            broadcasts: plan
                .iter()
                .map(|planned| BroadcastRow {
                    segment: planned.segment.clone(),
                    id: None,
                })
                .collect(),
        }
    }

    /// The broadcasts a publish created.
    fn sent(sent: &[WhatsNewBroadcast]) -> Self {
        Self {
            broadcasts: sent
                .iter()
                .map(|broadcast| BroadcastRow {
                    segment: broadcast.segment.clone(),
                    id: Some(broadcast.id.clone()),
                })
                .collect(),
        }
    }
}

/// Body of `GET /admin/whats-new/posts`.
#[derive(Debug, Serialize)]
struct AdminPage {
    posts: Vec<AdminPost>,
    next_cursor: Option<String>,
}

/// One post as the admin list shows it: whole, in every language.
#[derive(Debug, Serialize)]
struct AdminPost {
    id: Uuid,
    slug: String,
    kind: WhatsNewPostKind,
    week: String,
    content: WhatsNewContent,
    published_at: String,
    published_by: Option<Uuid>,
    /// The email broadcasts its publish created.
    email_broadcasts: Vec<WhatsNewBroadcast>,
}

impl From<WhatsNewPost> for AdminPost {
    fn from(post: WhatsNewPost) -> Self {
        Self {
            id: post.id,
            slug: post.slug,
            kind: post.kind,
            week: post.week.to_string(),
            content: post.content,
            published_at: post.published_at.to_rfc3339(),
            published_by: post.published_by,
            email_broadcasts: post.email_broadcasts,
        }
    }
}

/// Refuse an admin token that may not touch what a post reaches: without
/// `ManageConfiguration`, or scoped to one tenant while a post reaches every
/// tenant's people.
fn require_publisher(admin_token: &ValidatedAdminToken) -> AppResult<()> {
    admin_token.require_permission(&AdminPermission::ManageConfiguration)?;
    if admin_token.tenant_id.is_some() && !admin_token.is_super_admin {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "What's New reaches every tenant: a token scoped to one tenant cannot manage it",
        ));
    }
    Ok(())
}

/// `POST /admin/whats-new/posts`.
async fn publish_post(
    State(resources): State<Arc<ServerContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Json(request): Json<PublishRequest>,
) -> AppResult<Json<PublishOutcome>> {
    require_publisher(&admin_token)?;
    validate_whats_new_slug(&request.slug)?;
    let week = IsoWeek::parse(&request.week)?;
    request.content.validate()?;
    if request.notify_in_app && !notices_available(&resources) {
        return Err(AppError::invalid_input(
            "notify_in_app: this server runs no notification service",
        ));
    }
    let posts = &resources.common.repos.whats_new_posts;
    if posts.get_by_slug(&request.slug).await?.is_some() {
        return Err(AppError::already_exists(format!(
            "What's New post {}",
            request.slug
        )));
    }
    // Rendered and addressed before the post is stored: missing email
    // configuration, or a segment, refuses the publish with nothing stored.
    let email = if request.send_email {
        let mailer = WhatsNewMailer::from_config(&resources.common.config)?;
        let plan = mailer.plan(
            &resources.mcp.messaging_strings_registry,
            &OutgoingPost {
                slug: &request.slug,
                kind: request.kind,
                week,
                content: &request.content,
                published_at: Timestamp::now(),
            },
        )?;
        Some((mailer, plan))
    } else {
        None
    };
    // Resolved before the post is stored: a failed read refuses the publish
    // rather than storing a post nobody is told about.
    let audience = if request.notify_in_app {
        Some(NoticeAudience::resolve(&resources.common.repos).await?)
    } else {
        None
    };
    if request.dry_run {
        let would = audience
            .as_ref()
            .map_or_else(NoticeReach::default, NoticeAudience::reach);
        let planned = email.as_ref().map(|(_, plan)| EmailOutcome::planned(plan));
        return Ok(Json(PublishOutcome::new(None, would, planned)));
    }
    let stored = posts
        .insert(&NewWhatsNewPost {
            slug: &request.slug,
            kind: request.kind,
            week,
            content: &request.content,
            published_by: admin_token.operator_user_id,
        })
        .await?;
    let reach = match audience {
        Some(audience) => send_notice(&resources, &audience, week, &request.content).await,
        None => NoticeReach::default(),
    };
    let sent = match email {
        Some((mailer, plan)) => {
            Some(send_email(&resources, stored.id, &request.slug, &mailer, &plan).await?)
        }
        None => None,
    };
    Ok(Json(PublishOutcome::new(Some(stored.id), reach, sent)))
}

/// Create every planned broadcast and record them on the stored post.
///
/// # Errors
/// An external-service error when Resend refuses one: the post is stored
/// and told in the app, the broadcasts created before the refusal are
/// recorded, and the error names the segment refused.
async fn send_email(
    resources: &ServerContext,
    post_id: Uuid,
    slug: &str,
    mailer: &WhatsNewMailer,
    plan: &[PlannedBroadcast],
) -> AppResult<EmailOutcome> {
    let posts = &resources.common.repos.whats_new_posts;
    match mailer.send(slug, plan).await {
        Ok(sent) => {
            posts.record_email_broadcasts(post_id, &sent).await?;
            Ok(EmailOutcome::sent(&sent))
        }
        Err(failure) => {
            if let Err(e) = posts
                .record_email_broadcasts(post_id, &failure.created)
                .await
            {
                warn!(post_id = %post_id, error = %e, "What's New broadcasts created but not recorded on their post");
            }
            Err(AppError::external_service(
                "Resend",
                format!(
                    "post {post_id} is stored; its {} broadcast was refused after {} were sent: {}",
                    failure.segment,
                    failure.created.len(),
                    failure.error
                ),
            ))
        }
    }
}

/// Whether this server can send the in-app notice.
#[cfg(feature = "client-notifications")]
fn notices_available(resources: &ServerContext) -> bool {
    resources.common.notification_service.is_some()
}

/// Without push notifications compiled in there is no notice to send.
#[cfg(not(feature = "client-notifications"))]
const fn notices_available(_resources: &ServerContext) -> bool {
    false
}

/// Send `audience` the notice through the server's notification service,
/// which [`notices_available`] checked before the post was stored.
#[cfg(feature = "client-notifications")]
async fn send_notice(
    resources: &ServerContext,
    audience: &NoticeAudience,
    week: IsoWeek,
    content: &WhatsNewContent,
) -> NoticeReach {
    let Some(service) = resources.common.notification_service.as_deref() else {
        return audience_unreached(audience);
    };
    audience.notify(service, week, content).await
}

/// Without push notifications compiled in, [`notices_available`] refused the
/// notice before the post was stored.
#[cfg(not(feature = "client-notifications"))]
async fn send_notice(
    _resources: &ServerContext,
    audience: &NoticeAudience,
    _week: IsoWeek,
    _content: &WhatsNewContent,
) -> NoticeReach {
    audience_unreached(audience)
}

/// Everyone counted as skipped: no notification service took the notice.
fn audience_unreached(audience: &NoticeAudience) -> NoticeReach {
    let would = audience.reach();
    NoticeReach {
        notified: 0,
        skipped: would.notified + would.skipped,
    }
}

/// How many contacts per page the repair reads.
const REPAIR_PAGE: i64 = 200;

/// Body of the answer to `POST /admin/whats-new/contacts/sync`.
#[derive(Debug, Default, Serialize)]
struct ContactRepair {
    /// Contacts now subscribed in their segment.
    subscribed: usize,
    /// Contacts deleted, since their person's email is off.
    removed: usize,
    /// People Resend holds no contact of, or whose account is gone.
    not_held: usize,
    /// Syncs Resend refused; each is logged with its user id.
    failed: usize,
}

/// `POST /admin/whats-new/contacts/sync`: bring every contact in line with
/// its person's choice. Every person who chose an email is synced, and every
/// person whose email is off after they chose one, whose contact Resend may
/// still hold.
///
/// # Errors
/// 403 for a token that may not manage What's New; 400 when this server
/// sends no What's New email; a database error when a page cannot be read.
async fn sync_contacts(
    State(resources): State<Arc<ServerContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
) -> AppResult<Json<ContactRepair>> {
    require_publisher(&admin_token)?;
    let contacts = ProductUpdateContacts::from_config(&resources.common.config)
        .filter(|_| {
            resources
                .common
                .config
                .product_updates_email
                .weekly_topic
                .is_some()
        })
        .ok_or_else(|| {
            AppError::invalid_input(
                "What's New email is not configured on this server; missing RESEND_API_KEY, RESEND_PRODUCT_UPDATES_SEGMENTS or RESEND_PRODUCT_UPDATES_WEEKLY_TOPIC",
            )
        })?;
    let repos = &resources.common.repos;
    let mut repair = ContactRepair::default();
    for opted_in in [true, false] {
        let mut after = None;
        loop {
            let page = if opted_in {
                repos
                    .product_updates
                    .list_opted_in(after, REPAIR_PAGE)
                    .await?
            } else {
                repos
                    .product_updates
                    .list_opted_out_once_in(after, REPAIR_PAGE)
                    .await?
            };
            let Some(last) = page.last().copied() else {
                break;
            };
            for user_id in page {
                match contacts.sync(repos, user_id).await {
                    Ok(ContactSync::Subscribed { .. }) => repair.subscribed += 1,
                    Ok(ContactSync::Removed) => repair.removed += 1,
                    Ok(ContactSync::NotHeld | ContactSync::NoAccount) => repair.not_held += 1,
                    Err(e) => {
                        warn!(user_id = %user_id, error = %e, "What's New contact repair: sync failed");
                        repair.failed += 1;
                    }
                }
            }
            after = Some(last);
        }
    }
    Ok(Json(repair))
}

/// `GET /admin/whats-new/posts`.
async fn list_posts_admin(
    State(resources): State<Arc<ServerContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Query(query): Query<PageQuery>,
) -> AppResult<Json<AdminPage>> {
    require_publisher(&admin_token)?;
    let page: CursorPage<WhatsNewPost> = resources
        .common
        .repos
        .whats_new_posts
        .list(query.cursor().as_ref(), query.limit())
        .await?;
    Ok(Json(AdminPage {
        posts: page.items.into_iter().map(AdminPost::from).collect(),
        next_cursor: page.next_cursor.map(|cursor| cursor.as_str().to_owned()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::Timestamp;
    use pierre_core::admin::models::AdminPermissions;
    use pierre_core::models::{
        WhatsNewAudience, WhatsNewLocaleContent, WhatsNewSurface, WhatsNewWeight,
    };

    fn entry(id: &str, audience: WhatsNewAudience) -> WhatsNewEntry {
        WhatsNewEntry {
            id: id.to_owned(),
            audience: vec![audience],
            surface: vec![WhatsNewSurface::Everywhere],
            weight: WhatsNewWeight::Normal,
            title: id.to_owned(),
            body: id.to_owned(),
            cta: None,
        }
    }

    fn post(fr: Vec<WhatsNewEntry>, en: Vec<WhatsNewEntry>) -> WhatsNewPost {
        let locale = |intro: &str, entries| WhatsNewLocaleContent {
            subject: "s".to_owned(),
            preview: "p".to_owned(),
            notice: "n".to_owned(),
            intro: intro.to_owned(),
            signoff: "Phil et JF".to_owned(),
            entries,
        };
        let now = Timestamp::now();
        WhatsNewPost {
            id: Uuid::new_v4(),
            slug: "2026-W49".to_owned(),
            kind: WhatsNewPostKind::Weekly,
            week: IsoWeek::parse("2026-W49").expect("a well-formed week"),
            content: WhatsNewContent {
                fr: locale("Cette semaine", fr),
                en: locale("This week", en),
                es: None,
                de: None,
                pt: None,
            },
            published_at: now,
            published_by: None,
            created_at: now,
            email_broadcasts: Vec::new(),
        }
    }

    #[test]
    fn a_reader_who_does_not_coach_never_sees_a_coach_only_entry() {
        let both = post(
            vec![
                entry("pour-tous", WhatsNewAudience::Athlete),
                entry("entraineurs", WhatsNewAudience::Coach),
            ],
            vec![entry("for-all", WhatsNewAudience::Athlete)],
        );
        let athlete = reader_post(&both, "fr", false).expect("an athlete entry to read");
        let ids: Vec<&str> = athlete.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            ["pour-tous"],
            "bug: a reader who does not coach got a coach-only entry"
        );
        assert_eq!(
            (athlete.locale, athlete.intro.as_str()),
            ("fr", "Cette semaine"),
            "bug: a French reader was not served French"
        );
        let coach = reader_post(&both, "fr", true).expect("entries to read");
        assert_eq!(
            coach.entries.len(),
            2,
            "bug: a coach did not get the coach-only entry"
        );
    }

    #[test]
    fn a_post_holding_nothing_for_its_reader_is_left_out_and_others_fall_back_to_english() {
        let coaches_only = post(
            vec![entry("entraineurs", WhatsNewAudience::Coach)],
            vec![entry("coaches", WhatsNewAudience::Coach)],
        );
        assert!(
            reader_post(&coaches_only, "fr", false).is_none(),
            "bug: an empty post was served to a reader who does not coach"
        );
        let german = reader_post(&coaches_only, "de", true).expect("entries to read");
        assert_eq!(
            german.locale, "en",
            "bug: a language the post leaves out is not read in English"
        );
    }

    #[test]
    fn a_page_asks_ten_posts_by_default_and_never_more_than_fifty() {
        let page = |limit| PageQuery {
            cursor: None,
            limit,
        };
        assert_eq!(
            page(None).limit(),
            DEFAULT_POSTS_PER_PAGE,
            "bug: the default page size moved"
        );
        assert_eq!(
            page(Some(0)).limit(),
            1,
            "bug: a zero limit asked for nothing"
        );
        assert_eq!(page(Some(50)).limit(), 50, "bug: the largest page was cut");
        assert_eq!(
            page(Some(51)).limit(),
            50,
            "bug: a page past the bound was served"
        );
        let blank = PageQuery {
            cursor: Some(String::new()),
            limit: None,
        };
        assert!(
            blank.cursor().is_none(),
            "bug: an empty cursor was read as one"
        );
    }

    #[test]
    fn a_tenant_scoped_token_cannot_publish_to_every_tenant() {
        let token = |tenant_id: Option<&str>, is_super_admin| ValidatedAdminToken {
            token_id: "t".to_owned(),
            service_name: "whats-new".to_owned(),
            permissions: AdminPermissions::new(vec![AdminPermission::ManageConfiguration]),
            is_super_admin,
            tenant_id: tenant_id.map(str::to_owned),
            operator_user_id: None,
            user_info: None,
        };
        assert!(
            require_publisher(&token(None, false)).is_ok(),
            "bug: a global token with the permission is refused"
        );
        assert!(
            require_publisher(&token(Some("tenant"), false)).is_err(),
            "bug: a token scoped to one tenant may publish to all"
        );
        assert!(
            require_publisher(&token(Some("tenant"), true)).is_ok(),
            "bug: a super admin is refused"
        );
    }
}

// ABOUTME: The coach's first post once an athlete's data lands, and the history walk a connection starts — the production FirstSyncHook
// ABOUTME: Claims the post once per athlete, picks where it lands, runs it as a platform post, reports it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach speaks first (carnet#831).
//!
//! Once a provider connect lands the athlete's data, the coach posts about it
//! without waiting to be asked: a verified pipeline turn ([`PlatformPost`])
//! answering the catalogue's first-sync instruction, which names the provider
//! the data came from.
//!
//! ## Once per athlete
//!
//! Every connect reports its landing — a second provider, a reconnect, a
//! backfill finishing on two replicas — so the post is claimed in the
//! `platform_post_claims` ledger before any model call, and only the trigger
//! that takes the claim posts. A trigger that ends up posting nothing releases
//! it, so the next landing tries again; one that posted marks it posted.
//!
//! ## Stopped mid-post
//!
//! The post is a pipeline turn or two, run on the server's in-flight turn
//! tracker, so a SIGTERM drain awaits it and a panic in it is logged. A turn
//! can still outlast the drain's few seconds, and the instance then dies
//! holding a claim it never released nor marked. Such a claim is retaken by
//! the next landing once `POST_CLAIM_LEASE` has passed, so the athlete still
//! gets the post (carnet#911).
//!
//! ## Where it lands
//!
//! Both destinations [`crate::services::post_delivery`] decides before any
//! turn runs: the athlete's own in-app thread, and the messaging DM a
//! routine's post would take ([`Destination`]): none when their notification
//! door is the app, else the DM they last wrote from when its channel may
//! still be written to unprompted. Each is its own turn, laid out for its
//! surface and stored in its own conversation, so a reply in either thread
//! reads the post as history.
//!
//! ## Strava and Wahoo
//!
//! A provider the health sync does not backfill has landed nothing at connect.
//! Its activity list is read once, through exactly the backend just connected
//! ([`read_exact_backend`], which writes the read through to the cache the
//! post's turn then answers from), and the post follows only when that read
//! lands activities. A grant connected beside a session is read itself, never
//! the session the athlete's reads serve first (carnet#1494).
//!
//! ## The history Home needs
//!
//! What a connect reads at once is recent ([`CONNECT_RECENT_DAYS`]). Home's
//! training status needs one chronic window plus its warm-up — 114 days at
//! the defaults — and never reaches a provider itself, so the recent read
//! alone would leave a new athlete's panel empty while the chat answers from
//! their last month (carnet#1043). Every connect therefore asks for that depth
//! ([`request_status_depth`]) once its recent data is in and the post is
//! done, on every provider alike: the capture rail pages each connection
//! back to the status's warm-up floor, deduplicated per provider and bounded
//! by the rail's own limits.
//!
//! ## The whole history
//!
//! The status's depth is not the athlete's history. A connection landing
//! ([`FirstSyncHook::connected`]) and its first data landing
//! ([`FirstSyncHook::data_landed`]) each start the provider's history walk
//! (`start_history_walk`), which copies every year the connection reaches
//! into the store, the session first (carnet#1482). Either ask is idempotent
//! with a walk already owed, running or done, so the two together start one
//! walk. An on-demand provider's first read asks none: its callback reported
//! the connection already.

use std::fmt;
use std::future::Future;
#[cfg(not(feature = "tools-data"))]
use std::future::{ready, Ready};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::{ReplyAdmission, StoredAs, ToolOffer};
use pierre_contremaitre::messaging_strings::KEY_PLATFORM_POST_FIRST_SYNC_PROMPT;
use pierre_core::models::{PostPurpose, TenantId};
use pierre_providers::backend_resolver;
use pierre_providers::core::ActivityQueryParams;
use pierre_providers::registry::global_registry;
use pierre_routes_auth::{FirstSyncHook, CONNECT_RECENT_DAYS};
use pierre_services::provider_refresh::token_tenant;
#[cfg(feature = "tools-data")]
use pierre_tool_runtime::activity_backfill::history_walk::start_history_walk;
use pierre_tool_runtime::activity_fetch::read_exact_backend;
use pierre_tool_runtime::runtime::{ToolRuntime, WalkTrigger};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::{config_adapter_resolver, AdapterResolver};
use crate::services::lead_offer::offer_when_due;
use crate::services::platform_post::{PlatformPost, PostAccess, PostSurface};
use crate::services::post_delivery::{
    post_in_app, post_to_dm, Destination, LandedPush, PostAthlete, PostEnd, PostIntent,
    POST_CLAIM_LEASE,
};
use crate::services::training_status::request_status_depth;

/// How many activities the first read of an on-demand provider asks for —
/// one provider page, enough to tell whether anything landed and to warm the
/// cache the post's turn answers from.
const FIRST_READ_LIMIT: usize = 50;

/// The production [`FirstSyncHook`]: has the coach speak first once an
/// athlete's data lands.
///
/// Cloned into the tracked task each report runs on: a weak handle and two
/// `Arc`s.
#[derive(Clone)]
pub struct FirstSyncPoster {
    /// Weak handle to the composition root — repositories, strings and the
    /// tool runtime the first read of an on-demand provider runs on. Weak for
    /// the reason [`crate::services::platform_post::PipelinePlatformPost`]
    /// gives: the context owns the slot this poster is installed into.
    ctx: Weak<ServerContext>,
    /// Runs each post through the chat pipeline.
    post: Arc<dyn PlatformPost>,
    /// Resolves a DM's channel to its adapter and config.
    resolver: Arc<dyn AdapterResolver>,
}

impl fmt::Debug for FirstSyncPoster {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FirstSyncPoster")
            .field("ctx", &self.ctx)
            .finish_non_exhaustive()
    }
}

impl FirstSyncPoster {
    /// A poster over the composition root, posting through `post` and
    /// delivering DM copies through the adapters `resolver` builds.
    #[must_use]
    pub fn new(
        ctx: Weak<ServerContext>,
        post: Arc<dyn PlatformPost>,
        resolver: Arc<dyn AdapterResolver>,
    ) -> Self {
        Self {
            ctx,
            post,
            resolver,
        }
    }

    /// Post the coach's first message to the athlete about `provider`'s data,
    /// once per athlete, then offer the agent for the sport that data shows
    /// as their lead when that is due ([`offer_when_due`]).
    async fn post_first_sync(&self, user_id: Uuid, tenant_id: TenantId, provider: &str) {
        let Some(resources) = self.ctx.upgrade() else {
            return;
        };
        self.post_once(&resources, user_id, tenant_id, provider)
            .await;
        Box::pin(offer_when_due(
            &resources,
            self.resolver.as_ref(),
            PostAthlete { user_id, tenant_id },
            Timestamp::now(),
        ))
        .await;
    }

    /// The first post itself, unless it was already made.
    async fn post_once(
        &self,
        resources: &Arc<ServerContext>,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) {
        let Some(lease) = claim_first_post(resources, user_id, tenant_id, provider).await else {
            return;
        };
        let display = backend_resolver::brand_name(&global_registry(), provider)
            .unwrap_or(provider)
            .to_owned();
        let athlete = PostAthlete { user_id, tenant_id };
        let subject = FirstPostSubject {
            user_id,
            tenant_id,
            provider,
        };
        let prompt = |locale: &str| first_sync_prompt(resources, locale, &display);

        // Decided before any turn runs, as a routine's post: nowhere while the
        // account owes the Terms, else the athlete's door, then the DM they
        // last wrote from when its window is open; a held DM gets no turn.
        let destination = Destination::resolve(resources, athlete, Timestamp::now()).await;
        if destination.withheld() {
            debug!(user_id = %user_id, purpose = PostPurpose::FirstSync.as_str(), "First post withheld: the account owes the Terms; no turn ran");
            release_first_post(resources, user_id, tenant_id, &lease).await;
            return;
        }
        let dm = destination.into_dm(tenant_id, PostPurpose::FirstSync.as_str());
        // A DM writing into the personal thread posts into the thread the app
        // shows, so the app gets no second post (carnet#840).
        let dm_is_the_thread = match &dm {
            Some(dm) => dm.shares_personal_thread(resources, athlete).await,
            None => false,
        };

        let posted_to_dm = match dm {
            Some(dm) => {
                let surface = PostSurface::Channel(dm.channel_type);
                let posted = post_to_dm(
                    resources,
                    self.post.as_ref(),
                    self.resolver.as_ref(),
                    athlete,
                    dm,
                    &prompt,
                    PostIntent {
                        purpose: PostPurpose::FirstSync,
                        access: PostAccess::Owner,
                        findings: None,
                        push: LandedPush::Silent,
                        admission: ReplyAdmission::Grounded,
                        tools: ToolOffer::Offered,
                        stored_as: StoredAs::Turn,
                        closing: None,
                    },
                )
                .await
                .map(PostEnd::stored);
                if let Some(posted) = posted {
                    report_first_post(&subject, surface, posted);
                }
                posted
            }
            None => None,
        };
        // A shared DM with no instruction in its language attempted nothing,
        // so the app's post, in the athlete's own, still goes out.
        let posted_in_app = if dm_is_the_thread && posted_to_dm.is_some() {
            None
        } else {
            post_in_app(
                resources,
                self.post.as_ref(),
                athlete,
                &prompt,
                PostIntent {
                    purpose: PostPurpose::FirstSync,
                    access: PostAccess::Owner,
                    findings: None,
                    push: LandedPush::Silent,
                    admission: ReplyAdmission::Grounded,
                    tools: ToolOffer::Offered,
                    stored_as: StoredAs::Turn,
                    closing: None,
                },
                // The welcome post is no routine's: it does not follow the
                // athlete to a chat later (carnet#1949).
                false,
            )
            .await
            .map(PostEnd::stored)
        };
        if let Some(posted) = posted_in_app {
            report_first_post(&subject, PostSurface::InApp, posted);
        }

        if posted_in_app == Some(true) || posted_to_dm == Some(true) {
            mark_first_post_posted(resources, user_id, tenant_id, &lease).await;
        } else {
            release_first_post(resources, user_id, tenant_id, &lease).await;
        }
    }

    /// Run `work` on the server's in-flight turn tracker and wait for it.
    ///
    /// A connect reports from a task of its own, which the shutdown drain
    /// does not see; spawned here, the post's turns are counted and awaited
    /// like a messaging turn, and a panic in them is logged rather than lost
    /// with a dropped handle.
    async fn run_tracked<F>(&self, work: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let Some(resources) = self.ctx.upgrade() else {
            return;
        };
        let handle = resources.common.turns.tracker().spawn(work);
        drop(resources);
        if let Err(e) = handle.await {
            error!(error = %e, "First post: the tracked report did not finish");
        }
    }

    /// Read `provider`'s activity list once for an athlete who just connected
    /// it, and post when the read lands activities.
    async fn first_read(&self, user_id: Uuid, provider: &str) {
        let Some(resources) = self.ctx.upgrade() else {
            return;
        };
        let backend = backend_resolver::sync_backend(provider);
        let Some(tenant_id) =
            token_tenant(&resources.common.repos.auth_repos(), user_id, &backend).await
        else {
            info!(
                provider,
                "First read: no token for the provider just connected"
            );
            return;
        };
        if first_read_landed(Arc::clone(&resources), user_id, tenant_id, provider).await {
            self.post_first_sync(user_id, tenant_id, provider).await;
        }
        // Asked whether or not the recent read landed anything: an athlete
        // with no activity in the last month may still have a season behind it.
        // The history walk is not asked here: the callback that connected the
        // provider reported the connection, which walks it, and this first
        // read only ever reads the grant (carnet#1494).
        request_history_depth(resources, user_id, tenant_id).await;
    }
}

#[async_trait]
impl FirstSyncHook for FirstSyncPoster {
    async fn data_landed(&self, user_id: Uuid, tenant_id: TenantId, provider: &str) {
        let poster = self.clone();
        let provider = provider.to_owned();
        self.run_tracked(async move {
            poster.post_first_sync(user_id, tenant_id, &provider).await;
            // After the post, not beside it: on a session-read provider the capture
            // and the post's turn would read the one browser session at once.
            if let Some(resources) = poster.ctx.upgrade() {
                walk_history(
                    Arc::clone(&resources),
                    user_id,
                    tenant_id,
                    &provider,
                    WalkTrigger::FirstSync,
                )
                .await;
                request_history_depth(resources, user_id, tenant_id).await;
            }
        })
        .await;
    }

    async fn connected_on_demand(&self, user_id: Uuid, provider: &str) {
        let poster = self.clone();
        let provider = provider.to_owned();
        self.run_tracked(async move { poster.first_read(user_id, &provider).await })
            .await;
    }

    async fn connected(&self, user_id: Uuid, tenant_id: TenantId, backend: &str) {
        if let Some(resources) = self.ctx.upgrade() {
            walk_history(
                resources,
                user_id,
                tenant_id,
                backend,
                WalkTrigger::Connected,
            )
            .await;
        }
    }
}

/// Start the history walk of `provider` for the athlete
/// ([`start_history_walk`]), logging whether one started: none does when a
/// walk is already owed, running or done, or the athlete holds no source to
/// walk.
#[cfg(feature = "tools-data")]
async fn walk_history(
    resources: Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    trigger: WalkTrigger,
) {
    let runtime: Arc<dyn ToolRuntime> = resources;
    let started = start_history_walk(&runtime, user_id, tenant_id, provider, trigger).await;
    info!(user_id = %user_id, provider, ?trigger, started, "Connect: history walk asked");
}

/// No walk rail in this build (`tools-data` off), so no walk is started:
/// answers as a ready future so the callers await it as they await the rail.
#[cfg(not(feature = "tools-data"))]
fn walk_history(
    _resources: Arc<ServerContext>,
    _user_id: Uuid,
    _tenant_id: TenantId,
    _provider: &str,
    _trigger: WalkTrigger,
) -> Ready<()> {
    ready(())
}

/// Claim the first post to the athlete. `false` when an earlier trigger holds
/// it — the post was made, or is being made within `POST_CLAIM_LEASE` — or
/// the claim failed (logged).
async fn claim_first_post(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> Option<String> {
    let now = Timestamp::now();
    match resources
        .common
        .repos
        .platform_post_claims
        .claim_platform_post_once(
            tenant_id,
            user_id,
            PostPurpose::FirstSync.as_str(),
            PostPurpose::NO_SUBJECT,
            now - POST_CLAIM_LEASE,
            now,
        )
        .await
    {
        Ok(claimed) => {
            if claimed.is_none() {
                info!(provider, "First post already made or under way; skipping");
            }
            claimed
        }
        Err(e) => {
            warn!(error = %e, "First post: the once-claim failed");
            None
        }
    }
}

/// Mark the first post made, so its claim is never retaken. A mark that fails
/// (logged) leaves the claim to be retaken once its lease passes, and the
/// athlete may then be posted to a second time.
async fn mark_first_post_posted(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    lease: &str,
) {
    if let Err(e) = resources
        .common
        .repos
        .platform_post_claims
        .mark_platform_post_posted(
            tenant_id,
            user_id,
            PostPurpose::FirstSync.as_str(),
            PostPurpose::NO_SUBJECT,
            lease,
            Timestamp::now(),
        )
        .await
    {
        warn!(error = %e, "First post: marking the made post failed; its claim may be retaken");
    }
}

/// Release the claim of a first post that ended up posting nothing, so the
/// next landing tries again.
async fn release_first_post(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    lease: &str,
) {
    if let Err(e) = resources
        .common
        .repos
        .platform_post_claims
        .release_platform_post(
            tenant_id,
            user_id,
            PostPurpose::FirstSync.as_str(),
            PostPurpose::NO_SUBJECT,
            lease,
        )
        .await
    {
        warn!(error = %e, "First post: releasing the claim of an unmade post failed");
    }
}

/// Read an on-demand `provider`'s activity list once, writing it through to
/// the cache, and say whether the read landed at least one activity.
async fn first_read_landed(
    resources: Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> bool {
    let runtime: Arc<dyn ToolRuntime> = resources;
    let params = ActivityQueryParams {
        after: Some(
            (Timestamp::now() - Elapsed::days(i64::from(CONNECT_RECENT_DAYS))).epoch_seconds(),
        ),
        before: None,
        limit: Some(FIRST_READ_LIMIT),
        offset: None,
    };
    match read_exact_backend(&runtime, provider, user_id, &tenant_id.to_string(), &params).await {
        Ok(activities) if !activities.is_empty() => true,
        Ok(_) => {
            info!(
                provider,
                "First read landed no activity; nothing to post about"
            );
            false
        }
        Err(e) => {
            warn!(provider, error = %e, "First read of the provider just connected failed");
            false
        }
    }
}

/// Ask for the stored history Home's training status needs, logging the
/// outcome: a connect that cannot ask is told nothing, and the next read that
/// computes the history asks again.
async fn request_history_depth(resources: Arc<ServerContext>, user_id: Uuid, tenant_id: TenantId) {
    let runtime: Arc<dyn ToolRuntime> = resources;
    match request_status_depth(&runtime, tenant_id, user_id).await {
        Ok(computed) => info!(
            user_id = %user_id,
            complete = computed.is_complete(),
            capture_requested = computed.capture_requested,
            "Connect: training-status history depth checked"
        ),
        Err(e) => warn!(
            user_id = %user_id,
            error = %e,
            "Connect: asking for the training-status history depth failed"
        ),
    }
}

/// The first-sync instruction in `locale`, naming the provider, or `None`
/// (logged) when the catalogue does not carry it: an empty prompt would have
/// the coach answer nothing in particular.
fn first_sync_prompt(resources: &ServerContext, locale: &str, display: &str) -> Option<String> {
    let prompt = resources.mcp.messaging_strings_registry.render(
        KEY_PLATFORM_POST_FIRST_SYNC_PROMPT,
        locale,
        &[display],
    );
    if prompt.trim().is_empty() {
        warn!(
            locale,
            "First post: the catalogue carries no first-sync instruction; nothing posted"
        );
        return None;
    }
    Some(prompt)
}

/// The athlete and provider a first post is about, for its notify event.
struct FirstPostSubject<'a> {
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &'a str,
}

/// Report one destination's first post: whether the agent's reply grounded in
/// the athlete's data and was posted.
fn report_first_post(subject: &FirstPostSubject<'_>, surface: PostSurface, grounded: bool) {
    info!(
        target: "notify",
        event = "coach.first_post",
        user_id = %subject.user_id,
        tenant_id = %subject.tenant_id,
        provider = %subject.provider,
        destination = %surface.destination(),
        grounded,
        "coach first post"
    );
}

/// Install the production [`FirstSyncPoster`] on the context's first-sync slot.
///
/// The auth routes report connects to that slot. Called once the
/// composition-root `Arc<ServerContext>` exists; a second call is a startup
/// logic bug, logged not fatal.
pub fn install_first_sync_post(resources: &Arc<ServerContext>, post: Arc<dyn PlatformPost>) {
    let poster: Arc<dyn FirstSyncHook> = Arc::new(FirstSyncPoster::new(
        Arc::downgrade(resources),
        post,
        config_adapter_resolver(
            Arc::clone(&resources.common.repos),
            Arc::clone(&resources.mcp.channel_adapters),
        ),
    ));
    if resources.mcp.first_sync.set(poster).is_err() {
        warn!("First-sync hook already installed; skipping");
    }
}

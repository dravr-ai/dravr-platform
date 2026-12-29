// ABOUTME: Where a post the coach makes on its own lands — the athlete's own thread, and the DM they last wrote from
// ABOUTME: Shared by the first-sync post and the check-in: destinations decided before any turn, one turn per destination
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The destinations of a platform post (carnet#831).
//!
//! Decided before any turn runs, so no tokens are spent on a post nobody can
//! receive:
//!
//! - **In the app**: the athlete's personal thread ([`personal_thread`]); one
//!   is forged for the post when they have none, and removed again when
//!   nothing was posted into it, unless the athlete wrote into it while the
//!   post ran.
//! - **On a DM**: unless their notification door keeps posts in the app, the
//!   messaging DM they last wrote from, among those whose channel may be
//!   written to unprompted right now (Meta's 24-hour window on `WhatsApp` and
//!   Messenger). A DM whose window is closed is *held*: no turn runs for it,
//!   and the caller says so.
//! - **Nowhere**: an account refused for the Terms it owes (carnet#1081). A
//!   withheld destination runs no turn and stores nothing, and the caller
//!   gives back its claim as for a post that could be attempted nowhere.
//!
//! A routine's post goes where [`Destination::resolve`] says, one rule for
//! every routine (carnet#1947): the person's door, then the open DM they last
//! wrote from, then the app's thread ([`post_to_one`]).
//!
//! A post that must run in one named thread — a coach's routine about an
//! athlete, whose turn reads that athlete only on the seat their thread
//! gives it — runs there and nowhere else ([`post_in_thread`]). When the
//! coach has an open DM the stored reply is also sent on it: the same words,
//! one turn.
//!
//! A post the platform words itself, with no model turn — the unusual-break
//! routine's count — takes the same one destination ([`say_to_one`]): the
//! open DM, else the app's thread. It is stored as a platform-authored row
//! carrying the provenance of what it was written from, and delivered by the
//! two carriers every proactive notice uses
//! ([`crate::services::backfill_delivery`]).
//!
//! A post no linked chat could take, a closed window or a link never written
//! on, follows the athlete to the DM they write on later the same day, if
//! they have not read it in the app (carnet#1949, [`held`]).
//!
//! Each destination is its own turn, laid out for its surface and stored in
//! its own conversation, so a reply in either thread reads the post as
//! history. A DM that writes into the personal thread (carnet#840) is one
//! destination, not two: the post made there is the one the app shows.

use std::fmt;

use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp, Zone};
use pierre_chat_pipeline::hooks::{ClosingCard, ReplyAdmission, StoredAs, ToolOffer};
use pierre_chat_pipeline::stages::command_persistence::actions_content_blocks;
use pierre_chat_pipeline::thread_title::preview_text;
use pierre_chat_pipeline::TurnAction;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{PostPurpose, TenantId};
use pierre_core::transport::TransportPolicy;
#[cfg(feature = "client-notifications")]
use pierre_notifications::triggers::{self as notification_triggers, CheckInPush, PostPreview};
use pierre_providers::ai_scope::Provenance;
use pierre_services::locale::{resolve_channel_locale, resolve_user_locale};
use pierre_services::personal_thread::{
    find_personal_thread, resolve_personal_thread, PersonalForge,
};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::backfill_delivery::{
    ChannelDelivery, DerivedNotice, InAppDelivery, ResolvedRoute,
};
use crate::services::conversation_title::fresh_title_fallback;
#[cfg(feature = "client-notifications")]
use crate::services::messaging_ingress::block_render::WRITTEN_BY_PLATFORM;
use crate::services::messaging_ingress::block_render::{render_reply, RenderedReply};
use crate::services::messaging_ingress::surface::messaging_render_profile;
use crate::services::platform_post::{
    PlatformPost, PlatformPostRequest, PostAccess, PostFindings, PostSurface, PostedReply, Unposted,
};

mod destination;
mod held;

pub(crate) use destination::Destination;
use held::record_held;
pub(crate) use held::{held_and_unread, HeldPost};

/// How long a post's claim is honoured ([`PostPurpose::CLAIM_LEASE`]).
pub(crate) const POST_CLAIM_LEASE: Elapsed = PostPurpose::CLAIM_LEASE;

/// Why a post on a DM whose window closed was not sent there, as
/// `messaging.proactive_held` reports it.
pub(crate) const HELD_WINDOW_CLOSED: &str = "window_closed";

/// The athlete a post is for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PostAthlete {
    /// The athlete the turn runs as.
    pub user_id: Uuid,
    /// The athlete's own tenant, where their threads and DM sessions live.
    pub tenant_id: TenantId,
}

/// Why a post is made and what its turn may do.
#[derive(Clone, Copy)]
pub(crate) struct PostIntent<'a> {
    /// The purpose its claim and analytics report.
    pub purpose: PostPurpose,
    /// What the turn may do.
    pub access: PostAccess,
    /// The findings the platform computed for the post (a routine's brief);
    /// `None` for one grounded in the athlete's data.
    pub findings: Option<IntentFindings<'a>>,
    /// What the recipient is told when the reply lands in the app: nobody is
    /// in the thread to see a post made on the platform's own clock. A DM needs no push: the channel notifies. A routine's post
    /// pushes (carnet#1947) unless it says why not where it builds its
    /// intent.
    pub push: LandedPush<'a>,
    /// What the reply must have done to be stored.
    pub admission: ReplyAdmission,
    /// Whether the turn is offered tools.
    pub tools: ToolOffer,
    /// How its rows are kept in the recipient's thread ([`StoredAs`]).
    pub stored_as: StoredAs,
    /// A card the platform ends the reply on, when one is due
    /// ([`crate::services::routine_change_offer`]).
    pub closing: Option<&'a ClosingCard>,
}

/// What the recipient is told when a post lands in their app thread
/// (carnet#1948): the notification the app lists, and the device push it
/// becomes once Apple push is in (carnet#1857).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LandedPush<'title> {
    /// No push: the post waits in the thread.
    Silent,
    /// The post itself: its first line, under `title` (the routine's own
    /// name) or the agent's name. Only for a post about its recipient alone,
    /// since a lock screen shows it to whoever holds the phone.
    Preview {
        /// The routine's own name, when it has one.
        title: Option<&'title str>,
    },
    /// Only that the agent wrote: a post that names other people, such as a
    /// coach's brief about their athletes, whose words a lock screen must
    /// not show.
    Pointer,
    /// The day's check-in, in generic words that never quote the post (it
    /// reads the athlete's sleep and recovery), answerable from the lock
    /// screen for `date` until `expires_at` (carnet#1857).
    CheckIn {
        /// The athlete's local day it asks about.
        date: CivilDate,
        /// When the push stops being worth delivering.
        expires_at: Timestamp,
    },
}

/// How a post whose turn was attempted ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PostEnd {
    /// The reply was stored in its conversation.
    Stored,
    /// The reply was withheld, or the turn could not run.
    Withheld,
    /// The turn answered that it has nothing to report; nothing was stored.
    Silent,
}

impl PostEnd {
    /// How a post that answered `posted` ended.
    const fn of<T>(posted: &Result<T, Unposted>) -> Self {
        match posted {
            Ok(_) => Self::Stored,
            Err(Unposted::Withheld) => Self::Withheld,
            Err(Unposted::NothingToReport) => Self::Silent,
        }
    }

    /// Whether the reply was stored.
    pub(crate) const fn stored(self) -> bool {
        matches!(self, Self::Stored)
    }
}

/// Findings the platform computed for a post: what to append in each locale,
/// and what they were read under.
#[derive(Clone, Copy)]
pub(crate) struct IntentFindings<'a> {
    /// The text appended to the reply, in the post's locale.
    pub appendix: &'a (dyn Fn(&str) -> String + Sync),
    /// What the findings were read under.
    pub provenance: &'a Provenance,
}

impl fmt::Debug for PostIntent<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostIntent")
            .field("purpose", &self.purpose)
            .field("access", &self.access)
            .field("findings", &self.findings.is_some())
            .field("push", &self.push)
            .field("admission", &self.admission)
            .field("tools", &self.tools)
            .field("closing", &self.closing.is_some())
            .finish()
    }
}

/// The linked messaging DM a post can be written into right now.
pub(crate) struct OpenDm {
    /// The messaging session the DM belongs to.
    session_id: String,
    /// The Pierre conversation the DM's turns are stored in.
    conversation_id: String,
    /// The DM's channel.
    pub channel_type: ChannelType,
    /// The athlete's id on that channel, which addresses the DM.
    recipient: String,
    /// The tenant whose bot holds the link, and so the channel config.
    channel_tenant_id: TenantId,
    /// When the athlete last wrote on the DM.
    last_inbound: Option<Timestamp>,
}

impl OpenDm {
    /// The Pierre conversation the DM's turns are stored in.
    pub(crate) fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    /// Whether the DM writes into the athlete's personal thread (carnet#840),
    /// so a post made there is the in-app post as well: the app shows that
    /// thread, and a second post into it would say the same thing twice.
    pub(crate) async fn shares_personal_thread(
        &self,
        resources: &ServerContext,
        athlete: PostAthlete,
    ) -> bool {
        match find_personal_thread(
            &resources.common.repos,
            &athlete.user_id.to_string(),
            athlete.tenant_id,
        )
        .await
        {
            Ok(Some(thread)) => thread.id == self.conversation_id,
            Ok(None) => false,
            Err(e) => {
                warn!(error = %e, "Platform post: the athlete's personal thread could not be read");
                false
            }
        }
    }
}

/// The athlete's in-app thread a post lands in.
struct InAppThread {
    /// The conversation id.
    id: String,
    /// Whether it was forged for this post, and so held nothing before it.
    /// It is already the athlete's personal thread, so they can write into
    /// it while the post runs.
    forged: bool,
}

/// Post into the athlete's own in-app thread, with the instruction `prompt`
/// gives for their locale.
///
/// `held_off` says no linked chat could take the post, a closed window or a
/// link never written on ([`Destination::held_off_a_dm`]): once stored, it
/// is recorded to follow the athlete to the DM they write on later today
/// ([`held`]).
///
/// `None` when nothing was attempted — no instruction in that locale, or no
/// thread could be read or forged; otherwise how the post ended.
pub(crate) async fn post_in_app(
    resources: &ServerContext,
    post: &dyn PlatformPost,
    athlete: PostAthlete,
    prompt: &(dyn Fn(&str) -> Option<String> + Sync),
    intent: PostIntent<'_>,
    held_off: bool,
) -> Option<PostEnd> {
    let locale = resolve_user_locale(resources.common.repos.users.as_ref(), athlete.user_id).await;
    let prompt = prompt(&locale)?;
    let appendix = intent.findings.map(|findings| (findings.appendix)(&locale));
    let thread = personal_thread(resources, athlete).await?;
    let reply = post
        .post(PlatformPostRequest {
            user_id: athlete.user_id,
            tenant_id: athlete.tenant_id,
            conversation_id: &thread.id,
            surface: PostSurface::InApp,
            purpose: intent.purpose,
            locale: &locale,
            prompt: &prompt,
            access: intent.access,
            findings: appendix
                .as_deref()
                .zip(intent.findings)
                .map(|(appendix, findings)| PostFindings {
                    appendix,
                    provenance: findings.provenance,
                }),
            admission: intent.admission,
            tools: intent.tools,
            stored_as: intent.stored_as,
            closing: intent.closing,
        })
        .await;
    if let Ok(reply) = &reply {
        push_landed_post(resources, athlete, &thread.id, reply, intent.push).await;
    }
    if let (true, Ok(reply)) = (held_off, &reply) {
        record_held(
            resources,
            athlete,
            intent.purpose,
            &thread.id,
            &reply.assistant.message.id,
            Timestamp::now(),
        )
        .await;
    }
    let end = PostEnd::of(&reply);
    if !end.stored() && thread.forged {
        remove_unused_forge(resources, athlete, &thread.id).await;
    }
    Some(end)
}

/// Post into `conversation_id`, a thread of `recipient`'s that already
/// exists, with the instruction `prompt` gives for their locale.
///
/// The turn runs there, whatever else the recipient has open, and nothing
/// is forged or removed.
///
/// With `also_on`, an open DM of theirs, a stored reply is sent on it too,
/// laid out for that channel: one turn, read in both places. The surface
/// answered is the DM's then, as a post made on it reports.
///
/// `None` when nothing was attempted (no instruction in that locale);
/// otherwise where the post went and how it ended.
pub(crate) async fn post_in_thread(
    resources: &ServerContext,
    poster: (&dyn PlatformPost, &dyn AdapterResolver),
    recipient: PostAthlete,
    conversation_id: &str,
    also_on: Option<OpenDm>,
    prompt: &(dyn Fn(&str) -> Option<String> + Sync),
    intent: PostIntent<'_>,
) -> Option<(PostSurface, PostEnd)> {
    let (post, resolver) = poster;
    let locale =
        resolve_user_locale(resources.common.repos.users.as_ref(), recipient.user_id).await;
    let prompt = prompt(&locale)?;
    let appendix = intent.findings.map(|findings| (findings.appendix)(&locale));
    let reply = post
        .post(PlatformPostRequest {
            user_id: recipient.user_id,
            tenant_id: recipient.tenant_id,
            conversation_id,
            surface: PostSurface::InApp,
            purpose: intent.purpose,
            locale: &locale,
            prompt: &prompt,
            access: intent.access,
            findings: appendix
                .as_deref()
                .zip(intent.findings)
                .map(|(appendix, findings)| PostFindings {
                    appendix,
                    provenance: findings.provenance,
                }),
            admission: intent.admission,
            tools: intent.tools,
            stored_as: intent.stored_as,
            closing: intent.closing,
        })
        .await;
    let end = PostEnd::of(&reply);
    let Ok(reply) = reply else {
        return Some((PostSurface::InApp, end));
    };
    let Some(dm) = also_on else {
        push_landed_post(resources, recipient, conversation_id, &reply, intent.push).await;
        return Some((PostSurface::InApp, end));
    };
    // The DM notifies on its own, so no push: the thread in the app holds
    // the same reply when the coach opens it.
    let surface = PostSurface::Channel(dm.channel_type);
    let channel_str = dm.channel_type.to_string();
    let rendered = render_reply(
        &messaging_render_profile(dm.channel_type, &locale).render,
        &reply.assistant,
        reply.answered_by.as_deref(),
        &resources.mcp.messaging_strings_registry,
        &locale,
    );
    let delivery = ChannelDelivery {
        repos: &resources.common.repos,
        resolver,
        purpose: intent.purpose.as_str(),
    };
    let sent = delivery
        .send(
            ResolvedRoute {
                session_id: dm.session_id,
                channel_str: channel_str.clone(),
                channel_type: dm.channel_type,
                recipient: dm.recipient.clone(),
                channel_user_id: dm.recipient,
                channel_tenant_id: dm.channel_tenant_id,
                last_inbound: dm.last_inbound,
            },
            recipient.user_id,
            recipient.tenant_id,
            rendered,
            Some(&reply.assistant.message.id),
        )
        .await;
    if sent {
        info!(channel = %channel_str, "Platform post made in a thread and sent on the recipient's DM");
    }
    Some((surface, end))
}

/// Push the recipient that `reply` landed in their app thread `thread_id`,
/// opening that thread, as `push` says: its first line, or only who wrote.
/// App only: a post that landed in the app found no chat that could take it
/// (carnet#1948).
#[cfg(feature = "client-notifications")]
pub(crate) async fn push_landed_post(
    resources: &ServerContext,
    athlete: PostAthlete,
    thread_id: &str,
    reply: &PostedReply,
    push: LandedPush<'_>,
) {
    let (Some(service), Some(agent_name)) = (
        resources.common.notification_service.as_ref(),
        reply.answered_by.as_deref(),
    ) else {
        return;
    };
    let line = match push {
        LandedPush::Silent => return,
        LandedPush::Preview { .. } => Some(preview_text(&reply.assistant.message.content)),
        LandedPush::Pointer => None,
        LandedPush::CheckIn { date, expires_at } => {
            let date = date.to_string();
            notification_triggers::trigger_check_in(
                service,
                athlete.user_id,
                pierre_notifications::TenantId(athlete.tenant_id.as_uuid()),
                thread_id,
                CheckInPush {
                    date: &date,
                    expires_at,
                },
            )
            .await;
            return;
        }
    };
    let preview = line.as_deref().map(|line| PostPreview {
        title: match push {
            LandedPush::Preview { title: Some(title) } => title,
            _ => agent_name,
        },
        line,
        // The push quotes the stored reply, so it is restricted as the reply
        // is: the turn's own scope ended before this push is raised.
        policy: reply.assistant.message.transport_policy,
    });
    notification_triggers::trigger_routine_post(
        service,
        athlete.user_id,
        pierre_notifications::TenantId(athlete.tenant_id.as_uuid()),
        thread_id,
        agent_name,
        preview,
    )
    .await;
}

/// Without notifications compiled in, a landed post pushes nothing.
#[cfg(not(feature = "client-notifications"))]
pub(crate) async fn push_landed_post(
    _resources: &ServerContext,
    _athlete: PostAthlete,
    _thread_id: &str,
    _reply: &PostedReply,
    _push: LandedPush<'_>,
) {
}

/// Remove the thread `thread_id` forged for a post that posted nothing.
///
/// Left behind empty it is a blank row in the athlete's list. But it is their
/// personal thread from the moment it was forged, and their own first message
/// can land in it during the post's model call: then it is theirs, and it
/// stays.
async fn remove_unused_forge(resources: &ServerContext, athlete: PostAthlete, thread_id: &str) {
    match resources
        .common
        .repos
        .chat
        .delete_conversation_if_empty(thread_id, &athlete.user_id.to_string(), athlete.tenant_id)
        .await
    {
        Ok(true) => {
            info!(conversation_id = %thread_id, "Platform post: removed the empty thread forged for it");
        }
        Ok(false) => {
            info!(conversation_id = %thread_id, "Platform post: left the thread forged for it: a message landed in it, or it is gone");
        }
        Err(e) => {
            warn!(error = %e, "Platform post: removing the thread forged for it failed");
        }
    }
}

/// Post into `dm` and send the reply there, with the instruction `prompt`
/// gives for the DM's locale.
///
/// `None` when nothing was attempted — no instruction in that locale;
/// otherwise how the post ended in the DM's conversation. A stored
/// reply whose send failed is queued for the outbound retry worker; one the
/// channel takes and fails afterwards is found again as `purpose`'s notice.
pub(crate) async fn post_to_dm(
    resources: &ServerContext,
    post: &dyn PlatformPost,
    resolver: &dyn AdapterResolver,
    athlete: PostAthlete,
    dm: OpenDm,
    prompt: &(dyn Fn(&str) -> Option<String> + Sync),
    intent: PostIntent<'_>,
) -> Option<PostEnd> {
    let channel_str = dm.channel_type.to_string();
    let locale = resolve_channel_locale(
        resources.common.repos.messaging.as_ref(),
        resources.common.repos.users.as_ref(),
        athlete.tenant_id,
        &channel_str,
        &dm.recipient,
        Some(athlete.user_id),
    )
    .await;
    let prompt = prompt(&locale)?;
    let appendix = intent.findings.map(|findings| (findings.appendix)(&locale));
    let posted = post
        .post(PlatformPostRequest {
            user_id: athlete.user_id,
            tenant_id: athlete.tenant_id,
            conversation_id: &dm.conversation_id,
            surface: PostSurface::Channel(dm.channel_type),
            purpose: intent.purpose,
            locale: &locale,
            prompt: &prompt,
            access: intent.access,
            findings: appendix
                .as_deref()
                .zip(intent.findings)
                .map(|(appendix, findings)| PostFindings {
                    appendix,
                    provenance: findings.provenance,
                }),
            admission: intent.admission,
            tools: intent.tools,
            stored_as: intent.stored_as,
            closing: intent.closing,
        })
        .await;
    let Ok(reply) = posted else {
        return Some(PostEnd::of(&posted));
    };
    // The same layout a live reply takes: the prose as the channel shows typed
    // text, then each chart as its own message.
    let rendered = render_reply(
        &messaging_render_profile(dm.channel_type, &locale).render,
        &reply.assistant,
        reply.answered_by.as_deref(),
        &resources.mcp.messaging_strings_registry,
        &locale,
    );
    let delivery = ChannelDelivery {
        repos: &resources.common.repos,
        resolver,
        purpose: intent.purpose.as_str(),
    };
    if delivery
        .send(
            ResolvedRoute {
                session_id: dm.session_id,
                channel_str: channel_str.clone(),
                channel_type: dm.channel_type,
                recipient: dm.recipient.clone(),
                channel_user_id: dm.recipient,
                channel_tenant_id: dm.channel_tenant_id,
                last_inbound: dm.last_inbound,
            },
            athlete.user_id,
            athlete.tenant_id,
            rendered,
            Some(&reply.assistant.message.id),
        )
        .await
    {
        info!(channel = %channel_str, "Platform post sent on the athlete's DM");
    }
    Some(PostEnd::Stored)
}

/// The id of the athlete's own in-app thread, where their check-in lands:
/// their personal thread, adopted or forged when none is designated yet.
/// `None` when it cannot be resolved (logged).
pub(crate) async fn personal_thread_id(
    resources: &ServerContext,
    athlete: PostAthlete,
) -> Option<String> {
    personal_thread(resources, athlete)
        .await
        .map(|thread| thread.id)
}

/// The in-app thread a post lands in: the athlete's personal thread
/// (carnet#840), adopted or forged for the post when none is designated yet.
async fn personal_thread(resources: &ServerContext, athlete: PostAthlete) -> Option<InAppThread> {
    let user = athlete.user_id.to_string();
    let title_fallback = fresh_title_fallback(resources, &user).await;
    match resolve_personal_thread(
        &resources.common.repos,
        &user,
        athlete.tenant_id,
        PersonalForge {
            title_fallback: &title_fallback,
            // In the app the pillars walk is offered, never started for the
            // athlete (carnet#1099): Finish your profile is a link they take.
            // A DM post lands in the DM's own conversation, not forged here.
            guided_flow: false,
            llm_chain: &resources.common.config.llm_chain,
        },
    )
    .await
    {
        Ok(thread) => Some(InAppThread {
            id: thread.conversation.id,
            forged: thread.forged,
        }),
        Err(e) => {
            warn!(error = %e, "Platform post: the athlete's personal thread could not be resolved");
            None
        }
    }
}

/// Post into `destination`, the one a post owed once gets
/// ([`Destination::resolve`]): its open DM, otherwise the athlete's in-app
/// thread. A DM whose window closed is reported held for `purpose` and gets
/// no turn, and so does a withheld destination ([`Destination::Withheld`]).
///
/// Answers the destination and how the post ended there, or `None` when
/// nothing could be attempted anywhere.
pub(crate) async fn post_to_one(
    resources: &ServerContext,
    post: &dyn PlatformPost,
    resolver: &dyn AdapterResolver,
    athlete: PostAthlete,
    destination: Destination,
    prompt: &(dyn Fn(&str) -> Option<String> + Sync),
    intent: PostIntent<'_>,
) -> Option<(PostSurface, PostEnd)> {
    if destination.withheld() {
        debug!(user_id = %athlete.user_id, purpose = intent.purpose.as_str(), "Platform post withheld: the account owes the Terms; no turn ran");
        return None;
    }
    let held_off = destination.held_off_a_dm();
    if let Some(dm) = destination.into_dm(athlete.tenant_id, intent.purpose.as_str()) {
        let surface = PostSurface::Channel(dm.channel_type);
        if let Some(posted) =
            post_to_dm(resources, post, resolver, athlete, dm, prompt, intent).await
        {
            return Some((surface, posted));
        }
        // No instruction in the DM's language: the app's thread, in the
        // athlete's own, is still a destination.
    }
    post_in_app(resources, post, athlete, prompt, intent, held_off)
        .await
        .map(|posted| (PostSurface::InApp, posted))
}

/// A message the platform words itself: why it is said, and what it was
/// written from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Said<'a> {
    /// The purpose its delivery and analytics report.
    pub purpose: PostPurpose,
    /// What the message was derived from: the stored row carries its
    /// transport policy and its AI-consent sources, as a model's reply about
    /// the same data would.
    pub provenance: &'a Provenance,
}

/// A message's text and the buttons it ends on.
pub(crate) type Worded = (String, Vec<TurnAction>);

/// Say `text` in the one destination a post owed once gets, with no model
/// turn.
///
/// The destination is `destination`, as [`post_to_one`] takes it: its open
/// DM, otherwise the athlete's in-app thread. In the app it pushes the
/// recipient's phone: nobody is in the thread to see it (carnet#1947).
///
/// `text` gives the message for a locale, or `None` when the catalogue has
/// no words for it there. Answers where the message was stored, or `None`
/// when nothing could be said anywhere, a withheld destination included.
pub(crate) async fn say_to_one(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    athlete: PostAthlete,
    destination: Destination,
    text: &(dyn Fn(&str) -> Option<String> + Sync),
    said: Said<'_>,
) -> Option<PostSurface> {
    let words = |locale: &str| text(locale).map(|body| (body, Vec::new()));
    ask_one(resources, resolver, athlete, destination, &words, said).await
}

/// [`say_to_one`] for a message that ends on buttons: `words` gives its text
/// and its actions for a locale.
///
/// A DM whose channel draws no buttons is passed over for the app's thread:
/// the question cannot be answered there.
pub(crate) async fn ask_one(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    athlete: PostAthlete,
    destination: Destination,
    words: &(dyn Fn(&str) -> Option<Worded> + Sync),
    said: Said<'_>,
) -> Option<PostSurface> {
    if destination.withheld() {
        debug!(user_id = %athlete.user_id, purpose = said.purpose.as_str(), "Platform message withheld: the account owes the Terms; nothing said");
        return None;
    }
    say_where_reachable(resources, resolver, athlete, destination, words, said).await
}

/// `actions` as the stored message carries them; `None` for words alone, and
/// (logged) when they cannot be encoded.
fn stored_actions(actions: &[TurnAction]) -> Option<String> {
    actions_content_blocks(None, actions)
        .inspect_err(|e| warn!(error = %e, "Platform message: its buttons could not be stored"))
        .ok()
        .flatten()
}

/// [`ask_one`] for a destination that is not withheld: its open DM, or
/// the athlete's in-app thread.
async fn say_where_reachable(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    athlete: PostAthlete,
    destination: Destination,
    words: &(dyn Fn(&str) -> Option<Worded> + Sync),
    said: Said<'_>,
) -> Option<PostSurface> {
    let store = InAppDelivery {
        repos: &resources.common.repos,
        strings: &resources.mcp.messaging_strings_registry,
        #[cfg(feature = "client-notifications")]
        notifications: resources.common.notification_service.as_ref(),
        transport_policy: said.provenance.policy(),
    };
    let sources = said.provenance.consent_sources();
    let held_off = destination.held_off_a_dm();
    if let Some(dm) = destination.into_dm(athlete.tenant_id, said.purpose.as_str()) {
        let channel_str = dm.channel_type.to_string();
        let locale = resolve_channel_locale(
            resources.common.repos.messaging.as_ref(),
            resources.common.repos.users.as_ref(),
            athlete.tenant_id,
            &channel_str,
            &dm.recipient,
            Some(athlete.user_id),
        )
        .await;
        let draws_buttons = messaging_render_profile(dm.channel_type, &locale)
            .render
            .blocks
            .action_buttons;
        // No words in the DM's language, or a question its channel cannot
        // draw: the app's thread, in the athlete's own, is still a
        // destination.
        let worded = words(&locale).filter(|(_, actions)| draws_buttons || actions.is_empty());
        if let Some((body, actions)) = worded {
            let blocks = stored_actions(&actions);
            let stored = store
                .persist_derived(
                    athlete.user_id,
                    athlete.tenant_id,
                    &dm.conversation_id,
                    DerivedNotice {
                        body: &body,
                        count: 0,
                        ai_consent_sources: &sources,
                        content_blocks: blocks.as_deref(),
                    },
                )
                .await?;
            let surface = PostSurface::Channel(dm.channel_type);
            let delivery = ChannelDelivery {
                repos: &resources.common.repos,
                resolver,
                purpose: said.purpose.as_str(),
            };
            let reply = RenderedReply::plain_with_actions(body, &actions);
            let sent = delivery
                .send(
                    ResolvedRoute {
                        session_id: dm.session_id,
                        channel_str: channel_str.clone(),
                        channel_type: dm.channel_type,
                        recipient: dm.recipient.clone(),
                        channel_user_id: dm.recipient,
                        channel_tenant_id: dm.channel_tenant_id,
                        last_inbound: dm.last_inbound,
                    },
                    athlete.user_id,
                    athlete.tenant_id,
                    reply,
                    Some(&stored),
                )
                .await;
            if sent {
                info!(channel = %channel_str, "Platform message sent on the athlete's DM");
            }
            return Some(surface);
        }
    }
    let locale = resolve_user_locale(resources.common.repos.users.as_ref(), athlete.user_id).await;
    let (body, actions) = words(&locale)?;
    let blocks = stored_actions(&actions);
    let line = preview_text(&body);
    let thread = personal_thread(resources, athlete).await?;
    let stored = store
        .persist_derived(
            athlete.user_id,
            athlete.tenant_id,
            &thread.id,
            DerivedNotice {
                body: &body,
                count: 0,
                ai_consent_sources: &sources,
                content_blocks: blocks.as_deref(),
            },
        )
        .await;
    let Some(stored) = stored else {
        if thread.forged {
            remove_unused_forge(resources, athlete, &thread.id).await;
        }
        return None;
    };
    if held_off {
        record_held(
            resources,
            athlete,
            said.purpose,
            &thread.id,
            &stored,
            Timestamp::now(),
        )
        .await;
    }
    push_platform_message(
        resources,
        athlete,
        &thread.id,
        &line,
        store.transport_policy,
    )
    .await;
    Some(PostSurface::InApp)
}

/// Push the recipient that a message the platform wrote landed in their app
/// thread `thread_id`, opening that thread, with `line`, its first line, as
/// the push's body, restricted as the stored message is (`policy`). App
/// only, as for [`push_landed_post`].
///
/// Always a preview: the platform words a message only about its recipient,
/// their own baseline or their own promise.
#[cfg(feature = "client-notifications")]
async fn push_platform_message(
    resources: &ServerContext,
    athlete: PostAthlete,
    thread_id: &str,
    line: &str,
    policy: TransportPolicy,
) {
    let Some(service) = resources.common.notification_service.as_ref() else {
        return;
    };
    notification_triggers::trigger_routine_post(
        service,
        athlete.user_id,
        pierre_notifications::TenantId(athlete.tenant_id.as_uuid()),
        thread_id,
        WRITTEN_BY_PLATFORM,
        Some(PostPreview {
            title: WRITTEN_BY_PLATFORM,
            line,
            policy,
        }),
    )
    .await;
}

/// Without notifications compiled in, a landed message pushes nothing.
#[cfg(not(feature = "client-notifications"))]
async fn push_platform_message(
    _resources: &ServerContext,
    _athlete: PostAthlete,
    _thread_id: &str,
    _line: &str,
    _policy: TransportPolicy,
) {
}

/// Report a proactive message for `purpose` that `channel` would not carry
/// unprompted, for `reason`: a post held off a DM whose window had closed
/// ([`HELD_WINDOW_CLOSED`]), a notice rerouted to the app for the same reason,
/// or one the channel took and failed afterwards.
pub(crate) fn report_held(tenant_id: TenantId, channel: ChannelType, purpose: &str, reason: &str) {
    info!(
        target: "notify",
        event = "messaging.proactive_held",
        tenant_id = %tenant_id,
        channel = %channel,
        purpose,
        reason,
        "proactive post held"
    );
}

/// Whether the athlete's quiet hours for coach notifications cover `now`:
/// the rule that holds a push holds a check-in and a landing post alike.
///
/// Read on the clock the preference names, else the athlete's own zone. An
/// athlete with no such preference, or an unreadable one, has none.
#[cfg(feature = "client-notifications")]
pub(crate) async fn coach_quiet_hours(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    now: Timestamp,
    zone: &Zone,
) -> bool {
    use pierre_core::models::check_in::within_quiet_hours;
    use pierre_notifications::models::NotificationCategory;
    use pierre_notifications::TenantId as CommTenantId;

    let Some(service) = resources.common.notification_service.as_ref() else {
        return false;
    };
    let preferences = match service
        .get_notification_preferences(user_id, CommTenantId(tenant_id.as_uuid()))
        .await
    {
        Ok(preferences) => preferences,
        Err(e) => {
            warn!(error = %e, "Platform post: notification preferences unreadable; no quiet hours applied");
            return false;
        }
    };
    let Some(coach) = preferences
        .iter()
        .find(|preference| preference.category == NotificationCategory::Coach)
    else {
        return false;
    };
    let (Some(start), Some(end)) = (coach.quiet_hours_start, coach.quiet_hours_end) else {
        return false;
    };
    let clock = coach
        .timezone
        .as_deref()
        .and_then(|name| name.parse::<Zone>().ok())
        .unwrap_or_else(|| zone.clone());
    within_quiet_hours(start, end, clock.civil_at(now).time())
}

/// Notification preferences are compiled out of this build, so no quiet
/// hours are on record to hold a post.
#[cfg(not(feature = "client-notifications"))]
pub(crate) async fn coach_quiet_hours(
    _resources: &ServerContext,
    _user_id: Uuid,
    _tenant_id: TenantId,
    _now: Timestamp,
    _zone: &Zone,
) -> bool {
    false
}

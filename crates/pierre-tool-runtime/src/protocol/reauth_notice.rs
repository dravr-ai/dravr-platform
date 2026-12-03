// ABOUTME: The notice telling an athlete a provider connection needs reconnecting, whichever path flagged it
// ABOUTME: Once per needs_reauth transition plus two reminders, to the app and the chat last written from

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The reconnect notice.
//!
//! Four paths can find a connection dead: an OAuth refresh the provider
//! refused, a delegated read that found the coach's session gone, a detached
//! historical backfill, and the capture sweep. Each flips the connection to
//! `needs_reauth`, and each owes the athlete the same thing: one notice that
//! the connection needs reconnecting, where they will see it.
//!
//! [`notify_needs_reauth`] is that notice, written once. It claims the
//! connection's `notified_at` marker first, so however many paths and replicas
//! observe the same dead connection, it is sent once per transition; the
//! marker is cleared when the connection returns to `active`, which re-arms
//! it. A connection still dead on the third day after its flag, and on the
//! seventh, is told again by the first path that observes it then
//! (`notice_due`), through the same claim: at most three notices a
//! transition, at least two days apart. What observes a dead session then is
//! the throttled retry of the capture sweep and Home
//! ([`crate::reauth_retry`]); a refused retry changes no flag and sends
//! nothing unless one of those is due. A claim whose notice reached nobody —
//! no device was pushed, no chat accepted or queued it — is given back, so the
//! notice stays owed and the next observation sends it. The stored row of the
//! unreached attempt stands: it is not stored twice, and the athlete reading
//! it in the app settles the notice.
//!
//! The notice goes to two places:
//!
//! - the app: a P1 push and the stored notification row both clients list,
//!   routed to the connections screen;
//! - one chat, through the runtime's [`crate::runtime::BackfillNotifier`]:
//!   the one a notification's relay takes, the open DM the athlete last wrote
//!   from (carnet#1948), with the reconnect sentence and a one-time sign-in
//!   link minted for that channel. A send that fails is queued for the
//!   messaging outbound retry worker — the app half is not sent again — and
//!   retried with backoff while the connection is still `needs_reauth` and its
//!   link has time left to run; a withdrawn grant's, whose rows are deleted
//!   once its notice is claimed, for as long as its link has time left to run.
//!
//! The app half is dispatched without the platform's chat relay, because
//! the chat half carries the link and a link token has no place in a stored
//! notification row. A notice the notification pipeline suppresses (the
//! athlete's own preferences, quiet hours, the daily cap) is suppressed in
//! chat as well, as the relay would have been. A preference that turns the
//! category off settles it; quiet hours and the daily cap only delay it.
//!
//! The push is worded from the catalogue in the athlete's locale. Every
//! reconnect goes through the provider's hosted sign-in, a dead OAuth grant's
//! included (`backend_resolver::reconnect_target`, carnet#1494). A session
//! that dies while its live grant keeps the provider syncing is told so, in
//! the chat half's wording. A grant that dies beside a session that serves
//! is not surfaced, since the session serves the provider, unless only that
//! grant writes what the athlete asks of the provider (Garmin's workouts and
//! calendar): the athlete is then told, once, that the reads go on and the
//! writes need the grant again, with the grant's own authorization link
//! (JF's directive 8). A grant that dies beside a session that died first
//! leaves nothing serving, and that session's notice said the grant kept the
//! provider syncing: the athlete is told the ordinary reconnect, once.
//!
//! [`flag_needs_reauth`] is the flip plus the notice, for the paths that flag
//! through [`ProviderConnectionRepository::mark_needs_reauth`]. The OAuth
//! refresh path flips through a token-guarded write of its own and calls
//! [`notify_needs_reauth`] directly when it flipped.
//!
//! [`ProviderConnectionRepository::mark_needs_reauth`]: pierre_database::repositories::ProviderConnectionRepository::mark_needs_reauth

use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use futures_util::future::BoxFuture;
use pierre_auth::connect_order::{order_and_seats, sign_in_falls_back_to_oauth};
use pierre_auth::garmin_seats::garmin_seat_summary;
#[cfg(feature = "client-notifications")]
use pierre_contremaitre::reauth_strings::{
    KEY_NOTIFICATION_PROVIDER_GRANT_WRITES_BODY, KEY_NOTIFICATION_PROVIDER_GRANT_WRITES_TITLE,
    KEY_NOTIFICATION_PROVIDER_REAUTH_BODY, KEY_NOTIFICATION_PROVIDER_REAUTH_TITLE,
};
use pierre_core::errors::{AppError, AppResult};
#[cfg(feature = "client-notifications")]
use pierre_core::models::NotificationScreen;
use pierre_core::models::{connection_needs_reauth, ReauthMark, TenantId};
use pierre_database::repositories::ReauthNoticeState;
#[cfg(feature = "client-notifications")]
use pierre_notifications::models::{
    Notification, NotificationCategory, TransportPolicy as PushTransportPolicy,
};
#[cfg(feature = "client-notifications")]
use pierre_notifications::{
    DispatchOutcome, DispatchRequest, NotificationService, PushTier, SuppressionReason,
    TenantId as CommTenantId, PERSONA_GATED_DATA_KEY,
};
#[cfg(feature = "client-notifications")]
use pierre_providers::backend_resolver::brand_name;
use pierre_providers::backend_resolver::{
    backend_pair_for, fallback_grant, grant_writes_beside_serving_session, is_mirror_backend,
    reconnect_target, session_answers_for_grant, user_facing_name,
};
#[cfg(feature = "client-notifications")]
use pierre_services::locale::resolve_user_locale;
#[cfg(feature = "client-notifications")]
use serde_json::Value as JsonValue;
use tracing::{info, warn};
use uuid::Uuid;

use crate::runtime::{ReauthRetry, ToolRuntime};

/// What one call to [`notify_needs_reauth`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReauthNotice {
    /// Whether this call won a notice the connection was owed, and the claim
    /// stands. `false` when none was due, another caller won it, the
    /// connection is not `needs_reauth`, or the notice reached nobody and was
    /// given back.
    pub claimed: bool,
    /// Messaging channels the notice reached on its first send, one at most.
    /// Zero when it was not claimed, the pipeline suppressed it, the athlete
    /// has no open chat, or messaging is not wired. A channel whose send
    /// failed is not counted: it was queued for retry.
    pub chat_channels: usize,
}

/// How many days after its flag a connection still `needs_reauth` is told
/// again. Two, then silence: the app keeps showing the connection as needing
/// its reconnect, and a third reminder would be nagging.
const REMINDER_DAYS: [i64; 2] = [3, 7];

/// Fewest days between two notices of one transition, so a first notice that
/// could only be sent late is not followed by its reminder the next day.
const NOTICE_MIN_GAP: Elapsed = Elapsed::days(2);

/// Since when a notice is owed to the athlete of a connection in `state` at
/// `now`, or `None` when none is.
///
/// The first notice is owed from the flag until one is claimed. A reminder is
/// owed once a [`REMINDER_DAYS`] mark the last notice came before has passed,
/// [`NOTICE_MIN_GAP`] after that notice; marks passed together owe one. An
/// attempt that reached nobody leaves `state` as it was, so the notice stays
/// owed since the same instant.
fn notice_due(state: &ReauthNoticeState, now: Timestamp) -> Option<Timestamp> {
    let Some(told) = state.notified_at else {
        return Some(state.flagged_at.unwrap_or(now));
    };
    let flagged_at = state.flagged_at?;
    REMINDER_DAYS
        .iter()
        .map(|days| flagged_at + Elapsed::days(*days))
        .filter(|mark| told < *mark && *mark <= now)
        .map(|mark| mark.max(told + NOTICE_MIN_GAP))
        .filter(|owed_since| *owed_since <= now)
        .max()
}

/// Send the reconnect notice for `(user_id, tenant_id, provider)` when one is
/// owed: the first of its `needs_reauth` transition, or a reminder
/// ([`REMINDER_DAYS`]).
///
/// Claims the connection's notice marker first and sends nothing without it:
/// a connection that is not `needs_reauth`, or that is owed none now, is left
/// alone. With the claim, the notice goes to the app (push and stored row) and
/// to the chat the athlete last wrote from, as the module doc describes; one that
/// reached nobody is given back. Best-effort: every failure is logged and the
/// flag stands either way.
///
/// A dead OAuth grant the session beside it answers for
/// ([`session_answers_for_grant`]) is not surfaced: a session that serves
/// keeps the provider syncing, and one flagged after the grant was already
/// told the ordinary reconnect. Nothing is claimed or sent for it; its flag
/// stands, and it is never elected while it does (carnet#1494). The
/// exception is a grant that writes what its session cannot (Garmin's
/// workout and calendar push) beside a session that serves
/// ([`grant_writes_beside_serving_session`]): its athlete is told once,
/// through the same claim, that the reads go on and the writes need the
/// grant again, with the grant's own authorization link (JF's directive 8).
/// Such a write asked for meanwhile is still refused with that link
/// (`backend_resolver::grant_owed_refusal`). A grant that dies beside a
/// session flagged before it is told the ordinary reconnect, once: the
/// session's own notice said the grant kept the provider syncing, and
/// nothing serves the athlete any more. A session that dies beside a live
/// grant is told, once: the grant keeps the provider syncing for now, and
/// the chat half says so.
pub async fn notify_needs_reauth(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> ReauthNotice {
    let copy = if session_answers_for_grant(runtime.repos(), user_id, tenant_id, provider).await {
        if !writes_owed(runtime, user_id, tenant_id, provider).await {
            info!(
                user_id = %user_id,
                provider = %provider,
                "Reconnect notice: the session beside the grant answers for it; nothing sent"
            );
            return ReauthNotice::default();
        }
        NoticeCopy::GrantWrites
    } else {
        NoticeCopy::Reconnect
    };
    send_due_notice(runtime, user_id, tenant_id, provider, copy).await
}

/// Which wording a notice carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeCopy {
    /// The connection must be reconnected for the provider to keep syncing.
    Reconnect,
    /// The reads go on through the athlete's session; the writes only the
    /// grant makes need the grant again.
    GrantWrites,
}

/// Whether the dead or withdrawn grant `grant` stands beside a session that
/// serves its provider while only the grant writes the athlete's workouts
/// and calendar ([`grant_writes_beside_serving_session`]).
async fn writes_owed(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    grant: &str,
) -> bool {
    grant_writes_beside_serving_session(
        runtime.repos(),
        runtime.provider_registry(),
        user_id,
        tenant_id,
        grant,
    )
    .await
}

/// Claim the notice the flagged connection is owed and, on the won claim, send
/// it in the app and on the chat the athlete last wrote from, worded as `copy`;
/// give the claim back when it reached nobody.
///
/// The stamp is read, weighed ([`notice_due`]) and claimed by writing over the
/// value read, so concurrent callers send one. A claim given back restores
/// that value, and only while the connection still carries this claim: a
/// reconnect, or a copy queued for retry (which stamps the row again), keeps
/// it spent. The grant-writes copy is sent once and never as a reminder (JF's
/// directive 8), a grant beside a session that is itself flagged leaves the
/// reminders to that session, and a session whose live grant keeps the provider
/// syncing is told once.
///
/// Boxed rather than `async fn` so its body is compiled once, not again in
/// every codegen unit that awaits it (binary size).
fn send_due_notice<'a>(
    runtime: &'a Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &'a str,
    copy: NoticeCopy,
) -> BoxFuture<'a, ReauthNotice> {
    Box::pin(async move {
        let now = Timestamp::now();
        let Some((state, owed_since)) =
            owed_notice(runtime, user_id, tenant_id, provider, now).await
        else {
            return ReauthNotice::default();
        };
        if state.notified_at.is_some()
            && (copy == NoticeCopy::GrantWrites
                || reminded_by_its_session(runtime, user_id, tenant_id, provider).await
                || fallback_grant(runtime.repos(), user_id, tenant_id, provider)
                    .await
                    .is_some())
        {
            return ReauthNotice::default();
        }
        let connections = &runtime.repos().provider_connections;
        let claimed = connections
            .claim_reauth_notice(user_id, tenant_id, provider, state.notified_at, now)
            .await
            .unwrap_or_else(|e| {
                warn!(user_id = %user_id, provider = %provider, error = %e, "Reconnect notice: the notice claim failed; nothing sent");
                false
            });
        if !claimed {
            return ReauthNotice::default();
        }

        let sent = (copy, ReauthRetry::WhileFlagged, Some(owed_since));
        let (reach, chat_channels) =
            send_both_halves(runtime, user_id, tenant_id, provider, sent).await;
        let released = reach == Reach::Nobody
            && connections
                .release_reauth_notice(user_id, tenant_id, provider, state.notified_at, now)
                .await
                .unwrap_or_else(|e| {
                    warn!(user_id = %user_id, provider = %provider, error = %e, "Reconnect notice: the claim that reached nobody could not be given back");
                    false
                });
        if released {
            info!(
                user_id = %user_id,
                provider = %provider,
                "Reconnect notice reached nobody; it stays owed"
            );
        }
        ReauthNotice {
            claimed: !released,
            chat_channels,
        }
    })
}

/// The notice state of the flagged connection and since when it is owed one
/// at `now`; `None` when none is owed, or the state could not be read.
async fn owed_notice(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    now: Timestamp,
) -> Option<(ReauthNoticeState, Timestamp)> {
    let state = runtime
        .repos()
        .provider_connections
        .reauth_notice_state(user_id, tenant_id, provider)
        .await
        .unwrap_or_else(|e| {
            warn!(user_id = %user_id, provider = %provider, error = %e, "Reconnect notice: its state could not be read; nothing sent");
            None
        })?;
    let owed_since = notice_due(&state, now)?;
    Some((state, owed_since))
}

/// Whether `provider` is an OAuth grant whose own provider's signed-in session
/// is flagged too: that session's reminders ask for the one reconnect both
/// need. Connections that cannot be read answer `false`.
async fn reminded_by_its_session(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> bool {
    if is_mirror_backend(provider) {
        return false;
    }
    let connections = runtime
        .repos()
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
        .unwrap_or_default();
    backend_pair_for(provider)
        .iter()
        .any(|held| is_mirror_backend(held) && connection_needs_reauth(&connections, held))
}

/// Claim the first notice of a grant being withdrawn and, on the won claim,
/// send it worded as `copy`. Its rows go right after, so the claim is never
/// given back and no reminder follows.
fn send_withdrawal_notice<'a>(
    runtime: &'a Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    grant: &'a str,
    copy: NoticeCopy,
) -> BoxFuture<'a, ReauthNotice> {
    Box::pin(async move {
        if !claim_notice(runtime, user_id, tenant_id, grant).await {
            return ReauthNotice::default();
        }
        let sent = (copy, ReauthRetry::UntilLinkExpires, None);
        let (_, chat_channels) = send_both_halves(runtime, user_id, tenant_id, grant, sent).await;
        ReauthNotice {
            claimed: true,
            chat_channels,
        }
    })
}

/// Whom a sent notice reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// A device was pushed, a chat accepted it, or the athlete turned the
    /// category off: nothing is owed any more.
    Settled,
    /// No device and no chat, or the pipeline put it off: it stays owed.
    Nobody,
}

/// Send the app half and, unless the pipeline suppressed it, the chat half, a
/// refused chat's copy retried as `retry` says. `standing` is since when the
/// notice is owed, for the app half to find the row an earlier attempt stored;
/// `None` looks for none.
async fn send_both_halves(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    (copy, retry, standing): (NoticeCopy, ReauthRetry, Option<Timestamp>),
) -> (Reach, usize) {
    // Without the notification backend there is no app half, and nothing to
    // suppress the chat half.
    #[cfg(feature = "client-notifications")]
    let reach = match send_app_half(runtime, user_id, tenant_id, provider, copy, standing).await {
        AppHalf::Reached => Reach::Settled,
        AppHalf::NotReached => Reach::Nobody,
        AppHalf::Suppressed(reach) => {
            info!(
                user_id = %user_id,
                provider = %provider,
                "Reconnect notice suppressed by the notification pipeline; no chat copy sent"
            );
            return (reach, 0);
        }
        AppHalf::Read => return (Reach::Settled, 0),
    };
    #[cfg(not(feature = "client-notifications"))]
    let reach = {
        let _ = (copy, standing);
        Reach::Nobody
    };
    let chat_channels = send_chat_half(runtime, user_id, tenant_id, provider, retry).await;
    if chat_channels > 0 {
        (Reach::Settled, chat_channels)
    } else {
        (reach, 0)
    }
}

/// What the app half of one notice came to.
#[cfg(feature = "client-notifications")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppHalf {
    /// A device was pushed.
    Reached,
    /// The row is stored and no device was pushed, or nothing was dispatched.
    NotReached,
    /// The athlete read the row an earlier attempt stored.
    Read,
    /// The pipeline suppressed it: settled when the athlete turned the
    /// category off, still owed when it only put it off.
    Suppressed(Reach),
}

/// Whether a sign-in hand-off is a new connection that can fall back to its
/// provider's OAuth.
///
/// True for a mirror `backend` when the athlete holds neither half of its
/// pair in `tenant_id` (no token row, no connection row) and the admin's
/// order for its provider puts the
/// sign-in first while a seat is free on the provider's OAuth
/// ([`sign_in_falls_back_to_oauth`], carnet#1477). Its link is then the
/// connect picker, which carries that fallback; the bare sign-in page does
/// not. A provider with no OAuth Pierre can call has no seat, so it never
/// does (directive 5: the order applies to every provider).
///
/// A lookup that fails reads as a connection held, so the athlete keeps the
/// sign-in link they had.
pub async fn new_sign_in_falls_back(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> bool {
    if !is_mirror_backend(backend) {
        return false;
    }
    let repos = runtime.repos();
    let pair = backend_pair_for(backend);
    for held in &pair {
        if !matches!(
            repos.oauth_tokens.get_token(user_id, tenant_id, held).await,
            Ok(None)
        ) {
            return false;
        }
    }
    let connected = repos
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
        .map_or(true, |connections| {
            connections
                .iter()
                .any(|connection| pair.contains(&connection.provider))
        });
    if connected {
        return false;
    }
    let (order, seats) = order_and_seats(
        repos.system_settings.as_ref(),
        repos.oauth_tokens.as_ref(),
        repos.provider_connections.as_ref(),
        &runtime.config().oauth,
        user_facing_name(backend),
    )
    .await;
    sign_in_falls_back_to_oauth(order, seats)
}

/// `last_error` of a grant connection a withdrawal flags to claim its notice.
const GRANT_WITHDRAWN: &str = "grant_withdrawn";

/// Tell an athlete whose OAuth grant of `grant` is being withdrawn (a seat
/// reclaim, the provider's own revocation) to reconnect through the hosted
/// sign-in, when no session of that provider serves them.
///
/// Called before the withdrawal deletes the grant's rows (carnet#1494): the
/// grant's connection is flagged `needs_reauth` and its one notice claimed,
/// as any dead connection's is, and the notice is sent on the won claim. A
/// withdrawal that fails after its token delete has therefore already told
/// the athlete, and a redelivered event, a retried pass or a concurrent
/// delivery finds the claim taken and sends nothing. A grant with no
/// connection row left has nothing to claim and is told nothing. The notice
/// is the ordinary one, app half and chat half, with the hosted sign-in
/// link, and it is what a grant withdrawn beside a session that is itself
/// flagged sends: that session's notice said the grant kept the provider
/// syncing. A grant beside a session that serves
/// ([`session_answers_for_grant`]) asks nothing of the athlete, unless only
/// that grant writes their workouts and calendar (Garmin's)
/// ([`grant_writes_beside_serving_session`]): they are then told once that
/// the reads go on and the writes need the grant again, with its own
/// authorization link, while a seat is free on Garmin's client for them to
/// take ([`garmin_seat_free`]); with none, nothing is sent.
/// A backend that is no mirrored provider's grant is never told here. A chat
/// send that fails is queued for retry until its link would expire
/// ([`ReauthRetry::UntilLinkExpires`]), not while the connection stays
/// flagged: the withdrawal deletes the connection right after the claim, and
/// the athlete is owed the notice all the same.
pub async fn notify_grant_withdrawn(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    grant: &str,
) -> ReauthNotice {
    if is_mirror_backend(grant) || reconnect_target(grant).is_none() {
        return ReauthNotice::default();
    }
    let copy = if session_answers_for_grant(runtime.repos(), user_id, tenant_id, grant).await {
        if !writes_owed(runtime, user_id, tenant_id, grant).await
            || !garmin_seat_free(runtime).await
        {
            info!(
                user_id = %user_id,
                provider = %grant,
                "Withdrawn grant: the session beside it was signed in or already told; nothing sent"
            );
            return ReauthNotice::default();
        }
        NoticeCopy::GrantWrites
    } else {
        NoticeCopy::Reconnect
    };
    let mark = runtime
        .repos()
        .provider_connections
        .mark_needs_reauth(
            user_id,
            tenant_id,
            grant,
            Some(GRANT_WITHDRAWN),
            Timestamp::now(),
        )
        .await;
    match mark {
        Ok(ReauthMark::Flagged | ReauthMark::AlreadyFlagged) => {}
        Ok(ReauthMark::ReconnectedSince | ReauthMark::NoConnection) => {
            return ReauthNotice::default();
        }
        Err(e) => {
            warn!(
                user_id = %user_id,
                provider = %grant,
                error = %e,
                "Withdrawn grant: its connection could not be flagged; nothing sent"
            );
            return ReauthNotice::default();
        }
    }
    send_withdrawal_notice(runtime, user_id, tenant_id, grant, copy).await
}

/// Whether a seat of the server's Garmin client is free for an athlete
/// whose Garmin grant is being withdrawn.
///
/// Read before the withdrawal deletes the grant, so a grant that holds a
/// seat still counts as using it: a pool full only of the athlete's own
/// seat reads as full, and they are told nothing rather than sent to race
/// others for the seat their withdrawal frees. A client that is not
/// configured, or seats that cannot be counted, read as none free: the
/// athlete is never sent to an authorization that cannot start. The seat is
/// weighed again when the link is opened.
async fn garmin_seat_free(runtime: &Arc<dyn ToolRuntime>) -> bool {
    match garmin_seat_summary(
        runtime.repos().provider_connections.as_ref(),
        &runtime.config().oauth,
    )
    .await
    {
        Ok(summary) => summary.left() > 0,
        Err(e) => {
            info!(error = %e, "Withdrawn grant: Garmin's seats could not be counted; none free");
            false
        }
    }
}

/// Claim the first notice of the connection's current `needs_reauth`
/// transition. A claim that cannot be written reads as lost, so nothing is
/// sent: a second notice is worse than a late one the next failure sends.
async fn claim_notice(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> bool {
    runtime
        .repos()
        .provider_connections
        .claim_reauth_notification(user_id, tenant_id, provider)
        .await
        .unwrap_or_else(|e| {
            warn!(
                user_id = %user_id,
                provider = %provider,
                error = %e,
                "Reconnect notice: the notice claim failed; nothing sent"
            );
            false
        })
}

/// Send the chat half through the runtime's messaging notifier, and report how
/// many chats it reached (one at most); zero when messaging is not wired.
async fn send_chat_half(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    retry: ReauthRetry,
) -> usize {
    let Some(notifier) = runtime.backfill_notifier() else {
        return 0;
    };
    let chat_channels = notifier
        .push_reauth_to_chat(user_id, tenant_id, provider, retry)
        .await;
    info!(
        user_id = %user_id,
        provider = %provider,
        chat_channels,
        "Reconnect notice's chat half"
    );
    chat_channels
}

/// Flag a connection an attempt found dead, and send its reconnect notice.
///
/// Flips `(user_id, tenant_id, provider)` to `needs_reauth` for an attempt
/// that began at `attempt_started_at`, recording `reason`. The notice follows [`ReauthMark::AlreadyFlagged`] as well as
/// [`ReauthMark::Flagged`]: the claim inside [`notify_needs_reauth`] is what
/// keeps it to the notices a transition is owed, so a connection flagged by a
/// path that did not notify, or whose notice reached nobody, is told on the
/// next failure, and one already told is told again only as a due reminder. A
/// connection reconnected since the attempt began, or removed, is sent nothing.
///
/// # Errors
///
/// Returns the repository error when the flip itself cannot be written; no
/// notice is sent then.
pub async fn flag_needs_reauth(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    reason: &str,
    attempt_started_at: Timestamp,
) -> AppResult<(ReauthMark, ReauthNotice)> {
    let mark = runtime
        .repos()
        .provider_connections
        .mark_needs_reauth(
            user_id,
            tenant_id,
            provider,
            Some(reason),
            attempt_started_at,
        )
        .await?;
    let notice = match mark {
        ReauthMark::Flagged | ReauthMark::AlreadyFlagged => {
            notify_needs_reauth(runtime, user_id, tenant_id, provider).await
        }
        ReauthMark::ReconnectedSince | ReauthMark::NoConnection => ReauthNotice::default(),
    };
    Ok((mark, notice))
}

/// The `notification_type` of the notice's app half.
#[cfg(feature = "client-notifications")]
const NOTICE_TYPE: &str = "provider_needs_reauth";

/// How many of the athlete's newest system notifications are read to find the
/// row an earlier attempt stored.
#[cfg(feature = "client-notifications")]
const STANDING_ROW_LOOKBACK: u32 = 50;

/// The row an attempt at this notice stored since `owed_since`, if one stands.
/// A list that cannot be read answers `None`, and the notice is dispatched.
#[cfg(feature = "client-notifications")]
async fn standing_row(
    service: &NotificationService,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    owed_since: Timestamp,
) -> Option<Notification> {
    let (rows, _, _) = service
        .list_notifications(
            user_id,
            CommTenantId(tenant_id.as_uuid()),
            STANDING_ROW_LOOKBACK,
            0,
            Some(NotificationCategory::System.as_str()),
            false,
        )
        .await
        .inspect_err(|e| warn!(user_id = %user_id, error = %e, "Reconnect notice: the athlete's notifications could not be read"))
        .ok()?;
    rows.into_iter().find(|row| {
        row.notification_type == NOTICE_TYPE
            && row.created_at >= owed_since
            && data_field(row, "provider").and_then(JsonValue::as_str) == Some(provider)
    })
}

/// A field of a notification row's routing data.
#[cfg(feature = "client-notifications")]
fn data_field<'row>(row: &'row Notification, field: &str) -> Option<&'row JsonValue> {
    row.data.as_ref().and_then(|data| data.get(field))
}

/// What the row an earlier attempt stored makes of this one, or `None` when
/// the notice must be dispatched: a device registered since can be pushed.
///
/// A row the athlete read, opened or dismissed told them. A row their persona
/// withheld from push would be withheld again.
#[cfg(feature = "client-notifications")]
async fn answered_by_standing(
    service: &NotificationService,
    user_id: Uuid,
    tenant_id: TenantId,
    row: &Notification,
) -> Option<AppHalf> {
    if row.read_at.is_some() || row.opened_at.is_some() || row.dismissed_at.is_some() {
        return Some(AppHalf::Read);
    }
    if data_field(row, PERSONA_GATED_DATA_KEY).is_some() {
        return Some(AppHalf::NotReached);
    }
    let pushable = service
        .get_device_tokens(user_id, CommTenantId(tenant_id.as_uuid()))
        .await
        .inspect_err(|e| warn!(user_id = %user_id, error = %e, "Reconnect notice: the athlete's devices could not be read"))
        .is_ok_and(|devices| devices.iter().any(|device| device.updated_at > row.created_at));
    (!pushable).then_some(AppHalf::NotReached)
}

/// Dispatch the app half of the notice — a P1 push and the stored row on the
/// connections screen — and report what it came to.
///
/// P1: an expired connection blocks every downstream feature, so it outranks
/// advisories, but it is recoverable, not break-glass P0. A failed dispatch is
/// logged and reads as not suppressed: the pipeline did not decide against
/// the notice, so the chat half still goes out. With `owed_since`, a row an
/// earlier attempt stored since then is not stored again unless a device can
/// now be pushed ([`answered_by_standing`]).
#[cfg(feature = "client-notifications")]
async fn send_app_half(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    copy: NoticeCopy,
    owed_since: Option<Timestamp>,
) -> AppHalf {
    let Some(service) = runtime.notification_service() else {
        return AppHalf::NotReached;
    };
    if let Some(owed_since) = owed_since {
        if let Some(row) = standing_row(service, user_id, tenant_id, provider, owed_since).await {
            if let Some(answered) = answered_by_standing(service, user_id, tenant_id, &row).await {
                return answered;
            }
        }
    }
    let data = [
        ("type", NOTICE_TYPE),
        ("provider", provider),
        // Named through the shared vocabulary, not as a loose string: the
        // clients resolve `data.screen` to a surface through the same enum,
        // so a token nothing routes cannot be emitted here.
        ("screen", NotificationScreen::Connections.as_str()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), JsonValue::String(v.to_owned())))
    .collect();
    // The body names the provider as the user knows it: a mirror backend's
    // slug (`sciotte_trainingpeaks`) is internal.
    let brand = brand_name(runtime.provider_registry(), provider)
        .unwrap_or_else(|| user_facing_name(provider));
    let locale = resolve_user_locale(runtime.repos().users.as_ref(), user_id).await;
    let strings = runtime.messaging_strings_registry();
    let (title_key, body_key) = match copy {
        NoticeCopy::Reconnect => (
            KEY_NOTIFICATION_PROVIDER_REAUTH_TITLE,
            KEY_NOTIFICATION_PROVIDER_REAUTH_BODY,
        ),
        NoticeCopy::GrantWrites => (
            KEY_NOTIFICATION_PROVIDER_GRANT_WRITES_TITLE,
            KEY_NOTIFICATION_PROVIDER_GRANT_WRITES_BODY,
        ),
    };
    let request = DispatchRequest {
        user_id,
        tenant_id: CommTenantId(tenant_id.as_uuid()),
        category: NotificationCategory::System,
        notification_type: NOTICE_TYPE.to_owned(),
        title: strings.render(title_key, &locale, &[brand]),
        body: strings.render(body_key, &locale, &[brand]),
        data: Some(JsonValue::Object(data)),
        image_url: None,
        actions: None,
        bypass_frequency_cap: false,
        transport_policy: PushTransportPolicy::AnyTransport,
    };
    match service
        .dispatch_in_app_with_tier(&request, PushTier::P1)
        .await
    {
        Ok(DispatchOutcome::Delivered { devices, .. }) if devices > 0 => AppHalf::Reached,
        Ok(DispatchOutcome::Delivered { .. } | DispatchOutcome::PersistedNoDevices { .. }) => {
            AppHalf::NotReached
        }
        Ok(DispatchOutcome::Suppressed(SuppressionReason::CategoryDisabled)) => {
            AppHalf::Suppressed(Reach::Settled)
        }
        Ok(DispatchOutcome::Suppressed(
            SuppressionReason::QuietHours | SuppressionReason::FrequencyCapExceeded,
        )) => AppHalf::Suppressed(Reach::Nobody),
        Err(e) => {
            warn!("Failed to dispatch reauth push for user {user_id} provider {provider}: {e}");
            AppHalf::NotReached
        }
    }
}

/// The connection an auth-shaped failure of a `provider_slug` read names, or
/// `None` when `error` is not one.
///
/// The backend the error carries when it is one of `provider_slug`'s own
/// ([`backend_pair_for`]): a `garmin` read the athlete's username-and-password
/// session served fails as `sciotte_garmin`, and that is the connection to
/// flag, not the Garmin grant beside it. Any other slug (the service's unnamed
/// `sciotte`) falls back to `provider_slug`.
#[must_use]
pub(crate) fn refused_backend(error: &AppError, provider_slug: &str) -> Option<String> {
    let named = error.provider_auth_required_provider()?;
    let own = backend_pair_for(provider_slug).contains(&named);
    Some(if own { named } else { provider_slug.to_owned() })
}

/// Whether the user holds no token row for the session `mirror` in this
/// tenant. A row that cannot be read counts as held: a grant is never flagged
/// on a guess.
async fn holds_no_session(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    mirror: &str,
) -> bool {
    matches!(
        runtime
            .repos()
            .oauth_tokens
            .get_token(user_id, tenant_id, mirror)
            .await,
        Ok(None)
    )
}

/// [`flag_needs_reauth`] for the connection `refused` an attempt found dead,
/// recording `reason` and when the attempt began.
///
/// A mirror the athlete holds neither a connection nor a session for stands
/// for the connection of its pair they do hold: a read of a grant with no usable token goes to
/// the mirror's sign-in (`backend_resolver::read_plan`, carnet#1494), and the
/// grant's own row is the one that must read as needing the reconnect. A
/// flip that cannot be written is logged: the caller serves what it holds
/// either way.
pub(crate) async fn flag_refused(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    refused: &str,
    reason: &str,
    attempt_started_at: Timestamp,
) {
    let flagged = match flag_needs_reauth(
        runtime,
        user_id,
        tenant_id,
        refused,
        reason,
        attempt_started_at,
    )
    .await
    {
        Ok((ReauthMark::NoConnection, _))
            if is_mirror_backend(refused)
                && holds_no_session(runtime, user_id, tenant_id, refused).await =>
        {
            flag_needs_reauth(
                runtime,
                user_id,
                tenant_id,
                user_facing_name(refused),
                reason,
                attempt_started_at,
            )
            .await
            .map(|_| ())
        }
        other => other.map(|_| ()),
    };
    if let Err(e) = flagged {
        warn!(
            user_id = %user_id,
            provider = %refused,
            error = %e,
            "could not flag the refused connection"
        );
    }
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_core::constants::oauth_providers;
    use pierre_core::errors::AppError;
    use pierre_database::repositories::ReauthNoticeState;

    use super::{notice_due, refused_backend};

    /// The first notice, a reminder past day 3 and one past day 7, then
    /// silence, never two within two days.
    #[test]
    fn a_dead_connection_is_owed_a_first_notice_and_two_reminders() {
        let flagged = Timestamp::now();
        let day = |n: i64| flagged + Elapsed::days(n);
        let state = |told: Option<Timestamp>| ReauthNoticeState {
            flagged_at: Some(flagged),
            notified_at: told,
        };
        // Untold, it is owed from the flag however long ago that was.
        assert_eq!(notice_due(&state(None), flagged), Some(flagged));
        assert_eq!(notice_due(&state(None), day(30)), Some(flagged));
        // Told at the flag: nothing before day 3, owed from it, and from day
        // 7 when day 3 went unused.
        let told = flagged + Elapsed::seconds(1);
        assert_eq!(notice_due(&state(Some(told)), day(2)), None);
        assert_eq!(notice_due(&state(Some(told)), day(3)), Some(day(3)));
        assert_eq!(notice_due(&state(Some(told)), day(8)), Some(day(7)));
        // Reminded on day 3: next on day 7, and nothing after that one.
        assert_eq!(notice_due(&state(Some(day(3))), day(6)), None);
        assert_eq!(notice_due(&state(Some(day(3))), day(7)), Some(day(7)));
        assert_eq!(notice_due(&state(Some(day(7))), day(90)), None);
        // A first notice that went out late keeps the two-day gap.
        let late = flagged + Elapsed::hours(60);
        assert_eq!(notice_due(&state(Some(late)), day(4)), None);
        assert_eq!(
            notice_due(&state(Some(late)), day(5)),
            Some(late + Elapsed::days(2))
        );
    }

    /// The auth error names the backend that refused, which a `garmin`
    /// read's caller flags, prompts and mints its reconnect link for.
    #[test]
    fn a_garmin_read_the_session_refused_names_the_session() {
        let refused = AppError::provider_auth_required(oauth_providers::SCIOTTE_GARMIN);
        assert_eq!(
            refused_backend(&refused, oauth_providers::GARMIN).as_deref(),
            Some(oauth_providers::SCIOTTE_GARMIN),
            "bug: a refusal of Garmin's own session must name that session, not the grant"
        );
        // The service's unnamed slug is not one of Garmin's: the read's own
        // name stands.
        let unnamed = AppError::provider_auth_required("sciotte");
        assert_eq!(
            refused_backend(&unnamed, oauth_providers::GARMIN).as_deref(),
            Some(oauth_providers::GARMIN),
            "bug: a backend outside Garmin's pair must not be the one flagged"
        );
        let other = AppError::internal("boom");
        assert_eq!(
            refused_backend(&other, oauth_providers::GARMIN),
            None,
            "bug: an error that is no auth refusal must flag nothing"
        );
    }
}

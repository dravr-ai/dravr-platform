// ABOUTME: Auth-recovery stage — turns a provider re-auth signal into a minted, clickable reconnect offer
// ABOUTME: Owns the reply when nothing was served, joins an answer a sibling served, and rides any turn of a dead connection
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Provider re-auth recovery for the chat pipeline.
//!
//! Three signals reach this stage, and they differ in whether the athlete got
//! an answer and in where the signal came from.
//!
//! The hard one is `ToolLoopResult::pending_provider_auth_required`: the
//! multi-turn tool loop saw an `AppError::ProviderAuthRequired` during dispatch
//! (see [`pierre_tool_runtime::tool_execution`]) and exited with no reply, so
//! the reconnect message becomes the whole turn.
//!
//! The soft one is `ToolLoopResult::served_without_provider`: `get_activities`
//! answered the window from the athlete's healthy connections while the elected
//! one's token was dead. The reply is the model's own words over real data, and
//! the reconnect offer joins it rather than replacing it.
//!
//! The standing one comes from no tool: a connection of the athlete's is dead
//! and nothing serves its provider in its place ([`TurnConnections`]). It is
//! what a turn with no tool call, a guided walk or a post the platform composed
//! carries, and it yields to the other two ([`apply_dead_connection_offer`]).
//! Its sentence is never written into an athlete's stored turn: connection
//! state is re-derived every turn, and a sentence replayed from every one of
//! them is one the model learns to write itself.
//!
//! On the first two this stage:
//!
//! 1. Mints a one-time hosted-login URL via
//!    [`pierre_middleware::provider_link_token::mint_link_token`], reusing the
//!    same JWT-signed token shape that the channel-bot mint endpoint emits.
//! 2. Renders the matching
//!    [`pierre_contremaitre::messaging_strings`] key in the user's resolved
//!    locale, substituting the provider display name and the URL.
//! 3. Writes that copy into `ToolLoopResult::content` — replacing it on the hard
//!    signal so downstream stages (`post_process`, `persistence`) see a clean
//!    message instead of an empty string from the short-circuited tool loop,
//!    appending to it on the soft one so the athlete keeps the answer they were
//!    given — and returns the same prompt as a [`ReconnectPrompt`].
//!
//! The URL leaves here as a field, not only as a substring of a sentence. A
//! surface with [`crate::BlockSupport::reconnect_cta`] renders a control from
//! it — [`crate::build_envelope`] emits a [`crate::ReplyBlock::Reconnect`] and
//! says the sentence once, in the prose or beside the control — while a surface
//! without one gets the link in the sentence, autolinked where the transport
//! does that.
//!
//! Without this stage the user receives a generic "your connection expired"
//! message with no actionable path forward — exactly what triggered this
//! work in the first place.

use std::fmt;
use std::sync::Arc;

use tracing::{info, warn};
use uuid::Uuid;

use crate::envelope::{append_paragraph, ReplyBlockKind};
use crate::reconnect::ReconnectPrompt;
use crate::stages::dead_connection::TurnConnections;
use crate::surface_profile::SurfaceProfile;
use crate::turn::TurnInput;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_PROVIDER_REAUTH_REQUIRED, KEY_PROVIDER_REAUTH_REQUIRED_NO_LINK,
    KEY_PROVIDER_REAUTH_SERVED, KEY_PROVIDER_REAUTH_SERVED_NO_LINK,
};
use pierre_contremaitre::reauth_strings::{
    KEY_PROVIDER_REAUTH_FALLBACK_SERVED, KEY_PROVIDER_REAUTH_FALLBACK_SERVED_NO_LINK,
};
use pierre_core::constants::oauth::INTERVALS_ICU;
use pierre_core::models::{ConnectionType, TurnOrigin};
use pierre_database::repositories::{shorten_url, ShortLinkRepository};
use pierre_middleware::provider_link_token::{mint_connect_link_token, mint_hosted_signin_url};
use pierre_providers::{ai_scope, backend_resolver};
use pierre_services::provider_refresh::dead_connections;
use pierre_services::reply_attribution::garmin_attribution_lines;
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::context::{refuse_in_support_session, SUPPORT_SESSION};
use pierre_tool_runtime::implementations::connection::{
    is_notice_refusal, mint_oauth_authorize_url,
};
use pierre_tool_runtime::protocol::reauth_notice::new_sign_in_falls_back;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_loop_io::ToolLoopResult;

/// Inputs to [`apply_auth_recovery`].
///
/// Bundles the per-call dependencies so the function signature stays under
/// clippy's `too_many_arguments` ceiling without forcing callers to pass the
/// full [`crate::ChatPipelineContext`]. All fields are borrowed
/// references, so the struct is `Copy` and cheap to pass by value.
#[derive(Clone, Copy)]
pub struct AuthRecoveryDeps<'a> {
    /// JWT secret used to mint the hosted-login link token.
    pub admin_jwt_secret: &'a Arc<str>,
    /// Server base URL used to build the hosted-login redirect.
    pub base_url: &'a str,
    /// Localized messaging strings used to render the user-facing reply.
    pub messaging_strings_registry: &'a Arc<MessagingStringsRegistry>,
    /// Tool runtime used to mint a real OAuth authorization URL (WHOOP, …) for
    /// a provider with no mirror — a mirror's pair reconnects through its
    /// hosted-login mint.
    pub tool_runtime: &'a Arc<dyn ToolRuntime>,
    /// URL shortener store — wraps the dotty hosted-login link in a dot-free
    /// `<base>/r/<code>` so `WhatsApp` linkifies the whole reconnect link.
    pub short_links: &'a Arc<dyn ShortLinkRepository>,
}

impl fmt::Debug for AuthRecoveryDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthRecoveryDeps")
            .field("admin_jwt_secret", &"[REDACTED]")
            .field("base_url", &self.base_url)
            .field(
                "messaging_strings_registry",
                &self.messaging_strings_registry,
            )
            .finish_non_exhaustive()
    }
}

/// What [`apply_auth_recovery`] did to the turn.
#[derive(Debug)]
pub struct AuthRecovery {
    /// The reconnect offer to carry onto the envelope, as its own field.
    ///
    /// `None` when the stage did not fire at all, and also when minting failed:
    /// the reply then names the dropped provider in words, and no surface draws
    /// a control that goes nowhere.
    pub prompt: Option<ReconnectPrompt>,
    /// Whether the stage's copy is the finished turn, owing nothing below it.
    ///
    /// True on exactly one shape: the hard signal with a minted URL. Nothing
    /// answered the ask, `result.content` is replaced wholesale, and the
    /// localized message plus its link is the entire reply — platform text that
    /// must never be re-asked or post-processed as if it were model output.
    ///
    /// False on the soft signal, where the model's own answer survives
    /// underneath the offer and still owes every content-aware stage below.
    /// Also false on a hard signal whose mint failed: that reply names the
    /// dropped provider and carries no link, so it stays on the ordinary path
    /// and post-processing, the identity withhold included, gets its say over it.
    pub owns_reply: bool,
    /// Whether the reconnect copy took the whole reply, linked or not: a
    /// blanked turn, which no model words answered.
    pub replaced_reply: bool,
}

impl AuthRecovery {
    /// The stage did not fire: no provider needs reconnecting this turn.
    const fn inert() -> Self {
        Self {
            prompt: None,
            owns_reply: false,
            replaced_reply: false,
        }
    }
}

/// Which of the re-auth signals the turn is carrying.
enum ReconnectStanding {
    /// Nothing served the ask — the reply IS the reconnect message.
    Blank,
    /// A sibling connection answered — the offer joins that answer.
    Served,
    /// No read raised it: a connection of the athlete's is dead, whatever the
    /// turn did. The offer rides the reply and claims nothing about it.
    Dead,
}

impl ReconnectStanding {
    /// Which standing this turn is in, and the provider slug it names.
    ///
    /// The hard signal wins: a turn that raised both did not answer the ask the
    /// athlete actually made, so it still becomes the reconnect message.
    fn of(result: &ToolLoopResult) -> Option<(Self, String)> {
        if let Some(slug) = result.pending_provider_auth_required.clone() {
            return Some((Self::Blank, slug));
        }
        result
            .served_without_provider
            .clone()
            .map(|slug| (Self::Served, slug))
    }

    /// The sentence of this standing for `display_name`, with `url` in it when
    /// there is one to write. `grant_stands_in` words a served turn whose
    /// provider's own live grant answered for its dead session: the provider
    /// still syncs for now (carnet#1494), so the copy never says the answer
    /// came from the athlete's other accounts.
    ///
    /// A served turn and a dead connection's read the same: the reply beside
    /// either may draw on other accounts, on the dead connection's own stored
    /// rows, on what the athlete said or on nothing, so the sentence says only
    /// that nothing new arrives and asks for the reconnect.
    fn sentence(
        &self,
        strings: &MessagingStringsRegistry,
        locale: &str,
        display_name: &str,
        grant_stands_in: bool,
        url: Option<&str>,
    ) -> String {
        let (linked_key, bare_key) = match (self, grant_stands_in) {
            (Self::Blank, _) => (
                KEY_PROVIDER_REAUTH_REQUIRED,
                KEY_PROVIDER_REAUTH_REQUIRED_NO_LINK,
            ),
            (Self::Served, false) | (Self::Dead, _) => (
                KEY_PROVIDER_REAUTH_SERVED,
                KEY_PROVIDER_REAUTH_SERVED_NO_LINK,
            ),
            (Self::Served, true) => (
                KEY_PROVIDER_REAUTH_FALLBACK_SERVED,
                KEY_PROVIDER_REAUTH_FALLBACK_SERVED_NO_LINK,
            ),
        };
        url.map_or_else(
            || strings.render(bare_key, locale, &[display_name]),
            |url| strings.render(linked_key, locale, &[display_name, url]),
        )
    }

    /// Whether the reconnect copy REPLACES `result.content` rather than joining
    /// it. Governs delivery alone — whether the finished reply then short-
    /// circuits the stages below is [`AuthRecovery::owns_reply`], which a failed
    /// mint answers differently.
    const fn replaces_reply(&self) -> bool {
        matches!(self, Self::Blank)
    }
}

/// Apply provider re-auth recovery in place.
///
/// On the hard signal (`result.pending_provider_auth_required`) mint a
/// hosted-login URL and replace `result.content` with the localized reply. On
/// the soft one (`result.served_without_provider`) mint the same URL and append
/// the localized offer to the answer the model already wrote.
///
/// The returned [`AuthRecovery`] carries the prompt for the envelope and, in
/// [`AuthRecovery::owns_reply`], says whether the turn is finished here: a
/// caller skips LLM-content-aware post-processing (text guardrails, claim
/// verification) exactly when the reply is a blanked turn's minted platform
/// text, and runs the whole chain on everything else.
///
/// A shared room ([`TurnInput::is_direct_message`] false) gets the linkless
/// sentence naming the dropped provider; the user-scoped login link is
/// DM-only.
pub async fn apply_auth_recovery(
    deps: AuthRecoveryDeps<'_>,
    input: &TurnInput,
    profile: &SurfaceProfile,
    result: &mut ToolLoopResult,
) -> AuthRecovery {
    let Some((standing, provider_slug)) = ReconnectStanding::of(result) else {
        return AuthRecovery::inert();
    };

    let Some(user_id) = parse_turn_user_id(&input.user_id) else {
        return AuthRecovery::inert();
    };

    let locale = profile.locale.as_str();
    let display_name =
        backend_resolver::brand_name(deps.tool_runtime.provider_registry(), &provider_slug)
            .unwrap_or(&provider_slug)
            .to_owned();
    // A dead session its provider's live grant keeps syncing is worded as
    // such: the answer is still that provider's.
    let grant_stands_in = backend_resolver::fallback_grant(
        deps.tool_runtime.repos(),
        user_id,
        input.tool_tenant_id,
        &provider_slug,
    )
    .await
    .is_some();
    let strings = deps.messaging_strings_registry.as_ref();
    let replaces_reply = standing.replaces_reply();
    let sentence =
        |url: Option<&str>| standing.sentence(strings, locale, &display_name, grant_stands_in, url);

    // A shared room never receives the link. The minted URL is a hosted login
    // scoped to ONE member's `(user, tenant, provider)`, and a room reply is
    // read — and tappable — by every member: another member landing on it
    // reaches the asker's provider reconnect, an account-integrity hazard.
    // The room gets the same sentence a failed mint renders, naming which
    // provider dropped; the athlete picks the actual link up in their own DM
    // or in the app, where the mint path below is unchanged.
    //
    // Nor does a caller outside Dravr's own surfaces: an agent is not the
    // athlete, and the link signs in as them.
    let served_externally = served_externally();
    if !input.is_direct_message || served_externally {
        info!(
            user_id = %user_id,
            provider = %provider_slug,
            locale = %locale,
            replaces_reply,
            served_externally,
            "auth_recovery_room_link_suppressed: the reply's reader gets the linkless \
             reconnect sentence; the user-scoped link is for the athlete's own DM"
        );
        return deliver_linkless_sentence(&sentence(None), replaces_reply, result);
    }

    // Minting can fail — a tenant with no OAuth credentials configured, or the
    // mint endpoint refusing. Returning early on that left the turn with no
    // content at all, and the athlete was told « je n'ai pas réussi à formuler
    // une réponse » when what was actually wrong was a disconnected provider.
    // Which provider dropped is most of the answer; the link is the
    // convenience, so its absence costs the link and not the message. On a
    // served turn it costs even less: the answer is already written, and this
    // only appends the sentence naming what dropped.
    let minted = mint_offer_url(&deps, &provider_slug, user_id, input, profile).await;
    let Some(url) = minted else {
        warn!(
            user_id = %user_id,
            provider = %provider_slug,
            locale = %locale,
            replaces_reply,
            "auth_recovery: no reconnect URL to offer; telling the athlete which provider dropped"
        );
        return deliver_linkless_sentence(&sentence(None), replaces_reply, result);
    };

    // A reconnect offer is either a control or a link in the sentence, never
    // both: where the surface draws the control, the sentence names the
    // provider and stops there, so the athlete is handed one thing to tap
    // instead of a raw URL repeated beside it. A surface without the control
    // keeps the link inline, because there it is the only way to reach the
    // offer.
    //
    // A blanked turn's reply IS the reconnect message, so a chat channel,
    // whose control is a second message after it, keeps the link in it too.
    let control_draws_the_link = control_draws_the_link(profile)
        && (!replaces_reply || profile.render.blocks.reconnect_sentence);
    let text = sentence((!control_draws_the_link).then_some(url.as_str()));

    info!(
        user_id = %user_id,
        provider = %provider_slug,
        locale = %locale,
        replaces_reply,
        control_draws_the_link,
        "auth_recovery: emitting reconnect offer in chat reply"
    );

    deliver(result, &text, replaces_reply);
    AuthRecovery {
        prompt: Some(ReconnectPrompt {
            provider: provider_slug,
            display_name,
            url,
            text,
        }),
        owns_reply: replaces_reply,
        replaced_reply: replaces_reply,
    }
}

/// Whether the surface hands the athlete the offer's link as a control.
const fn control_draws_the_link(profile: &SurfaceProfile) -> bool {
    profile.render.renders(ReplyBlockKind::Reconnect) && profile.render.blocks.action_buttons
}

/// Whether the turn is served over a transport that is not Dravr's own: an
/// agent is not the athlete, and the link signs in as them.
fn served_externally() -> bool {
    ai_scope::declared_transport().is_some_and(|served| !served.is_first_party())
}

/// Whether a turn may put a reconnect offer in front of its reader unasked:
/// the athlete themselves, alone with the agent on one of Dravr's own
/// surfaces, about their own data.
///
/// A shared room, another caller, a coach in an athlete's data, a post about a
/// coach's roster and an admin's support session are shown none: nobody there
/// asked for the provider, and the connection is not theirs to reconnect. A
/// read that fails on it there keeps its linkless sentence
/// ([`apply_auth_recovery`]).
pub(crate) fn offers_unasked(input: &TurnInput, seat: TurnSeat) -> bool {
    let in_support_session = SUPPORT_SESSION
        .try_with(Option::is_some)
        .unwrap_or_default();
    input.is_direct_message
        && seat == TurnSeat::Subject
        && !served_externally()
        && !in_support_session
}

/// The offer a turn carries for a dead connection of its athlete's
/// ([`TurnConnections::offered`]), or `None` when it owes none.
///
/// `None` too when the connection came back during the turn, and when no link
/// can be minted: the agent is still told which provider is disconnected.
pub(crate) async fn dead_connection_offer(
    deps: AuthRecoveryDeps<'_>,
    input: &TurnInput,
    profile: &SurfaceProfile,
    connections: &TurnConnections,
) -> Option<ReconnectPrompt> {
    let dead = connections.offered()?;
    let user_id = parse_turn_user_id(&input.user_id)?;
    // Read again only for an athlete who had a dead connection at turn start:
    // a tool may have read it since, and the athlete may have signed in.
    let still_dead = dead_connections(
        deps.tool_runtime.repos(),
        deps.tool_runtime.provider_registry(),
        user_id,
        input.tool_tenant_id,
    )
    .await
    .iter()
    .any(|connection| connection.names(&dead.backend));
    if !still_dead {
        return None;
    }
    let display_name =
        backend_resolver::brand_name(deps.tool_runtime.provider_registry(), &dead.backend)
            .unwrap_or_else(|| dead.provider())
            .to_owned();
    let Some(url) = mint_offer_url(&deps, &dead.backend, user_id, input, profile).await else {
        warn!(
            user_id = %user_id,
            provider = %dead.backend,
            "auth_recovery: no reconnect URL for a dead connection; the turn carries no offer"
        );
        return None;
    };
    let text = ReconnectStanding::Dead.sentence(
        deps.messaging_strings_registry,
        &profile.locale,
        &display_name,
        false,
        (!control_draws_the_link(profile)).then_some(url.as_str()),
    );
    info!(
        user_id = %user_id,
        provider = %dead.backend,
        locale = %profile.locale,
        "auth_recovery: the turn carries the reconnect offer of a dead connection"
    );
    Some(ReconnectPrompt {
        provider: dead.backend.clone(),
        display_name,
        url,
        text,
    })
}

/// Give a turn no read raised a signal on the offer of its athlete's dead
/// connection.
///
/// A signal of the turn's own wins, so a reply never carries two offers. The
/// reply is left as it is — [`crate::build_envelope`] lays the offer out
/// beside it — save an athlete's turn that came back empty, whose stored row
/// would otherwise be a control and no words.
pub(crate) async fn apply_dead_connection_offer(
    deps: AuthRecoveryDeps<'_>,
    input: &TurnInput,
    profile: &SurfaceProfile,
    connections: &TurnConnections,
    result: &mut ToolLoopResult,
) -> Option<ReconnectPrompt> {
    if ReconnectStanding::of(result).is_some() {
        return None;
    }
    let prompt = dead_connection_offer(deps, input, profile, connections).await?;
    if input.origin.persists_user_row() && result.content.trim().is_empty() {
        deliver(result, &prompt.text, false);
    }
    Some(prompt)
}

/// `content` as a post the platform composed stores it: with the sentence of
/// the turn's offer.
///
/// The athlete opens a post from its stored row, which carries no reconnect
/// block, so the sentence is written there. An athlete's own turn is left as
/// it is. Called once the post is admitted, so the sentence neither makes a
/// report that has nothing to say look like one that does, nor answers for the
/// grounding the post needs. The closing attribution, when there is one, stays
/// last: the reply's charts read it there.
pub(crate) fn with_posted_offer(
    strings: &MessagingStringsRegistry,
    origin: TurnOrigin,
    content: String,
    offer: Option<&ReconnectPrompt>,
) -> String {
    let Some(offer) = offer.filter(|_| !origin.persists_user_row()) else {
        return content;
    };
    if content.contains(&offer.text) {
        return content;
    }
    let lines = garmin_attribution_lines(strings);
    let (body, closing) = lines
        .closing_line(&content)
        .and_then(|line| Some((content.trim_end().strip_suffix(line)?, line)))
        .unwrap_or((content.as_str(), ""));
    let mut posted = body.trim_end().to_owned();
    append_paragraph(&mut posted, &offer.text);
    append_paragraph(&mut posted, closing);
    posted
}

/// The turn's user id as a UUID, or `None` after logging why the mint is
/// skipped.
///
/// The tool loop produced a recoverable signal, but nothing can be minted
/// without a valid user UUID — the caller falls back to the LLM path so the
/// user at least sees the upstream error variant.
fn parse_turn_user_id(raw: &str) -> Option<Uuid> {
    match Uuid::parse_str(raw) {
        Ok(uuid) => Some(uuid),
        Err(e) => {
            warn!(
                user_id = %raw,
                error = %e,
                "auth_recovery: invalid user_id UUID, skipping mint"
            );
            None
        }
    }
}

/// Deliver the linkless reconnect sentence and keep the turn on the ordinary
/// path — shared by the shared-room arm and the failed-mint arm, whose log
/// lines stay at their call sites.
///
/// No [`ReconnectPrompt`]: there is no URL for a surface to draw a control
/// around, and a control that goes nowhere is worse than the sentence.
/// `owns_reply: false` whichever standing this is: a linkless sentence is not
/// a finished turn — post-processing, with its identity withhold, content
/// blocks and guardrails, is what shapes a reply the
/// short-circuit hands out verbatim.
fn deliver_linkless_sentence(
    sentence: &str,
    replaces_reply: bool,
    result: &mut ToolLoopResult,
) -> AuthRecovery {
    deliver(result, sentence, replaces_reply);
    AuthRecovery {
        prompt: None,
        owns_reply: false,
        replaced_reply: replaces_reply,
    }
}

/// Put the reconnect copy into the reply, the way this standing calls for.
///
/// A blanked turn's reply is REPLACED: nothing served the ask, so the tool loop
/// left the content empty and there are no model words to keep. A served turn's
/// copy is APPENDED as its own paragraph below the answer — that answer is the
/// athlete's data, and discarding it to say a connection dropped is the very
/// blanking the served path exists to avoid.
fn deliver(result: &mut ToolLoopResult, message: &str, replaces_reply: bool) {
    if replaces_reply {
        message.clone_into(&mut result.content);
        return;
    }
    let answer = result.content.trim_end();
    result.content = if answer.is_empty() {
        message.to_owned()
    } else {
        format!("{answer}\n\n{message}")
    };
}

/// The URL the reconnect offer for `provider_slug` carries.
///
/// The connect picker for a new connection whose sign-in falls back to its
/// provider's OAuth ([`new_sign_in_falls_back`]) — the picker carries that
/// fallback, the bare sign-in page does not — else the provider's own
/// reconnect ([`mint_reconnect_url`]).
async fn mint_offer_url(
    deps: &AuthRecoveryDeps<'_>,
    provider_slug: &str,
    user_id: Uuid,
    input: &TurnInput,
    profile: &SurfaceProfile,
) -> Option<String> {
    // An admin acting as the athlete is handed no link: it signs in as them
    // after the support session ends (carnet#1634). The refusal is audited,
    // and the athlete reads the linkless sentence a failed mint renders.
    refuse_in_support_session(
        deps.tool_runtime.repos().admin_audit.as_ref(),
        user_id,
        "mint a provider connection link",
    )
    .await
    .ok()?;
    if new_sign_in_falls_back(
        deps.tool_runtime,
        user_id,
        input.tool_tenant_id,
        provider_slug,
    )
    .await
    {
        mint_connect_picker_url(deps, user_id, input, profile).await
    } else {
        mint_reconnect_url(deps, provider_slug, user_id, input, profile).await
    }
}

/// The hosted connect picker for this user, shortened, or `None` after
/// logging why it could not be minted.
///
/// Used for an OAuth provider whose notice is outstanding: the picker shows
/// the notice and carries its acceptance onto the OAuth start. And for a new
/// connection whose sign-in falls back to its provider's OAuth.
async fn mint_connect_picker_url(
    deps: &AuthRecoveryDeps<'_>,
    user_id: Uuid,
    input: &TurnInput,
    profile: &SurfaceProfile,
) -> Option<String> {
    mint_hosted_connect_url(deps, "/providers/connect", user_id, input, profile).await
}

/// The hosted connect page at `page_path` (the picker, or a provider's own
/// page under it) for this user, authed by a connect link-token and
/// shortened, or `None` after logging why it could not be minted.
async fn mint_hosted_connect_url(
    deps: &AuthRecoveryDeps<'_>,
    page_path: &str,
    user_id: Uuid,
    input: &TurnInput,
    profile: &SurfaceProfile,
) -> Option<String> {
    let tenant_id = input.tool_tenant_id.as_uuid();
    let token = match mint_connect_link_token(
        user_id,
        tenant_id,
        profile.surface.as_str(),
        None,
        deps.admin_jwt_secret,
    ) {
        Ok(token) => token,
        Err(e) => {
            warn!(
                user_id = %user_id,
                error = %e,
                "auth_recovery: failed to mint connect link token"
            );
            return None;
        }
    };
    let full_url = format!(
        "{}{page_path}?token={}",
        deps.base_url,
        urlencoding::encode(&token)
    );
    Some(
        shorten_url(
            deps.short_links.as_ref(),
            deps.base_url,
            &full_url,
            &tenant_id.to_string(),
            &user_id.to_string(),
        )
        .await,
    )
}

/// Mint the reconnect URL for `provider_slug`.
///
/// Every provider with a mirror reconnects through the Dravr-hosted sign-in
/// of that mirror ([`backend_resolver::reconnect_target`]): a dead session and
/// a dead Strava or Garmin grant alike, never the grant's OAuth
/// (carnet#1494). An Intervals.icu link made with a pasted API key gets the
/// hosted Intervals.icu page, whose key form relinks it. Any other OAuth
/// provider (WHOOP, an authorized Intervals.icu, …) gets its real
/// authorization URL plus a persisted CSRF state row, unless its notice is
/// outstanding for the account: then the hosted connect picker, which shows
/// it. Returns `None` (fall back to the LLM path) on failure.
async fn mint_reconnect_url(
    deps: &AuthRecoveryDeps<'_>,
    provider_slug: &str,
    user_id: Uuid,
    input: &TurnInput,
    profile: &SurfaceProfile,
) -> Option<String> {
    if let Some(target) = backend_resolver::reconnect_target(provider_slug) {
        return mint_hosted_login_url(deps, provider_slug, target, user_id, input, profile).await;
    }

    if relinks_with_api_key(deps, provider_slug, user_id, input).await {
        info!(
            user_id = %user_id,
            provider = %provider_slug,
            "auth_recovery: API-key link, offering the hosted Intervals.icu key form"
        );
        return mint_hosted_connect_url(
            deps,
            &format!("/providers/connect/{INTERVALS_ICU}"),
            user_id,
            input,
            profile,
        )
        .await;
    }

    mint_oauth_reconnect_url(deps, provider_slug, user_id, input, profile).await
}

/// The Dravr-hosted login (email + password) for the session-read mirror whose
/// login `target` names, shortened, or `None` after logging why it could not
/// be minted — the same short-TTL link-token mint the channel bots use.
async fn mint_hosted_login_url(
    deps: &AuthRecoveryDeps<'_>,
    provider_slug: &str,
    target: &str,
    user_id: Uuid,
    input: &TurnInput,
    profile: &SurfaceProfile,
) -> Option<String> {
    let full_url = match mint_hosted_signin_url(
        deps.base_url,
        user_id,
        input.tool_tenant_id.as_uuid(),
        target,
        profile.surface.as_str(),
        deps.admin_jwt_secret,
    ) {
        Ok(url) => url,
        Err(e) => {
            warn!(
                user_id = %user_id,
                provider = %provider_slug,
                error = %e,
                "auth_recovery: failed to mint hosted-login token"
            );
            return None;
        }
    };
    // Shorten to a dot-free `<base>/r/<code>` so WhatsApp keeps the whole
    // link tappable; degrades to the full URL if the store write fails.
    Some(
        shorten_url(
            deps.short_links.as_ref(),
            deps.base_url,
            &full_url,
            &input.tool_tenant_id.as_uuid().to_string(),
            &user_id.to_string(),
        )
        .await,
    )
}

/// Whether the athlete's dead `provider_slug` link is relinked with an API
/// key rather than an authorization: an Intervals.icu connection the athlete
/// made by pasting their key (`ConnectionType::Manual`).
///
/// A coach links Intervals.icu with their key because only the key reads the
/// athletes they coach; an OAuth grant would silently cost them that roster,
/// so their reconnect must never be an authorization URL. When the link's
/// kind cannot be read, the answer is `true` as well: the hosted Intervals.icu
/// page offers the authorization beside the key form, so it reconnects either
/// kind.
async fn relinks_with_api_key(
    deps: &AuthRecoveryDeps<'_>,
    provider_slug: &str,
    user_id: Uuid,
    input: &TurnInput,
) -> bool {
    if provider_slug != INTERVALS_ICU {
        return false;
    }
    match deps
        .tool_runtime
        .repos()
        .provider_connections
        .get_for_user(user_id, Some(input.tool_tenant_id))
        .await
    {
        Ok(connections) => connections
            .iter()
            .any(|c| c.provider == INTERVALS_ICU && c.connection_type == ConnectionType::Manual),
        Err(e) => {
            warn!(
                user_id = %user_id,
                provider = %provider_slug,
                error = %e,
                "auth_recovery: could not read how the link was made, offering the hosted page"
            );
            true
        }
    }
}

/// The reconnect URL for an OAuth provider with no mirror: its authorization
/// URL, or the hosted connect picker while the provider's notice is
/// outstanding.
async fn mint_oauth_reconnect_url(
    deps: &AuthRecoveryDeps<'_>,
    provider_slug: &str,
    user_id: Uuid,
    input: &TurnInput,
    profile: &SurfaceProfile,
) -> Option<String> {
    match mint_oauth_authorize_url(
        deps.tool_runtime.as_ref(),
        user_id,
        input.tool_tenant_id,
        provider_slug,
        None,
    )
    .await
    {
        Ok((url, _state)) => Some(url),
        // The provider's notice (WHOOP's owner authorization) is outstanding
        // for this account, and a chat link cannot carry its acceptance: the
        // reconnect goes through the hosted connect picker, which shows the
        // notice with its box before the provider's authorization page.
        Err(e) if is_notice_refusal(&e) => {
            info!(
                user_id = %user_id,
                provider = %provider_slug,
                "auth_recovery: provider notice outstanding, offering the hosted connect picker"
            );
            mint_connect_picker_url(deps, user_id, input, profile).await
        }
        Err(e) => {
            warn!(
                user_id = %user_id,
                provider = %provider_slug,
                error = %e,
                "auth_recovery: failed to mint OAuth authorization URL"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::messaging_strings::{
        MessagingStringsRegistry, KEY_REPLY_GARMIN_ATTRIBUTION,
    };
    use pierre_core::models::{PostPurpose, TurnOrigin};

    use super::with_posted_offer;
    use crate::reconnect::ReconnectPrompt;

    fn offer() -> ReconnectPrompt {
        ReconnectPrompt {
            provider: "sciotte_garmin".to_owned(),
            display_name: "Garmin".to_owned(),
            url: "https://dravr.test/r/abc".to_owned(),
            text: "Reconnect Garmin.".to_owned(),
        }
    }

    /// The attribution is read off a stored reply's last line, so a post's
    /// sentence goes ahead of it.
    #[test]
    fn a_posts_sentence_goes_ahead_of_its_closing_attribution() {
        let strings = MessagingStringsRegistry::new();
        let line = strings.get(KEY_REPLY_GARMIN_ATTRIBUTION, "en");
        let posted = with_posted_offer(
            &strings,
            TurnOrigin::Platform(PostPurpose::Routine),
            format!("Good week.\n\n{line}"),
            Some(&offer()),
        );
        assert_eq!(posted, format!("Good week.\n\nReconnect Garmin.\n\n{line}"));
    }

    /// An athlete's own turn is stored as the agent wrote it.
    #[test]
    fn an_athletes_turn_is_stored_without_the_sentence() {
        let strings = MessagingStringsRegistry::new();
        let stored = with_posted_offer(
            &strings,
            TurnOrigin::Athlete,
            "Good week.".to_owned(),
            Some(&offer()),
        );
        assert_eq!(stored, "Good week.");
    }
}

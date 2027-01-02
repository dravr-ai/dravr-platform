// ABOUTME: ServerCommitmentReporter — delivers a swept commitment verdict back to the athlete
// ABOUTME: A group promise is answered in its group; otherwise where every routine's message goes
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Binary-side implementation of [`CommitmentReporter`].
//!
//! The sweep in `pierre_services::commitment_sweep` decides *what* the verdict
//! is; this words it and says it. It lives in `pierre-server` because that is
//! where the routine delivery is.
//!
//! ## Where it goes
//!
//! A promise made in a group's chat is answered in that chat, where the
//! group heard it, whenever the chat can take a message nobody asked for
//! (carnet#1951). The athlete's notification door does not hold it: the door
//! chooses between the athlete's own app and their DMs, and a group's chat is
//! neither. A verdict counted from data a provider keeps to Dravr's members
//! (Garmin's) never reaches a group's chat, whose readers the chat app
//! decides (carnet#1170): it goes where every other verdict goes.
//!
//! Every other verdict goes where every routine's message goes: it is said
//! through [`say_to_one`] in the place [`Destination::resolve`] picks. The
//! athlete's notification door decides first, then the DM they last wrote
//! from while its window is open, then any other open DM, then their own
//! thread in the app, with a push. A `WhatsApp` or Messenger chat whose
//! 24-hour window closed is never written to: Meta refuses the send, so the
//! verdict lands in the app instead. The message is stored in the
//! conversation it was said in, as a routine's is.
//!
//! ## What the athlete actually reads
//!
//! Composed from the verdict's numbers and the sanitized sport slug through the
//! localized string registry — never from the stored statement, and never from
//! anything a provider supplied. The sweep reads activity data, which is a
//! tainted source; an activity titled with an injection payload can move a
//! count, and moving a count is all it can ever do.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_COMMITMENT_ACTIVITY_ANY, KEY_COMMITMENT_MET,
    KEY_COMMITMENT_MISSED, KEY_COMMITMENT_PARTIAL,
};
use pierre_core::models::{PostPurpose, TenantId};
use pierre_database::repositories::SessionChat;
use pierre_memory::commitments::{Commitment, CommitmentOutcome};
use pierre_providers::ai_scope::{self, Provenance};
use pierre_services::commitment_sweep::CommitmentReporter;
use pierre_services::legal_acceptance::send_held;
use pierre_services::locale::resolve_channel_locale;
use pierre_services::messaging_broadcast::{resolve_linked_targets, LinkedChannelTarget};
use serde_json::Value;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::backfill_delivery::{ChannelDelivery, ResolvedRoute};
use crate::services::messaging_ingress::block_render::RenderedReply;
use crate::services::platform_post::PostSurface;
use crate::services::post_delivery::{say_to_one, Destination, PostAthlete, Said};

/// Route label reported on the `commitment.reported` notify event when the
/// verdict landed in the app rather than on a chat.
const PUSH_ROUTE: &str = "push";

/// Delivers commitment verdicts back to the athlete.
pub struct ServerCommitmentReporter {
    /// The composition root the routine delivery reads: the athlete's DMs,
    /// their door, their thread, the strings and the push. Shared with the
    /// routine firing that builds the reporter and outlives it.
    resources: Arc<ServerContext>,
    /// Adapter resolver (config-driven in production, faked in tests). Shared
    /// with the backfill notifier so both outbound paths build channels the
    /// same way.
    resolver: Arc<dyn AdapterResolver>,
}

impl fmt::Debug for ServerCommitmentReporter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerCommitmentReporter")
            .finish_non_exhaustive()
    }
}

impl ServerCommitmentReporter {
    /// Build the reporter for one firing over `resources`, sending through
    /// `resolver`'s adapters.
    #[must_use]
    pub fn new(resources: Arc<ServerContext>, resolver: Arc<dyn AdapterResolver>) -> Self {
        Self {
            resources,
            resolver,
        }
    }

    /// The localized strings the verdict is worded from.
    fn strings(&self) -> &MessagingStringsRegistry {
        &self.resources.mcp.messaging_strings_registry
    }

    /// Render the verdict body from counts alone.
    fn compose(&self, commitment: &Commitment, locale: &str) -> String {
        let completed = commitment.completed_sessions.unwrap_or(0).to_string();
        let target = commitment.target_sessions.to_string();
        // The sport slug is bounded to `[a-z0-9_]` at write time; when the
        // commitment counts any activity there is no slug to name, so a
        // localized generic noun stands in.
        let activity = commitment
            .sport
            .clone()
            .unwrap_or_else(|| self.strings().get(KEY_COMMITMENT_ACTIVITY_ANY, locale));

        match commitment.outcome {
            Some(CommitmentOutcome::Met) => self.strings().render(
                KEY_COMMITMENT_MET,
                locale,
                &[&completed, &target, &activity],
            ),
            Some(CommitmentOutcome::Partial) => self.strings().render(
                KEY_COMMITMENT_PARTIAL,
                locale,
                &[&completed, &target, &activity],
            ),
            // A verdict with no outcome cannot happen — the sweep writes both in
            // one statement — but reading it as "missed" would accuse the
            // athlete on the strength of a bug.
            Some(CommitmentOutcome::Missed) | None => {
                self.strings()
                    .render(KEY_COMMITMENT_MISSED, locale, &[&target, &activity])
            }
        }
    }

    /// The group chat `commitment` was made in, when that chat can take a
    /// message nobody asked for at `now`. `None` for a promise made in a DM
    /// or the app, for a group whose session is gone (the athlete left, or
    /// reset the thread), for a verdict counted from data kept to Dravr's
    /// members, and for a group whose window is closed.
    ///
    /// Ingress files a group's session and conversation under the tenant of
    /// the bot in the chat, so every member reads one transcript, while the
    /// commitment carries the athlete's own tenant. The bots that can hold
    /// the chat are the ones holding the athlete's links: the session is
    /// looked for under each of their tenants in turn, each read scoped to
    /// its tenant.
    async fn open_group_chat(
        &self,
        commitment: &Commitment,
        athlete: PostAthlete,
        now: Timestamp,
    ) -> Option<GroupChat> {
        let conversation_id = commitment.conversation_id.as_deref()?;
        let messaging = self.resources.common.repos.messaging.as_ref();
        let links = resolve_linked_targets(messaging, athlete.user_id).await;
        let mut searched: Vec<TenantId> = Vec::with_capacity(links.len());
        for link in &links {
            if searched.contains(&link.tenant_id) {
                continue;
            }
            searched.push(link.tenant_id);
            match messaging
                .get_session_by_pierre_conversation_id(link.tenant_id, conversation_id)
                .await
            {
                Ok(Some(session)) => {
                    return self
                        .answerable_group(
                            commitment,
                            &links,
                            link.tenant_id,
                            athlete.user_id,
                            &session,
                            now,
                        )
                        .await;
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(error = %e, "commitment verdict: the promise's messaging session is unreadable under one of the athlete's bots");
                }
            }
        }
        None
    }

    /// The group chat `session`, filed under `tenant_id`, names, when it is
    /// one and the verdict may be said there at `now`; `links` are the
    /// athlete `user_id`'s, one of which holds their id on the group's
    /// channel.
    async fn answerable_group(
        &self,
        commitment: &Commitment,
        links: &[LinkedChannelTarget],
        tenant_id: TenantId,
        user_id: Uuid,
        session: &Value,
        now: Timestamp,
    ) -> Option<GroupChat> {
        // The chat as the ingress recorded it on the turn the promise was
        // made in (carnet#1422). A session no turn has stamped is not known
        // to be a group, so it is not answered as one.
        let chat =
            SessionChat::from_column(session.get("is_direct_message").and_then(Value::as_bool));
        if chat != SessionChat::Room {
            return None;
        }
        // The sweep stamped the verdict with the consent keys of the sessions
        // it counted. Garmin's terms keep its data, and anything derived from
        // it, out of a chat people with no Dravr account read (carnet#1170).
        if ai_scope::names_members_only(&commitment.ai_consent_sources) {
            info!(
                "commitment verdict: counted from data kept to Dravr's members; it goes where a routine's message goes, not to the group"
            );
            return None;
        }
        let route =
            ResolvedRoute::of_session(&self.resources.common.repos, session, tenant_id, user_id)
                .await?;
        // A group's sessions, one per member, share its conversation, so the
        // one read may be another member's: the athlete's own id on the
        // channel comes from their link.
        let athlete_channel_id = links
            .iter()
            .find(|link| link.tenant_id == tenant_id && link.channel_type == route.channel_type)?
            .recipient_id
            .clone();
        if !route.window_open(now) {
            info!(
                channel = %route.channel_str,
                "commitment verdict: the group's window is closed; it goes where a routine's message goes"
            );
            return None;
        }
        Some(GroupChat {
            route,
            tenant_id,
            athlete_channel_id,
        })
    }

    /// Say the verdict in `group`'s chat, in the language the athlete set
    /// for that channel. Answers the channel it went out on.
    ///
    /// A part the channel fails is queued for the retry worker, as every
    /// proactive notice's is, so the verdict counts as said: telling it again
    /// at the next firing would say it twice. Nothing is stored in the
    /// group's conversation: the verdict never was.
    async fn say_in_group(
        &self,
        commitment: &Commitment,
        athlete: PostAthlete,
        group: GroupChat,
    ) -> String {
        let repos = &self.resources.common.repos;
        let locale = resolve_channel_locale(
            repos.messaging.as_ref(),
            repos.users.as_ref(),
            group.tenant_id,
            &group.route.channel_str,
            &group.athlete_channel_id,
            Some(athlete.user_id),
        )
        .await;
        let reply = RenderedReply::plain(self.compose(commitment, &locale));
        let channel = group.route.channel_str.clone();
        let delivery = ChannelDelivery {
            repos,
            resolver: self.resolver.as_ref(),
            purpose: PostPurpose::Routine.as_str(),
        };
        // The group's session lives under the bot's tenant, so a failed part
        // is recorded there, beside the group's transcript.
        if delivery
            .send(group.route, athlete.user_id, group.tenant_id, reply, None)
            .await
        {
            info!(channel = %channel, "commitment verdict delivered to the group chat the promise was made in");
        }
        channel
    }
}

/// The group chat a promise was made in, ready to be answered.
struct GroupChat {
    /// The route to the group's chat.
    route: ResolvedRoute,
    /// The tenant the group's session is filed under: the bot's.
    tenant_id: TenantId,
    /// The athlete's own id on the group's channel, which keys their
    /// language there.
    athlete_channel_id: String,
}

/// What a verdict was derived from: the sessions it counted. The message it
/// is said in carries their transport policy and AI-consent keys, as a
/// model's reply about the same data would.
fn verdict_provenance(commitment: &Commitment) -> Provenance {
    let provenance = Provenance::new();
    if commitment.transport_policy.is_first_party_only() {
        provenance.mark();
    }
    for source in &commitment.ai_consent_sources {
        provenance.note_consent_source(source);
    }
    provenance
}

#[async_trait]
impl CommitmentReporter for ServerCommitmentReporter {
    async fn report(&self, commitment: &Commitment) -> Option<String> {
        let athlete = PostAthlete {
            user_id: Uuid::parse_str(&commitment.user_id).ok()?,
            tenant_id: TenantId::parse_str(&commitment.tenant_id).ok()?,
        };
        // Held for the Terms (carnet#1081): no verdict goes out, the group's
        // chat included, and the sweep holds it for a later pass.
        if send_held(&self.resources.common.repos, athlete.user_id).await {
            debug!(user_id = %athlete.user_id, "commitment verdict held: the account owes the Terms");
            return None;
        }
        let now = Timestamp::now();
        if let Some(group) = self.open_group_chat(commitment, athlete, now).await {
            return Some(self.say_in_group(commitment, athlete, group).await);
        }
        let destination = Destination::resolve(&self.resources, athlete, now).await;
        let provenance = verdict_provenance(commitment);
        let said = Said {
            purpose: PostPurpose::Routine,
            provenance: &provenance,
        };
        let text = |locale: &str| Some(self.compose(commitment, locale));
        let surface = say_to_one(
            &self.resources,
            self.resolver.as_ref(),
            athlete,
            destination,
            &text,
            said,
        )
        .await?;
        Some(match surface {
            PostSurface::Channel(channel) => channel.to_string(),
            PostSurface::InApp => PUSH_ROUTE.to_owned(),
        })
    }
}

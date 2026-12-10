// ABOUTME: The link a hosted success page opens to take the athlete back to the chat they came from
// ABOUTME: Resolved by the server from the tenant's channel config; this crate only asks for it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The success page's way back to the chat it was opened from (carnet#2061).
//!
//! A chat's sign-in can finish in another browser than the chat's: on a
//! phone the provider's app takes the OAuth consent and returns to the
//! default browser. The success page there cannot close itself back into the
//! chat, so it offers a button that opens the tenant's own bot in the chat's
//! app.
//!
//! Which bot that is lives in the tenant's channel config and, for Telegram
//! and `WhatsApp`, behind the platform's API: the server resolves it, the
//! same way it resolves a linking URL. A channel or tenant with no bot to
//! open gets no button, never a guessed one.
//!
//! The success pages are public, so the tenant a success URL names is signed
//! by the server with the channel ([`chat_return_signature`]): a URL someone
//! wrote by hand, naming a tenant and a chat of their choosing, gets no
//! button, and a Dravr page never sends an athlete to a bot the server did
//! not send them from.

use std::fmt;

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use pierre_core::models::TenantId;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// What the signature covers before the tenant and the channel, so it can
/// never be read as any other signature made with the same secret.
const SIGNATURE_DOMAIN: &[u8] = b"dravr.chat-return.v1";

/// Resolves the link that opens a tenant's bot in a chat's app.
#[async_trait]
pub trait ChatReturn: fmt::Debug + Send + Sync {
    /// The link that opens `tenant_id`'s bot in `channel`'s app (a
    /// `https://t.me/<bot>` for Telegram), or `None` when that channel has
    /// no bot the server can name for the tenant.
    async fn chat_url(&self, tenant_id: TenantId, channel: &str) -> Option<String>;
}

/// The signature a success URL carries beside `tenant` for its way back to
/// `channel`: hex HMAC-SHA256 under `secret`, the server's admin JWT secret.
///
/// Empty only when the secret cannot key an HMAC, which no secret does, and
/// an empty signature verifies nothing.
pub(crate) fn chat_return_signature(secret: &str, tenant: &str, channel: &str) -> String {
    keyed(secret, tenant, channel)
        .map_or_else(String::new, |mac| hex::encode(mac.finalize().into_bytes()))
}

/// The HMAC over the signature's domain, `tenant` and `channel`, each
/// separated so no pair of values can be read as another.
fn keyed(secret: &str, tenant: &str, channel: &str) -> Option<HmacSha256> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    for part in [SIGNATURE_DOMAIN, tenant.as_bytes(), channel.as_bytes()] {
        mac.update(&part.len().to_be_bytes());
        mac.update(part);
    }
    Some(mac)
}

/// The link back to `channel` for the tenant a success URL names, when the
/// server signed that tenant and channel and can resolve a bot: `None` for a
/// missing tenant, a missing or wrong signature, a server without messaging,
/// or a channel with no bot to open.
pub(crate) async fn chat_url_for(
    chat_return: Option<&dyn ChatReturn>,
    secret: &str,
    tenant: Option<&str>,
    signature: Option<&str>,
    channel: &str,
) -> Option<String> {
    let tenant = tenant?;
    let signature = hex::decode(signature?).ok()?;
    keyed(secret, tenant, channel)?
        .verify_slice(&signature)
        .ok()?;
    let tenant_id = TenantId::parse_str(tenant).ok()?;
    chat_return?.chat_url(tenant_id, channel).await
}

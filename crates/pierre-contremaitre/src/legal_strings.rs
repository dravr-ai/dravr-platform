// ABOUTME: Catalogue keys of the chat card that asks a messaging athlete to accept the Terms, and of its hosted page's done state
// ABOUTME: A direct message gets the card with a one-hour link; a group gets a line with no user-scoped link (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Keys of the Terms card in messaging (carnet#1081, stage 2).
//!
//! An athlete whose account owes an acceptance of the Terms and the Privacy
//! Policy is refused their chat turns. In a direct message the refusal is a
//! card whose button opens the hosted accept page, minted for that athlete
//! alone; a group gets [`KEY_LEGAL_CARD_GROUP`], which names no link, since
//! anyone in the room could open one. The page is
//! `hosted.legalAccept.*`, plus the done state keyed here.
//!
//! Every key is plain text with no placeholders. A button label stays within
//! the 20 characters a `WhatsApp` `cta_url` button holds.

/// Key: the card's title. Never empty: Slack and Messenger reject an empty
/// card title, which fails the whole send.
pub const KEY_LEGAL_CARD_TITLE: &str = "messaging.legal.title";

/// Key: the card's body, which asks the athlete to read the Terms and the
/// Privacy Policy and agree, by the button below.
pub const KEY_LEGAL_CARD_PROMPT: &str = "messaging.legal.prompt";

/// Key: the card's button, which opens the hosted accept page.
pub const KEY_LEGAL_CARD_BUTTON: &str = "messaging.legal.button";

/// Key: the group reply, which asks the athlete to agree and to send the bot
/// a direct message for the link.
pub const KEY_LEGAL_CARD_GROUP: &str = "messaging.legal.group";

/// Key: the hosted accept page's heading once the athlete agreed.
pub const KEY_HOSTED_LEGAL_ACCEPT_DONE_TITLE: &str = "hosted.legalAccept.doneTitle";

/// Key: the hosted accept page's line once the athlete agreed, which sends
/// them back to their chat.
pub const KEY_HOSTED_LEGAL_ACCEPT_DONE_BODY: &str = "hosted.legalAccept.doneBody";

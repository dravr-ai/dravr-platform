// ABOUTME: Catalogue keys of passkey enrolment: the hosted add-a-passkey page, the confirmation email and the passkey-added email
// ABOUTME: Every key here is rendered by the server in the athlete's locale; the in-app notice keys live with the notification events

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Keys of passkey enrolment (carnet#1849).
//!
//! A signed-in athlete asks to add a passkey (or to recover with a new one);
//! the account address gets a single-use link, which opens the hosted page
//! that runs the registration. A passkey added that way approves outside
//! access only after a 24 h hold, and a second email says it was added.
//! `{0}`, where a key has it, is the passkey's name; `{1}` the time it was
//! added.

// ── The hosted page ──

/// Key: "Add a passkey" No format placeholders.
pub const KEY_PASSKEY_ENROL_TITLE: &str = "passkeys.enrol.title";
/// Key: "Add a passkey to your Dravr account. …" No format placeholders.
pub const KEY_PASSKEY_ENROL_INTRO: &str = "passkeys.enrol.intro";
/// Key: "Add a new passkey to your Dravr account. Once it is added, your
/// other passkeys are removed." No format placeholders.
pub const KEY_PASSKEY_ENROL_INTRO_RECOVER: &str = "passkeys.enrol.introRecover";
/// Key: "It can approve access for apps outside Dravr after 24 hours." No
/// format placeholders.
pub const KEY_PASSKEY_ENROL_HOLD_NOTE: &str = "passkeys.enrol.holdNote";
/// Key: "Passkey name" No format placeholders.
pub const KEY_PASSKEY_ENROL_NAME_LABEL: &str = "passkeys.enrol.nameLabel";
/// Key: "Add passkey" No format placeholders.
pub const KEY_PASSKEY_ENROL_ADD: &str = "passkeys.enrol.addButton";
/// Key: "Waiting for your device…" No format placeholders.
pub const KEY_PASSKEY_ENROL_WORKING: &str = "passkeys.enrol.working";
/// Key: "The passkey was not added. …" No format placeholders.
pub const KEY_PASSKEY_ENROL_FAILED: &str = "passkeys.enrol.failed";
/// Key: "This browser cannot create passkeys. …" No format placeholders.
pub const KEY_PASSKEY_ENROL_UNSUPPORTED: &str = "passkeys.enrol.unsupported";
/// Key: "Passkey added" No format placeholders.
pub const KEY_PASSKEY_ENROL_DONE_TITLE: &str = "passkeys.enrol.doneTitle";
/// Key: "Your passkey was added. …" No format placeholders.
pub const KEY_PASSKEY_ENROL_DONE_BODY: &str = "passkeys.enrol.doneBody";
/// Key: "Back to Settings" No format placeholders.
pub const KEY_PASSKEY_ENROL_BACK_TO_SETTINGS: &str = "passkeys.enrol.backToSettings";
/// Key: "This link no longer works" No format placeholders.
pub const KEY_PASSKEY_ENROL_LINK_INVALID_TITLE: &str = "passkeys.enrol.linkInvalidTitle";
/// Key: "The link is invalid, expired or already used. …" No format
/// placeholders.
pub const KEY_PASSKEY_ENROL_LINK_INVALID_BODY: &str = "passkeys.enrol.linkInvalidBody";
/// Key: "Passkeys are not available on this server." No format placeholders.
pub const KEY_PASSKEY_ENROL_UNAVAILABLE: &str = "passkeys.enrol.unavailable";

// ── The confirmation email, before a passkey is added ──

/// Key: "Confirm adding a passkey to Dravr" No format placeholders.
pub const KEY_PASSKEY_EMAIL_REQUEST_SUBJECT: &str = "passkeys.email.request.subject";
/// Key: "Confirm recovering your Dravr passkey" No format placeholders.
pub const KEY_PASSKEY_EMAIL_REQUEST_SUBJECT_RECOVER: &str = "passkeys.email.request.subjectRecover";
/// Key: "Someone asked to add a passkey to your Dravr account." No format
/// placeholders.
pub const KEY_PASSKEY_EMAIL_REQUEST_BODY: &str = "passkeys.email.request.body";
/// Key: "Someone asked to add a new passkey to your Dravr account and to
/// remove the others." No format placeholders.
pub const KEY_PASSKEY_EMAIL_REQUEST_BODY_RECOVER: &str = "passkeys.email.request.bodyRecover";
/// Key: "Add the passkey" No format placeholders.
pub const KEY_PASSKEY_EMAIL_REQUEST_BUTTON: &str = "passkeys.email.request.button";
/// Key: "This link works once and expires in 1 hour." No format placeholders.
pub const KEY_PASSKEY_EMAIL_REQUEST_EXPIRY: &str = "passkeys.email.request.expiry";
/// Key: "If this wasn't you, ignore this email: nothing changes." No format
/// placeholders.
pub const KEY_PASSKEY_EMAIL_REQUEST_NOT_YOU: &str = "passkeys.email.request.notYou";

// ── The email after a passkey was added ──

/// Key: "A passkey was added to your Dravr account" No format placeholders.
pub const KEY_PASSKEY_EMAIL_ADDED_SUBJECT: &str = "passkeys.email.added.subject";
/// Key: "The passkey “`{0}`” was added to your account on `{1}`."
pub const KEY_PASSKEY_EMAIL_ADDED_BODY: &str = "passkeys.email.added.body";
/// Key: "It can approve access for apps outside Dravr only after 24 hours.
/// Until then you can cancel it in Settings." No format placeholders.
pub const KEY_PASSKEY_EMAIL_ADDED_HOLD: &str = "passkeys.email.added.hold";
/// Key: "If this wasn't you, cancel it now and change your password." No
/// format placeholders.
pub const KEY_PASSKEY_EMAIL_ADDED_NOT_YOU: &str = "passkeys.email.added.notYou";
/// Key: "Review your passkeys" No format placeholders.
pub const KEY_PASSKEY_EMAIL_ADDED_BUTTON: &str = "passkeys.email.added.button";

// ── The consent screen's passkey confirmation ──
//
// A step-up or an agent-write approval is confirmed with a passkey on the
// consent screen. Each key here is rendered there, in the athlete's locale.

/// Key: "Approving this needs your passkey. When you choose Allow, …" No
/// format placeholders.
pub const KEY_PASSKEY_APPROVAL_PROMPT: &str = "passkeys.approval.prompt";
/// Key: "Your passkey did not confirm this. Choose Allow to try again." No
/// format placeholders.
pub const KEY_PASSKEY_APPROVAL_FAILED: &str = "passkeys.approval.failed";
/// Key: "This browser cannot use passkeys. …" No format placeholders.
pub const KEY_PASSKEY_APPROVAL_UNSUPPORTED: &str = "passkeys.approval.unsupported";
/// Key: "Approving this needs a passkey, and your account has none yet. …"
/// No format placeholders.
pub const KEY_PASSKEY_APPROVAL_NONE: &str = "passkeys.approval.none";
/// Key: "Add a passkey in Settings" No format placeholders.
pub const KEY_PASSKEY_APPROVAL_ADD_LINK: &str = "passkeys.approval.addLink";
/// Key: "Your new passkey can approve this from `{0}`. …" `{0}` is when its
/// hold ends, in the athlete's zone.
pub const KEY_PASSKEY_APPROVAL_HELD: &str = "passkeys.approval.held";
/// Key: "Approving this needs a passkey, and passkeys are not available on
/// this server." No format placeholders.
pub const KEY_PASSKEY_APPROVAL_UNAVAILABLE: &str = "passkeys.approval.unavailable";
/// Key: "Waiting for your device…" on the consent screen, in its formal
/// register. No format placeholders.
pub const KEY_PASSKEY_APPROVAL_WORKING: &str = "passkeys.approval.working";

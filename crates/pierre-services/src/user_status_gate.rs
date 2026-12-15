// ABOUTME: Maps account-status and Terms refusals to the catalogue keys a chat or a hosted page shows
// ABOUTME: The policy gate itself lives in pierre_auth::user_status::enforce_user_status
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # User status messaging-key mapper
//!
//! Companion to [`pierre_auth::user_status::enforce_user_status`] (which returns
//! the structured [`AppError`] for non-active accounts). This module owns the
//! translation from [`ErrorCode::AccountPending`] / [`ErrorCode::AccountSuspended`]
//! to the contremaitre [`pierre_contremaitre::messaging_strings`] registry keys,
//! so messaging-ingress callers (Telegram, WhatsApp, Discord, Slack, Messenger)
//! can render a localized template instead of the bare HTTP error envelope.
//! [`admission_refusal_key`] does the same for a hosted page a chat link
//! opens, and names a [`pierre_contremaitre::hosted_strings`] key for an
//! account that owes the Terms.
//!
//! Kept in `pierre-server` because the messaging-strings registry itself lives
//! here. HTTP middleware never touches this mapper — it lets the [`AppError`]
//! flow through to the standard error response.

use pierre_core::errors::ErrorCode;

use pierre_contremaitre::hosted_strings::KEY_HOSTED_ERROR_LEGAL_REQUIRED;
use pierre_contremaitre::messaging_strings::{
    KEY_ACCOUNT_PENDING, KEY_ACCOUNT_SUSPENDED, KEY_NO_PROVIDER_CONNECTED, KEY_QUOTA_EXCEEDED,
    KEY_RATE_LIMITED,
};

/// Resolve the messaging-strings key for an account-status error.
///
/// Returns the translation key that messaging-ingress callers should render
/// through [`pierre_contremaitre::messaging_strings::MessagingStringsRegistry`]
/// when [`pierre_auth::user_status::enforce_user_status`] returns the
/// corresponding [`pierre_core::errors::AppError`]. Returns `None` for error
/// codes unrelated to account status so callers can fall through to the
/// generic-error channel reply.
#[must_use]
pub const fn messaging_key_for_status(code: ErrorCode) -> Option<&'static str> {
    match code {
        ErrorCode::AccountPending => Some(KEY_ACCOUNT_PENDING),
        ErrorCode::AccountSuspended => Some(KEY_ACCOUNT_SUSPENDED),
        ErrorCode::NoProviderConnected => Some(KEY_NO_PROVIDER_CONNECTED),
        ErrorCode::RateLimitExceeded => Some(KEY_RATE_LIMITED),
        ErrorCode::QuotaExceeded => Some(KEY_QUOTA_EXCEEDED),
        _ => None,
    }
}

/// Resolve the catalogue key a hosted page shows a refused account.
///
/// The refusal comes from the admission gate
/// ([`pierre_auth::user_status::admit_account`]): a pending or suspended
/// account reads the words its chat is refused with, and one that owes the
/// Terms reads words written for a page, which send the athlete to a direct
/// message for the card (carnet#1081).
///
/// A hosted page reached from a chat link shows these instead of acting for
/// the account. Returns `None` for any other error, which the page answers as
/// a link it cannot open.
#[must_use]
pub const fn admission_refusal_key(code: ErrorCode) -> Option<&'static str> {
    match code {
        ErrorCode::AccountPending | ErrorCode::AccountSuspended => messaging_key_for_status(code),
        ErrorCode::LegalAcceptanceRequired => Some(KEY_HOSTED_ERROR_LEGAL_REQUIRED),
        _ => None,
    }
}

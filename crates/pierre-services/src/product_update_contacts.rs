// ABOUTME: Keeps each person's Resend contact in line with their What's New email choice: one segment, or no contact
// ABOUTME: Best effort from every path that changes the choice; a failed call never fails the write that caused it (carnet#2017)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What's New's Resend contacts (carnet#2017).
//!
//! A person who chose an email is a Resend contact in exactly one segment,
//! `<frequency>-<group>` (`weekly-fr`), carrying their first name and the
//! properties `locale` (the group) and `role` (`athlete` or `coach`). Only
//! they are: turning the email off deletes the contact, as deleting the
//! account does, so Resend keeps no one who does not get these emails
//! (carnet#2017, the launch conditions of the privacy edit).
//!
//! Resend has no call that takes a contact out of one segment, so a sync of
//! a person who chose an email deletes the contact and creates it again in
//! the segment their choice names: a frequency or language change moves
//! them, and nothing leaves them in two.
//!
//! [`sync_contact`] runs after every write of the choice (Settings, the ask,
//! a sign-up or invitation box, an account reset) and after a reader's
//! language changes ([`sync_reader_contact`]), and
//! [`ProductUpdateContacts::forget`] after an account deletion. Both are best effort: the choice is stored
//! whatever Resend answers, a failure is logged with the user id alone, and
//! `POST /admin/whats-new/contacts/sync` repairs what a failure left behind.
//!
//! The webhook that reports an unsubscribe syncs too, which deletes the
//! contact; Resend reports that as `contact.deleted`, which the webhook
//! ignores.

use std::collections::BTreeMap;
use std::fmt;

use dravr_tronc::notifications::{ResendClient, ResendContact, ResendError};
use pierre_config::environment::ServerConfig;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::api_inner_client;
use pierre_core::models::{ProductUpdateEmailFrequency, ProductUpdateLocaleGroup, User};
use pierre_database::RepositoryRegistry;
use tracing::warn;
use uuid::Uuid;

use crate::coach_roster::{roster_access, RosterAccess};

/// What one sync did to a person's contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContactSync {
    /// The contact is subscribed, in the segment this key names.
    Subscribed {
        /// The segment key, e.g. `weekly-fr`.
        segment: String,
    },
    /// The email is off and the contact Resend held was deleted.
    Removed,
    /// The email is off and Resend holds no contact: nothing to do.
    NotHeld,
    /// The account is gone: nothing to do.
    NoAccount,
}

/// Each person's Resend contact, kept in line with their choice.
#[derive(Clone)]
pub struct ProductUpdateContacts {
    /// The Resend API, under the server's key.
    client: ResendClient,
    /// Segment key (`weekly-fr`) to Resend segment id.
    segments: BTreeMap<String, String>,
}

impl fmt::Debug for ProductUpdateContacts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProductUpdateContacts")
            .field("segments", &self.segments.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl ProductUpdateContacts {
    /// The contacts of this deployment: `None` when it sends no Resend mail
    /// (no `RESEND_API_KEY`, or CI mode) or names no segment.
    #[must_use]
    pub fn from_config(config: &ServerConfig) -> Option<Self> {
        let api_key = config.resend_sending_key()?;
        let email = &config.product_updates_email;
        if email.segments.is_empty() {
            return None;
        }
        let client = ResendClient::with_api_origin(
            api_inner_client().clone(),
            api_key,
            email.resend_api_origin.clone(),
        )
        .ok()?;
        Some(Self {
            client,
            segments: email.segments.clone(),
        })
    }

    /// Bring `user_id`'s contact in line with their stored choice.
    ///
    /// # Errors
    /// A database error when the account or the choice cannot be read; an
    /// invalid-input error when the segment the choice names is not
    /// configured; an external-service error when Resend refuses a call.
    pub async fn sync(&self, repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<ContactSync> {
        let Some(user) = repos.users.get_global(user_id).await? else {
            return Ok(ContactSync::NoAccount);
        };
        let choice = repos.product_updates.get(user_id).await?;
        let group = ProductUpdateLocaleGroup::of(&user.locale);
        let Some(segment) = group.segment_key(choice.email_frequency) else {
            return match self.client.delete_contact(&user.email).await {
                Ok(_) => Ok(ContactSync::Removed),
                Err(e) if is_not_found(&e) => Ok(ContactSync::NotHeld),
                Err(e) => Err(refused("delete the contact", &e)),
            };
        };
        let segment_id = self.segments.get(&segment).ok_or_else(|| {
            AppError::invalid_input(format!(
                "RESEND_PRODUCT_UPDATES_SEGMENTS names no {segment} segment"
            ))
        })?;
        self.forget(&user.email).await?;
        let contact = subscribed_contact(&user, group, role(repos, user_id).await, segment_id);
        self.client
            .create_contact(&contact)
            .await
            .map_err(|e| refused("create the contact", &e))?;
        Ok(ContactSync::Subscribed { segment })
    }

    /// Delete the contact `email`, if Resend holds one.
    ///
    /// # Errors
    /// An external-service error when Resend refuses the delete.
    pub async fn forget(&self, email: &str) -> AppResult<()> {
        match self.client.delete_contact(email).await {
            Ok(_) => Ok(()),
            Err(e) if is_not_found(&e) => Ok(()),
            Err(e) => Err(refused("delete the contact", &e)),
        }
    }
}

/// Sync `user_id`'s contact when this deployment sends What's New by email,
/// logging a failure with the user id alone. Never fails the caller, whose
/// write already stands.
pub async fn sync_contact(config: &ServerConfig, repos: &RepositoryRegistry, user_id: Uuid) {
    let contacts = ProductUpdateContacts::from_config(config);
    sync_contact_through(contacts.as_ref(), repos, user_id).await;
}

/// [`sync_contact`] through the `contacts` a caller already holds: nothing
/// when it holds none.
pub async fn sync_contact_through(
    contacts: Option<&ProductUpdateContacts>,
    repos: &RepositoryRegistry,
    user_id: Uuid,
) {
    let Some(contacts) = contacts else {
        return;
    };
    if let Err(e) = contacts.sync(repos, user_id).await {
        warn!(
            user_id = %user_id,
            error = %e,
            "What's New contact not synced; POST /admin/whats-new/contacts/sync repairs it"
        );
    }
}

/// [`sync_contact`] for a change that moves a reader's contact and no one
/// else's (their language): a person whose email is off, or whose choice
/// cannot be read, costs no Resend call.
pub async fn sync_reader_contact(config: &ServerConfig, repos: &RepositoryRegistry, user_id: Uuid) {
    let reads_email = repos
        .product_updates
        .get(user_id)
        .await
        .is_ok_and(|choice| choice.email_frequency != ProductUpdateEmailFrequency::Off);
    if reads_email {
        sync_contact(config, repos, user_id).await;
    }
}

/// The contact of a person who chose an email, in `segment_id`.
fn subscribed_contact(
    user: &User,
    group: ProductUpdateLocaleGroup,
    role: &str,
    segment_id: &str,
) -> ResendContact {
    let mut contact = ResendContact::new(user.email.clone())
        .with_unsubscribed(false)
        .with_property("locale", group.as_str())
        .with_property("role", role)
        .with_segment(segment_id);
    if let Some(name) = first_name(user) {
        contact = contact.with_first_name(name);
    }
    contact
}

/// `coach` for a person who coaches by the one coach rule, `athlete`
/// otherwise, and for an account whose groups cannot be read.
async fn role(repos: &RepositoryRegistry, user_id: Uuid) -> &'static str {
    match roster_access(repos, user_id).await {
        Ok(RosterAccess::Granted(_)) => "coach",
        Ok(_) => "athlete",
        Err(e) => {
            warn!(user_id = %user_id, error = %e, "What's New contact: groups unreadable; synced as an athlete");
            "athlete"
        }
    }
}

/// The first word of the person's display name, when they gave one.
fn first_name(user: &User) -> Option<&str> {
    user.display_name
        .as_deref()
        .and_then(|name| name.split_whitespace().next())
}

/// Whether Resend answered that it holds no such contact.
const fn is_not_found(error: &ResendError) -> bool {
    matches!(error, ResendError::Api { status: 404, .. })
}

/// The error for a Resend call that failed. Resend's answer body can echo
/// the address, so only its status is kept.
pub(crate) fn refused(action: &str, error: &ResendError) -> AppError {
    let reason = match error {
        ResendError::Api { status, .. } => format!("Resend answered HTTP {status}"),
        ResendError::MissingApiKey => "no Resend API key".to_owned(),
        _ => "Resend could not be reached".to_owned(),
    };
    AppError::external_service("Resend", format!("could not {action}: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_name_is_the_first_word_of_the_display_name() {
        let mut user = User::new("reader@example.test".to_owned(), String::new(), None);
        assert_eq!(
            first_name(&user),
            None,
            "bug: a nameless account got a name"
        );
        user.display_name = Some("  Jeanne Mance ".to_owned());
        assert_eq!(
            first_name(&user),
            Some("Jeanne"),
            "bug: the first name is not the first word"
        );
    }

    #[test]
    fn a_refusal_keeps_the_status_and_never_the_body() {
        let error = ResendError::Api {
            status: 422,
            body: "reader@example.test is invalid".to_owned(),
        };
        let message = refused("create the contact", &error).to_string();
        assert!(
            message.contains("HTTP 422") && !message.contains("reader@example.test"),
            "bug: the refusal lost its status or carries the address: {message}"
        );
        assert!(
            is_not_found(&ResendError::Api {
                status: 404,
                body: String::new()
            }),
            "bug: a 404 is not read as a contact Resend does not hold"
        );
    }
}

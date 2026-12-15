// ABOUTME: Keeps each person's Resend contact in line with their What's New email choice, or none while the Terms hold the account
// ABOUTME: Best effort from every path that changes the choice; a failed call never fails the write that caused it (carnet#2017)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What's New's Resend contacts (carnet#2017).
//!
//! A person who chose an email is a Resend contact in their language's
//! segment (`fr`, or `en` for everyone else), subscribed to the weekly topic
//! when they chose weekly and opted out of it when they chose launches only
//! (carnet#2042). The contact carries their first name and the properties
//! `locale` (the group) and `role` (`athlete` or `coach`). Only they are:
//! turning the email off deletes the contact, as deleting the account does,
//! so Resend keeps no one who does not get these emails (carnet#2017, the
//! launch conditions of the privacy edit).
//!
//! A sync of a person who chose an email deletes the contact and creates it
//! again with the segment and topic subscription their choice names: one
//! path for a frequency change and a language change alike, and nothing
//! leaves them in two segments. Resend sends no topic event for a contact
//! created with its topics, so a sync never reads back as a reader's own
//! change. Syncs run concurrently from every path, so each one reads the
//! choice again once it has written the contact, and writes again when the
//! choice moved meanwhile, so the last write follows the last choice; a
//! choice still moving after [`SYNC_WRITES`] writes leaves no contact, and a
//! failure the repair writes again.
//!
//! An account no tenant holds can record no consent receipt, so an opt-out
//! Resend reports for it could not be stored: it is kept no contact, as
//! though its email were off.
//!
//! An account refused for the Terms ([`send_held`], carnet#1081) is kept no
//! contact the same way: the broadcast is a proactive send, and a Resend
//! segment broadcast can only be held at its membership. Its choice is kept,
//! and the sync that follows its acceptance writes the contact back. The hold
//! is part of what a contact is written from, so a sync that ran while the
//! acceptance landed writes again.
//!
//! [`sync_contact`] runs after every write of the choice (Settings, the ask,
//! a sign-up or invitation box, an account reset), and after a reader's
//! language changes or an acceptance of the Terms is recorded
//! ([`sync_reader_contact`]), and
//! [`ProductUpdateContacts::forget`] after an account deletion. Both are
//! best effort: the choice is stored whatever Resend answers, and a failure
//! is logged with the user id alone. `POST /admin/whats-new/contacts/sync`
//! runs [`ProductUpdateContacts::repair`]: it syncs every account that chose
//! an email, then lists the contacts Resend holds in the language segments
//! and deletes each one no account owns (an account deleted while Resend
//! refused the delete), so a contact the database lost track of is repaired
//! too (carnet#2054).
//!
//! The webhook that reports an unsubscribe or a weekly topic opt-out syncs
//! too once it has stored the narrower choice; Resend reports the sync as
//! `contact.deleted` and `contact.created`, which the webhook ignores.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use dravr_tronc::notifications::{
    ResendClient, ResendContact, ResendError, ResendTopicSubscription,
};
use pierre_config::environment::ServerConfig;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::api_inner_client;
use pierre_core::models::{ProductUpdateEmailFrequency, ProductUpdateLocaleGroup, TenantId, User};
use pierre_database::RepositoryRegistry;
use serde::Serialize;
use tracing::warn;
use uuid::Uuid;

use crate::coach_roster::{roster_access, RosterAccess};
use crate::legal_acceptance::send_held;

/// How many times one sync writes the contact: each write after the first
/// follows a choice that moved while the previous one ran. A choice still
/// moving after the last write leaves no contact, and a failure to repair.
const SYNC_WRITES: usize = 3;

/// What one sync did to a person's contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContactSync {
    /// The contact is subscribed, in the segment this key names.
    Subscribed {
        /// The segment key, the language group: `fr` or `en`.
        segment: String,
    },
    /// The email is off, or the account is held for the Terms, and the
    /// contact Resend held was deleted.
    Removed,
    /// The email is off, or the account is held for the Terms, and Resend
    /// holds no contact: nothing to do.
    NotHeld,
    /// The account is gone: nothing to do.
    NoAccount,
}

/// How many accounts the repair reads from the database at a time.
const REPAIR_PAGE: i64 = 200;

/// What [`ProductUpdateContacts::repair`] did, one count per outcome.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ContactRepair {
    /// Contacts now subscribed in their segment.
    pub subscribed: usize,
    /// Contacts deleted, since their person's email is off or their account
    /// is held for the Terms.
    pub removed: usize,
    /// People Resend holds no contact of, or whose account is gone.
    pub not_held: usize,
    /// Contacts in a language segment that no account owns, deleted.
    pub orphans_removed: usize,
    /// Syncs, deletes or segment reads Resend refused; each is logged.
    pub failed: usize,
}

impl ContactRepair {
    /// Count the outcome of one sync of `user_id`.
    fn count(&mut self, user_id: Uuid, outcome: AppResult<ContactSync>) {
        match outcome {
            Ok(ContactSync::Subscribed { .. }) => self.subscribed += 1,
            Ok(ContactSync::Removed) => self.removed += 1,
            Ok(ContactSync::NotHeld | ContactSync::NoAccount) => self.not_held += 1,
            Err(e) => {
                warn!(user_id = %user_id, error = %e, "What's New contact repair: sync failed");
                self.failed += 1;
            }
        }
    }
}

/// Each person's Resend contact, kept in line with their choice.
#[derive(Clone)]
pub struct ProductUpdateContacts {
    /// The Resend API, under the server's key.
    client: ResendClient,
    /// Language group (`fr`, `en`) to Resend segment id.
    segments: BTreeMap<String, String>,
    /// The Resend topic the weekly readers are subscribed to; without it a
    /// reader's contact cannot be written, but a contact can still be deleted.
    weekly_topic: Option<String>,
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
    /// (no `RESEND_API_KEY`, or CI mode) or names no segment. A deployment
    /// that names no weekly topic still has its contacts, so an email turned
    /// off or an account deleted still deletes the contact; only writing a
    /// reader's contact is refused, since it cannot say weekly from launches.
    #[must_use]
    pub fn from_config(config: &ServerConfig) -> Option<Self> {
        let api_key = config.resend_sending_key()?;
        let email = &config.product_updates_email;
        if email.segments.is_empty() {
            return None;
        }
        let weekly_topic = email.weekly_topic.clone();
        let client = ResendClient::with_api_origin(
            api_inner_client().clone(),
            api_key,
            email.resend_api_origin.clone(),
        )
        .ok()?;
        Some(Self {
            client,
            segments: email.segments.clone(),
            weekly_topic,
        })
    }

    /// Bring `user_id`'s contact in line with their stored choice, writing it
    /// again when the choice moved while it was written.
    ///
    /// # Errors
    /// A database error when the account or the choice cannot be read; an
    /// invalid-input error when the segment the choice names, or the weekly
    /// topic, is not configured; an external-service error when Resend
    /// refuses a call.
    pub async fn sync(&self, repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<ContactSync> {
        // The contact this sync created that Resend still holds: a failure
        // before the sync is done removes it, as it may follow a choice no
        // longer stored.
        let mut last_created = None;
        // The create Resend refused on the latest write, which removed the
        // contact by address: one another sync wrote went with it, so the
        // contact is written again while writes remain.
        let mut refused_create = None;
        for _ in 0..SYNC_WRITES {
            let written = match self.write(repos, user_id).await {
                Ok(written) => written,
                Err(WriteFailure::CreateRefused(error)) => {
                    last_created = None;
                    refused_create = Some(error);
                    continue;
                }
                Err(WriteFailure::Other(error)) => {
                    return Err(self.abandon(last_created, error).await)
                }
            };
            refused_create = None;
            let held = written.still_held(last_created.take());
            let now = match basis(repos, user_id).await {
                Ok(read) => read.map(|(_, read)| read),
                Err(error) => return Err(self.abandon(held, error).await),
            };
            if now.is_none() {
                // The account went while the contact was written: an account
                // deletion that ran in between found no contact to delete.
                if let Some(email) = held {
                    self.forget(&email).await?;
                }
                return Ok(ContactSync::NoAccount);
            }
            if written.basis == now {
                return Ok(written.outcome);
            }
            last_created = held;
        }
        if let Some(error) = refused_create {
            // Every write left the contact removed: the caller logs the
            // failure for the repair to write it again.
            return Err(error);
        }
        // The choice kept moving through every write: the contact may follow
        // a choice no longer stored, so it goes, the narrowest state, and the
        // caller logs the failure for the repair to write it again.
        if let Some(email) = last_created {
            self.forget(&email).await?;
        }
        Err(AppError::internal(
            "the What's New choice kept changing while its contact was written; the contact was removed",
        ))
    }

    /// Give up a sync that failed: remove the contact it created, if any,
    /// and hand back the failure for the caller to log.
    async fn abandon(&self, created: Option<String>, error: AppError) -> AppError {
        if let Some(email) = created {
            if let Err(forget_error) = self.forget(&email).await {
                warn!(error = %forget_error, "What's New contact of a failed sync could not be removed");
            }
        }
        error
    }

    /// One write of `user_id`'s contact from the choice as it stands now.
    async fn write(
        &self,
        repos: &RepositoryRegistry,
        user_id: Uuid,
    ) -> Result<Written, WriteFailure> {
        let Some(read) = basis(repos, user_id).await? else {
            return Ok(Written {
                outcome: ContactSync::NoAccount,
                basis: None,
                created: None,
            });
        };
        let (user, (frequency, group, tenant_held, terms_held)) = read;
        let written_from = Some((frequency, group, tenant_held, terms_held));
        let wanted = if tenant_held && !terms_held {
            frequency.weekly_topic()
        } else {
            None
        };
        let Some(weekly) = wanted else {
            let outcome = match self.client.delete_contact(&user.email).await {
                Ok(_) => ContactSync::Removed,
                Err(e) if is_not_found(&e) => ContactSync::NotHeld,
                Err(e) => return Err(refused("delete the contact", &e).into()),
            };
            return Ok(Written {
                outcome,
                basis: written_from,
                created: None,
            });
        };
        let segment = group.as_str();
        let segment_id = self.segments.get(segment).ok_or_else(|| {
            AppError::invalid_input(format!(
                "RESEND_PRODUCT_UPDATES_SEGMENTS names no {segment} segment"
            ))
        })?;
        let weekly_topic = self.weekly_topic.as_deref().ok_or_else(|| {
            AppError::invalid_input("RESEND_PRODUCT_UPDATES_WEEKLY_TOPIC is not set")
        })?;
        self.forget(&user.email).await?;
        let contact = subscribed_contact(&user, group, role(repos, user_id).await, segment_id)
            .with_topic(weekly_topic, topic_subscription(weekly));
        if let Err(error) = self.client.create_contact(&contact).await {
            // A create that failed may have landed all the same (a timeout,
            // an answer that could not be read): remove it, the narrowest
            // state, rather than leave a contact no write vouches for.
            if let Err(forget_error) = self.forget(&user.email).await {
                warn!(error = %forget_error, "What's New contact of a failed create could not be removed");
                return Err(refused("create the contact", &error).into());
            }
            return Err(WriteFailure::CreateRefused(refused(
                "create the contact",
                &error,
            )));
        }
        Ok(Written {
            outcome: ContactSync::Subscribed {
                segment: segment.to_owned(),
            },
            basis: written_from,
            created: Some(user.email),
        })
    }

    /// Bring every contact in line with its person's choice.
    ///
    /// Every person who chose an email is synced, and every person whose
    /// email is off after they chose one, whose contact Resend may still
    /// hold. Then every contact Resend holds in a language segment is read:
    /// one no account owns is deleted, and one whose account the first pass
    /// did not reach is synced.
    ///
    /// # Errors
    /// A database error when a page of choices cannot be read. A failure of
    /// one contact, or of one segment's listing, is counted and logged.
    pub async fn repair(&self, repos: &RepositoryRegistry) -> AppResult<ContactRepair> {
        let mut repair = ContactRepair::default();
        let mut synced = HashSet::new();
        for opted_in in [true, false] {
            let mut after = None;
            loop {
                let page = if opted_in {
                    repos
                        .product_updates
                        .list_opted_in(after, REPAIR_PAGE)
                        .await?
                } else {
                    repos
                        .product_updates
                        .list_opted_out_once_in(after, REPAIR_PAGE)
                        .await?
                };
                let Some(last) = page.last().copied() else {
                    break;
                };
                for user_id in page {
                    repair.count(user_id, self.sync(repos, user_id).await);
                    synced.insert(user_id);
                }
                after = Some(last);
            }
        }
        self.sweep_segments(repos, &mut synced, &mut repair).await;
        Ok(repair)
    }

    /// Read every contact Resend holds in the language segments: delete each
    /// one no account owns, and sync each account not in `synced`.
    async fn sweep_segments(
        &self,
        repos: &RepositoryRegistry,
        synced: &mut HashSet<Uuid>,
        repair: &mut ContactRepair,
    ) {
        let mut seen = HashSet::new();
        for (group, segment_id) in &self.segments {
            let listed = match self.client.list_contacts(Some(segment_id)).await {
                Ok(listed) => listed,
                Err(e) => {
                    warn!(segment = %group, error = %refused("list the segment's contacts", &e), "What's New contact repair: segment not read");
                    repair.failed += 1;
                    continue;
                }
            };
            for contact in listed {
                // Deleted by the address as Resend holds it: another spelling
                // may match no contact, and `forget` takes that 404 for gone.
                if seen.insert(contact.email.clone()) {
                    self.sweep_contact(repos, &contact.email, synced, repair)
                        .await;
                }
            }
        }
    }

    /// Repair the contact `email`, spelled as Resend holds it: sync its
    /// account, found case aside, or delete it when no account owns it.
    async fn sweep_contact(
        &self,
        repos: &RepositoryRegistry,
        email: &str,
        synced: &mut HashSet<Uuid>,
        repair: &mut ContactRepair,
    ) {
        match read_owner(repos, email, repair).await {
            Owner::Account(user_id) => {
                if synced.insert(user_id) {
                    repair.count(user_id, self.sync(repos, user_id).await);
                }
            }
            Owner::NoAccount => self.remove_orphan(repos, email, synced, repair).await,
            Owner::Unread => {}
        }
    }

    /// Delete the contact `email`, which no account owns, then sync the
    /// account that signed up with that address meanwhile, if one did: its
    /// own sync may have written the contact just deleted.
    async fn remove_orphan(
        &self,
        repos: &RepositoryRegistry,
        email: &str,
        synced: &mut HashSet<Uuid>,
        repair: &mut ContactRepair,
    ) {
        if let Err(e) = self.forget(email).await {
            warn!(error = %e, "What's New contact repair: a contact no account owns could not be deleted");
            repair.failed += 1;
            return;
        }
        repair.orphans_removed += 1;
        if let Owner::Account(user_id) = read_owner(repos, email, repair).await {
            synced.insert(user_id);
            repair.count(user_id, self.sync(repos, user_id).await);
        }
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

/// Who owns a contact's address.
enum Owner {
    /// The account with that address.
    Account(Uuid),
    /// No account has that address.
    NoAccount,
    /// The accounts could not be read; counted as a failure of the repair.
    Unread,
}

/// The owner of the address `email`. A read that fails is counted and
/// logged as a failure of the repair.
async fn read_owner(repos: &RepositoryRegistry, email: &str, repair: &mut ContactRepair) -> Owner {
    match repos.users.get_by_email(email).await {
        Ok(Some(user)) => Owner::Account(user.id),
        Ok(None) => Owner::NoAccount,
        Err(e) => {
            warn!(error = %e, "What's New contact repair: the owner of a contact could not be read");
            repair.failed += 1;
            Owner::Unread
        }
    }
}

/// What a contact was written from: the choice, the language group,
/// whether a tenant holds the account, and whether the account is held for
/// the Terms ([`send_held`]).
type Basis = (
    ProductUpdateEmailFrequency,
    ProductUpdateLocaleGroup,
    bool,
    bool,
);

/// One write of a contact: what it did, what it was written from (`None`
/// for an account that is gone), and the address of a contact it created.
struct Written {
    outcome: ContactSync,
    basis: Option<Basis>,
    /// The address whose contact this write created.
    created: Option<String>,
}

/// Why one write of a contact failed.
enum WriteFailure {
    /// Resend refused the create, and the contact was then removed by
    /// address: a contact another sync wrote for the same person may have
    /// gone with it, so the sync writes again.
    CreateRefused(AppError),
    /// Anything else, which ends the sync.
    Other(AppError),
}

impl From<AppError> for WriteFailure {
    fn from(error: AppError) -> Self {
        Self::Other(error)
    }
}

impl Written {
    /// The contact the sync created that Resend still holds after this
    /// write, given `earlier`, the one an earlier write created.
    ///
    /// A write that found no account touched nothing, so `earlier` is still
    /// at Resend; any other write replaced or deleted it.
    fn still_held(&self, earlier: Option<String>) -> Option<String> {
        if matches!(self.outcome, ContactSync::NoAccount) {
            earlier
        } else {
            self.created.clone()
        }
    }
}

/// The account `user_id` and what its contact is written from, read now;
/// `None` when the account is gone.
async fn basis(repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<Option<(User, Basis)>> {
    let Some(user) = repos.users.get_global(user_id).await? else {
        return Ok(None);
    };
    let frequency = repos.product_updates.get(user_id).await?.email_frequency;
    let group = ProductUpdateLocaleGroup::of(&user.locale);
    let tenant_held = consent_tenant(repos, user_id).await?.is_some();
    let terms_held = send_held(repos, user_id).await;
    Ok(Some((user, (frequency, group, tenant_held, terms_held))))
}

/// The tenant a consent receipt for `user_id` names outside a session.
///
/// That is a choice made through an email's unsubscribe link: the receipt
/// names the tenant the account's sessions open in, or, for an account
/// whose tenants are all inactive or ownerless, the first its rows reach,
/// since a narrowing of consent is honoured whatever state its tenant is
/// in. `None` when no tenant holds the account, so no receipt can be
/// recorded.
///
/// # Errors
/// A database error when the account's tenants cannot be read.
pub async fn consent_tenant(
    repos: &RepositoryRegistry,
    user_id: Uuid,
) -> AppResult<Option<TenantId>> {
    if let Some(tenant) = repos.tenants.first_for_user(user_id).await? {
        return Ok(Some(tenant));
    }
    let reached = repos.tenants.list_membership_tenant_ids(user_id).await?;
    Ok(reached.first().copied())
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

/// [`sync_contact`] for a change that moves only the reader's own contact.
///
/// That change is their language, or their acceptance of the Terms, which
/// lifts the hold on their contact (carnet#1081). A person whose email is
/// off costs no Resend call, and one whose choice cannot be read is logged
/// for the repair.
pub async fn sync_reader_contact(config: &ServerConfig, repos: &RepositoryRegistry, user_id: Uuid) {
    match repos.product_updates.get(user_id).await {
        Ok(choice) if choice.email_frequency == ProductUpdateEmailFrequency::Off => {}
        Ok(_) => sync_contact(config, repos, user_id).await,
        Err(e) => warn!(
            user_id = %user_id,
            error = %e,
            "What's New contact not synced; POST /admin/whats-new/contacts/sync repairs it"
        ),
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

/// The weekly topic subscription of a reader who is (`true`) or is not a
/// weekly reader.
const fn topic_subscription(weekly: bool) -> ResendTopicSubscription {
    if weekly {
        ResendTopicSubscription::OptIn
    } else {
        ResendTopicSubscription::OptOut
    }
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
    fn a_weekly_reader_is_on_the_weekly_topic_and_a_launches_reader_off_it() {
        assert_eq!(
            topic_subscription(true),
            ResendTopicSubscription::OptIn,
            "bug: a weekly reader misses the weekly post"
        );
        assert_eq!(
            topic_subscription(false),
            ResendTopicSubscription::OptOut,
            "bug: a launches-only reader gets the weekly post"
        );
    }

    #[test]
    fn a_write_that_found_no_account_leaves_the_earlier_contact_to_remove() {
        let earlier = Some("reader@example.test".to_owned());
        let gone = Written {
            outcome: ContactSync::NoAccount,
            basis: None,
            created: None,
        };
        assert_eq!(
            gone.still_held(earlier.clone()),
            earlier,
            "bug: the contact an earlier write created is forgotten when the account goes"
        );
        let deleted = Written {
            outcome: ContactSync::Removed,
            basis: None,
            created: None,
        };
        assert_eq!(
            deleted.still_held(earlier.clone()),
            None,
            "bug: a contact the write deleted is still counted as held"
        );
        let created = Written {
            outcome: ContactSync::Subscribed {
                segment: "fr".to_owned(),
            },
            basis: None,
            created: Some("reader@example.test".to_owned()),
        };
        assert_eq!(
            created.still_held(None),
            earlier,
            "bug: the contact this write created is not counted as held"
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

// ABOUTME: The one-time announcement sweep every `pierre-cli announce` subject shares: who is owed which message, told once each
// ABOUTME: No model turn; claims each message per person, holds it for quiet hours and reports counts, so it can run again safely

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The announcement sweep (carnet#2019, shared since carnet#1081).
//!
//! An [`Announcement`] names its messages and says which of them a person is
//! owed; the sweep does the rest the same way for every subject.
//!
//! ## Once per person and message
//!
//! Each message is claimed in `platform_post_claims` under
//! [`PostPurpose::Announcement`] and its own subject, in the person's home
//! tenant. A message that landed keeps its claim for good; one that could not
//! be said gives it back, so the next sweep tries again. Running the sweep
//! twice tells nobody twice.
//!
//! ## Where and when
//!
//! The message goes where every routine's message goes
//! ([`Destination::resolve`], [`say_to_one`]): the person's door, the open DM
//! they last wrote from, else their app thread with a push signed Dravr. A
//! person inside their quiet hours is passed over with nothing claimed, so a
//! later sweep reaches them, as the routine engine holds a routine's post.
//! The announcement is no routine's post: the daily cap leaves it out of its
//! count.
//!
//! ## Bounded
//!
//! The sweep runs inside the request that asked for it (the service has no
//! CPU once the response is sent), one user after another, and stops
//! starting new users once [`SWEEP_BUDGET`] has passed. The report says
//! whether it reached everyone; the next sweep picks up the rest, and every
//! message already told reads as already sent.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dravr_tronc::dates::civil_clock::resolve_zone;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{PostPurpose, User, UserStatus, SUPPORTED_LOCALES};
use pierre_core::pagination::PaginationParams;
use pierre_providers::ai_scope::Provenance;
use serde::Serialize;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::platform_post::PostSurface;
use crate::services::post_delivery::{
    coach_quiet_hours, say_to_one, Destination, PostAthlete, Said, POST_CLAIM_LEASE,
};

/// Longest one sweep walks before it stops starting new users: well inside
/// the request timeout, so the report always comes back.
const SWEEP_BUDGET: Duration = Duration::from_secs(240);

/// Users read per page of the walk.
const PAGE_SIZE: usize = 100;

/// One message an announcement says: its words, and the claim it is told
/// once under.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Message {
    /// The claim subject. Persisted: rows already carry it, so it never
    /// changes.
    pub subject: &'static str,
    /// The catalogue key of its words in the app, and in a DM too unless
    /// [`Self::dm_key`] has its own.
    pub key: &'static str,
    /// The catalogue key of its words in a DM, when they differ there. The
    /// app's words then stay in the app: told there because no chat could
    /// take it, the message does not follow to a chat later.
    pub dm_key: Option<&'static str>,
    /// The report's count of it, `<who>_sent`.
    pub sent_count: &'static str,
}

impl Message {
    /// The catalogue key of the words said at `destination`.
    fn key_at(&self, destination: &Destination) -> &'static str {
        match (destination, self.dm_key) {
            (Destination::Dm(_), Some(key)) => key,
            _ => self.key,
        }
    }
}

/// A subject an admin announces once to everyone it concerns.
#[async_trait]
pub(crate) trait Announcement: Sync {
    /// The announcement as the log lines name it.
    fn name(&self) -> &'static str;

    /// Every message it may say.
    fn messages(&self) -> &'static [Message];

    /// The messages `person` is owed now, whether or not an earlier sweep
    /// told them; empty when it does not concern them.
    ///
    /// # Errors
    ///
    /// When what decides it cannot be read; the sweep counts the person as
    /// failed and the next one tries again.
    async fn owed(
        &self,
        resources: &ServerContext,
        user: &User,
        person: PostAthlete,
    ) -> AppResult<Vec<&'static Message>>;
}

/// What telling one message came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    /// The message was stored, and its claim kept.
    Sent,
    /// An earlier sweep told it, or one running now holds its claim.
    AlreadySent,
    /// The person is inside their quiet hours: the claim was given back.
    Deferred,
    /// Nothing could be said, or the claim could not be read (logged): the
    /// claim, if taken, was given back.
    Failed,
}

/// What one sweep did, as the route answers it: counts only, never an id or
/// an address.
///
/// `skipped` counts users; every other count is of messages, so a person owed
/// two messages counts twice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct AnnouncementReport {
    /// Messages stored by this sweep, under each message's own count.
    #[serde(flatten)]
    pub sent: BTreeMap<&'static str, u32>,
    /// Messages an earlier sweep already told, or one running now is telling.
    pub already_sent: u32,
    /// Users the announcement does not concern: nothing owed, a deactivated
    /// account, or no tenant.
    pub skipped: u32,
    /// Messages held for the person's quiet hours: nothing claimed, and the
    /// next sweep tells them.
    pub deferred: u32,
    /// Messages that could not be said, and users whose tenant or standing
    /// could not be read (logged): any claim taken was given back, so the
    /// next sweep tries again.
    pub failed: u32,
    /// Whether the sweep walked every active user before its budget ran out.
    pub completed: bool,
}

impl AnnouncementReport {
    /// A report with every count of `messages` present at zero.
    fn of(messages: &[Message]) -> Self {
        Self {
            sent: messages.iter().map(|m| (m.sent_count, 0)).collect(),
            ..Self::default()
        }
    }

    /// Count one `message` that came to `told`.
    fn count(&mut self, message: &Message, told: Told) {
        let tally = match told {
            Told::Sent => self.sent.entry(message.sent_count).or_default(),
            Told::AlreadySent => &mut self.already_sent,
            Told::Deferred => &mut self.deferred,
            Told::Failed => &mut self.failed,
        };
        *tally = tally.saturating_add(1);
    }

    /// Count one user whose tenant or standing could not be read.
    fn fail(&mut self) {
        self.failed = self.failed.saturating_add(1);
    }

    /// Count one user the announcement does not concern.
    fn skip(&mut self) {
        self.skipped = self.skipped.saturating_add(1);
    }
}

/// One sweep's fixed inputs.
struct Sweep<'a> {
    resources: &'a ServerContext,
    resolver: &'a dyn AdapterResolver,
    announcement: &'a dyn Announcement,
}

/// Walk every active user once and tell each the messages of `announcement`
/// they are owed, delivering DM messages through the adapters `resolver`
/// builds.
///
/// # Errors
///
/// `ResourceUnavailable` before anything is claimed when the catalogue has
/// no words for a message in a supported locale: the strings land in
/// contremaitre first. A database error when a page of users cannot be read.
/// A failure for one person is counted in the report, never raised.
pub(crate) async fn announce(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    announcement: &dyn Announcement,
) -> AppResult<AnnouncementReport> {
    let name = announcement.name();
    require_words(
        &resources.mcp.messaging_strings_registry,
        name,
        announcement.messages(),
    )?;
    let sweep = Sweep {
        resources,
        resolver,
        announcement,
    };
    let deadline = Instant::now() + SWEEP_BUDGET;
    let status = UserStatus::Active.to_string();
    let mut report = AnnouncementReport::of(announcement.messages());
    let mut cursor = None;
    loop {
        let page = resources
            .common
            .repos
            .users
            .get_by_status_cursor(&status, None, &PaginationParams::forward(cursor, PAGE_SIZE))
            .await?;
        for user in &page.items {
            if Instant::now() >= deadline {
                warn!(
                    announcement = name,
                    ?report,
                    "Announcement: the sweep's budget ran out; run it again for the rest"
                );
                return Ok(report);
            }
            sweep.announce_to(user, &mut report).await;
        }
        match page.next_cursor {
            Some(next) if page.has_more => cursor = Some(next),
            _ => break,
        }
    }
    report.completed = true;
    info!(
        announcement = name,
        ?report,
        "Announcement: the sweep reached every active user"
    );
    Ok(report)
}

/// Refuse the sweep before anything is claimed when the catalogue has no
/// words for a message in some supported locale. Each locale is read on its
/// own, with no fallback, so a person is never told in another language
/// because theirs is missing.
fn require_words(
    strings: &MessagingStringsRegistry,
    name: &str,
    messages: &[Message],
) -> AppResult<()> {
    let keys = messages
        .iter()
        .flat_map(|message| [Some(message.key), message.dm_key])
        .flatten();
    for key in keys {
        for locale in SUPPORTED_LOCALES {
            if strings.get_exact(key, locale).is_none() {
                warn!(
                    announcement = name,
                    key, locale, "Announcement: the catalogue has no words for it yet"
                );
                return Err(AppError::new(
                    ErrorCode::ResourceUnavailable,
                    format!("the catalogue has no words for {key} in {locale} yet"),
                ));
            }
        }
    }
    Ok(())
}

/// The message under `key` in `locale`; `None` when the catalogue has no
/// words for it.
fn worded(strings: &MessagingStringsRegistry, key: &str, locale: &str) -> Option<String> {
    let text = strings.get(key, locale);
    (!text.trim().is_empty()).then_some(text)
}

/// What claiming a person's message gave.
enum Claim {
    /// This sweep holds it, under this token.
    Taken(String),
    /// It was sent before, or another sweep holds it now.
    Held,
    /// The claim could not be read or written; logged.
    Failed,
}

impl Sweep<'_> {
    /// Tell `user` every message the announcement owes them, counting each
    /// in `report`.
    async fn announce_to(&self, user: &User, report: &mut AnnouncementReport) {
        let name = self.announcement.name();
        if !user.is_active {
            report.skip();
            return;
        }
        let tenants = &self.resources.common.repos.tenants;
        let tenant_id = match tenants.first_for_user(user.id).await {
            Ok(Some(tenant_id)) => tenant_id,
            Ok(None) => {
                report.skip();
                return;
            }
            Err(e) => {
                warn!(error = %e, announcement = name, user_id = %user.id, "Announcement: the user's tenant is unreadable");
                report.fail();
                return;
            }
        };
        let person = PostAthlete {
            user_id: user.id,
            tenant_id,
        };
        let owed = match self.announcement.owed(self.resources, user, person).await {
            Ok(owed) => owed,
            Err(e) => {
                warn!(error = %e, announcement = name, user_id = %user.id, "Announcement: whether it concerns the user is unreadable");
                report.fail();
                return;
            }
        };
        if owed.is_empty() {
            report.skip();
            return;
        }
        let mut quiet = None;
        for message in owed {
            let told = self.tell(user, person, message, &mut quiet).await;
            report.count(message, told);
        }
    }

    /// Tell `person` `message`, once: claim it, hold it for their quiet
    /// hours, say it, then keep the claim when it landed or give it back when
    /// it did not.
    ///
    /// `quiet` caches whether the person's quiet hours cover now, read at
    /// their first claimed message.
    async fn tell(
        &self,
        user: &User,
        person: PostAthlete,
        message: &Message,
        quiet: &mut Option<bool>,
    ) -> Told {
        let now = Timestamp::now();
        let token = match self.claim(person, message, now).await {
            Claim::Taken(token) => token,
            Claim::Held => return Told::AlreadySent,
            Claim::Failed => return Told::Failed,
        };
        if self.in_quiet_hours(user, person, now, quiet).await {
            return self
                .give_back(person, message, &token, Told::Deferred)
                .await;
        }
        let Some(surface) = self.say(person, message, now).await else {
            return self.give_back(person, message, &token, Told::Failed).await;
        };
        self.mark_sent(person, message, &token).await;
        info!(
            announcement = message.subject,
            destination = %surface.destination(),
            user_id = %person.user_id,
            "Announcement: sent"
        );
        Told::Sent
    }

    /// Give a claimed message back so the next sweep may say it, log why, and
    /// answer `told`: [`Told::Deferred`] for quiet hours, [`Told::Failed`]
    /// when nothing could be said.
    async fn give_back(
        &self,
        person: PostAthlete,
        message: &Message,
        token: &str,
        told: Told,
    ) -> Told {
        self.release(person, message, token).await;
        if matches!(told, Told::Deferred) {
            info!(announcement = message.subject, user_id = %person.user_id, "Announcement: held for the person's quiet hours");
        } else {
            warn!(announcement = message.subject, user_id = %person.user_id, "Announcement: nothing could be said; the claim was given back");
        }
        told
    }

    /// Claim `person`'s `message`, so no other sweep says it too.
    async fn claim(&self, person: PostAthlete, message: &Message, now: Timestamp) -> Claim {
        let claimed = self
            .resources
            .common
            .repos
            .platform_post_claims
            .claim_platform_post_once(
                person.tenant_id,
                person.user_id,
                PostPurpose::Announcement.as_str(),
                message.subject,
                now - POST_CLAIM_LEASE,
                now,
            )
            .await;
        match claimed {
            Ok(Some(token)) => Claim::Taken(token),
            Ok(None) => Claim::Held,
            Err(e) => {
                warn!(error = %e, announcement = message.subject, user_id = %person.user_id, "Announcement: the claim could not be taken");
                Claim::Failed
            }
        }
    }

    /// Whether `person`'s quiet hours cover `now`, read once per person and
    /// kept in `quiet` for their next message.
    async fn in_quiet_hours(
        &self,
        user: &User,
        person: PostAthlete,
        now: Timestamp,
        quiet: &mut Option<bool>,
    ) -> bool {
        if let Some(known) = *quiet {
            return known;
        }
        let zone = resolve_zone(user.timezone.as_deref());
        let known =
            coach_quiet_hours(self.resources, person.user_id, person.tenant_id, now, &zone).await;
        *quiet = Some(known);
        known
    }

    /// Say `message` to `person` where they read Dravr, in their language.
    /// `None` when it could not be said anywhere.
    async fn say(
        &self,
        person: PostAthlete,
        message: &Message,
        now: Timestamp,
    ) -> Option<PostSurface> {
        let strings = &self.resources.mcp.messaging_strings_registry;
        let destination = Destination::resolve(self.resources, person, now).await;
        let key = message.key_at(&destination);
        // A message with words of its own for a DM never follows there in the
        // app's: whoever words it apart says what the DM reads.
        let destination = if message.dm_key.is_some() {
            destination.for_the_app_alone(person.tenant_id, PostPurpose::Announcement.as_str())
        } else {
            destination
        };
        let text = |locale: &str| worded(strings, key, locale);
        let provenance = Provenance::default();
        let said = Said {
            purpose: PostPurpose::Announcement,
            provenance: &provenance,
        };
        say_to_one(
            self.resources,
            self.resolver,
            person,
            destination,
            &text,
            said,
        )
        .await
    }

    /// Keep the claim on a message that landed, so no sweep says it again. A
    /// failure is logged: the message was said, and the lease keeps the claim
    /// until it expires.
    async fn mark_sent(&self, person: PostAthlete, message: &Message, token: &str) {
        let marked = self
            .resources
            .common
            .repos
            .platform_post_claims
            .mark_platform_post_posted(
                person.tenant_id,
                person.user_id,
                PostPurpose::Announcement.as_str(),
                message.subject,
                token,
                Timestamp::now(),
            )
            .await;
        match marked {
            Ok(true) => {}
            Ok(false) => {
                warn!(announcement = message.subject, user_id = %person.user_id, "Announcement: the claim no longer held its row");
            }
            Err(e) => {
                warn!(error = %e, announcement = message.subject, user_id = %person.user_id, "Announcement: marking the message sent failed");
            }
        }
    }

    /// Give back the claim `token` holds on `person`'s `message`, so the next
    /// sweep may tell it. A failure is logged: the claim's lease frees it
    /// then.
    async fn release(&self, person: PostAthlete, message: &Message, token: &str) {
        let released = self
            .resources
            .common
            .repos
            .platform_post_claims
            .release_platform_post(
                person.tenant_id,
                person.user_id,
                PostPurpose::Announcement.as_str(),
                message.subject,
                token,
            )
            .await;
        if let Err(e) = released {
            warn!(error = %e, announcement = message.subject, user_id = %person.user_id, "Announcement: giving the claim back failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::messaging_strings::{
        KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT, KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
    };
    use serde_json::json;

    use super::*;

    const ATHLETE: Message = Message {
        subject: "athlete",
        key: KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
        dm_key: None,
        sent_count: "athletes_sent",
    };
    const COACH: Message = Message {
        subject: "coach",
        key: KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
        dm_key: None,
        sent_count: "coaches_sent",
    };

    #[test]
    fn the_report_counts_sends_by_message_and_the_rest_together() {
        let mut report = AnnouncementReport::of(&[ATHLETE, COACH]);
        report.count(&COACH, Told::Sent);
        report.count(&COACH, Told::Sent);
        report.count(&ATHLETE, Told::AlreadySent);
        report.count(&COACH, Told::AlreadySent);
        report.count(&COACH, Told::Deferred);
        report.count(&ATHLETE, Told::Failed);
        report.skip();
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            json!({
                "athletes_sent": 0,
                "coaches_sent": 2,
                "already_sent": 2,
                "skipped": 1,
                "deferred": 1,
                "failed": 1,
                "completed": false,
            }),
            "bug: a message was counted under the wrong tally"
        );
    }

    #[test]
    fn a_dms_own_words_missing_in_one_locale_refuse_the_sweep() {
        let messages = [Message {
            dm_key: Some(KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT),
            ..ATHLETE
        }];
        let strings = MessagingStringsRegistry::new();
        for key in [ATHLETE.key, KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT] {
            for locale in SUPPORTED_LOCALES {
                strings.update(key, locale, "Test words".to_owned(), String::new());
            }
        }
        assert!(
            require_words(&strings, "test", &messages).is_ok(),
            "test setup: the catalogue has both messages in every locale"
        );
        strings.update(
            KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT,
            "fr",
            String::new(),
            String::new(),
        );
        let refused = require_words(&strings, "test", &messages)
            .expect_err("bug: a sweep would run with no words for a French DM");
        assert_eq!(
            refused.code,
            ErrorCode::ResourceUnavailable,
            "bug: the refusal is not the one that says to land the strings first"
        );
    }

    #[test]
    fn a_blank_catalogue_entry_is_no_words() {
        let strings = MessagingStringsRegistry::new();
        strings.update(ATHLETE.key, "en", "  ".to_owned(), String::new());
        assert_eq!(
            worded(&strings, ATHLETE.key, "en"),
            None,
            "bug: a blank entry reads as words"
        );
        strings.update(
            ATHLETE.key,
            "en",
            "Workouts now end in · Dravr".to_owned(),
            String::new(),
        );
        assert_eq!(
            worded(&strings, ATHLETE.key, "en").as_deref(),
            Some("Workouts now end in · Dravr"),
            "bug: the catalogue's words are not read as written"
        );
    }
}

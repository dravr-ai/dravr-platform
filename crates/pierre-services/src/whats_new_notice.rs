// ABOUTME: The in-app notice a published What's New post sends: every active person once, if What's New is on for them
// ABOUTME: To the app alone, never a linked chat, in each person's language, under the product_updates category (carnet#2016)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The What's New notice (carnet#2016).
//!
//! When an admin publishes a post with `notify_in_app`, every active person
//! What's New is on for gets one notification: the post's week number and
//! its one-line notice in their own language (English when the post leaves
//! it out), opening the What's New page.
//!
//! - **Who.** Every tenant's active people, read the way the persona digest
//!   reads them (`tenants` → `users.get_by_status("active", tenant)`). A
//!   person who belongs to several tenants is told once, in the tenant their
//!   sessions act in by default ([`TenantRepository::first_for_user`]),
//!   where their notification list is read.
//! - **Only where it is on.** `FeatureKey::WhatsNew` is resolved per person
//!   in that tenant; a person it is off for is counted as skipped.
//! - **The app alone.** The notice goes through
//!   [`NotificationService::dispatch_event_in_app`]: it lands in the app's
//!   notification list and on the phone, never on a linked chat. Product
//!   news is not what a chat with the agent is for.
//! - **As every notification is.** The person's own `product_updates`
//!   switch, quiet hours and daily cap apply as the pipeline applies them; a
//!   notice they held back is counted as skipped.
//!
//! The audience is resolved before the post is stored, so a failed read
//! refuses the publish rather than storing a post nobody was told about.
//!
//! [`TenantRepository::first_for_user`]: pierre_database::repositories::TenantRepository::first_for_user

use std::collections::HashSet;

use pierre_core::errors::AppResult;
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::{IsoWeek, TenantId, User, WhatsNewContent};
use pierre_core::transport::TransportPolicy;
use pierre_database::RepositoryRegistry;
use pierre_notifications::events::{whats_new_route, WHATS_NEW_NOTICE_PARAM, WHATS_NEW_WEEK_PARAM};
use pierre_notifications::models::NotificationCategory;
use pierre_notifications::{
    DispatchOutcome, EventDispatch, NotificationEvent, NotificationService, PushTier,
    TenantId as CommereTenantId,
};
use serde_json::json;
use tracing::{info, warn};

/// The tier a notice is sent at. Product news is ambient: a persona floor
/// that holds back P3 holds it for its digest, like any other P3.
const NOTICE_TIER: PushTier = PushTier::P3;

/// How far a published post's notice reached.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoticeReach {
    /// People the notice was stored for (on a dry run, would be).
    pub notified: usize,
    /// Active people not told: What's New is off for them, their own
    /// notification settings held the notice back, or its send failed.
    pub skipped: usize,
}

/// One active person, once, in the tenant their sessions act in.
#[derive(Debug)]
struct Recipient {
    /// The account, holding the locale the notice is written in.
    user: User,
    /// The tenant the notice is stored under.
    tenant: TenantId,
    /// Whether What's New is on for them there.
    armed: bool,
}

/// Everyone a published post's notice is for, resolved before anything is
/// stored or sent.
#[derive(Debug)]
pub struct NoticeAudience {
    /// Every active person, once.
    recipients: Vec<Recipient>,
}

impl NoticeAudience {
    /// Every active person of every tenant, once, with whether What's New is
    /// on for them.
    ///
    /// A person whose default tenant or flags cannot be read is kept, and
    /// counted as skipped: one unreadable account does not hold back the
    /// notice everyone else gets.
    ///
    /// # Errors
    /// The database error when the tenants or a tenant's people cannot be
    /// listed: nothing is stored or sent then.
    pub async fn resolve(repos: &RepositoryRegistry) -> AppResult<Self> {
        let mut seen = HashSet::new();
        let mut recipients = Vec::new();
        for tenant in repos.tenants.get_all().await? {
            let people = repos.users.get_by_status("active", Some(tenant.id)).await?;
            for user in people {
                if !seen.insert(user.id) {
                    continue;
                }
                let home = default_tenant(repos, &user, tenant.id).await;
                let armed = whats_new_on(repos, &user, home).await;
                recipients.push(Recipient {
                    user,
                    tenant: home,
                    armed,
                });
            }
        }
        Ok(Self { recipients })
    }

    /// Who would be told, sending nothing: a dry run's answer.
    #[must_use]
    pub fn reach(&self) -> NoticeReach {
        let notified = self.recipients.iter().filter(|r| r.armed).count();
        NoticeReach {
            notified,
            skipped: self.recipients.len() - notified,
        }
    }

    /// Tell every person What's New is on for, in the app alone: the week
    /// number of `week` and the notice of `content` in their language.
    pub async fn notify(
        &self,
        service: &NotificationService,
        week: IsoWeek,
        content: &WhatsNewContent,
    ) -> NoticeReach {
        let mut reach = NoticeReach::default();
        for recipient in &self.recipients {
            if recipient.armed && notice_stored(service, recipient, week, content).await {
                reach.notified += 1;
            } else {
                reach.skipped += 1;
            }
        }
        info!(
            week = %week,
            notified = reach.notified,
            skipped = reach.skipped,
            "What's New notice sent"
        );
        reach
    }
}

/// The tenant `user`'s sessions act in by default, where their notification
/// list is read; `listed_in` when that cannot be read.
async fn default_tenant(repos: &RepositoryRegistry, user: &User, listed_in: TenantId) -> TenantId {
    match repos.tenants.first_for_user(user.id).await {
        Ok(Some(tenant)) => tenant,
        Ok(None) => listed_in,
        Err(e) => {
            warn!(user_id = %user.id, error = %e, "What's New notice: default tenant unreadable; using the listing tenant");
            listed_in
        }
    }
}

/// Whether What's New is on for `user` in `tenant`; off when the flags
/// cannot be read, so the person is skipped rather than told by mistake.
async fn whats_new_on(repos: &RepositoryRegistry, user: &User, tenant: TenantId) -> bool {
    match repos
        .feature_flags
        .resolve_for_user(tenant.as_uuid(), user.id)
        .await
    {
        Ok(flags) => flags.get(&FeatureKey::WhatsNew).copied().unwrap_or(false),
        Err(e) => {
            warn!(user_id = %user.id, error = %e, "What's New notice: flags unreadable; skipped");
            false
        }
    }
}

/// The notice for `recipient`: the week number, and the notice in their
/// language.
fn notice(recipient: &Recipient, week: IsoWeek, content: &WhatsNewContent) -> EventDispatch {
    let (_, words) = content.for_locale(&recipient.user.locale);
    EventDispatch {
        user_id: recipient.user.id,
        tenant_id: CommereTenantId(recipient.tenant.as_uuid()),
        category: NotificationCategory::ProductUpdates,
        event: NotificationEvent::WhatsNewPublished,
        params: json!({
            WHATS_NEW_WEEK_PARAM: week.week().to_string(),
            WHATS_NEW_NOTICE_PARAM: words.notice,
        }),
        route: whats_new_route(),
        actions: None,
        bypass_frequency_cap: false,
        transport_policy: TransportPolicy::AnyTransport,
    }
}

/// Send `recipient` the notice; whether the pipeline stored it. A send the
/// person's settings held back, or one that failed, is not.
async fn notice_stored(
    service: &NotificationService,
    recipient: &Recipient,
    week: IsoWeek,
    content: &WhatsNewContent,
) -> bool {
    let dispatch = notice(recipient, week, content);
    match service.dispatch_event_in_app(&dispatch, NOTICE_TIER).await {
        Ok(delivery) => !matches!(delivery.outcome, DispatchOutcome::Suppressed(_)),
        Err(e) => {
            warn!(user_id = %recipient.user.id, error = %e, "What's New notice send failed; skipped");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::{
        WhatsNewAudience, WhatsNewEntry, WhatsNewLocaleContent, WhatsNewSurface, WhatsNewWeight,
    };
    use uuid::Uuid;

    fn locale(notice: &str) -> WhatsNewLocaleContent {
        WhatsNewLocaleContent {
            subject: "s".to_owned(),
            preview: "p".to_owned(),
            notice: notice.to_owned(),
            intro: "i".to_owned(),
            signoff: "o".to_owned(),
            entries: vec![WhatsNewEntry {
                id: "e".to_owned(),
                audience: vec![WhatsNewAudience::Athlete],
                surface: vec![WhatsNewSurface::Web],
                weight: WhatsNewWeight::Normal,
                title: "t".to_owned(),
                body: "b".to_owned(),
                cta: None,
            }],
        }
    }

    fn recipient(locale: &str, armed: bool) -> Recipient {
        let mut user = User::new("reader@example.test".to_owned(), String::new(), None);
        user.locale = locale.to_owned();
        Recipient {
            user,
            tenant: TenantId::from_uuid(Uuid::new_v4()),
            armed,
        }
    }

    #[test]
    fn a_notice_names_the_week_and_the_notice_in_the_readers_language() {
        let content = WhatsNewContent {
            fr: locale("Les check-ins en un tap"),
            en: locale("Tap check-ins are here"),
            es: None,
            de: None,
            pt: None,
        };
        let week = IsoWeek::parse("2026-W09").expect("a well-formed week");
        let french = notice(&recipient("fr", true), week, &content);
        assert_eq!(
            french.params,
            json!({ "week": "9", "notice": "Les check-ins en un tap" }),
            "bug: the notice does not carry the week number and the French notice"
        );
        assert_eq!(
            french.category,
            NotificationCategory::ProductUpdates,
            "bug: the notice is filed under another category than product updates"
        );
        assert_eq!(
            french.route["screen"], "whats_new",
            "bug: the notice does not open the What's New page"
        );
        let german = notice(&recipient("de", true), week, &content);
        assert_eq!(
            german.params["notice"], "Tap check-ins are here",
            "bug: a language the post leaves out does not read English"
        );
    }

    #[test]
    fn a_dry_run_counts_who_it_is_on_for_and_skips_the_rest() {
        let audience = NoticeAudience {
            recipients: vec![
                recipient("fr", true),
                recipient("en", false),
                recipient("fr", true),
            ],
        };
        assert_eq!(
            audience.reach(),
            NoticeReach {
                notified: 2,
                skipped: 1
            },
            "bug: the dry run miscounts who would be told"
        );
    }
}

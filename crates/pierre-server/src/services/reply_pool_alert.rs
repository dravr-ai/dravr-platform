// ABOUTME: Tells a coach their monthly reply pool is nearly spent, once a period, in their own thread or DM
// ABOUTME: The pipeline raises it after a counted reply; the routine engine carries the adapters that deliver it (carnet#1062)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach's reply pool warning.
//!
//! The chat pipeline calls [`PoolAlert::nearly_spent`] after every counted
//! reply past the warning share of a coach's pool. This says it once a
//! period, as a [`crate::services::platform_notice`] claimed under the
//! period's start, and raises `reply_pool.nearing_limit` the once it was said.
//! Only the coach is told: the words name their pool, and an athlete cannot
//! change it.

use async_trait::async_trait;
use dravr_tronc::dates::{SecondsFormat, Timestamp, Zone};
use pierre_chat_pipeline::{NearlySpentPool, PoolAlert};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_REPLY_POOL_WARNING, KEY_REPLY_POOL_WARNING_EXTRAS,
};
use pierre_database::repositories::ExtrasCarrier;
use pierre_services::data_access_requests::written_date;
use pierre_services::passkey_enrolment::{app_url, plans_url};
use pierre_services::reply_allowance::reader_zone;
use pierre_services::reply_overage;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::platform_notice::{tell_once, Notice, Told};
use crate::services::post_delivery::PostAthlete;
use crate::services::routine_engine::RoutineEngine;

#[async_trait]
impl PoolAlert for RoutineEngine {
    async fn nearly_spent(&self, pool: NearlySpentPool) {
        let Some(resources) = self.resources() else {
            return;
        };
        warn_coach(&resources, self.resolver(), &pool, Timestamp::now()).await;
    }
}

/// The claim subject of `pool`'s warning: one per period.
fn subject(pool: &NearlySpentPool) -> String {
    format!(
        "reply_pool:{}",
        pool.period_start.to_rfc3339_opts(SecondsFormat::Secs, true)
    )
}

/// The warning in `locale`, its day the coach's own in `zone`; `None` when
/// the catalogue has no words for it.
///
/// While the coach's extra replies sell, `cap_url` is where they set a cap on
/// them, and the words say the replies past the pool are billed. A catalogue
/// without that sentence keeps the plain warning.
fn worded(
    strings: &MessagingStringsRegistry,
    pool: &NearlySpentPool,
    locale: &str,
    zone: &Zone,
    cap_url: Option<&str>,
) -> Option<String> {
    let day = written_date(zone.date_at(pool.resets_at), locale);
    let used = pool.used.to_string();
    let limit = pool.limit.to_string();
    let billed = cap_url
        .map(|url| {
            strings.render(
                KEY_REPLY_POOL_WARNING_EXTRAS,
                locale,
                &[&used, &limit, &day, url],
            )
        })
        .filter(|words| !words.trim().is_empty());
    let words = billed
        .unwrap_or_else(|| strings.render(KEY_REPLY_POOL_WARNING, locale, &[&used, &limit, &day]));
    (!words.trim().is_empty()).then_some(words)
}

/// Whether the replies past `pool` are billed at `now`: the coach's extra
/// replies sell on their seat.
///
/// Read as admission reads them: live, on the seat, the plan paid (not past
/// due) and the cap not spent. One that cannot be read is logged and read as
/// not: the plain warning is never wrong about what is refused.
async fn seat_extras_sell(
    resources: &ServerContext,
    pool: &NearlySpentPool,
    now: Timestamp,
) -> bool {
    match reply_overage::sells_now(&resources.common.repos, pool.coach, &pool.tier, now).await {
        Ok(carrier) => carrier == Some(ExtrasCarrier::Seat),
        Err(e) => {
            warn!(error = %e, user_id = %pool.coach, "Reply pool warning: the coach's extra replies are unreadable");
            false
        }
    }
}

/// Tell the coach of `pool` at `now`, unless they were told this period.
async fn warn_coach(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    pool: &NearlySpentPool,
    now: Timestamp,
) {
    let tenant_id = match resources
        .common
        .repos
        .tenants
        .first_for_user(pool.coach)
        .await
    {
        Ok(Some(tenant_id)) => tenant_id,
        Ok(None) => return,
        Err(e) => {
            warn!(error = %e, user_id = %pool.coach, "Reply pool warning: the coach's tenant is unreadable");
            return;
        }
    };
    let coach = PostAthlete {
        user_id: pool.coach,
        tenant_id,
    };
    let strings = &resources.mcp.messaging_strings_registry;
    let zone = reader_zone(&resources.common.repos, pool.coach).await;
    let cap_url = seat_extras_sell(resources, pool, now)
        .await
        .then(|| plans_url(&app_url(&resources.common.config)));
    let words = |locale: &str| worded(strings, pool, locale, &zone, cap_url.as_deref());
    let notice = Notice {
        subject: &subject(pool),
        label: "reply_pool",
        words: &words,
    };
    // Boxed: the delivery behind it is as large as the alpha reminders'.
    if Box::pin(tell_once(resources, resolver, coach, notice, now)).await == Told::Sent {
        info!(
            target: "notify",
            event = "reply_pool.nearing_limit",
            user_id = %pool.coach,
            tenant_id = %tenant_id,
            current = pool.used,
            limit = pool.limit,
            tier = pool.tier.as_str(),
            period_start = %pool.period_start.to_rfc3339_opts(SecondsFormat::Secs, true),
            "a coach's monthly reply pool is nearly spent"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::UserTier;
    use uuid::Uuid;

    fn pool(start: &str, used: i64) -> NearlySpentPool {
        NearlySpentPool {
            coach: Uuid::nil(),
            tier: UserTier::Professional,
            period_start: start.parse().expect("a valid instant"),
            resets_at: "2027-03-31T00:00:00Z".parse().expect("a valid instant"),
            used,
            limit: 640,
        }
    }

    #[test]
    fn a_period_is_one_subject_however_much_of_the_pool_is_used() {
        let february = pool("2027-02-28T00:00:00Z", 512);
        assert_eq!(
            subject(&february),
            "reply_pool:2027-02-28T00:00:00Z",
            "bug: the persisted claim subject changed, so every coach is told again"
        );
        assert_eq!(
            subject(&february),
            subject(&pool("2027-02-28T00:00:00Z", 600)),
            "bug: a coach is told again as the pool empties"
        );
        assert_ne!(
            subject(&february),
            subject(&pool("2027-03-31T00:00:00Z", 512)),
            "bug: a new period reuses the old subject, so it never warns"
        );
    }

    #[test]
    fn the_words_carry_the_count_and_the_day_or_there_are_none() {
        let strings = MessagingStringsRegistry::new();
        let february = pool("2027-02-28T00:00:00Z", 512);
        strings.update(
            KEY_REPLY_POOL_WARNING,
            "fr",
            "{0} sur {1}, jusqu'au {2}.".to_owned(),
            String::new(),
        );
        assert_eq!(
            worded(&strings, &february, "fr", &Zone::utc(), None).as_deref(),
            Some("512 sur 640, jusqu'au 31 mars 2027."),
            "bug: the warning does not carry its numbers and its day"
        );
        strings.update(KEY_REPLY_POOL_WARNING, "fr", String::new(), String::new());
        strings.update(KEY_REPLY_POOL_WARNING, "en", String::new(), String::new());
        assert_eq!(
            worded(&strings, &february, "fr", &Zone::utc(), None),
            None,
            "bug: no words read as words, and a blank message is sent"
        );
    }

    #[test]
    fn a_coach_whose_extras_sell_is_told_the_replies_past_the_pool_are_billed() {
        let strings = MessagingStringsRegistry::new();
        let february = pool("2027-02-28T00:00:00Z", 512);
        strings.update(
            KEY_REPLY_POOL_WARNING,
            "en",
            "{0} of {1}, until {2}.".to_owned(),
            String::new(),
        );
        strings.update(
            KEY_REPLY_POOL_WARNING_EXTRAS,
            "en",
            String::new(),
            String::new(),
        );
        let url = Some("https://app.example/plans");
        assert_eq!(
            worded(&strings, &february, "en", &Zone::utc(), url).as_deref(),
            Some("512 of 640, until March 31, 2027."),
            "bug: a catalogue without the billed sentence sends no warning at all"
        );
        strings.update(
            KEY_REPLY_POOL_WARNING_EXTRAS,
            "en",
            "{0} of {1}, until {2}; then billed, cap at {3}".to_owned(),
            String::new(),
        );
        assert_eq!(
            worded(&strings, &february, "en", &Zone::utc(), url).as_deref(),
            Some("512 of 640, until March 31, 2027; then billed, cap at https://app.example/plans"),
            "bug: a coach whose extra replies sell is told the next replies are refused"
        );
        assert_eq!(
            worded(&strings, &february, "en", &Zone::utc(), None).as_deref(),
            Some("512 of 640, until March 31, 2027."),
            "bug: a coach whose extra replies do not sell is told replies past the pool are billed"
        );
    }
}

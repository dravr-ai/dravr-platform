// ABOUTME: The one renderer turning a stored notification event plus its params into a sentence
// ABOUTME: Used at write time by the localizer SPI and at read time by the notification feed

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Notification text rendering.
//!
//! A notification row stores the event that happened and the parameters that
//! describe it; the sentence is this module's job, and it is rendered in the
//! locale of whoever is about to read it. Both the write path (the stored row
//! and the linked chat channels, through
//! [`crate::notification_localizer::UserLocaleNotificationLocalizer`]) and the
//! read path (`GET /api/notifications`) go through the same renderer, so the
//! chat and the notification centre can never say different things. The group
//! weekly digest a group's own chat receives is rendered here too, from the
//! same event and parameters, in the language most of its members read.
//!
//! This mirrors [`crate::memory_facts::SentenceRenderer`]: one renderer over
//! the live string catalogue, one locale, no surface gluing English to data.

use dravr_tronc::dates::CivilDate;
use pierre_contremaitre::messaging_strings::{
    envelope_anchor_label_key, MessagingStringsRegistry, KEY_COACH_ACCESS_DECLINED_REASON_BODY,
    KEY_GROUP_DIGEST_ALL_CLEAR, KEY_GROUP_DIGEST_CONCERNS_HEADER,
    KEY_GROUP_DIGEST_CONCERN_DEEP_FATIGUE, KEY_GROUP_DIGEST_CONCERN_HEAVY_BLOCK,
    KEY_GROUP_DIGEST_CONCERN_INACTIVE, KEY_GROUP_DIGEST_CONCERN_OVERTRAINING_RISK,
    KEY_GROUP_DIGEST_CONCERN_VOLUME_DROP, KEY_GROUP_DIGEST_FRESH,
    KEY_GROUP_DIGEST_HIGHLIGHTS_HEADER, KEY_GROUP_DIGEST_MANAGER_SCOPE,
    KEY_GROUP_DIGEST_MEMBERS_HEADER, KEY_GROUP_DIGEST_MEMBER_DISTANCE_LINE,
    KEY_GROUP_DIGEST_MEMBER_DISTANCE_LINE_PREV, KEY_GROUP_DIGEST_ROOM_SCOPE,
    KEY_GROUP_DIGEST_SUMMARY_DISTANCE, KEY_GROUP_DIGEST_TREND_DECLINING,
    KEY_GROUP_DIGEST_TREND_IMPROVING, KEY_GROUP_DIGEST_TREND_STABLE, KEY_NOTIFICATION_CHANNEL_BODY,
    KEY_NOTIFICATION_COACH_PLAN_PUBLISHED_NO_RACE_BODY,
    KEY_NOTIFICATION_DELEGATION_OFF_COACH_ROSTER_APP_ACCESS_BODY,
    KEY_NOTIFICATION_DELEGATION_OFF_ROSTER_APP_ACCESS_BODY, KEY_NOTIFICATION_PR_DISTANCE_10K,
    KEY_NOTIFICATION_PR_DISTANCE_5K, KEY_NOTIFICATION_PR_DISTANCE_HALF_MARATHON,
    KEY_NOTIFICATION_PR_DISTANCE_MARATHON, KEY_REPLY_GARMIN_ATTRIBUTION,
};
use pierre_core::models::{SportAnchorName, UnitSystem};
use pierre_notifications::events::{
    action_label_key, NotificationEvent, AGENT_MESSAGE_PREVIEW_PARAM,
    AGENT_MESSAGE_PREVIEW_TITLE_PARAM, COACH_ACCESS_DECLINE_REASON_PARAM,
    DATA_ACCESS_COMPANY_PARAM, DATA_ACCESS_DUE_ON_PARAM, DATA_ACCESS_REFERENCE_PARAM,
    OFF_ROSTER_CAUSE_APP_ACCESS, OFF_ROSTER_CAUSE_PARAM, OWN_PLAN_CHANGED_DATES_PARAM,
    OWN_PLAN_CHANGED_MANY_BODY_KEY, OWN_PLAN_CHANGED_TWO_BODY_KEY,
    PLAN_PROPOSAL_APPROVED_WATCH_BODY_KEY, PROPOSAL_WATCH_UPDATED_PARAM, WATCH_PUSH_CAUSE_PARAM,
    WATCH_PUSH_CAUSE_RECONNECT, WATCH_PUSH_RECONNECT_BODY_KEY,
};
use serde_json::{Map, Value};

use crate::data_access_requests;

/// Group-digest concern code: form in the deepest fatigue band.
pub const CONCERN_DEEP_FATIGUE: &str = "deep_fatigue";
/// Group-digest concern code: form at the deep end of the productive zone.
pub const CONCERN_HEAVY_BLOCK: &str = "heavy_block";
/// Group-digest concern code: no form reading, high overtraining risk.
pub const CONCERN_OVERTRAINING_RISK: &str = "overtraining_risk";
/// Group-digest concern code: no recent activity.
pub const CONCERN_INACTIVE: &str = "inactive";
/// Group-digest concern code: volume below the group average.
pub const CONCERN_VOLUME_DROP: &str = "volume_drop";

/// Personal-record distance code: 5 km.
pub const PR_DISTANCE_5K: &str = "5k";
/// Personal-record distance code: 10 km.
pub const PR_DISTANCE_10K: &str = "10k";
/// Personal-record distance code: half marathon.
pub const PR_DISTANCE_HALF_MARATHON: &str = "half_marathon";
/// Personal-record distance code: marathon.
pub const PR_DISTANCE_MARATHON: &str = "marathon";

/// Group-digest parameter carried only by the copy posted into the group's
/// chat: how many members share their training, which is the set every
/// number and name in that copy was computed over.
pub const PARAM_SHARED_MEMBERS: &str = "shared_members";
/// Group-digest parameter carried only by a manager's copy.
///
/// How many members share their training with that manager, themself
/// included: the set every number and name in that copy was computed over.
pub const PARAM_VISIBLE_MEMBERS: &str = "visible_members";
/// Group-digest parameter carried beside [`PARAM_SHARED_MEMBERS`] or
/// [`PARAM_VISIBLE_MEMBERS`]: how many members the group holds.
pub const PARAM_ROSTER_MEMBERS: &str = "roster_members";
/// Group-digest parameter carried when Garmin contributed to the copy.
///
/// What Garmin contributed to the sessions the copy was computed over:
/// `sole` or `part`, as
/// [`GarminContribution`](pierre_core::constants::oauth_providers::GarminContribution)
/// spells it. The renderer opens the body with the attribution Garmin's
/// brand guidelines owe the figures whenever it is present (carnet#1154);
/// absent, the copy shows no Garmin-sourced data.
pub const PARAM_GARMIN_CONTRIBUTION: &str = "garmin_contribution";

/// Renders notification events as sentences in one locale and one unit
/// system.
#[derive(Clone, Copy, Debug)]
pub struct NotificationTextRenderer<'a> {
    /// The live catalogue, contremaitre overlays included.
    strings: &'a MessagingStringsRegistry,
    /// The locale every string is rendered in.
    locale: &'a str,
    /// The unit system every distance is written in.
    units: UnitSystem,
}

impl<'a> NotificationTextRenderer<'a> {
    /// A renderer for `locale` over the live string catalogue, writing
    /// distances in metric.
    ///
    /// Metric is the neutral choice for a text several people read at once —
    /// the digest posted into a group's chat. A text one person reads names
    /// that reader's units with [`Self::with_units`] (carnet#835).
    #[must_use]
    pub const fn new(strings: &'a MessagingStringsRegistry, locale: &'a str) -> Self {
        Self {
            strings,
            locale,
            units: UnitSystem::Metric,
        }
    }

    /// The same renderer writing distances in `units`: the reader's own
    /// system, for a text only that reader sees.
    #[must_use]
    pub const fn with_units(self, units: UnitSystem) -> Self {
        Self { units, ..self }
    }

    /// The notification title for `event`, filled from `params`.
    ///
    /// An agent message that carries its post's first line is titled with
    /// the routine's name or the agent's (carnet#1948), as a chat names who
    /// wrote above what they wrote.
    #[must_use]
    pub fn title(&self, event: NotificationEvent, params: &Map<String, Value>) -> String {
        match (event, post_preview(params)) {
            (NotificationEvent::AgentMessage, Some((title, _))) => title.to_owned(),
            _ => self.render(event.title_key(), event.title_params(), params),
        }
    }

    /// The notification body for `event`, filled from `params`.
    #[must_use]
    pub fn body(&self, event: NotificationEvent, params: &Map<String, Value>) -> String {
        match event {
            NotificationEvent::AgentMessage => post_preview(params).map_or_else(
                || self.render(event.body_key(), event.body_params(), params),
                |(_, line)| line.to_owned(),
            ),
            NotificationEvent::GroupWeeklyDigest => self.group_digest_body(params),
            NotificationEvent::PersonalRecord => self.personal_record_body(params),
            NotificationEvent::CoachAccessDeclined => self.coach_access_declined_body(params),
            NotificationEvent::CoachPlanPublished => self.coach_plan_published_body(params),
            NotificationEvent::CoachPhysiologySet => self.coach_physiology_set_body(params),
            NotificationEvent::PlanProposalApproved => self.approved_body(params),
            NotificationEvent::WatchPushFailed => self.watch_push_failed_body(params),
            NotificationEvent::OwnPlanChangedCoach => self.own_plan_changed_body(params),
            NotificationEvent::DelegationOffRoster
            | NotificationEvent::DelegationOffCoachRoster => self.off_roster_body(event, params),
            NotificationEvent::DataAccessRequestDueSoon
            | NotificationEvent::DataAccessRequestOverdue => self.data_access_body(event, params),
            _ => self.render(event.body_key(), event.body_params(), params),
        }
    }

    /// The text a chat reads for `event`: its title and body inside the same
    /// channel wrapper the notification sink puts around a notification on a
    /// linked channel.
    #[must_use]
    pub fn channel_text(&self, event: NotificationEvent, params: &Map<String, Value>) -> String {
        let title = self.title(event, params);
        let body = self.body(event, params);
        self.line(KEY_NOTIFICATION_CHANNEL_BODY, &[&title, &body])
    }

    /// The title and body a *group* of `count` consecutive `event` rows reads
    /// as, or `None` for an event the feed never collapses.
    #[must_use]
    pub fn collapsed(&self, event: NotificationEvent, count: u32) -> Option<(String, String)> {
        let (title_key, body_key) = event.collapsed_keys()?;
        let count = count.to_string();
        Some((
            self.strings.render(title_key, self.locale, &[&count]),
            self.strings.render(body_key, self.locale, &[&count]),
        ))
    }

    /// The title and body a phone's lock screen shows for `event` in place
    /// of its own words, or `None` when its own words may show there. Both
    /// are generic: no number, no one's name (carnet#1857).
    #[must_use]
    pub fn lock_screen(&self, event: NotificationEvent) -> Option<(String, String)> {
        let (title_key, body_key) = event.lock_screen_keys()?;
        Some((self.line(title_key, &[]), self.line(body_key, &[])))
    }

    /// The label of the action button `id`, or `None` for an id the catalogue
    /// has no word for — that button keeps the label it was stored with.
    ///
    /// A label that names the provider (`Open {0}`) takes the notification's
    /// `provider_name`; the others have no slot for it.
    #[must_use]
    pub fn action_title(&self, id: &str, params: &Map<String, Value>) -> Option<String> {
        let provider = param_text(params.get("provider_name"));
        action_label_key(id).map(|key| self.strings.render(key, self.locale, &[&provider]))
    }

    /// Fill `key`'s template with the named parameters, in declaration order.
    ///
    /// A parameter the row does not carry renders as an empty slot rather
    /// than dropping the sentence: the row is what it is, and a missing value
    /// must not cost the athlete the rest of the text.
    fn render(&self, key: &str, names: &[&str], params: &Map<String, Value>) -> String {
        let values: Vec<String> = names
            .iter()
            .map(|name| param_text(params.get(*name)))
            .collect();
        let args: Vec<&str> = values.iter().map(String::as_str).collect();
        self.strings.render(key, self.locale, &args)
    }

    /// The personal-record body: the distance named in this locale from its
    /// stored code, then the time. A code this build does not know leaves
    /// the name slot empty rather than showing the code.
    fn personal_record_body(&self, params: &Map<String, Value>) -> String {
        let key = match params.get("distance").and_then(Value::as_str) {
            Some(PR_DISTANCE_5K) => Some(KEY_NOTIFICATION_PR_DISTANCE_5K),
            Some(PR_DISTANCE_10K) => Some(KEY_NOTIFICATION_PR_DISTANCE_10K),
            Some(PR_DISTANCE_HALF_MARATHON) => Some(KEY_NOTIFICATION_PR_DISTANCE_HALF_MARATHON),
            Some(PR_DISTANCE_MARATHON) => Some(KEY_NOTIFICATION_PR_DISTANCE_MARATHON),
            _ => None,
        };
        let distance = key.map_or_default(|key| self.line(key, &[]));
        self.line(
            NotificationEvent::PersonalRecord.body_key(),
            &[&distance, &param_text(params.get("time_display"))],
        )
    }

    /// The declined coach-access body: with the admin's reason when the
    /// notice carries one, the plain decline otherwise — never a sentence
    /// with an empty slot where the reason would be.
    fn coach_access_declined_body(&self, params: &Map<String, Value>) -> String {
        let reason = param_text(params.get(COACH_ACCESS_DECLINE_REASON_PARAM));
        if reason.trim().is_empty() {
            self.line(NotificationEvent::CoachAccessDeclined.body_key(), &[])
        } else {
            self.line(KEY_COACH_ACCESS_DECLINED_REASON_BODY, &[reason.trim()])
        }
    }

    /// The published-plan body: the coach and the plan's race, or the coach
    /// alone for a plan with no race yet (carnet#1841) — never a sentence with
    /// an empty slot where the race would be.
    fn coach_plan_published_body(&self, params: &Map<String, Value>) -> String {
        let race = param_text(params.get("race_name"));
        if race.trim().is_empty() {
            self.line(
                KEY_NOTIFICATION_COACH_PLAN_PUBLISHED_NO_RACE_BODY,
                &[&param_text(params.get("coach_name"))],
            )
        } else {
            let event = NotificationEvent::CoachPlanPublished;
            self.render(event.body_key(), event.body_params(), params)
        }
    }

    /// The approval's body: the watch is up to date when the notice says it
    /// already holds the session, the plan alone otherwise.
    fn approved_body(&self, params: &Map<String, Value>) -> String {
        let watch = params
            .get(PROPOSAL_WATCH_UPDATED_PARAM)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let key = if watch {
            PLAN_PROPOSAL_APPROVED_WATCH_BODY_KEY
        } else {
            NotificationEvent::PlanProposalApproved.body_key()
        };
        self.line(key, &[])
    }

    /// The failed push's body: sign in again when the provider asked for it,
    /// the provider's refusal otherwise. Both name the provider and say what
    /// the watch keeps.
    fn watch_push_failed_body(&self, params: &Map<String, Value>) -> String {
        let key = if params.get(WATCH_PUSH_CAUSE_PARAM).and_then(Value::as_str)
            == Some(WATCH_PUSH_CAUSE_RECONNECT)
        {
            WATCH_PUSH_RECONNECT_BODY_KEY
        } else {
            NotificationEvent::WatchPushFailed.body_key()
        };
        self.line(key, &[&param_text(params.get("provider_name"))])
    }

    /// The body telling a coach which dates of their own plan an athlete
    /// changed: one or two dates named, more counted from the first to the
    /// last. A stored date that does not parse is shown as stored.
    fn own_plan_changed_body(&self, params: &Map<String, Value>) -> String {
        let athlete = param_text(params.get("athlete_name"));
        let dates: Vec<String> = params
            .get(OWN_PLAN_CHANGED_DATES_PARAM)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|stored| {
                let stored = param_text(Some(stored));
                CivilDate::parse_from_str(&stored, "%Y-%m-%d").map_or(stored, |date| {
                    data_access_requests::written_day(date, self.locale)
                })
            })
            .collect();
        match dates.as_slice() {
            [] => self.line(
                NotificationEvent::OwnPlanChangedCoach.title_key(),
                &[&athlete],
            ),
            [day] => self.line(
                NotificationEvent::OwnPlanChangedCoach.body_key(),
                &[&athlete, day],
            ),
            [first, second] => self.line(OWN_PLAN_CHANGED_TWO_BODY_KEY, &[&athlete, first, second]),
            [first, .., last] => self.line(
                OWN_PLAN_CHANGED_MANY_BODY_KEY,
                &[&athlete, &dates.len().to_string(), first, last],
            ),
        }
    }

    /// A roster drop's body: the one naming the athlete's app-access setting
    /// as the likely cause when the notice carries
    /// [`OFF_ROSTER_CAUSE_APP_ACCESS`], the plain drop otherwise. Both fill
    /// the event's own slots, in its order.
    fn off_roster_body(&self, event: NotificationEvent, params: &Map<String, Value>) -> String {
        let app_access = params.get(OFF_ROSTER_CAUSE_PARAM).and_then(Value::as_str)
            == Some(OFF_ROSTER_CAUSE_APP_ACCESS);
        let key = match event {
            NotificationEvent::DelegationOffRoster if app_access => {
                KEY_NOTIFICATION_DELEGATION_OFF_ROSTER_APP_ACCESS_BODY
            }
            NotificationEvent::DelegationOffCoachRoster if app_access => {
                KEY_NOTIFICATION_DELEGATION_OFF_COACH_ROSTER_APP_ACCESS_BODY
            }
            _ => event.body_key(),
        };
        self.render(key, event.body_params(), params)
    }

    /// The body telling an athlete their coach set a threshold: the coach,
    /// then the anchor named in this locale from its stored code. A code this
    /// build does not know leaves the name slot empty rather than showing the
    /// code.
    fn coach_physiology_set_body(&self, params: &Map<String, Value>) -> String {
        let anchor = params
            .get("anchor")
            .and_then(Value::as_str)
            .and_then(SportAnchorName::parse)
            .map_or_default(|name| self.line(&envelope_anchor_label_key(name.as_str()), &[]));
        self.line(
            NotificationEvent::CoachPhysiologySet.body_key(),
            &[&param_text(params.get("coach_name")), &anchor],
        )
    }

    /// A data access reminder's body: the company, the reference, and the due
    /// date written out in this locale from the ISO date the row stores. A
    /// date that does not parse is shown as stored rather than dropped.
    fn data_access_body(&self, event: NotificationEvent, params: &Map<String, Value>) -> String {
        let stored = param_text(params.get(DATA_ACCESS_DUE_ON_PARAM));
        let due = CivilDate::parse_from_str(&stored, "%Y-%m-%d").map_or(stored, |date| {
            data_access_requests::written_date(date, self.locale)
        });
        self.line(
            event.body_key(),
            &[
                &param_text(params.get(DATA_ACCESS_COMPANY_PARAM)),
                &param_text(params.get(DATA_ACCESS_REFERENCE_PARAM)),
                &due,
            ],
        )
    }

    /// The group weekly digest, one line per fact: the summary, the trend,
    /// then each member's volume, the members in fresh form and the flagged
    /// ones, each block under its own header.
    ///
    /// Composed here rather than stored as a sentence so the feed can render
    /// the same row again in whatever language the reader switches to. An
    /// entry whose code this build does not know is left out rather than
    /// shown as a key.
    ///
    /// The copy posted into the group's chat is computed over the members who
    /// share their training, and each manager's copy over the members who
    /// share with that manager, so every line — the all-clear included — is
    /// true of that set. Either opens with a line saying how many of the
    /// group that is when it is not everyone, and is that line alone when it
    /// is nobody.
    ///
    /// A week no covered member's stored history reaches has no average, so
    /// the summary and the trend drawn from that average are left out rather
    /// than written around an empty slot.
    ///
    /// When Garmin contributed to the sessions the copy was computed over
    /// ([`PARAM_GARMIN_CONTRIBUTION`]), its attribution opens the body,
    /// directly beneath the title, where Garmin's brand guidelines ask for it.
    fn group_digest_body(&self, params: &Map<String, Value>) -> String {
        let scope = self.digest_scope(params);
        if digest_coverage(params).is_some_and(|(_, covered)| covered == 0) {
            return scope.unwrap_or_default();
        }
        let attribution = params
            .get(PARAM_GARMIN_CONTRIBUTION)
            .is_some_and(|contribution| !contribution.is_null())
            .then(|| self.line(KEY_REPLY_GARMIN_ATTRIBUTION, &[]));

        let members: Vec<String> = entries(params, "members")
            .map(|m| {
                let name = param_text(m.get("name"));
                let distance = self.distance(m.get("km"));
                m.get("prev_km").filter(|v| !v.is_null()).map_or_else(
                    || self.line(KEY_GROUP_DIGEST_MEMBER_DISTANCE_LINE, &[&name, &distance]),
                    |prev| {
                        self.line(
                            KEY_GROUP_DIGEST_MEMBER_DISTANCE_LINE_PREV,
                            &[&name, &distance, &self.distance(Some(prev))],
                        )
                    },
                )
            })
            .collect();
        let highlights: Vec<String> = entries(params, "highlights")
            .map(|h| {
                self.line(
                    KEY_GROUP_DIGEST_FRESH,
                    &[&param_text(h.get("name")), &signed(h.get("form_pct"))],
                )
            })
            .collect();
        let concerns: Vec<String> = entries(params, "concerns")
            .filter_map(|c| self.concern_line(c))
            .collect();
        let all_clear = highlights.is_empty() && concerns.is_empty();

        let mut blocks: Vec<Vec<String>> = vec![
            attribution.into_iter().collect(),
            scope.into_iter().collect(),
        ];
        blocks.push(self.digest_opening(params));
        for (header, block) in [
            (KEY_GROUP_DIGEST_MEMBERS_HEADER, members),
            (KEY_GROUP_DIGEST_HIGHLIGHTS_HEADER, highlights),
            (KEY_GROUP_DIGEST_CONCERNS_HEADER, concerns),
        ] {
            if !block.is_empty() {
                let mut titled = vec![self.line(header, &[])];
                titled.extend(block);
                blocks.push(titled);
            }
        }
        if all_clear {
            blocks.push(vec![self.line(KEY_GROUP_DIGEST_ALL_CLEAR, &[])]);
        }
        let paragraphs: Vec<String> = blocks
            .into_iter()
            .filter(|block| !block.is_empty())
            .map(|block| block.join("\n"))
            .collect();
        paragraphs.join("\n\n")
    }

    /// The digest's opening lines: the summary with the group's average
    /// distance, then the trend sentence. Empty when the row carries no
    /// average, which is a week none of the covered members' histories reach.
    fn digest_opening(&self, params: &Map<String, Value>) -> Vec<String> {
        let Some(average) = params.get("avg_volume_km").filter(|km| km.is_number()) else {
            return Vec::new();
        };
        let mut lines = vec![self.line(
            KEY_GROUP_DIGEST_SUMMARY_DISTANCE,
            &[
                &whole(params.get("active_members")),
                &whole(params.get("total_members")),
                &self.distance(Some(average)),
            ],
        )];
        let trend_key = match params.get("trend").and_then(Value::as_str) {
            Some("improving") => Some(KEY_GROUP_DIGEST_TREND_IMPROVING),
            Some("declining") => Some(KEY_GROUP_DIGEST_TREND_DECLINING),
            Some("stable") => Some(KEY_GROUP_DIGEST_TREND_STABLE),
            _ => None,
        };
        if let Some(key) = trend_key {
            lines.push(self.line(key, &[]));
        }
        lines
    }

    /// The line saying how many members this copy of the digest covers, when
    /// that is fewer than the group holds: the chat copy names the command
    /// that joins it in, a manager's copy says it covers those who share with
    /// them. `None` on a row stored before either count existed, which
    /// covered everyone.
    fn digest_scope(&self, params: &Map<String, Value>) -> Option<String> {
        let (key, covered) = digest_coverage(params)?;
        let roster = params.get(PARAM_ROSTER_MEMBERS).and_then(Value::as_u64)?;
        (covered < roster).then(|| self.line(key, &[&covered.to_string(), &roster.to_string()]))
    }

    /// One flagged member's line, or `None` for a concern code this build
    /// does not know.
    fn concern_line(&self, concern: &Map<String, Value>) -> Option<String> {
        let name = param_text(concern.get("name"));
        let value = concern.get("value");
        let (key, value) = match concern.get("code").and_then(Value::as_str)? {
            CONCERN_DEEP_FATIGUE => (KEY_GROUP_DIGEST_CONCERN_DEEP_FATIGUE, signed(value)),
            CONCERN_HEAVY_BLOCK => (KEY_GROUP_DIGEST_CONCERN_HEAVY_BLOCK, signed(value)),
            CONCERN_OVERTRAINING_RISK => {
                (KEY_GROUP_DIGEST_CONCERN_OVERTRAINING_RISK, String::new())
            }
            CONCERN_INACTIVE => (KEY_GROUP_DIGEST_CONCERN_INACTIVE, whole(value)),
            CONCERN_VOLUME_DROP => (KEY_GROUP_DIGEST_CONCERN_VOLUME_DROP, whole(value)),
            _ => return None,
        };
        Some(self.line(key, &[&name, &value]))
    }

    /// `key` rendered in this renderer's locale with positional `args`.
    fn line(&self, key: &str, args: &[&str]) -> String {
        self.strings.render(key, self.locale, args)
    }

    /// A distance stored in kilometres, written in this renderer's unit
    /// system with its symbol: `41.5 km`, `25.8 mi`, `41,5 km` in French.
    /// A missing value renders as an empty slot.
    fn distance(&self, km: Option<&Value>) -> String {
        km.and_then(Value::as_f64).map_or_else(String::new, |km| {
            format!(
                "{} {}",
                decimal(self.units.distance_from_km(km), self.locale),
                self.units.distance_symbol()
            )
        })
    }
}

/// A one-decimal number in `locale`'s notation.
///
/// English writes `211.4`, and every other supported locale writes `211,4`.
/// Shared by this renderer and the chat envelope notice, so the two never
/// disagree on the separator.
#[must_use]
pub fn decimal(number: f64, locale: &str) -> String {
    let text = format!("{number:.1}");
    if locale.starts_with("en") {
        text
    } else {
        text.replace('.', ",")
    }
}

/// How many members a group digest's copy covers, with the key of the line
/// that says so: [`PARAM_SHARED_MEMBERS`] on the chat copy,
/// [`PARAM_VISIBLE_MEMBERS`] on a manager's. `None` when the row carries
/// neither.
fn digest_coverage(params: &Map<String, Value>) -> Option<(&'static str, u64)> {
    let count = |name: &str| params.get(name).and_then(Value::as_u64);
    count(PARAM_SHARED_MEMBERS)
        .map(|shared| (KEY_GROUP_DIGEST_ROOM_SCOPE, shared))
        .or_else(|| {
            count(PARAM_VISIBLE_MEMBERS).map(|visible| (KEY_GROUP_DIGEST_MANAGER_SCOPE, visible))
        })
}

/// The objects stored under `params[name]`, skipping anything that is not one.
fn entries<'p>(
    params: &'p Map<String, Value>,
    name: &str,
) -> impl Iterator<Item = &'p Map<String, Value>> {
    params
        .get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

/// A number rounded to a whole value.
fn whole(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_f64)
        .map_or_else(String::new, |number| format!("{number:.0}"))
}

/// A number rounded to a whole value with its sign always shown.
fn signed(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_f64)
        .map_or_else(String::new, |number| format!("{number:+.0}"))
}

/// The title and first line an agent message carries when its post is about
/// its recipient alone (carnet#1948), or `None` for a pointer that says only
/// who wrote. A preview with no title of its own takes the agent's name.
fn post_preview(params: &Map<String, Value>) -> Option<(&str, &str)> {
    let line = params
        .get(AGENT_MESSAGE_PREVIEW_PARAM)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|line| !line.is_empty())?;
    let title = [AGENT_MESSAGE_PREVIEW_TITLE_PARAM, "agent_name"]
        .into_iter()
        .filter_map(|name| params.get(name).and_then(Value::as_str).map(str::trim))
        .find(|title| !title.is_empty())
        .unwrap_or_default();
    Some((title, line))
}

/// A stored parameter as template text.
///
/// Triggers store display-ready strings, but a JSON number or boolean that
/// reached the row some other way still has to read as itself rather than as
/// its debug form.
fn param_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Map, Value};

    use super::{
        post_preview, MessagingStringsRegistry, NotificationEvent, NotificationTextRenderer,
        KEY_NOTIFICATION_DELEGATION_OFF_COACH_ROSTER_APP_ACCESS_BODY,
        KEY_NOTIFICATION_DELEGATION_OFF_ROSTER_APP_ACCESS_BODY, OFF_ROSTER_CAUSE_APP_ACCESS,
        OFF_ROSTER_CAUSE_PARAM,
    };

    fn params(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    /// A registry whose four roster-drop bodies are templates of the test's
    /// own, each naming its key and echoing its three slots, so a rendering
    /// says which key the renderer took and what filled each slot, whatever
    /// words the catalogue holds.
    fn roster_drop_strings() -> MessagingStringsRegistry {
        let strings = MessagingStringsRegistry::new();
        for (key, label) in [
            (
                NotificationEvent::DelegationOffRoster.body_key(),
                "coach drop",
            ),
            (
                KEY_NOTIFICATION_DELEGATION_OFF_ROSTER_APP_ACCESS_BODY,
                "coach app access",
            ),
            (
                NotificationEvent::DelegationOffCoachRoster.body_key(),
                "member drop",
            ),
            (
                KEY_NOTIFICATION_DELEGATION_OFF_COACH_ROSTER_APP_ACCESS_BODY,
                "member app access",
            ),
        ] {
            strings.update(
                key,
                "en",
                format!("{label}: {{0}} / {{1}} / {{2}}"),
                String::new(),
            );
        }
        strings
    }

    #[test]
    fn an_app_access_drop_names_the_setting_to_both_sides() {
        let strings = roster_drop_strings();
        let renderer = NotificationTextRenderer::new(&strings, "en");
        let coach = params(json!({
            "member_name": "Alex",
            "group_name": "Squad",
            "platform_name": "Intervals.icu",
            OFF_ROSTER_CAUSE_PARAM: OFF_ROSTER_CAUSE_APP_ACCESS,
        }));
        assert_eq!(
            renderer.body(NotificationEvent::DelegationOffRoster, &coach),
            "coach app access: Alex / Squad / Intervals.icu",
            "bug: the coach's app-access drop does not name the setting, or fills the wrong slots"
        );
        let member = params(json!({
            "coach_name": "Casey",
            "group_name": "Squad",
            "platform_name": "Intervals.icu",
            OFF_ROSTER_CAUSE_PARAM: OFF_ROSTER_CAUSE_APP_ACCESS,
        }));
        assert_eq!(
            renderer.body(NotificationEvent::DelegationOffCoachRoster, &member),
            "member app access: Casey / Squad / Intervals.icu",
            "bug: the member's app-access drop does not name the setting, or fills the wrong slots"
        );
    }

    #[test]
    fn a_drop_without_the_cause_keeps_the_plain_body() {
        let strings = roster_drop_strings();
        let renderer = NotificationTextRenderer::new(&strings, "en");
        let coach = params(json!({
            "member_name": "Sam",
            "group_name": "Squad",
            "platform_name": "TrainingPeaks",
        }));
        assert_eq!(
            renderer.body(NotificationEvent::DelegationOffRoster, &coach),
            "coach drop: Sam / Squad / TrainingPeaks",
            "bug: a coach's drop with no cause names the app-access setting"
        );
        let member = params(json!({
            "coach_name": "Casey",
            "group_name": "Squad",
            "platform_name": "TrainingPeaks",
            OFF_ROSTER_CAUSE_PARAM: "something_else",
        }));
        assert_eq!(
            renderer.body(NotificationEvent::DelegationOffCoachRoster, &member),
            "member drop: Casey / Squad / TrainingPeaks",
            "bug: a member's drop with a cause other than app access names the setting"
        );
    }

    #[test]
    fn a_preview_reads_under_its_own_title_or_the_agents() {
        let titled = params(json!({
            "agent_name": "Agent Analyse",
            "preview": "Belle sortie ce matin.",
            "preview_title": "Mon brief",
        }));
        assert_eq!(
            post_preview(&titled),
            Some(("Mon brief", "Belle sortie ce matin.")),
            "bug: a preview does not read under the routine's own name"
        );
        let untitled = params(json!({
            "agent_name": "Agent Analyse",
            "preview": "Belle sortie ce matin.",
            "preview_title": " ",
        }));
        assert_eq!(
            post_preview(&untitled),
            Some(("Agent Analyse", "Belle sortie ce matin.")),
            "bug: a preview with a blank title does not read under the agent's name"
        );
    }

    #[test]
    fn no_line_is_no_preview() {
        assert_eq!(
            post_preview(&params(json!({ "agent_name": "Agent Analyse" }))),
            None,
            "bug: an agent message with no line reads as a preview"
        );
        assert_eq!(
            post_preview(&params(json!({ "agent_name": "A", "preview": "  " }))),
            None,
            "bug: a blank line does not leave the pointer"
        );
    }
}

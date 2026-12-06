// ABOUTME: What's New — the product-updates email choice, its consent vocabulary, and the post a publish carries
// ABOUTME: Serde shapes with their validation: a post is checked whole before it is stored or announced (carnet#2015, carnet#2016)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # What's New
//!
//! Two things share this vocabulary:
//!
//! - **The email choice.** Whether a person wants What's New by email, and how
//!   often ([`ProductUpdateEmailFrequency`]). Every change is recorded with
//!   how it was given ([`ProductUpdateConsentSource`]), where
//!   ([`ProductUpdateSurface`]) and the wording shown
//!   ([`PRODUCT_UPDATES_WORDING_VERSION`]): that receipt is the proof of
//!   consent Canada's anti-spam law asks for.
//! - **The posts.** One post per ISO week or per launch, written in French and
//!   English (Spanish, German and Portuguese optional, read in English when
//!   absent). [`WhatsNewContent::validate`] is the one check a post passes
//!   before it is stored, so the app never renders a post it cannot draw.

use std::collections::HashSet;
use std::fmt;

use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::{AppError, AppResult};

/// The version of the words a person agreed to when they said yes to What's
/// New by email: the sign-up box, the Home ask and the Settings choice.
///
/// Recorded on every consent receipt. Persisted: a receipt keeps the version
/// it was given under, so a change to those words is a new version here.
pub const PRODUCT_UPDATES_WORDING_VERSION: &str = "2026-12-06";

/// Destinations a post's call to action may open.
///
/// Ids of the app's surface and settings-pane registry (`USER_SURFACES` and
/// `SETTINGS_PANES` in `@pierre/shared-constants`), which every client turns
/// into its own route. The athlete-facing ones only: the admin console, the billing screen and the
/// token panes are gated, so a link to them would open nothing for most
/// readers.
pub const WHATS_NEW_CTA_DESTINATIONS: &[&str] = &[
    "home",
    "plan",
    "chat",
    "discover",
    "profile",
    "physiology",
    "connections",
    "gear",
    "coaching",
    "messaging",
    "notifications",
    "memory",
    "privacy",
    "about",
    "account",
];

/// Longest slug a post may carry.
const MAX_SLUG_CHARS: usize = 80;

/// How often a person wants What's New by email.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductUpdateEmailFrequency {
    /// No email. What's New still shows in the app.
    #[default]
    Off,
    /// Only the major launches.
    Launches,
    /// Every week something changed, launches included.
    Weekly,
}

impl ProductUpdateEmailFrequency {
    /// The stored spelling. Persisted: rows carry it, and the table's CHECK
    /// names all three.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Launches => "launches",
            Self::Weekly => "weekly",
        }
    }

    /// Read the stored spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Off, Self::Launches, Self::Weekly]
            .into_iter()
            .find(|frequency| frequency.as_str() == value)
    }
}

/// How a change to the email choice was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductUpdateConsentSource {
    /// The choice in Settings.
    Settings,
    /// The ask above Home's composer: its yes, or its "not now".
    InAppAsk,
    /// The sign-up form's box.
    Signup,
    /// The box on the form that accepts an invitation.
    Invitation,
    /// An account reset, which turns the email off before it wipes the choice.
    AccountReset,
    /// The one-click unsubscribe link of an email, reported by Resend.
    UnsubscribeLink,
}

impl ProductUpdateConsentSource {
    /// The stored spelling. Persisted: receipts carry it, and the table's
    /// CHECK names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::InAppAsk => "in_app_ask",
            Self::Signup => "signup",
            Self::Invitation => "invitation",
            Self::AccountReset => "account_reset",
            Self::UnsubscribeLink => "unsubscribe_link",
        }
    }

    /// Whether a change from here answers the ask, so Home stops asking: the
    /// ask itself, and a form that showed the box.
    #[must_use]
    pub const fn answers_the_ask(self) -> bool {
        matches!(self, Self::InAppAsk | Self::Signup | Self::Invitation)
    }
}

/// Where a change to the email choice was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductUpdateSurface {
    /// The web app.
    Web,
    /// The iPhone app.
    Ios,
    /// An email: its unsubscribe link.
    Email,
    /// No person made it: the server did, for an account reset.
    Server,
}

impl ProductUpdateSurface {
    /// The stored spelling. Persisted on every receipt.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Ios => "ios",
            Self::Email => "email",
            Self::Server => "server",
        }
    }
}

/// What one person chose about What's New by email.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProductUpdatePreferences {
    /// How often they want it.
    pub email_frequency: ProductUpdateEmailFrequency,
    /// When they answered the ask (on Home, or on a form that showed the box);
    /// `None` while it has never been put to them.
    pub ask_seen_at: Option<Timestamp>,
}

impl ProductUpdatePreferences {
    /// Whether Home should ask: never answered, and no email chosen elsewhere.
    #[must_use]
    pub const fn ask_pending(&self) -> bool {
        self.ask_seen_at.is_none()
            && matches!(self.email_frequency, ProductUpdateEmailFrequency::Off)
    }
}

/// Whether a post is the week's digest or a launch of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsNewPostKind {
    /// The week's changes.
    Weekly,
    /// One major launch.
    Launch,
}

impl WhatsNewPostKind {
    /// The stored spelling. Persisted: rows carry it, and the table's CHECK
    /// names both.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Weekly => "weekly",
            Self::Launch => "launch",
        }
    }

    /// Read the stored spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Weekly, Self::Launch]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

/// An ISO 8601 week, written `2026-W49`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IsoWeek {
    /// The ISO week-numbering year.
    year: u16,
    /// The week, 1 to 53.
    week: u8,
}

impl IsoWeek {
    /// Read `YYYY-Www`: a four-digit year, a capital `W`, and a two-digit week
    /// from 01 to 53.
    ///
    /// # Errors
    /// An invalid-input error naming the value when it has any other shape.
    pub fn parse(value: &str) -> AppResult<Self> {
        let refuse = || {
            AppError::invalid_input(format!(
                "week {value:?} is not an ISO week such as 2026-W49"
            ))
        };
        let (year, week) = value.split_once("-W").ok_or_else(refuse)?;
        let all_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        if year.len() != 4 || week.len() != 2 || !all_digits(year) || !all_digits(week) {
            return Err(refuse());
        }
        let year: u16 = year.parse().map_err(|_| refuse())?;
        let week: u8 = week.parse().map_err(|_| refuse())?;
        if !(1..=53).contains(&week) {
            return Err(refuse());
        }
        Ok(Self { year, week })
    }

    /// The week number, 1 to 53: what a notice names ("week 49").
    #[must_use]
    pub const fn week(self) -> u8 {
        self.week
    }
}

impl fmt::Display for IsoWeek {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-W{:02}", self.year, self.week)
    }
}

/// Check a post's slug: 1 to 80 ASCII letters, digits and hyphens, starting
/// with a letter or a digit (`2026-W49`, `2026-12-06-launch-routines`).
///
/// # Errors
/// An invalid-input error naming the slug when it has any other shape.
pub fn validate_whats_new_slug(slug: &str) -> AppResult<()> {
    let starts_well = slug
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric());
    let charset = slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if starts_well && charset && slug.len() <= MAX_SLUG_CHARS {
        Ok(())
    } else {
        Err(AppError::invalid_input(format!(
            "slug {slug:?} must be 1 to {MAX_SLUG_CHARS} letters, digits and hyphens, starting with a letter or a digit"
        )))
    }
}

/// Who an entry is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsNewAudience {
    /// Everyone who trains.
    Athlete,
    /// People who coach others.
    Coach,
}

/// Where the change an entry describes can be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsNewSurface {
    /// The web app.
    Web,
    /// The iPhone app.
    Iphone,
    /// A linked chat (Telegram, `WhatsApp`, ...).
    Chat,
    /// Every surface.
    Everywhere,
}

/// How an entry is laid out in its week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsNewWeight {
    /// The week's lead card; at most one per language.
    Headline,
    /// An ordinary entry.
    Normal,
    /// A fix, listed under "Fixed".
    Fix,
}

/// An entry's call to action: a button that opens one destination of the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsNewCta {
    /// The button's words.
    pub label: String,
    /// The destination it opens: one of [`WHATS_NEW_CTA_DESTINATIONS`].
    pub screen: String,
}

/// One change, as a post tells it in one language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsNewEntry {
    /// The entry's id, unique within its language (`2026-12-04-tap-check-ins`).
    pub id: String,
    /// Who it is for; never empty.
    pub audience: Vec<WhatsNewAudience>,
    /// Where it can be seen; never empty.
    pub surface: Vec<WhatsNewSurface>,
    /// How it is laid out.
    pub weight: WhatsNewWeight,
    /// Its heading.
    pub title: String,
    /// Its text.
    pub body: String,
    /// Its button, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cta: Option<WhatsNewCta>,
}

impl WhatsNewEntry {
    /// Whether only coaches are meant to read it: every audience it names is
    /// [`WhatsNewAudience::Coach`].
    #[must_use]
    pub fn coach_only(&self) -> bool {
        !self.audience.is_empty()
            && self
                .audience
                .iter()
                .all(|audience| *audience == WhatsNewAudience::Coach)
    }

    /// Check one entry; `at` names it in the error (`content.fr.entries[2]`).
    fn validate(&self, at: &str) -> AppResult<()> {
        require_text(&self.id, &format!("{at}.id"))?;
        require_text(&self.title, &format!("{at}.title"))?;
        require_text(&self.body, &format!("{at}.body"))?;
        if self.audience.is_empty() {
            return Err(AppError::invalid_input(format!(
                "{at}.audience names no one"
            )));
        }
        if self.surface.is_empty() {
            return Err(AppError::invalid_input(format!(
                "{at}.surface names nowhere"
            )));
        }
        if let Some(cta) = &self.cta {
            require_text(&cta.label, &format!("{at}.cta.label"))?;
            if !WHATS_NEW_CTA_DESTINATIONS.contains(&cta.screen.as_str()) {
                return Err(AppError::invalid_input(format!(
                    "{at}.cta.screen {:?} is not a destination the app opens; use one of {}",
                    cta.screen,
                    WHATS_NEW_CTA_DESTINATIONS.join(", ")
                )));
            }
        }
        Ok(())
    }
}

/// A post in one language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsNewLocaleContent {
    /// The email's subject.
    pub subject: String,
    /// The email's preview line.
    pub preview: String,
    /// The one-line notice the in-app notification carries.
    pub notice: String,
    /// The opening paragraph.
    pub intro: String,
    /// Who signs it ("Phil et JF").
    pub signoff: String,
    /// The changes, in the order they are told; never empty.
    pub entries: Vec<WhatsNewEntry>,
}

impl WhatsNewLocaleContent {
    /// Check one language; `at` names it in the error (`content.fr`).
    fn validate(&self, at: &str) -> AppResult<()> {
        require_text(&self.subject, &format!("{at}.subject"))?;
        require_text(&self.preview, &format!("{at}.preview"))?;
        require_text(&self.notice, &format!("{at}.notice"))?;
        require_text(&self.intro, &format!("{at}.intro"))?;
        require_text(&self.signoff, &format!("{at}.signoff"))?;
        if self.entries.is_empty() {
            return Err(AppError::invalid_input(format!(
                "{at}.entries is empty: a post tells at least one change"
            )));
        }
        let mut ids = HashSet::new();
        let mut headlines = 0_usize;
        for (index, entry) in self.entries.iter().enumerate() {
            let entry_at = format!("{at}.entries[{index}]");
            entry.validate(&entry_at)?;
            if !ids.insert(entry.id.as_str()) {
                return Err(AppError::invalid_input(format!(
                    "{entry_at}.id {:?} appears twice in {at}",
                    entry.id
                )));
            }
            if entry.weight == WhatsNewWeight::Headline {
                headlines += 1;
            }
        }
        if headlines > 1 {
            return Err(AppError::invalid_input(format!(
                "{at} has {headlines} headline entries; a post leads with one at most"
            )));
        }
        Ok(())
    }
}

/// A post's words in every language it is written in: the body of a publish
/// and the stored `whats_new_posts.content`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsNewContent {
    /// French, always written.
    pub fr: WhatsNewLocaleContent,
    /// English, always written: what a language left out is read in.
    pub en: WhatsNewLocaleContent,
    /// Spanish, when written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub es: Option<WhatsNewLocaleContent>,
    /// German, when written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub de: Option<WhatsNewLocaleContent>,
    /// Portuguese, when written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pt: Option<WhatsNewLocaleContent>,
}

impl WhatsNewContent {
    /// Check every language the post is written in.
    ///
    /// # Errors
    /// An invalid-input error naming the first field that fails: a blank text,
    /// an empty entry list, an entry with no audience or no surface, two
    /// entries with one id, more than one headline, or a call to action that
    /// opens nothing the app knows.
    pub fn validate(&self) -> AppResult<()> {
        for (locale, content) in self.written() {
            content.validate(&format!("content.{locale}"))?;
        }
        Ok(())
    }

    /// The post in `locale`, and the locale it is actually written in: a
    /// language the post leaves out, or one the app does not speak, is read
    /// in English.
    #[must_use]
    pub fn for_locale(&self, locale: &str) -> (&'static str, &WhatsNewLocaleContent) {
        let written = match locale {
            "fr" => Some(("fr", &self.fr)),
            "es" => self.es.as_ref().map(|content| ("es", content)),
            "de" => self.de.as_ref().map(|content| ("de", content)),
            "pt" => self.pt.as_ref().map(|content| ("pt", content)),
            _ => None,
        };
        written.unwrap_or(("en", &self.en))
    }

    /// Every language the post is written in, with its code.
    fn written(&self) -> Vec<(&'static str, &WhatsNewLocaleContent)> {
        let optional = [("es", &self.es), ("de", &self.de), ("pt", &self.pt)];
        let mut written = vec![("fr", &self.fr), ("en", &self.en)];
        written.extend(
            optional
                .into_iter()
                .filter_map(|(locale, content)| content.as_ref().map(|content| (locale, content))),
        );
        written
    }
}

/// A stored post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsNewPost {
    /// The post's id.
    pub id: Uuid,
    /// Its unique slug.
    pub slug: String,
    /// The week's digest or a launch.
    pub kind: WhatsNewPostKind,
    /// The ISO week it belongs to.
    pub week: IsoWeek,
    /// Its words in every language it is written in.
    pub content: WhatsNewContent,
    /// When it was published.
    pub published_at: Timestamp,
    /// The admin who published it; `None` for a service token, or once that
    /// admin's account is gone.
    pub published_by: Option<Uuid>,
    /// When the row was written.
    pub created_at: Timestamp,
    /// The email broadcasts its publish created, one per segment; empty when
    /// it was not sent by email.
    pub email_broadcasts: Vec<WhatsNewBroadcast>,
}

/// One email broadcast a publish created: the segment it went to and the id
/// Resend gave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsNewBroadcast {
    /// The segment key (`weekly-fr`, `launches-en`).
    pub segment: String,
    /// Resend's id for the broadcast.
    pub id: String,
}

/// The language group a person's What's New email is written in.
///
/// French readers get French; everyone else reads English, which is what a
/// post leaves out of every other language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProductUpdateLocaleGroup {
    /// French.
    Fr,
    /// English, and every language a post leaves out.
    En,
}

impl ProductUpdateLocaleGroup {
    /// Both groups, French first.
    pub const ALL: [Self; 2] = [Self::Fr, Self::En];

    /// The group a person reading in `locale` gets.
    #[must_use]
    pub fn of(locale: &str) -> Self {
        if locale == "fr" {
            Self::Fr
        } else {
            Self::En
        }
    }

    /// The group's locale code, also the suffix of its segment keys.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fr => "fr",
            Self::En => "en",
        }
    }

    /// The segment a person with `frequency` sits in, as
    /// `<frequency>-<group>` (`weekly-fr`); `None` for `off`, which sits in
    /// none.
    #[must_use]
    pub fn segment_key(self, frequency: ProductUpdateEmailFrequency) -> Option<String> {
        match frequency {
            ProductUpdateEmailFrequency::Off => None,
            ProductUpdateEmailFrequency::Launches | ProductUpdateEmailFrequency::Weekly => {
                Some(format!("{}-{}", frequency.as_str(), self.as_str()))
            }
        }
    }
}

impl WhatsNewPostKind {
    /// The email choices a post of this kind is sent to: a weekly post to
    /// the weekly readers, a launch to them and to the launches-only readers.
    #[must_use]
    pub const fn email_frequencies(self) -> &'static [ProductUpdateEmailFrequency] {
        match self {
            Self::Weekly => &[ProductUpdateEmailFrequency::Weekly],
            Self::Launch => &[
                ProductUpdateEmailFrequency::Weekly,
                ProductUpdateEmailFrequency::Launches,
            ],
        }
    }
}

/// A text field a post must fill: blank or whitespace is refused.
fn require_text(value: &str, at: &str) -> AppResult<()> {
    if value.trim().is_empty() {
        Err(AppError::invalid_input(format!("{at} is blank")))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, weight: WhatsNewWeight) -> WhatsNewEntry {
        WhatsNewEntry {
            id: id.to_owned(),
            audience: vec![WhatsNewAudience::Athlete],
            surface: vec![WhatsNewSurface::Web],
            weight,
            title: "Tap check-ins".to_owned(),
            body: "Answer the morning check-in with one tap.".to_owned(),
            cta: Some(WhatsNewCta {
                label: "Open my plan".to_owned(),
                screen: "plan".to_owned(),
            }),
        }
    }

    fn locale(entries: Vec<WhatsNewEntry>) -> WhatsNewLocaleContent {
        WhatsNewLocaleContent {
            subject: "What's new".to_owned(),
            preview: "Tap check-ins".to_owned(),
            notice: "Tap check-ins are here".to_owned(),
            intro: "This week".to_owned(),
            signoff: "Phil and JF".to_owned(),
            entries,
        }
    }

    fn content() -> WhatsNewContent {
        WhatsNewContent {
            fr: locale(vec![entry("a", WhatsNewWeight::Headline)]),
            en: locale(vec![entry("a", WhatsNewWeight::Headline)]),
            es: None,
            de: None,
            pt: None,
        }
    }

    #[test]
    fn a_complete_post_passes_and_round_trips_through_json() -> Result<(), serde_json::Error> {
        let post = content();
        assert!(post.validate().is_ok(), "bug: a complete post is refused");
        let wire = serde_json::to_value(&post)?;
        assert!(
            wire.get("es").is_none(),
            "bug: an unwritten language is serialized: {wire}"
        );
        let back: WhatsNewContent = serde_json::from_value(wire)?;
        assert_eq!(back, post, "bug: the post does not read back as written");
        Ok(())
    }

    #[test]
    fn a_post_without_french_or_with_an_unknown_language_does_not_parse(
    ) -> Result<(), serde_json::Error> {
        let english = serde_json::to_value(locale(vec![entry("a", WhatsNewWeight::Normal)]))?;
        let without_french = serde_json::json!({ "en": english });
        assert!(
            serde_json::from_value::<WhatsNewContent>(without_french).is_err(),
            "bug: French is required but a post without it parsed"
        );
        let mut extra = serde_json::to_value(content())?;
        extra["it"] = extra["en"].clone();
        assert!(
            serde_json::from_value::<WhatsNewContent>(extra).is_err(),
            "bug: a language the app does not publish in was accepted"
        );
        Ok(())
    }

    #[test]
    fn two_headlines_in_one_language_are_refused() {
        let mut post = content();
        post.en.entries.push(entry("b", WhatsNewWeight::Headline));
        let err = post.validate().expect_err("two headlines must be refused");
        assert!(
            err.to_string()
                .contains("content.en has 2 headline entries"),
            "bug: the refusal does not name the language: {err}"
        );
    }

    #[test]
    fn a_duplicate_id_a_blank_text_and_an_unknown_destination_are_refused() {
        let mut duplicate = content();
        duplicate
            .fr
            .entries
            .push(entry("a", WhatsNewWeight::Normal));
        assert!(
            duplicate.validate().is_err(),
            "bug: two entries sharing an id passed"
        );

        let mut blank = content();
        blank.fr.notice = "  ".to_owned();
        let err = blank
            .validate()
            .expect_err("a blank notice must be refused");
        assert!(
            err.to_string().contains("content.fr.notice is blank"),
            "bug: the refusal does not name the blank field: {err}"
        );

        let mut nowhere = content();
        nowhere.en.entries[0].cta = Some(WhatsNewCta {
            label: "Open".to_owned(),
            screen: "admin-console".to_owned(),
        });
        let err = nowhere
            .validate()
            .expect_err("a gated destination must be refused");
        assert!(
            err.to_string().contains("content.en.entries[0].cta.screen"),
            "bug: the refusal does not name the field: {err}"
        );

        let mut no_one = content();
        no_one.en.entries[0].audience.clear();
        assert!(
            no_one.validate().is_err(),
            "bug: an entry for no one passed"
        );
    }

    #[test]
    fn a_written_language_is_read_as_written_and_any_other_in_english() {
        let mut post = content();
        post.fr.intro = "Cette semaine".to_owned();
        let mut spanish = locale(vec![entry("a", WhatsNewWeight::Normal)]);
        spanish.intro = "Esta semana".to_owned();
        post.es = Some(spanish);

        assert_eq!(
            post.for_locale("fr"),
            ("fr", &post.fr),
            "bug: French is not read in French"
        );
        assert_eq!(
            post.for_locale("es").1.intro,
            "Esta semana",
            "bug: a written Spanish is not read"
        );
        // German is not written, and Italian is not spoken: both read English.
        assert_eq!(
            post.for_locale("de").0,
            "en",
            "bug: an unwritten language does not fall back to English"
        );
        assert_eq!(
            post.for_locale("it").0,
            "en",
            "bug: a language the app does not speak does not read English"
        );
    }

    #[test]
    fn an_entry_is_coach_only_when_every_audience_is_coach() {
        let mut item = entry("a", WhatsNewWeight::Normal);
        assert!(
            !item.coach_only(),
            "bug: an athlete entry read as coach-only"
        );
        item.audience = vec![WhatsNewAudience::Coach];
        assert!(item.coach_only(), "bug: a coach entry read as for everyone");
        item.audience = vec![WhatsNewAudience::Athlete, WhatsNewAudience::Coach];
        assert!(
            !item.coach_only(),
            "bug: an entry for both read as coach-only"
        );
    }

    #[test]
    fn an_iso_week_parses_its_one_shape_and_names_its_number() {
        let week = IsoWeek::parse("2026-W49").expect("a well-formed week");
        assert_eq!(week.week(), 49, "bug: the week number is misread");
        assert_eq!(
            week.to_string(),
            "2026-W49",
            "bug: the week is not written back in its shape"
        );
        assert_eq!(
            IsoWeek::parse("2027-W01").map(IsoWeek::week).ok(),
            Some(1),
            "bug: a leading zero is misread"
        );
        for bad in [
            "2026-W54", "2026-W00", "2026-w49", "2026W49", "26-W49", "2026-W4", "",
        ] {
            assert!(
                IsoWeek::parse(bad).is_err(),
                "bug: {bad:?} parsed as a week"
            );
        }
    }

    #[test]
    fn a_slug_is_letters_digits_and_hyphens() {
        assert!(
            validate_whats_new_slug("2026-W49").is_ok(),
            "bug: a weekly slug is refused"
        );
        assert!(
            validate_whats_new_slug("2026-12-06-launch-routines").is_ok(),
            "bug: a launch slug is refused"
        );
        let too_long = "a".repeat(81);
        for bad in ["", "-2026", "2026 W49", "2026/W49", too_long.as_str()] {
            assert!(
                validate_whats_new_slug(bad).is_err(),
                "bug: {bad:?} passed as a slug"
            );
        }
    }

    #[test]
    fn the_ask_is_pending_only_while_unanswered_and_off() {
        let fresh = ProductUpdatePreferences::default();
        assert!(
            fresh.ask_pending(),
            "bug: a person never asked is not asked"
        );
        let subscribed = ProductUpdatePreferences {
            email_frequency: ProductUpdateEmailFrequency::Weekly,
            ask_seen_at: None,
        };
        assert!(
            !subscribed.ask_pending(),
            "bug: a person who chose email in Settings is still asked"
        );
        let answered = ProductUpdatePreferences {
            email_frequency: ProductUpdateEmailFrequency::Off,
            ask_seen_at: Some(Timestamp::now()),
        };
        assert!(
            !answered.ask_pending(),
            "bug: an answered ask is asked again"
        );
    }

    #[test]
    fn stored_spellings_read_back_and_unknown_ones_do_not() {
        for frequency in [
            ProductUpdateEmailFrequency::Off,
            ProductUpdateEmailFrequency::Launches,
            ProductUpdateEmailFrequency::Weekly,
        ] {
            assert_eq!(
                ProductUpdateEmailFrequency::parse(frequency.as_str()),
                Some(frequency),
                "bug: {frequency:?} does not read back from its spelling"
            );
        }
        assert_eq!(
            ProductUpdateEmailFrequency::parse("daily"),
            None,
            "bug: a frequency the table refuses was read"
        );
        for kind in [WhatsNewPostKind::Weekly, WhatsNewPostKind::Launch] {
            assert_eq!(
                WhatsNewPostKind::parse(kind.as_str()),
                Some(kind),
                "bug: {kind:?} does not read back from its spelling"
            );
        }
        assert_eq!(
            WhatsNewPostKind::parse("monthly"),
            None,
            "bug: a kind the table refuses was read"
        );
    }

    #[test]
    fn a_reader_sits_in_one_segment_by_frequency_and_language_group() {
        assert_eq!(
            ProductUpdateLocaleGroup::of("fr").segment_key(ProductUpdateEmailFrequency::Weekly),
            Some("weekly-fr".to_owned()),
            "bug: a French weekly reader is not in weekly-fr"
        );
        for locale in ["en", "es", "de", "pt"] {
            assert_eq!(
                ProductUpdateLocaleGroup::of(locale)
                    .segment_key(ProductUpdateEmailFrequency::Launches),
                Some("launches-en".to_owned()),
                "bug: a {locale} reader does not read English"
            );
        }
        assert_eq!(
            ProductUpdateLocaleGroup::Fr.segment_key(ProductUpdateEmailFrequency::Off),
            None,
            "bug: a person who said no sits in a segment"
        );
        assert_eq!(
            WhatsNewPostKind::Launch.email_frequencies(),
            &[
                ProductUpdateEmailFrequency::Weekly,
                ProductUpdateEmailFrequency::Launches
            ],
            "bug: a launch does not reach the launches-only readers"
        );
        assert_eq!(
            WhatsNewPostKind::Weekly.email_frequencies(),
            &[ProductUpdateEmailFrequency::Weekly],
            "bug: a weekly post reaches the launches-only readers"
        );
    }

    #[test]
    fn only_the_ask_and_the_forms_answer_the_ask() {
        for source in [
            ProductUpdateConsentSource::InAppAsk,
            ProductUpdateConsentSource::Signup,
            ProductUpdateConsentSource::Invitation,
        ] {
            assert!(
                source.answers_the_ask(),
                "bug: {source:?} leaves Home asking"
            );
        }
        for source in [
            ProductUpdateConsentSource::Settings,
            ProductUpdateConsentSource::AccountReset,
            ProductUpdateConsentSource::UnsubscribeLink,
        ] {
            assert!(
                !source.answers_the_ask(),
                "bug: {source:?} silences an ask it never showed"
            );
        }
    }
}

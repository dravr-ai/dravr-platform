// ABOUTME: Sends a What's New post by email: one Resend broadcast per language segment, rendered in the segment's language
// ABOUTME: Words from the string catalogue; a weekly post reaches the weekly topic only, a launch every reader (carnet#2042)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What's New by email (carnet#2017).
//!
//! A publish with `send_email` renders the post once per language group —
//! French, and English for everyone else — with the words around it from the
//! string catalogue (`email.whats_new.*`, and the coaches' section label under
//! `humanCoach.whatsNew.*`), then creates one broadcast per language segment,
//! sent at once. A weekly post's broadcasts go to the weekly topic's
//! subscribers alone; a launch's to every reader of the segment, weekly and
//! launches-only alike (carnet#2042). A dry run renders and addresses every
//! broadcast and creates none.
//!
//! Every piece of configuration is checked before anything is stored or sent,
//! and a missing one is named in the refusal.

use std::collections::BTreeMap;
use std::fmt;

use dravr_tronc::dates::Timestamp;
use dravr_tronc::notifications::{ResendBroadcast, ResendClient};
use pierre_config::environment::ServerConfig;
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::api_inner_client;
use pierre_core::models::{
    IsoWeek, ProductUpdateLocaleGroup, WhatsNewBroadcast, WhatsNewContent, WhatsNewPostKind,
};
use pierre_email::whats_new::{
    render_whats_new_email, OtherLanguage, RenderedWhatsNewEmail, WhatsNewEmail,
    WhatsNewEmailStrings,
};

use crate::data_access_requests::written_date;
use crate::product_update_contacts::refused;

/// "What's new in Dravr".
const KEY_HEADING: &str = "email.whats_new.heading";
/// "Week {0} · {1}": the week number and the publication date.
const KEY_WEEK: &str = "email.whats_new.week";
/// The athletes' section.
const KEY_FOR_ATHLETES: &str = "email.whats_new.for_athletes";
/// The coaches' section: words for a human coach, under `humanCoach.*`
/// (ADR-026).
const KEY_FOR_COACHES: &str = "humanCoach.whatsNew.emailSection";
/// The fixes.
const KEY_FIXED: &str = "email.whats_new.fixed";
/// The link to everything new in the app.
const KEY_CHANGELOG: &str = "email.whats_new.changelog";
/// Why the reader gets the email.
const KEY_FOOTER_REASON: &str = "email.whats_new.footer_reason";
/// The link to major launches only.
const KEY_FOOTER_LAUNCHES: &str = "email.whats_new.footer_launches";
/// The unsubscribe link.
const KEY_FOOTER_UNSUBSCRIBE: &str = "email.whats_new.footer_unsubscribe";
/// The link to the choice in Settings.
const KEY_FOOTER_SETTINGS: &str = "email.whats_new.footer_settings";
/// "Dravr Inc. · {0}": the mailing address.
const KEY_FOOTER_ADDRESS: &str = "email.whats_new.footer_address";

/// A post as it is sent.
#[derive(Debug, Clone, Copy)]
pub struct OutgoingPost<'post> {
    /// Its slug: the campaign every link names.
    pub slug: &'post str,
    /// The week's digest or a launch.
    pub kind: WhatsNewPostKind,
    /// The ISO week it belongs to.
    pub week: IsoWeek,
    /// Its words.
    pub content: &'post WhatsNewContent,
    /// When it is published, for the date beside the week.
    pub published_at: Timestamp,
}

/// One broadcast to create: the segment, the topic it is limited to, and the
/// email rendered for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedBroadcast {
    /// The segment key, the language group: `fr` or `en`.
    pub segment: String,
    /// Resend's id for the segment.
    segment_id: String,
    /// The topic whose subscribers alone receive it: the weekly topic for a
    /// weekly post, none for a launch.
    topic_id: Option<String>,
    /// The email, in the segment's language.
    email: RenderedWhatsNewEmail,
}

/// Some broadcasts were created and one was refused: what was created stays
/// created, and is what the post records.
#[derive(Debug)]
pub struct BroadcastFailure {
    /// The broadcasts created before the refusal.
    pub created: Vec<WhatsNewBroadcast>,
    /// The segment Resend refused.
    pub segment: String,
    /// Why.
    pub error: AppError,
}

/// Sends What's New posts by email.
pub struct WhatsNewMailer {
    /// The Resend API, under the server's key.
    client: ResendClient,
    /// The sender.
    from: String,
    /// Where a reply goes.
    reply_to: Option<String>,
    /// Language group to Resend segment id.
    segments: BTreeMap<String, String>,
    /// The Resend topic the weekly readers are subscribed to.
    weekly_topic: String,
    /// The sender's postal address.
    mailing_address: String,
    /// The app's origin, which every link opens.
    app_base_url: String,
}

impl fmt::Debug for WhatsNewMailer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WhatsNewMailer")
            .field("segments", &self.segments.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl WhatsNewMailer {
    /// The mailer this deployment's configuration makes.
    ///
    /// # Errors
    /// An invalid-input error naming every variable that is missing (in CI
    /// mode the API key counts as missing, as no mail is sent there).
    pub fn from_config(config: &ServerConfig) -> AppResult<Self> {
        let email = &config.product_updates_email;
        let api_key = config.resend_sending_key();
        let app_base_url = config.frontend_url.as_deref().filter(|url| !url.is_empty());
        let missing: Vec<&str> = [
            ("RESEND_API_KEY", api_key.is_none()),
            ("RESEND_PRODUCT_UPDATES_FROM", email.from.is_none()),
            ("RESEND_PRODUCT_UPDATES_SEGMENTS", email.segments.is_empty()),
            (
                "RESEND_PRODUCT_UPDATES_WEEKLY_TOPIC",
                email.weekly_topic.is_none(),
            ),
            (
                "PRODUCT_UPDATES_MAILING_ADDRESS",
                email.mailing_address.is_none(),
            ),
            ("FRONTEND_URL", app_base_url.is_none()),
            // Without it every unsubscribe Resend reports is refused, and
            // the next sync would subscribe the person again.
            (
                "RESEND_WEBHOOK_SECRET",
                config.webhooks.resend_secret.is_none(),
            ),
        ]
        .into_iter()
        .filter_map(|(name, absent)| absent.then_some(name))
        .collect();
        let (
            Some(api_key),
            Some(from),
            Some(weekly_topic),
            Some(mailing_address),
            Some(app_base_url),
            true,
        ) = (
            api_key,
            email.from.clone(),
            email.weekly_topic.clone(),
            email.mailing_address.clone(),
            app_base_url,
            missing.is_empty(),
        )
        else {
            return Err(not_configured(&missing));
        };
        let client = ResendClient::with_api_origin(
            api_inner_client().clone(),
            api_key,
            email.resend_api_origin.clone(),
        )
        .map_err(|e| refused("build the client", &e))?;
        Ok(Self {
            client,
            from,
            reply_to: email.reply_to.clone(),
            segments: email.segments.clone(),
            weekly_topic,
            mailing_address,
            app_base_url: app_base_url.to_owned(),
        })
    }

    /// Render and address every broadcast `post` needs: one per language
    /// segment, in its language, limited to the weekly topic for a weekly
    /// post.
    ///
    /// # Errors
    /// An invalid-input error naming a segment the configuration lacks.
    pub fn plan(
        &self,
        strings: &MessagingStringsRegistry,
        post: &OutgoingPost<'_>,
    ) -> AppResult<Vec<PlannedBroadcast>> {
        let topic_id = post
            .kind
            .weekly_topic_only()
            .then(|| self.weekly_topic.clone());
        ProductUpdateLocaleGroup::ALL
            .into_iter()
            .map(|group| {
                let segment = group.as_str();
                let segment_id = self.segments.get(segment).cloned().ok_or_else(|| {
                    AppError::invalid_input(format!(
                        "send_email: RESEND_PRODUCT_UPDATES_SEGMENTS names no {segment} segment"
                    ))
                })?;
                Ok(PlannedBroadcast {
                    segment: segment.to_owned(),
                    segment_id,
                    topic_id: topic_id.clone(),
                    email: self.render(strings, post, group),
                })
            })
            .collect()
    }

    /// Create and send every planned broadcast, in order.
    ///
    /// # Errors
    /// The [`BroadcastFailure`] of the first broadcast Resend refused, with
    /// those created before it.
    pub async fn send(
        &self,
        slug: &str,
        plan: &[PlannedBroadcast],
    ) -> Result<Vec<WhatsNewBroadcast>, BroadcastFailure> {
        let mut created = Vec::new();
        for planned in plan {
            let mut broadcast =
                ResendBroadcast::new(&planned.segment_id, &self.from, &planned.email.subject)
                    .with_html(&planned.email.html)
                    .with_text(&planned.email.text)
                    .with_name(format!("What's New {slug} {}", planned.segment))
                    .send_now();
            if let Some(reply_to) = &self.reply_to {
                broadcast = broadcast.with_reply_to(reply_to);
            }
            if let Some(topic_id) = &planned.topic_id {
                broadcast = broadcast.with_topic_id(topic_id);
            }
            match self.client.create_broadcast(&broadcast).await {
                Ok(object) => created.push(WhatsNewBroadcast {
                    segment: planned.segment.clone(),
                    id: object.id,
                }),
                Err(e) => {
                    return Err(BroadcastFailure {
                        created,
                        segment: planned.segment.clone(),
                        error: refused("create a broadcast", &e),
                    })
                }
            }
        }
        Ok(created)
    }

    /// The email for `group`: the post in its language, the catalogue's words
    /// in it, and the other group's language named in the footer.
    fn render(
        &self,
        strings: &MessagingStringsRegistry,
        post: &OutgoingPost<'_>,
        group: ProductUpdateLocaleGroup,
    ) -> RenderedWhatsNewEmail {
        let locale = group.as_str();
        let (_, content) = post.content.for_locale(locale);
        let line = |key: &str| strings.render(key, locale, &[]);
        let week_number = post.week.week().to_string();
        let date = written_date(post.published_at.utc_date(), locale);
        let words = WhatsNewEmailStrings {
            heading: line(KEY_HEADING),
            week_line: strings.render(KEY_WEEK, locale, &[&week_number, &date]),
            for_athletes: line(KEY_FOR_ATHLETES),
            for_coaches: line(KEY_FOR_COACHES),
            fixed: line(KEY_FIXED),
            changelog: line(KEY_CHANGELOG),
            footer_reason: line(KEY_FOOTER_REASON),
            footer_launches: line(KEY_FOOTER_LAUNCHES),
            footer_unsubscribe: line(KEY_FOOTER_UNSUBSCRIBE),
            footer_settings: line(KEY_FOOTER_SETTINGS),
            footer_address: strings.render(KEY_FOOTER_ADDRESS, locale, &[&self.mailing_address]),
        };
        let other = other_language(group);
        render_whats_new_email(&WhatsNewEmail {
            lang: locale,
            content,
            strings: &words,
            app_base_url: &self.app_base_url,
            campaign: post.slug,
            other_language: Some(&other),
        })
    }
}

/// The other group's language, named in itself: a language's own name is
/// not translated.
fn other_language(group: ProductUpdateLocaleGroup) -> OtherLanguage {
    let (name, lang) = match group {
        ProductUpdateLocaleGroup::Fr => ("English", "en"),
        ProductUpdateLocaleGroup::En => ("Français", "fr"),
    };
    OtherLanguage {
        name: name.to_owned(),
        lang: lang.to_owned(),
    }
}

/// The refusal of a send this deployment is not configured for.
fn not_configured(missing: &[&str]) -> AppError {
    AppError::invalid_input(format!(
        "send_email: What's New email is not configured on this server; missing {}",
        missing.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_every_missing_variable() {
        let message = not_configured(&["RESEND_PRODUCT_UPDATES_FROM", "FRONTEND_URL"]).to_string();
        assert!(
            message.contains("RESEND_PRODUCT_UPDATES_FROM, FRONTEND_URL"),
            "bug: the refusal does not name what is missing: {message}"
        );
    }

    #[test]
    fn each_language_names_the_other_in_itself() {
        assert_eq!(
            other_language(ProductUpdateLocaleGroup::En).name,
            "Français",
            "bug: the English email does not offer French by its own name"
        );
        assert_eq!(
            other_language(ProductUpdateLocaleGroup::Fr).lang,
            "en",
            "bug: the French email does not offer English"
        );
    }
}

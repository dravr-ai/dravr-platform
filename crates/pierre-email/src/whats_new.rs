// ABOUTME: The What's New email (design B): a 600 px table document with inline Boreal colours, and its plain-text twin
// ABOUTME: One render per language group from a post's content and the catalogue's words; every string escaped (carnet#2017)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The What's New email, as Resend broadcasts it.
//!
//! The document is tables and inline styles only, since an email client reads
//! no stylesheet and no CSS variable: the Boreal colours are written as hex,
//! and every font names its system fallbacks. It carries no image (so no
//! tracking pixel), and its links carry the campaign's UTM parameters and
//! nothing about the reader. The unsubscribe link is Resend's
//! `{{{RESEND_UNSUBSCRIBE_URL}}}`, which Resend fills per contact.
//!
//! Layout, top to bottom: the wordmark and the week; the heading, the intro
//! and the signoff; the headline entry as a card, its call to action the one
//! filled button; the entries for athletes, those for coaches and the fixes,
//! each section only when it has an entry; the line to everything new in the
//! app; the footer.
//!
//! Every word comes from the caller ([`WhatsNewEmailStrings`], the post's
//! content): this module decides layout and escaping, never language.

use std::fmt::Write as _;

use html_escape::{encode_double_quoted_attribute, encode_text};
use pierre_core::models::{WhatsNewEntry, WhatsNewLocaleContent, WhatsNewWeight};

/// Resend's per-contact unsubscribe link, filled in when it sends.
const RESEND_UNSUBSCRIBE_URL: &str = "{{{RESEND_UNSUBSCRIBE_URL}}}";

/// The page background.
const PAGE: &str = "#f7f6f2";
/// A card's background.
const CARD: &str = "#ffffff";
/// Body text.
const INK: &str = "#1a1c1b";
/// Secondary text.
const MUTED: &str = "#414845";
/// Labels and the footer.
const FAINT: &str = "#525a55";
/// The brand green: the wordmark, links and the one filled button.
const PRIMARY: &str = "#255f4d";
/// A hairline between rows.
const RULE: &str = "#e2e4e0";
/// The line under a section's label, and a card's border.
const RULE_STRONG: &str = "#c9cec9";

/// Text, with system fallbacks.
const BODY_FONT: &str =
    "'Plus Jakarta Sans',-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif";
/// Headings, with system fallbacks.
const HEADING_FONT: &str =
    "'Schibsted Grotesk',-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif";
/// The week line, with system fallbacks.
const MONO_FONT: &str = "'JetBrains Mono',ui-monospace,Menlo,Consolas,monospace";

/// The words a What's New email is written with, already in its language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsNewEmailStrings {
    /// "What's new in Dravr".
    pub heading: String,
    /// The week and the date, e.g. "Week 49 · December 6, 2026".
    pub week_line: String,
    /// The label of the athletes' section.
    pub for_athletes: String,
    /// The label of the coaches' section.
    pub for_coaches: String,
    /// The label of the fixes.
    pub fixed: String,
    /// The link to everything new in the app.
    pub changelog: String,
    /// Why the reader gets this email.
    pub footer_reason: String,
    /// The link to choose major launches only.
    pub footer_launches: String,
    /// The unsubscribe link's words.
    pub footer_unsubscribe: String,
    /// The link to the choice in Settings.
    pub footer_settings: String,
    /// The sender and its postal address.
    pub footer_address: String,
}

/// The other language a post is written in, named in itself.
///
/// `Français` or `English`: the footer links it to the What's New page, where
/// the post reads in whichever language the reader's account is set to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherLanguage {
    /// The language's own name.
    pub name: String,
    /// The language tag, for the link's `lang`.
    pub lang: String,
}

/// One What's New email to render.
#[derive(Debug, Clone, Copy)]
pub struct WhatsNewEmail<'email> {
    /// The language it is written in (`fr`, `en`).
    pub lang: &'email str,
    /// The post in that language.
    pub content: &'email WhatsNewLocaleContent,
    /// The words around the post.
    pub strings: &'email WhatsNewEmailStrings,
    /// The app's origin, e.g. `https://app.dravr.ai`.
    pub app_base_url: &'email str,
    /// The campaign every link names: the post's slug.
    pub campaign: &'email str,
    /// The other language, linked from the footer.
    pub other_language: Option<&'email OtherLanguage>,
}

/// A rendered What's New email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedWhatsNewEmail {
    /// The subject line.
    pub subject: String,
    /// The HTML document.
    pub html: String,
    /// The plain-text version.
    pub text: String,
}

/// The entries of a post, sorted into the email's sections.
struct Sections<'post> {
    headline: Option<&'post WhatsNewEntry>,
    athletes: Vec<&'post WhatsNewEntry>,
    coaches: Vec<&'post WhatsNewEntry>,
    fixes: Vec<&'post WhatsNewEntry>,
}

impl<'post> Sections<'post> {
    fn of(content: &'post WhatsNewLocaleContent) -> Self {
        let headline = content
            .entries
            .iter()
            .find(|entry| entry.weight == WhatsNewWeight::Headline);
        let rest = || {
            content
                .entries
                .iter()
                .filter(|entry| entry.weight != WhatsNewWeight::Headline)
        };
        Self {
            headline,
            athletes: rest()
                .filter(|entry| entry.weight == WhatsNewWeight::Normal && !entry.coach_only())
                .collect(),
            coaches: rest()
                .filter(|entry| entry.weight == WhatsNewWeight::Normal && entry.coach_only())
                .collect(),
            fixes: rest()
                .filter(|entry| entry.weight == WhatsNewWeight::Fix)
                .collect(),
        }
    }
}

/// Render `email` as its HTML document and its plain-text twin.
#[must_use]
pub fn render_whats_new_email(email: &WhatsNewEmail<'_>) -> RenderedWhatsNewEmail {
    let sections = Sections::of(email.content);
    RenderedWhatsNewEmail {
        subject: email.content.subject.clone(),
        html: html(email, &sections),
        text: text(email, &sections),
    }
}

/// A link into the app: `route` is a surface or settings-pane id, the hash
/// route every client opens. The campaign, percent-encoded, is the only thing
/// it names.
fn app_link(email: &WhatsNewEmail<'_>, route: &str) -> String {
    format!(
        "{}/?utm_source=whats-new&utm_medium=email&utm_campaign={}#{route}",
        email.app_base_url.trim_end_matches('/'),
        urlencoding::encode(email.campaign)
    )
}

/// Where the choice of email lives: the notifications pane of Settings.
const SETTINGS_ROUTE: &str = "notifications";
/// The What's New page.
const WHATS_NEW_ROUTE: &str = "whats-new";

fn html(email: &WhatsNewEmail<'_>, sections: &Sections<'_>) -> String {
    let strings = email.strings;
    let content = email.content;
    let mut rows = String::new();
    rows.push_str(&header_row(strings));
    let _ = write!(
        rows,
        r#"<tr><td style="padding:32px 0 0;"><h1 style="margin:0;font-family:{HEADING_FONT};font-weight:600;font-size:26px;line-height:30px;color:{INK};">{}</h1></td></tr>"#,
        encode_text(&strings.heading)
    );
    let _ = write!(
        rows,
        r#"<tr><td style="padding:8px 0 0;font-family:{BODY_FONT};font-size:15px;line-height:23px;color:{MUTED};">{}<br>{}</td></tr>"#,
        encode_text(&content.intro),
        encode_text(&content.signoff)
    );
    if let Some(headline) = sections.headline {
        rows.push_str(&headline_card(email, headline));
    }
    for (label, entries) in [
        (&strings.for_athletes, &sections.athletes),
        (&strings.for_coaches, &sections.coaches),
        (&strings.fixed, &sections.fixes),
    ] {
        if !entries.is_empty() {
            rows.push_str(&section(email, label, entries));
        }
    }
    let _ = write!(
        rows,
        r#"<tr><td style="padding:32px 0 0;font-family:{BODY_FONT};font-size:13px;line-height:18px;color:{MUTED};"><a href="{}" style="color:{PRIMARY};font-weight:600;">{}</a></td></tr>"#,
        encode_double_quoted_attribute(&app_link(email, WHATS_NEW_ROUTE)),
        encode_text(&strings.changelog)
    );
    rows.push_str(&footer_row(email));
    format!(
        r#"<!DOCTYPE html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light">
<title>{subject}</title>
</head>
<body style="margin:0;padding:0;background:{PAGE};">
<div style="display:none;max-height:0;overflow:hidden;">{preview}</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="background:{PAGE};">
<tr><td align="center" style="padding:32px 16px;">
<table role="presentation" width="600" cellpadding="0" cellspacing="0" border="0" style="width:600px;max-width:100%;">
{rows}
</table>
</td></tr>
</table>
</body>
</html>
"#,
        lang = encode_double_quoted_attribute(email.lang),
        subject = encode_text(&content.subject),
        preview = encode_text(&content.preview),
    )
}

/// The wordmark beside the week line.
fn header_row(strings: &WhatsNewEmailStrings) -> String {
    format!(
        r#"<tr><td style="padding:0 0 20px;border-bottom:1px solid {RULE};"><table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0"><tr><td style="font-family:{HEADING_FONT};font-weight:600;font-size:15px;letter-spacing:0.15em;color:{PRIMARY};">DRAVR</td><td align="right" style="font-family:{MONO_FONT};font-size:12px;color:{FAINT};">{}</td></tr></table></td></tr>"#,
        encode_text(&strings.week_line)
    )
}

/// The headline entry as a card, its call to action the one filled button.
fn headline_card(email: &WhatsNewEmail<'_>, entry: &WhatsNewEntry) -> String {
    let button = entry.cta.as_ref().map_or_else(String::new, |cta| {
        format!(
            r#"<table role="presentation" cellpadding="0" cellspacing="0" border="0" style="margin-top:16px;"><tr><td style="border-radius:8px;background:{PRIMARY};"><a href="{}" style="display:inline-block;padding:12px 22px;font-family:{BODY_FONT};font-size:15px;font-weight:600;line-height:20px;color:#ffffff;text-decoration:none;">{}</a></td></tr></table>"#,
            encode_double_quoted_attribute(&app_link(email, &cta.screen)),
            encode_text(&cta.label)
        )
    });
    format!(
        r#"<tr><td style="padding:24px 0 0;"><table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="background:{CARD};border:1px solid {RULE_STRONG};border-radius:12px;"><tr><td style="padding:24px;"><div style="font-family:{HEADING_FONT};font-weight:600;font-size:20px;line-height:26px;color:{INK};">{}</div><div style="padding-top:8px;font-family:{BODY_FONT};font-size:15px;line-height:23px;color:{MUTED};">{}</div>{button}</td></tr></table></td></tr>"#,
        encode_text(&entry.title),
        encode_text(&entry.body)
    )
}

/// One section: its label over a row per entry. An entry's call to action
/// is a plain link; only the headline's is a button.
fn section(email: &WhatsNewEmail<'_>, label: &str, entries: &[&WhatsNewEntry]) -> String {
    let mut out = format!(
        r#"<tr><td style="padding:32px 0 10px;border-bottom:1px solid {RULE_STRONG};font-family:{HEADING_FONT};font-weight:600;font-size:13px;line-height:18px;color:{INK};">{}</td></tr>"#,
        encode_text(label)
    );
    for entry in entries {
        let link = entry.cta.as_ref().map_or_else(String::new, |cta| {
            format!(
                r#"<div style="padding-top:4px;font-family:{BODY_FONT};font-size:13px;line-height:18px;"><a href="{}" style="color:{PRIMARY};font-weight:600;">{}</a></div>"#,
                encode_double_quoted_attribute(&app_link(email, &cta.screen)),
                encode_text(&cta.label)
            )
        });
        let _ = write!(
            out,
            r#"<tr><td style="padding:14px 0;border-bottom:1px solid {RULE};"><div style="font-family:{BODY_FONT};font-size:15px;line-height:22px;font-weight:600;color:{INK};">{}</div><div style="font-family:{BODY_FONT};font-size:13px;line-height:18px;color:{MUTED};">{}</div>{link}</td></tr>"#,
            encode_text(&entry.title),
            encode_text(&entry.body)
        );
    }
    out
}

/// Why the reader gets it, how to change or stop it, the other language,
/// and the sender's postal address.
fn footer_row(email: &WhatsNewEmail<'_>) -> String {
    let strings = email.strings;
    let settings = encode_double_quoted_attribute(&app_link(email, SETTINGS_ROUTE)).into_owned();
    let other = email.other_language.map_or_else(String::new, |other| {
        format!(
            r#" · <a href="{}" lang="{}" style="color:{FAINT};">{}</a>"#,
            encode_double_quoted_attribute(&app_link(email, WHATS_NEW_ROUTE)),
            encode_double_quoted_attribute(&other.lang),
            encode_text(&other.name)
        )
    });
    format!(
        r#"<tr><td style="padding:32px 0 0;"><table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="border-top:1px solid {RULE_STRONG};"><tr><td style="padding:20px 0 0;font-family:{BODY_FONT};font-size:12px;line-height:16px;color:{FAINT};"><p style="margin:0 0 8px;">{reason}</p><p style="margin:0 0 8px;"><a href="{settings}" style="color:{FAINT};">{launches}</a> · <a href="{settings}" style="color:{FAINT};">{choose}</a> · <a href="{RESEND_UNSUBSCRIBE_URL}" style="color:{FAINT};">{unsubscribe}</a>{other}</p><p style="margin:0;">{address}</p></td></tr></table></td></tr>"#,
        reason = encode_text(&strings.footer_reason),
        launches = encode_text(&strings.footer_launches),
        choose = encode_text(&strings.footer_settings),
        unsubscribe = encode_text(&strings.footer_unsubscribe),
        address = encode_text(&strings.footer_address),
    )
}

/// The plain-text twin, section for section.
fn text(email: &WhatsNewEmail<'_>, sections: &Sections<'_>) -> String {
    let strings = email.strings;
    let content = email.content;
    let mut out = format!(
        "{}\n{}\n\n{}\n{}\n",
        strings.heading, strings.week_line, content.intro, content.signoff
    );
    if let Some(headline) = sections.headline {
        let _ = writeln!(out, "\n{}\n{}", headline.title, headline.body);
        if let Some(cta) = &headline.cta {
            let _ = writeln!(out, "{}: {}", cta.label, app_link(email, &cta.screen));
        }
    }
    for (label, entries) in [
        (&strings.for_athletes, &sections.athletes),
        (&strings.for_coaches, &sections.coaches),
        (&strings.fixed, &sections.fixes),
    ] {
        if entries.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n{label}");
        for entry in entries {
            let _ = writeln!(out, "- {}: {}", entry.title, entry.body);
        }
    }
    let settings = app_link(email, SETTINGS_ROUTE);
    let _ = writeln!(
        out,
        "\n{}: {}\n\n--\n{}\n{}: {settings}\n{}: {settings}\n{}: {RESEND_UNSUBSCRIBE_URL}",
        strings.changelog,
        app_link(email, WHATS_NEW_ROUTE),
        strings.footer_reason,
        strings.footer_launches,
        strings.footer_settings,
        strings.footer_unsubscribe,
    );
    if let Some(other) = email.other_language {
        let _ = writeln!(out, "{}: {}", other.name, app_link(email, WHATS_NEW_ROUTE));
    }
    out.push_str(&strings.footer_address);
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::{WhatsNewAudience, WhatsNewCta, WhatsNewSurface};

    fn entry(
        id: &str,
        audience: WhatsNewAudience,
        weight: WhatsNewWeight,
        cta: Option<WhatsNewCta>,
    ) -> WhatsNewEntry {
        WhatsNewEntry {
            id: id.to_owned(),
            audience: vec![audience],
            surface: vec![WhatsNewSurface::Web],
            weight,
            title: format!("{id} title"),
            body: format!("{id} body"),
            cta,
        }
    }

    fn content(entries: Vec<WhatsNewEntry>) -> WhatsNewLocaleContent {
        WhatsNewLocaleContent {
            subject: "New this week".to_owned(),
            preview: "Tap check-ins".to_owned(),
            notice: "notice".to_owned(),
            intro: "The plan got its own tab.".to_owned(),
            signoff: "Phil & JF".to_owned(),
            entries,
        }
    }

    fn strings() -> WhatsNewEmailStrings {
        WhatsNewEmailStrings {
            heading: "What's new in Dravr".to_owned(),
            week_line: "Week 49 · December 6, 2026".to_owned(),
            for_athletes: "For athletes".to_owned(),
            for_coaches: "For coaches".to_owned(),
            fixed: "Fixed".to_owned(),
            changelog: "Everything new, in the app".to_owned(),
            footer_reason: "You get this because you said yes.".to_owned(),
            footer_launches: "Major launches only".to_owned(),
            footer_unsubscribe: "Unsubscribe in one click".to_owned(),
            footer_settings: "Choose in Settings".to_owned(),
            footer_address: "Dravr Inc. · 1 Rue Test, Québec".to_owned(),
        }
    }

    fn render(content: &WhatsNewLocaleContent) -> RenderedWhatsNewEmail {
        let strings = strings();
        let other = OtherLanguage {
            name: "Français".to_owned(),
            lang: "fr".to_owned(),
        };
        render_whats_new_email(&WhatsNewEmail {
            lang: "en",
            content,
            strings: &strings,
            app_base_url: "https://app.dravr.ai/",
            campaign: "2026-W49",
            other_language: Some(&other),
        })
    }

    #[test]
    fn the_headline_is_the_one_button_and_every_section_follows_in_order() {
        let post = content(vec![
            entry("fix", WhatsNewAudience::Athlete, WhatsNewWeight::Fix, None),
            entry(
                "coach",
                WhatsNewAudience::Coach,
                WhatsNewWeight::Normal,
                None,
            ),
            entry(
                "lead",
                WhatsNewAudience::Athlete,
                WhatsNewWeight::Headline,
                Some(WhatsNewCta {
                    label: "Open your plan".to_owned(),
                    screen: "plan".to_owned(),
                }),
            ),
            entry(
                "athlete",
                WhatsNewAudience::Athlete,
                WhatsNewWeight::Normal,
                None,
            ),
        ]);
        let email = render(&post);
        let html = &email.html;
        let at = |needle: &str| {
            html.find(needle)
                .unwrap_or_else(|| panic!("bug: {needle:?} is missing from the email"))
        };
        assert!(
            at("lead title") < at("For athletes")
                && at("For athletes") < at("For coaches")
                && at("For coaches") < at("Fixed")
                && at("Fixed") < at("Everything new, in the app"),
            "bug: the sections are out of order"
        );
        assert_eq!(
            html.matches("border-radius:8px;background:#255f4d").count(),
            1,
            "bug: the email has more or fewer than one filled button"
        );
        assert!(
            html.contains(
                "https://app.dravr.ai/?utm_source=whats-new&amp;utm_medium=email&amp;utm_campaign=2026-W49#plan"
            ),
            "bug: the call to action does not open the app's plan with the campaign alone"
        );
        assert!(
            html.contains(RESEND_UNSUBSCRIBE_URL) && email.text.contains(RESEND_UNSUBSCRIBE_URL),
            "bug: an email without Resend's unsubscribe link"
        );
        assert!(
            !html.contains("<img"),
            "bug: the email carries an image, which a tracking pixel would be"
        );
        assert!(
            html.contains("Dravr Inc. · 1 Rue Test, Québec") && html.contains("Français"),
            "bug: the footer lacks the address or the other language"
        );
        assert_eq!(email.subject, "New this week", "bug: the subject moved");
    }

    #[test]
    fn a_campaign_reaches_the_link_percent_encoded() {
        let post = content(Vec::new());
        let strings = strings();
        let link = app_link(
            &WhatsNewEmail {
                lang: "en",
                content: &post,
                strings: &strings,
                app_base_url: "https://app.dravr.ai",
                campaign: "launch & more#x",
                other_language: None,
            },
            "plan",
        );
        assert_eq!(
            link,
            "https://app.dravr.ai/?utm_source=whats-new&utm_medium=email&utm_campaign=launch%20%26%20more%23x#plan",
            "bug: the campaign reached the link unencoded"
        );
    }

    #[test]
    fn the_coaches_section_shows_only_with_a_coach_entry() {
        let post = content(vec![entry(
            "athlete",
            WhatsNewAudience::Athlete,
            WhatsNewWeight::Normal,
            None,
        )]);
        let email = render(&post);
        assert!(
            !email.html.contains("For coaches") && !email.text.contains("For coaches"),
            "bug: an empty coaches' section is drawn"
        );
        assert!(
            !email.html.contains("Fixed"),
            "bug: an empty fixes section is drawn"
        );
    }

    #[test]
    fn every_string_from_a_post_is_escaped() {
        let mut hostile = entry(
            "x",
            WhatsNewAudience::Athlete,
            WhatsNewWeight::Headline,
            None,
        );
        hostile.title = "<script>alert(1)</script>".to_owned();
        hostile.cta = Some(WhatsNewCta {
            label: "\"><b>go</b>".to_owned(),
            screen: "plan".to_owned(),
        });
        let mut post = content(vec![hostile]);
        post.intro = "Tom & Jerry <3".to_owned();
        let html = render(&post).html;
        assert!(
            !html.contains("<script>") && html.contains("&lt;script&gt;"),
            "bug: an entry's title reached the HTML unescaped"
        );
        assert!(
            !html.contains("<b>go</b>") && html.contains("Tom &amp; Jerry &lt;3"),
            "bug: a label or the intro reached the HTML unescaped"
        );
    }
}

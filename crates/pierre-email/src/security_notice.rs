// ABOUTME: The account-security email: a request to confirm, or a change made, worded by the caller in the reader's language
// ABOUTME: One layout for the passkey enrolment link and the passkey-added notice; every caller string is escaped here

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Account-security emails (carnet#1849).
//!
//! The words come from the caller, already in the reader's language: this
//! module decides layout and escaping, never language, as
//! [`crate::whats_new`] does. One shape serves both passkey emails: the
//! confirmation link before a passkey is added, and the notice after one was.

use std::fmt::Write as _;

use html_escape::encode_text;

use crate::templates::{cta_block, layout_in};

/// An account-security email, every string already in its language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityNoticeEmail {
    /// The `lang` of the document, the reader's locale
    pub lang: String,
    /// The subject line, also the document's title
    pub subject: String,
    /// The card's heading
    pub heading: String,
    /// The message, one paragraph each
    pub paragraphs: Vec<String>,
    /// The button's words
    pub button_label: String,
    /// Where the button goes
    pub button_url: String,
    /// The small print under the button, one paragraph each
    pub footnotes: Vec<String>,
}

/// The HTML body of `email`.
#[must_use]
pub fn security_notice_html(email: &SecurityNoticeEmail) -> String {
    let mut body = String::new();
    for paragraph in &email.paragraphs {
        let _ = write!(
            body,
            r#"<p style="margin:0 0 16px;font-size:15px;line-height:1.5;color:#9ca3af;">{}</p>
        "#,
            encode_text(paragraph)
        );
    }
    body.push_str(&cta_block(
        &email.button_url,
        &encode_text(&email.button_label),
    ));
    for footnote in &email.footnotes {
        let _ = write!(
            body,
            r#"<p style="margin:0 0 12px;font-size:13px;line-height:1.5;color:#6b7280;">{}</p>
        "#,
            encode_text(footnote)
        );
    }
    layout_in(&email.lang, &email.subject, &email.heading, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn email() -> SecurityNoticeEmail {
        SecurityNoticeEmail {
            lang: "fr".to_owned(),
            subject: "Sujet <b>".to_owned(),
            heading: "Titre".to_owned(),
            paragraphs: vec!["Un <script>alert(1)</script> paragraphe".to_owned()],
            button_label: "Ajouter & confirmer".to_owned(),
            button_url: "https://app.dravr.ai/oauth2/passkey/enrol?token=a.b&x=\"y\"".to_owned(),
            footnotes: vec!["Ignorez ce courriel".to_owned()],
        }
    }

    #[test]
    fn every_caller_string_is_escaped_and_the_language_is_the_readers() {
        let html = security_notice_html(&email());
        assert!(html.contains(r#"<html lang="fr">"#), "{html}");
        assert!(!html.contains("<script>"), "a paragraph is markup-escaped");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(html.contains("Ajouter &amp; confirmer"), "{html}");
        assert!(html.contains("Sujet &lt;b&gt;"), "{html}");
        assert!(
            html.contains("token=a.b&amp;x=&quot;y&quot;"),
            "the link is attribute-escaped: {html}"
        );
        assert!(html.contains("Ignorez ce courriel"));
    }
}

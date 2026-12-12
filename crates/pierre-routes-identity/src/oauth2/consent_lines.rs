// ABOUTME: The step-up and agent-write consent wording, built once and written as page markup or as plain lines
// ABOUTME: The hosted screen renders the markup; the Dravr app's review (carnet#1833) shows the plain lines under its own version

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Consent lines
//!
//! A step-up (a one-off question about health records) and an agent-write
//! grant are approved in two places: the hosted consent screen, and the
//! Dravr app, where the athlete answers an ask an app was refused
//! (carnet#1833). Both say the same catalogue lines. Each section is built
//! once ([`StepUpWording`], [`WriteWording`]) and written in a [`Form`]:
//!
//! - [`Form::Markup`] is the hosted page's: each catalogue line escaped
//!   before its slots are filled, the slots markup (the client's span, an
//!   escaped value). It is byte for byte what the screen rendered before
//!   these structs existed.
//! - [`Form::Plain`] is the app's: each line filled with plain values, never
//!   escaped, for the app to show as text. A line is filled, never escaped
//!   and then read back, so a client named `A & B` reads `A & B`.
//!
//! The app's review signs its own version ([`app_screen_version`]): a digest
//! of the plain lines it serves, its two button labels, the streams it
//! offers, the client and the kind of ask. It is not the hosted screen's,
//! which covers a template the app never shows.

use pierre_auth::oauth2_server::authorization_details::{
    AgentWriteTarget, ResolvedAgentWrite, ResolvedDetails, Stream,
};
use pierre_contremaitre::consent_strings::{
    health_field_key, KEY_AGENT_WRITE_FIELDS_TITLE, KEY_AGENT_WRITE_PROPOSES, KEY_AGENT_WRITE_RATE,
    KEY_AGENT_WRITE_RATE_HOURLY, KEY_AGENT_WRITE_REVIEW, KEY_AGENT_WRITE_TITLE,
    KEY_AGENT_WRITE_UNTIL, KEY_CONSENT_ALLOW, KEY_CONSENT_DENY, KEY_CONSENT_GRANT_PURPOSE,
    KEY_CONSENT_LEAD, KEY_CONSENT_REVOKE_ANYTIME, KEY_STEP_UP_HOST, KEY_STEP_UP_STREAMS_TITLE,
    KEY_STEP_UP_T2_DISCLOSURE, KEY_STEP_UP_TITLE,
};
use pierre_contremaitre::messaging_strings::format_template;
use pierre_core::html::escape_html_attribute;
use pierre_core::models::PendingStepUpKind;
use sha2::Sha256;

use super::consent_copy::{
    client_span, express_consent_sentence, health_sentence, outside_quebec_sentence,
    step_up_express_sentence, trust_sentence, ClientTrust,
};
use super::consent_text::ConsentText;
use super::picker::{step_up_lasts_line, stream_label_key};

/// How a consent line is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Form {
    /// The hosted page's markup: each catalogue line escaped before its
    /// slots, which are markup, are filled
    Markup,
    /// Plain text the Dravr app shows as text: nothing escaped
    Plain,
}

impl Form {
    /// The catalogue line `key` with its slots filled by `args`, which are
    /// already in this form.
    pub(super) fn line(self, text: &ConsentText<'_>, key: &str, args: &[&str]) -> String {
        match self {
            Self::Markup => text.html(key, args),
            Self::Plain => format_template(&text.line(key), args),
        }
    }

    /// A value from outside the catalogue (a client's words, a date), as a
    /// slot of this form takes it.
    pub(super) fn value(self, value: &str) -> String {
        match self {
            Self::Markup => escape_html_attribute(value),
            Self::Plain => value.to_owned(),
        }
    }

    /// The client's label as a slot of this form names it: its span on a
    /// page.
    pub(super) fn client(self, label: &str) -> String {
        match self {
            Self::Markup => client_span(label),
            Self::Plain => label.to_owned(),
        }
    }

    /// `inner`, already in this form, emphasised as the page emphasises it.
    pub(super) fn strong(self, inner: &str) -> String {
        match self {
            Self::Markup => format!("<strong>{inner}</strong>"),
            Self::Plain => inner.to_owned(),
        }
    }
}

/// The label `stream` is shown by: its catalogue line, else owl's name for
/// it, so a screen never hides what it grants.
pub(super) fn stream_label(stream: Stream, text: &ConsentText<'_>, form: Form) -> String {
    stream_label_key(stream)
        .map(|key| form.line(text, key, &[]))
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| form.value(stream.name()))
}

/// The labels of the streams a one-off question's `details` read, in the
/// order it picked them: its list and its express consent both read these,
/// so the express consent never names fewer streams than the list shows.
pub(super) fn stream_labels(
    details: &ResolvedDetails,
    text: &ConsentText<'_>,
    form: Form,
) -> Vec<String> {
    details
        .picked_streams()
        .into_iter()
        .map(|stream| stream_label(stream, text, form))
        .collect()
}

/// What a step-up section says about a one-off question: who asks, that it
/// reads health records once and how long it may wait, the host's own
/// declaration, the streams and the client's purpose.
#[derive(Debug, Clone, Copy)]
pub(super) struct StepUpWording<'wording> {
    details: &'wording ResolvedDetails,
    /// The client as [`Self::form`] names it: its span on a page, its label
    /// in plain text
    client: &'wording str,
    form: Form,
}

impl<'wording> StepUpWording<'wording> {
    /// The wording of `details`, asked by `client` (as `form` names it), in
    /// `form`.
    pub(super) const fn new(
        details: &'wording ResolvedDetails,
        client: &'wording str,
        form: Form,
    ) -> Self {
        Self {
            details,
            client,
            form,
        }
    }

    /// The section's heading.
    pub(super) fn title(&self, text: &ConsentText<'_>) -> String {
        self.form.line(text, KEY_STEP_UP_TITLE, &[self.client])
    }

    /// That it reads health records (T2) once, and how long it may wait to
    /// be used.
    pub(super) fn disclosure(&self, text: &ConsentText<'_>) -> String {
        format!(
            "{} {}",
            self.form
                .line(text, KEY_STEP_UP_T2_DISCLOSURE, &[self.client]),
            step_up_lasts_line(self.details, text, self.form)
        )
    }

    /// The host's own declaration, which Dravr cannot check.
    pub(super) fn host(&self, text: &ConsentText<'_>) -> String {
        self.form.line(text, KEY_STEP_UP_HOST, &[self.client])
    }

    /// The heading of the streams it reads.
    pub(super) fn streams_title(&self, text: &ConsentText<'_>) -> String {
        self.form
            .line(text, KEY_STEP_UP_STREAMS_TITLE, &[self.client])
    }

    /// The streams it reads, each by its label.
    pub(super) fn stream_labels(&self, text: &ConsentText<'_>) -> Vec<String> {
        stream_labels(self.details, text, self.form)
    }

    /// The client's purpose in its own words; `None` when it gave none.
    pub(super) fn purpose(&self, text: &ConsentText<'_>) -> Option<String> {
        self.details.purpose_description().map(|purpose| {
            self.form.line(
                text,
                KEY_CONSENT_GRANT_PURPOSE,
                &[self.client, &self.form.value(purpose)],
            )
        })
    }

    /// The section as lines, in the order the hosted screen shows them: the
    /// heading, the disclosure, the host's declaration, the streams' heading
    /// when it reads any (the app lists the streams themselves), and the
    /// purpose.
    pub(super) fn lines(&self, text: &ConsentText<'_>) -> Vec<String> {
        let mut lines = vec![self.title(text), self.disclosure(text), self.host(text)];
        if !self.details.picked_streams().is_empty() {
            lines.push(self.streams_title(text));
        }
        lines.extend(self.purpose(text));
        lines
    }
}

/// What an agent-write section says: who may propose records into which
/// streams and fields, that the athlete reviews each, how many, and until
/// when.
#[derive(Debug, Clone, Copy)]
pub(super) struct WriteWording<'wording> {
    detail: &'wording ResolvedAgentWrite,
    /// The date the grant would end, approved now, in the athlete's zone
    until: &'wording str,
    /// The client as [`Self::form`] names it
    client: &'wording str,
    form: Form,
}

impl<'wording> WriteWording<'wording> {
    /// The wording of `detail`, ending `until`, asked by `client` (as `form`
    /// names it), in `form`.
    pub(super) const fn new(
        detail: &'wording ResolvedAgentWrite,
        until: &'wording str,
        client: &'wording str,
        form: Form,
    ) -> Self {
        Self {
            detail,
            until,
            client,
            form,
        }
    }

    /// The section's heading.
    pub(super) fn title(&self, text: &ConsentText<'_>) -> String {
        self.form.line(text, KEY_AGENT_WRITE_TITLE, &[self.client])
    }

    /// That the athlete reviews every proposed record.
    pub(super) fn review(&self, text: &ConsentText<'_>) -> String {
        self.form.line(text, KEY_AGENT_WRITE_REVIEW, &[])
    }

    /// The heading of the targets.
    pub(super) fn proposes(&self, text: &ConsentText<'_>) -> String {
        self.form
            .line(text, KEY_AGENT_WRITE_PROPOSES, &[self.client])
    }

    /// One target: its stream's label, the fields' heading, and the fields
    /// it may hold, each by its label.
    pub(super) fn target(
        &self,
        target: &AgentWriteTarget,
        text: &ConsentText<'_>,
    ) -> (String, String, String) {
        let fields: Vec<String> = target
            .fields
            .iter()
            .map(|field| self.form.line(text, &health_field_key(field), &[]))
            .collect();
        (
            stream_label(target.stream, text, self.form),
            self.form.line(text, KEY_AGENT_WRITE_FIELDS_TITLE, &[]),
            fields.join(", "),
        )
    }

    /// How many records it may propose a day, and an hour when capped.
    pub(super) fn rate(&self, text: &ConsentText<'_>) -> String {
        let rate = self.detail.rate();
        let mut line = self.form.line(
            text,
            KEY_AGENT_WRITE_RATE,
            &[&rate.records_per_day.to_string()],
        );
        if let Some(hourly) = rate.requests_per_hour {
            line.push(' ');
            line.push_str(&self.form.line(
                text,
                KEY_AGENT_WRITE_RATE_HOURLY,
                &[&hourly.to_string()],
            ));
        }
        line
    }

    /// The date the grant ends.
    pub(super) fn until(&self, text: &ConsentText<'_>) -> String {
        self.form
            .line(text, KEY_AGENT_WRITE_UNTIL, &[&self.form.value(self.until)])
    }

    /// The section as lines, in the order the hosted screen shows them:
    /// heading, review, the targets' heading, each target, the rate and the
    /// end.
    pub(super) fn lines(&self, text: &ConsentText<'_>) -> Vec<String> {
        use std::fmt::Write as _;

        let mut lines = vec![self.title(text), self.review(text), self.proposes(text)];
        for target in self.detail.targets() {
            let (label, fields_title, fields) = self.target(target, text);
            let mut line = label;
            write!(line, " {fields_title} {fields}").ok();
            lines.push(line);
        }
        lines.push(self.rate(text));
        lines.push(self.until(text));
        lines
    }
}

/// What the Dravr app shows for one ask, in plain text: the lines, then the
/// two buttons' words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppReview {
    /// Every sentence, in order
    pub(super) lines: Vec<String>,
    /// The approve button's words
    pub(super) allow_label: String,
    /// The decline button's words
    pub(super) deny_label: String,
}

/// Who is asking, as the app's review reads it.
#[derive(Debug, Clone, Copy)]
pub(super) struct AppClient<'client> {
    /// The name a page gives the client
    pub(super) label: &'client str,
    /// What Dravr can say about it
    pub(super) trust: &'client ClientTrust,
}

/// The app's review of an ask, in plain text: the lead, `section` (a
/// [`StepUpWording`] or [`WriteWording`]'s lines), who is asking and where
/// the data goes, the express consent and that the athlete may revoke at any
/// time. `streams` are the plain labels a one-off question's express consent
/// names; `None` for an agent-write grant. A one-off question is a preset
/// grant (`preset`), as on the hosted screen.
pub(super) fn app_review(
    text: &ConsentText<'_>,
    client: AppClient<'_>,
    section: Vec<String>,
    streams: Option<&[String]>,
) -> AppReview {
    let form = Form::Plain;
    let preset = streams.is_some();
    let mut lines = vec![form.line(text, KEY_CONSENT_LEAD, &[client.label])];
    lines.extend(section);
    lines.push(trust_sentence(client.trust, text, form));
    lines.push(health_sentence(client.label, preset, text, form));
    lines.push(outside_quebec_sentence(
        client.trust,
        client.label,
        text,
        form,
    ));
    let express = streams
        .and_then(|streams| step_up_express_sentence(client.label, streams, text, form))
        .unwrap_or_else(|| express_consent_sentence(client.label, preset, text, form));
    lines.push(express);
    lines.push(form.line(text, KEY_CONSENT_REVOKE_ANYTIME, &[]));
    AppReview {
        lines,
        allow_label: form.line(text, KEY_CONSENT_ALLOW, &[]),
        deny_label: form.line(text, KEY_CONSENT_DENY, &[]),
    }
}

/// The version the app's review of an ask is approved under (carnet#1833):
/// the SHA-256 of the kind of ask, its client, every line `review` serves,
/// its two labels and the `streams` it offers, each field ended by a NUL so
/// no two run together. A change to any of them is a screen nobody approved;
/// the review digest binds it to the terms.
pub(super) fn app_screen_version(
    kind: PendingStepUpKind,
    client_id: &str,
    review: &AppReview,
    streams: &[String],
) -> String {
    use sha2::Digest as _;

    let mut digest = Sha256::new();
    let mut field = |name: &str, value: &str| {
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update(value.as_bytes());
        digest.update([0]);
    };
    field("screen", "dravr-app-step-up");
    field("kind", kind.as_str());
    field("client", client_id);
    for line in &review.lines {
        field("line", line);
    }
    field("allow", &review.allow_label);
    field("deny", &review.deny_label);
    for stream in streams {
        field("stream", stream);
    }
    hex::encode(digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_auth::oauth2_server::authorization_details::{parse_authorization_details, resolve};
    use pierre_auth::oauth2_server::step_up_scope::{one_off_details, StepUpScope};
    use pierre_contremaitre::consent_strings::STEP_UP_SCREEN_KEYS;
    use pierre_contremaitre::MessagingStringsRegistry;

    use super::super::visible_text::visible_text;

    const SOURCE: &str = "https://mcp.example.test/mcp";

    /// The catalogue with every step-up line worded, each naming its key.
    fn worded() -> MessagingStringsRegistry {
        let strings = MessagingStringsRegistry::new();
        for key in STEP_UP_SCREEN_KEYS {
            let line = format!("{key}: {{0}} <asks>");
            strings.update(key, "en", line, "sha".to_owned());
        }
        strings
    }

    /// A one-off question about labs and sleep.
    fn one_off() -> ResolvedDetails {
        let asked = StepUpScope {
            scope: String::new(),
            streams: vec![Stream::Labs, Stream::Sleep],
            writes: Vec::new(),
        };
        let requested = parse_authorization_details(&one_off_details(&asked, SOURCE))
            .expect("a one-off question parses")
            .data_access
            .expect("it reads");
        resolve(&requested, &[SOURCE]).expect("it resolves")
    }

    /// `text` with its whitespace runs read as one space.
    fn spaced(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_plain_lines_say_what_the_page_shows() {
        let strings = worded();
        let text = ConsentText::new(&strings, "en");
        let details = one_off();
        let label = "Coach & <Co>";
        let span = client_span(label);
        let page = StepUpWording::new(&details, &span, Form::Markup);
        let plain = StepUpWording::new(&details, label, Form::Plain);
        let shown = [
            page.title(&text),
            page.disclosure(&text),
            page.host(&text),
            page.streams_title(&text),
        ];
        let plain_lines: Vec<String> = plain
            .lines(&text)
            .iter()
            .map(|line| spaced(line.as_str()))
            .collect();
        let shown_lines: Vec<String> = shown
            .iter()
            .map(|line| visible_text(line.as_str()))
            .collect();
        assert_eq!(
            plain_lines, shown_lines,
            "bug: the app's lines say other words than the hosted section"
        );
        assert!(
            plain.lines(&text)[0].contains("Coach & <Co>"),
            "bug: a plain line escaped the client's name: {:?}",
            plain.lines(&text)
        );
        assert!(
            page.title(&text).contains("Coach &amp; &lt;Co&gt;"),
            "bug: the page did not escape the client's name: {}",
            page.title(&text)
        );
        assert_eq!(
            plain.stream_labels(&text).len(),
            2,
            "bug: a stream the question reads is not labelled"
        );
    }

    #[test]
    fn the_app_version_moves_with_every_line_label_and_stream_it_serves() {
        let review = AppReview {
            lines: vec!["one".to_owned(), "two".to_owned()],
            allow_label: "Allow".to_owned(),
            deny_label: "Deny".to_owned(),
        };
        let streams = vec!["labs.summary".to_owned()];
        let kind = PendingStepUpKind::OneOffRead;
        let base = app_screen_version(kind, "client", &review, &streams);
        assert_eq!(
            base,
            app_screen_version(kind, "client", &review, &streams),
            "bug: one screen has two versions"
        );
        let mut changed = review.clone();
        changed.lines[1] = "two!".to_owned();
        let mut relabelled = review.clone();
        relabelled.allow_label = "Approve".to_owned();
        let mut denied = review.clone();
        denied.deny_label = "No".to_owned();
        // A line moved into the next keeps the same characters in order.
        let mut joined = review.clone();
        joined.lines = vec!["onetwo".to_owned()];
        for (what, version) in [
            (
                "a line",
                app_screen_version(kind, "client", &changed, &streams),
            ),
            (
                "the allow label",
                app_screen_version(kind, "client", &relabelled, &streams),
            ),
            (
                "the deny label",
                app_screen_version(kind, "client", &denied, &streams),
            ),
            (
                "the lines' split",
                app_screen_version(kind, "client", &joined, &streams),
            ),
            (
                "the streams",
                app_screen_version(kind, "client", &review, &["sleep.summary".to_owned()]),
            ),
            (
                "the client",
                app_screen_version(kind, "other", &review, &streams),
            ),
            (
                "the kind",
                app_screen_version(PendingStepUpKind::AgentWrite, "client", &review, &streams),
            ),
        ] {
            assert_ne!(base, version, "bug: changing {what} kept the version");
        }
    }
}

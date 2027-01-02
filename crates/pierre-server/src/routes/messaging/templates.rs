// ABOUTME: HTML template rendering for the messaging link's sign-in page, the page that opens the chat app after it, and the error page
// ABOUTME: Uses compile-time embedded templates with HTML attribute escaping for XSS prevention
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::response::Html;

use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_LEGAL_ACCEPT_LABEL, KEY_HOSTED_LEGAL_ACCEPT_PRIVACY, KEY_HOSTED_LEGAL_ACCEPT_TERMS,
    KEY_HOSTED_LINK_CHAT_BODY, KEY_HOSTED_LINK_CHAT_OPEN, KEY_HOSTED_LINK_CHAT_SCAN,
    KEY_HOSTED_LINK_CHAT_TITLE,
};
use pierre_contremaitre::messaging_strings::{format_template, MessagingStringsRegistry};
use pierre_core::html::{escape_html_attribute, with_hosted_page_css};
use pierre_core::models::messaging::channel_label;
use pierre_core::models::LegalRequirement;

/// The language the link page is written in.
pub(super) const LINK_PAGE_LOCALE: &str = "en";

/// Login page template embedded at compile-time
const LINK_LOGIN_TEMPLATE: &str = include_str!("../../../templates/messaging_link_login.html");

/// Template of the page after the sign-in, embedded at compile-time
const LINK_CHAT_TEMPLATE: &str = include_str!("../../../templates/messaging_link_chat.html");

/// Error page template embedded at compile-time
const LINK_ERROR_TEMPLATE: &str = include_str!("../../../templates/messaging_link_error.html");

/// The sign-up form's required box, as markup: the Terms and Privacy Policy
/// links and the 16+ confirmation, in the page's language (carnet#1081).
fn legal_accept_label(strings: &MessagingStringsRegistry) -> String {
    let catalogue_text = |key: &str| {
        escape_html_attribute(&strings.get_exact(key, LINK_PAGE_LOCALE).unwrap_or_default())
    };
    let anchor = |url: &str, key: &str| {
        format!(
            r#"<a href="{}" target="_blank" rel="noopener">{}</a>"#,
            escape_html_attribute(url),
            catalogue_text(key)
        )
    };
    let required = LegalRequirement::CURRENT;
    format_template(
        &catalogue_text(KEY_HOSTED_LEGAL_ACCEPT_LABEL),
        &[
            &anchor(required.terms_url, KEY_HOSTED_LEGAL_ACCEPT_TERMS),
            &anchor(required.privacy_url, KEY_HOSTED_LEGAL_ACCEPT_PRIVACY),
        ],
    )
}

/// Render the channel linking login/register page
pub(super) fn render_link_login_page(
    strings: &MessagingStringsRegistry,
    channel: &str,
    sender_name: Option<&str>,
    code: &str,
    error: Option<&str>,
) -> Html<String> {
    let greeting = sender_name.map_or_else(String::new, |name| {
        format!(
            r#"<div class="greeting">Hi <strong>{}</strong>, log in or create an account to connect.</div>"#,
            escape_html_attribute(name)
        )
    });

    let error_html = error.map_or_else(String::new, |msg| {
        format!(
            r#"<div class="alert alert-error" role="alert">{}</div>"#,
            escape_html_attribute(msg)
        )
    });

    let html = with_hosted_page_css(LINK_LOGIN_TEMPLATE)
        .replace("{{CHANNEL}}", &escape_html_attribute(channel))
        .replace("{{CODE}}", &escape_html_attribute(code))
        .replace("{{LEGAL_LABEL}}", &legal_accept_label(strings))
        .replace(
            "{{TERMS_VERSION}}",
            &escape_html_attribute(LegalRequirement::CURRENT.terms_version),
        )
        .replace(
            "{{PRIVACY_VERSION}}",
            &escape_html_attribute(LegalRequirement::CURRENT.privacy_version),
        )
        .replace("{{GREETING}}", &greeting)
        .replace("{{ERROR}}", &error_html);

    Html(html)
}

/// Render the page that sends an athlete who signed in as `email` on to their
/// own `channel` app, through `link`, the link that starts the linking there
/// (carnet#2197). `qr_svg` is that link for a phone's camera, on the channels
/// that open a chat.
pub(super) fn render_link_chat_page(
    strings: &MessagingStringsRegistry,
    channel: &str,
    email: &str,
    link: &str,
    qr_svg: Option<&str>,
) -> Html<String> {
    let app = channel_label(channel);
    let text = |key: &str, args: &[&str]| {
        escape_html_attribute(&strings.render(key, LINK_PAGE_LOCALE, args))
    };
    // The QR is this server's own markup, never the reader's.
    let scan = qr_svg.map_or_else(String::new, |svg| {
        format!(
            r#"<p class="lead">{}</p><div>{svg}</div>"#,
            text(KEY_HOSTED_LINK_CHAT_SCAN, &[app])
        )
    });
    let html = with_hosted_page_css(LINK_CHAT_TEMPLATE)
        .replace("{{LINK}}", &escape_html_attribute(link))
        .replace("{{SCAN}}", &scan)
        .replace("{{T_TITLE}}", &text(KEY_HOSTED_LINK_CHAT_TITLE, &[app]))
        .replace("{{T_OPEN}}", &text(KEY_HOSTED_LINK_CHAT_OPEN, &[app]))
        // Last: it holds what the reader typed.
        .replace(
            "{{T_BODY}}",
            &text(KEY_HOSTED_LINK_CHAT_BODY, &[email, app]),
        );
    Html(html)
}

/// Render the error page for expired or invalid link codes
pub(super) fn render_link_error_page(message: &str) -> Html<String> {
    let html = with_hosted_page_css(LINK_ERROR_TEMPLATE)
        .replace("{{MESSAGE}}", &escape_html_attribute(message));
    Html(html)
}

// ABOUTME: HTML template rendering for messaging channel link login, success, and error pages
// ABOUTME: Uses compile-time embedded templates with HTML attribute escaping for XSS prevention
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::response::Html;

use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_LEGAL_ACCEPT_LABEL, KEY_HOSTED_LEGAL_ACCEPT_PRIVACY, KEY_HOSTED_LEGAL_ACCEPT_TERMS,
};
use pierre_contremaitre::messaging_strings::{format_template, MessagingStringsRegistry};
use pierre_core::html::{escape_html_attribute, with_hosted_page_css};
use pierre_core::models::messaging::channel_label;
use pierre_core::models::{LegalRequirement, UserStatus};

/// The language the link page is written in.
pub(super) const LINK_PAGE_LOCALE: &str = "en";

/// Login page template embedded at compile-time
const LINK_LOGIN_TEMPLATE: &str = include_str!("../../../templates/messaging_link_login.html");

/// Confirmation page template embedded at compile-time
const LINK_CONFIRM_TEMPLATE: &str = include_str!("../../../templates/messaging_link_confirm.html");

/// Success page template embedded at compile-time
const LINK_SUCCESS_TEMPLATE: &str = include_str!("../../../templates/messaging_link_success.html");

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

/// Render the page asking to link a chat account to the Dravr account that
/// just signed in, before anything is linked (carnet#2197).
///
/// The chat account is named by its id on the channel as well as by the name
/// it goes by there, which its holder chooses.
pub(super) fn render_link_confirm_page(
    channel: &str,
    sender_name: Option<&str>,
    channel_user_id: &str,
    email: &str,
    token: &str,
) -> Html<String> {
    let chat_account = sender_name.map_or_else(
        || channel_user_id.to_owned(),
        |name| format!("{name} ({channel_user_id})"),
    );
    // The token goes in before the names, so a name that spells a placeholder
    // is never expanded into it.
    let html = with_hosted_page_css(LINK_CONFIRM_TEMPLATE)
        .replace("{{TOKEN}}", &escape_html_attribute(token))
        .replace(
            "{{CHANNEL}}",
            &escape_html_attribute(channel_label(channel)),
        )
        .replace("{{EMAIL}}", &escape_html_attribute(email))
        .replace("{{CHAT_ACCOUNT}}", &escape_html_attribute(&chat_account));
    Html(html)
}

/// Render the success page after a channel has been linked.
///
/// The link is made whatever the account's status, as the in-chat flow makes
/// it; what the athlete can do next is not the same. An active account can
/// talk to the agent now, a pending one waits for an administrator, and a
/// suspended one is refused on every message until support restores it.
pub(super) fn render_link_success_page(channel: &str, status: UserStatus) -> Html<String> {
    let next_step = match status {
        UserStatus::Active => {
            "Go back to {{CHANNEL}} and send a message to get started."
        }
        UserStatus::Pending => {
            "Your Dravr account is waiting for an administrator's approval. The agent answers on {{CHANNEL}} once it is approved."
        }
        UserStatus::Suspended => {
            "Your Dravr account is suspended, so the agent does not answer on {{CHANNEL}}. Contact support to restore it."
        }
    };
    let html = with_hosted_page_css(LINK_SUCCESS_TEMPLATE)
        .replace("{{NEXT_STEP}}", next_step)
        .replace("{{CHANNEL}}", &escape_html_attribute(channel));
    Html(html)
}

/// Render the error page for expired or invalid link codes
pub(super) fn render_link_error_page(message: &str) -> Html<String> {
    let html = with_hosted_page_css(LINK_ERROR_TEMPLATE)
        .replace("{{MESSAGE}}", &escape_html_attribute(message));
    Html(html)
}

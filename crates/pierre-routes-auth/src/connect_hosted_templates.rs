// ABOUTME: HTML rendering for the channel-initiated hosted connect picker page
// ABOUTME: Embeds the connect session + provider catalogue; reuses the sign-in success/error pages
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Templates for the channel-initiated hosted **connect picker** page.
//!
//! The picker lets a messaging user choose a provider and connect via OAuth or
//! the session sign-in credential state machine — mirroring the web onboarding cards.
//! It shares the Boreal stylesheet every hosted page embeds and the
//! success/error pages with the hosted session sign-in flow
//! ([`crate::sciotte_hosted_templates`]).

use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_COMMON_ACCOUNT_TITLE, KEY_HOSTED_COMMON_COMPUTER_STEP_BODY,
    KEY_HOSTED_COMMON_CONNECTING_TO, KEY_HOSTED_COMMON_CONNECTS_TO,
    KEY_HOSTED_COMMON_CONTINUE_WITH_PROVIDER, KEY_HOSTED_COMMON_CREDENTIALS_NOTE,
    KEY_HOSTED_COMMON_EMAIL_LABEL, KEY_HOSTED_COMMON_EMAIL_OR_USERNAME_LABEL,
    KEY_HOSTED_COMMON_EXTENSION_STEP_BODY, KEY_HOSTED_COMMON_INSTALL_EXTENSION_FOR,
    KEY_HOSTED_COMMON_LINKED_FROM, KEY_HOSTED_COMMON_LOADING, KEY_HOSTED_COMMON_OTP_LABEL_NAMED,
    KEY_HOSTED_COMMON_REMEMBER_SIGN_IN_HINT, KEY_HOSTED_COMMON_SIGN_IN_CHALLENGED,
    KEY_HOSTED_COMMON_SIGN_IN_EXPIRED, KEY_HOSTED_COMMON_SIGN_IN_NOT_REMEMBERED,
    KEY_HOSTED_COMMON_SIGN_IN_ON_PROVIDER_PAGE, KEY_HOSTED_COMMON_SIGN_IN_REJECTED,
    KEY_HOSTED_COMMON_SIGN_IN_UNAVAILABLE, KEY_HOSTED_COMMON_TAP_YES,
    KEY_HOSTED_COMMON_USERNAME_LABEL, KEY_HOSTED_COMMON_USE_ANOTHER_METHOD,
    KEY_HOSTED_COMMON_VERIFYING_CODE, KEY_HOSTED_ERROR_INVALID_LINK,
    KEY_HOSTED_PICKER_DATA_AVAILABLE, KEY_HOSTED_PICKER_HISTORY_COPYING,
    KEY_HOSTED_PICKER_HISTORY_SIGN_IN_NOTE, KEY_HOSTED_PICKER_IMPORT_EXPORT_LINK,
    KEY_HOSTED_PICKER_OAUTH_RETRY, KEY_HOSTED_PICKER_SIGN_IN_INCOMPLETE,
    KEY_HOSTED_PICKER_STRAVA_FALLBACK, KEY_HOSTED_PICKER_TAG_API_KEY,
    KEY_HOSTED_PICKER_TAG_AUTHORIZE, KEY_HOSTED_PICKER_TAG_CONNECTED,
    KEY_HOSTED_PICKER_TAG_EMAIL_OR_USERNAME_PASSWORD, KEY_HOSTED_PICKER_TAG_EMAIL_PASSWORD,
    KEY_HOSTED_PICKER_TAG_IMPORT_HISTORY, KEY_HOSTED_PICKER_TAG_USERNAME_PASSWORD,
    KEY_SCIOTTE_CODE_REJECTED,
};
use pierre_core::html::{escape_html_attribute, with_hosted_page_css};
use serde_json::{json, Value};

use crate::hosted_page::{script_json, PageStrings};
use crate::sciotte::{
    CODE_REJECTED_REASON, LOGIN_CHALLENGE_REASON, LOGIN_FLOW_EXPIRED_REASON,
    SIGN_IN_NOT_REMEMBERED_REASON,
};
use crate::sciotte_hosted_templates::{self, ConsentBlock, ShownBoxes};
use crate::sciotte_step_hold::STEP_IN_PROGRESS_REASON;
use crate::signin_extension::with_signin_extension;

const CONNECT_TEMPLATE: &str = include_str!("../templates/connect_hosted.html");
const INTERVALS_ICU_TEMPLATE: &str = include_str!("../templates/connect_intervals_icu.html");

/// The brand the Intervals.icu form names its account by.
const INTERVALS_ICU_LABEL: &str = "Intervals.icu";

/// Render the hosted connect picker in the athlete's locale, naming the Dravr
/// account it connects to by `account`, its masked address, and embedding the
/// connect session token, the originating channel, and the provider cards
/// the page renders.
///
/// `providers` is the array of
/// `{ provider, display_name, description, connected, history_state,
/// archive_url?, kind, target, consents, consents_as_relay, … }`
/// [`crate::connect_hosted::build_connect_providers`] produced. It and the
/// strings the page's script sets go into the `<script>` as JSON, so neither
/// is ever markup.
#[must_use]
pub(crate) fn render_connect_page(
    strings: &PageStrings<'_>,
    account: &str,
    link_token: &str,
    channel: &str,
    (tenant, chat_sig): (&str, &str),
    providers: &Value,
) -> String {
    let channel_label = strings.channel(channel);
    // What the page's script writes: the card tags, the labels and notes that
    // name the picked provider, and every failure of a credential sign-in —
    // the script prints none of the server's or the provider's own text. A
    // `{0}` is the slot the script fills with the provider.
    let script_strings = json!({
        "email": strings.get(KEY_HOSTED_COMMON_EMAIL_LABEL),
        "username": strings.get(KEY_HOSTED_COMMON_USERNAME_LABEL),
        "emailOrUsername": strings.get(KEY_HOSTED_COMMON_EMAIL_OR_USERNAME_LABEL),
        "tagConnected": strings.get(KEY_HOSTED_PICKER_TAG_CONNECTED),
        "tagAuthorize": strings.get(KEY_HOSTED_PICKER_TAG_AUTHORIZE),
        "tagApiKey": strings.get(KEY_HOSTED_PICKER_TAG_API_KEY),
        "tagUsernamePassword": strings.get(KEY_HOSTED_PICKER_TAG_USERNAME_PASSWORD),
        "tagEmailPassword": strings.get(KEY_HOSTED_PICKER_TAG_EMAIL_PASSWORD),
        "tagEmailOrUsernamePassword": strings.get(KEY_HOSTED_PICKER_TAG_EMAIL_OR_USERNAME_PASSWORD),
        "tagImportHistory": strings.get(KEY_HOSTED_PICKER_TAG_IMPORT_HISTORY),
        "importExportLink": strings.get(KEY_HOSTED_PICKER_IMPORT_EXPORT_LINK),
        "historySignInNote": strings.get(KEY_HOSTED_PICKER_HISTORY_SIGN_IN_NOTE),
        "historyCopying": strings.get(KEY_HOSTED_PICKER_HISTORY_COPYING),
        "oauthRetry": strings.get(KEY_HOSTED_PICKER_OAUTH_RETRY),
        "accountTitle": strings.get(KEY_HOSTED_COMMON_ACCOUNT_TITLE),
        "credentialsNote": strings.get(KEY_HOSTED_COMMON_CREDENTIALS_NOTE),
        "connectingTo": strings.get(KEY_HOSTED_COMMON_CONNECTING_TO),
        "loading": strings.get(KEY_HOSTED_COMMON_LOADING),
        "verifyingCode": strings.get(KEY_HOSTED_COMMON_VERIFYING_CODE),
        "otpLabel": strings.get(KEY_HOSTED_COMMON_OTP_LABEL_NAMED),
        "codeRejected": strings.get(KEY_SCIOTTE_CODE_REJECTED),
        "signInRejected": strings.get(KEY_HOSTED_COMMON_SIGN_IN_REJECTED),
        "signInUnavailable": strings.get(KEY_HOSTED_COMMON_SIGN_IN_UNAVAILABLE),
        "signInChallenged": strings.get(KEY_HOSTED_COMMON_SIGN_IN_CHALLENGED),
        "signInExpired": strings.get(KEY_HOSTED_COMMON_SIGN_IN_EXPIRED),
        "signInNotRemembered": strings.get(KEY_HOSTED_COMMON_SIGN_IN_NOT_REMEMBERED),
        "rememberSignInHint": strings.get(KEY_HOSTED_COMMON_REMEMBER_SIGN_IN_HINT),
        "linkExpired": strings.get(KEY_HOSTED_ERROR_INVALID_LINK),
        "stravaFallback": strings.get(KEY_HOSTED_PICKER_STRAVA_FALLBACK),
        "signInIncomplete": strings.get(KEY_HOSTED_PICKER_SIGN_IN_INCOMPLETE),
        "extensionStepBody": strings.get(KEY_HOSTED_COMMON_EXTENSION_STEP_BODY),
        "computerStepBody": strings.get(KEY_HOSTED_COMMON_COMPUTER_STEP_BODY),
        "signInOnProviderPage": strings.get(KEY_HOSTED_COMMON_SIGN_IN_ON_PROVIDER_PAGE),
        "installExtensionFor": strings.get(KEY_HOSTED_COMMON_INSTALL_EXTENSION_FOR),
        "continueWithProvider": strings.get(KEY_HOSTED_COMMON_CONTINUE_WITH_PROVIDER),
        // The phone prompt's two options, worded here: the service's labels
        // are English (carnet#2052).
        "optionApp": strings.get(KEY_HOSTED_COMMON_TAP_YES),
        "optionAnotherWay": strings.get(KEY_HOSTED_COMMON_USE_ANOTHER_METHOD),
    });

    // The notice starts hidden and empty: when a card whose
    // `consent_required` is set is picked, the page fills the block with that
    // card's own `notice` and shows it.
    // Every block of consent boxes starts hidden too, each with every box:
    // when a card offering boxes is picked, the page shows that card's one
    // block, Garmin's or the one worded for that card's relay, with only the
    // boxes the card still offers (its `consents`), under the card's
    // required notice when its next step shows one.
    let page = sciotte_hosted_templates::with_connect_consents(
        &strings.fill(&with_signin_extension(&with_hosted_page_css(
            CONNECT_TEMPLATE,
        ))),
        strings,
        ConsentBlock::all(),
        false,
        ShownBoxes::Every,
    );
    sciotte_hosted_templates::fill_consent(&page, true, None)
        .replace(
            "{{CONNECTS_TO}}",
            &strings.html(KEY_HOSTED_COMMON_CONNECTS_TO, &[account]),
        )
        .replace(
            "{{LINKED_FROM}}",
            &strings.html(KEY_HOSTED_COMMON_LINKED_FROM, &[&channel_label]),
        )
        .replace(
            "{{DATA_AVAILABLE}}",
            &strings.html(KEY_HOSTED_PICKER_DATA_AVAILABLE, &[&channel_label]),
        )
        .replace("{{LINK_TOKEN}}", &escape_html_attribute(link_token))
        .replace("{{CHANNEL}}", &escape_html_attribute(channel))
        .replace("{{TENANT}}", &escape_html_attribute(tenant))
        .replace("{{CHAT_SIG}}", &escape_html_attribute(chat_sig))
        .replace("{{FLOW_EXPIRED_REASON}}", LOGIN_FLOW_EXPIRED_REASON)
        .replace("{{LOGIN_CHALLENGE_REASON}}", LOGIN_CHALLENGE_REASON)
        .replace(
            "{{SIGN_IN_NOT_REMEMBERED_REASON}}",
            SIGN_IN_NOT_REMEMBERED_REASON,
        )
        .replace("{{CODE_REJECTED_REASON}}", CODE_REJECTED_REASON)
        .replace("{{STEP_IN_PROGRESS_REASON}}", STEP_IN_PROGRESS_REASON)
        // The JSON goes in last so an escaped token/channel can never close the
        // script context before it.
        .replace("{{STRINGS_JSON}}", &script_json(&script_strings))
        .replace("{{PROVIDERS_JSON}}", &script_json(providers))
}

/// What the hosted Intervals.icu page carries from the picker that opened it.
pub(crate) struct IntervalsIcuPage<'page> {
    /// The Dravr account the page connects to, by its masked address.
    pub account: &'page str,
    /// The connect session, posted by both of the page's forms.
    pub link_token: &'page str,
    /// The picker page the Back link returns to.
    pub page_id: &'page str,
    /// The channel the connect link was sent to.
    pub channel: &'page str,
    /// The boxes the athlete ticked on the picker's consents phase, by key:
    /// both forms post them, so the connect records them whichever way it
    /// goes.
    pub consents: &'page [String],
}

/// Render the hosted Intervals.icu page for the connect session and picker
/// page `page` names, in the athlete's locale.
///
/// `offers_authorize` leads the page with the athlete's authorization (a
/// form POST of the session to the OAuth start) and makes the API-key form the coach's
/// path below it; without it the form is the page's only way in.
/// `athlete_id` refills the athlete id field after a rejected attempt; the API
/// key is never written back into the page. `error` is the already-localized
/// reason shown in the page's alert banner, which stays hidden when it is
/// empty.
#[must_use]
pub(crate) fn render_intervals_icu_form(
    strings: &PageStrings<'_>,
    page: &IntervalsIcuPage<'_>,
    offers_authorize: bool,
    athlete_id: &str,
    error: &str,
) -> String {
    // The typed values go in last, so an athlete id or error that spells a
    // placeholder is never expanded.
    strings
        .fill(&with_hosted_page_css(INTERVALS_ICU_TEMPLATE))
        .replace(
            "{{AUTHORIZE_HIDDEN}}",
            if offers_authorize { "" } else { " hidden" },
        )
        // One primary action a page: the authorization while it leads, the
        // key form's submit when it is the only way in.
        .replace(
            "{{SUBMIT_CLASS}}",
            if offers_authorize {
                "btn-secondary"
            } else {
                "btn-primary"
            },
        )
        .replace(
            "{{CONNECTS_TO}}",
            &strings.html(KEY_HOSTED_COMMON_CONNECTS_TO, &[page.account]),
        )
        .replace(
            "{{LINKED_FROM}}",
            &strings.html(
                KEY_HOSTED_COMMON_LINKED_FROM,
                &[&strings.channel(page.channel)],
            ),
        )
        .replace(
            "{{ACCOUNT_TITLE}}",
            &strings.html(KEY_HOSTED_COMMON_ACCOUNT_TITLE, &[INTERVALS_ICU_LABEL]),
        )
        .replace("{{LINK_TOKEN}}", &escape_html_attribute(page.link_token))
        .replace(
            "{{PAGE_ID}}",
            &escape_html_attribute(&urlencoding::encode(page.page_id)),
        )
        .replace(
            "{{CONSENTS}}",
            &escape_html_attribute(&page.consents.join(",")),
        )
        .replace(
            "{{ERROR_HIDDEN}}",
            if error.is_empty() { " hidden" } else { "" },
        )
        .replace("{{ERROR_MESSAGE}}", &escape_html_attribute(error))
        .replace("{{ATHLETE_ID}}", &escape_html_attribute(athlete_id))
}

/// Render the connect success page (reuses the sign-in success template, which
/// is provider-agnostic beyond its label).
#[must_use]
pub(crate) fn render_connect_success_page(
    strings: &PageStrings<'_>,
    channel: &str,
    target: &str,
    chat_url: Option<&str>,
) -> String {
    sciotte_hosted_templates::render_success_page(strings, channel, target, chat_url)
}

/// Render the connect error page (reuses the sign-in error template) with the
/// catalogue's `message_key` as its message.
#[must_use]
pub(crate) fn render_connect_error_page(strings: &PageStrings<'_>, message_key: &str) -> String {
    sciotte_hosted_templates::render_error_page(strings, &strings.get(message_key))
}

// ABOUTME: HTML template rendering for the hosted session sign-in flow
// ABOUTME: Uses compile-time embedded templates with HTML attribute escaping for XSS prevention
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Templates for the channel-initiated hosted session sign-in pages.
//!
//! Three pages share the Boreal stylesheet every hosted page embeds
//! ([`pierre_core::html::with_hosted_page_css`]):
//!
//! - Login page: embeds the page's sign-in session and a `target` (strava /
//!   garmin / trainingpeaks / coros) and runs the full session sign-in state
//!   machine in vanilla JS; a failure offers the sign-in extension, or says
//!   how to use it on a computer where the browser cannot run it
//!   (carnet#2192), then the provider's OAuth when the page may fall
//!   back to it (carnet#1617).
//! - Success page: shown after a successful connection.
//! - Error page: shown when the link-token is missing/invalid, or when the user
//!   clicks an explicit error link.

use std::iter;

use pierre_contremaitre::hosted_strings::{
    KEY_GARMIN_RELAY_CONSENT_INTRO, KEY_GARMIN_RELAY_CONSENT_TITLE,
    KEY_HOSTED_COMMON_ACCOUNT_TITLE, KEY_HOSTED_COMMON_COMPUTER_STEP_BODY,
    KEY_HOSTED_COMMON_CONNECTING_TO, KEY_HOSTED_COMMON_CONNECTS_TO,
    KEY_HOSTED_COMMON_CONTINUE_WITH_PROVIDER, KEY_HOSTED_COMMON_CREDENTIALS_NOTE,
    KEY_HOSTED_COMMON_EMAIL_LABEL, KEY_HOSTED_COMMON_EMAIL_OR_USERNAME_LABEL,
    KEY_HOSTED_COMMON_EXTENSION_STEP_BODY, KEY_HOSTED_COMMON_INSTALL_EXTENSION_FOR,
    KEY_HOSTED_COMMON_LINKED_FROM, KEY_HOSTED_COMMON_LOADING, KEY_HOSTED_COMMON_OTP_LABEL_NAMED,
    KEY_HOSTED_COMMON_REMEMBER_SIGN_IN_HINT, KEY_HOSTED_COMMON_SIGN_IN_CHALLENGED,
    KEY_HOSTED_COMMON_SIGN_IN_EXPIRED, KEY_HOSTED_COMMON_SIGN_IN_NOT_REMEMBERED,
    KEY_HOSTED_COMMON_SIGN_IN_ON_PROVIDER_PAGE, KEY_HOSTED_COMMON_SIGN_IN_REJECTED,
    KEY_HOSTED_COMMON_SIGN_IN_UNAVAILABLE, KEY_HOSTED_COMMON_SUBTITLE_NAMED,
    KEY_HOSTED_COMMON_TAP_YES, KEY_HOSTED_COMMON_USERNAME_LABEL,
    KEY_HOSTED_COMMON_USE_ANOTHER_METHOD, KEY_HOSTED_COMMON_VERIFYING_CODE,
    KEY_HOSTED_ERROR_INVALID_LINK, KEY_HOSTED_LOGIN_DATA_AVAILABLE,
    KEY_HOSTED_SUCCESS_DATA_AVAILABLE, KEY_HOSTED_SUCCESS_DATA_AVAILABLE_GENERIC,
    KEY_HOSTED_SUCCESS_HEADING, KEY_HOSTED_SUCCESS_HEADING_GENERIC, KEY_HOSTED_SUCCESS_OPEN_CHAT,
    KEY_HOSTED_SUCCESS_RETURN_TO_CHAT, KEY_SCIOTTE_CODE_REJECTED,
};
use pierre_core::constants::oauth_providers::{self, NoticeKind};
use pierre_core::html::{escape_html_attribute, with_hosted_page_css};
use pierre_providers::backend_resolver;
use pierre_providers::registry::global_registry;
use pierre_providers::sciotte_provider::{LoginIdentifier, SciotteTarget};
use serde::Serialize;
use serde_json::json;
use tracing::error;

use crate::hosted_page::{script_json, PageStrings};
use crate::sciotte::{
    CODE_REJECTED_REASON, LOGIN_CHALLENGE_REASON, LOGIN_FLOW_EXPIRED_REASON,
    SIGN_IN_NOT_REMEMBERED_REASON,
};
use crate::sciotte_step_hold::STEP_IN_PROGRESS_REASON;
use crate::signin_extension::with_signin_extension;

const LOGIN_TEMPLATE: &str = include_str!("../templates/sciotte_link_login.html");
const SUCCESS_TEMPLATE: &str = include_str!("../templates/sciotte_link_success.html");
const ERROR_TEMPLATE: &str = include_str!("../templates/sciotte_link_error.html");
const GARMIN_CONSENTS_PARTIAL: &str = include_str!("../templates/garmin_consents.html");
const GARMIN_RELAY_CONSENT_PARTIAL: &str = include_str!("../templates/garmin_relay_consent.html");

/// The id Garmin's own block names its title, marker and hints under. A
/// relay's block takes `garmin-relay-<relay>`, so the picker, which holds
/// every block, never repeats an id.
const GARMIN_BLOCK_ID: &str = "garmin-consents";

/// A block of the boxes a connect offers without requiring them, as a hosted
/// page shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsentBlock {
    /// Garmin's two boxes, AI use and workout transfer, at a connect to
    /// Garmin itself (carnet#1157, carnet#1390).
    Garmin,
    /// Garmin's AI box alone, worded for the Garmin recordings a service
    /// relays, at a connect to intervals.icu, Strava or TrainingPeaks
    /// (carnet#1953).
    GarminRelay {
        /// The service, as Garmin's notice names its relays and the picker's
        /// cards name their `target`.
        relay: &'static str,
        /// The service's brand, which the block's title and intro name.
        name: &'static str,
    },
}

impl ConsentBlock {
    /// Every block the picker holds, of which it shows the picked card's:
    /// Garmin's, and one per relay, each worded for its own service.
    pub(crate) fn all() -> impl Iterator<Item = Self> {
        iter::once(Self::Garmin).chain(garmin_relays().iter().copied().filter_map(Self::relay))
    }

    /// The block a connect to `backend` shows, or `None` when it offers no
    /// box.
    pub(crate) fn offered_at(backend: &str) -> Option<Self> {
        if oauth_providers::offered_as_relay(backend) {
            // A session-read mirror (`sciotte`) relays as the service it
            // reads (Strava).
            let service = backend_resolver::user_facing_name(backend);
            garmin_relays()
                .iter()
                .copied()
                .find(|relay| *relay == service)
                .and_then(Self::relay)
        } else if oauth_providers::offered_at_connect(backend)
            .next()
            .is_some()
        {
            Some(Self::Garmin)
        } else {
            None
        }
    }

    /// The block of `relay`, or `None` for a service the registry does not
    /// name: it has no card or sign-in to offer the box at.
    fn relay(relay: &'static str) -> Option<Self> {
        backend_resolver::brand_name(&global_registry(), relay)
            .map(|name| Self::GarminRelay { relay, name })
    }

    /// The block's markup in the page's locale with every slot filled.
    ///
    /// The slots are the key each box sends, the ids that name the group and
    /// tie each hint to its box, and the relay's brand in its title and
    /// intro. `shown` decides whether the block starts visible, and `boxes`
    /// which of its boxes do. The boxes always start unticked, and a connect
    /// goes on with none ticked (JF 2026-11-23, carnet#1157, carnet#1390).
    fn render(self, strings: &PageStrings<'_>, shown: bool, boxes: ShownBoxes<'_>) -> String {
        let (partial, id) = match self {
            Self::Garmin => (GARMIN_CONSENTS_PARTIAL, GARMIN_BLOCK_ID.to_owned()),
            Self::GarminRelay { relay, .. } => (
                GARMIN_RELAY_CONSENT_PARTIAL,
                format!("garmin-relay-{relay}"),
            ),
        };
        let block = strings
            .fill(partial)
            .replace("{{BLOCK_ID}}", &escape_html_attribute(&id))
            .replace(
                "{{CONNECT_CONSENTS_HIDDEN}}",
                if shown { "" } else { " hidden" },
            )
            .replace(
                "{{AI_OPTION_HIDDEN}}",
                boxes.hidden_attribute(oauth_providers::GARMIN),
            )
            .replace(
                "{{TRANSFER_OPTION_HIDDEN}}",
                boxes.hidden_attribute(oauth_providers::GARMIN_WORKOUT_TRANSFER),
            )
            .replace("{{GARMIN_AI_CONSENT_KEY}}", oauth_providers::GARMIN)
            .replace(
                "{{GARMIN_TRANSFER_CONSENT_KEY}}",
                oauth_providers::GARMIN_WORKOUT_TRANSFER,
            )
            .replace(
                "{{GARMIN_PRIVACY_URL}}",
                oauth_providers::GARMIN_PRIVACY_URL,
            );
        match self {
            Self::Garmin => block,
            // The relay's copy goes in last, so none of its text is ever
            // read as a slot.
            Self::GarminRelay { relay, name } => block
                .replace("{{RELAY}}", &escape_html_attribute(relay))
                .replace(
                    "{{RELAY_TITLE}}",
                    &strings.html(KEY_GARMIN_RELAY_CONSENT_TITLE, &[name]),
                )
                .replace(
                    "{{RELAY_INTRO}}",
                    &strings.html(KEY_GARMIN_RELAY_CONSENT_INTRO, &[name]),
                ),
        }
    }
}

/// Which boxes of a block a page renders visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShownBoxes<'keys> {
    /// Every box: the picker's script hides the ones the picked card no
    /// longer offers.
    Every,
    /// The boxes these consent keys name: the ones a connect still offers
    /// this athlete (`connect_consents`, carnet#1953).
    Only(&'keys [String]),
}

impl ShownBoxes<'_> {
    /// The attribute the box sending `key` starts with: none when it is
    /// shown, `hidden` when it is not.
    fn hidden_attribute(self, key: &str) -> &'static str {
        let shown = match self {
            Self::Every => true,
            Self::Only(keys) => keys.iter().any(|offered| offered == key),
        };
        if shown {
            ""
        } else {
            " hidden"
        }
    }
}

/// The services whose Garmin recordings Garmin's AI consent reaches: the
/// relays a connect offers Garmin's AI box at.
fn garmin_relays() -> &'static [&'static str] {
    oauth_providers::consent_relays(oauth_providers::GARMIN, NoticeKind::AiConsent)
}

/// `page`, its strings already filled, with `blocks` rendered in its
/// `{{GARMIN_CONSENTS}}` slot.
///
/// Each block starts `shown` or hidden, with the `boxes` in it shown. The
/// boxes read the catalogue keys the app's connect dialog reads, and each
/// block carries the `connect-consents` class the page's script reads its
/// boxes from.
pub(crate) fn with_connect_consents(
    page: &str,
    strings: &PageStrings<'_>,
    blocks: impl IntoIterator<Item = ConsentBlock>,
    shown: bool,
    boxes: ShownBoxes<'_>,
) -> String {
    let rendered: String = blocks
        .into_iter()
        .map(|block| block.render(strings, shown, boxes))
        .collect();
    page.replace("{{GARMIN_CONSENTS}}", &rendered)
}

/// The catalogue entry (under `providers`) holding each provider's notice, by
/// the hosted-login target (TrainingPeaks, COROS) or the OAuth provider id
/// (WHOOP) the hosted pages name it by. A provider with no row asks for no
/// notice.
const NOTICE_KEYS: [(&str, &str); 3] = [
    ("trainingpeaks", "trainingpeaksNotice"),
    ("coros", "corosNotice"),
    ("whoop", "whoopNotice"),
];

/// A provider's exposure notice as the web and mobile modals show it: a
/// title, the body, and the acceptance its required checkbox states.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct ExposureNotice {
    /// The notice's heading
    pub title: String,
    /// The risk it states
    pub body: String,
    /// The acceptance its required checkbox states
    pub consent: String,
}

/// The notice a hosted-login target or an OAuth provider shows, in the page's
/// locale, or `None` when it asks for none.
///
/// Read from the catalogue entry the web and mobile modals show: the one
/// text, never a copy of it. The catalogue is compiled in and the hosted-page
/// route tests pin its entries, so a miss cannot reach a build that passed
/// them; if one does, the admin is paged and the page still serves — the
/// login handler refuses a login without the acceptance either way.
#[must_use]
pub(crate) fn exposure_notice(strings: &PageStrings<'_>, target: &str) -> Option<ExposureNotice> {
    let (_, entry) = NOTICE_KEYS.iter().find(|(t, _)| *t == target)?;
    let notice = ExposureNotice {
        title: strings.get(&format!("providers.{entry}.title")),
        body: strings.get(&format!("providers.{entry}.body")),
        consent: strings.get(&format!("providers.{entry}.consent")),
    };
    if notice.title.is_empty() || notice.body.is_empty() || notice.consent.is_empty() {
        error!(
            target = target,
            locale = strings.locale(),
            "the catalogue carries no notice for this target; the hosted pages show none"
        );
    }
    Some(notice)
}

/// Fill a template's consent placeholders with `notice`. `hidden` decides
/// whether the block starts visible. A target with no notice leaves the block
/// empty; it is shown only when a notice is required.
pub(crate) fn fill_consent(
    template: &str,
    hidden: bool,
    notice: Option<&ExposureNotice>,
) -> String {
    let empty = ExposureNotice::default();
    let notice = notice.unwrap_or(&empty);
    template
        .replace("{{CONSENT_HIDDEN}}", if hidden { " hidden" } else { "" })
        .replace("{{CONSENT_TITLE}}", &escape_html_attribute(&notice.title))
        .replace("{{CONSENT_NOTICE}}", &escape_html_attribute(&notice.body))
        .replace("{{CONSENT_LABEL}}", &escape_html_attribute(&notice.consent))
}

/// What the hosted sign-in page embeds.
pub(crate) struct LoginPage<'a> {
    /// The Dravr account the sign-in connects to, by its masked address.
    pub account: &'a str,
    /// The sign-in session the page signs in with.
    pub link_token: &'a str,
    /// The provider signed in to (strava / garmin / trainingpeaks / coros).
    pub target: &'a str,
    /// The channel the link came from.
    pub channel: &'a str,
    /// The tenant the link was minted for: the success page's way back to
    /// the chat opens its bot (carnet#2061).
    pub tenant: &'a str,
    /// The server's signature over `tenant` and `channel`, which the success
    /// page checks before it offers the way back.
    pub chat_sig: &'a str,
    /// Show the provider's exposure notice with a required checkbox above the
    /// credentials, and send the acceptance.
    pub consent_required: bool,
    /// The keys of the boxes this connect still offers the athlete; with
    /// none, the page shows no block of boxes.
    pub consents: &'a [String],
    /// A failed sign-in may fall back to the provider's OAuth, after the
    /// sign-in extension step ([`crate::connect_hosted::oauth_fallback`]).
    pub oauth_fallback: bool,
}

/// Render the hosted session sign-in page in the athlete's locale, embedding
/// the page's sign-in session and the target platform into the page's JS
/// config.
#[must_use]
pub(crate) fn render_login_page(strings: &PageStrings<'_>, page: &LoginPage<'_>) -> String {
    let LoginPage {
        account,
        link_token,
        target,
        channel,
        tenant,
        chat_sig,
        consent_required,
        consents,
        oauth_fallback,
    } = *page;
    // The target is clamped to a hosted-login target before this renders, so
    // the registry always names it; the Strava label is the page's historical
    // default target.
    let target_label = backend_resolver::brand_name(&global_registry(), target).unwrap_or("Strava");
    let channel_label = strings.channel(channel);

    // The identifier the provider's own login asks for: a username for
    // TrainingPeaks, either for Garmin, an email otherwise.
    let identifier = SciotteTarget::from_target_param(target).login_identifier();
    let id_label = match identifier {
        LoginIdentifier::Email => KEY_HOSTED_COMMON_EMAIL_LABEL,
        LoginIdentifier::Username => KEY_HOSTED_COMMON_USERNAME_LABEL,
        LoginIdentifier::EmailOrUsername => KEY_HOSTED_COMMON_EMAIL_OR_USERNAME_LABEL,
    };

    // What the page's script writes: status lines, and every failure of the
    // sign-in — the script prints none of the server's or the provider's own
    // text.
    let connecting_to = strings.render(KEY_HOSTED_COMMON_CONNECTING_TO, &[target_label]);
    let script_strings = json!({
        "connectingTo": connecting_to,
        "loading": strings.get(KEY_HOSTED_COMMON_LOADING),
        "verifyingCode": strings.get(KEY_HOSTED_COMMON_VERIFYING_CODE),
        "codeRejected": strings.get(KEY_SCIOTTE_CODE_REJECTED),
        "signInRejected": strings.render(KEY_HOSTED_COMMON_SIGN_IN_REJECTED, &[target_label]),
        "signInUnavailable": strings.render(KEY_HOSTED_COMMON_SIGN_IN_UNAVAILABLE, &[target_label]),
        "signInChallenged": strings.render(KEY_HOSTED_COMMON_SIGN_IN_CHALLENGED, &[target_label]),
        "signInExpired": strings.get(KEY_HOSTED_COMMON_SIGN_IN_EXPIRED),
        "signInNotRemembered": strings.render(KEY_HOSTED_COMMON_SIGN_IN_NOT_REMEMBERED, &[target_label]),
        "rememberSignInHint": strings.render(KEY_HOSTED_COMMON_REMEMBER_SIGN_IN_HINT, &[target_label]),
        "linkExpired": strings.get(KEY_HOSTED_ERROR_INVALID_LINK),
        "extensionStepBody": strings.render(KEY_HOSTED_COMMON_EXTENSION_STEP_BODY, &[target_label]),
        "computerStepBody": strings.render(KEY_HOSTED_COMMON_COMPUTER_STEP_BODY, &[target_label]),
        "signInOnProviderPage": strings.render(KEY_HOSTED_COMMON_SIGN_IN_ON_PROVIDER_PAGE, &[target_label]),
        // `{0}` stays for the script: only the browser knows its own name.
        "installExtensionFor": strings.get(KEY_HOSTED_COMMON_INSTALL_EXTENSION_FOR),
        "continueWithProvider": strings.render(KEY_HOSTED_COMMON_CONTINUE_WITH_PROVIDER, &[target_label]),
        // The phone prompt's two options, worded here: the service's labels
        // are English (carnet#2052).
        "optionApp": strings.get(KEY_HOSTED_COMMON_TAP_YES),
        "optionAnotherWay": strings.get(KEY_HOSTED_COMMON_USE_ANOTHER_METHOD),
    });

    let notice = exposure_notice(strings, target);
    // The one block of boxes this connect offers: Garmin's at a Garmin
    // sign-in, Garmin's AI box alone at a relay's, showing only the boxes
    // whose consent is not given. The template puts it after the required
    // notice, so the page asks the notice first.
    let block = ConsentBlock::offered_at(SciotteTarget::from_target_param(target).provider_name())
        .filter(|_| !consents.is_empty());
    let page = with_connect_consents(
        &strings.fill(&with_signin_extension(&with_hosted_page_css(
            LOGIN_TEMPLATE,
        ))),
        strings,
        block,
        true,
        ShownBoxes::Only(consents),
    );
    fill_consent(&page, !consent_required, notice.as_ref())
        .replace(
            "{{CONSENT_REQUIRED}}",
            if consent_required { "true" } else { "false" },
        )
        .replace("{{ID_LABEL}}", &strings.html(id_label, &[]))
        .replace("{{ID_TYPE}}", identifier.input_type())
        .replace("{{ID_AUTOCOMPLETE}}", identifier.autocomplete())
        .replace(
            "{{SUBTITLE}}",
            &strings.html(KEY_HOSTED_COMMON_SUBTITLE_NAMED, &[target_label]),
        )
        .replace(
            "{{CONNECTS_TO}}",
            &strings.html(KEY_HOSTED_COMMON_CONNECTS_TO, &[account]),
        )
        .replace(
            "{{LINKED_FROM}}",
            &strings.html(KEY_HOSTED_COMMON_LINKED_FROM, &[&channel_label]),
        )
        .replace(
            "{{ACCOUNT_TITLE}}",
            &strings.html(KEY_HOSTED_COMMON_ACCOUNT_TITLE, &[target_label]),
        )
        .replace(
            "{{CREDENTIALS_NOTE}}",
            &strings.html(KEY_HOSTED_COMMON_CREDENTIALS_NOTE, &[target_label]),
        )
        .replace(
            "{{OTP_LABEL}}",
            &strings.html(KEY_HOSTED_COMMON_OTP_LABEL_NAMED, &[target_label]),
        )
        .replace("{{CONNECTING_TO}}", &escape_html_attribute(&connecting_to))
        .replace(
            "{{DATA_AVAILABLE}}",
            &strings.html(
                KEY_HOSTED_LOGIN_DATA_AVAILABLE,
                &[target_label, &channel_label],
            ),
        )
        .replace("{{LINK_TOKEN}}", &escape_html_attribute(link_token))
        .replace("{{TARGET}}", &escape_html_attribute(target))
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
        .replace(
            "{{OAUTH_FALLBACK}}",
            if oauth_fallback { "true" } else { "false" },
        )
        // The script's strings go in last, so an escaped token or channel can
        // never close the script context before them.
        .replace("{{STRINGS_JSON}}", &script_json(&script_strings))
}

/// Render the success page shown after a successful connection, in the
/// athlete's locale. Reused by the hosted connect picker, so the label map
/// covers OAuth providers too; a target the registry does not name gets the
/// page's unnamed wording.
#[must_use]
pub(crate) fn render_success_page(
    strings: &PageStrings<'_>,
    channel: &str,
    target: &str,
    chat_url: Option<&str>,
) -> String {
    let (heading, data_available) = backend_resolver::brand_name(&global_registry(), target)
        .map_or_else(
            || {
                (
                    strings.html(KEY_HOSTED_SUCCESS_HEADING_GENERIC, &[]),
                    strings.html(KEY_HOSTED_SUCCESS_DATA_AVAILABLE_GENERIC, &[]),
                )
            },
            |label| {
                (
                    strings.html(KEY_HOSTED_SUCCESS_HEADING, &[label]),
                    strings.html(KEY_HOSTED_SUCCESS_DATA_AVAILABLE, &[label]),
                )
            },
        );

    strings
        .fill(&with_hosted_page_css(SUCCESS_TEMPLATE))
        .replace("{{HEADING}}", &heading)
        .replace("{{DATA_AVAILABLE}}", &data_available)
        .replace(
            "{{RETURN_TO_CHAT}}",
            &strings.html(
                KEY_HOSTED_SUCCESS_RETURN_TO_CHAT,
                &[&strings.channel(channel)],
            ),
        )
        // The way back to the chat, where the page may be in another browser
        // than the chat's and cannot close itself into it (carnet#2061).
        .replace(
            "{{OPEN_CHAT}}",
            &chat_url.map_or_else(String::new, |url| {
                format!(
                    r#"<a class="btn btn-primary btn-block" href="{}">{}</a>"#,
                    escape_html_attribute(url),
                    strings.html(KEY_HOSTED_SUCCESS_OPEN_CHAT, &[&strings.channel(channel)]),
                )
            }),
        )
}

/// Render the error page for invalid/expired links or other hosted-login
/// failures: `message` under the page's own heading, both in its locale.
#[must_use]
pub(crate) fn render_error_page(strings: &PageStrings<'_>, message: &str) -> String {
    strings
        .fill(&with_hosted_page_css(ERROR_TEMPLATE))
        .replace("{{MESSAGE}}", &escape_html_attribute(message))
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::MessagingStringsRegistry;

    use super::*;
    use crate::connect_hosted_templates::render_connect_page;

    /// The Strava relay's block, as Strava's sign-in and the picker hold it.
    const STRAVA_RELAY: ConsentBlock = ConsentBlock::GarminRelay {
        relay: "strava",
        name: "Strava",
    };

    /// `block` as an English page renders it, shown with every box.
    fn rendered(block: ConsentBlock) -> String {
        let registry = MessagingStringsRegistry::new();
        block.render(&PageStrings::new(&registry, "en"), true, ShownBoxes::Every)
    }

    /// The opening tag of the option holding the box that sends `key`.
    fn option_tag<'html>(html: &'html str, key: &str) -> &'html str {
        let box_at = html
            .find(&format!(r#"data-consent-key="{key}""#))
            .unwrap_or_else(|| panic!("bug: the block carries no {key} box: {html}"));
        let open = html[..box_at]
            .rfind(r#"<div class="consent-option""#)
            .unwrap_or_else(|| panic!("bug: the {key} box sits in no option: {html}"));
        let tag = &html[open..];
        &tag[..=tag.find('>').expect("the option's tag closes")]
    }

    #[test]
    fn a_relay_block_names_its_service_and_leaves_no_slot() {
        let block = rendered(STRAVA_RELAY);
        assert!(
            block.contains(">Garmin workouts through Strava</h2>"),
            "bug: the relay's title does not name the service: {block}"
        );
        assert!(
            block.contains("Strava passes those workouts on to Dravr")
                && block.contains("Strava connects either way."),
            "bug: the intro does not name the service in both places: {block}"
        );
        for slot in ["{{", "{0}"] {
            assert!(
                !block.contains(slot),
                "bug: a {slot} slot survived the render: {block}"
            );
        }
    }

    #[test]
    fn a_relay_name_reaches_the_block_escaped() {
        let block = rendered(ConsentBlock::GarminRelay {
            relay: "strava",
            name: "<b>Relay</b>",
        });
        assert!(
            block.contains("&lt;b&gt;Relay&lt;/b&gt;"),
            "bug: the relay's name is not escaped into the block: {block}"
        );
        assert!(
            !block.contains("<b>"),
            "bug: the relay's name reached the page as markup: {block}"
        );
    }

    #[test]
    fn a_relay_box_is_garmins_ai_box_with_the_relay_hint() {
        let block = rendered(STRAVA_RELAY);
        assert!(
            block.contains("<span>Let my AI agent read my Garmin data</span>"),
            "one consent, one name: the relay's box reads as Garmin's: {block}"
        );
        assert!(
            block.contains("your agent leaves them out of its answers"),
            "the hint says what an unticked box costs: {block}"
        );
        assert_eq!(
            block.matches("data-consent-key=").count(),
            1,
            "bug: a relay's block offers more than Garmin's AI box: {block}"
        );
        assert!(
            block.contains(r#"data-relay="strava""#),
            "bug: the block does not name the relay the page's script matches: {block}"
        );
    }

    /// carnet#1953 F3, F4, F17: an offered block is a neutral frame marked
    /// Optional, named by its title and marker, each hint under its box and
    /// tied to it; never the warning callout a required notice wears.
    #[test]
    fn an_offered_block_is_a_named_optional_group_whose_hints_describe_their_boxes() {
        for (block, id, hints) in [
            (
                ConsentBlock::Garmin,
                GARMIN_BLOCK_ID,
                ["ai", "transfer"].as_slice(),
            ),
            (STRAVA_RELAY, "garmin-relay-strava", ["ai"].as_slice()),
        ] {
            let html = rendered(block);
            assert!(
                html.contains(r#"<div class="scopes connect-consents" role="group""#),
                "bug: an offered block is not a group in the neutral frame: {html}"
            );
            assert!(
                html.contains(&format!(r#"aria-labelledby="{id}-title {id}-optional""#)),
                "the group is named by its title and its marker: {html}"
            );
            assert!(
                html.contains(&format!(r#"<h2 class="consent-title" id="{id}-title">"#)),
                "bug: the block's title does not carry the id that names the group: {html}"
            );
            assert!(
                html.contains(&format!(
                    r#"<span class="consent-optional" id="{id}-optional">Optional</span>"#
                )),
                "bug: the block is not marked Optional under the id that names the group: {html}"
            );
            for hint in hints {
                assert!(
                    html.contains(&format!(r#"aria-describedby="{id}-{hint}-hint""#))
                        && html.contains(&format!(
                            r#"<p class="consent-hint" id="{id}-{hint}-hint">"#
                        )),
                    "the {hint} hint describes its box: {html}"
                );
            }
            for retired in ["callout", "fineprint"] {
                assert!(
                    !html.contains(retired),
                    "bug: an offered block wears the required notice's {retired}: {html}"
                );
            }
            assert!(
                !html.contains("{{"),
                "bug: a slot survived the render: {html}"
            );
        }
    }

    #[test]
    fn a_block_starts_hidden_unless_shown() {
        let registry = MessagingStringsRegistry::new();
        let strings = PageStrings::new(&registry, "en");
        assert!(
            ConsentBlock::Garmin
                .render(&strings, false, ShownBoxes::Every)
                .contains(
                    r#"aria-labelledby="garmin-consents-title garmin-consents-optional" hidden>"#
                ),
            "bug: a block not shown starts visible"
        );
        assert!(
            !ConsentBlock::Garmin
                .render(&strings, true, ShownBoxes::Every)
                .contains(" hidden>"),
            "bug: a block shown with every box starts hidden, or hides one of its boxes"
        );
    }

    /// carnet#1953 F5: a block rendered for the boxes still to answer shows
    /// those alone. A Garmin sign-in after the AI consent was given offers
    /// the transfer box only; the AI box stays in the markup, hidden and
    /// unticked, so the page sends nothing for it.
    #[test]
    fn a_block_shows_only_the_boxes_still_offered() {
        let registry = MessagingStringsRegistry::new();
        let strings = PageStrings::new(&registry, "en");
        let pending = [oauth_providers::GARMIN_WORKOUT_TRANSFER.to_owned()];
        let html = ConsentBlock::Garmin.render(&strings, true, ShownBoxes::Only(&pending));
        assert_eq!(
            option_tag(&html, oauth_providers::GARMIN),
            r#"<div class="consent-option" hidden>"#,
            "bug: the AI box the athlete already answered is shown again: {html}"
        );
        assert_eq!(
            option_tag(&html, oauth_providers::GARMIN_WORKOUT_TRANSFER),
            r#"<div class="consent-option">"#,
            "bug: the transfer box still to answer is hidden: {html}"
        );
        assert!(
            !html.contains(" checked"),
            "bug: a box starts ticked: {html}"
        );
        assert!(
            !html.contains("{{"),
            "bug: a slot survived the render: {html}"
        );

        let relay = STRAVA_RELAY.render(
            &strings,
            true,
            ShownBoxes::Only(&[oauth_providers::GARMIN.to_owned()]),
        );
        assert_eq!(
            option_tag(&relay, oauth_providers::GARMIN),
            r#"<div class="consent-option">"#,
            "bug: the relay's AI box still to answer is hidden: {relay}"
        );
    }

    /// The opening tag of the input whose id is `id`.
    fn input_tag<'html>(html: &'html str, id: &str) -> &'html str {
        let id_at = html
            .find(&format!(r#"id="{id}""#))
            .unwrap_or_else(|| panic!("no element {id} on the page: {html}"));
        let start = html[..id_at]
            .rfind('<')
            .unwrap_or_else(|| panic!("the id {id} sits outside any tag: {html}"));
        let end = id_at
            + html[id_at..]
                .find('>')
                .unwrap_or_else(|| panic!("the tag carrying {id} never closes: {html}"));
        let tag = &html[start..=end];
        assert!(
            tag.starts_with("<input"),
            "the id {id} is not on an input: {tag}"
        );
        tag
    }

    /// carnet#2030: a phone keyboard rewrites a plain-text field, and the
    /// identifier is plain text for a username; the page sends what was typed.
    #[test]
    fn the_sign_in_fields_are_sent_as_typed_for_every_identifier() {
        let registry = MessagingStringsRegistry::new();
        let strings = PageStrings::new(&registry, "en");
        // The picker's sign-in form turns its identifier into plain text for a
        // username provider, so it carries the same attributes.
        let picker = (
            "picker",
            render_connect_page(
                &strings,
                "a***@example.com",
                "token",
                "web",
                ("tenant", "signature"),
                &json!([]),
            ),
        );
        let logins = ["strava", "garmin", "trainingpeaks", "coros"].map(|target| {
            (
                target,
                render_login_page(
                    &strings,
                    &LoginPage {
                        account: "a***@example.com",
                        link_token: "token",
                        target,
                        channel: "web",
                        tenant: "tenant",
                        chat_sig: "signature",
                        consent_required: false,
                        consents: &[],
                        oauth_fallback: false,
                    },
                ),
            )
        });
        for (target, html) in iter::once(picker).chain(logins) {
            for id in ["email", "password"] {
                let tag = input_tag(&html, id);
                for attribute in [
                    r#"autocapitalize="none""#,
                    r#"autocorrect="off""#,
                    r#"spellcheck="false""#,
                ] {
                    assert!(
                        tag.contains(attribute),
                        "bug: the {target} {id} field lets a phone keyboard rewrite it: {tag}"
                    );
                }
            }
        }
    }
}

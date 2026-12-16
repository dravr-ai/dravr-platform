// ABOUTME: The hosted accept page of the Terms card: a messaging athlete reads the Terms and Privacy Policy and agrees, 16+ included
// ABOUTME: Opening it only verifies the link-token, so a chat's link preview spends nothing; the agreement burns it (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `GET` and `POST /messaging/legal-accept` (carnet#1081, stage 2).
//!
//! An athlete whose account owes an acceptance and who reaches Dravr only
//! from a chat may hold no password and no web session, so the Terms card
//! links here with a link-token minted for them
//! ([`pierre_middleware::provider_link_token::mint_legal_accept_link_token`]).
//!
//! The `GET` verifies the token and shows the box; it burns nothing, because
//! a chat app fetches the link to preview it before the athlete taps it. The
//! form carries the token back in its body; the `POST` burns its `jti` and
//! records the agreement from `messaging_page`, surface `messaging`, in the
//! athlete's language. The page sends no `Referer`, so the token in its URL
//! does not follow the athlete to the Terms or the Privacy Policy.
//!
//! Both read the account's status first, as every admission does: a pending
//! or suspended account is told its status in the words its chat uses, and is
//! neither offered the box nor recorded as agreeing.

use std::sync::Arc;

use axum::extract::{Form, Query, State};
use axum::response::{Html, IntoResponse, Response};
use pierre_auth::user_status::enforce_user_status;
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_ERROR_INVALID_LINK, KEY_HOSTED_ERROR_LINK_ALREADY_OPENED,
    KEY_HOSTED_ERROR_MISSING_TOKEN, KEY_HOSTED_LEGAL_ACCEPT_INTRO, KEY_HOSTED_LEGAL_ACCEPT_LABEL,
    KEY_HOSTED_LEGAL_ACCEPT_PRIVACY, KEY_HOSTED_LEGAL_ACCEPT_REQUIRED,
    KEY_HOSTED_LEGAL_ACCEPT_SUBMIT, KEY_HOSTED_LEGAL_ACCEPT_TERMS, KEY_HOSTED_LEGAL_ACCEPT_TITLE,
    KEY_HOSTED_LEGAL_ACCEPT_UPDATED_INTRO,
};
use pierre_contremaitre::legal_strings::{
    KEY_HOSTED_LEGAL_ACCEPT_ASK_INTRO, KEY_HOSTED_LEGAL_ACCEPT_ASK_TITLE,
    KEY_HOSTED_LEGAL_ACCEPT_DONE_BODY, KEY_HOSTED_LEGAL_ACCEPT_DONE_TITLE,
};
use pierre_contremaitre::messaging_strings::{
    format_template, MessagingStringsRegistry, DEFAULT_LOCALE,
};
use pierre_core::errors::AppResult;
use pierre_core::html::{escape_html_attribute, with_hosted_page_css};
use pierre_core::models::{
    LegalAcceptanceInput, LegalAcceptanceSource, LegalAcceptanceSurface, LegalStatus, User,
};
use pierre_middleware::provider_link_token::{verify_legal_accept_link_token, LEGAL_ACCEPT_PATH};
use pierre_services::legal_acceptance::record_legal_acceptance;
use pierre_services::product_update_contacts::sync_reader_contact;
use pierre_services::user_status_gate::admission_refusal_key;
use serde::Deserialize;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;

/// The page's template, embedded at compile time.
const LEGAL_ACCEPT_TEMPLATE: &str = include_str!("../../../templates/messaging_legal_accept.html");

/// The query the card's link carries.
#[derive(Deserialize)]
pub(super) struct LegalAcceptQuery {
    token: Option<String>,
}

/// The form the page posts back.
#[derive(Deserialize)]
pub(super) struct LegalAcceptForm {
    token: String,
    #[serde(default)]
    terms_version: String,
    #[serde(default)]
    privacy_version: String,
    /// `yes` when the box was ticked.
    legal_accept: Option<String>,
}

/// What a page shows.
enum PageState<'a> {
    /// The box, with the token the form carries back; `missing_tick` says the
    /// form came back without the box ticked.
    Form {
        token: &'a str,
        status: &'a LegalStatus,
        missing_tick: bool,
    },
    /// The agreement is recorded, or none is owed.
    Done,
    /// The catalogue key of what went wrong.
    Error(&'static str),
}

/// `GET /messaging/legal-accept?token=…`: the box for the athlete the token
/// names, or the done page when they owe nothing.
pub(super) async fn legal_accept_page(
    State(resources): State<Arc<ServerContext>>,
    Query(query): Query<LegalAcceptQuery>,
) -> Response {
    let strings = &resources.mcp.messaging_strings_registry;
    let Some(token) = query.token.filter(|token| !token.is_empty()) else {
        return render(
            strings,
            None,
            &PageState::Error(KEY_HOSTED_ERROR_MISSING_TOKEN),
        );
    };
    let user = match token_account(&resources, &token).await {
        Ok(user) => user,
        Err((locale, key)) => return render(strings, locale.as_deref(), &PageState::Error(key)),
    };
    let locale = Some(user.locale.as_str());
    match resources
        .common
        .repos
        .legal_acceptances
        .legal_status(user.id)
        .await
    {
        Ok(status) if !status.outstanding => render(strings, locale, &PageState::Done),
        Ok(status) => render(
            strings,
            locale,
            &PageState::Form {
                token: &token,
                status: &status,
                missing_tick: false,
            },
        ),
        Err(e) => {
            error!(user_id = %user.id, "Terms page could not read the acceptance: {e}");
            render(
                strings,
                locale,
                &PageState::Error(KEY_HOSTED_ERROR_INVALID_LINK),
            )
        }
    }
}

/// `POST /messaging/legal-accept`: record the ticked box from
/// `messaging_page`, once per link.
pub(super) async fn legal_accept_submit(
    State(resources): State<Arc<ServerContext>>,
    Form(form): Form<LegalAcceptForm>,
) -> Response {
    let strings = &resources.mcp.messaging_strings_registry;
    let user = match token_account(&resources, &form.token).await {
        Ok(user) => user,
        Err((locale, key)) => return render(strings, locale.as_deref(), &PageState::Error(key)),
    };
    let locale = user.locale.clone();
    let repos = &resources.common.repos;
    let status = match repos.legal_acceptances.legal_status(user.id).await {
        Ok(status) => status,
        Err(e) => {
            error!(user_id = %user.id, "Terms page could not read the acceptance: {e}");
            return render(
                strings,
                Some(&locale),
                &PageState::Error(KEY_HOSTED_ERROR_INVALID_LINK),
            );
        }
    };
    // Agreed already, here or elsewhere: nothing more to record. A link can
    // outlive the memory of its use, so this and not the burn is what keeps a
    // page posted again later from recording twice.
    if !status.outstanding {
        return render(strings, Some(&locale), &PageState::Done);
    }
    let ticked = form.legal_accept.as_deref() == Some("yes");
    let input = LegalAcceptanceInput {
        terms_version: form.terms_version,
        privacy_version: form.privacy_version,
        age_16_plus: true,
        locale: Some(locale.clone()),
    };
    // An unticked box, or a page rendered before a version moved, is asked
    // again with the versions in force; the link stays unspent.
    if !ticked || !input.names_current_versions() {
        return render(
            strings,
            Some(&locale),
            &PageState::Form {
                token: &form.token,
                status: &status,
                missing_tick: !ticked,
            },
        );
    }
    let state = spend_and_record(&resources, user.id, &form.token, &input).await;
    render(strings, Some(&locale), &state)
}

/// Spend the link, then record the acceptance: the done page, or the error
/// the athlete sees.
async fn spend_and_record(
    resources: &ServerContext,
    user_id: Uuid,
    token: &str,
    input: &LegalAcceptanceInput,
) -> PageState<'static> {
    if let Err(e) = burn_link(resources, token).await {
        // The account still owed the Terms when this post arrived, so the post
        // that spent the link has not recorded them.
        warn!(user_id = %user_id, "Terms link reused: {e}");
        return PageState::Error(KEY_HOSTED_ERROR_LINK_ALREADY_OPENED);
    }
    record_from_page(resources, user_id, input).await
}

/// Record the acceptance from `messaging_page`, for a link already spent,
/// then sync the account's What's New contact, which the Terms held
/// (carnet#1081).
async fn record_from_page(
    resources: &ServerContext,
    user_id: Uuid,
    input: &LegalAcceptanceInput,
) -> PageState<'static> {
    match record_legal_acceptance(
        &resources.common.repos,
        user_id,
        input,
        LegalAcceptanceSource::MessagingPage,
        LegalAcceptanceSurface::Messaging,
    )
    .await
    {
        Ok(_) => {
            info!(user_id = %user_id, "Legal acceptance recorded on the messaging page");
            sync_reader_contact(&resources.common.config, &resources.common.repos, user_id).await;
            PageState::Done
        }
        Err(e) => {
            error!(user_id = %user_id, "Terms acceptance on the messaging page not recorded: {e}");
            PageState::Error(KEY_HOSTED_ERROR_INVALID_LINK)
        }
    }
}

/// Why the page does not serve a Terms link: the account's language when
/// one was read, and the catalogue key of what the page says instead.
type Refusal = (Option<String>, &'static str);

/// The account a valid Terms link-token names, when it may accept.
///
/// Its status is read before anything is offered or recorded, as every
/// admission reads it before the Terms ([`enforce_user_status`]): a pending
/// or suspended account is told so in the words its chat uses, and the page
/// neither shows the box nor records an agreement for it.
///
/// # Errors
/// An invalid link for a token that does not verify or an account that is
/// gone, the status refusal for one that is pending or suspended.
async fn token_account(resources: &ServerContext, token: &str) -> Result<User, Refusal> {
    let invalid: Refusal = (None, KEY_HOSTED_ERROR_INVALID_LINK);
    let claims =
        verify_legal_accept_link_token(token, &resources.auth.admin_jwt_secret).map_err(|e| {
            warn!("Terms link refused: {e}");
            invalid.clone()
        })?;
    let user_id = Uuid::parse_str(&claims.sub).map_err(|e| {
        warn!("Terms link names no account id: {e}");
        invalid.clone()
    })?;
    let user = resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .map_err(|e| error!(user_id = %user_id, "Terms page could not read the account: {e}"))
        .ok()
        .flatten()
        .ok_or(invalid)?;
    if let Err(e) = enforce_user_status(user.user_status) {
        warn!(user_id = %user_id, status = ?user.user_status, "Terms page refused: the account is not active");
        let key = admission_refusal_key(e.code).unwrap_or(KEY_HOSTED_ERROR_INVALID_LINK);
        return Err((Some(user.locale), key));
    }
    Ok(user)
}

/// Spend the link: its `jti`, once.
async fn burn_link(resources: &ServerContext, token: &str) -> AppResult<()> {
    let claims = verify_legal_accept_link_token(token, &resources.auth.admin_jwt_secret)?;
    resources.auth.nonce_store.burn(&claims.jti).await
}

/// The page in `locale` (the default language when the account is unknown).
fn render(
    strings: &MessagingStringsRegistry,
    locale: Option<&str>,
    state: &PageState<'_>,
) -> Response {
    let locale = locale.unwrap_or(DEFAULT_LOCALE);
    let text = |key: &str| escape_html_attribute(&strings.get(key, locale));
    let (title, content) = match state {
        PageState::Form {
            token,
            status,
            missing_tick,
        } => (
            text(form_title(status)),
            form_html(strings, locale, token, status, *missing_tick),
        ),
        PageState::Done => (
            text(KEY_HOSTED_LEGAL_ACCEPT_DONE_TITLE),
            format!(
                r#"<div class="status-icon status-icon-success" aria-hidden="true"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"></polyline></svg></div>
        <h1>{}</h1>
        <p>{}</p>"#,
                text(KEY_HOSTED_LEGAL_ACCEPT_DONE_TITLE),
                text(KEY_HOSTED_LEGAL_ACCEPT_DONE_BODY)
            ),
        ),
        PageState::Error(key) => (
            text(KEY_HOSTED_LEGAL_ACCEPT_TITLE),
            format!(
                r#"<h1>{}</h1>
        <div class="alert alert-error" role="alert">{}</div>"#,
                text(KEY_HOSTED_LEGAL_ACCEPT_TITLE),
                text(key)
            ),
        ),
    };
    Html(
        with_hosted_page_css(LEGAL_ACCEPT_TEMPLATE)
            .replace("{{LANG}}", &escape_html_attribute(locale))
            .replace("{{T_TITLE}}", &title)
            .replace("{{CONTENT}}", &content),
    )
    .into_response()
}

/// The form's heading: an account that is never refused is asked, not told
/// what must come before it continues.
const fn form_title(status: &LegalStatus) -> &'static str {
    if status.ask_only {
        KEY_HOSTED_LEGAL_ACCEPT_ASK_TITLE
    } else {
        KEY_HOSTED_LEGAL_ACCEPT_TITLE
    }
}

/// The form's opening line. An account that is never refused is asked, even
/// one that accepted older versions: both other lines say it must agree to
/// use Dravr. Any other account that accepted older versions is told they
/// changed.
const fn form_intro(status: &LegalStatus) -> &'static str {
    if status.ask_only {
        KEY_HOSTED_LEGAL_ACCEPT_ASK_INTRO
    } else if status.accepted.is_some() {
        KEY_HOSTED_LEGAL_ACCEPT_UPDATED_INTRO
    } else {
        KEY_HOSTED_LEGAL_ACCEPT_INTRO
    }
}

/// The form: the intro, the box with the Terms and Privacy Policy links, and
/// the token and versions it carries back.
fn form_html(
    strings: &MessagingStringsRegistry,
    locale: &str,
    token: &str,
    status: &LegalStatus,
    missing_tick: bool,
) -> String {
    let text = |key: &str| escape_html_attribute(&strings.get(key, locale));
    let anchor = |url: &str, key: &str| {
        format!(
            r#"<a href="{}" target="_blank" rel="noopener noreferrer">{}</a>"#,
            escape_html_attribute(url),
            text(key)
        )
    };
    let label = format_template(
        &text(KEY_HOSTED_LEGAL_ACCEPT_LABEL),
        &[
            &anchor(status.required.terms_url, KEY_HOSTED_LEGAL_ACCEPT_TERMS),
            &anchor(status.required.privacy_url, KEY_HOSTED_LEGAL_ACCEPT_PRIVACY),
        ],
    );
    let error = if missing_tick {
        format!(
            r#"<div class="alert alert-error" role="alert">{}</div>"#,
            text(KEY_HOSTED_LEGAL_ACCEPT_REQUIRED)
        )
    } else {
        String::new()
    };
    format!(
        r#"<h1>{title}</h1>
        <p class="lead">{intro}</p>
        {error}
        <form method="post" action="{action}">
            <input type="hidden" name="token" value="{token}">
            <input type="hidden" name="terms_version" value="{terms}">
            <input type="hidden" name="privacy_version" value="{privacy}">
            <label class="check"><input type="checkbox" name="legal_accept" value="yes" required><span>{label}</span></label>
            <div class="actions">
                <button type="submit" class="btn btn-primary btn-block">{submit}</button>
            </div>
        </form>"#,
        action = LEGAL_ACCEPT_PATH,
        title = text(form_title(status)),
        intro = text(form_intro(status)),
        token = escape_html_attribute(token),
        terms = escape_html_attribute(status.required.terms_version),
        privacy = escape_html_attribute(status.required.privacy_version),
        submit = text(KEY_HOSTED_LEGAL_ACCEPT_SUBMIT),
    )
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{AccountOrigin, LegalAcceptance, LegalRequirement};

    use super::*;

    #[test]
    fn only_an_account_that_can_be_refused_reads_that_it_must_agree() {
        let older = LegalAcceptance {
            terms_version: "2000-01-01".to_owned(),
            privacy_version: "2000-01-01".to_owned(),
            accepted_at: Timestamp::now(),
        };
        let ask = (
            KEY_HOSTED_LEGAL_ACCEPT_ASK_TITLE,
            KEY_HOSTED_LEGAL_ACCEPT_ASK_INTRO,
        );
        for (origin, accepted, words) in [
            (AccountOrigin::Existing, None, ask),
            (AccountOrigin::Existing, Some(&older), ask),
            (
                AccountOrigin::New,
                None,
                (KEY_HOSTED_LEGAL_ACCEPT_TITLE, KEY_HOSTED_LEGAL_ACCEPT_INTRO),
            ),
            (
                AccountOrigin::New,
                Some(&older),
                (
                    KEY_HOSTED_LEGAL_ACCEPT_TITLE,
                    KEY_HOSTED_LEGAL_ACCEPT_UPDATED_INTRO,
                ),
            ),
        ] {
            let status = LegalStatus::under(
                LegalRequirement::CURRENT,
                accepted,
                origin,
                Timestamp::now(),
            );
            assert_eq!(
                (form_title(&status), form_intro(&status)),
                words,
                "bug: the form's words do not fit the account: {status:?}"
            );
        }
    }
}

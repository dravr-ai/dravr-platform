// ABOUTME: The agent-write section of the consent screen and its approval (owl PDPP §4.5, §7.3): what a client may propose for review
// ABOUTME: A DPoP-bound grant is its own profile grant; one without DPoP is a write child of the client's MCP package, alone or with its parent
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Agent-write approvals (carnet#1544 slice 4c, plan revision 21 §21.4)
//!
//! The screen shows, per target, the stream and the fields a client may
//! propose, the record caps and the end date, under its own review digest
//! ([`agent_write_review_digest`] over [`write_screen_version`]). Every
//! approval is confirmed with a passkey bound to that digest on the consent
//! screen ([`super::passkey_approval`], carnet#1849), recorded as the
//! document's `step_up_result`; none is remembered, and no standing policy
//! ever renews one.
//!
//! - **Binding A** (`sender_constraint: dpop`): a parent grant of scope
//!   `pdpp:agent_write` beside the client's read grant. A new approval
//!   replaces the client's previous one, never renews it in place: its
//!   sign-in and its end are the new approval's.
//! - **Binding B2** (`none`, alone): a write child of the client's live read
//!   grant, whose scope the request may not exceed. No live read grant:
//!   "connect the app first".
//! - **Binding B1** (`none`, with a read request): the read grant and its
//!   write child, stored in one transaction.

use std::collections::HashMap;
use std::fmt::Write as _;

use dravr_tronc::dates::{Timestamp, Zone};
use pierre_auth::oauth2_server::authorization_details::{
    agent_write_review_digest, ResolvedAgentWrite, SenderConstraint, StepUpResult,
    AGENT_WRITE_SCOPE,
};
use pierre_auth::oauth2_server::endpoints::{
    AdminAccess, CheckedAuthorization, OAuth2AuthorizationServer,
};
use pierre_auth::oauth2_server::models::{AuthorizeRequest, OAuth2Error};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::html::escape_html_attribute;
use pierre_core::models::{
    GrantApproval, OAuthClientGrant, PendingStepUpKind, WriteChildGrant, OWNER_VERIFIED_ACR,
};
use tracing::{error, info, warn};
use uuid::Uuid;

use super::consent::{read_grant_row, ApprovedGrant, CONSENT_NOT_RECORDED};
use super::consent_lines::{Form, WriteWording};
use super::consent_text::ConsentText;
use super::consent_version::{consent_version, write_screen_version, ConsentSubject};
use super::{OAuth2Context, OAuth2Routes};

/// The form field carrying the write section's review digest.
pub(super) const FIELD_WRITE_DIGEST: &str = "agent_write_digest";

/// The refusal of a write child whose client holds no live read grant.
pub(super) const AGENT_WRITE_NEEDS_A_PACKAGE: &str =
    "connect the app first: an agent-write grant without DPoP is part of the app's live connection";

/// The refusal of a write child asking a scope its package does not hold.
const AGENT_WRITE_WIDER_SCOPE: &str =
    "an agent-write request asks for no scope beyond the live grant's";

/// The refusal of an agent-write detail beside a one-off question, which is
/// its own step-up.
pub(super) const AGENT_WRITE_WITH_ONE_OFF: &str =
    "an agent-write grant is not asked beside a one-off question; ask each on its own";

/// The refusal of a write section that changed since it was rendered.
const WRITE_SECTION_CHANGED: &str =
    "The records this app may propose changed since the screen was shown; start the connection again";

/// The agent-write section a consent screen shows, with its review digest.
#[derive(Debug, Clone)]
pub(super) struct WriteOffer {
    detail: ResolvedAgentWrite,
    review_digest: String,
    /// The date the grant would end, approved now, in the athlete's zone
    until: String,
}

impl WriteOffer {
    /// The section `checked` asks for, read in `text` for `subject`, its end
    /// dated in `zone`; `None` for a request with no agent-write detail.
    ///
    /// # Errors
    /// `invalid_authorization_details` beside a one-off question;
    /// `server_error` when the digest cannot be computed.
    pub(super) fn for_screen(
        checked: &CheckedAuthorization,
        text: &ConsentText<'_>,
        subject: ConsentSubject<'_>,
        zone: &Zone,
    ) -> Result<Option<Self>, OAuth2Error> {
        let Some(detail) = &checked.agent_write else {
            return Ok(None);
        };
        refuse_beside_one_off(checked)?;
        let review_digest = write_digest(detail, text, subject).map_err(|e| {
            error!("The agent-write section's review digest could not be computed: {e}");
            OAuth2Error::server_error(super::consent::CONSENT_UNAVAILABLE)
        })?;
        let until = write_until(detail, zone);
        Ok(Some(Self {
            detail: detail.clone(),
            review_digest,
            until,
        }))
    }

    /// The review digest the section is rendered and approved under.
    pub(super) fn review_digest(&self) -> &str {
        &self.review_digest
    }

    /// The section's markup, `client` the client's escaped label.
    pub(super) fn render(&self, client: &str, text: &ConsentText<'_>) -> String {
        let wording = WriteWording::new(&self.detail, &self.until, client, Form::Markup);
        let mut html = format!(
            r#"<div class="scopes grant-requested agent-write"><p class="grant-label">{}</p><p>{}</p><p class="grant-label">{}</p><ul class="agent-write-targets">"#,
            wording.title(text),
            wording.review(text),
            wording.proposes(text),
        );
        for target in self.detail.targets() {
            // Each field by its label (plan §21.14): no section is offered
            // while a field has none (`agent_write_offered`).
            let (label, fields_title, fields) = wording.target(target, text);
            write!(
                html,
                r#"<li><span><span class="grant-label">{label}</span> <span class="agent-write-fields">{fields_title} {fields}</span></span></li>"#,
            )
            .ok();
        }
        write!(
            html,
            "</ul><p>{}</p><p>{}</p>",
            wording.rate(text),
            wording.until(text)
        )
        .ok();
        write!(
            html,
            r#"<input type="hidden" name="{FIELD_WRITE_DIGEST}" value="{}"></div>"#,
            escape_html_attribute(&self.review_digest)
        )
        .ok();
        html
    }
}

/// The date an agent-write grant for `detail` would end, approved now, in
/// `zone`; empty when it falls outside the calendar.
pub(super) fn write_until(detail: &ResolvedAgentWrite, zone: &Zone) -> String {
    Timestamp::now()
        .checked_add(detail.lifetime())
        .map_or_else(String::new, |end| zone.date_at(end).to_string())
}

/// Who approved an agent-write grant, and under which text.
pub(super) struct WriteGrantTerms<'terms> {
    /// The athlete
    pub(super) user_id: Uuid,
    /// The tenant the grant is held in
    pub(super) tenant_id: &'terms str,
    /// The client approved
    pub(super) client_id: &'terms str,
    /// The review digest the athlete approved
    pub(super) consent_version: String,
    /// The language the screen was read in
    pub(super) consent_locale: &'terms str,
}

/// The row of an agent-write grant `approved` at `now`, ending `expires_at`.
///
/// # Errors
/// An internal error when the approved detail cannot be serialized.
pub(super) fn write_grant_row(
    terms: WriteGrantTerms<'_>,
    approved: &ResolvedAgentWrite,
    expires_at: Timestamp,
    now: Timestamp,
) -> AppResult<OAuthClientGrant> {
    Ok(OAuthClientGrant {
        id: Uuid::new_v4().to_string(),
        user_id: terms.user_id.to_string(),
        tenant_id: terms.tenant_id.to_owned(),
        client_id: terms.client_id.to_owned(),
        scope: AGENT_WRITE_SCOPE.to_owned(),
        granted_at: now,
        revoked_at: None,
        consent_version: Some(terms.consent_version),
        consent_locale: Some(terms.consent_locale.to_owned()),
        authorization_details: Some(approved.to_document()?),
        expires_at: Some(expires_at),
    })
}

/// The digest a write section for `detail` is rendered and approved under.
fn write_digest(
    detail: &ResolvedAgentWrite,
    text: &ConsentText<'_>,
    subject: ConsentSubject<'_>,
) -> AppResult<String> {
    let version = write_screen_version(&consent_version(text, subject), text);
    agent_write_review_digest(&version, detail)
}

/// Refuse an agent-write detail beside a one-off question.
fn refuse_beside_one_off(checked: &CheckedAuthorization) -> Result<(), OAuth2Error> {
    if checked
        .details
        .as_ref()
        .is_some_and(|details| details.preset().requires_step_up())
    {
        warn!("agent-write refused: asked beside a one-off question");
        return Err(OAuth2Error::invalid_authorization_details(
            AGENT_WRITE_WITH_ONE_OFF,
        ));
    }
    Ok(())
}

/// Check the submitted form against what the screen rendered: the write
/// section's digest, then a combined request's read section, which keeps its
/// own. Returns the write digest and the read one, if any.
fn check_submitted_digests(
    form: &HashMap<String, String>,
    checked: &CheckedAuthorization,
    write: &ResolvedAgentWrite,
    text: &ConsentText<'_>,
    subject: ConsentSubject<'_>,
    user_id: Uuid,
) -> Result<(String, Option<String>), OAuth2Error> {
    refuse_beside_one_off(checked)?;
    let expected = write_digest(write, text, subject).map_err(|e| {
        error!("The agent-write submission's review digest could not be computed: {e}");
        OAuth2Error::server_error(CONSENT_NOT_RECORDED)
    })?;
    if form.get(FIELD_WRITE_DIGEST) != Some(&expected) {
        warn!(user_id = %user_id, "agent-write consent refused: the section changed since it was rendered");
        return Err(OAuth2Error::access_denied(WRITE_SECTION_CHANGED));
    }
    let read_digest = checked
        .details
        .as_ref()
        .map(|details| {
            super::picker::check_review_digest(
                form,
                super::picker::FIELD_DIGEST,
                Some(details),
                text,
                subject,
            )
        })
        .transpose()?;
    Ok((expected, read_digest))
}

/// What decides where an approved write grant is stored.
struct Binding<'req> {
    checked: &'req CheckedAuthorization,
    write: &'req ResolvedAgentWrite,
    client_id: &'req str,
    text: &'req ConsentText<'req>,
    zone: Zone,
    read_digest: Option<String>,
}

/// An agent-write approval to record: the consent form's request, as the
/// screen showed it.
pub(super) struct WriteApproval<'req> {
    /// The checked request
    pub(super) checked: &'req CheckedAuthorization,
    /// Its agent-write detail
    pub(super) write: &'req ResolvedAgentWrite,
    /// The client approved
    pub(super) client_id: &'req str,
    /// The screen's text
    pub(super) text: &'req ConsentText<'req>,
    /// Who the screen was shown for
    pub(super) subject: ConsentSubject<'req>,
    /// The athlete's zone, which a read grant's window is frozen in
    pub(super) zone: Zone,
}

impl OAuth2Routes {
    /// Record the athlete's approval of an agent-write request, `form` the
    /// consent screen's submission: the grant the code is to name. A client
    /// first seen in this flow gets its row first.
    ///
    /// # Errors
    /// The enrolment's error when the client's row cannot be stored;
    /// `access_denied` when either section changed since it was rendered,
    /// or the passkey confirmation is missing or does not verify for the
    /// write section ([`Self::confirm_passkey`]); `invalid_authorization_details` for a
    /// write child with no live read grant to sit under, or beside a one-off
    /// question; `server_error` when the grant cannot be written.
    pub(super) async fn approve_agent_write(
        context: &OAuth2Context,
        form: &HashMap<String, String>,
        approval: WriteApproval<'_>,
        user_id: Uuid,
        tenant_id: Option<String>,
    ) -> Result<String, OAuth2Error> {
        let WriteApproval {
            checked,
            write,
            client_id,
            text,
            subject,
            zone,
        } = approval;
        Self::authorization_server(context)
            .enroll_checked_client(checked)
            .await?;
        let (expected, read_digest) =
            check_submitted_digests(form, checked, write, text, subject, user_id)?;
        // The proof is bound to the write section's digest, recomputed
        // here, so one made for another screen does not verify.
        let confirmed_at =
            Self::confirm_passkey(context, form, user_id, client_id, &expected).await?;
        let Some(tid) = Self::resolve_grant_tenant(context, user_id, tenant_id).await else {
            error!(user_id = %user_id, "agent-write not recorded: the grant has no tenant");
            return Err(OAuth2Error::server_error(CONSENT_NOT_RECORDED));
        };
        let failed = |e: AppError| {
            error!(user_id = %user_id, client_id, error = %e, "Failed to record an agent-write grant");
            OAuth2Error::server_error(CONSENT_NOT_RECORDED)
        };
        let now = Timestamp::now();
        let (approved, expires_at) = write
            .approve(
                now,
                StepUpResult {
                    satisfied_at: confirmed_at,
                    acr: OWNER_VERIFIED_ACR.to_owned(),
                },
            )
            .map_err(failed)?;
        let write_grant = write_grant_row(
            WriteGrantTerms {
                user_id,
                tenant_id: &tid,
                client_id,
                consent_version: expected,
                consent_locale: text.lang(),
            },
            &approved,
            expires_at,
            now,
        )
        .map_err(failed)?;
        let sender = write.sender_constraint();
        let binding = Binding {
            checked,
            write,
            client_id,
            text,
            zone,
            read_digest,
        };
        let stored = Self::store_by_binding(context, binding, write_grant, user_id, now).await?;
        // The token about to be minted reads the client's standing: drop the
        // cached one so this grant is in it.
        context
            .accounts
            .grant_standings()
            .forget(user_id, &tid, client_id)
            .await;
        // A write child answers the app's asks for one (carnet#1833): the
        // Dravr app no longer lists them.
        if sender == SenderConstraint::None {
            Self::answer_asks(
                context,
                user_id,
                &tid,
                client_id,
                PendingStepUpKind::AgentWrite,
            )
            .await;
        }
        info!(user_id = %user_id, client_id, grant_id = %stored, "Agent-write grant recorded");
        Ok(stored)
    }

    /// Store `write_grant` as its binding says: binding A alone, B2 under
    /// the live read grant, B1 with the read grant it arrives beside.
    /// Returns the id the code is to name.
    async fn store_by_binding(
        context: &OAuth2Context,
        binding: Binding<'_>,
        write_grant: OAuthClientGrant,
        user_id: Uuid,
        now: Timestamp,
    ) -> Result<String, OAuth2Error> {
        let failed = |e: AppError| {
            error!(user_id = %user_id, client_id = binding.client_id, error = %e, "Failed to record an agent-write grant");
            OAuth2Error::server_error(CONSENT_NOT_RECORDED)
        };
        let checked = binding.checked;
        match (binding.write.sender_constraint(), checked.details.as_ref()) {
            (SenderConstraint::Dpop, _) => Self::store_profile_grant(context, &write_grant)
                .await
                .map_err(failed),
            (SenderConstraint::None, None) => {
                Self::store_write_child(context, write_grant, &checked.scope, now).await
            }
            (SenderConstraint::None, Some(details)) => {
                let tid = write_grant.tenant_id.clone();
                let read = ApprovedGrant {
                    client_id: binding.client_id,
                    scope: &OAuth2AuthorizationServer::granted_scope(
                        checked,
                        AdminAccess::Withheld,
                    ),
                    details: Some(details),
                    consent_version: binding.read_digest.unwrap_or_default(),
                    consent_locale: binding.text.lang().to_owned(),
                    zone: binding.zone,
                    approval: GrantApproval::by_user(),
                };
                Self::store_package(context, &read, &write_grant, user_id, &tid)
                    .await
                    .map_err(failed)
            }
        }
    }

    /// Binding A: store `grant`, replacing the client's live agent-write
    /// grant when it holds one. Returns its id.
    async fn store_profile_grant(
        context: &OAuth2Context,
        grant: &OAuthClientGrant,
    ) -> AppResult<String> {
        let live = context
            .oauth2_server
            .find_active_client_grant(
                &grant.user_id,
                &grant.tenant_id,
                &grant.client_id,
                AGENT_WRITE_SCOPE,
            )
            .await?;
        let approval = GrantApproval::by_user();
        match live {
            Some(live) => {
                context
                    .oauth2_server
                    .replace_client_grant(&live.id, grant, &approval)
                    .await
            }
            None => {
                context
                    .oauth2_server
                    .store_client_grant(grant, &approval)
                    .await
            }
        }
    }

    /// Binding B2: store `grant` as the write child of the client's live
    /// read grant, which must hold every scope the request asks (`scope`).
    /// Returns the parent's id, the grant the code names.
    async fn store_write_child(
        context: &OAuth2Context,
        grant: OAuthClientGrant,
        scope: &str,
        now: Timestamp,
    ) -> Result<String, OAuth2Error> {
        let client_id = grant.client_id.clone();
        let failed = |e: AppError| {
            error!(client_id = %client_id, error = %e, "Failed to record an agent-write child");
            OAuth2Error::server_error(CONSENT_NOT_RECORDED)
        };
        let parent = Self::authorization_server(context)
            .live_read_parent(&grant.user_id, &grant.tenant_id, &grant.client_id, now)
            .await
            .map_err(failed)?
            .ok_or_else(|| {
                OAuth2Error::invalid_authorization_details(AGENT_WRITE_NEEDS_A_PACKAGE)
            })?;
        let held: Vec<&str> = parent.scope.split_whitespace().collect();
        if !scope.split_whitespace().all(|asked| held.contains(&asked)) {
            return Err(OAuth2Error::access_denied(AGENT_WRITE_WIDER_SCOPE));
        }
        Self::store_write_child_under(context, grant, &parent.id)
            .await?
            .ok_or_else(|| {
                OAuth2Error::invalid_authorization_details(AGENT_WRITE_NEEDS_A_PACKAGE)
            })?;
        Ok(parent.id)
    }

    /// Store `grant` as the write child of read grant `parent_id`, approved
    /// by the athlete: the hosted screen's binding B2, and an ask answered in
    /// the Dravr app (carnet#1833). Returns the child's id; `None` when the
    /// parent is no longer live, so nothing was stored.
    ///
    /// # Errors
    /// `server_error` when the child cannot be written.
    pub(super) async fn store_write_child_under(
        context: &OAuth2Context,
        grant: OAuthClientGrant,
        parent_id: &str,
    ) -> Result<Option<String>, OAuth2Error> {
        let client_id = grant.client_id.clone();
        let child = WriteChildGrant {
            grant,
            parent_grant_id: parent_id.to_owned(),
        };
        context
            .oauth2_server
            .store_write_child_grant(&child, &GrantApproval::by_user())
            .await
            .map_err(|e| {
                error!(client_id = %client_id, error = %e, "Failed to record an agent-write child");
                OAuth2Error::server_error(CONSENT_NOT_RECORDED)
            })
    }

    /// Delete the athlete's pending asks of `kind` from `client_id` in
    /// `tenant_id`, a child of that kind now answering them (carnet#1833).
    /// A failure is logged and never fails the approval that stored it: an
    /// ask the list still shows is refused as moot when answered.
    pub(super) async fn answer_asks(
        context: &OAuth2Context,
        user_id: Uuid,
        tenant_id: &str,
        client_id: &str,
        kind: PendingStepUpKind,
    ) {
        if let Err(e) = context
            .pending_step_ups
            .delete_pending_step_ups_for_client(&user_id.to_string(), tenant_id, client_id, kind)
            .await
        {
            warn!(user_id = %user_id, client_id, kind = kind.as_str(), error = %e, "The app's answered asks were not deleted");
        }
    }

    /// Binding B1: store the read grant `read` approves and `write` as its
    /// write child, in one transaction. Returns the read grant's id.
    async fn store_package(
        context: &OAuth2Context,
        read: &ApprovedGrant<'_>,
        write: &OAuthClientGrant,
        user_id: Uuid,
        tenant_id: &str,
    ) -> AppResult<String> {
        let parent = read_grant_row(read, user_id, tenant_id, Timestamp::now())?;
        let replaces = Self::grant_to_replace(context, &parent, read.details).await?;
        context
            .oauth2_server
            .store_package_grant(&parent, replaces.as_deref(), write, &read.approval)
            .await
    }

    /// `checked` with a write step-up resolved over the client's live write
    /// child, for `user_id` signed in
    /// ([`OAuth2AuthorizationServer::over_live_write_child`]): what the
    /// consent screen shows and the approval mints. Without a tenant to read
    /// the child in, `checked` as it is; the approval then refuses.
    ///
    /// # Errors
    /// As [`OAuth2AuthorizationServer::over_live_write_child`].
    pub(super) async fn over_live_write_child(
        context: &OAuth2Context,
        checked: CheckedAuthorization,
        request: &AuthorizeRequest,
        user_id: Uuid,
        tenant_id: Option<String>,
    ) -> Result<CheckedAuthorization, OAuth2Error> {
        let Some(tid) = Self::resolve_grant_tenant(context, user_id, tenant_id).await else {
            return Ok(checked);
        };
        Self::authorization_server(context)
            .over_live_write_child(checked, request, user_id, &tid)
            .await
    }
}

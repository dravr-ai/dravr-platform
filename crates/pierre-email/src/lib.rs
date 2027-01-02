// ABOUTME: Email sending via the Resend API
// ABOUTME: Provides transactional email delivery for password reset codes and notifications
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Email
//!
//! Resend-backed transactional email service for the Pierre platform. Exposes
//! [`ResendEmailService`] for sending password-reset codes, lifecycle notifications,
//! and other transactional emails. Templates live in the [`templates`] submodule.

/// The account-security email, worded by the caller (carnet#1849).
pub mod security_notice;
/// HTML email templates for transactional and lifecycle emails
pub mod templates;
/// The What's New email: design B as table HTML and plain text (carnet#2017).
pub mod whats_new;

use dravr_tronc::notifications::{ResendBody, ResendClient, ResendEmail};
use pierre_core::errors::{AppError, AppResult};
use reqwest::Client;
use security_notice::SecurityNoticeEmail;
use std::fmt;
use templates::CoachAccessOrigin;
use tracing::{debug, info, warn};

/// Subject line of the password-reset code email.
pub const SUBJECT_PASSWORD_RESET: &str = "Your password reset code";
/// Subject line of the "registration received, pending approval" email.
pub const SUBJECT_REGISTRATION_PENDING: &str = "Welcome to Dravr — account pending review";
/// Subject line of the email to the owner of an address typed in the sign-up form again.
pub const SUBJECT_ACCOUNT_EXISTS: &str = "You already have a Dravr account";
/// Subject line of the account-approved email.
pub const SUBJECT_REGISTRATION_APPROVED: &str = "Your Dravr account is approved";
/// Subject line of the channel-linking verification code email.
///
/// Named constants because a subject is user-visible brand surface: as inline
/// literals they escaped the rebrand pass, and this one shipped the internal
/// codename to every user who linked a chat channel until 2026-08.
pub const SUBJECT_CHANNEL_LINKING_CODE: &str = "Your Dravr verification code";
/// Subject line for the post-registration address-confirmation email.
pub const SUBJECT_EMAIL_VERIFICATION: &str = "Confirm your email for Dravr";

/// Subject line for the dravr.ai docs sign-in link.
pub const SUBJECT_WEBSITE_SIGN_IN: &str = "Your sign-in link for the Dravr docs";

/// Subject line for the admin-sent invitation.
pub const SUBJECT_INVITATION: &str = "You're invited to Dravr";

/// Subject line for an admin's coach-seat invitation (carnet#1524).
pub const SUBJECT_COACH_SEAT_INVITATION: &str = "Your Dravr coach seat is ready";

/// Subject line of the admin email announcing a coach-access request a
/// coach asked for.
pub const SUBJECT_COACH_ACCESS_REQUESTED: &str = "Dravr: a coach is asking for coach access";
/// Subject line of the admin email announcing a coach-access request filed
/// for a coach from the Intervals.icu roster of a key they linked.
pub const SUBJECT_COACH_ACCESS_FILED: &str =
    "Dravr: a coach-access request was filed from an Intervals.icu roster";

/// Subject line of the email telling a coach their coach-access request was
/// granted.
pub const SUBJECT_COACH_ACCESS_GRANTED: &str = "Your Dravr coach access is on";
/// Subject line of the email telling a coach their coach-access request was
/// declined.
pub const SUBJECT_COACH_ACCESS_DECLINED: &str = "Your Dravr coach access request was declined";

/// Subject line of the admin email announcing a sign-up awaiting approval.
pub const SUBJECT_SIGNUP_AWAITING_APPROVAL: &str = "Dravr: a new account is waiting for approval";

/// Email service backed by the Resend transactional email API.
///
/// Sends through dravr-tronc's [`ResendClient`], the one Resend send path the
/// process has: tronc's alert mailer shares the same `RESEND_API_KEY` and the
/// same `429` retry policy (wait out the advertised reset, bounded).
pub struct ResendEmailService {
    /// The Resend client, over the connection pool its builder named
    client: ResendClient,
    /// Sender email address (e.g., "Dravr <no-reply@dravr.ai>")
    from_email: String,
}

impl fmt::Debug for ResendEmailService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResendEmailService")
            .field("from_email", &self.from_email)
            .finish_non_exhaustive()
    }
}

impl ResendEmailService {
    /// Create a Resend email service sending as `from_email` over `http`.
    ///
    /// The caller names the HTTP client, as dravr-tronc's `ResendClient`
    /// asks its own caller to: the server hands it the shared API connection
    /// pool. Resend's own endpoint is dravr-tronc's;
    /// [`Self::try_with_api_origin`] points it at a stand-in instead, which a
    /// test or a local run's `RESEND_API_ORIGIN` names.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when `api_key` is empty.
    pub fn try_new(http: Client, api_key: String, from_email: String) -> AppResult<Self> {
        let client = ResendClient::new(http, api_key)
            .map_err(|e| AppError::config(format!("Resend email service: {e}")))?;
        Ok(Self { client, from_email })
    }

    /// [`Self::try_new`] calling the Resend API at `api_origin` instead of
    /// Resend's own, a scheme and authority such as `http://127.0.0.1:4010`:
    /// a stand-in that records what would have been sent.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when `api_key` is empty.
    pub fn try_with_api_origin(
        http: Client,
        api_key: String,
        from_email: String,
        api_origin: &str,
    ) -> AppResult<Self> {
        let client = ResendClient::with_api_origin(http, api_key, api_origin)
            .map_err(|e| AppError::config(format!("Resend email service: {e}")))?;
        Ok(Self { client, from_email })
    }

    /// Send an account-security email (carnet#1849), worded by the caller in
    /// the reader's language.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_security_notice(
        &self,
        to: &str,
        email: &SecurityNoticeEmail,
    ) -> AppResult<()> {
        let html = security_notice::security_notice_html(email);
        self.send_email(to, &email.subject, &html).await
    }

    /// Send an email via the Resend API
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP request to Resend fails or returns a
    /// non-success status that retrying a `429` did not cure.
    async fn send_email(&self, to: &str, subject: &str, html_body: &str) -> AppResult<()> {
        let email = ResendEmail {
            from: self.from_email.clone(),
            to: vec![to.to_owned()],
            subject: subject.to_owned(),
            body: ResendBody::Html(html_body.to_owned()),
        };
        // The recipient is PII, so only DEBUG carries it; INFO and WARN name the
        // message by subject, and the caller's own log names the user by id.
        // `resend_id` is the key Resend's dashboard lists this email under; it is
        // left off the event when Resend's success answer carried no readable id.
        debug!(to, subject, "Sending email via Resend");
        match self.client.send_with_receipt(&email).await {
            Ok(receipt) => {
                info!(
                    subject,
                    resend_id = receipt.id.as_deref(),
                    "Email sent successfully via Resend"
                );
                Ok(())
            }
            Err(e) => {
                warn!(subject, error = %e, "Resend email send failed");
                Err(AppError::internal(format!(
                    "Failed to send email via Resend: {e}"
                )))
            }
        }
    }

    /// Send a password reset code email
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_password_reset_code(&self, to: &str, code: &str) -> AppResult<()> {
        let html = templates::password_reset_code_html(code);
        self.send_email(to, SUBJECT_PASSWORD_RESET, &html).await
    }

    /// Send a "registration received, pending approval" email
    ///
    /// Delivered immediately after self-registration when the account lands
    /// in Pending status. Lets the user know that an admin will review the
    /// account and that a follow-up email will arrive on approval.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_registration_pending(
        &self,
        to: &str,
        display_name: Option<&str>,
    ) -> AppResult<()> {
        let html = templates::registration_pending_html(display_name);
        self.send_email(to, SUBJECT_REGISTRATION_PENDING, &html)
            .await
    }

    /// Send a "you already have an account" email
    ///
    /// Delivered to the owner of an address the sign-up form was given while
    /// an account already holds it, since the form itself does not say so.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_account_exists(
        &self,
        to: &str,
        display_name: Option<&str>,
        sign_in_url: Option<&str>,
    ) -> AppResult<()> {
        let html = templates::account_exists_html(display_name, sign_in_url);
        self.send_email(to, SUBJECT_ACCOUNT_EXISTS, &html).await
    }

    /// Send a "your account has been approved" email
    ///
    /// Delivered after an admin approves a pending registration, or after
    /// auto-approval during registration. When a `sign_in_url` is provided
    /// the email renders a call-to-action button; otherwise it falls back
    /// to a plain notice.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_registration_approved(
        &self,
        to: &str,
        display_name: Option<&str>,
        sign_in_url: Option<&str>,
    ) -> AppResult<()> {
        let html = templates::registration_approved_html(display_name, sign_in_url);
        self.send_email(to, SUBJECT_REGISTRATION_APPROVED, &html)
            .await
    }

    /// Send the post-registration address-confirmation email.
    ///
    /// `verify_url` carries a single-use `<selector>.<verifier>` token;
    /// `ttl_minutes` is rendered into the copy so the expiry is stated rather
    /// than discovered when the link stops working.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_email_verification(
        &self,
        to: &str,
        display_name: Option<&str>,
        verify_url: &str,
        ttl_minutes: i64,
    ) -> AppResult<()> {
        let html = templates::email_verification_html(display_name, verify_url, ttl_minutes);
        self.send_email(to, SUBJECT_EMAIL_VERIFICATION, &html).await
    }

    /// Send the magic link that opens the members part of the dravr.ai docs.
    ///
    /// `sign_in_url` carries a single-use token and lands on the website's
    /// callback; `ttl_minutes` is rendered into the copy.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_website_sign_in_link(
        &self,
        to: &str,
        sign_in_url: &str,
        ttl_minutes: i64,
    ) -> AppResult<()> {
        let html = templates::website_sign_in_html(sign_in_url, ttl_minutes);
        self.send_email(to, SUBJECT_WEBSITE_SIGN_IN, &html).await
    }

    /// Send an invitation carrying its single-use accept link.
    ///
    /// `accept_url` opens the app's accept page with the invitation token,
    /// where the invitee chooses their own password; `ttl_days` is rendered
    /// into the copy.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_invitation(
        &self,
        to: &str,
        accept_url: &str,
        ttl_days: i64,
    ) -> AppResult<()> {
        let html = templates::invitation_html(accept_url, ttl_days);
        self.send_email(to, SUBJECT_INVITATION, &html).await
    }

    /// Send a coach-seat invitation carrying its single-use accept link
    /// (carnet#1524): the account it creates already holds coach access.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_coach_seat_invitation(
        &self,
        to: &str,
        accept_url: &str,
        ttl_days: i64,
    ) -> AppResult<()> {
        let html = templates::coach_seat_invitation_html(accept_url, ttl_days);
        self.send_email(to, SUBJECT_COACH_SEAT_INVITATION, &html)
            .await
    }

    /// Tell an admin that a coach-access request opened (carnet#738):
    /// one the coach asked for, or one filed for them from their
    /// Intervals.icu roster, as `origin` says.
    ///
    /// `review_url` links to the admin console queue; without one the email
    /// names where to find it.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_coach_access_requested(
        &self,
        to: &str,
        requester_email: &str,
        requester_name: Option<&str>,
        group_name: Option<&str>,
        review_url: Option<&str>,
        origin: CoachAccessOrigin,
    ) -> AppResult<()> {
        let html = templates::coach_access_requested_html(
            requester_email,
            requester_name,
            group_name,
            review_url,
            origin,
        );
        let subject = match origin {
            CoachAccessOrigin::Asked => SUBJECT_COACH_ACCESS_REQUESTED,
            CoachAccessOrigin::IntervalsIcuRoster { .. } => SUBJECT_COACH_ACCESS_FILED,
        };
        self.send_email(to, subject, &html).await
    }

    /// Tell a coach their coach-access request was granted (carnet#1521),
    /// naming the groups the grant made them the coach of and linking their
    /// coach Home when `coach_home_url` is given.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_coach_access_granted(
        &self,
        to: &str,
        display_name: Option<&str>,
        group_names: &[String],
        coach_home_url: Option<&str>,
    ) -> AppResult<()> {
        let html = templates::coach_access_granted_html(display_name, group_names, coach_home_url);
        self.send_email(to, SUBJECT_COACH_ACCESS_GRANTED, &html)
            .await
    }

    /// Tell a coach their coach-access request was declined (carnet#1521),
    /// with the admin's reason when one was given, and where they can
    /// ask again when `ask_again_url` is given.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_coach_access_declined(
        &self,
        to: &str,
        display_name: Option<&str>,
        reason: Option<&str>,
        ask_again_url: Option<&str>,
    ) -> AppResult<()> {
        let html = templates::coach_access_declined_html(display_name, reason, ask_again_url);
        self.send_email(to, SUBJECT_COACH_ACCESS_DECLINED, &html)
            .await
    }

    /// Tell an admin that a new account is waiting for approval
    /// (carnet#1056). The Slack ping can be silenced by an outage, a bot
    /// dropped from the room or a renamed channel; this email cannot.
    ///
    /// `review_url` links to the console's user list; without one the email
    /// names where to find it.
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_signup_awaiting_approval(
        &self,
        to: &str,
        applicant_email: &str,
        applicant_name: Option<&str>,
        review_url: Option<&str>,
    ) -> AppResult<()> {
        let html =
            templates::signup_awaiting_approval_html(applicant_email, applicant_name, review_url);
        self.send_email(to, SUBJECT_SIGNUP_AWAITING_APPROVAL, &html)
            .await
    }

    /// Send a channel linking verification code email
    ///
    /// # Errors
    ///
    /// Returns an error if email delivery fails.
    pub async fn send_channel_linking_code(
        &self,
        to: &str,
        code: &str,
        channel_name: &str,
    ) -> AppResult<()> {
        let html = templates::channel_linking_code_html(code, channel_name);
        self.send_email(to, SUBJECT_CHANNEL_LINKING_CODE, &html)
            .await
    }
}

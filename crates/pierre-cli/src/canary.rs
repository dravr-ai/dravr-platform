// ABOUTME: Credential-login canary: signs a dedicated account in through the deployed session-read service
// ABOUTME: Classifies the first decision point so a provider-side login regression surfaces before an athlete meets it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Credential-login canary (carnet#1078).
//!
//! From about 2026-10-09 until 2026-10-16 no new athlete could connect Garmin:
//! Garmin put a captcha in front of the sign-in and the service waited out its
//! whole budget behind it (carnet#1035). The only signal was athletes failing.
//! This canary runs the path an athlete takes — the platform's own
//! [`SciotteClient::login_with_credentials`] against the deployed service, its
//! flags and its egress — with a dedicated account, and stops at the first
//! decision point. It never answers a code: a flow parked on one expires on the
//! service's pending-login timer, and a session the login creates is deleted.

use dravr_sciotte::client::{ClientError, SciotteClient, StatusCode};
use dravr_sciotte::wire::{LoginMethod, LoginOutcome, SESSION_EXPIRED};
use pierre_core::errors::AppError;
use serde_json::{json, Value};
use tracing::warn;

/// Why a canary login failed at the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailReason {
    /// The provider put a challenge (a captcha) in front of the login.
    Captcha,
    /// The provider gave no answer after the password was submitted.
    Stall,
    /// The provider refused the credentials.
    Rejected,
}

impl FailReason {
    /// The reason as the verdict line names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Captcha => "captcha",
            Self::Stall => "stall",
            Self::Rejected => "rejected",
        }
    }
}

/// What one canary login came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanaryVerdict {
    /// The provider let the login through to its next step.
    Pass {
        /// The step the login reached: `otp_required`, `two_factor_choice`,
        /// `number_match` or `authenticated`.
        step: &'static str,
    },
    /// The provider stopped the login.
    Fail {
        /// Why.
        reason: FailReason,
        /// The service's or the provider's own words, when there were any.
        detail: String,
    },
    /// The service could not be asked, or the job is not configured to ask
    /// it: nothing is known about the provider.
    Infra {
        /// What went wrong reaching or configuring the service.
        detail: String,
    },
}

impl CanaryVerdict {
    /// The verdict of a job that could not start (`why` is its
    /// configuration error): it still prints a line, so the alert that reads
    /// the verdict sees a run that never asked the provider.
    #[must_use]
    pub fn unconfigured(why: &AppError) -> Self {
        Self::Infra {
            detail: why.message.clone(),
        }
    }

    /// The verdict as the one JSON line the canary prints.
    #[must_use]
    pub fn to_json(&self, provider: &str) -> Value {
        match self {
            Self::Pass { step } => json!({"provider": provider, "verdict": "pass", "step": step}),
            Self::Fail { reason, detail } => json!({
                "provider": provider, "verdict": "fail", "reason": reason.as_str(), "detail": detail
            }),
            Self::Infra { detail } => {
                json!({"provider": provider, "verdict": "infra", "detail": detail})
            }
        }
    }
}

/// Sign `email` in to `provider` through `client` and classify the first
/// decision point.
///
/// The login is always cold (`prior_session` is `None`): a remembered device
/// would measure something an athlete connecting for the first time never
/// gets. A session the login creates is deleted before returning.
pub async fn run_login_canary(
    client: &SciotteClient,
    provider: &str,
    email: &str,
    password: &str,
) -> CanaryVerdict {
    let result = client
        .login_with_credentials(email, password, LoginMethod::Email, provider, None)
        .await;
    if let Ok(LoginOutcome::Authenticated { session_id, .. }) = &result {
        if let Err(e) = client.delete_session(session_id).await {
            warn!(error = %e, "canary could not delete the session its login created");
        }
    }
    classify(result)
}

/// The verdict a login step's result comes to.
fn classify(result: Result<LoginOutcome, ClientError>) -> CanaryVerdict {
    match result {
        Ok(LoginOutcome::OtpRequired { .. }) => CanaryVerdict::Pass {
            step: "otp_required",
        },
        Ok(LoginOutcome::TwoFactorChoice { .. }) => CanaryVerdict::Pass {
            step: "two_factor_choice",
        },
        Ok(LoginOutcome::NumberMatch { .. }) => CanaryVerdict::Pass {
            step: "number_match",
        },
        Ok(LoginOutcome::Authenticated { .. }) => CanaryVerdict::Pass {
            step: "authenticated",
        },
        Ok(LoginOutcome::Failed { reason }) => CanaryVerdict::Fail {
            reason: FailReason::Rejected,
            detail: reason,
        },
        Err(ClientError::LoginChallenge { message, .. }) => CanaryVerdict::Fail {
            reason: FailReason::Captcha,
            detail: message.unwrap_or_default(),
        },
        // The service answers `401 session_expired` on a credential login that
        // got no answer after the password was submitted (and, before the
        // service's v0.26, on one that exhausted its whole budget). The client names
        // that marker only on a read, so on a login it arrives as `Unexpected`.
        Err(ClientError::Unexpected { status, body, .. })
            if status == StatusCode::UNAUTHORIZED
                && body.get("error").and_then(Value::as_str) == Some(SESSION_EXPIRED) =>
        {
            CanaryVerdict::Fail {
                reason: FailReason::Stall,
                detail: body
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }
        }
        // The canary asks for no takeover, so a parked one, or any step this
        // build does not know, is the service answering outside the contract.
        // Named by its status alone: a parked step's flow id binds a browser.
        Ok(other) => CanaryVerdict::Infra {
            detail: format!(
                "the login answered a step the canary did not ask for: {}",
                serde_json::to_value(&other)
                    .ok()
                    .and_then(|step| step
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_owned))
                    .unwrap_or_default()
            ),
        },
        Err(other) => CanaryVerdict::Infra {
            detail: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_test_support::monitoring_contract;

    /// The deployment's Garmin canary alert reads the verdict line's fields
    /// by name (the monitoring contract lists them, dravr-chantier holds the
    /// terraform to it): a refused login carries every one, and a run that
    /// never asked the provider every one but the provider's reason.
    #[test]
    fn a_failing_verdict_carries_every_field_the_alert_reads() {
        let fields = monitoring_contract::values("alert.sciotte_login_canary_failed.extract");
        assert!(!fields.is_empty(), "the contract lists the alert's fields");
        let fail = CanaryVerdict::Fail {
            reason: FailReason::Captcha,
            detail: "captcha in front of the sign-in".to_owned(),
        }
        .to_json("garmin");
        for field in &fields {
            assert!(
                fail.get(*field).is_some_and(|v| !v.is_null()),
                "a refused login's verdict line lacks `{field}` the alert reads: {fail}"
            );
        }
        let infra = CanaryVerdict::Infra {
            detail: "no response".to_owned(),
        }
        .to_json("garmin");
        for field in fields.iter().filter(|f| **f != "reason") {
            assert!(
                infra.get(*field).is_some_and(|v| !v.is_null()),
                "an unreachable service's verdict line lacks `{field}` the alert reads: {infra}"
            );
        }
        assert!(
            infra.get("reason").is_none(),
            "a run that never asked the provider names no provider reason: {infra}"
        );
    }

    /// A job missing its account or its service still prints its verdict,
    /// naming what it lacks, so the alert sees a run that never asked.
    #[test]
    fn a_job_that_cannot_start_prints_an_infra_verdict_naming_why() {
        let why = AppError::config("SCIOTTE_CANARY_EMAIL is not set");
        assert_eq!(
            CanaryVerdict::unconfigured(&why).to_json("garmin"),
            json!({
                "provider": "garmin", "verdict": "infra",
                "detail": "SCIOTTE_CANARY_EMAIL is not set"
            })
        );
    }

    #[test]
    fn the_verdict_line_names_the_provider_the_verdict_and_its_reason() {
        let fail = CanaryVerdict::Fail {
            reason: FailReason::Captcha,
            detail: "captcha in front of the sign-in".to_owned(),
        };
        assert_eq!(
            fail.to_json("garmin"),
            json!({
                "provider": "garmin", "verdict": "fail", "reason": "captcha",
                "detail": "captcha in front of the sign-in"
            })
        );
        let pass = CanaryVerdict::Pass {
            step: "number_match",
        };
        assert_eq!(
            pass.to_json("garmin"),
            json!({"provider": "garmin", "verdict": "pass", "step": "number_match"})
        );
        let infra = CanaryVerdict::Infra {
            detail: "no response".to_owned(),
        };
        assert_eq!(
            infra.to_json("garmin"),
            json!({"provider": "garmin", "verdict": "infra", "detail": "no response"})
        );
    }
}

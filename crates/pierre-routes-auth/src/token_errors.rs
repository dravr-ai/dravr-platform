// ABOUTME: The RFC 6749 §5.2 error bodies the password and refresh-token grant answers with
// ABOUTME: A refusal is a 400 the client can act on, an account refusal naming its reason; a server fault is a 500 server_error
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use pierre_auth::dto::auth::{AccessDeniedReason, OAuth2ErrorResponse};
use pierre_core::errors::{AppError, ErrorCode};

/// An RFC 6749 §5.2 error body for a request the handler refused before any
/// grant ran.
pub(crate) fn oauth2_error(error: &str, description: &str) -> Response {
    let error_response = OAuth2ErrorResponse {
        error: error.to_owned(),
        error_description: Some(description.to_owned()),
        reason: None,
    };
    (StatusCode::BAD_REQUEST, Json(error_response)).into_response()
}

/// The token response for a grant that failed.
///
/// A refused credential or account is a 400 naming the refusal; a refused
/// account is `access_denied` with a `reason` naming its state, so the app
/// can tell a suspension (the sign-in is kept) from an ended session. A
/// server fault is a 500 `server_error`, so a client retries rather than
/// discards a session that is still good, and the database or signer detail
/// stays in the log.
pub(crate) fn grant_error_response(e: AppError) -> Response {
    let (error_code, reason) = match e.code {
        ErrorCode::AuthInvalid | ErrorCode::AuthRequired | ErrorCode::AuthExpired => {
            ("invalid_grant", None)
        }
        ErrorCode::AccountSuspended => {
            ("access_denied", Some(AccessDeniedReason::AccountSuspended))
        }
        ErrorCode::AccountPending => ("access_denied", Some(AccessDeniedReason::AccountPending)),
        ErrorCode::PermissionDenied => {
            ("access_denied", Some(AccessDeniedReason::PermissionDenied))
        }
        ErrorCode::LegalAcceptanceRequired => (
            "access_denied",
            Some(AccessDeniedReason::LegalAcceptanceRequired),
        ),
        ErrorCode::InvalidInput | ErrorCode::InvalidFormat => ("invalid_request", None),
        _ if e.is_server_fault() => ("server_error", None),
        // Anything else the caller brought (the account behind a refresh
        // token is gone) is a grant this server will not honour.
        _ => ("invalid_grant", None),
    };
    let (status, error_desc) = if e.is_server_fault() {
        (StatusCode::INTERNAL_SERVER_ERROR, e.sanitized_message())
    } else {
        (StatusCode::BAD_REQUEST, e.message)
    };
    let error_response = OAuth2ErrorResponse {
        error: error_code.to_owned(),
        error_description: Some(error_desc),
        reason,
    };
    (status, Json(error_response)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body;
    use pierre_core::models::LegalRequirement;
    use serde_json::{json, Value};

    async fn body_of(e: AppError) -> (StatusCode, Value) {
        let response = grant_error_response(e);
        let status = response.status();
        let bytes = body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        (
            status,
            serde_json::from_slice(&bytes).expect("body is JSON"),
        )
    }

    #[tokio::test]
    async fn an_account_refusal_is_access_denied_naming_its_reason() {
        for (error, reason) in [
            (
                AppError::account_suspended("Your account has been suspended"),
                "account_suspended",
            ),
            (
                AppError::account_pending("Your account awaits approval"),
                "account_pending",
            ),
            (
                AppError::new(
                    ErrorCode::PermissionDenied,
                    "This account may not sign in to this app",
                ),
                "permission_denied",
            ),
        ] {
            let (status, body) = body_of(error).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"], json!("access_denied"), "{body}");
            assert_eq!(body["reason"], json!(reason), "{body}");
        }
    }

    #[tokio::test]
    async fn a_refusal_that_is_not_the_accounts_carries_no_reason() {
        for error in [
            AppError::auth_invalid("Invalid or expired refresh token"),
            AppError::invalid_input("bad"),
            AppError::database("connection reset"),
        ] {
            let (_, body) = body_of(error).await;
            assert!(body.get("reason").is_none(), "{body}");
        }
    }

    #[tokio::test]
    async fn a_legal_refusal_is_access_denied_naming_where_to_accept() {
        let refusal =
            AppError::legal_acceptance_required(LegalRequirement::CURRENT, "https://app.example");
        let (status, body) = body_of(refusal).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "bug: an account the gate refused is the caller's, never a server fault"
        );
        assert_eq!(
            body["reason"],
            json!("legal_acceptance_required"),
            "bug: the app keeps the session only when it reads why: {body}"
        );
        assert!(
            body["error_description"]
                .as_str()
                .is_some_and(|description| description.contains("https://app.example")),
            "bug: the refusal names where to accept: {body}"
        );
    }
}

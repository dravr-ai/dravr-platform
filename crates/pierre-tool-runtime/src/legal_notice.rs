// ABOUTME: The note a tool result carries while its caller's account owes the Terms without being refused for them
// ABOUTME: Added at the executor to MCP and A2A results that served the athlete's data, naming the app where they accept (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Asking an existing account from another app (carnet#1081, phase C).
//!
//! An account created before the Terms were required is asked to accept them
//! and never refused (`ask_only`). A person who reaches Dravr only through an
//! MCP client or an A2A agent sees neither the app's notice nor a chat card,
//! so a result their client turns into a reply says it in [`LEGAL_NOTICE_KEY`].
//!
//! **Security: the note links the web app, never a link minted for the
//! person.** A tool result is read by a third party's model and host, and a
//! minted accept link records an agreement in the person's name. The app asks
//! them once they sign in.

use pierre_services::passkey_enrolment;
use serde_json::{json, Map, Value};
use tracing::warn;
use uuid::Uuid;

use crate::ai_view::attach_notes;
use crate::protocol::types::UniversalResponse;
use crate::runtime::ToolRuntime;

/// Key of the note. A wire value MCP clients and A2A agents parse.
const LEGAL_NOTICE_KEY: &str = "_legal_notice";

/// What the note says, for a reader that does read prose.
const LEGAL_NOTICE: &str = "This account has not agreed to Dravr's Terms and Privacy Policy yet. \
    Nothing is blocked. The person can read them and agree by signing in to Dravr at accept_url; \
    mention it once, after answering what they asked.";

/// Note on `response` that `caller`'s account owes the Terms, when it is
/// asked rather than refused. An unreadable acceptance notes nothing: the
/// result stands, and the next call reads it again.
pub(crate) async fn note_owed_terms(
    runtime: &dyn ToolRuntime,
    caller: Uuid,
    response: &mut UniversalResponse,
) {
    let asked = runtime
        .repos()
        .legal_acceptances
        .legal_status(caller)
        .await
        .map_err(|e| warn!(error = %e, "Terms notice: the acceptance is unreadable"))
        .is_ok_and(|status| status.ask_only);
    if asked {
        attach_notes(
            response,
            notice(&passkey_enrolment::app_url(runtime.config())),
        );
    }
}

/// The note, naming `accept_url` as where the person accepts.
fn notice(accept_url: &str) -> Map<String, Value> {
    let mut notes = Map::new();
    notes.insert(
        LEGAL_NOTICE_KEY.to_owned(),
        json!({
            "terms_accepted": false,
            "blocked": false,
            "accept_url": accept_url,
            "note": LEGAL_NOTICE,
        }),
    );
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_rides_beside_what_the_tool_returned() {
        let mut served = UniversalResponse {
            success: true,
            result: Some(json!({ "activities": [{ "distance_km": 21.1 }] })),
            error: None,
            metadata: None,
        };
        attach_notes(&mut served, notice("https://app.example.com"));

        let result = served.result.unwrap();
        assert_eq!(
            result["activities"][0]["distance_km"], 21.1,
            "bug: the note displaced what the tool returned: {result}"
        );
        let note = &result[LEGAL_NOTICE_KEY];
        assert_eq!(note["blocked"], false, "bug: the note reads as a refusal");
        assert_eq!(
            note["accept_url"], "https://app.example.com",
            "bug: the note must name the app and carry no token: {note}"
        );
    }
}

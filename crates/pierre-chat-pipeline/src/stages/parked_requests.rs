// ABOUTME: Lifts the model's dravr-parked fence out of a reply: what the athlete asked for that the walk defers
// ABOUTME: The guided walk keeps it and its wrap-up offers it back; the fence is stripped on every turn

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Parked requests (carnet#1938).
//!
//! An interview walk owns its turns: it asks its question, and it does not
//! build a plan or run an analysis while it runs (carnet#1008). An athlete
//! who asks for one mid-walk is told the agent will come back to it once the
//! walk ends. The walk's directive has the agent close that reply on a fenced
//! block naming the request in a few words:
//!
//! ````text
//! ```dravr-parked
//! a plan for next season
//! ```
//! ````
//!
//! Post-processing lifts every such fence out of the reply, on every surface
//! and every kind of turn, so the block is never shown, stored or verified as
//! the agent's words. Only a guided walk's probe turn keeps what it named
//! (`onboarding::record_delivered_probe`): the walk's wrap-up then offers it
//! back, and the turn after it is told the request is owed.

use tracing::debug;

use super::viz_blocks::next_fence;

/// Info string that marks a fenced block as a parked request.
pub(super) const FENCE_INFO: &str = "dravr-parked";

/// A reply with its parked-request fences lifted out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParkedRequests {
    /// The reply without any `dravr-parked` fence, trimmed when one was cut.
    pub text: String,
    /// The requests the fences name, in order. Each is one non-blank line;
    /// `OnboardingState::with_parked_request` flattens, caps, deduplicates
    /// and bounds them when a walk keeps them.
    pub requests: Vec<String>,
}

/// Lift every `dravr-parked` fence out of `reply`: the text without them, and
/// the requests they name.
pub(crate) fn lift_parked_requests(reply: &str) -> ParkedRequests {
    let untouched = || ParkedRequests {
        text: reply.to_owned(),
        requests: Vec::new(),
    };
    if !reply.contains(FENCE_INFO) {
        return untouched();
    }
    let mut text = String::with_capacity(reply.len());
    let mut requests = Vec::new();
    let mut rest = reply;
    let mut found = false;
    while let Some(fence) = next_fence(rest, FENCE_INFO) {
        found = true;
        text.push_str(&rest[..fence.start]);
        requests.extend(requests_in(fence.body));
        rest = &rest[fence.end..];
    }
    if !found {
        return untouched();
    }
    text.push_str(rest);
    ParkedRequests {
        text: text.trim().to_owned(),
        requests,
    }
}

/// The requests one fence's body names: one request per line, the shape the
/// walk directive teaches, or a JSON array of strings, the shape the
/// quick-reply fence taught the model. A body that opens like an array but
/// does not parse as one is read line by line (logged).
fn requests_in(body: &str) -> Vec<String> {
    let body = body.trim();
    let as_lines = || body.lines().map(str::to_owned).collect();
    let lines: Vec<String> = if body.starts_with('[') {
        serde_json::from_str::<Vec<String>>(body).unwrap_or_else(|e| {
            debug!(error = %e, "a dravr-parked fence opens like a JSON array but is not one; reading it line by line");
            as_lines()
        })
    } else {
        as_lines()
    };
    lines
        .into_iter()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fenced(body: &str) -> String {
        format!(
            "Noted, I'll come back to it once we're done. What does a good night's sleep look like for you?\n\n```{FENCE_INFO}\n{body}\n```"
        )
    }

    #[test]
    fn a_parked_request_is_lifted_out_of_the_reply() {
        let lifted = lift_parked_requests(&fenced("a plan for next season"));
        assert_eq!(
            lifted.requests,
            ["a plan for next season"],
            "bug: the fence's line is the request"
        );
        assert_eq!(
            lifted.text,
            "Noted, I'll come back to it once we're done. What does a good night's sleep look like for you?",
            "bug: the fence must leave the text, and the reply's own words stay"
        );
    }

    #[test]
    fn a_json_array_names_each_request() {
        let lifted = lift_parked_requests(&fenced(
            r#"["a plan for next season", "an analysis of Sunday's ride"]"#,
        ));
        assert_eq!(
            lifted.requests,
            ["a plan for next season", "an analysis of Sunday's ride"],
            "bug: each item of a JSON array is one request, in order"
        );
    }

    #[test]
    fn blank_lines_name_nothing() {
        let lifted = lift_parked_requests(&fenced("\n  \na plan for next season\n\n"));
        assert_eq!(
            lifted.requests,
            ["a plan for next season"],
            "bug: a blank line is not a request"
        );
    }

    #[test]
    fn an_empty_fence_is_still_stripped() {
        let lifted = lift_parked_requests(&fenced(""));
        assert!(
            lifted.requests.is_empty(),
            "bug: an empty fence names no request"
        );
        assert!(
            !lifted.text.contains(FENCE_INFO),
            "bug: an empty fence must still leave the text"
        );
    }

    #[test]
    fn a_reply_without_the_fence_is_untouched() {
        let reply = "Tell me about your sleep.";
        let lifted = lift_parked_requests(reply);
        assert_eq!(lifted.text, reply, "bug: a reply with no fence is changed");
        assert!(
            lifted.requests.is_empty(),
            "bug: a reply with no fence names a request"
        );
    }

    #[test]
    fn a_prose_mention_of_the_info_string_is_not_a_fence() {
        let reply = "The dravr-parked block is internal.";
        assert_eq!(
            lift_parked_requests(reply).text,
            reply,
            "bug: prose naming the info string was cut as if it were a fence"
        );
    }
}

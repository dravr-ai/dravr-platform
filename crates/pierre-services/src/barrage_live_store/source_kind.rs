// ABOUTME: Which barrage sources hold live activity records, and why every other source is refused
// ABOUTME: Archives arrive through an import; grants, proposals and lab reviews are no activity at all

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_barrage::{LiveSource, SourceKey};
use pierre_core::errors::{AppError, AppResult};

/// `provider` as the live source its records are kept under.
pub(super) fn live_source(provider: &str) -> AppResult<LiveSource> {
    let not_an_activity = |names: &str| {
        Err(AppError::invalid_input(format!(
            "{provider} is not an activity source: it names {names}"
        )))
    };
    match SourceKey::parse(provider)
        .map_err(|e| AppError::invalid_input(format!("activity source {provider}: {e}")))?
    {
        SourceKey::Live(live) => Ok(live),
        SourceKey::StravaArchive
        | SourceKey::GarminArchive
        | SourceKey::AppleHealthArchive
        | SourceKey::CorosArchive
        | SourceKey::WhoopArchive => Err(AppError::invalid_input(format!(
            "{provider} is an archive: its records arrive through an import"
        ))),
        SourceKey::OAuthGrant => not_an_activity("a consent grant's log entries"),
        SourceKey::AgentWrite => not_an_activity("an outside client's proposals"),
        SourceKey::LabDocument => not_an_activity("an uploaded lab report's reviews"),
    }
}

#[cfg(test)]
mod tests {
    use super::live_source;

    #[test]
    fn only_a_live_source_keeps_live_records() {
        assert!(
            live_source("strava").is_ok(),
            "bug: a live provider is refused"
        );
        let archive = live_source("strava_archive").map(|_| ()).unwrap_err();
        assert!(
            archive.to_string().contains("is an archive"),
            "bug: an archive is not refused as one: {archive}"
        );
        for (source, names) in [
            ("oauth_grant", "a consent grant's log entries"),
            ("agent_write", "an outside client's proposals"),
            ("lab_document", "an uploaded lab report's reviews"),
        ] {
            let refused = live_source(source).map(|_| ()).unwrap_err().to_string();
            assert!(
                refused.contains("not an activity source") && refused.contains(names),
                "bug: {source} is not refused as a non-activity source: {refused}"
            );
        }
    }
}

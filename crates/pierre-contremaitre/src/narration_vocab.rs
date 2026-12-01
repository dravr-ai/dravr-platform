// ABOUTME: Parses the config/narration.yaml overlay (versioned, additive vocabulary lists)
// ABOUTME: and installs it into pierre-core's GLOBAL_NARRATION_VOCAB registry
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Narration-vocabulary overlay parsing.
//!
//! The document lives in dravr-contremaitre at `config/narration.yaml` and
//! carries **additive** pattern vocabulary for the reply scrubs and the
//! capability-failure boundary detector in `pierre_core::narration`. The
//! YAML parses here (this crate owns the platform's contremaitre tooling);
//! validation and the atomic snapshot swap live with the matchers in
//! `pierre-core`, so a leaf crate never grows a YAML dependency.
//!
//! Version gate mirrors `notify_routing`: an unsupported `version` rejects
//! the document and the previous snapshot stays live (last-good-wins).

use dravr_contremaitre::config::NARRATION_YAML;
use pierre_core::narration::{
    NarrationOverlayCounts, NarrationVocabOverlay, GLOBAL_NARRATION_VOCAB,
};
use serde::Deserialize;

use crate::manifest::compute_sha256;

/// Overlay document version this build understands.
pub const NARRATION_OVERLAY_VERSION: u32 = 1;

/// On-disk shape of `config/narration.yaml`. Every list is optional so an
/// overlay can carry only the class it needs.
#[derive(Debug, Deserialize)]
struct NarrationYaml {
    /// Document version; must equal [`NARRATION_OVERLAY_VERSION`].
    version: u32,
    /// Extends `CAPABILITY_FAILURE_PATTERNS` (replay scrub + outbound
    /// boundary detector).
    #[serde(default)]
    capability_failure: Vec<String>,
    /// Extends `INTERNAL_NARRATION_PATTERNS` (outbound scrub + replay).
    #[serde(default)]
    internal_narration: Vec<String>,
    /// Extends the identity vocabulary on the replay path only.
    #[serde(default)]
    identity: Vec<IdentityEntry>,
}

/// An identity entry in either shape.
///
/// Contremaitre is live config — a push reaches production on the next 60s
/// sync — while a reader change needs a deploy, so the two are never in step.
/// A shape change pushed to the YAML first makes serde reject the WHOLE
/// document and silently keep the previous snapshot: that is how the
/// «toujours pas accès» scrub stopped being active on 2026-08-11 without
/// anything looking broken. Accepting both shapes means the ordering can
/// never bite again.
///
/// Only `text` is taken from the rich form; serde ignores the sibling keys.
/// The overlay feeds plain replay matching, and the outbound withhold keeps
/// its compiled table, where a negation lookbehind decides whether a denial
/// is a leak — a judgement `class`/`locale` would have to carry, and plain
/// overlay strings cannot. Declaring them here just to drop them would be
/// dead weight pretending to be forward compatibility.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum IdentityEntry {
    /// `- "github copilot"`
    Plain(String),
    /// `- {text: "github copilot", class: Product, locale: "any"}` — sibling
    /// keys are ignored.
    Rich { text: String },
}

impl IdentityEntry {
    /// The matchable phrase, whichever shape carried it.
    fn text(self) -> String {
        match self {
            Self::Plain(text) | Self::Rich { text } => text,
        }
    }
}

/// Parse `yaml` and install it into [`GLOBAL_NARRATION_VOCAB`], recording
/// `sha256` for the sync engine's unchanged-skip check.
///
/// # Errors
///
/// Parse failures, an unsupported `version`, and registry validation
/// rejections (over-matching or oversized entries) all return `Err` and
/// leave the previously installed snapshot live.
pub fn reload_narration_vocab(
    yaml: &str,
    sha256: String,
) -> Result<NarrationOverlayCounts, String> {
    let overlay = parse_overlay(yaml)?;
    GLOBAL_NARRATION_VOCAB.apply_overlay(&overlay, sha256)
}

/// Parse `yaml` into the overlay it carries, behind the version gate.
fn parse_overlay(yaml: &str) -> Result<NarrationVocabOverlay, String> {
    let parsed: NarrationYaml =
        serde_saphyr::from_str_with_options(yaml, serde_saphyr::options! { with_snippet: false })
            .map_err(|e| format!("narration overlay parse: {e}"))?;
    if parsed.version != NARRATION_OVERLAY_VERSION {
        return Err(format!(
            "unsupported narration overlay version {} (expected {NARRATION_OVERLAY_VERSION})",
            parsed.version
        ));
    }
    Ok(NarrationVocabOverlay {
        capability_failure: parsed.capability_failure,
        internal_narration: parsed.internal_narration,
        identity: parsed
            .identity
            .into_iter()
            .map(IdentityEntry::text)
            .collect(),
    })
}

/// Install the overlay the pinned dravr-contremaitre rev carries, unless an
/// overlay is installed already.
///
/// `config::NARRATION_YAML` is the vocabulary the scrubs and the boundary
/// detector run on until the first sync lands, and for as long as the store
/// is unreachable (carnet#973): the floor a process starts from, seeded as a
/// server context starts. An overlay already installed — a sync's, or an
/// earlier context's seed in the same process — is never replaced by it; the
/// check and the install are one swap, so an overlay applied meanwhile wins.
/// `Ok(None)` when one was already installed.
///
/// Recorded under the document's own SHA-256, so a sync that finds the same
/// overlay at HEAD skips it as unchanged and a different one replaces it.
///
/// # Errors
///
/// As [`reload_narration_vocab`]: the pinned document failed to parse or
/// validate, and whatever was installed stays live.
pub fn seed_pinned_narration_vocab() -> Result<Option<NarrationOverlayCounts>, String> {
    let overlay = parse_overlay(NARRATION_YAML)?;
    GLOBAL_NARRATION_VOCAB.seed_overlay(&overlay, compute_sha256(NARRATION_YAML.as_bytes()))
}

/// SHA-256 of the installed overlay, or `None` before the first apply.
#[must_use]
pub fn current_sha256() -> Option<String> {
    GLOBAL_NARRATION_VOCAB.current_overlay_sha256()
}

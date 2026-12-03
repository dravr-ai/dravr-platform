// ABOUTME: Stage 19.1 — the AI consent switches a reply carries under it, live and stored with the row
// ABOUTME: Only on a surface that draws them: the model's note pointed every other surface to the settings

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The AI consent switches, produced (carnet#1968).
//!
//! A read on the web app that held the athlete's data back for a consent
//! they have not given told the model a switch is shown under its reply
//! (`pierre_core::ai_policy::ConsentPointer::SwitchInReply`), and the turn
//! collected those consents: the tool loop from the reads the model asked
//! for, the prefetch from the window it pre-loaded. This stage hands them to
//! the envelope as the reply's switches and stores them with the row, as the
//! envelope notice is stored, so a reload of the thread draws them again.
//!
//! A surface that draws no switch gets none, and nothing is folded into its
//! prose: its model's note named the settings instead.

use pierre_core::models::{AiConsentOffer, PersistedReplyBlock};
use pierre_tool_runtime::consent_offers::ConsentOffers;
use tracing::warn;

use super::plan_block::append_block;
use crate::envelope::ReplyBlockKind;
use crate::surface_profile::RenderCapabilities;

/// The switches a reply on a surface that `render`s them carries for
/// `offers`; none on any other surface.
#[must_use]
pub(crate) fn offered(render: &RenderCapabilities, offers: ConsentOffers) -> Vec<AiConsentOffer> {
    if render.renders(ReplyBlockKind::AiConsent) {
        offers.into_offers()
    } else {
        Vec::new()
    }
}

/// `content_blocks` with the reply's `consents` stored as one `ai_consent`
/// entry; unchanged when there are none.
#[must_use]
pub(crate) fn stored_with(
    content_blocks: Option<String>,
    consents: &[AiConsentOffer],
) -> Option<String> {
    if consents.is_empty() {
        return content_blocks;
    }
    let entry = PersistedReplyBlock::AiConsent {
        consents: consents.to_vec(),
    };
    match serde_json::to_value(entry) {
        Ok(block) => append_block(content_blocks, block),
        Err(e) => {
            warn!(error = %e, "ai consent: the switches could not be stored; a reload will not draw them");
            content_blocks
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::ai_policy::{ConsentPointer, Withheld};
    use pierre_core::models::AI_CONSENT_BLOCK_TYPE;
    use pierre_tool_runtime::consent_offers::consent_offers_in_payload;
    use serde_json::{json, Value};

    use super::*;
    use crate::surface_profile::{SurfaceId, SurfaceProfile, SurfaceRequest};

    fn render(surface: SurfaceId) -> RenderCapabilities {
        SurfaceProfile::resolve(&SurfaceRequest {
            surface,
            locale: "en".to_owned(),
            transport: None,
            prose_contract: None,
        })
        .render
    }

    /// The offers a web read withholding Garmin for its consent raises.
    fn garmin_offers() -> ConsentOffers {
        let note = Withheld::for_missing_consent("garmin").to_note(ConsentPointer::SwitchInReply {
            settings_link: None,
        });
        consent_offers_in_payload(&json!({ "_withheld": note }))
    }

    #[test]
    fn only_a_surface_that_draws_the_switch_is_offered_it() {
        assert_eq!(
            offered(&render(SurfaceId::Web), garmin_offers()),
            [AiConsentOffer {
                provider: "garmin".to_owned(),
                relayed_through: Vec::new(),
            }],
            "bug: the web reply must carry the switch its read raised"
        );
        assert!(
            offered(&render(SurfaceId::Mobile), garmin_offers()).is_empty(),
            "bug: the phone app draws no switch yet (carnet#1955)"
        );
    }

    #[test]
    fn the_switches_are_stored_beside_the_charts() {
        let consents = offered(&render(SurfaceId::Web), garmin_offers());
        let chart = json!([{ "type": "line", "title": "Load" }]).to_string();
        let stored = stored_with(Some(chart), &consents).expect("the stored blocks");
        let entries: Vec<Value> = serde_json::from_str(&stored).expect("a JSON array");
        assert_eq!(
            entries,
            [
                json!({ "type": "line", "title": "Load" }),
                json!({
                    "type": AI_CONSENT_BLOCK_TYPE,
                    "consents": [{ "provider": "garmin", "relayed_through": [] }],
                }),
            ],
            "bug: the switches are stored as one ai_consent entry after what the reply held"
        );
        assert_eq!(
            stored_with(None, &[]),
            None,
            "bug: a reply with no switch stores nothing for it"
        );
    }
}

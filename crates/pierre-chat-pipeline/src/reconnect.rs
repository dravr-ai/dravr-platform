// ABOUTME: The reconnect offer a turn carries out, and where its sentence and its control go on each surface
// ABOUTME: The sentence reaches the athlete once: in the prose, or beside the control that draws it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A provider re-auth offer, from the turn to the reply's blocks.

use std::fmt;

use crate::envelope::{append_paragraph, AssistantTurn, ReplyBlock, ReplyBlockKind};
use crate::surface_profile::RenderCapabilities;

/// A provider re-auth offer the turn carries out.
///
/// Produced by [`crate::stages::auth_recovery`] on every standing: a turn
/// blanked because no connection could answer the ask, a turn a healthy
/// sibling served while one connection's token was dead, and a turn that
/// touched no tool while a connection of the athlete's was dead. Which one it
/// was changes what the reply says around the offer, not the offer itself. The
/// URL is carried as its own field so a surface with
/// [`crate::BlockSupport::reconnect_cta`] renders a control instead of asking
/// the athlete to pick a link out of a sentence.
#[derive(Clone, PartialEq, Eq)]
pub struct ReconnectPrompt {
    /// Provider slug the athlete has to re-authorize.
    pub provider: String,
    /// Brand name to show.
    pub display_name: String,
    /// One-time authorization URL.
    pub url: String,
    /// The localized sentence asking for the reconnect, as this turn's surface
    /// reads it: with the URL in it only where no control carries the link.
    /// The reply's prose may already hold it; [`lay_out`] says it once.
    pub text: String,
}

// The URL, and the sentence it is substituted into, is a bearer link.
impl fmt::Debug for ReconnectPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReconnectPrompt")
            .field("provider", &self.provider)
            .field("display_name", &self.display_name)
            .field("url", &"[REDACTED]")
            .field("text", &"[REDACTED]")
            .finish()
    }
}

/// Lay `prompt` out on a surface: its control, where the surface draws one,
/// with the sentence said once.
///
/// The sentence is left where `prose` already holds it. Otherwise it goes
/// beside the control on a surface that draws it there
/// ([`crate::BlockSupport::reconnect_sentence`]) and whose reply has words of
/// its own, else into `prose`: a reply is never a control alone.
pub(crate) fn lay_out(
    render: &RenderCapabilities,
    prompt: ReconnectPrompt,
    prose: &mut String,
) -> Option<ReplyBlock> {
    let drawn = render.renders(ReplyBlockKind::Reconnect);
    let said = prose.contains(&prompt.text);
    let beside_control =
        !said && drawn && render.blocks.reconnect_sentence && !prose.trim().is_empty();
    if !said && !beside_control {
        append_paragraph(prose, &prompt.text);
    }
    drawn.then(|| ReplyBlock::Reconnect {
        provider: prompt.provider,
        display_name: prompt.display_name,
        url: prompt.url,
        text: if beside_control {
            prompt.text
        } else {
            String::new()
        },
    })
}

/// Put `prompt` on a reply whose blocks are already laid out, as
/// [`crate::build_envelope`] would have: the control ahead of the reply's own
/// controls and notices.
pub(crate) fn attach(
    render: &RenderCapabilities,
    prompt: ReconnectPrompt,
    assistant: &mut AssistantTurn,
) {
    let prose_at = assistant
        .blocks
        .iter()
        .position(|block| block.kind() == ReplyBlockKind::Prose);
    let mut prose = assistant.prose().to_owned();
    let control = lay_out(render, prompt, &mut prose);
    match prose_at {
        Some(at) => assistant.blocks[at] = ReplyBlock::Prose { text: prose },
        None if !prose.is_empty() => assistant
            .blocks
            .insert(0, ReplyBlock::Prose { text: prose }),
        None => {}
    }
    if let Some(control) = control {
        let at = assistant
            .blocks
            .iter()
            .position(|block| {
                matches!(
                    block.kind(),
                    ReplyBlockKind::Actions | ReplyBlockKind::Notice
                )
            })
            .unwrap_or(assistant.blocks.len());
        assistant.blocks.insert(at, control);
    }
}

#[cfg(test)]
mod tests {
    use super::{lay_out, ReconnectPrompt};
    use crate::envelope::ReplyBlock;
    use crate::surface_profile::{
        MessagingTransportCaps, RenderCapabilities, SurfaceId, SurfaceProfile, SurfaceRequest,
    };

    const SENTENCE: &str = "Reconnecte Garmin pour continuer à recevoir tes données.";

    fn prompt() -> ReconnectPrompt {
        ReconnectPrompt {
            provider: "sciotte_garmin".to_owned(),
            display_name: "Garmin".to_owned(),
            url: "https://dravr.test/r/abc".to_owned(),
            text: SENTENCE.to_owned(),
        }
    }

    fn render(surface: SurfaceId, transport: Option<MessagingTransportCaps>) -> RenderCapabilities {
        SurfaceProfile::resolve(&SurfaceRequest {
            surface,
            locale: "fr".to_owned(),
            transport,
            prose_contract: None,
        })
        .render
    }

    fn in_app() -> RenderCapabilities {
        render(SurfaceId::Web, None)
    }

    fn messaging() -> RenderCapabilities {
        let mut render = in_app();
        render.blocks.reconnect_sentence = false;
        render
    }

    /// How often the sentence reaches the athlete, over the prose and the
    /// control, and the control's own text.
    fn said(render: &RenderCapabilities, answer: &str) -> (usize, String) {
        let mut prose = answer.to_owned();
        let block = lay_out(render, prompt(), &mut prose);
        let Some(ReplyBlock::Reconnect { text, .. }) = block else {
            panic!("a surface with the control draws it");
        };
        (
            prose.matches(SENTENCE).count() + text.matches(SENTENCE).count(),
            text,
        )
    }

    /// The blanked turn's prose is the sentence: the control says it no second
    /// time.
    #[test]
    fn a_sentence_the_prose_holds_is_not_said_again_beside_the_control() {
        assert_eq!(said(&in_app(), SENTENCE), (1, String::new()));
        assert_eq!(said(&messaging(), SENTENCE), (1, String::new()));
    }

    /// An answer with no word of the reconnect gets it once: beside the
    /// control in the app, in the prose where the control draws none.
    #[test]
    fn an_answer_gets_the_sentence_once_wherever_the_surface_reads_it() {
        assert_eq!(
            said(&in_app(), "Ta semaine est belle."),
            (1, SENTENCE.to_owned())
        );
        assert_eq!(
            said(&messaging(), "Ta semaine est belle."),
            (1, String::new())
        );
    }

    /// A reply is never a control alone.
    #[test]
    fn an_empty_reply_says_the_sentence_in_its_prose() {
        let mut prose = String::new();
        lay_out(&in_app(), prompt(), &mut prose);
        assert_eq!(prose, SENTENCE);
    }
}

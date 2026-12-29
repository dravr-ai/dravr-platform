// ABOUTME: Lays out an assistant turn's ReplyBlocks as ordered channel messages for one surface
// ABOUTME: The messaging egress renders what the envelope decided; it never re-decides the reply

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Rendering a [`TurnEnvelope`]'s blocks onto a messaging channel.
//!
//! The pipeline already read this surface's
//! [`RenderCapabilities`] and produced an ordered block list: what the channel
//! cannot draw was folded into the prose before it got here, and what it can
//! draw arrived as its own block. This module's whole job is layout — turn
//! each block into the canot content the adapter sends, in order.
//!
//! # Splitting, not cutting
//!
//! A channel accepts a bounded message (Discord 2000 characters, Telegram
//! 4096, Slack 40000) and rejects anything longer outright. That used to be
//! answered by trimming the reply to the ceiling, which delivered a paragraph
//! that stopped mid-thought and told the athlete nothing about the missing
//! tail. The prose is reduced to plain text here ([`plain_prose`]) and split
//! — at sentence boundaries, into ordered messages that each fit — so a long answer arrives whole
//! (registre#2). The ceiling is the channel's own, read from
//! [`RenderCapabilities::max_reply_chars`], never a cross-channel constant.
//!
//! [`TurnEnvelope`]: pierre_chat_pipeline::TurnEnvelope

use std::fmt;

use dravr_canot::rich_text::{parse_markdown, render_plain};
use pierre_chat_pipeline::suggestions::suggestion_lines;
use pierre_chat_pipeline::{
    AssistantTurn, NoticeKind, QuotaLevel, QuotaWarningState, RenderCapabilities, ReplyBlock,
    TurnAction,
};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_PROVIDER_RECONNECT_CTA, KEY_QUOTA_BURST, KEY_QUOTA_WARNING,
};
use pierre_core::chunking::chunk_reply;
use pierre_core::models::messaging::{CardAction, MessageContent, OutgoingMessage};

use super::surface::messaging_render_profile;
use super::viz_delivery::strip_viz_markers;
use pierre_contremaitre::messaging_strings::DEFAULT_LOCALE;
use pierre_core::models::messaging::ChannelType;

/// The coach's prose as a channel shows it: the words, none of the markup.
///
/// A messaging surface reads prose as typed ([`ProseFormat::PlainText`]): the
/// non-streaming send escapes the body, and the status bridge's collapse edits
/// the placeholder with the raw string, so anything the model wrote in
/// markdown reaches the athlete as literal asterisks and hashes. The agent is
/// asked for prose, and usually complies — but plain text on the wire cannot
/// depend on the model's discipline, and it did: the fallback chain that ran
/// on 2026-09-21 wrote `**bold**` and `## headings` into Telegram bubbles.
///
/// `ProseFormat` is [`pierre_chat_pipeline::ProseFormat`].
///
/// Inline runs (`**bold**`, `*italic*`, `` `code` ``) are reduced to their
/// text through canot's own markdown reader, so what a well-formed run means
/// and what a stray `5 x 400m*` means are decided by the same rules every
/// command reply already goes through. A heading line loses its `#` markers.
/// Lists are left as they are: a `- ` line is a readable list on every
/// channel. The in-app clients never see this — they parse the markdown.
///
/// `pub` so the backfill push, which delivers a re-asked turn's prose through
/// the same channels, applies the same rule.
#[must_use]
pub fn plain_prose(text: &str) -> String {
    let without_headings: String = text
        .lines()
        .map(strip_heading_marker)
        .collect::<Vec<_>>()
        .join("\n");
    render_plain(&parse_markdown(&without_headings))
}

/// `## Semaine` → `Semaine`; `#1 du classement` is not a heading and stays.
fn strip_heading_marker(line: &str) -> &str {
    let hashes = line.len() - line.trim_start_matches('#').len();
    if (1..=6).contains(&hashes) {
        if let Some(rest) = line[hashes..].strip_prefix(' ') {
            return rest.trim_start();
        }
    }
    line
}

/// The product's name, where a message needs a sender and no agent wrote it:
/// the heading of a card on a reply the platform wrote, the sender of a push
/// for a platform message, and the agent's own lines in a group transcript.
pub(crate) const WRITTEN_BY_PLATFORM: &str = "Dravr";

/// The most characters a card's title keeps: a header line, not a paragraph.
const CARD_TITLE_MAX_CHARS: usize = 60;

/// One assistant turn, laid out for one channel.
pub struct RenderedReply {
    /// The coaching text, split into messages the channel will accept. Empty
    /// when the turn produced nothing readable — which is what the caller's
    /// empty-reply guard tests.
    pub prose: Vec<String>,
    /// Everything that follows the prose, in reply order: the cards of
    /// buttons that answer the words, charts the channel fetches, and the
    /// reconnect control where the channel draws controls.
    pub attachments: Vec<MessageContent>,
    /// A usage cap the athlete is close to, said in words and sent after the
    /// reply. Kept apart from `prose` because it is not the reply: it never
    /// settles a "thinking…" placeholder, and a turn whose reply has no words
    /// is still a reply with no words when the athlete is near a cap.
    pub notice: Option<String>,
}

// Attachments carry signed chart URLs and reconnect links, and the prose is
// the reply itself: only their sizes are printed.
impl fmt::Debug for RenderedReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderedReply")
            .field("prose_messages", &self.prose.len())
            .field("attachments", &self.attachments.len())
            .field("notice", &self.notice.is_some())
            .finish()
    }
}

impl RenderedReply {
    /// A reply that is one platform-authored text and nothing else.
    ///
    /// The shape of everything the platform says without running the
    /// pipeline — a templated activity list, an "ask me again" nudge. The
    /// body is left whole here; the sender splits it at the channel's ceiling
    /// exactly as it splits a pipeline reply's prose.
    #[must_use]
    pub fn plain(body: String) -> Self {
        Self {
            prose: vec![body],
            attachments: Vec::new(),
            notice: None,
        }
    }

    /// [`Self::plain`], ended on `actions`: the buttons follow the words on a
    /// card headed by the product, as they do under a pipeline reply no agent
    /// wrote. No action leaves the words alone.
    #[must_use]
    pub fn plain_with_actions(body: String, actions: &[TurnAction]) -> Self {
        let mut reply = Self::plain(body);
        if !actions.is_empty() {
            reply
                .attachments
                .push(closing_card(None, card_actions(actions)));
        }
        reply
    }

    /// Every message of the reply, in the order a channel sends them: the
    /// words first, then the attachments — the cards answering the words, the
    /// charts, the reconnect control — and the notice last.
    ///
    /// The words lead, so when the prose is not empty the first message is
    /// its first part: the one a status placeholder settles with.
    #[must_use]
    pub fn into_messages(self) -> Vec<MessageContent> {
        self.prose
            .into_iter()
            .map(|body| MessageContent::Text { body })
            .chain(self.attachments)
            .chain(self.notice.map(|body| MessageContent::Text { body }))
            .collect()
    }

    /// Whether this turn produced nothing the athlete can be sent.
    ///
    /// Both halves, not just the prose. A reply that is one chart and no words
    /// answers "fais-moi un graphique" completely, and testing `prose` alone
    /// discarded the chart and told the athlete the agent could not formulate a
    /// response. Empty prose *and* no attachments is the case the channel
    /// itself rejects — Telegram refuses an empty message body. The notice
    /// does not count: a usage line alone answers nothing the athlete asked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.prose.is_empty() && self.attachments.is_empty()
    }
}

/// Lay out `assistant`'s blocks for a surface with `render` capabilities.
///
/// `registry` and `locale` resolve the one string this layout adds — the
/// reconnect button's label. Everything else is text the pipeline already
/// wrote in the athlete's language. `answered_by` is the title of the agent
/// the reply speaks as ([`pierre_chat_pipeline::TurnEnvelope::answered_by`]),
/// which heads a card of buttons that has no title of its own; the product's
/// name heads it when no agent wrote the reply.
#[must_use]
pub fn render_reply(
    render: &RenderCapabilities,
    assistant: &AssistantTurn,
    answered_by: Option<&str>,
    registry: &MessagingStringsRegistry,
    locale: &str,
) -> RenderedReply {
    let mut prose = Vec::new();
    let mut attachments = Vec::new();
    let mut notice = None;
    // Untitled cards answer the words, so they lead the attachments, in the
    // order they came, ahead of charts and the reconnect control.
    let mut closing_cards = 0;

    // Blocks lay out as Text/RichText, Media and Card. No reply block carries a
    // place, so no reply is ever a `MessageContent::Location`: that variant is
    // inbound only. canot parses a pin the athlete shares into it, and the
    // ingress stores it as a `location` row with no body and starts no turn
    // (`PersistOutcome::StoredNoDispatch`).
    for block in &assistant.blocks {
        match block {
            ReplyBlock::Prose { text } => {
                // Positional viz markers are for a client that interleaves
                // prose and charts. A channel gets an image or nothing, so the
                // markers are stripped before the split — they are characters
                // the athlete never sees and must not spend the ceiling on.
                prose.extend(chunk_reply(
                    &plain_prose(&strip_viz_markers(text)),
                    render.max_reply_chars,
                ));
            }
            ReplyBlock::SceneImage {
                url,
                mime_type,
                caption,
            } => attachments.push(MessageContent::Media {
                url: url.clone(),
                mime_type: mime_type.clone(),
                caption: caption.clone(),
            }),
            ReplyBlock::Reconnect {
                display_name, url, ..
            } => attachments.extend(reconnect_control(
                render,
                registry,
                locale,
                display_name,
                url,
            )),
            // The envelope emits this block only where controls render; on a
            // channel without them it folded the `label: value` lines into the
            // prose instead, so there is no text fallback to repeat here.
            // Untitled suggestions — the next steps a reply ends on — are the
            // exception, listed as text: a channel card needs a heading they
            // do not have, and a listed command is one the athlete can type.
            // An untitled set nothing typed reaches — the model's quick
            // replies, the add-to-team offer (carnet#1097), a routine card's
            // buttons — stays buttons, on a card that follows the words
            // ([`closing_card`]).
            ReplyBlock::Actions { title, actions } => {
                match (title, suggestion_lines(actions, registry, locale)) {
                    (None, Some(lines)) => append_lines(&mut prose, &lines, render.max_reply_chars),
                    (Some(title), _) => attachments.push(MessageContent::Card {
                        title: title.clone(),
                        body: String::new(),
                        actions: card_actions(actions),
                    }),
                    (None, None) => {
                        attachments.insert(
                            closing_cards,
                            closing_card(answered_by, card_actions(actions)),
                        );
                        closing_cards += 1;
                    }
                }
            }
            // A usage cap the athlete is close to. There is no notice element
            // on a chat channel, so it arrives as its own short message after
            // the reply — the same standing the in-app client draws as a
            // notice, said in words.
            ReplyBlock::Notice {
                kind: NoticeKind::QuotaWarning(warning),
            } => notice = Some(quota_warning_line(registry, locale, warning)),
            // An inline Scene, a plan card, an activity panel, verdict chips
            // and the envelope notice are all gated on a `BlockSupport` field
            // that is false for every messaging surface, so the pipeline
            // folded their content into the prose above rather than emitting
            // them. So is the AI consent switch, which folds nothing: the
            // model's note linked the settings instead (carnet#1968).
            ReplyBlock::Scene { .. }
            | ReplyBlock::WorkoutPlan { .. }
            | ReplyBlock::ActivityList { .. }
            | ReplyBlock::Verdicts { .. }
            | ReplyBlock::EnvelopeNotice { .. }
            | ReplyBlock::AiConsent { .. } => {}
        }
    }

    RenderedReply {
        prose,
        attachments,
        notice,
    }
}

/// The card for buttons that carry no title of their own, sent right after the
/// reply's words.
///
/// The words always stay in `prose`, never moved or copied onto the card.
/// Prose is what settles a channel's "thinking…" placeholder, an edit that can
/// only ever hold text: a card that takes the reply's only message as its body
/// leaves the placeholder nothing (the turn that sent nothing at all, live
/// incident corpus run 47800422648), and a card that copies it sends the words
/// twice.
///
/// A card still needs words of its own, since Slack, Messenger, Discord and
/// Telegram refuse one with an empty title. The answering agent's title heads
/// it, the way it heads the reply in the app; a reply no agent wrote (the
/// platform's own wrap-up, say) is headed by the product's name. The body is
/// empty: the buttons answer the words just above them.
fn closing_card(answered_by: Option<&str>, actions: Vec<CardAction>) -> MessageContent {
    let heading = answered_by
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or(WRITTEN_BY_PLATFORM);
    MessageContent::Card {
        title: card_title(heading),
        body: String::new(),
        actions,
    }
}

/// `heading` cut to [`CARD_TITLE_MAX_CHARS`] characters at the last word
/// boundary that fits, so a long agent title never runs past what a card's
/// header shows; a first word longer than the cap is cut mid-word rather than
/// leaving the title empty.
fn card_title(heading: &str) -> String {
    if heading.chars().count() <= CARD_TITLE_MAX_CHARS {
        return heading.to_owned();
    }
    let cut: String = heading.chars().take(CARD_TITLE_MAX_CHARS).collect();
    // The character just past the cut decides whether `cut` ends on a word.
    let ends_on_word = heading
        .chars()
        .nth(CARD_TITLE_MAX_CHARS)
        .is_some_and(char::is_whitespace);
    if ends_on_word {
        return cut.trim_end().to_owned();
    }
    match cut.rfind(char::is_whitespace) {
        Some(space) if !cut[..space].trim_end().is_empty() => cut[..space].trim_end().to_owned(),
        _ => cut,
    }
}

/// `actions` as the channel card's buttons.
fn card_actions(actions: &[TurnAction]) -> Vec<CardAction> {
    actions
        .iter()
        .map(|action| CardAction {
            label: action.label.clone(),
            action_type: action.kind.as_str().to_owned(),
            value: action.value.clone(),
        })
        .collect()
}

/// Close the reply's last message with `lines` when the two fit the channel's
/// ceiling together, so the steps read under the words they follow; otherwise
/// they travel as messages of their own.
fn append_lines(prose: &mut Vec<String>, lines: &str, max_chars: usize) {
    match prose.last_mut() {
        Some(last)
            if max_chars == 0 || last.chars().count() + 2 + lines.chars().count() <= max_chars =>
        {
            last.push_str("\n\n");
            last.push_str(lines);
        }
        _ => prose.extend(chunk_reply(lines, max_chars)),
    }
}

/// The one-line form of a quota standing, for a surface with no notice
/// element to draw it in.
///
/// Reads the same counters the in-app notice renders, so an athlete who chats
/// on both surfaces is told the same thing about the same budget.
fn quota_warning_line(
    registry: &MessagingStringsRegistry,
    locale: &str,
    warning: &QuotaWarningState,
) -> String {
    // The level chooses the sentence. Both templates used to be the warning
    // one, which renders "{used} of {limit}" — a comparison that stops making
    // sense the moment `used` passes `limit`. An athlete on 2026-09-02 was told
    // "tu as utilisé 670828 de 500000 sur ton forfait" (registre#251).
    let key = match warning.level {
        QuotaLevel::Burst => KEY_QUOTA_BURST,
        QuotaLevel::Approaching => KEY_QUOTA_WARNING,
    };
    registry.render(
        key,
        locale,
        &[
            &warning.current.to_string(),
            &warning.limit.to_string(),
            &warning.resets_at,
        ],
    )
}

/// The reconnect affordance for a channel that draws controls.
///
/// The reauth sentence — with the URL in it — is already in the prose, which
/// is what a channel without buttons gives the athlete: an autolinked line
/// they can tap. Where buttons render, the same URL also rides a `url`
/// action so the reconnect is one tap instead of a copy. Returning nothing on
/// a button-less channel is what keeps the link to a single affordance rather
/// than printing it twice.
fn reconnect_control(
    render: &RenderCapabilities,
    registry: &MessagingStringsRegistry,
    locale: &str,
    display_name: &str,
    url: &str,
) -> Option<MessageContent> {
    if !render.blocks.action_buttons {
        return None;
    }
    Some(MessageContent::Card {
        title: display_name.to_owned(),
        body: String::new(),
        actions: vec![CardAction {
            label: registry.get(KEY_PROVIDER_RECONNECT_CTA, locale),
            action_type: "url".to_owned(),
            value: url.to_owned(),
        }],
    })
}

/// How many characters one message on `channel_type` may carry.
///
/// Read off [`RenderCapabilities`] rather than off canot's descriptor
/// directly, so the number the egress splits at is the same field the agent
/// was told about in its prose contract. The locale plays no part in a
/// character ceiling; the profile needs one, so it gets the default.
#[must_use]
pub fn channel_ceiling(channel_type: ChannelType) -> usize {
    messaging_render_profile(channel_type, DEFAULT_LOCALE)
        .render
        .max_reply_chars
}

/// Split one outbound message into as many as the channel's ceiling requires.
///
/// The counterpart to [`render_reply`] for the paths that build an
/// `OutgoingMessage` without running the pipeline — a slash-command answer, a
/// proactive push. Text and rich text are split at sentence boundaries;
/// everything else (a card, a chart, a location) is a single indivisible
/// object and travels unchanged.
///
/// Every message keeps the original's addressing, turn id and thread, so a
/// split reply stays one turn in the transcript and one thread in the room.
#[must_use]
pub fn fan_out(message: OutgoingMessage, max_chars: usize) -> Vec<OutgoingMessage> {
    let body = match &message.content {
        MessageContent::Text { body } | MessageContent::RichText { body } => body,
        MessageContent::Media { .. }
        | MessageContent::Location { .. }
        | MessageContent::Card { .. } => return vec![message],
    };
    let parts = chunk_reply(body, max_chars);
    if parts.len() <= 1 {
        return vec![message];
    }
    let rich = matches!(message.content, MessageContent::RichText { .. });
    parts
        .into_iter()
        .map(|body| OutgoingMessage {
            channel_type: message.channel_type,
            recipient_id: message.recipient_id.clone(),
            content: if rich {
                MessageContent::RichText { body }
            } else {
                MessageContent::Text { body }
            },
            turn_id: message.turn_id,
            reply_to: message.reply_to.clone(),
            thread_id: message.thread_id.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use pierre_chat_pipeline::ActionKind;
    use pierre_core::models::{MessageRecord, SUPPORTED_LOCALES};
    use pierre_core::transport::TransportPolicy;

    use super::*;

    const WORDS: &str = "Ta sortie était bien dosée. On garde ce rythme demain?";

    fn assistant(blocks: Vec<ReplyBlock>) -> AssistantTurn {
        AssistantTurn {
            message: MessageRecord {
                id: "msg-asst".to_owned(),
                conversation_id: "conv-1".to_owned(),
                role: "assistant".to_owned(),
                content: WORDS.to_owned(),
                token_count: None,
                prompt_tokens: None,
                model: None,
                finish_reason: None,
                content_blocks: None,
                created_at: "2026-12-07T20:00:00Z".to_owned(),
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: Vec::new(),
            },
            blocks,
            finish_reason: None,
        }
    }

    /// A reply ending on the model's quick replies over a dead connection, in
    /// the order the pipeline lays it out: the reconnect control is inserted
    /// ahead of the reply's own controls (`reconnect::attach`).
    fn quick_reply_turn(prose: &str) -> AssistantTurn {
        assistant(vec![
            ReplyBlock::Prose {
                text: prose.to_owned(),
            },
            ReplyBlock::Reconnect {
                provider: "sciotte_garmin".to_owned(),
                display_name: "Garmin".to_owned(),
                url: "https://dravr.ai/r/abc".to_owned(),
                text: String::new(),
            },
            ReplyBlock::Actions {
                title: None,
                actions: ["Oui", "Plus facile"]
                    .iter()
                    .enumerate()
                    .map(|(slot, label)| TurnAction {
                        label: (*label).to_owned(),
                        kind: ActionKind::Postback,
                        value: format!("qr:{slot}:{label}"),
                    })
                    .collect(),
            },
        ])
    }

    fn slack() -> RenderCapabilities {
        messaging_render_profile(ChannelType::Slack, "fr").render
    }

    /// (title, body, button values) of a card; panics on anything else.
    fn card(content: &MessageContent) -> (&str, &str, Vec<&str>) {
        match content {
            MessageContent::Card {
                title,
                body,
                actions,
            } => (
                title,
                body,
                actions.iter().map(|action| action.value.as_str()).collect(),
            ),
            other => panic!("bug: expected a card, got {other:?}"),
        }
    }

    #[test]
    fn quick_replies_follow_the_words_under_the_agents_title() {
        let registry = MessagingStringsRegistry::new();
        let rendered = render_reply(
            &slack(),
            &quick_reply_turn(WORDS),
            Some("Coach Endurance"),
            &registry,
            "fr",
        );
        assert_eq!(
            rendered.prose,
            [WORDS],
            "bug: the words must travel as prose, where a placeholder can carry them"
        );
        assert_eq!(rendered.attachments.len(), 2, "bug: {rendered:?}");
        assert_eq!(
            card(&rendered.attachments[0]),
            ("Coach Endurance", "", vec!["qr:0:Oui", "qr:1:Plus facile"]),
            "bug: the quick replies must come first, headed by the agent, with no copy of the words"
        );
        assert_eq!(
            card(&rendered.attachments[1]).0,
            "Garmin",
            "bug: the reconnect control must follow the quick replies"
        );
    }

    #[test]
    fn with_no_agent_the_words_stay_once_and_the_card_is_headed_by_the_product() {
        let registry = MessagingStringsRegistry::new();
        let rendered = render_reply(&slack(), &quick_reply_turn(WORDS), None, &registry, "fr");
        assert_eq!(
            rendered.prose,
            [WORDS],
            "bug: a card must never take the reply's only message off the prose"
        );
        assert_eq!(
            card(&rendered.attachments[0]),
            (
                WRITTEN_BY_PLATFORM,
                "",
                vec!["qr:0:Oui", "qr:1:Plus facile"]
            ),
            "bug: with no agent the card is headed by the product and never repeats the words"
        );
    }

    #[test]
    fn a_split_reply_keeps_every_message_in_the_prose() {
        let registry = MessagingStringsRegistry::new();
        let render = RenderCapabilities {
            max_reply_chars: 40,
            ..slack()
        };
        let rendered = render_reply(&render, &quick_reply_turn(WORDS), None, &registry, "fr");
        assert!(
            rendered.prose.len() > 1,
            "fixture precondition: the reply splits at 40 characters: {:?}",
            rendered.prose
        );
        assert_eq!(
            rendered.prose.join(" "),
            WORDS,
            "bug: no message may be moved off the prose onto the card"
        );
        assert_eq!(
            card(&rendered.attachments[0]).1,
            "",
            "bug: the card carries no copy of the reply's last message"
        );
    }

    #[test]
    fn a_blank_agent_title_is_headed_by_the_product() {
        assert_eq!(
            card(&closing_card(Some("  "), Vec::new())).0,
            WRITTEN_BY_PLATFORM,
            "bug: a blank agent title must never leave the card's title empty"
        );
        assert_eq!(
            card(&closing_card(Some("  Coach Endurance \n"), Vec::new())).0,
            "Coach Endurance",
            "bug: the agent's title heads the card trimmed"
        );
    }

    #[test]
    fn a_long_agent_title_is_cut_at_a_word_within_sixty_characters() {
        let title = "Entraîneur spécialisé en préparation hivernale et en récupération active";
        assert!(
            title.chars().count() > CARD_TITLE_MAX_CHARS,
            "fixture precondition: the title runs past the cap"
        );
        let cut = card_title(title);
        assert_eq!(
            cut, "Entraîneur spécialisé en préparation hivernale et en",
            "bug: the title is cut at the last whole word that fits"
        );
        assert!(
            cut.chars().count() <= CARD_TITLE_MAX_CHARS,
            "bug: the cut title is still past the cap: {cut:?}"
        );
    }

    #[test]
    fn a_title_at_the_cap_is_kept_whole_and_one_word_past_it_is_cut_mid_word() {
        let at_cap = "a".repeat(CARD_TITLE_MAX_CHARS);
        assert_eq!(
            card_title(&at_cap),
            at_cap,
            "bug: a title of exactly the cap must be kept whole"
        );
        let one_word = "é".repeat(CARD_TITLE_MAX_CHARS + 1);
        assert_eq!(
            card_title(&one_word).chars().count(),
            CARD_TITLE_MAX_CHARS,
            "bug: a single word past the cap is cut at the cap, never emptied"
        );
        let word_ends_at_cap = format!("{at_cap} suite");
        assert_eq!(
            card_title(&word_ends_at_cap),
            at_cap,
            "bug: a word ending exactly at the cap is kept whole"
        );
    }

    #[test]
    fn a_quota_notice_on_a_reply_with_no_words_is_never_its_words() {
        let registry = MessagingStringsRegistry::new();
        let mut turn = quick_reply_turn(WORDS);
        turn.blocks
            .retain(|block| matches!(block, ReplyBlock::Actions { .. }));
        turn.blocks.push(ReplyBlock::Notice {
            kind: NoticeKind::QuotaWarning(QuotaWarningState {
                level: QuotaLevel::Approaching,
                current: 45,
                limit: 50,
                resets_at: "2026-12-08T00:00:00Z".to_owned(),
            }),
        });
        let rendered = render_reply(&slack(), &turn, None, &registry, "fr");
        assert!(
            rendered.prose.is_empty(),
            "bug: the quota line must not pass for the reply's words: {:?}",
            rendered.prose
        );
        let notice = rendered.notice.clone();
        assert!(notice.is_some(), "bug: the quota warning was dropped");
        let messages = rendered.into_messages();
        assert_eq!(messages.len(), 2, "bug: the card, then the notice");
        assert_eq!(
            card(&messages[0]).0,
            WRITTEN_BY_PLATFORM,
            "bug: the buttons' card leads"
        );
        assert!(
            matches!(&messages[1], MessageContent::Text { body } if Some(body) == notice.as_ref()),
            "bug: the notice is sent last: {:?}",
            messages[1]
        );
    }

    /// `WhatsApp`'s `cta_url` button-label cap, a wire value Meta enforces and
    /// canot's renderer honours by falling back to text.
    const CTA_LABEL_MAX: usize = 20;

    #[test]
    fn reconnect_label_fits_a_whatsapp_cta_url_in_every_locale() {
        let registry = MessagingStringsRegistry::new();
        for locale in SUPPORTED_LOCALES {
            let label = registry.get(KEY_PROVIDER_RECONNECT_CTA, locale);
            assert!(
                !label.trim().is_empty(),
                "{locale} reconnect label is empty"
            );
            assert!(
                label.chars().count() <= CTA_LABEL_MAX,
                "{locale} {KEY_PROVIDER_RECONNECT_CTA} is {label:?}, past the cta_url label cap"
            );
        }
    }
}

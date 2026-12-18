// ABOUTME: A message as one plain line (a list row's preview, a topic's title) and a thread named after the athlete's first words
// ABOUTME: A thread nobody named carries the untitled name until the athlete speaks; their first words then become its title
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What a thread is called.
//!
//! A thread is named when it is opened: after its room, else after the agent
//! it was opened with, else with the untitled name
//! ([`pierre_services::conversation_forge::untitled_title`]). The last tier is
//! where a person's "+" without an agent lands, and a list holding several of
//! those is read by what each thread is about, never by the minute it was
//! opened. So an untitled thread takes its name from the athlete's first words
//! in it, the way a topic of the personal thread is titled: [`preview_text`]
//! shapes both.

use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
use pierre_core::models::messaging::rich_text::{parse_markdown, render_plain};
use pierre_core::models::TenantId;
use pierre_database::database::repositories::ChatRepository;
use pierre_database::database::ConversationRecord;
use pierre_services::conversation_forge::is_untitled;
use tracing::{info, warn};

use crate::stages::viz_blocks::strip_markers;

/// Longest preview a list row carries, in characters.
const PREVIEW_CHARS: usize = 120;

/// Shape the newest row's content into a one-line preview.
///
/// Visual markers go (a `⟦viz:0⟧` is a bug in a list row), inline formatting
/// is read and dropped, whitespace runs collapse to one space so a markdown
/// reply reads as one line, and the result is cut at [`PREVIEW_CHARS`]
/// characters — a boundary that never splits a multi-byte character.
///
/// The formatting has to go rather than survive: a list row is drawn as plain
/// text on both clients, with no markdown renderer behind it, so a `**bold**`
/// heading in a reply reached the athlete as visible asterisks. Read with
/// canot's own markdown parser and rendered with its plain-text renderer, so
/// this is the same grammar every channel already speaks.
#[must_use]
pub fn preview_text(content_head: &str) -> String {
    let stripped = render_plain(&parse_markdown(&strip_markers(content_head)));
    let mut preview = String::with_capacity(stripped.len().min(PREVIEW_CHARS * 4));
    for word in stripped.split_whitespace() {
        if !preview.is_empty() {
            preview.push(' ');
        }
        preview.push_str(word);
    }
    preview.chars().take(PREVIEW_CHARS).collect()
}

/// Name `conversation`, as read when `user_id`'s `words` were stored in it,
/// after those words when nobody has named it yet.
///
/// Only a thread still carrying the untitled name ([`is_untitled`]) is
/// renamed, so a title the athlete typed, a room's name and an agent's title
/// all stay. A room is never renamed, even untitled: it is every member's
/// thread, named after its group. Nor is the athlete's personal thread (Home)
/// or their plan thread: each is a place in the app with a name of its own,
/// not a topic. Words that shape to nothing (only a visual marker, only
/// whitespace) leave the name as it is, for the next message.
///
/// Best-effort: a write that fails is logged and leaves the untitled name,
/// which the athlete's next message replaces, and the turn goes on. The log
/// names the thread, never the words, which are the athlete's own.
pub async fn name_after_first_words(
    chat: &dyn ChatRepository,
    strings: &MessagingStringsRegistry,
    conversation: &ConversationRecord,
    user_id: &str,
    tenant_id: TenantId,
    words: &str,
) {
    if keeps_its_name(chat, strings, conversation, tenant_id).await {
        return;
    }
    let title = preview_text(words);
    if title.is_empty() {
        return;
    }
    write_title(chat, conversation, user_id, tenant_id, &title).await;
}

/// Write `title` on `conversation` as `user_id`'s rename, and log what came of
/// it: the thread and the outcome, never the title, which is the athlete's
/// words.
async fn write_title(
    chat: &dyn ChatRepository,
    conversation: &ConversationRecord,
    user_id: &str,
    tenant_id: TenantId,
    title: &str,
) {
    let conversation_id = conversation.id.as_str();
    match chat
        .update_conversation_title(conversation_id, user_id, tenant_id, title)
        .await
    {
        Ok(true) => info!(
            conversation_id,
            "untitled thread named after its first words"
        ),
        Ok(false) => {
            warn!(
                conversation_id,
                "untitled thread kept its name: its writer is no participant"
            );
        }
        Err(e) => {
            warn!(error = %e, conversation_id, "untitled thread kept its name: the rename failed");
        }
    }
}

/// Whether `conversation` keeps its name whatever its first words say: a
/// room, the personal thread, a thread someone named, or the plan thread,
/// whose read comes last so a named thread never pays it.
async fn keeps_its_name(
    chat: &dyn ChatRepository,
    strings: &MessagingStringsRegistry,
    conversation: &ConversationRecord,
    tenant_id: TenantId,
) -> bool {
    conversation.group_id.is_some()
        || conversation.personal
        || !is_untitled(strings, &conversation.title)
        || is_plan_thread(chat, conversation, tenant_id).await
}

/// Whether `conversation` is its owner's plan thread, which keeps its name.
///
/// Asked only of an untitled thread outside a room and Home, so a named
/// thread never pays the read; an untitled plan thread, which keeps that
/// name, pays it on every message. A read that fails counts as the plan
/// thread: a thread left untitled is named by the next message, a plan
/// thread renamed after a topic is not named back.
async fn is_plan_thread(
    chat: &dyn ChatRepository,
    conversation: &ConversationRecord,
    tenant_id: TenantId,
) -> bool {
    match chat
        .plan_thread_conversation(&conversation.user_id, tenant_id)
        .await
    {
        Ok(plan) => plan.is_some_and(|plan| plan.id == conversation.id),
        Err(e) => {
            warn!(
                conversation_id = conversation.id.as_str(),
                error = %e,
                "untitled thread kept its name: whether it is the plan thread could not be read"
            );
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::SUPPORTED_LOCALES;
    use pierre_database::backends::factory::Database;
    use pierre_database::repositories::{NewConversation, SlotClaim};
    use pierre_services::conversation_forge::untitled_title;
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::delegation::{
        add_group_member, create_coachless_group, create_group_agent,
    };
    use pierre_test_support::garmin::create_athlete;
    use pierre_test_support::log_capture::capture_events;
    use tracing::Level;
    use uuid::Uuid;

    use super::*;

    /// An athlete, the catalogue, and the store their threads live in.
    struct Athlete {
        db: Database,
        tenant: TenantId,
        user_id: String,
        strings: MessagingStringsRegistry,
    }

    impl Athlete {
        async fn new() -> Self {
            let db = create_test_db().await.unwrap();
            let (athlete, tenant) = create_athlete(db.repositories()).await.unwrap();
            Self {
                db,
                tenant,
                user_id: athlete.to_string(),
                strings: MessagingStringsRegistry::new(),
            }
        }

        fn chat(&self) -> &dyn ChatRepository {
            self.db.repositories().chat.as_ref()
        }

        /// A thread of theirs titled `title`, in `group`'s room when given.
        async fn thread(&self, title: &str, group: Option<&str>) -> ConversationRecord {
            self.chat()
                .create_conversation(&self.user_id, self.tenant, title, "mock-model", None, group)
                .await
                .unwrap()
        }

        /// Their words in `conversation` as the turn stores them, read back.
        async fn speak(&self, conversation: &ConversationRecord, words: &str) -> String {
            name_after_first_words(
                self.chat(),
                &self.strings,
                conversation,
                &self.user_id,
                self.tenant,
                words,
            )
            .await;
            self.chat()
                .get_conversation(&conversation.id, &self.user_id, self.tenant)
                .await
                .unwrap()
                .unwrap()
                .title
        }
    }

    #[test]
    fn a_preview_is_one_plain_line_cut_at_its_length() {
        assert_eq!(
            preview_text("**Taper**  for\n\n UTMB ⟦viz:0⟧ now"),
            "Taper for UTMB now",
            "bug: the preview kept formatting, a marker or a line break"
        );
        let long = "é".repeat(PREVIEW_CHARS + 5);
        assert_eq!(
            preview_text(&long).chars().count(),
            PREVIEW_CHARS,
            "bug: a long preview was not cut at its length"
        );
    }

    /// A list row is drawn as plain text on both clients — there is no markdown
    /// renderer behind it — so the preview must carry words, not syntax.
    ///
    /// Regression: `/help` replies opened with a `**Compte**` heading and the
    /// sidebar showed the asterisks (observed on dev, 2026-09-02). The reply
    /// itself renders correctly in the transcript; only the row was raw.
    #[test]
    fn a_list_preview_drops_the_formatting_a_row_cannot_render() {
        let preview = preview_text(
            "Commandes disponibles : **Compte**\n- /logout — Délier ce compte\n- `/privacy on`",
        );

        assert_eq!(
            preview, "Commandes disponibles : Compte - /logout — Délier ce compte - /privacy on",
            "the row must read as words: no asterisks, no backticks, one line"
        );
    }

    /// The markers a reply carries for the client's own renderer never belong in
    /// a row either, and an athlete's stray asterisk is not formatting.
    #[test]
    fn a_list_preview_keeps_prose_the_athlete_typed() {
        assert_eq!(
            preview_text("⟦viz:0⟧ 5 x 400m* at threshold"),
            "5 x 400m* at threshold",
            "an unclosed marker is the athlete's own text and survives; the viz marker does not"
        );
    }

    #[tokio::test]
    async fn an_untitled_thread_is_named_after_the_first_words_in_any_language() {
        let athlete = Athlete::new().await;
        for locale in SUPPORTED_LOCALES {
            let untitled = untitled_title(&athlete.strings, locale);
            let thread = athlete.thread(&untitled, None).await;
            assert_eq!(
                athlete
                    .speak(&thread, "How should I **taper**\nfor UTMB?")
                    .await,
                "How should I taper for UTMB?",
                "bug: a thread opened untitled in {locale} kept {untitled:?}"
            );
        }
    }

    #[tokio::test]
    async fn only_the_first_words_name_it() {
        let athlete = Athlete::new().await;
        let thread = athlete
            .thread(&untitled_title(&athlete.strings, "en"), None)
            .await;
        let named = athlete.speak(&thread, "Plan my week").await;
        let renamed = athlete
            .chat()
            .get_conversation(&thread.id, &athlete.user_id, athlete.tenant)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            athlete.speak(&renamed, "And my long run?").await,
            named,
            "bug: a later message renamed a thread its first words had named"
        );
    }

    #[tokio::test]
    async fn a_title_someone_set_is_kept() {
        let athlete = Athlete::new().await;
        for title in ["Agent Marathon", "Bloc hivernal"] {
            let thread = athlete.thread(title, None).await;
            assert_eq!(
                athlete.speak(&thread, "Plan my week").await,
                title,
                "bug: the athlete's first words renamed a thread named {title:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_room_keeps_its_name_even_untitled() {
        let athlete = Athlete::new().await;
        let repos = athlete.db.repositories();
        let member = Uuid::parse_str(&athlete.user_id).unwrap();
        let agent = create_group_agent(repos, member, athlete.tenant)
            .await
            .unwrap();
        let group = create_coachless_group(repos, member, athlete.tenant, &agent, "room")
            .await
            .unwrap();
        add_group_member(repos, group, member, athlete.tenant)
            .await
            .unwrap();
        let untitled = untitled_title(&athlete.strings, "en");
        let room = athlete.thread(&untitled, Some(&group.to_string())).await;
        assert_eq!(
            athlete.speak(&room, "Who runs Saturday?").await,
            untitled,
            "bug: one member's words renamed the room every member reads"
        );
    }

    #[tokio::test]
    async fn the_personal_thread_keeps_its_name_even_untitled() {
        let athlete = Athlete::new().await;
        let untitled = untitled_title(&athlete.strings, "en");
        let thread = athlete.thread(&untitled, None).await;
        assert!(
            athlete
                .chat()
                .designate_personal_conversation(&thread.id, &athlete.user_id, athlete.tenant)
                .await
                .unwrap(),
            "test setup bug: the thread did not become the athlete's personal thread"
        );
        let home = athlete
            .chat()
            .get_conversation(&thread.id, &athlete.user_id, athlete.tenant)
            .await
            .unwrap()
            .unwrap();
        assert!(
            home.personal,
            "test setup bug: the thread does not read as personal"
        );
        assert_eq!(
            athlete.speak(&home, "How was my week?").await,
            untitled,
            "bug: the athlete's first words renamed their personal thread after a topic"
        );
    }

    #[tokio::test]
    async fn the_plan_thread_keeps_its_name_even_untitled() {
        let athlete = Athlete::new().await;
        let untitled = untitled_title(&athlete.strings, "en");
        let claim = athlete
            .chat()
            .create_conversation_within_cap(
                &NewConversation {
                    id: None,
                    user_id: &athlete.user_id,
                    tenant_id: athlete.tenant,
                    title: &untitled,
                    model: "mock-model",
                    agent_id: None,
                    group_id: None,
                    plan_thread: true,
                },
                None,
            )
            .await
            .unwrap();
        let SlotClaim::Claimed(plan) = claim else {
            unreachable!("test setup bug: an uncapped insert was refused at its cap");
        };
        assert_eq!(
            athlete.speak(&plan, "Move my long run to Sunday").await,
            untitled,
            "bug: the athlete's first words renamed their plan thread after a topic"
        );
    }

    /// A thread that cannot be told from the plan thread keeps its name, and
    /// the log says why. The read fails here on an owner id that is not a
    /// uuid: the real store refuses it, so no double stands in for the store.
    #[tokio::test]
    async fn a_failed_plan_thread_read_keeps_the_name() {
        let athlete = Athlete::new().await;
        let untitled = untitled_title(&athlete.strings, "en");
        let thread = athlete.thread(&untitled, None).await;
        let unreadable_owner = ConversationRecord {
            user_id: "not-a-uuid".to_owned(),
            ..thread.clone()
        };
        let (log, capture) = capture_events();
        let title = athlete.speak(&unreadable_owner, "Plan my week").await;
        // The capture ends here: only the call above is read.
        drop(capture);
        assert_eq!(
            title, untitled,
            "bug: a thread was renamed though whether it is the plan thread could not be read"
        );
        let why = "untitled thread kept its name: whether it is the plan thread could not be read";
        let lines: Vec<_> = log
            .drain()
            .into_iter()
            .filter(|event| event.message() == Some(why))
            .collect();
        let [line] = lines.as_slice() else {
            panic!("bug: the failed read was not logged once: {lines:?}");
        };
        assert_eq!(
            line.level,
            Level::WARN,
            "bug: the failed read was not logged as a warning"
        );
        assert_eq!(
            line.field("conversation_id"),
            Some(thread.id.as_str()),
            "bug: the line does not name the thread that kept its name"
        );
    }

    /// A title write that fails leaves the untitled name for the next message,
    /// and the log says why and names the thread, never the athlete's words.
    /// Both failures come from the real store: a writer who is no participant
    /// changes no row, and one whose id is not a uuid is refused.
    #[tokio::test]
    async fn a_failed_title_write_keeps_the_name_and_logs_no_words() {
        let athlete = Athlete::new().await;
        let untitled = untitled_title(&athlete.strings, "en");
        let thread = athlete.thread(&untitled, None).await;
        let words = "Plan my week";
        let stranger = Uuid::new_v4().to_string();
        for (writer, why) in [
            (
                stranger.as_str(),
                "untitled thread kept its name: its writer is no participant",
            ),
            (
                "not-a-uuid",
                "untitled thread kept its name: the rename failed",
            ),
        ] {
            let (log, capture) = capture_events();
            name_after_first_words(
                athlete.chat(),
                &athlete.strings,
                &thread,
                writer,
                athlete.tenant,
                words,
            )
            .await;
            // The capture ends here: only the call above is read.
            drop(capture);
            let title = athlete
                .chat()
                .get_conversation(&thread.id, &athlete.user_id, athlete.tenant)
                .await
                .unwrap()
                .unwrap()
                .title;
            assert_eq!(
                title, untitled,
                "bug: a failed title write by {writer} renamed the thread"
            );
            let events = log.drain();
            let lines: Vec<_> = events
                .iter()
                .filter(|event| event.message() == Some(why))
                .collect();
            let [line] = lines.as_slice() else {
                panic!("bug: the failed write by {writer} was not logged once: {events:?}");
            };
            assert_eq!(
                line.level,
                Level::WARN,
                "bug: the failed write by {writer} was not logged as a warning"
            );
            assert_eq!(
                line.field("conversation_id"),
                Some(thread.id.as_str()),
                "bug: the line does not name the thread that kept its name"
            );
            let carries_words: bool = events
                .iter()
                .flat_map(|event| event.fields.values())
                .any(|value| value.contains(words));
            assert!(
                !carries_words,
                "bug: the log carries the athlete's words: {events:?}"
            );
        }
    }

    #[tokio::test]
    async fn words_that_shape_to_nothing_leave_it_for_the_next_message() {
        let athlete = Athlete::new().await;
        let untitled = untitled_title(&athlete.strings, "en");
        let thread = athlete.thread(&untitled, None).await;
        assert_eq!(
            athlete.speak(&thread, "  ⟦viz:0⟧ \n").await,
            untitled,
            "bug: a thread was named with nothing"
        );
        assert_eq!(
            athlete.speak(&thread, "Plan my week").await,
            "Plan my week",
            "bug: the next words did not name the still-untitled thread"
        );
    }
}

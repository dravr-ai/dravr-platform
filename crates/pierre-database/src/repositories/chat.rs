// ABOUTME: Repository trait definitions for the chat conversation persistence domain
// ABOUTME: The statements written once with $n placeholders; chat_backend.rs emits the implementation per backend
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::AppResult;

use pierre_core::models::UpsertMessageFeedbackParams;
use pierre_core::models::{AddMessageParams, CarriedRead};
use pierre_core::models::{ConversationPage, ConversationParticipant, ConversationRecord};
use pierre_core::models::{MessageFeedbackRecord, MessageRecord, TenantId};
use pierre_core::models::{MessagePage, ThreadTopic};
use pierre_core::transport::TransportPolicy;
use uuid::Uuid;

use super::chat_member_rows::{MemberReplay, ReadableReads, RowRead};
use super::chat_subject::{
    NewSubjectConversation, OpenedSubjectThread, SubjectBinding, SubjectThreads,
};
use super::resumable_turns::ReplyFence;

/// One assistant reply as the claim-verdict backfill reads it: the message,
/// where it was said, and who it was said to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistantMessage {
    /// The message id.
    pub message_id: String,
    /// The conversation it belongs to.
    pub conversation_id: String,
    /// The conversation owner the reply was addressed to.
    pub user_id: String,
    /// The agent that spoke, when the conversation has one.
    pub agent_id: Option<String>,
    /// The reply text.
    pub content: String,
    /// The reply's stamp (carnet#769), inherited by what is derived from it.
    pub transport_policy: TransportPolicy,
    /// The AI-consent keys of what the reply was drawn from (carnet#1157),
    /// inherited by a verdict judged on it (carnet#1170).
    pub ai_consent_sources: Vec<String>,
}

/// What [`ChatRepository::reactivate_conversation`] did to a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reactivation {
    /// The row is not an archived conversation the caller owns in this
    /// tenant — already active, someone else's, or absent. Nothing changed.
    NotArchived,
    /// The row was archived and is active again.
    Reactivated,
    /// The row is archived and stays archived: the owner already has
    /// `current` active conversations, which is at or over the cap.
    AtCap {
        /// The owner's active conversations when the cap was checked.
        current: i64,
    },
}

/// The row [`ChatRepository::create_conversation_within_cap`] writes.
#[derive(Debug, Clone, Copy)]
pub struct NewConversation<'a> {
    /// The id the row takes when the caller chose it; `None` mints one. A row
    /// already holding it fails the insert, so a chosen id never reaches an
    /// existing thread.
    pub id: Option<&'a str>,
    /// The owner, written as the `owner` participant too.
    pub user_id: &'a str,
    /// Tenant that owns the row.
    pub tenant_id: TenantId,
    /// Title the list and the thread header print.
    pub title: &'a str,
    /// Model the thread runs on.
    pub model: &'a str,
    /// Agent bound to the thread, if any.
    pub agent_id: Option<&'a str>,
    /// Coaching group the thread belongs to, if any.
    pub group_id: Option<&'a str>,
    /// Whether the row is its owner's plan thread (carnet#1841), set as it is
    /// written so it is never a plain thread personal adoption could take.
    pub plan_thread: bool,
}

/// What [`ChatRepository::create_conversation_within_cap`] did.
#[derive(Debug, Clone)]
pub enum SlotClaim {
    /// The conversation was created and holds a slot.
    Claimed(Box<ConversationRecord>),
    /// Nothing was written: the owner already has `current` active
    /// conversations, at or over the cap.
    AtCap {
        /// The owner's active conversations when the cap was checked.
        current: i64,
    },
}

/// What [`ChatRepository::open_group_conversation`] did.
#[derive(Debug, Clone)]
pub enum GroupRoomClaim {
    /// The owner already held a conversation in the group's room: this one.
    Held(Box<ConversationRecord>),
    /// The owner held none, and this one was created; it holds a slot.
    Opened(Box<ConversationRecord>),
    /// The owner held none and nothing was written: they already have
    /// `current` active conversations, at or over the cap.
    AtCap {
        /// The owner's active conversations when the cap was checked.
        current: i64,
    },
}

/// One coach's one-athlete room, as the unread count reads it (carnet#1988).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AthleteRoom {
    /// The room's coaching group.
    pub group_id: Uuid,
    /// The room's one athlete, whose own words are counted.
    pub athlete_id: Uuid,
}

/// Chat conversation and message management repository.
///
/// Access is a membership question, not an ownership one. Every method that
/// takes a `user_id` alongside a `conversation_id` answers for a
/// *participant* — a row in `conversation_participants` for that user in
/// that tenant — so an athlete added to someone else's thread reads and
/// posts in it exactly like the owner. The owner is a participant row too.
/// The exceptions are named on the methods that keep owner semantics:
/// deleting a conversation, and the per-user counts and sweeps that size an
/// athlete's own footprint.
#[async_trait]
pub trait ChatRepository: Send + Sync {
    /// Create a new chat conversation.
    ///
    /// `agent_id` references an agent in the `agents` table; the agent's
    /// `system_prompt` is the canonical persona source and is resolved at
    /// runtime via [`AgentsRepository::get_agent_runtime_context`].
    ///
    /// The creator is written as the conversation's `owner` participant in
    /// the same call, so the row is readable through the membership
    /// predicate from the moment it exists.
    async fn create_conversation(
        &self,
        user_id: &str,
        tenant_id: TenantId,
        title: &str,
        model: &str,
        agent_id: Option<&str>,
        group_id: Option<&str>,
    ) -> AppResult<ConversationRecord>;
    /// Create a conversation only while its owner has fewer than `cap`
    /// active conversations — the `max_active_conversations` quota.
    ///
    /// The count and the insert run in one transaction that first takes the
    /// owner's slot lock (a row lock on their `users` row on `PostgreSQL`;
    /// `SQLite` serializes writers on its own), so two concurrent creates —
    /// or a create racing a [`Self::reactivate_conversation`] — cannot both
    /// take the last slot. `None` creates without consulting any cap: a
    /// thread the platform forges to keep a channel alive.
    async fn create_conversation_within_cap(
        &self,
        new: &NewConversation<'_>,
        cap: Option<i64>,
    ) -> AppResult<SlotClaim>;

    /// The conversation `new.user_id` holds in `new.group_id`'s room — the
    /// one [`Self::find_group_conversation`] answers — or, when they hold
    /// none, one created from `new` under `cap` as
    /// [`Self::create_conversation_within_cap`] creates it.
    ///
    /// The lookup and the insert run in one transaction under the owner slot
    /// lock, taken whether or not there is a cap, so two opens racing each
    /// other (two devices, one tap each) end on one room: the second waits
    /// for the first to commit and then finds its row. Nothing in the schema
    /// holds a user to one room per group — a room bound later, or one forged
    /// for a messaging channel, sits beside it — so the lock, not an index,
    /// is what makes this one call find-or-create.
    ///
    /// # Errors
    ///
    /// [`AppError::invalid_input`](pierre_core::errors::AppError::invalid_input)
    /// when `new` names no group; the database error when the transaction fails.
    async fn open_group_conversation(
        &self,
        new: &NewConversation<'_>,
        cap: Option<i64>,
    ) -> AppResult<GroupRoomClaim>;
    /// Get a conversation by ID, when `user_id` is a participant in this tenant.
    ///
    /// This is the membership check every route and pipeline stage reuses:
    /// `None` means either the conversation does not exist or the caller is
    /// not in it, and the two are deliberately indistinguishable.
    async fn get_conversation(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Option<ConversationRecord>>;
    /// One page of the conversations `user_id` participates in — whatever
    /// surface opened them — newest activity first, with the participant's
    /// total alongside so a client pages against the real count.
    ///
    /// Each row carries what a list row shows: the agent's title and
    /// `@handle`, the group's name, the newest `user`/`assistant` row and the
    /// count of such rows written after the caller's read marker. Tool rows
    /// count nowhere. `limit`/`offset` are applied as given; the route clamps
    /// them.
    ///
    /// `readable` is the strictest stamp the caller may read (carnet#769):
    /// with [`TransportPolicy::AnyTransport`] a thread opened from a
    /// first-party-only activity is left out, and every count and preview
    /// reads only unstamped rows — in the statement, so the page fills.
    /// `subjects` leaves out, for an outside client, a coach's thread about a
    /// member who does not share with them ([`SubjectThreads`]).
    async fn list_conversations(
        &self,
        user_id: &str,
        tenant_id: TenantId,
        limit: i64,
        offset: i64,
        readable: TransportPolicy,
        subjects: SubjectThreads,
    ) -> AppResult<ConversationPage>;
    /// Count every conversation `user_id` participates in, in this tenant —
    /// the `total` of [`Self::list_conversations`]. Membership semantics, so
    /// it must never size a quota: that is [`Self::count_conversations`].
    /// `readable` and `subjects` leave out what [`Self::list_conversations`]
    /// leaves out.
    async fn count_participating_conversations(
        &self,
        user_id: &str,
        tenant_id: TenantId,
        readable: TransportPolicy,
        subjects: SubjectThreads,
    ) -> AppResult<i64>;
    /// Whether `user_id` shares a private conversation with another account:
    /// added to one another account owns (whose rows they read as a
    /// participant), or owning one another account was added to (who reads
    /// and posts beside them). Across tenants; a group's room is left out,
    /// since who reads a group is the group's membership.
    async fn shares_a_private_thread(&self, user_id: Uuid) -> AppResult<bool>;
    /// Every athlete a thread `user_id` owns is about, across tenants and
    /// whatever the thread's state: whom a coach's threads name, even once
    /// they coach them no longer.
    async fn list_subject_thread_athletes(&self, user_id: Uuid) -> AppResult<Vec<Uuid>>;
    /// The groups of every room conversation `user_id` owns or takes part in.
    ///
    /// Across tenants and whatever the thread's state: the rooms still listed
    /// to them, whether or not they belong to the group now.
    async fn list_room_thread_groups(&self, user_id: Uuid) -> AppResult<Vec<String>>;
    /// Advance `user_id`'s read marker on a conversation they participate in.
    ///
    /// `up_to_message_id` names the row the athlete has seen; `None` means the
    /// newest `user`/`assistant` row. The marker is monotonic — it never moves
    /// backwards, so a stale client re-marking an older row cannot resurrect
    /// unread rows — and it is the participant's own: another member's marker
    /// is untouched. Returns `false` when the caller is not a participant or
    /// the named message is not in this conversation, both of which the route
    /// answers with 404; a conversation with no rows yet marks nothing and
    /// still returns `true`.
    async fn mark_conversation_read(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        up_to_message_id: Option<&str>,
    ) -> AppResult<bool>;
    /// Advance `user_id`'s read marker on a room conversation to room entry
    /// `entry_id`: a room thread shows the room's transcript, whose entries
    /// never land in the reader's own conversation (carnet#1988). Monotonic,
    /// as [`Self::mark_conversation_read`] is. `false` when the caller is not
    /// a participant, or the entry is not one of the conversation's own
    /// group (a conversation tied to no group included).
    async fn mark_conversation_read_to_entry(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        entry_id: Uuid,
    ) -> AppResult<bool>;
    /// The rooms of `rooms` holding words of their athlete unread by `coach`,
    /// the newest first (carnet#1988): an entry the athlete wrote (`member`),
    /// that `coach` may read with `readable` by the room's one consent rule,
    /// newer than `coach`'s read marker on their own copy of the room. A room
    /// `coach` never opened has no marker, so all of it is unread. The
    /// agent's replies are not counted.
    async fn list_unread_athlete_rooms(
        &self,
        coach: Uuid,
        rooms: &[AthleteRoom],
        readable: &[String],
    ) -> AppResult<Vec<AthleteRoom>>;
    /// Whether `user_id`'s read marker on the conversation covers message
    /// `message_id` — the same rule the list's unread badge counts by.
    /// `false` when the caller is not a participant or the message is not in
    /// this conversation.
    async fn has_read_message(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        message_id: &str,
    ) -> AppResult<bool>;
    /// Clear `user_id`'s read marker — "mark unread": every `user`/`assistant`
    /// row counts as unread again. Returns `false` when the caller is not a
    /// participant.
    async fn clear_conversation_read_marker(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;
    /// Update conversation title (any participant)
    async fn update_conversation_title(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        title: &str,
    ) -> AppResult<bool>;
    /// Stamp a conversation's channel of origin (`telegram`/`whatsapp`/…) into
    /// the durable `channel_type` column. Used by messaging-ingress so the
    /// client badge survives a later title rename. Tenant-scoped.
    async fn set_conversation_channel(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        channel_type: &str,
    ) -> AppResult<bool>;
    /// Delete a conversation and its messages.
    ///
    /// Owner-only: `user_id` must be the conversation's `user_id` column, not merely a
    /// participant. Returns `false` for a participant who is not the owner, so the route can tell
    /// "not yours to delete" from "not found".
    ///
    /// The A2A tasks that ran in it go in the same transaction: each keeps its own copy of the
    /// question and the reply, keyed by `context_id`, so no foreign key takes it along.
    async fn delete_conversation(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;
    /// [`Self::delete_conversation`], only while no message is in the conversation: a thread
    /// opened for a write that then failed goes, and one somebody wrote into meanwhile stays.
    ///
    /// The check and the delete are one decision: a message insert racing it either commits
    /// first and keeps the conversation, or waits and then finds it gone. Returns `false`,
    /// deleting nothing, when a message is in it or when `user_id` does not own it in `tenant_id`.
    async fn delete_conversation_if_empty(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;
    /// Add a message to a conversation (verifies the user is a participant)
    async fn add_message(&self, params: &AddMessageParams<'_>) -> AppResult<MessageRecord>;
    /// [`Self::add_message`], recording `carried`, every group member read the row drew on with
    /// how it was read, in the same transaction (carnet#1511 call 19): the row is stored with
    /// them or not at all, never about nobody. Every row this writes is marked as written with its
    /// record, carrying none or some.
    async fn add_message_about(
        &self,
        params: &AddMessageParams<'_>,
        carried: &[CarriedRead],
    ) -> AppResult<MessageRecord>;
    /// [`Self::add_message_about`] for a recorded turn's reply, written only while `fence`'s run
    /// still holds the turn's row, renewed in the same transaction (carnet#1352). `None`,
    /// writing nothing, when another run took the row over.
    async fn add_fenced_message_about(
        &self,
        params: &AddMessageParams<'_>,
        carried: &[CarriedRead],
        fence: &ReplyFence<'_>,
    ) -> AppResult<Option<MessageRecord>>;
    /// Every stored row of a conversation, oldest first, for a participant, whatever group member
    /// a row is about: a check of what the thread holds, never what a person is shown. A person's
    /// read of the transcript is [`Self::get_readable_messages`], under the withholding rule
    /// `pierre_services::transcript_reading` decides (carnet#1422).
    async fn get_messages(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Vec<MessageRecord>>;
    /// Every row of a conversation its participant `user_id` reads, oldest
    /// first: none that restates a read outside `readable`, the reads the
    /// reader may read (carnet#1422, carnet#1511 call 19) — a row carrying
    /// another, or after one in its topic. [`Self::get_message_page`] serves
    /// a window under the same rule.
    async fn get_readable_messages(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        readable: ReadableReads<'_>,
    ) -> AppResult<Vec<MessageRecord>>;
    /// Whether [`Self::get_readable_messages`] leaves the row `message_id`
    /// out for a reader who may read only the `readable` reads.
    async fn message_withheld(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        message_id: &str,
        readable: ReadableReads<'_>,
    ) -> AppResult<bool>;
    /// One window of a thread for a participant, oldest first: the newest `limit` rows
    /// before `before` on `(created_at, id)`, else the newest; an unknown `before` reads none.
    /// No row is served that restates a read outside `readable`, the reads the reader may
    /// read (carnet#1422): a row carrying another, or after one in its topic.
    async fn get_message_page(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        before: Option<&str>,
        limit: i64,
        readable: ReadableReads<'_>,
    ) -> AppResult<MessagePage>;
    /// A thread's topics for a participant, newest first: one per divider, plus its opening.
    async fn list_topics(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        limit: i64,
    ) -> AppResult<Vec<ThreadTopic>>;
    /// Get recent messages for a conversation (verifies the user is a participant)
    ///
    /// `readable` is the strictest stamp a returned row may carry
    /// (carnet#769): [`TransportPolicy::AnyTransport`] leaves stamped rows
    /// out in the statement itself, so `limit` counts only readable rows.
    async fn get_recent_messages(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        limit: i64,
        readable: TransportPolicy,
    ) -> AppResult<Vec<MessageRecord>>;

    /// The id of the newest message the athlete asked in a conversation they take part in: a
    /// `user` row that is not a slash command. `None` when the thread holds none. A live read
    /// that outran its turn compares it with the message that asked it, to tell whether the
    /// athlete has moved on.
    async fn latest_user_message_id(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Option<String>>;

    /// Whether the athlete wrote anything at or after `since`, in any conversation of their own
    /// — the in-app thread or a messaging DM, both of which store the athlete's words as `user`
    /// rows. A routine reads it so it never posts into a conversation the athlete is in the
    /// middle of (ADR-036).
    async fn user_wrote_since(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        since: Timestamp,
    ) -> AppResult<bool>;

    /// Whether `user_id` themselves wrote anything after `after` and up to `until`, in any
    /// conversation of their own in `tenant_id`. Someone else's words in a conversation they
    /// share are not theirs. A routine's change offer reads it to tell a post its recipient
    /// wrote back after from one they left unanswered (carnet#1793).
    async fn user_wrote_between(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        after: Timestamp,
        until: Timestamp,
    ) -> AppResult<bool>;

    /// [`Self::get_recent_messages`] for a turn's prompt, under `replay`: a legacy row about a
    /// group member ([`MessageRecord::about_user_id`]) is returned only when that member is one
    /// the turn may read (carnet#1174), no legacy row at all where the replay takes only recorded
    /// rows (carnet#1511 call 17), and no row at or after the first row carrying a read the turn
    /// may not read, which restates it, but the turn's own (carnet#1422). Every rule is in the
    /// statement itself, so `limit` counts only rows the turn may replay.
    async fn get_recent_prompt_messages(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        limit: i64,
        readable: TransportPolicy,
        replay: MemberReplay<'_>,
    ) -> AppResult<Vec<MessageRecord>>;

    /// Every read a conversation's rows carry since its newest divider, oldest first, for a
    /// participant `user_id` (carnet#1174, carnet#1422, carnet#1511 call 19): each carried read,
    /// the member a legacy row names, and the author of each row another participant wrote —
    /// what decides what of the thread a turn may replay, and what it reads.
    async fn list_member_reads(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Vec<RowRead>>;

    /// Every read a conversation's rows carry, in any topic, by key, for a participant: the
    /// reads whose readers decide what of the whole transcript a reader is served (carnet#1422).
    async fn list_thread_read_keys(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Vec<String>>;

    /// Every row of a conversation its participant `user_id` may file as durable text, oldest
    /// first (carnet#1511 A20): only in a conversation they own, only a row written with its
    /// record, by them (the agent's replies to them included), carrying no read of anyone else.
    /// A legacy row only when `legacy`: its reads cannot be known, and a durable text such as an
    /// agent's system prompt can be bound to a room others read, so the caller passes it only
    /// for an owner who never had anyone else's data within reach.
    async fn get_durable_messages(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        legacy: bool,
    ) -> AppResult<Vec<MessageRecord>>;

    /// The conversation holding the row `message_id`, for a participant of it: what a copy of the
    /// row elsewhere (a messaging outbound row) is decided by. `None` when none they read holds it.
    async fn message_conversation(
        &self,
        message_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Option<String>>;

    /// The row `message_id` of a conversation, for a participant of it: the stored question a
    /// resumed turn answers (carnet#1352). `None` when the participant reads no such row.
    async fn get_message(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        message_id: &str,
    ) -> AppResult<Option<MessageRecord>>;

    /// Replace the `content_blocks` of the stopped notice `message_id`, for a participant:
    /// the one rewrite a stored row takes, so the envelope notice a stopped turn's writes
    /// earned reaches the notice the stop request wrote (carnet#1519). `false` when none matches.
    async fn set_stopped_notice_blocks(
        &self,
        message_id: &str,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        content_blocks: &str,
    ) -> AppResult<bool>;

    /// Every assistant message in `tenant_id`, oldest first, from `since`
    /// on and past the `after_message_id` cursor when it names a stored
    /// message: the claim-verdict backfill's tenant-wide walk. An unknown
    /// cursor id walks from the start, as no cursor does.
    async fn list_assistant_messages_after(
        &self,
        tenant_id: TenantId,
        since: Option<Timestamp>,
        after_message_id: Option<&str>,
        limit: i64,
    ) -> AppResult<Vec<AssistantMessage>>;

    /// Upsert the caller's thumbs up/down feedback on a single message.
    ///
    /// Keyed on `(message_id, user_id)`: a repeat rating overwrites the prior one and refreshes
    /// the comment + `updated_at`. The write only lands when the message belongs to a
    /// conversation the caller participates in, in this tenant — otherwise it returns `NotFound`.
    async fn upsert_message_feedback(
        &self,
        params: &UpsertMessageFeedbackParams<'_>,
    ) -> AppResult<MessageFeedbackRecord>;

    /// Remove the caller's feedback on a message (thumbs toggle-off).
    /// Tenant-scoped; returns `false` when no feedback row existed.
    async fn delete_message_feedback(
        &self,
        message_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// Load all of the caller's feedback rows for a conversation, so the
    /// client can re-render thumbs state after a reload. Tenant-scoped.
    async fn get_conversation_feedback(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Vec<MessageFeedbackRecord>>;

    /// One feedback row by its id, for the athlete who gave it in this
    /// tenant: what the team answers when it replies to a rating from Slack.
    async fn get_message_feedback(
        &self,
        feedback_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Option<MessageFeedbackRecord>>;
    /// Count the active conversations a user *owns* in a tenant. Owner
    /// semantics on purpose: this sizes the `max_active_conversations` quota,
    /// and a thread someone else opened must not count against the athlete
    /// added to it. Active means not archived: a thread `/reset` retired
    /// stays readable but no longer holds a slot. The personal thread holds
    /// none either (carnet#840), nor does a coach's thread about one athlete
    /// (carnet#1070).
    async fn count_conversations(&self, user_id: &str, tenant_id: TenantId) -> AppResult<i64>;

    /// Archive a conversation the caller owns, freeing its slot in the
    /// `max_active_conversations` quota. The thread and its messages stay
    /// readable. Returns `true` when an active row was archived, `false` when
    /// the caller does not own it in this tenant or it was already archived.
    async fn archive_conversation(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// Whether `conversation_id` is an archived conversation `user_id` owns
    /// in this tenant. `false` for an active row, someone else's, or none.
    async fn is_conversation_archived(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// Return an archived conversation the caller owns to the active set.
    ///
    /// With `cap`, the row is reactivated only while the owner has fewer than `cap` active
    /// conversations, decided under the same owner slot lock
    /// [`Self::create_conversation_within_cap`] takes, in one transaction. A row that holds no
    /// slot once active — the personal thread, a coach's thread about one athlete — is
    /// reactivated whatever the count. `None` reactivates without consulting any cap — the
    /// caller restoring a thread it archived moments earlier. A row that is not archived, not
    /// the caller's, or not in this tenant is [`Reactivation::NotArchived`]: it holds no slot of
    /// theirs.
    async fn reactivate_conversation(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
        cap: Option<i64>,
    ) -> AppResult<Reactivation>;

    /// Get recently updated conversations of `scope`: one tenant, or across
    /// all tenants (admin view)
    ///
    /// Returns the last `limit` conversations ordered by `updated_at` descending.
    /// Includes the associated `user_id` for display. Used by the admin activity dashboard.
    async fn get_recent_conversations_admin(
        &self,
        scope: AdminScope,
        limit: i64,
    ) -> AppResult<Vec<ConversationRecord>>;

    /// Count the conversations of `scope` updated since a given timestamp (admin view)
    async fn count_active_conversations_since(
        &self,
        scope: AdminScope,
        since: &str,
    ) -> AppResult<i64>;

    /// Attach an agent session id to an existing conversation row (Tier 4
    /// cross-channel continuity). Tenant-scoped; returns `false` if the
    /// conversation does not exist.
    async fn set_conversation_session_id(
        &self,
        conversation_id: &str,
        session_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// Set (or clear) the guided pillar-onboarding state JSON on a conversation.
    ///
    /// `/pillars` writes the active state to enter onboarding mode; the flow
    /// clears it (`None`) once all pillars are covered. Tenant-scoped; returns
    /// `false` if the conversation does not exist.
    async fn set_conversation_onboarding_state(
        &self,
        conversation_id: &str,
        onboarding_state: Option<&str>,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// Set (or clear) the guided-interview state only while the column still
    /// holds `expected` — a compare-and-set on the conversation row.
    ///
    /// An LLM turn reads this column when it starts and writes it back tens of
    /// seconds later, while slash commands are handled synchronously in the
    /// webhook path outside the dispatch lock. An athlete who types
    /// `/calibrate` mid-turn therefore has a fresh interview written under the
    /// running turn, and a blind write-back would replace it with the snapshot
    /// that turn loaded — reverting the interview they just started. Passing
    /// the turn-start value as `expected` makes that write a no-op instead.
    ///
    /// `expected` is matched NULL-safely, so "the conversation carried no
    /// state" is a value like any other. Tenant-scoped; returns `true` when the
    /// row was updated and `false` when it was not — either because a newer
    /// state owns the column or because the conversation does not exist.
    async fn compare_and_set_conversation_onboarding_state(
        &self,
        conversation_id: &str,
        expected: Option<&str>,
        onboarding_state: Option<&str>,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// The raw `onboarding_state` JSON of this user's conversations that carry
    /// one, newest-updated first, capped at `limit`.
    ///
    /// Keyed on the athlete rather than one conversation, because a `tools/call` arriving on the
    /// `/mcp` endpoint has no conversation in scope and the guided-flow write guard still has to
    /// answer "is an interview running for this athlete right now?". Returns the columns verbatim —
    /// whether a stored state is *active* or a finished marker is the caller's read
    /// (`OnboardingState::from_column`), so the two never disagree. Tenant-scoped.
    async fn list_user_onboarding_states(
        &self,
        user_id: &str,
        tenant_id: TenantId,
        limit: i64,
    ) -> AppResult<Vec<String>>;

    /// Attach a coaching group id to an existing conversation row.
    ///
    /// Used by the messaging-ingress auto-bind path to retrofit `chat_conversations.group_id` onto
    /// a conversation that pre-dates the channel/group binding (legacy sessions, or a freshly
    /// forged self-heal conversation). Tenant-scoped; returns `false` if the conversation does not
    /// exist, or when it is a coach's thread about one athlete, which is never made a room.
    async fn set_conversation_group_id(
        &self,
        conversation_id: &str,
        group_id: Option<&str>,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// The active conversation `user_id` owns in `tenant_id` that is bound to
    /// `group_id` — the user's own copy of the group's chat — or `None` when
    /// they have none there. When several exist, the most recently active.
    async fn find_group_conversation(
        &self,
        user_id: &str,
        tenant_id: TenantId,
        group_id: &str,
    ) -> AppResult<Option<ConversationRecord>>;

    /// The most recently active conversation that is `user_id`'s alone in
    /// `tenant_id` — in-app, bound to no group, shared with nobody, about no
    /// single activity, and not archived — or `None` when they have none.
    ///
    /// The thread a personal one is adopted from when none is designated yet.
    /// "Alone" is the predicate an onboarding reset clears by, so the adopted
    /// thread is one a reset would consider the athlete's own.
    async fn latest_personal_conversation(
        &self,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Option<ConversationRecord>>;

    /// The thread `user_id` last touched on `channel_type` in `tenant_id`, kept
    /// to their own and alone: not archived, in no room, about no other athlete.
    async fn latest_channel_thread(
        &self,
        user_id: &str,
        tenant_id: TenantId,
        channel_type: &str,
    ) -> AppResult<Option<ConversationRecord>>;

    /// `user_id`'s personal thread in `tenant_id`, or `None` before one is
    /// designated (carnet#840).
    async fn personal_conversation(
        &self,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Option<ConversationRecord>>;

    /// Make `conversation_id` its owner's personal thread in `tenant_id`.
    ///
    /// `Ok(false)` when it is not a thread `user_id` owns outside any room and
    /// about no other athlete, or when another thread already holds the
    /// designation — a race the unique index settles, after which the caller
    /// reads the winner. Designating the thread that already holds it answers
    /// `Ok(false)` too: only the call that made the designation is told it
    /// did, so an adoption's one-time divider is written once.
    async fn designate_personal_conversation(
        &self,
        conversation_id: &str,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// `user_id`'s own plan thread in `tenant_id`, or `None` before one is
    /// designated (carnet#1841).
    async fn plan_thread_conversation(
        &self,
        user_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Option<ConversationRecord>>;

    /// Open the coach's thread about one athlete: the one they already have
    /// in this tenant, active again and bound to `new`'s group and agent, or a
    /// new one when they have none (carnet#1070).
    ///
    /// One per coach per athlete per tenant, settled by a unique index, so two
    /// opens racing each other end on the same thread. Outside the
    /// `max_active_conversations` cap: there is one per athlete coached. The
    /// row is never a room nor the coach's personal thread. Whether the coach
    /// may act for the athlete is the caller's check, made before this.
    async fn open_subject_conversation(
        &self,
        new: &NewSubjectConversation<'_>,
    ) -> AppResult<OpenedSubjectThread>;

    /// `user_id`'s thread about `athlete` in `tenant_id` as it stands,
    /// archived or not, or `None` with none. Nothing is touched.
    async fn subject_conversation(
        &self,
        user_id: &str,
        tenant_id: TenantId,
        athlete: Uuid,
    ) -> AppResult<Option<ConversationRecord>>;

    /// Bind the coach's thread about one athlete to another group, touching
    /// nothing else of it ([`SubjectBinding`]); `false` when none is bound so.
    async fn bind_subject_conversation(&self, binding: &SubjectBinding<'_>) -> AppResult<bool>;

    /// The id of the newest divider row in `conversation_id` — the row the
    /// current topic of a personal thread opened with — or `None` while the
    /// thread has none.
    async fn latest_divider_id(
        &self,
        conversation_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Option<String>>;

    /// Point an existing conversation at a different agent.
    ///
    /// A messaging channel holds one long-lived conversation per athlete, so
    /// the agent they pick has to reach the thread they are already in.
    /// Rebinding the row does that while keeping the history; forging a fresh
    /// conversation is what `/reset` does, and losing the thread was the price
    /// of every agent change before this existed.
    ///
    /// Tenant-scoped; returns `false` if the conversation does not exist.
    async fn set_conversation_agent_id(
        &self,
        conversation_id: &str,
        agent_id: Option<&str>,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// Add `user_id` to a conversation as a `member`, recorded as added by
    /// `added_by`. Idempotent: re-adding an existing participant returns the
    /// row that already exists (the owner keeps the `owner` role).
    ///
    /// The conversation must exist in `tenant_id`; otherwise `NotFound`.
    /// Whether `user_id` belongs to that tenant is the caller's check —
    /// the route refuses a cross-tenant add before reaching here.
    async fn add_participant(
        &self,
        conversation_id: &str,
        tenant_id: TenantId,
        user_id: &str,
        added_by: &str,
    ) -> AppResult<ConversationParticipant>;

    /// Remove a `member` from a conversation. Returns `false` when there was
    /// no such member row — including when `user_id` is the owner, whose row
    /// this never touches. Tenant-scoped.
    async fn remove_participant(
        &self,
        conversation_id: &str,
        tenant_id: TenantId,
        user_id: &str,
    ) -> AppResult<bool>;

    /// Every participant of a conversation, owner first, then members in the
    /// order they were added. Tenant-scoped; an unknown conversation yields
    /// an empty list, which is why callers gate on `get_conversation` first.
    async fn list_participants(
        &self,
        conversation_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<Vec<ConversationParticipant>>;

    /// Whether `agent_id` has already introduced itself in `thread_id`: the
    /// coaching group id of a shared room, else the conversation id.
    /// Tenant-scoped.
    async fn has_agent_introduction(
        &self,
        thread_id: &str,
        agent_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<bool>;

    /// Record that `agent_id` has introduced itself in `thread_id`, once a
    /// reply that named it reached the thread. Idempotent.
    async fn record_agent_introduction(
        &self,
        thread_id: &str,
        agent_id: &str,
        tenant_id: TenantId,
    ) -> AppResult<()>;

    /// Write an agent's opening row and record its introduction in
    /// `thread_id`, in one transaction (carnet#735).
    ///
    /// `None`, with nothing written, when `agent_id` was already introduced in
    /// the thread — the ledger row is what makes the opening once per agent
    /// per thread, even when two binds race. The ledger tenant is the
    /// message's.
    async fn add_agent_welcome(
        &self,
        params: &AddMessageParams<'_>,
        thread_id: &str,
        agent_id: &str,
    ) -> AppResult<Option<MessageRecord>>;
}

/// How many leading characters of the newest row travel with a list row.
///
/// The route shapes the preview (marker strip, whitespace collapse, 120
/// characters); this bound keeps a thread whose last reply is a full training
/// plan from shipping the whole plan to draw one line. An `i32`, because
/// Postgres' `SUBSTR` takes an `int4` and `SQLite` takes either.
pub(crate) const CONTENT_HEAD_CHARS: i32 = 512;

/// The seventeen columns every conversation read returns, in the order
/// `impl_chat_repository!`'s `conversation_from_row` reads them, aliased
/// on `c` so the same list serves a joined read and a plain one.
macro_rules! conversation_columns {
    () => {
        "c.id, c.user_id, c.tenant_id, c.title, c.model, c.agent_id, c.session_id, \
         c.total_tokens, c.created_at, c.updated_at, c.group_id, c.channel_type, \
         c.onboarding_state, c.archived_at, c.personal, c.subject_user_id, c.subject_group_id"
    };
}
pub(crate) use conversation_columns;

/// The seventeen columns every message read returns.
macro_rules! message_columns {
    () => {
        "m.id, m.conversation_id, m.role, m.content, m.token_count, m.prompt_tokens, \
         m.model, m.finish_reason, m.content_blocks, m.created_at, m.first_party_only, \
         m.channel_type, m.about_user_id, m.turn_attempted_write, m.ai_consent_sources, m.answered_by, m.answered_by_tenant_id"
    };
}
pub(crate) use message_columns;

/// Whether row `$row` is unread for participant `p`: written after their
/// read marker, or they have never read the thread. The one definition of
/// unread, shared by the list's badge, the single-message check and a room
/// entry against the coach's own copy of the room (carnet#1988).
macro_rules! row_unread {
    ($row:literal) => {
        concat!(
            "(p.last_read_at IS NULL OR ",
            $row,
            ".created_at > p.last_read_at)"
        )
    };
}
pub(crate) use row_unread;

/// The membership predicate every participant-scoped read shares: the
/// caller has a participant row on the conversation in the conversation's
/// tenant, and the conversation is either in the caller's tenant or a
/// group room. `$1` is the conversation, `$2` the caller, `$3` the tenant.
///
/// A GROUP row is authorized by the participant row rather than by the
/// caller's tenant. Every other query in this crate gates on the CALLER's
/// tenant, and a 1:1 thread still does here. A channel group cannot: its
/// session and its conversation are stored under the channel/bot tenant on
/// purpose, because a room's members may span tenants and its
/// `coaching_group` must resolve to ONE row for all of them
/// (`messaging_ingress/session.rs`, shipped 543c4c32f). Measured on deployed
/// dev 2026-09-03: all 14 group conversations sat in the bot tenant and five
/// of their six owners were not members of it, so every one of those rooms
/// was invisible in web and mobile while working in Telegram. For a group
/// row the participant row is the stronger statement anyway — it names this
/// person on this thread, where a shared tenant only says they are in the
/// same building. `p.tenant_id = c.tenant_id` keeps a stray cross-tenant
/// membership from granting anything, and a non-participant still matches
/// nothing at all. Writes are unchanged and still require the caller's tenant.
macro_rules! participant_scope {
    () => {
        "p.user_id = $2 AND p.tenant_id = c.tenant_id \
         AND (c.tenant_id = $3 OR c.group_id IS NOT NULL)"
    };
}
pub(crate) use participant_scope;

/// Insert the conversation row. `$n` placeholders throughout this module:
/// sqlx accepts them on `SQLite` as well as Postgres. Ids the caller holds
/// as text bind through the backend's codec (`user_id` and `group_id` are
/// `uuid` columns on Postgres, TEXT on `SQLite`); timestamps bind as
/// `Timestamp` on both, which sqlx-sqlite writes as the RFC 3339 text
/// the columns hold there.
pub(crate) const CREATE_CONVERSATION_SQL: &str = r"
    INSERT INTO chat_conversations (id, user_id, tenant_id, title, model, agent_id, group_id, total_tokens, created_at, updated_at, plan_thread)
    VALUES ($1, $2, $3, $4, $5, $6, $7, 0, $8, $8, $9)";

/// The owner's participant row, written in the same transaction as the
/// conversation: every read path answers through the membership predicate,
/// so a conversation without its owner row would be invisible to the
/// athlete who just opened it.
pub(crate) const CREATE_OWNER_PARTICIPANT_SQL: &str = r"
    INSERT INTO conversation_participants (conversation_id, user_id, tenant_id, role, added_by, added_at)
    VALUES ($1, $2, $3, $4, $2, $5)";

/// One conversation, for a participant.
pub(crate) const GET_CONVERSATION_SQL: &str = concat!(
    "SELECT ",
    conversation_columns!(),
    " FROM chat_conversations c \
     WHERE c.id = $1 \
       AND (c.tenant_id = $3 OR c.group_id IS NOT NULL) \
       AND EXISTS ( \
         SELECT 1 FROM conversation_participants p \
         WHERE p.conversation_id = c.id AND p.user_id = $2 \
           AND p.tenant_id = c.tenant_id \
       )"
);

/// Rename a conversation, for a participant in the caller's tenant.
pub(crate) const UPDATE_TITLE_SQL: &str = r"
    UPDATE chat_conversations
    SET title = $1, updated_at = $2
    WHERE id = $3 AND tenant_id = $5
      AND EXISTS (
        SELECT 1 FROM conversation_participants p
        WHERE p.conversation_id = chat_conversations.id AND p.user_id = $4 AND p.tenant_id = $5
      )";

/// Stamp a conversation's channel of origin, for a participant.
pub(crate) const SET_CHANNEL_SQL: &str = r"
    UPDATE chat_conversations
    SET channel_type = $1
    WHERE id = $2 AND tenant_id = $4
      AND EXISTS (
        SELECT 1 FROM conversation_participants p
        WHERE p.conversation_id = chat_conversations.id AND p.user_id = $3 AND p.tenant_id = $4
      )";

/// Insert a message only when the caller is a participant of the
/// conversation in this tenant, authored by that participant (`$10`), and
/// marked as written with its record of the reads it carries, recorded
/// beside it in the same transaction (carnet#1511 calls 17 and 19).
pub(crate) const ADD_MESSAGE_SQL: &str = r"
    INSERT INTO chat_messages (id, conversation_id, role, content, token_count, finish_reason, created_at, prompt_tokens, model, content_blocks, first_party_only, channel_type, about_user_id, turn_attempted_write, author_user_id, audience_recorded, ai_consent_sources, answered_by, answered_by_tenant_id)
    SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $12, $13, $14, $15, $16, $10, TRUE, $17, $18, $19
    WHERE EXISTS (
        SELECT 1 FROM chat_conversations c
        JOIN conversation_participants p ON p.conversation_id = c.id
        WHERE c.id = $2 AND c.tenant_id = $11 AND p.user_id = $10 AND p.tenant_id = $11
    )";

/// Touch the conversation and add the message's tokens to its total.
pub(crate) const BUMP_CONVERSATION_TOKENS_SQL: &str = r"
    UPDATE chat_conversations
    SET updated_at = $1, total_tokens = total_tokens + $2
    WHERE id = $3 AND tenant_id = $4";

/// Touch the conversation.
pub(crate) const TOUCH_CONVERSATION_SQL: &str = r"
    UPDATE chat_conversations
    SET updated_at = $1
    WHERE id = $2 AND tenant_id = $3";

/// Every message of a conversation, oldest first, for a participant.
pub(crate) const GET_MESSAGES_SQL: &str = concat!(
    "SELECT ",
    message_columns!(),
    " FROM chat_messages m \
     JOIN chat_conversations c ON m.conversation_id = c.id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.conversation_id = $1 AND ",
    participant_scope!(),
    " ORDER BY m.created_at ASC, m.id ASC"
);

/// The newest `$4` messages of a conversation, newest first, for a
/// participant; the caller reverses them.
pub(crate) const GET_RECENT_MESSAGES_SQL: &str = concat!(
    "SELECT ",
    message_columns!(),
    " FROM chat_messages m \
     JOIN chat_conversations c ON m.conversation_id = c.id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.conversation_id = $1 AND (m.first_party_only = FALSE OR $5) AND ",
    participant_scope!(),
    " ORDER BY m.created_at DESC, m.id DESC \
     LIMIT $4"
);

/// A user's own active conversations in a tenant (owner semantics): the rows
/// no `/reset` has archived. The personal thread is not one of them: it is the
/// one thread every athlete has, never one they chose to open, so it holds no
/// slot of the cap they manage (carnet#840). Nor is a coach's thread bound to
/// one athlete: there is one per athlete they coach, so the roster already
/// bounds them, and a cap would leave a coach unable to open an athlete's
/// plan (carnet#1070). Nor is the athlete's own plan thread: one per athlete,
/// opened by their Plan tab (carnet#1841).
pub(crate) const COUNT_CONVERSATIONS_SQL: &str = r"
    SELECT COUNT(*)
    FROM chat_conversations
    WHERE user_id = $1 AND tenant_id = $2 AND archived_at IS NULL AND personal = FALSE
      AND subject_user_id IS NULL AND plan_thread = FALSE";

/// The owner slot lock: every decision that can take one of a user's
/// `max_active_conversations` slots runs this first, in its transaction.
/// `$lock` is the backend's clause — `FOR NO KEY UPDATE` on `PostgreSQL`,
/// which serializes slot decisions for one user while leaving rows that only
/// reference the user (a foreign-key share lock) unblocked; nothing on
/// `SQLite`, whose single writer already serializes them.
macro_rules! owner_slot_lock_sql {
    ($lock:literal) => {
        concat!("SELECT 1 FROM users WHERE id = $1 ", $lock)
    };
}
pub(crate) use owner_slot_lock_sql;

/// The newest conversations of tenant `$1`, or of every tenant when it binds
/// `NULL`, for the admin console.
pub(crate) const RECENT_CONVERSATIONS_ADMIN_SQL: &str = concat!(
    "SELECT ",
    conversation_columns!(),
    " FROM chat_conversations c \
     WHERE ($1 IS NULL OR c.tenant_id = $1) \
     ORDER BY c.updated_at DESC \
     LIMIT $2"
);

/// Conversations of tenant `$1`, or of every tenant when it binds `NULL`,
/// touched since an instant.
pub(crate) const COUNT_ACTIVE_SINCE_SQL: &str = "SELECT COUNT(*) FROM chat_conversations WHERE ($1 IS NULL OR tenant_id = $1) AND updated_at >= $2";

mod onboarding_sql;
pub(crate) use onboarding_sql::{
    CAS_ONBOARDING_STATE_SQL, LIST_ONBOARDING_STATES_SQL, SET_ONBOARDING_STATE_SQL,
    SET_SESSION_ID_SQL,
};

/// Bind a conversation to a coaching group, or unbind it. A thread bound to
/// one athlete is never made a room: its replies would reach every member.
/// `PostgreSQL`'s CHECK refuses that row as well; on `SQLite` this predicate is
/// the only guard.
pub(crate) const SET_GROUP_ID_SQL: &str = r"
    UPDATE chat_conversations
    SET group_id = $1
    WHERE id = $2 AND tenant_id = $3
      AND ($1 IS NULL OR subject_user_id IS NULL)";

/// A user's own active conversation bound to one coaching group in a tenant,
/// most recently active first.
pub(crate) const FIND_GROUP_CONVERSATION_SQL: &str = concat!(
    "SELECT ",
    conversation_columns!(),
    " FROM chat_conversations c \
     WHERE c.user_id = $1 AND c.tenant_id = $2 AND c.group_id = $3 \
       AND c.archived_at IS NULL \
     ORDER BY c.updated_at DESC \
     LIMIT 1"
);

/// The thread a channel continues when a message names none, newest first.
pub(crate) const LATEST_CHANNEL_THREAD_SQL: &str = concat!(
    "SELECT ",
    conversation_columns!(),
    " FROM chat_conversations c \
     WHERE c.user_id = $1 AND c.tenant_id = $2 AND c.channel_type = $3 \
       AND c.archived_at IS NULL AND c.group_id IS NULL AND c.subject_user_id IS NULL \
     ORDER BY c.updated_at DESC, c.id DESC \
     LIMIT 1"
);

/// The personal-thread statements: adopt, read and designate it.
pub(crate) mod personal_sql;

/// A thread's agent and introductions, the athlete's recent words, and the
/// backfill walk over assistant replies.
pub(crate) mod agent_thread_sql;
pub(crate) use agent_thread_sql::{
    ASSISTANT_MESSAGES_AFTER_SQL, HAS_AGENT_INTRODUCTION_SQL, RECORD_AGENT_INTRODUCTION_SQL,
    SET_AGENT_ID_SQL, USER_WROTE_BETWEEN_SQL, USER_WROTE_SINCE_SQL,
};

/// The read-marker statements: where it may move, whether it covers a row,
/// advance it and clear it.
pub(crate) mod read_marker_sql;
pub(crate) use read_marker_sql::{
    ADVANCE_READ_MARKER_SQL, CLEAR_READ_MARKER_SQL, MESSAGE_READ_SQL, READ_TARGET_SQL,
};

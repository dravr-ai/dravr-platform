// ABOUTME: One entry of a group's room as one member reads it: shared with its author and words, or withheld
// ABOUTME: Re-exported from the coaching group models, beside the transcript entry it is read from

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::str::FromStr;

use dravr_tronc::dates::Timestamp;
use uuid::Uuid;

use super::conversation::is_in_app_channel;
use super::groups::TranscriptSpeaker;
use super::messaging::ChannelType;
use crate::transport::TransportPolicy;

/// The stored spelling of [`TranscriptOrigin::App`].
const APP_ORIGIN: &str = "app";

/// Where a room entry was written: Dravr's own app, or a chat app the room is
/// connected to (carnet#1860), so a reader can show « via Telegram ».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptOrigin {
    /// The web or the phone app.
    App,
    /// A chat app: the group chat the room is connected to.
    Chat(ChannelType),
}

impl TranscriptOrigin {
    /// The origin of an entry written from a thread whose
    /// `chat_conversations.channel_type` is `channel_type`: the app for an
    /// in-app thread, the chat app for a messaging one; `None` for a channel
    /// this build does not know.
    #[must_use]
    pub fn of_thread_channel(channel_type: &str) -> Option<Self> {
        if is_in_app_channel(channel_type) {
            return Some(Self::App);
        }
        ChannelType::from_str(channel_type).ok().map(Self::Chat)
    }

    /// The stored and wire spelling: `app`, or the chat app's channel slug
    /// (`telegram`).
    #[must_use]
    pub fn as_stored(self) -> String {
        match self {
            Self::App => APP_ORIGIN.to_owned(),
            Self::Chat(channel) => channel.to_string(),
        }
    }

    /// Read a stored spelling back; `None` for one no origin owns.
    #[must_use]
    pub fn from_stored(stored: &str) -> Option<Self> {
        if stored == APP_ORIGIN {
            return Some(Self::App);
        }
        ChannelType::from_str(stored).ok().map(Self::Chat)
    }
}

/// One entry of a group's room as one member reads it.
///
/// Every entry keeps its place in the room whoever reads it, so a reader who
/// may not see an entry still sees that something was said there; only what
/// the consent rule allows travels with it (see [`RoomEntryBody`]).
#[derive(Debug, Clone)]
pub struct RoomTranscriptEntry {
    /// Unique entry identifier — also the cursor a reader pages back from
    pub id: Uuid,
    /// Who spoke
    pub speaker: TranscriptSpeaker,
    /// When the utterance was recorded
    pub created_at: Timestamp,
    /// What the reader may see of the entry
    pub body: RoomEntryBody,
    /// The entry's stamp (carnet#769): an external reader sees a stamped
    /// entry as withheld.
    pub transport_policy: TransportPolicy,
}

/// What a reader may see of one room entry.
#[derive(Debug, Clone)]
pub enum RoomEntryBody {
    /// The reader may read the entry: its author, words and provenance
    /// (boxed: a withheld entry carries nothing).
    Shared(Box<SharedRoomEntry>),
    /// The consent rule withholds the entry from this reader: neither its
    /// words nor who it is attributed to leave the database.
    Withheld,
}

/// The readable half of a room entry.
#[derive(Debug, Clone)]
pub struct SharedRoomEntry {
    /// The member the entry is attributed to (see
    /// [`GroupTranscriptEntry::author_user_id`])
    ///
    /// [`GroupTranscriptEntry::author_user_id`]: super::groups::GroupTranscriptEntry::author_user_id
    pub author_user_id: Uuid,
    /// The author's display name, else their email
    pub author_display_name: Option<String>,
    /// The utterance text
    pub content: String,
    /// The member conversation the row was fanned out from; `None` for
    /// ambient room chatter
    pub source_conversation_id: Option<String>,
    /// Provenance id of the source row (`chat_messages.id` for turn rows,
    /// the channel-native message id for ambient rows)
    pub source_message_id: Option<String>,
    /// Where the entry was written; `None` for one the platform wrote on its
    /// own and for one written before origins were recorded.
    pub origin: Option<TranscriptOrigin>,
    /// The agent reply a [`TranscriptSpeaker::Correction`] entry corrects;
    /// `None` for every other entry.
    pub corrects: Option<CorrectedReply>,
    /// The coach who wrote a [`TranscriptSpeaker::Correction`] entry, from
    /// the review row recorded with it (carnet#1211) — never the group's
    /// current coach, who may have been reassigned since. `None` for every
    /// other entry, and for a correction whose coach's account was deleted
    /// (the review row goes with it).
    pub corrected_by: Option<RoomCorrector>,
}

/// The human coach who wrote a correction.
#[derive(Debug, Clone)]
pub struct RoomCorrector {
    /// The coach's user id (`coach_reply_reviews.coach_user_id`)
    pub user_id: Uuid,
    /// The coach's display name, else their email
    pub display_name: Option<String>,
}

/// The agent reply a coach's correction is linked to.
///
/// It is attributed to the same member as the correction, so whoever may read
/// the correction may read the reply it names.
#[derive(Debug, Clone)]
pub struct CorrectedReply {
    /// The reply's transcript entry id — its room row on a peer's thread
    pub entry_id: Uuid,
    /// The `chat_messages` row the reply was fanned out from — its own row on
    /// the thread of the member it answered
    pub message_id: Option<String>,
    /// The reply's words
    pub content: String,
}

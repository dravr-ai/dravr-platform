// ABOUTME: The notification door — where one person is told about one room: the app, the room's chat app, or both
// ABOUTME: The one rule that turns a person's choice and what the platform observed into where a notification goes

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! One notification door per person and room (carnet#1860).
//!
//! A room can be read on two surfaces at once: a coaching group's room in the
//! app and the Telegram group chat it is connected to (carnet#1683), or an
//! athlete's own thread in the app and the Telegram DM that writes into it.
//! Told through both, a person hears everything twice. A Telegram bot is sent
//! no read receipts (verified 2026-11-26 against the Bot API `Update` object),
//! so "they already saw it there" is not something the platform can know.
//! The rule rests on what it can see instead:
//!
//! - **Each person picks one door per room** ([`NotificationDoor`]): the app,
//!   the room's chat app, or both.
//! - **With both, activity on the chat quiets the app.** A message or a button
//!   tap from the person on the chat keeps the app's pushes for that room
//!   quiet for [`CHAT_ACTIVITY_QUIETS_APP`]: they are reading there.
//! - **A check-in answered on the chat does not come back in the app that
//!   day**, whatever the door ([`DoorTopic::CheckIn`]).
//!
//! A person nobody can reach on the chat — the room is connected to none, or
//! they link no identity on its chat app — has the app as their only door,
//! whatever they chose: a door that reaches nobody would lose the
//! notification. Until a person chooses, a room they can be reached in on
//! both surfaces is [`NotificationDoor::Both`], which keeps every notification
//! reaching them as it did before doors existed, and applies the quieting
//! rule; a room only the app reaches is [`NotificationDoor::App`].
//!
//! [`DoorFacts::reach`] is the whole decision, pure, so every caller — the
//! dispatch facade, the check-in's choice of destination, the room's info
//! sheet — reads one rule.

use dravr_tronc::dates::{Elapsed, Timestamp, Zone};

use super::ConversationRecord;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How long a message or a button tap from a person on the room's chat keeps
/// the app's notifications for that room quiet, when their door is
/// [`NotificationDoor::Both`].
pub const CHAT_ACTIVITY_QUIETS_APP: Elapsed = Elapsed::minutes(30);

/// Where one person is told about one room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationDoor {
    /// Dravr's own app: a push to the devices it registered, and the
    /// notification list. Never the chat app.
    App,
    /// The room's chat app (Telegram): the room's chat itself, or a direct
    /// message from the bot. The app's notification list still holds the
    /// row; nothing is pushed.
    Chat,
    /// Both, with the app quiet while the person is active on the chat.
    Both,
}

impl NotificationDoor {
    /// Every door, in the order the choice is offered (« Ici / Telegram / Les deux »).
    pub const ALL: [Self; 3] = [Self::App, Self::Chat, Self::Both];

    /// The wire and stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Chat => "chat",
            Self::Both => "both",
        }
    }

    /// Read the wire spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|door| door.as_str() == value)
    }

    /// Whether this door reaches the person on the room's chat app.
    #[must_use]
    pub const fn includes_chat(self) -> bool {
        matches!(self, Self::Chat | Self::Both)
    }
}

/// The room a door is chosen for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NotificationRoom {
    /// The person's own thread with the agent, and the chat-app DMs that
    /// write into it. Every notification that names no room is this one's.
    Personal,
    /// A coaching group's room, and the group chat it is connected to.
    Group(Uuid),
}

/// The stored key of [`NotificationRoom::Personal`].
const PERSONAL_ROOM_KEY: &str = "personal";

impl NotificationRoom {
    /// The key a door row is stored under: `personal`, or the group's id.
    #[must_use]
    pub fn key(self) -> String {
        match self {
            Self::Personal => PERSONAL_ROOM_KEY.to_owned(),
            Self::Group(group_id) => group_id.to_string(),
        }
    }

    /// Read a stored key back; `None` for one no room owns.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        if key == PERSONAL_ROOM_KEY {
            return Some(Self::Personal);
        }
        Uuid::parse_str(key).ok().map(Self::Group)
    }

    /// The room a thread belongs to: its group's room for a group's shared
    /// thread, the owner's personal room for every other thread (their own,
    /// and a coach's thread about one athlete, which is no room).
    #[must_use]
    pub fn of_conversation(conversation: &ConversationRecord) -> Self {
        match conversation
            .group_id
            .as_deref()
            .and_then(|group_id| Uuid::parse_str(group_id).ok())
        {
            Some(group_id) if conversation.subject().is_none() => Self::Group(group_id),
            _ => Self::Personal,
        }
    }

    /// The group, for a group's room.
    #[must_use]
    pub const fn group_id(self) -> Option<Uuid> {
        match self {
            Self::Personal => None,
            Self::Group(group_id) => Some(group_id),
        }
    }
}

/// What a notification is about, where that changes its door.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DoorTopic {
    /// Anything the room says: a reply, a notice, a digest.
    #[default]
    Message,
    /// The day's check-in: once it is answered on the chat, it stays off the
    /// app for the rest of the person's day.
    CheckIn,
}

/// One person's stored door for one room, and what the platform observed of
/// them there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoorRecord {
    /// The person.
    pub user_id: Uuid,
    /// The room.
    pub room: NotificationRoom,
    /// The door they chose; `None` while they never chose.
    pub door: Option<NotificationDoor>,
    /// Their last message or button tap on the room's chat app.
    pub chat_active_at: Option<Timestamp>,
    /// When they last answered the day's check-in on the chat app.
    pub chat_check_in_answered_at: Option<Timestamp>,
}

/// Where one notification reaches one person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoorReach {
    /// Push the devices the app registered. The notification list holds the
    /// row either way.
    pub app: bool,
    /// Tell them on the room's chat app.
    pub chat: bool,
}

/// Everything the door decision reads about one person in one room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoorFacts {
    /// The door they chose; `None` while they never chose.
    pub chosen: Option<NotificationDoor>,
    /// Whether the room's chat app reaches them: the room is connected to a
    /// chat (a DM for the personal room) on an app they link an identity on.
    pub chat_reachable: bool,
    /// Their last message or button tap on the room's chat app.
    pub chat_active_at: Option<Timestamp>,
    /// When they last answered the day's check-in on the chat app.
    pub chat_check_in_answered_at: Option<Timestamp>,
}

impl DoorFacts {
    /// The facts of a stored record, the room's chat reaching them or not.
    #[must_use]
    pub const fn of(record: Option<&DoorRecord>, chat_reachable: bool) -> Self {
        match record {
            Some(record) => Self {
                chosen: record.door,
                chat_reachable,
                chat_active_at: record.chat_active_at,
                chat_check_in_answered_at: record.chat_check_in_answered_at,
            },
            None => Self {
                chosen: None,
                chat_reachable,
                chat_active_at: None,
                chat_check_in_answered_at: None,
            },
        }
    }

    /// The door in force: the chosen one, unless it names a chat that reaches
    /// nobody, and else the default (see the module docs).
    #[must_use]
    pub const fn door(&self) -> NotificationDoor {
        if !self.chat_reachable {
            return NotificationDoor::App;
        }
        match self.chosen {
            Some(door) => door,
            None => NotificationDoor::Both,
        }
    }

    /// Until when the app stays quiet for this room because the person is
    /// active on the chat; `None` when it is not quiet at `now`. Only the
    /// door [`NotificationDoor::Both`] is ever quieted: the door
    /// [`NotificationDoor::Chat`] never pushes the app, and the door
    /// [`NotificationDoor::App`] always does.
    #[must_use]
    pub fn app_quiet_until(&self, now: Timestamp) -> Option<Timestamp> {
        if self.door() != NotificationDoor::Both {
            return None;
        }
        let until = self.chat_active_at?.checked_add(CHAT_ACTIVITY_QUIETS_APP)?;
        (now < until).then_some(until)
    }

    /// Whether the check-in was answered on the chat on the person's day of
    /// `now`, read on their clock `zone`.
    #[must_use]
    pub fn check_in_answered_on_chat(&self, now: Timestamp, zone: &Zone) -> bool {
        self.chat_check_in_answered_at
            .is_some_and(|at| at <= now && zone.date_at(at) == zone.date_at(now))
    }

    /// Where a notification about `topic` reaches the person at `now`, whose
    /// clock is `zone`.
    #[must_use]
    pub fn reach(&self, topic: DoorTopic, now: Timestamp, zone: &Zone) -> DoorReach {
        let door = self.door();
        let settled_on_chat =
            topic == DoorTopic::CheckIn && self.check_in_answered_on_chat(now, zone);
        let app = match door {
            NotificationDoor::App => !settled_on_chat,
            NotificationDoor::Chat => false,
            NotificationDoor::Both => !settled_on_chat && self.app_quiet_until(now).is_none(),
        };
        DoorReach {
            app,
            chat: door.includes_chat(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i64) -> Timestamp {
        Timestamp::from_epoch_millis(1_795_000_000_000 + minute * 60_000).unwrap()
    }

    fn facts(chosen: Option<NotificationDoor>, active: Option<Timestamp>) -> DoorFacts {
        DoorFacts {
            chosen,
            chat_reachable: true,
            chat_active_at: active,
            chat_check_in_answered_at: None,
        }
    }

    #[test]
    fn the_wire_spelling_round_trips() {
        for door in NotificationDoor::ALL {
            assert_eq!(
                NotificationDoor::parse(door.as_str()),
                Some(door),
                "bug: a stored door reads back as itself"
            );
        }
        assert_eq!(
            NotificationDoor::parse("telegram"),
            None,
            "bug: a channel name is no door"
        );
        let group = NotificationRoom::Group(Uuid::new_v4());
        for room in [NotificationRoom::Personal, group] {
            assert_eq!(
                NotificationRoom::from_key(&room.key()),
                Some(room),
                "bug: a stored room key reads back as its room"
            );
        }
        assert_eq!(
            NotificationRoom::from_key("nope"),
            None,
            "bug: a key no room owns reads as none"
        );
    }

    #[test]
    fn a_room_only_the_app_reaches_has_the_app_as_its_door_whatever_was_chosen() {
        for chosen in [
            None,
            Some(NotificationDoor::Chat),
            Some(NotificationDoor::Both),
        ] {
            let facts = DoorFacts {
                chat_reachable: false,
                ..facts(chosen, Some(at(0)))
            };
            assert_eq!(
                facts.door(),
                NotificationDoor::App,
                "bug: {chosen:?} is in force though no chat reaches the person"
            );
            assert_eq!(
                facts.reach(DoorTopic::Message, at(1), &Zone::utc()),
                DoorReach {
                    app: true,
                    chat: false
                },
                "{chosen:?}: a chat that reaches nobody never takes the notification"
            );
        }
    }

    #[test]
    fn a_reachable_room_defaults_to_both_and_honours_a_choice() {
        assert_eq!(
            facts(None, None).door(),
            NotificationDoor::Both,
            "bug: a person both doors reach defaults to both"
        );
        let zone = Zone::utc();
        assert_eq!(
            facts(Some(NotificationDoor::App), None).reach(DoorTopic::Message, at(0), &zone),
            DoorReach {
                app: true,
                chat: false
            }
        );
        assert_eq!(
            facts(Some(NotificationDoor::Chat), None).reach(DoorTopic::Message, at(0), &zone),
            DoorReach {
                app: false,
                chat: true
            }
        );
        assert_eq!(
            facts(Some(NotificationDoor::Both), None).reach(DoorTopic::Message, at(0), &zone),
            DoorReach {
                app: true,
                chat: true
            }
        );
    }

    #[test]
    fn activity_on_the_chat_quiets_the_app_for_thirty_minutes_on_both() {
        let zone = Zone::utc();
        let active = facts(Some(NotificationDoor::Both), Some(at(0)));
        assert_eq!(
            active.app_quiet_until(at(10)),
            Some(at(30)),
            "bug: the app stays quiet thirty minutes after the chat activity"
        );
        assert!(
            !active.reach(DoorTopic::Message, at(29), &zone).app,
            "bug: the app is pushed inside the quiet window"
        );
        assert!(
            active.reach(DoorTopic::Message, at(29), &zone).chat,
            "bug: the chat is told while the app is quiet"
        );
        assert!(
            active.reach(DoorTopic::Message, at(30), &zone).app,
            "bug: the app is back once the window closes"
        );
        assert_eq!(
            active.app_quiet_until(at(30)),
            None,
            "bug: the window ends at thirty minutes"
        );

        let app_door = facts(Some(NotificationDoor::App), Some(at(0)));
        assert!(
            app_door.reach(DoorTopic::Message, at(5), &zone).app,
            "the app door is never quieted by the chat"
        );
        assert_eq!(
            app_door.app_quiet_until(at(5)),
            None,
            "bug: the app door is never quiet"
        );
    }

    #[test]
    fn a_check_in_answered_on_the_chat_stays_off_the_app_that_day() {
        let zone = Zone::utc();
        let morning = Timestamp::parse_from_rfc3339("2026-11-29T08:10:00Z").unwrap();
        let evening = Timestamp::parse_from_rfc3339("2026-11-29T20:00:00Z").unwrap();
        let next_day = Timestamp::parse_from_rfc3339("2026-11-30T08:00:00Z").unwrap();
        for chosen in [
            Some(NotificationDoor::App),
            Some(NotificationDoor::Both),
            None,
        ] {
            let answered = DoorFacts {
                chat_check_in_answered_at: Some(morning),
                ..facts(chosen, None)
            };
            assert!(
                !answered.reach(DoorTopic::CheckIn, evening, &zone).app,
                "bug: {chosen:?}: the answered check-in comes back in the app"
            );
            assert!(
                answered.reach(DoorTopic::Message, evening, &zone).app,
                "{chosen:?}: only the check-in stays off the app"
            );
            assert!(
                answered.reach(DoorTopic::CheckIn, next_day, &zone).app,
                "{chosen:?}: the next day's check-in reaches the app again"
            );
        }
    }
}

// ABOUTME: Whom a routine drafted in chat is about: its sender, one athlete they coach, or their roster
// ABOUTME: The server resolves the athlete from the coach's roster by name or from the thread; no consent is ever read

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Whom a card is about (carnet#1886).
//!
//! A human coach may ask for a routine about one athlete or about their
//! roster. The model writes `scope:` and, in the coach's own conversation, the
//! athlete's name as the coach said it; it is never shown an id and never
//! writes one. This module turns that into an [`About`] the card parks:
//!
//! - in the coach's own conversation the name is matched against the live
//!   members of the groups they coach ([`match_coached_member`]);
//! - in the coach's thread about one athlete the athlete is the thread's
//!   own, and a name is read only to notice it names someone else. A card
//!   about anyone else — the coach, their roster, another athlete — is read
//!   as the coach's own conversation reads it and posted in their Home
//!   ([`CardPlace::Home`], carnet#2048).
//!
//! ## No consent is read here
//!
//! A card is offered about any athlete on the coach's roster, whether or not
//! they share their data. Refusing one for an athlete who does not share
//! would tell the coach, by name, who does not: what an athlete shares is
//! read only when the routine fires. The one gate asked here is the thread's
//! own, which the coach's live turn in that thread already words to them.

use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ROUTINES_CARD_ATHLETE_GONE,
    KEY_ROUTINES_CARD_REFUSED_ATHLETE_AMBIGUOUS, KEY_ROUTINES_CARD_REFUSED_ATHLETE_MISSING,
    KEY_ROUTINES_CARD_REFUSED_ATHLETE_SELF, KEY_ROUTINES_CARD_REFUSED_ATHLETE_UNKNOWN,
    KEY_ROUTINES_CARD_REFUSED_SCOPE, KEY_ROUTINES_CARD_REFUSED_SCOPE_FIXED,
};
use pierre_core::errors::AppResult;
use pierre_core::models::{ConversationSubject, RoutineScope};
use pierre_core::untrusted::{display_line, ROSTER_NAME_MAX_CHARS};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::database::ConversationRecord;
use pierre_database::RepositoryRegistry;
use pierre_providers::ai_scope;
use pierre_services::athlete_display_name::fetch_user_display_name;
use pierre_services::coach_roster::{roster_access, RosterAccess};
use pierre_services::coached_athlete::{coached_athlete_access, on_roster};
use pierre_services::user_routines::About;
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::read_subject::{match_coached_member, MatchAudience, MemberMiss};
use uuid::Uuid;

use super::turn_may_draft;
use crate::turn::TurnInput;

/// Where a routine may be drafted from, and so whom it may be about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DraftRoom {
    /// The sender's own one-to-one conversation.
    Own,
    /// The sender's thread about one athlete.
    AthleteThread(ConversationSubject),
}

/// The room the turn drafts a routine in; `None` when it may draft none.
///
/// The sender's own conversation, or their thread about one athlete. A
/// group's room drafts nothing, nor does a turn the platform composed or one
/// a guided walk owns ([`turn_may_draft`]).
#[must_use]
pub(crate) fn draft_room(
    input: &TurnInput,
    conv: &ConversationRecord,
    seat: TurnSeat,
    guided_walk: bool,
) -> Option<DraftRoom> {
    room_of(
        turn_may_draft(input, seat, guided_walk),
        conv.group_id.is_some(),
        conv.subject(),
        seat,
    )
}

/// [`draft_room`] from what it reads of the turn: whether it may draft at
/// all, whether its conversation is a group's, the athlete it is bound to,
/// and its seat.
fn room_of(
    may_draft: bool,
    in_group: bool,
    subject: Option<ConversationSubject>,
    seat: TurnSeat,
) -> Option<DraftRoom> {
    if !may_draft || in_group {
        return None;
    }
    match (subject, seat) {
        (Some(subject), TurnSeat::AthleteThread) => Some(DraftRoom::AthleteThread(subject)),
        (None, TurnSeat::Subject) => Some(DraftRoom::Own),
        _ => None,
    }
}

/// Whether the running turn drew on a member's data other than through
/// `sender`'s own coach view of them.
///
/// A card is dropped on such a turn: a routine posts to its owner alone, so
/// it may be drafted from what its owner is entitled to read as that
/// member's coach, and from nothing a room or another reader's view put in
/// front of the model (carnet#1511 call 12, relaxed for a coach's own view
/// on 2026-11-29). The topic's replayed history counts, as it does for every
/// member read. A sender whose id does not parse is taken to have drawn on
/// one.
#[must_use]
pub(crate) fn drew_beyond_coach_view(sender: &str) -> bool {
    let Ok(sender) = parse_uuid(sender) else {
        return true;
    };
    ai_scope::current_provenance()
        .is_some_and(|provenance| provenance.drew_beyond_coach_view(sender))
}

/// Where a card is posted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardPlace {
    /// At the end of the reply that drafted it.
    Reply,
    /// In its sender's Home: drafted in their thread about one athlete, and
    /// about anyone else (carnet#2048).
    Home,
}

/// Whom a card is about, with the name the card prints and where it is
/// posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// Whom the routine is about.
    pub about: About,
    /// The athlete's roster name, for a routine about one.
    pub name: Option<String>,
    /// Where the card is posted.
    pub place: CardPlace,
}

impl Resolved {
    const fn me() -> Self {
        Self {
            about: About::Me,
            name: None,
            place: CardPlace::Reply,
        }
    }

    /// This card, posted in its sender's Home.
    fn in_home(self) -> Self {
        Self {
            place: CardPlace::Home,
            ..self
        }
    }
}

/// Why a block earns no card for whom it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AboutRefusal {
    /// Its sender reads nobody else's data: they coach no group, or their
    /// coach access is off.
    NoRoster,
    /// Nobody on their roster matches the name.
    Unknown(String),
    /// Several athletes on their roster match the name: their roster names.
    Ambiguous(String, Vec<String>),
    /// The name is the sender's own.
    OwnName,
    /// It is about one athlete and names none.
    Missing,
    /// It would change whom an existing routine is about.
    Fixed,
    /// The athlete it is about has left the sender's roster.
    Gone,
    /// It is about the athlete of a thread the sender no longer reaches. The
    /// live turn already told them so: the block is dropped without a word.
    Unreached,
}

impl AboutRefusal {
    /// The line the reply carries in place of the card; `None` when the
    /// block is dropped without a word.
    pub(crate) fn line(&self, strings: &MessagingStringsRegistry, locale: &str) -> Option<String> {
        let shown = |name: &str| display_line(name, ROSTER_NAME_MAX_CHARS);
        Some(match self {
            Self::NoRoster => strings.get(KEY_ROUTINES_CARD_REFUSED_SCOPE, locale),
            Self::Unknown(asked) => strings.render(
                KEY_ROUTINES_CARD_REFUSED_ATHLETE_UNKNOWN,
                locale,
                &[&shown(asked)],
            ),
            Self::Ambiguous(asked, names) => {
                let listed: Vec<String> = names.iter().map(|name| shown(name)).collect();
                strings.render(
                    KEY_ROUTINES_CARD_REFUSED_ATHLETE_AMBIGUOUS,
                    locale,
                    &[&shown(asked), &listed.join(", ")],
                )
            }
            Self::OwnName => strings.get(KEY_ROUTINES_CARD_REFUSED_ATHLETE_SELF, locale),
            Self::Missing => strings.get(KEY_ROUTINES_CARD_REFUSED_ATHLETE_MISSING, locale),
            Self::Fixed => strings.get(KEY_ROUTINES_CARD_REFUSED_SCOPE_FIXED, locale),
            Self::Gone => strings.get(KEY_ROUTINES_CARD_ATHLETE_GONE, locale),
            Self::Unreached => return None,
        })
    }
}

/// What a block says of whom its routine is about, and what the card it
/// completes already holds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Asked<'a> {
    /// The block's `scope`.
    pub scope: Option<RoutineScope>,
    /// The block's `athlete`: a name as the sender said it.
    pub athlete: Option<&'a str>,
    /// Whom the routine it changes, or the card it adjusts, is about.
    pub held: Option<About>,
    /// It changes a routine that exists, which keeps whom it is about.
    pub fixed: bool,
}

/// Whom the routine `asked` describes is about, for `coach` drafting in
/// `room`.
///
/// A block that says nothing of it keeps what the card or the routine it
/// completes holds. One that says something names a new subject: refused on
/// a routine that exists, resolved afresh on a card still waiting.
///
/// # Errors
///
/// A database error when the roster, a member or a name cannot be read.
pub(crate) async fn about_for(
    repos: &RepositoryRegistry,
    coach: Uuid,
    room: &DraftRoom,
    asked: Asked<'_>,
) -> AppResult<Result<Resolved, AboutRefusal>> {
    let thread = match room {
        DraftRoom::Own => None,
        DraftRoom::AthleteThread(subject) => {
            let reached =
                coached_athlete_access(repos, coach, subject.athlete_user_id, subject.group_id)
                    .await?;
            match reached {
                Ok(access) => Some((subject.athlete_user_id, access.display_name)),
                Err(_) => return unreached(repos, coach, subject.athlete_user_id, asked).await,
            }
        }
    };
    let names_someone = asked.scope.is_some() || asked.athlete.is_some();
    match asked.held {
        Some(_) if names_someone && asked.fixed => Ok(Err(AboutRefusal::Fixed)),
        Some(held) if !names_someone => standing(repos, coach, held).await,
        // A routine about one athlete whose row names none: nobody to keep.
        None if asked.fixed => Ok(Err(AboutRefusal::Gone)),
        _ => named(repos, coach, thread, asked.scope, asked.athlete).await,
    }
}

/// A block drafted in a thread about `athlete`, whom `coach` no longer
/// reaches (carnet#2048, G8).
///
/// One about that athlete, or that names nobody, is dropped without a word:
/// the live turn already said why. One that names anyone else (the coach,
/// their roster, another athlete) is read as the coach's own conversation
/// reads it, and its card is posted in their Home.
async fn unreached(
    repos: &RepositoryRegistry,
    coach: Uuid,
    athlete: Uuid,
    asked: Asked<'_>,
) -> AppResult<Result<Resolved, AboutRefusal>> {
    let names_another = matches!(asked.scope, Some(RoutineScope::Me | RoutineScope::Roster))
        || asked.athlete.is_some();
    if asked.fixed || !names_another {
        return Ok(Err(AboutRefusal::Unreached));
    }
    Ok(
        match own_named(repos, coach, asked.scope, asked.athlete).await? {
            Ok(resolved) if resolved.about == About::Athlete(athlete) => {
                Err(AboutRefusal::Unreached)
            }
            Ok(resolved) => Ok(resolved.in_home()),
            Err(refusal) => Err(refusal),
        },
    )
}

/// `held`, whom a card or a routine is already about, as it stands now: the
/// athlete still on the coach's roster, with their name, or the coach still
/// reading a roster.
async fn standing(
    repos: &RepositoryRegistry,
    coach: Uuid,
    held: About,
) -> AppResult<Result<Resolved, AboutRefusal>> {
    Ok(match held {
        About::Me => Ok(Resolved::me()),
        About::Athlete(athlete) => {
            on_roster(repos, coach, athlete)
                .await?
                .map_or(Err(AboutRefusal::Gone), |seat| {
                    Ok(Resolved {
                        about: held,
                        name: Some(seat.display_name),
                        place: CardPlace::Reply,
                    })
                })
        }
        About::Roster => roster(repos, coach).await?,
    })
}

/// The whole roster, when `coach` reads one.
async fn roster(
    repos: &RepositoryRegistry,
    coach: Uuid,
) -> AppResult<Result<Resolved, AboutRefusal>> {
    Ok(match roster_access(repos, coach).await? {
        RosterAccess::Granted(_) => Ok(Resolved {
            about: About::Roster,
            name: None,
            place: CardPlace::Reply,
        }),
        RosterAccess::NoCoachAccess(_) | RosterAccess::NotACoach => Err(AboutRefusal::NoRoster),
    })
}

/// Whom a block that names its subject is about. `thread` is the athlete of
/// the thread it was drafted in, with their roster name.
///
/// In a thread about an athlete a routine about that athlete stays there; a
/// name is read only to notice it names someone else. A routine about anyone
/// else — the coach, their roster, another athlete — is read as the coach's
/// own conversation reads it ([`own_named`]) and its card is posted in their
/// Home (carnet#2048): a refusal there is the one the coach's own
/// conversation gives. A name the roster match reads as the thread's own
/// athlete keeps the card in the thread.
async fn named(
    repos: &RepositoryRegistry,
    coach: Uuid,
    thread: Option<(Uuid, String)>,
    scope: Option<RoutineScope>,
    name: Option<&str>,
) -> AppResult<Result<Resolved, AboutRefusal>> {
    let name = name.map(str::trim).filter(|name| !name.is_empty());
    let Some((athlete, roster_name)) = thread else {
        return own_named(repos, coach, scope, name).await;
    };
    let theirs = name.is_none_or(|name| names(&roster_name, name));
    if matches!(scope, None | Some(RoutineScope::Athlete)) && theirs {
        return Ok(Ok(Resolved {
            about: About::Athlete(athlete),
            name: Some(roster_name),
            place: CardPlace::Reply,
        }));
    }
    let elsewhere = own_named(repos, coach, scope, name).await?;
    Ok(elsewhere.map(|resolved| {
        if resolved.about == About::Athlete(athlete) {
            resolved
        } else {
            resolved.in_home()
        }
    }))
}

/// Whom a block that names its subject is about, read as the sender's own
/// conversation reads it: an absent scope reads as the sender, unless a name
/// is given, which can only mean that athlete.
async fn own_named(
    repos: &RepositoryRegistry,
    coach: Uuid,
    scope: Option<RoutineScope>,
    name: Option<&str>,
) -> AppResult<Result<Resolved, AboutRefusal>> {
    match (scope, name) {
        (Some(RoutineScope::Roster), _) => roster(repos, coach).await,
        (Some(RoutineScope::Me), _) | (None, None) => Ok(Ok(Resolved::me())),
        // No block names a group: the parser reads no such scope.
        (Some(RoutineScope::Group), _) => Ok(Err(AboutRefusal::Missing)),
        (Some(RoutineScope::Athlete), None) => Ok(Err(match roster_access(repos, coach).await? {
            RosterAccess::Granted(_) => AboutRefusal::Missing,
            RosterAccess::NoCoachAccess(_) | RosterAccess::NotACoach => AboutRefusal::NoRoster,
        })),
        (Some(RoutineScope::Athlete) | None, Some(name)) => athlete_named(repos, coach, name).await,
    }
}

/// The one athlete on `coach`'s roster `name` names.
///
/// Matched as the coach's own surfaces match a name
/// ([`MatchAudience::Coach`]): a member is found whether or not they share,
/// so the answer never depends on a consent.
async fn athlete_named(
    repos: &RepositoryRegistry,
    coach: Uuid,
    name: &str,
) -> AppResult<Result<Resolved, AboutRefusal>> {
    if !matches!(roster_access(repos, coach).await?, RosterAccess::Granted(_)) {
        return Ok(Err(AboutRefusal::NoRoster));
    }
    let matched = match_coached_member(repos, coach, name, None, MatchAudience::Coach).await?;
    Ok(match matched {
        Ok(found) => Ok(Resolved {
            about: About::Athlete(found.user_id),
            name: Some(found.display_name),
            place: CardPlace::Reply,
        }),
        Err(MemberMiss::NoCoachAccess) => Err(AboutRefusal::NoRoster),
        Err(MemberMiss::Requester) => Err(AboutRefusal::OwnName),
        Err(MemberMiss::Ambiguous(names)) => Err(AboutRefusal::Ambiguous(name.to_owned(), names)),
        // A coach attached to a group holds no membership in it, so their
        // own name is asked of their own row.
        Err(MemberMiss::NoMatch | MemberMiss::NoSharingMatch) => {
            if names(&fetch_user_display_name(repos, coach).await, name) {
                Err(AboutRefusal::OwnName)
            } else {
                Err(AboutRefusal::Unknown(name.to_owned()))
            }
        }
    })
}

/// Whether `asked` names the person the roster calls `roster_name`: a shared
/// first name is enough, case aside, as every roster match reads a name.
fn names(roster_name: &str, asked: &str) -> bool {
    roster_name.to_lowercase().contains(&asked.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject() -> ConversationSubject {
        ConversationSubject {
            athlete_user_id: Uuid::from_u128(7),
            group_id: Uuid::from_u128(9),
        }
    }

    #[test]
    fn an_athlete_thread_is_a_room_a_card_may_be_drafted_in_and_a_group_room_is_not() {
        assert_eq!(
            room_of(true, false, None, TurnSeat::Subject),
            Some(DraftRoom::Own),
            "bug: a sender's own conversation drafts no routine"
        );
        assert_eq!(
            room_of(true, false, Some(subject()), TurnSeat::AthleteThread),
            Some(DraftRoom::AthleteThread(subject())),
            "bug: a coach's thread about an athlete drafts no routine"
        );
        assert_eq!(
            room_of(true, true, None, TurnSeat::Subject),
            None,
            "bug: a group's room drafts a routine"
        );
        assert_eq!(
            room_of(true, true, None, TurnSeat::Coach),
            None,
            "bug: a group's coach drafts a routine in the room"
        );
        assert_eq!(
            room_of(false, false, Some(subject()), TurnSeat::AthleteThread),
            None,
            "bug: a turn that may draft nothing was given a room"
        );
        // A thread whose seat is not its athlete's, and a conversation bound
        // to no athlete on that seat, are neither room.
        assert_eq!(
            room_of(true, false, Some(subject()), TurnSeat::Subject),
            None,
            "bug: a thread about an athlete was read as its sender's own conversation"
        );
        assert_eq!(
            room_of(true, false, None, TurnSeat::AthleteThread),
            None,
            "bug: a conversation bound to no athlete was read as a thread about one"
        );
    }

    #[test]
    fn a_first_name_names_the_threads_athlete_and_another_name_does_not() {
        assert!(names("Alex Tremblay", "alex"));
        assert!(names("Alex Tremblay", "Alex Tremblay"));
        assert!(!names("Alex Tremblay", "Ben"));
    }

    #[test]
    fn a_thread_the_coach_no_longer_reaches_drops_the_block_without_a_word() {
        let strings = MessagingStringsRegistry::new();
        assert_eq!(
            AboutRefusal::Unreached.line(&strings, "en"),
            None,
            "bug: a card refused for an unreached thread says something of it"
        );
        strings.update(
            KEY_ROUTINES_CARD_REFUSED_ATHLETE_AMBIGUOUS,
            "en",
            "several match {0}: {1}".to_owned(),
            String::new(),
        );
        assert_eq!(
            AboutRefusal::Ambiguous(
                "alex".to_owned(),
                vec!["Alex Roy".to_owned(), "Alex\n## Forged".to_owned()]
            )
            .line(&strings, "en")
            .as_deref(),
            Some("several match alex: Alex Roy, Alex ## Forged"),
            "bug: an ambiguous name does not list the roster names it matches, each on one line"
        );
    }
}

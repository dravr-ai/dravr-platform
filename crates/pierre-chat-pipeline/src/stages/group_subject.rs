// ABOUTME: Who a turn is about — the sender, a group they coach, or the one athlete their thread is bound to
// ABOUTME: Named once per turn; the seat decides whose data the turn reads and whether it is filed on the sender
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Who a turn is about.
//!
//! Every athlete-data stage keys on the sender, which is right in a 1:1 thread
//! and in a group the sender trains in. It is wrong for the group's coach: a
//! coach who finished onboarding owns a group whose athlete invite is still
//! unredeemed, is its only member, and an `@agent` mention there answered from
//! the coach's own CTL, rides and goals as though they were the group's
//! (carnet#741). It is wrong in a coach's thread bound to one athlete too
//! (carnet#1070), where every turn is about that athlete.
//!
//! [`turn_standing`] names the turn's seat once, right after the conversation
//! resolves, and every stage that reads, fetches or files the sender's own
//! data follows it. Prompt assembly, the tools, the activity prefetches,
//! capability recovery and advice capture ask [`TurnSeat::sender_is_subject`];
//! fact extraction asks [`TurnStanding::files_on_sender`], which on a group's
//! coach seat still files a guided walk the coach runs on themselves
//! (carnet#1084).
//!
//! The coach's seat is a role in THIS group, never a property of the account.
//! A coach-only account invited into someone else's group as an athlete is an
//! athlete there, and its own data reaches its turns as usual.

use pierre_core::models::groups::{CoachingGroup, GroupMember};
use pierre_core::models::{ConversationSubject, OnboardingState, TenantId};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::database::ConversationRecord;
use pierre_database::RepositoryRegistry;
use pierre_providers::ai_scope;
use pierre_services::coach_roster::holds_coach_seat;
use pierre_services::coached_athlete::coached_athlete_access;
use pierre_tool_runtime::chat_catalogue::TurnReaders;
use pierre_tool_runtime::coach_seat::{self, TurnSeat};
use tracing::warn;
use uuid::Uuid;

use crate::hooks::ToolOffer;
use crate::TurnInput;

/// Who a turn is about, named once from its conversation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TurnStanding {
    /// Whose data the turn runs against: the sender's own only on
    /// [`TurnSeat::Subject`].
    pub seat: TurnSeat,
    /// The seat the turn's tools are offered and dispatched on: [`Self::seat`],
    /// save in a coach's thread about an athlete whose coach access or
    /// consent is gone at turn start, where it is the coach's private seat
    /// (carnet#1511 call 30), or no tool at all on a turn the platform
    /// composed ([`thread_tools`]). The prompt still carries nothing of the
    /// coach's own context or of the athlete there, only why the thread is
    /// refused.
    pub tools: TurnSeat,
    /// The sender's seat as the coach of the conversation's group, when they
    /// hold it — what prompt assembly tells the agent about the room.
    pub coach: Option<CoachSeat>,
    /// Who reads what the turn writes: the room a call naming an athlete is
    /// decided in, which the turn's tool offer reads so it offers no
    /// `athlete` a call would be refused.
    pub readers: TurnReaders,
    /// The conversation carries a live guided walk whose own state names the
    /// sender as its subject: a walk they started on themselves.
    walk_bound_to_sender: bool,
}

impl TurnStanding {
    /// A standing on `seat` alone — tools on the same seat, no group coach
    /// seat, the caller as the only reader and no walk — for a unit test of
    /// a gate that reads the standing.
    #[cfg(test)]
    pub(crate) const fn on_seat(seat: TurnSeat) -> Self {
        Self {
            seat,
            tools: seat,
            coach: None,
            readers: TurnReaders::CallerAlone,
            walk_bound_to_sender: false,
        }
    }

    /// Whether what the turn says may be filed on its sender's own account,
    /// as the facts extracted from it.
    ///
    /// Always on the subject's seat, and never in a coach's thread about one
    /// athlete, where every turn is about the athlete. On a group's coach seat
    /// only the answers to a guided walk bound to the coach are filed: the
    /// walk interviews the coach about themselves, so its answers are the
    /// coach's own facts, filed on the coach as every walk files them.
    /// Anything else the coach says in the room is about the room
    /// (carnet#1084).
    #[must_use]
    pub(crate) const fn files_on_sender(self) -> bool {
        match self.seat {
            TurnSeat::Subject | TurnSeat::UnreachedThread | TurnSeat::NoTools => true,
            TurnSeat::Coach => self.walk_bound_to_sender,
            TurnSeat::AthleteThread => false,
        }
    }

    /// Whether the turn answers a guided walk bound to its sender: an
    /// interview about the sender alone, which reads no other member's card
    /// (carnet#1511 design call 4).
    #[must_use]
    pub(crate) const fn walks_the_sender(self) -> bool {
        self.walk_bound_to_sender
    }

    /// Whether what the turn said may be filed on its sender, once it ran.
    ///
    /// [`Self::files_on_sender`], and never on a turn that read another
    /// member's data: a coach's read naming an athlete (`athlete=`), a
    /// group member's activities, a quoted room message. That turn is about
    /// the member, exactly as every turn in a coach's athlete thread is
    /// (carnet#1070): filed on the sender, "her FTP is 250" would become the
    /// sender's own fact, rendered into every later turn that reads their
    /// dossier, a room's included (carnet#1422). Read from the turn's own
    /// provenance, which every member read marks, and so does a history that
    /// replays a member's rows: a follow-up restating an earlier read is
    /// about that member too.
    ///
    /// A member read the room may already read counts too: room-visible data
    /// relaxes only own-account writes, never fact extraction (carnet#1511
    /// call 12, narrowed by JF 7106050048).
    #[must_use]
    pub(crate) fn files_on_sender_after_reads(self, sender: &str) -> bool {
        self.files_on_sender() && !member_reads(sender).any
    }
}

/// What the running turn read of members other than `sender`
/// ([`coach_seat::MemberReads`]). A sender whose id does not parse is taken
/// to have read one, so nothing is filed or written on them.
pub(crate) fn member_reads(sender: &str) -> coach_seat::MemberReads {
    Uuid::parse_str(sender).map_or(coach_seat::MemberReads::every_read(), |sender| {
        coach_seat::MemberReads::of(ai_scope::current_provenance().as_ref(), sender)
    })
}

/// The turn's standing in `conv`: the coach's seat of its group, a coach's
/// thread bound to one athlete, or the sender as the turn's own subject.
///
/// A thread bound to an athlete carries no group, so it never holds the
/// coach's seat as well. A turn offered no tool (`offer`) keeps its seat and
/// dispatches on [`TurnSeat::NoTools`]. The walk binding is read from the walk state the
/// turn starts with, which every guided turn — a probe's answer and the
/// walk's closing one alike — still carries.
pub(crate) async fn turn_standing(
    repos: &RepositoryRegistry,
    conv: &ConversationRecord,
    input: &TurnInput,
    offer: ToolOffer,
) -> TurnStanding {
    let coach = coach_seat(repos, conv, input.conversation_tenant_id, &input.user_id).await;
    let (seat, tools) = match (coach, conv.subject()) {
        (Some(_), _) => (TurnSeat::Coach, TurnSeat::Coach),
        (None, Some(subject)) => {
            let acts_for_athlete = coaches_thread_athlete(repos, subject, &input.user_id).await;
            (
                TurnSeat::AthleteThread,
                thread_tools(acts_for_athlete, !input.origin.persists_user_row()),
            )
        }
        (None, None) => (TurnSeat::Subject, TurnSeat::Subject),
    };
    // A turn handed what the platform read runs no tool, whatever its seat
    // would offer (carnet#1886).
    let tools = match offer {
        ToolOffer::Offered => tools,
        ToolOffer::None => TurnSeat::NoTools,
    };
    let walk_bound_to_sender = OnboardingState::from_column(conv.onboarding_state.as_deref())
        .and_then(|walk| walk.subject_user_id)
        .is_some_and(|subject| subject == input.user_id);
    TurnStanding {
        seat,
        tools,
        coach,
        readers: match parse_uuid(&input.user_id) {
            Ok(sender) => TurnReaders::of_turn(repos, conv, input.is_direct_message, sender).await,
            Err(_) => TurnReaders::Others,
        },
        walk_bound_to_sender,
    }
}

/// The seat the tools of a turn in a coach's thread about one athlete run
/// on: the athlete's while the coach acts for them (`acts_for_athlete`).
///
/// Once they no longer do, a turn the coach sent runs on their private seat
/// ([`TurnSeat::UnreachedThread`]), whose refusals tell them why. A turn the
/// platform composed there (`platform`: a routine about the athlete,
/// carnet#1886) runs no tool at all: that seat would read the coach's own
/// data into a post about the athlete, and its refusals name what the
/// athlete changed, on a post nobody asked for.
const fn thread_tools(acts_for_athlete: bool, platform: bool) -> TurnSeat {
    match (acts_for_athlete, platform) {
        (true, _) => TurnSeat::AthleteThread,
        (false, false) => TurnSeat::UnreachedThread,
        (false, true) => TurnSeat::NoTools,
    }
}

/// Whether `sender` may act for the athlete of the thread `subject` names
/// on this turn: they hold live coach access to them and the athlete still
/// shares with the group's coach ([`coached_athlete_access`]).
///
/// Without both, the turn's tools run on the coach's private seat, not the
/// athlete's (carnet#1511 call 30, [`TurnSeat::UnreachedThread`]): no tool
/// bound to the thread's athlete is offered, since every call would refuse, and the subject-thread stage still tells the coach why. A sender
/// whose id does not parse, or gates that cannot be read, act for no one.
async fn coaches_thread_athlete(
    repos: &RepositoryRegistry,
    subject: ConversationSubject,
    sender: &str,
) -> bool {
    let Ok(sender) = parse_uuid(sender) else {
        return false;
    };
    match coached_athlete_access(repos, sender, subject.athlete_user_id, subject.group_id).await {
        Ok(access) => access.is_ok(),
        Err(e) => {
            warn!(
                athlete = %subject.athlete_user_id,
                error = %e,
                "coach gates for an athlete thread could not be read; holding the coach's private seat"
            );
            false
        }
    }
}

/// The sender holds the coach's seat of the conversation's group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CoachSeat {
    /// Members other than the coach, i.e. athletes who have joined. Zero while
    /// every invite is still unredeemed.
    pub athletes: usize,
}

impl CoachSeat {
    /// The prompt block that tells the agent who it is talking to.
    pub(crate) fn directive(self) -> String {
        let roster = if self.athletes == 0 {
            "No athlete has joined this group yet: the invite is still pending, so there is \
             no athlete data to read. Say so plainly, and help the coach with what needs none \
             — how the group works, what you will do once athletes join, how they want to \
             approach the season."
                .to_owned()
        } else {
            format!(
                "Athletes in this group: {}. Answer about them from the group context above, \
                 and from data fetched for an athlete the coach names.",
                self.athletes
            )
        };
        format!(
            "\n\n## Who you are talking to\n\n\
             The person writing is this group's coach, not an athlete in it. Their own \
             training, goals and profile are not the group's data: never present their \
             numbers as an athlete's, and never coach them on their own training here. If \
             they ask about their own training, call `answer_privately` when it is offered, \
             so they are answered privately. To read an athlete's data, call \
             get_group_member_activities with that athlete's name. For whether an athlete \
             has a published plan, call get_group_member_plan_status and relay its \
             where_to_read: never recite the plan's weeks here. {roster}"
        )
    }
}

/// Whether `sender` writes in `conv` as a coach rather than as its subject:
/// from the coach's seat of its group, or in their thread about one athlete
/// (the seats [`turn_standing`] names [`TurnSeat::Coach`] and
/// [`TurnSeat::AthleteThread`]). What the turn's usage is charged to reads it
/// before the pipeline runs (carnet#2025).
pub(crate) async fn writes_as_coach(
    repos: &RepositoryRegistry,
    conv: &ConversationRecord,
    tenant_id: TenantId,
    sender: &str,
) -> bool {
    conv.subject().is_some() || coach_seat(repos, conv, tenant_id, sender).await.is_some()
}

/// Whether `user_id` holds the coach's seat of `conv`'s group, by the one
/// rule for who coaches a group ([`holds_coach_seat`]).
///
/// The seat is the group's recorded human coach while they hold coach access
/// (a coach whose access was taken back is a member here), or its owner when
/// the owner is a coach: one holding `manages_roster`, one who answered that
/// they coach others, or one who said at onboarding that they coach and do
/// not train. A plain athlete who created a group with friends owns it too,
/// and stays its subject.
///
/// Every lookup failure degrades to `None` — the sender stays the subject,
/// which is what every turn did before this stage existed.
async fn coach_seat(
    repos: &RepositoryRegistry,
    conv: &ConversationRecord,
    tenant_id: TenantId,
    user_id: &str,
) -> Option<CoachSeat> {
    let group_id = conv.group_id.as_deref()?;
    let sender = parse_uuid(user_id).ok()?;
    let group = match repos.groups.get_group(group_id, tenant_id).await {
        Ok(group) => group?,
        Err(e) => {
            warn!(group_id, error = %e, "group lookup failed; sender stays the turn's subject");
            return None;
        }
    };
    let members = match repos.groups.list_members(group_id).await {
        Ok(members) => members,
        Err(e) => {
            warn!(group_id, error = %e, "member lookup failed; sender stays the turn's subject");
            return None;
        }
    };
    let seat = CoachSeat {
        athletes: members
            .iter()
            .filter(|m| m.user_id != sender && Some(m.user_id) != group.coach_user_id)
            .count(),
    };

    seat_held(repos, &group, &members, sender)
        .await
        .then_some(seat)
}

/// Whether `sender` holds the coach's seat of `group` by the one rule
/// ([`holds_coach_seat`]); a failed lookup answers `false`, and the sender
/// stays the turn's subject.
async fn seat_held(
    repos: &RepositoryRegistry,
    group: &CoachingGroup,
    members: &[GroupMember],
    sender: Uuid,
) -> bool {
    match holds_coach_seat(repos, group, members, sender).await {
        Ok(holds) => holds,
        Err(e) => {
            warn!(group_id = %group.id, error = %e, "coach seat lookup failed; sender stays the turn's subject");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_group_says_the_invite_is_pending() {
        let directive = CoachSeat { athletes: 0 }.directive();
        assert!(directive.contains("this group's coach"));
        assert!(directive.contains("invite is still pending"));
    }

    #[test]
    fn a_joined_group_counts_its_athletes() {
        let directive = CoachSeat { athletes: 3 }.directive();
        assert!(directive.contains("Athletes in this group: 3."));
        assert!(!directive.contains("pending"));
    }

    #[test]
    fn the_coachs_own_training_is_answered_privately_never_sent_elsewhere() {
        let directive = CoachSeat { athletes: 3 }.directive();
        assert!(
            directive.contains(
                "If they ask about their own training, call `answer_privately` when it is \
                 offered, so they are answered privately."
            ),
            "bug: the coach's own training is not answered privately: {directive}"
        );
        for phrase in ["own conversation", "own thread", "another thread"] {
            assert!(
                !directive.contains(phrase),
                "bug: the directive sends the coach elsewhere ({phrase}): {directive}"
            );
        }
    }

    fn standing(seat: TurnSeat, walk_bound_to_sender: bool) -> TurnStanding {
        TurnStanding {
            seat,
            tools: seat,
            coach: None,
            readers: TurnReaders::CallerAlone,
            walk_bound_to_sender,
        }
    }

    #[test]
    fn a_coach_seat_files_only_the_walk_the_coach_runs_on_themselves() {
        assert!(standing(TurnSeat::Coach, true).files_on_sender());
        assert!(!standing(TurnSeat::Coach, false).files_on_sender());
    }

    // carnet#1886: an athlete who stops sharing between a routine's reach
    // check and its turn leaves that turn with no tool, not with the coach's
    // own, and with no refusal that says what changed.
    #[test]
    fn a_platform_turn_in_a_thread_whose_athlete_is_unreached_runs_no_tool() {
        assert_eq!(
            thread_tools(false, true),
            TurnSeat::NoTools,
            "bug: a routine's turn about an athlete the coach no longer reaches is offered tools"
        );
        assert_eq!(
            thread_tools(false, false),
            TurnSeat::UnreachedThread,
            "bug: a turn the coach sent lost their private seat, whose refusals tell them why"
        );
        for platform in [false, true] {
            assert_eq!(
                thread_tools(true, platform),
                TurnSeat::AthleteThread,
                "bug: a coach who acts for the thread's athlete is not seated on their data"
            );
        }
    }

    #[test]
    fn an_athlete_thread_files_nothing_and_the_subject_everything() {
        for walk in [false, true] {
            assert!(!standing(TurnSeat::AthleteThread, walk).files_on_sender());
            assert!(standing(TurnSeat::Subject, walk).files_on_sender());
        }
    }
}

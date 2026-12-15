// ABOUTME: One firing of a routine a human coach built about one athlete or about their roster
// ABOUTME: Consent is read at the fire, below the model: an athlete who cannot be read drops out with one neutral trace

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A coach's routine fires (carnet#1886, ADR-036).
//!
//! The routine engine decided *when*: quiet hours, the conversation rule and
//! the daily cap ran before [`run_coach_routine`] is called, for the coach,
//! in the coach's home tenant. Here the routine reads the athletes it is
//! about, each in their own tenant and under what they share with the coach
//! at this moment, and posts to the coach alone.
//!
//! ## One athlete
//!
//! The coach must reach the athlete right now ([`reach_athlete`]: coach
//! access, a live membership, the athlete's sharing, one home tenant). Then
//! the turn runs in the coach's thread about that athlete, which seats it
//! where every training or wellness tool reads that athlete and nobody else,
//! and asks the coach gates again on every call. The turn is read-only, and a
//! call that fails there answers one neutral refusal whatever refused it.
//!
//! ## The roster
//!
//! The platform reads the roster itself, through the reader the morning
//! brief uses, under the coach-read gate. Each athlete it could read becomes
//! one line; the turn is handed those lines and no tool
//! ([`ToolOffer::None`]), so nothing reaches the model that was not read
//! under an athlete's consent, and a roster of forty costs one model call.
//!
//! ## An athlete's activity
//!
//! A routine about one athlete, or about the roster, can be fired by an
//! activity of an athlete's in place of a schedule ([`landed`],
//! carnet#1906). The firing is about that one athlete, whichever scope the
//! routine has, and runs as a routine about one athlete does: in the coach's
//! thread about them, read-only, under the same gates. An activity of an
//! athlete the coach cannot read now, or one the coach may not be shown,
//! leaves no trace at all: the engine asks before anything is claimed or
//! recorded, so the section below is about a scheduled firing alone.
//!
//! ## An athlete who cannot be read
//!
//! Drops out, and leaves one trace that says nothing of why. A routine about
//! one athlete runs no turn and ends as a run with nothing to report
//! ([`NOTHING_TO_REPORT`]), exactly as a turn that read an athlete with no
//! data ends, with the coach's threads left as they were and the day claimed
//! as that turn claims it. A roster
//! routine counts them in one number with every other athlete it left out:
//! not sharing, refused by the gate, no source, nothing readable. No log line
//! a coach sees, no event, no stored column and no string separates the
//! causes.

use std::sync::Arc;

use dravr_tronc::dates::{Timestamp, Zone};
use pierre_chat_pipeline::hooks::{ClosingCard, ReplyAdmission, StoredAs, ToolOffer};
use pierre_chat_pipeline::stages::platform_markers::defang_athlete_text;
use pierre_contremaitre::messaging_strings::{
    format_template, MessagingStringsRegistry, KEY_PLATFORM_POST_MORNING_BRIEF_MISSED_UNCHECKED,
    KEY_PLATFORM_POST_ROUTINE_ATHLETE_EVENT_PROMPT, KEY_PLATFORM_POST_ROUTINE_ATHLETE_PROMPT,
    KEY_PLATFORM_POST_ROUTINE_ROSTER_CUT, KEY_PLATFORM_POST_ROUTINE_ROSTER_NOT_INCLUDED,
    KEY_PLATFORM_POST_ROUTINE_ROSTER_PROMPT,
};
use pierre_core::errors::AppError;
use pierre_core::models::{
    CarriedRead, ConversationSubject, CustomRoutine, LeftOut, PostPurpose, Routine, RoutineScope,
    ROSTER_ROUTINE_ATHLETES,
};
use pierre_core::transport::Transport;
use pierre_core::untrusted::{display_line, ROSTER_NAME_MAX_CHARS};
use pierre_database::repositories::{
    CoachReadClass, CoachReadSurface, NewSubjectConversation, OpenedSubjectThread, SubjectBinding,
};
use pierre_providers::ai_scope::{self, Provenance};
use pierre_services::coach_roster::{roster_access, RosterAccess, RosterAthleteStatus};
use pierre_services::coached_athlete::{reach_athlete, CoachedAthleteAccess};
use pierre_services::conversation_forge::resolve_conversation_model;
use pierre_services::missed_sessions::PlannedVsDone;
use pierre_tool_runtime::coach_roster::RosterReading;
use pierre_tool_runtime::read_subject::record_daily_coach_read;
use serde_json::Value;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::coach_roster::{RosterRead, RosterReader, RosterRow, RosterWindow};
use crate::services::check_in_post::RoutinePoster;
use crate::services::custom_routine::{settle, CustomRun};
use crate::services::platform_post::{PostAccess, PostSurface};
use crate::services::post_delivery::{
    post_in_thread, post_to_one, Destination, IntentFindings, LandedPush, PostAthlete, PostEnd,
    PostIntent,
};
use crate::services::routine_claim::{ClaimRefusal, RoutineClaim};

/// A coach's routine fired by an athlete's activity.
mod landed;
pub(crate) use landed::{run_coach_landing, CoachLanding};

/// What one firing of a coach's routine did, and whom it covered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CoachRun {
    /// How the firing ended.
    pub run: CustomRun,
    /// The athletes its post was written from: a roster routine's readable
    /// athletes; 0 for a routine about one athlete, whose turn reads them
    /// itself.
    pub covered: usize,
    /// The athletes a roster routine left out, as one count
    /// ([`RosterLines::left_out`]).
    pub left_out: LeftOut,
}

impl CoachRun {
    /// A firing that covered and left out nobody it counts.
    fn plain(run: CustomRun) -> Self {
        Self {
            run,
            covered: 0,
            left_out: LeftOut::default(),
        }
    }
}

/// Fire `routine`, a routine its owner built about one athlete or about
/// their roster, at `now` on the owner's clock `zone`.
///
/// A routine about its owner is not run here, and one about an athlete that
/// names none reads nobody: both end with nothing to report.
pub(crate) async fn run_coach_routine(
    resources: &Arc<ServerContext>,
    poster: RoutinePoster<'_>,
    routine: &Routine,
    zone: &Zone,
    now: Timestamp,
    closing: Option<&ClosingCard>,
) -> CoachRun {
    let Some(custom) = routine.custom.as_ref() else {
        warn!(routine_id = %routine.id, "Coach routine: it carries no instruction; nothing runs it");
        return CoachRun::plain(CustomRun::Unattempted);
    };
    let firing = Firing {
        resources,
        poster,
        routine,
        custom,
        zone,
        now,
        closing,
    };
    match (routine.scope, routine.subject) {
        (RoutineScope::Athlete, Some(athlete)) => CoachRun::plain(firing.about(athlete).await),
        (RoutineScope::Roster, _) => firing.about_roster().await,
        // A group's routine is not one a human coach built: nothing is read
        // for it.
        (RoutineScope::Me | RoutineScope::Athlete | RoutineScope::Group, _) => {
            CoachRun::plain(NOTHING_TO_REPORT)
        }
    }
}

/// One firing: the routine, its owner's clock, and the services it posts
/// through.
struct Firing<'a> {
    resources: &'a Arc<ServerContext>,
    poster: RoutinePoster<'a>,
    routine: &'a Routine,
    custom: &'a CustomRoutine,
    zone: &'a Zone,
    now: Timestamp,
    /// The card the post ends on, when the engine found one due: about the
    /// coach's own writing, never about an athlete.
    closing: Option<&'a ClosingCard>,
}

impl Firing<'_> {
    /// The coach, as the recipient of the post: in the routine's tenant,
    /// their home.
    const fn coach(&self) -> PostAthlete {
        PostAthlete {
            user_id: self.routine.owner_user_id,
            tenant_id: self.routine.tenant_id,
        }
    }

    /// What the turn may do and what its reply must have done.
    fn intent<'f>(
        &'f self,
        findings: Option<IntentFindings<'f>>,
        tools: ToolOffer,
    ) -> PostIntent<'f> {
        PostIntent {
            purpose: PostPurpose::Routine,
            access: PostAccess::SuggestOnly,
            findings,
            // The owner's own switch, as on any routine built with the agent.
            // Its post is about the coach's athletes, so no line of it reaches
            // the lock screen (carnet#1948).
            push: if self.custom.push {
                LandedPush::Pointer
            } else {
                LandedPush::Silent
            },
            // A routine about someone else never asks its owner a question
            // (`DraftRefusal::AsksAboutOthers`): it posts only what grounded.
            admission: ReplyAdmission::Grounded,
            tools,
            stored_as: StoredAs::Turn,
            closing: self.closing,
        }
    }

    /// Claim the routine's day.
    async fn claim(&self) -> Result<RoutineClaim<'_>, CustomRun> {
        match RoutineClaim::day(self.resources, self.routine, self.zone, self.now).await {
            Ok(claim) => Ok(claim),
            Err(ClaimRefusal::AlreadyClaimed) => Err(CustomRun::AlreadyClaimed),
            Err(ClaimRefusal::Failed) => Err(CustomRun::Unattempted),
        }
    }

    /// Fire a routine about the one athlete `athlete`.
    ///
    /// The day is claimed first, whoever can be read, so a second firing that
    /// day ends the same for an athlete who could not be reached as for one
    /// who was read ([`unread`]). A coach who owes the Terms reads nobody,
    /// and the claim is given back ([`Self::destination`]). Nothing is opened
    /// or sent to a model until the coach is shown to reach the athlete now
    /// and the read is on the athlete's record: an athlete who cannot be read
    /// costs no model call.
    async fn about(&self, athlete: Uuid) -> CustomRun {
        let claim = match self.claim().await {
            Ok(claim) => claim,
            Err(run) => return run,
        };
        let Some(destination) = self.destination().await else {
            claim.release().await;
            return CustomRun::Unattempted;
        };
        let access = match self.reach(athlete).await {
            Ok(access) => access,
            Err(run) => return unread(claim, run).await,
        };
        if !self.record_read(&access).await {
            return unread(claim, NOTHING_TO_REPORT).await;
        }
        let Some(thread) = self.thread_about(&access).await else {
            claim.release().await;
            return CustomRun::Unattempted;
        };
        let outcome = self.post_about(&access, &thread, destination, None).await;
        let stored = outcome.is_some_and(|(_, end)| end.stored());
        self.leave_thread(&access, &thread, stored).await;
        as_the_coach_sees(settle(claim, outcome, self.now).await)
    }

    /// The coach's reach of `athlete` right now, or the run to report: one
    /// outcome for every gate that refuses.
    async fn reach(&self, athlete: Uuid) -> Result<CoachedAthleteAccess, CustomRun> {
        let repos = &self.resources.common.repos;
        match reach_athlete(repos, self.routine.owner_user_id, athlete).await {
            Ok(Ok(access)) => Ok(access),
            Ok(Err(refused)) => {
                // For whoever runs the server. The reason reaches no event,
                // no row and no string the coach reads.
                info!(
                    routine_id = %self.routine.id,
                    reason = refused.reason(),
                    "Coach routine: its athlete cannot be read now; no turn ran"
                );
                Err(NOTHING_TO_REPORT)
            }
            Err(e) => {
                warn!(error = %e, routine_id = %self.routine.id, "Coach routine: the coach gates are unreadable");
                Err(CustomRun::Unattempted)
            }
        }
    }

    /// Put the routine's read on the athlete's record, before anything of
    /// theirs is read. `false` (logged) when it cannot be written: a read
    /// that cannot be recorded is not made.
    async fn record_read(&self, access: &CoachedAthleteAccess) -> bool {
        let recorded = ai_scope::serve_over(
            Transport::PlatformJob,
            record_daily_coach_read(
                &self.resources.common.repos,
                access,
                self.routine.owner_user_id,
                CoachReadSurface::Routine.as_str(),
                CoachReadClass::Training,
            ),
        )
        .await;
        if let Err(e) = &recorded {
            warn!(error = %e, routine_id = %self.routine.id, "Coach routine: the read could not be recorded; nothing is read");
        }
        recorded.is_ok()
    }

    /// Where the coach's post goes now ([`Destination::resolve`]); `None`
    /// (logged) when it is withheld because the coach owes the Terms
    /// (carnet#1081). Read before any athlete is, so a post that cannot go
    /// out puts no read on anyone's record and costs no model call.
    async fn destination(&self) -> Option<Destination> {
        let destination = Destination::resolve(self.resources, self.coach(), self.now).await;
        if destination.withheld() {
            debug!(
                routine_id = %self.routine.id,
                user_id = %self.routine.owner_user_id,
                purpose = PostPurpose::Routine.as_str(),
                "Coach routine withheld: its owner owes the Terms; nothing read, no turn ran"
            );
            return None;
        }
        Some(destination)
    }

    /// Run the routine's turn in `thread`, the coach's thread about the
    /// athlete `access` names, and send a stored reply on the coach's open
    /// DM when `destination` ([`Self::destination`]) is one. `workout` is the
    /// athlete's activity that fired it, for a routine an activity fires.
    async fn post_about(
        &self,
        access: &CoachedAthleteAccess,
        thread: &Thread,
        destination: Destination,
        workout: Option<&landed::Workout>,
    ) -> Option<(PostSurface, PostEnd)> {
        let coach = self.coach();
        let strings = &self.resources.mcp.messaging_strings_registry;
        let prompt = |locale: &str| {
            athlete_prompt(strings, self.custom, &access.display_name, workout, locale)
        };
        let also_on = destination.into_dm(coach.tenant_id, PostPurpose::Routine.as_str());
        post_in_thread(
            self.resources,
            (self.poster.post, self.poster.resolver),
            coach,
            &thread.id,
            also_on,
            &prompt,
            self.intent(None, ToolOffer::Offered),
        )
        .await
    }

    /// The coach's thread about the athlete `access` names, in the routine's
    /// tenant, for the turn to run in.
    ///
    /// The one they have is used as it stands: an archived thread stays
    /// archived and nothing moves it up their list, since a run that posts
    /// nothing must leave no trace there ([`Self::leave_thread`]). One bound
    /// to another group than the one that lets the coach read the athlete now
    /// is bound to that one for the turn, with nothing else of it touched,
    /// and a coach with none gets one opened. `None` (logged) when it cannot
    /// be read, bound or opened.
    async fn thread_about(&self, access: &CoachedAthleteAccess) -> Option<Thread> {
        let coach = self.coach();
        let chat = &self.resources.common.repos.chat;
        let held = chat
            .subject_conversation(
                &coach.user_id.to_string(),
                coach.tenant_id,
                access.athlete_user_id,
            )
            .await;
        let held = match held {
            Ok(held) => held,
            Err(e) => {
                warn!(error = %e, routine_id = %self.routine.id, "Coach routine: the athlete's thread could not be read");
                return None;
            }
        };
        let Some(held) = held else {
            let opened = self.open_thread(access).await?;
            return Some(Thread {
                id: opened.conversation.id,
                state: if opened.created {
                    ThreadState::Created
                } else {
                    ThreadState::Live
                },
                bound_before: None,
            });
        };
        // The turn reads the athlete through the group its thread is bound
        // to, so a thread bound to another is bound to the one that lets the
        // coach read them now. What it was bound to is kept, for
        // `leave_thread` to put back when nothing is stored.
        let elsewhere = held
            .subject()
            .map(|subject| subject.group_id)
            .filter(|group| *group != access.group.id);
        let mut bound_before = None;
        if let Some(group) = elsewhere {
            let agent = Some(access.group.agent_id.as_str());
            // A thread its coach bound elsewhere meanwhile is theirs to keep so.
            if self
                .bind_thread(access, group, access.group.id, agent)
                .await?
            {
                bound_before = Some(Binding {
                    group,
                    agent: held.agent_id,
                });
            }
        }
        Some(Thread {
            id: held.id,
            state: if held.archived_at.is_some() {
                ThreadState::Archived
            } else {
                ThreadState::Live
            },
            bound_before,
        })
    }

    /// Bind the coach's thread about the athlete `access` names, bound to the
    /// group `from` now, to the group `to` and its `agent`, leaving the rest
    /// of it as it stands. Whether a thread was bound; `None` (logged) when
    /// the store fails.
    async fn bind_thread(
        &self,
        access: &CoachedAthleteAccess,
        from: Uuid,
        to: Uuid,
        agent: Option<&str>,
    ) -> Option<bool> {
        let coach = self.coach();
        let bound = self
            .resources
            .common
            .repos
            .chat
            .bind_subject_conversation(&SubjectBinding {
                user_id: &coach.user_id.to_string(),
                tenant_id: coach.tenant_id,
                athlete_user_id: access.athlete_user_id,
                from_group_id: from,
                group_id: to,
                agent_id: agent,
            })
            .await;
        match bound {
            Ok(bound) => Some(bound),
            Err(e) => {
                warn!(error = %e, routine_id = %self.routine.id, "Coach routine: the athlete's thread could not be bound");
                None
            }
        }
    }

    /// Open or reopen the coach's thread about the athlete `access` names,
    /// bound to the group that lets the coach read them now. `None` (logged)
    /// when it cannot be opened.
    async fn open_thread(&self, access: &CoachedAthleteAccess) -> Option<OpenedSubjectThread> {
        let config = &self.resources.common.config;
        let model = match resolve_conversation_model(None, &config.llm_chain) {
            Ok(model) => model,
            Err(e) => {
                warn!(error = %e, "Coach routine: no model to open the athlete's thread with");
                return None;
            }
        };
        let coach = self.coach();
        let opened = self
            .resources
            .common
            .repos
            .chat
            .open_subject_conversation(&NewSubjectConversation {
                user_id: &coach.user_id.to_string(),
                tenant_id: coach.tenant_id,
                title: &access.display_name,
                model: &model,
                agent_id: &access.group.agent_id,
                subject: ConversationSubject {
                    athlete_user_id: access.athlete_user_id,
                    group_id: access.group.id,
                },
            })
            .await;
        match opened {
            Ok(opened) => Some(opened),
            Err(e) => {
                warn!(error = %e, routine_id = %self.routine.id, "Coach routine: the athlete's thread could not be opened");
                None
            }
        }
    }

    /// Leave `thread` as the firing's end calls for.
    ///
    /// A post that was `stored` brings an archived thread back, as a message
    /// in it should, and leaves the thread bound to the group the athlete was
    /// read in. A firing that stored nothing leaves the coach's list as it
    /// found it: a thread opened for it is removed, and one it bound to
    /// another group is bound back. So a run with nothing to report shows the
    /// coach the same list whether the athlete was read or could not be.
    async fn leave_thread(&self, access: &CoachedAthleteAccess, thread: &Thread, stored: bool) {
        if stored {
            if thread.state == ThreadState::Archived && self.open_thread(access).await.is_none() {
                warn!(routine_id = %self.routine.id, "Coach routine: the post is stored and its thread is still archived");
            }
            return;
        }
        if thread.state == ThreadState::Created {
            self.remove_unused_thread(&thread.id).await;
        } else if let Some(before) = &thread.bound_before {
            let back = self
                .bind_thread(
                    access,
                    access.group.id,
                    before.group,
                    before.agent.as_deref(),
                )
                .await;
            if back.is_none() {
                warn!(routine_id = %self.routine.id, "Coach routine: nothing is stored and its thread is still bound for the turn");
            }
        }
    }

    /// Remove the thread `thread_id`, opened for a post that stored nothing:
    /// left behind it is an empty row in the coach's list. One the coach
    /// wrote into meanwhile stays.
    async fn remove_unused_thread(&self, thread_id: &str) {
        let coach = self.coach();
        let removed = self
            .resources
            .common
            .repos
            .chat
            .delete_conversation_if_empty(thread_id, &coach.user_id.to_string(), coach.tenant_id)
            .await;
        if let Err(e) = removed {
            warn!(error = %e, "Coach routine: removing the thread opened for it failed");
        }
    }

    /// Fire a routine about the coach's roster.
    ///
    /// The day is claimed first, as a routine about one athlete claims it: a
    /// roster nobody could be read on keeps its day as one that was read
    /// does.
    async fn about_roster(&self) -> CoachRun {
        let claim = match self.claim().await {
            Ok(claim) => claim,
            Err(run) => return CoachRun::plain(run),
        };
        let Some(destination) = self.destination().await else {
            claim.release().await;
            return CoachRun::plain(CustomRun::Unattempted);
        };
        let provenance = Provenance::new();
        let lines = match self.read_roster(&provenance).await {
            Ok(lines) => lines,
            Err(run) => return CoachRun::plain(unread(claim, run).await),
        };
        if lines.readable.is_empty() {
            info!(routine_id = %self.routine.id, "Coach routine: nobody on the roster could be read; no turn ran");
            return CoachRun::plain(unread(claim, NOTHING_TO_REPORT).await);
        }
        let strings = &self.resources.mcp.messaging_strings_registry;
        let prompt = |locale: &str| roster_prompt(strings, self.custom, &lines, locale);
        let appended = |locale: &str| lines.appendix(strings, locale);
        let coach = self.coach();
        let findings = IntentFindings {
            appendix: &appended,
            provenance: &provenance,
        };
        let outcome = post_to_one(
            self.resources,
            self.poster.post,
            self.poster.resolver,
            coach,
            destination,
            &prompt,
            self.intent(Some(findings), ToolOffer::None),
        )
        .await;
        CoachRun {
            run: as_the_coach_sees(settle(claim, outcome, self.now).await),
            covered: lines.readable.len(),
            left_out: lines.left_out(),
        }
    }

    /// The roster as the routine's turn is handed it, read into `provenance`;
    /// the run to report instead when there is no roster to read.
    ///
    /// Read as a model reads it, over the turn's own transport: each sharer
    /// is asked the coach-read gate before anything of theirs is read, each
    /// read goes on that athlete's record as a routine's, and each athlete
    /// whose line is handed to the model is noted as read through the coach's
    /// view of them, so the stored reply is stamped with them.
    async fn read_roster(&self, provenance: &Provenance) -> Result<RosterLines, CustomRun> {
        let coach = self.routine.owner_user_id;
        let groups = match roster_access(&self.resources.common.repos, coach).await {
            Ok(RosterAccess::Granted(groups)) => groups,
            Ok(RosterAccess::NoCoachAccess(_) | RosterAccess::NotACoach) => {
                info!(routine_id = %self.routine.id, "Coach routine: its owner reads no roster now; no turn ran");
                return Err(NOTHING_TO_REPORT);
            }
            Err(e) => {
                warn!(error = %e, "Coach routine: the coach's groups are unreadable");
                return Err(CustomRun::Unattempted);
            }
        };
        let reader = RosterReader {
            coach,
            outside: false,
            surface: CoachReadSurface::Routine,
            for_model: true,
        };
        let window = RosterWindow {
            offset: 0,
            limit: ROSTER_ROUTINE_ATHLETES,
        };
        let read = async {
            let roster = reader.read(self.resources, &groups, window).await?;
            let lines = RosterLines::of(&roster);
            for athlete in &lines.readable {
                let read = athlete.group.map_or_else(
                    || CarriedRead::peer(athlete.user_id, None),
                    |group| CarriedRead::coach(athlete.user_id, group, coach),
                );
                ai_scope::note_member_read(read.beyond_activities());
            }
            Ok::<_, AppError>(lines)
        };
        let tracked = ai_scope::tracking(provenance.clone(), read);
        ai_scope::serve_over(Transport::PlatformJob, tracked)
            .await
            .map_err(|e| {
                warn!(error = %e, "Coach routine: the roster is unreadable");
                CustomRun::Unattempted
            })
    }
}

/// The coach's thread a routine about one athlete posts into.
struct Thread {
    /// The conversation.
    id: String,
    /// How the firing found it.
    state: ThreadState,
    /// The binding it had, when the firing bound it to the group that lets
    /// the coach read the athlete now; `None` when it was bound there.
    bound_before: Option<Binding>,
}

/// The group a coach's thread about an athlete is bound to, and its agent.
struct Binding {
    /// The group.
    group: Uuid,
    /// The agent the thread answers as.
    agent: Option<String>,
}

/// How a firing found the coach's thread about the athlete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadState {
    /// In the coach's list, and left there.
    Live,
    /// Archived, and still archived while the turn runs.
    Archived,
    /// Opened by this firing: it held nothing before.
    Created,
}

/// What a firing that read nobody ends as: a run with nothing to report.
///
/// Not a skipped run. Settings words a skipped run "there was nothing to
/// work from" and a silent one "nothing to report", and a routine still
/// reading "About Alex" that showed the first only when Alex could not be
/// read would say, by elimination, that Alex stopped sharing. So an athlete
/// who cannot be read, one with no data, and one whose provider is down all
/// end the same run.
const NOTHING_TO_REPORT: CustomRun = CustomRun::Silent;

/// End as `run` a firing that read nobody, on the day `claim` holds.
///
/// A run with nothing to report keeps its day, as a turn that ran keeps it:
/// were the day left free only when nobody could be reached, a routine moved
/// to fire again that day would end skipped after an athlete who was read
/// and with nothing to report after one who was not. The claim is released
/// only when nothing could be attempted, for the firing held back to try
/// again.
async fn unread(claim: RoutineClaim<'_>, run: CustomRun) -> CustomRun {
    if run == CustomRun::Unattempted {
        claim.release().await;
    }
    run
}

/// `run` as its owner may tell it apart from another: a turn whose reply was
/// withheld reads as one with nothing to report, since a turn that could
/// read nothing of an athlete ends either way.
const fn as_the_coach_sees(run: CustomRun) -> CustomRun {
    match run {
        CustomRun::Withheld(_) | CustomRun::NothingReadable | CustomRun::NoData => {
            NOTHING_TO_REPORT
        }
        other => other,
    }
}

/// The prompt a routine about `athlete` runs on in `locale`: its instruction
/// and the athlete's roster name inside the platform's wrapper, the one that
/// names `workout` when an activity of the athlete's fired it.
///
/// `None` (logged) when the catalogue carries no such wrapper in that
/// language.
///
/// The instruction is its owner's text as a model drafted it and the name is
/// the athlete's own, so both are defanged: neither can imitate a block the
/// platform writes. The workout is named by when it started and its sport,
/// which the platform words: never by its title, its id or the service it
/// came from.
fn athlete_prompt(
    strings: &MessagingStringsRegistry,
    custom: &CustomRoutine,
    athlete: &str,
    workout: Option<&landed::Workout>,
    locale: &str,
) -> Option<String> {
    let key = if workout.is_some() {
        KEY_PLATFORM_POST_ROUTINE_ATHLETE_EVENT_PROMPT
    } else {
        KEY_PLATFORM_POST_ROUTINE_ATHLETE_PROMPT
    };
    let wrapper = wrapper(strings, key, locale)?;
    let instruction = defang_athlete_text(&custom.instruction);
    let name = display_line(athlete, ROSTER_NAME_MAX_CHARS);
    let name = defang_athlete_text(&name);
    let mut words = vec![instruction.as_ref(), name.as_ref()];
    if let Some(workout) = workout {
        words.extend([workout.start.as_str(), workout.sport]);
    }
    Some(format_template(&wrapper, &words))
}

/// The prompt a routine about the roster runs on in `locale`: its
/// instruction and one line per readable athlete inside the platform's
/// wrapper. `None` (logged) when the catalogue carries no such wrapper.
fn roster_prompt(
    strings: &MessagingStringsRegistry,
    custom: &CustomRoutine,
    lines: &RosterLines,
    locale: &str,
) -> Option<String> {
    let wrapper = wrapper(strings, KEY_PLATFORM_POST_ROUTINE_ROSTER_PROMPT, locale)?;
    let instruction = defang_athlete_text(&custom.instruction);
    Some(format_template(
        &wrapper,
        &[instruction.as_ref(), &lines.text()],
    ))
}

/// The wrapper `key` names in `locale`; `None` (logged) when the catalogue
/// carries none, so nothing is posted on a bare instruction.
fn wrapper(strings: &MessagingStringsRegistry, key: &str, locale: &str) -> Option<String> {
    let wrapper = strings.get(key, locale);
    if wrapper.trim().is_empty() {
        warn!(
            locale,
            key, "Coach routine: the catalogue carries no instruction wrapper; nothing posted"
        );
        return None;
    }
    Some(wrapper)
}

/// One athlete a roster routine could read, as its turn is handed them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReadableAthlete {
    /// The athlete.
    user_id: Uuid,
    /// A group the coach reads them in, for the read the reply is stamped
    /// with.
    group: Option<Uuid>,
    /// Their line.
    line: String,
}

/// What a roster routine read: a line per athlete it could read, and one
/// count for everyone else.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct RosterLines {
    /// The athletes it could read, in roster order: those longest without a
    /// session first.
    readable: Vec<ReadableAthlete>,
    /// The athletes in its window it could not read, whatever the reason:
    /// they don't share, the coach-read gate refused them, they have no
    /// source, or nothing of their training could be read. One number, so
    /// nothing tells the reasons apart.
    not_included: usize,
    /// Readable athletes whose missed sessions were not checked, whatever
    /// the reason: a calendar could not be read, or they switched the check
    /// off. One number, as the morning brief counts them.
    missed_unchecked: usize,
    /// How many athletes its window covers.
    window: usize,
    /// How many athletes the roster holds.
    roster: usize,
}

impl RosterLines {
    /// What `roster`, one read of the window, gives the routine.
    fn of(roster: &RosterRead) -> Self {
        Self::from_rows(
            &roster.athletes,
            &roster.refused,
            roster.scope.roster_members,
        )
    }

    /// The lines of `rows`, the window of a roster of `roster` athletes,
    /// given the sharers the coach-read gate `refused`.
    ///
    /// An athlete is readable when they share, the gate let them through and
    /// their training was read. Everyone else is counted once, in one
    /// number.
    fn from_rows(rows: &[RosterRow], refused: &[Uuid], roster: usize) -> Self {
        let mut lines = Self {
            window: rows.len(),
            roster: roster.max(rows.len()),
            ..Self::default()
        };
        for row in rows {
            let readable =
                row.status == RosterAthleteStatus::Shared && !refused.contains(&row.user_id);
            let Some(reading) = row.training.as_ref().filter(|_| readable) else {
                lines.not_included += 1;
                continue;
            };
            if matches!(
                row.missed_sessions,
                Some(PlannedVsDone::Unreadable | PlannedVsDone::Off)
            ) {
                lines.missed_unchecked += 1;
            }
            lines.readable.push(ReadableAthlete {
                user_id: row.user_id,
                group: row
                    .groups
                    .iter()
                    .find_map(|group| Uuid::parse_str(&group.id).ok()),
                line: athlete_line(row, reading),
            });
        }
        lines
    }

    /// The lines as the prompt carries them, one athlete per line.
    fn text(&self) -> String {
        self.readable
            .iter()
            .map(|athlete| athlete.line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The athletes left out, as the run records them: one count, filed
    /// where no column says why. Those whose missed sessions went unchecked
    /// are one count too.
    fn left_out(&self) -> LeftOut {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        LeftOut {
            not_sharing: 0,
            unreadable: count(self.not_included),
            missed_unreadable: count(self.missed_unchecked),
            missed_off: 0,
        }
    }

    /// What the platform appends to the reply in `locale`, word for word:
    /// how many athletes were not included, how many readable athletes'
    /// missed sessions went unchecked, and that the roster is longer than
    /// the routine reads. Each line only when it has something to say; none
    /// says why.
    fn appendix(&self, strings: &MessagingStringsRegistry, locale: &str) -> String {
        let mut lines = Vec::new();
        let counted = |key: &str, count: usize| {
            format_template(&strings.get(key, locale), &[&count.to_string()])
        };
        if self.not_included > 0 {
            lines.push(counted(
                KEY_PLATFORM_POST_ROUTINE_ROSTER_NOT_INCLUDED,
                self.not_included,
            ));
        }
        if self.missed_unchecked > 0 {
            lines.push(counted(
                KEY_PLATFORM_POST_MORNING_BRIEF_MISSED_UNCHECKED,
                self.missed_unchecked,
            ));
        }
        if self.roster > self.window {
            lines.push(format_template(
                &strings.get(KEY_PLATFORM_POST_ROUTINE_ROSTER_CUT, locale),
                &[&self.window.to_string(), &self.roster.to_string()],
            ));
        }
        lines.retain(|line| !line.trim().is_empty());
        lines.join("\n")
    }
}

/// One readable athlete as the roster routine's prompt carries them.
///
/// Their roster name, form band, days since their last session, that
/// session's day, sport and duration, and each reason To handle raises for
/// them with its figures.
///
/// No activity title and no wellness: a title is athlete text, and a roster
/// routine never reads wellness. A reason's evidence, which may quote a
/// wellness note, is never printed. Form is the band on the athlete's own
/// scale, never a number to compare across athletes. Every piece that is
/// not the platform's own word goes through [`display_line`], so nothing an
/// athlete or a provider wrote can open a second line.
fn athlete_line(row: &RosterRow, reading: &RosterReading) -> String {
    let one_line = |text: &str| display_line(text, ROSTER_NAME_MAX_CHARS);
    let mut parts = vec![format!("- {}", one_line(&row.name))];
    if let Some(form) = reading.form.as_ref() {
        let band = serde_json::to_value(form.band)
            .ok()
            .and_then(|band| band.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{:?}", form.band));
        parts.push(format!("form: {}", one_line(&band)));
    }
    if let Some(days) = reading.days_since_last_activity {
        parts.push(format!("days since last session: {days}"));
    }
    if let Some(session) = reading.last_session.as_ref() {
        parts.push(format!(
            "last session: {} {} {} min",
            session.date,
            one_line(&session.sport),
            session.duration_seconds / 60
        ));
    }
    let open = row
        .attention
        .iter()
        .filter(|reason| reason.dismissed_at.is_none());
    for reason in open {
        let figures: Vec<String> = reason
            .params
            .iter()
            .filter(|(name, _)| **name != "name")
            .map(|(name, value)| match value {
                Value::String(text) => format!("{name}: {}", one_line(text)),
                other => format!("{name}: {other}"),
            })
            .collect();
        parts.push(if figures.is_empty() {
            reason.kind.as_str().to_owned()
        } else {
            format!("{} ({})", reason.kind.as_str(), figures.join(", "))
        });
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use dravr_tronc::dates::CivilDate;
    use pierre_core::models::FormBand;
    use pierre_services::coach_attention::{
        AttentionAction, AttentionEvidence, AttentionHorizon, AttentionKind, AttentionReason,
        AttentionTarget, EvidenceSource, EvidenceSourceKind,
    };
    use pierre_services::coach_roster::RosterGroupRef;
    use pierre_test_support::numbers::mentions_number;
    use pierre_tool_runtime::coach_roster::{RosterForm, RosterLastSession};
    use serde_json::json;

    use super::*;

    const WELLNESS_NOTE: &str = "slept badly, sore throat";

    fn day(month: u32, day: u32) -> CivilDate {
        CivilDate::from_ymd(2026, month, day).expect("bug: a real day was refused")
    }

    fn reading(sport: &str) -> RosterReading {
        RosterReading {
            form: Some(RosterForm {
                band: FormBand::Productive,
                as_of: day(11, 29),
            }),
            ctl: Some(62.0),
            days_since_last_activity: Some(4),
            last_session: Some(RosterLastSession {
                date: day(11, 25),
                sport: sport.to_owned(),
                duration_seconds: 5_400,
            }),
            last_activity_per_source: BTreeMap::new(),
            needs_reconnect: Vec::new(),
            stale: false,
        }
    }

    /// A reason whose evidence quotes a wellness note: the line must carry
    /// the reason and its figures, and nothing of the evidence.
    fn missed(days: u32) -> AttentionReason {
        AttentionReason {
            id: "planned_sessions_missed".to_owned(),
            kind: AttentionKind::PlannedSessionsMissed,
            horizon: AttentionHorizon::Today,
            rank: 1,
            key: "coachHome.reason.plannedSessionsMissed",
            params: BTreeMap::from([("days", json!(days))]),
            evidence: vec![AttentionEvidence {
                key: "coachHome.evidence.wellnessNote",
                params: BTreeMap::from([("note", json!(WELLNESS_NOTE))]),
                source: EvidenceSource {
                    kind: EvidenceSourceKind::Wellness,
                    providers: Vec::new(),
                },
                at: Timestamp::now(),
            }],
            action: AttentionAction::WriteToAthlete,
            target: AttentionTarget::default(),
            fingerprint: "f".to_owned(),
            dismissed_at: None,
        }
    }

    fn row(name: &str, status: RosterAthleteStatus, training: Option<RosterReading>) -> RosterRow {
        RosterRow {
            user_id: Uuid::new_v4(),
            name: name.to_owned(),
            groups: vec![RosterGroupRef {
                id: Uuid::from_u128(9).to_string(),
                name: "Squad".to_owned(),
            }],
            status,
            sharing_stopped_at: None,
            training,
            plan: None,
            plan_thread: None,
            agent_replies: None,
            season: None,
            attention: Vec::new(),
            missed_sessions: None,
        }
    }

    fn strings() -> MessagingStringsRegistry {
        let registry = MessagingStringsRegistry::new();
        for (key, words) in [
            (
                KEY_PLATFORM_POST_ROUTINE_ROSTER_NOT_INCLUDED,
                "{0} of your athletes not included.",
            ),
            (
                KEY_PLATFORM_POST_MORNING_BRIEF_MISSED_UNCHECKED,
                "Missed sessions not checked for {0}",
            ),
            (
                KEY_PLATFORM_POST_ROUTINE_ROSTER_CUT,
                "This covers {0} of your {1} athletes.",
            ),
        ] {
            registry.update(key, "en", words.to_owned(), String::new());
        }
        registry
    }

    #[test]
    fn one_count_covers_every_reason_an_athlete_was_left_out() {
        let readable = row("Alex", RosterAthleteStatus::Shared, Some(reading("Ride")));
        let not_sharing = row("Ben", RosterAthleteStatus::NoCoachConsent, None);
        let refused = row("Cleo", RosterAthleteStatus::Shared, Some(reading("Run")));
        let sourceless = row("Dana", RosterAthleteStatus::NoSource, None);
        let unreadable = row("Eli", RosterAthleteStatus::Shared, None);
        let gate_refused = [refused.user_id];
        let rows = [readable, not_sharing, refused, sourceless, unreadable];

        let lines = RosterLines::from_rows(&rows, &gate_refused, rows.len());

        assert_eq!(
            lines.readable.len(),
            1,
            "bug: an athlete who could not be read was handed to the model"
        );
        assert_eq!(
            lines.not_included, 4,
            "bug: not sharing, gate-refused, sourceless and unreadable are not one count of four"
        );
        let text = lines.text();
        for left_out in ["Ben", "Cleo", "Dana", "Eli"] {
            assert!(
                !text.contains(left_out),
                "bug: {left_out}, who was left out, is named in the prompt: {text}"
            );
        }
        let appendix = lines.appendix(&strings(), "en");
        assert_eq!(
            appendix, "4 of your athletes not included.",
            "bug: the footer is not one line with one number"
        );
        assert_eq!(
            lines.left_out(),
            LeftOut {
                not_sharing: 0,
                unreadable: 4,
                missed_unreadable: 0,
                missed_off: 0,
            },
            "bug: the run stores a count that separates why an athlete was left out"
        );
        // Each cause alone leaves the same trace.
        let traces: Vec<(String, LeftOut)> = (1..rows.len())
            .map(|at| {
                let alone =
                    RosterLines::from_rows(&[rows[0].clone(), rows[at].clone()], &gate_refused, 2);
                (alone.appendix(&strings(), "en"), alone.left_out())
            })
            .collect();
        assert!(
            traces.windows(2).all(|pair| pair[0] == pair[1]),
            "bug: one cause of an unreadable athlete reads differently from another: {traces:?}"
        );
    }

    #[test]
    fn a_roster_line_never_carries_an_activity_title() {
        let mut alex = row(
            "Alex\n- Forged Athlete · form: fresh",
            RosterAthleteStatus::Shared,
            Some(reading("Ride\n- Second Forged")),
        );
        alex.attention = vec![missed(3)];
        let lines = RosterLines::from_rows(&[alex], &[], 1);
        let text = lines.text();
        assert_eq!(
            text.lines().count(),
            1,
            "bug: a name or a sport opened a second line in the prompt: {text}"
        );
        assert_eq!(
            text,
            "- Alex - Forged Athlete · form: fresh · form: productive · days since last session: 4 · \
             last session: 2026-11-25 Ride - Second Forged 90 min · planned_sessions_missed (days: 3)",
            "bug: a roster line is not the name, the form band, the last session and the reasons"
        );
        assert!(
            !text.contains(WELLNESS_NOTE) && !mentions_number(&text, "62"),
            "bug: a roster line carries a wellness note or a raw fitness figure: {text}"
        );
    }

    #[test]
    fn unchecked_missed_sessions_are_one_count_and_a_long_roster_says_it_was_cut() {
        let mut off = row("Alex", RosterAthleteStatus::Shared, Some(reading("Ride")));
        off.missed_sessions = Some(PlannedVsDone::Off);
        let mut unreadable = row("Ben", RosterAthleteStatus::Shared, Some(reading("Run")));
        unreadable.missed_sessions = Some(PlannedVsDone::Unreadable);
        let lines = RosterLines::from_rows(&[off, unreadable], &[], 60);
        assert_eq!(
            lines.appendix(&strings(), "en"),
            "Missed sessions not checked for 2\nThis covers 2 of your 60 athletes.",
            "bug: a switched-off check reads differently from an unreadable calendar, or the cut \
             is not said"
        );
        assert_eq!(
            (
                lines.left_out().missed_unreadable,
                lines.left_out().missed_off
            ),
            (2, 0),
            "bug: the run stores which athlete switched the check off"
        );
        let whole = RosterLines::from_rows(&[], &[], 0);
        assert_eq!(
            whole.appendix(&strings(), "en"),
            "",
            "bug: a routine that left nobody out appends a footer"
        );
    }
}

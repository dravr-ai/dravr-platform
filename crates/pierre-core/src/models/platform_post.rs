// ABOUTME: What a platform post is for — the purpose its once-only claim row is stored under
// ABOUTME: Shared by the post workers that take the claim and the readers that ask when one landed
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The purpose of a server-initiated agent post.
//!
//! Each post the platform makes on its own initiative is claimed under its
//! purpose in `platform_post_claims`, so one definition serves the workers
//! that take the claim and every reader that asks when that post landed. The
//! same purpose is what the post's LLM calls are charged to in `llm_usage`
//! (carnet#2025), the one post that takes no claim included.

use dravr_tronc::dates::Elapsed;

/// What a platform post is for: the key its claim is taken under.
///
/// An athlete gets each such post once however many triggers fire for it —
/// the first-sync post once ever, a check-in once per day its cadence posts
/// on, a landing reaction once per local day or once per ride, as the
/// `activity_landed.frequency` admin parameter says, and the note on a science
/// change once per change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostPurpose {
    /// The agent's first post once the athlete's data lands.
    FirstSync,
    /// The agent's check-in on the cadence the athlete chose.
    CheckIn,
    /// The agent's reaction to a workout a live sync just landed.
    ActivityLanded,
    /// The note a reply carries when a science change moved numbers the
    /// athlete had already seen, claimed under the change's id (carnet#1718).
    ScienceNote,
    /// A routine's post (ADR-036), claimed under the routine and the local
    /// day it fired for, so one slot never posts twice.
    Routine,
    /// The post of a routine a coach built about their athletes, fired by one
    /// of those athletes' activities (carnet#1906). It is held to once a day
    /// for each athlete by its own claim, and the coach's daily cap leaves
    /// it out of its count.
    RoutineAboutAthlete,
    /// A one-time announcement the platform words itself, sent by an
    /// admin's sweep to everyone it concerns (carnet#2019). Claimed under
    /// the announcement's subject, so each person is told once however many
    /// times the sweep runs; the routine engine's daily cap leaves it out of
    /// its count.
    Announcement,
    /// The reminder someone who asked for routines gets in their second
    /// silent week: they pause in a week unless they reply (carnet#2020).
    /// Claimed under the instant their silence began, so each silent spell
    /// reminds once; the routine engine's daily cap leaves it out of its
    /// count, as it does an announcement.
    SilenceReminder,
    /// The answer to the athlete's own question a background read held up,
    /// re-asked once its data landed.
    ///
    /// Not claimed: the backfill that held the question up answers it once.
    /// Named so the turn's usage rows and the notices delivering it say what
    /// it was.
    BackfillComplete,
    /// A question its asker sent where it could not be answered, asked again
    /// in their private place (carnet#2048). Claimed under the message they
    /// sent, so it is asked privately once however often the call repeats;
    /// the routine engine's daily cap and the landing reaction leave it out.
    AnswerPrivately,
    /// The card asking an account that existed before the Terms were required
    /// to accept them (carnet#1081). It follows a served direct message, at
    /// most once a week, so the routine engine's daily cap leaves it out of
    /// its count.
    LegalAsk,
    /// The one-time offer to hand the lead to the agent for the sport the
    /// athlete's first activities show (carnet#2207). Its claim is also
    /// settled, with nothing sent, once the lead already fits, so the routine
    /// engine's daily cap leaves it out of its count.
    LeadOffer,
}

impl PostPurpose {
    /// The subject a purpose owed once per athlete (or once per period) is
    /// claimed under. A purpose claimed per item — a landing reaction per
    /// ride — names the item instead.
    pub const NO_SUBJECT: &'static str = "";

    /// How long a claim taken but neither posted nor released is honoured.
    ///
    /// Past it, the instance holding the claim is presumed gone and the next
    /// trigger retakes it: a post is a turn or two, minutes at the very most,
    /// so an athlete still hears from the coach within the quarter hour.
    pub const CLAIM_LEASE: Elapsed = Elapsed::minutes(15);

    /// The purpose as its claim row stores it. Persisted values: rows already
    /// carry them, so they never change.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstSync => "first_sync",
            Self::CheckIn => "check_in",
            Self::ActivityLanded => "activity_landed",
            Self::ScienceNote => "science_note",
            Self::Routine => "routine",
            Self::RoutineAboutAthlete => "routine_about_athlete",
            Self::Announcement => "announcement",
            Self::SilenceReminder => "silence_reminder",
            Self::BackfillComplete => "backfill_complete",
            Self::AnswerPrivately => "answer_privately",
            Self::LegalAsk => "legal_ask",
            Self::LeadOffer => "lead_offer",
        }
    }
}

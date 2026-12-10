// ABOUTME: What the model reads when a turn's seat or a member read withholds a tool it called
// ABOUTME: Each text says what is withheld, why, and the way back: in place (carnet#2041), or answered privately (carnet#2048)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use crate::read_subject::{self, WELLNESS_GRANT_WHERE};

/// What the model reads when it calls a write to the caller's own account on
/// a turn that read another member's data and has no clean-room writer: the
/// way back is the caller's own message in the same conversation, which
/// composes the write apart from what was read (carnet#2041).
pub(super) fn after_member_read_message(tool_name: &str) -> String {
    format!(
        "'{tool_name}' is not available on this turn: this conversation read another \
         athlete's data, so what it says may be theirs, and nothing from it is saved to the \
         caller's own account — not as a fact, goal, plan, place or setting. If the caller \
         wants to change their own data, they can ask for it in a message of their own here: \
         it is then saved apart from what was read."
    )
}

/// What the model reads when it calls a tool withheld on the coach's seat.
pub(super) fn coach_seat_message(tool_name: &str) -> String {
    format!(
        "'{tool_name}' is not available here: you are talking to this group's coach, and \
         their own data is never read in the group. For an athlete in the group, call \
         get_group_member_activities with that athlete's name for their sessions, or \
         get_group_member_plan_status for whether they have a published plan and where their \
         coach reads it — the plan itself is never posted in the group. If the coach asks \
         about their own training, call `answer_privately` when it is offered, so they are \
         answered privately."
    )
}

/// What the model reads when it calls a read withheld in a coach's thread
/// about one athlete. A read of others no argument names (`beyond_subject`,
/// [`reads_beyond_its_subject`](super::reads_beyond_its_subject): the coach's
/// roster, their groups, other athletes) is withheld on every turn there, and
/// is answered privately (carnet#2048); any other read of the coach's own is
/// withheld only on a turn with no clean-room writer, and answers on the
/// coach's own message in the thread (carnet#2041).
pub(super) fn athlete_thread_read_message(tool_name: &str, beyond_subject: bool) -> String {
    let wellness = read_subject::wellness_data();
    let (unavailable, way_back) = if beyond_subject {
        (
            "here",
            "If the coach asks about their roster, their groups or other athletes, call \
             `answer_privately` when it is offered, so they are answered privately.",
        )
    } else {
        (
            "on this turn",
            "If the coach wants their own data, they can ask for it in a message of their own \
             here.",
        )
    };
    format!(
        "'{tool_name}' is not available {unavailable}: in this thread about one athlete it would \
         read the coach's own data, never the athlete's. The athlete's training reads here — \
         activities, the daily load history, trends, goals, training physiology and the \
         analyses of them — act on the athlete with `athlete` left out. Their wellness \
         ({wellness}) reads here only once they share it with the coach, which only they can \
         do, {WELLNESS_GRANT_WHERE}. Their memory is never readable here; say so. {way_back}"
    )
}

/// What the model reads when it calls a tool withheld in a thread about an
/// athlete the caller no longer reaches.
pub(super) fn unreached_thread_message(tool_name: &str) -> String {
    format!(
        "'{tool_name}' is not available here: this thread is about an athlete the coach no \
         longer coaches here, or who stopped sharing with them, so nothing of theirs is read or \
         written from it. If the coach wants to work on their own plan or calendar, call \
         `answer_privately` when it is offered, so they are answered privately."
    )
}

/// What the model reads when it calls a write withheld in a coach's thread
/// about one athlete, on a turn with no clean-room writer: the coach's own
/// message in the thread composes it apart from the thread (carnet#2041).
pub(super) fn athlete_thread_message(tool_name: &str) -> String {
    format!(
        "'{tool_name}' is not available on this turn: this thread is the coach's workspace \
         for one athlete's plan, and nothing said in it is saved to the coach's own account — \
         not as a fact, note, follow-up, commitment, goal or setting. The athlete's plan and \
         calendar tools act on the athlete. If the coach wants to change their own data, they \
         can ask for it in a message of their own here: it is then saved apart from this \
         thread."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What no refusal says: it never sends the coach elsewhere to ask again
    /// (carnet#2048, Group B).
    const SENT_ELSEWHERE: [&str; 3] = ["own conversation", "own thread", "another thread"];

    /// Whether `message` names `answer_privately` as offered only sometimes,
    /// and sends no one elsewhere.
    fn answers_privately_when_offered(message: &str) -> bool {
        message
            .contains("call `answer_privately` when it is offered, so they are answered privately")
            && SENT_ELSEWHERE
                .iter()
                .all(|phrase| !message.contains(phrase))
    }

    #[test]
    fn the_coach_seat_refusal_points_at_the_athlete_tool_and_answers_the_coach_privately() {
        let message = coach_seat_message("get_activities");
        assert!(
            message.contains("get_group_member_activities"),
            "the refusal points at the athlete tool: {message}"
        );
        assert!(
            answers_privately_when_offered(&message),
            "bug: the coach's own training is not answered privately, or the refusal sends \
             them elsewhere: {message}"
        );
    }

    #[test]
    fn the_unreached_thread_refusal_answers_the_coachs_own_plan_privately() {
        let message = unreached_thread_message("get_training_plan");
        assert!(
            message.starts_with("'get_training_plan' is not available here"),
            "bug: the refusal names the tool it withholds: {message}"
        );
        assert!(
            message.contains("their own plan or calendar")
                && answers_privately_when_offered(&message),
            "bug: the coach's own plan is not answered privately, or the refusal sends them \
             elsewhere: {message}"
        );
    }

    #[test]
    fn the_coach_seat_refusal_points_a_plan_request_at_the_plan_status() {
        let message = coach_seat_message("get_training_plan");
        assert!(
            message.contains("get_group_member_plan_status"),
            "the refusal names the plan-status tool a coach seat keeps: {message}"
        );
        assert!(
            message.contains("the plan itself is never posted in the group"),
            "the refusal says the plan stays out of the room: {message}"
        );
    }

    #[test]
    fn the_athlete_thread_refusal_says_nothing_is_saved_to_the_coach() {
        let message = athlete_thread_message("remember_fact");
        assert!(
            message.starts_with("'remember_fact' is not available on this turn"),
            "bug: the refusal names the tool and the turn it holds for: {message}"
        );
        assert!(
            message.contains("nothing said in it is saved to the coach's own account"),
            "bug: the refusal says nothing reaches the coach's account: {message}"
        );
        assert!(
            message.contains("ask for it in a message of their own here")
                && !message.contains("own conversation"),
            "bug: the refusal sends the coach elsewhere, not to their own message here: \
             {message}"
        );
    }

    #[test]
    fn the_athlete_thread_read_refusal_says_whose_data_it_would_read() {
        let message = athlete_thread_read_message("recall_user_memory", false);
        assert!(
            message.starts_with("'recall_user_memory' is not available on this turn"),
            "bug: the refusal names the tool it withholds: {message}"
        );
        assert!(
            message.contains("ask for it in a message of their own here")
                && !message.contains("own conversation"),
            "bug: a read of the coach's own sends them elsewhere: {message}"
        );
        let beyond = athlete_thread_read_message("list_group_members", true);
        assert!(
            beyond.starts_with("'list_group_members' is not available here")
                && beyond.contains("their roster, their groups or other athletes")
                && answers_privately_when_offered(&beyond),
            "bug: a read beyond the thread's athlete lost where it answers: {beyond}"
        );
        assert!(
            !beyond.contains("wants their own data"),
            "bug: a roster read is refused as the coach's own data: {beyond}"
        );
        assert!(
            message.contains("the coach's own data, never the athlete's"),
            "bug: the refusal says whose data the read would return: {message}"
        );
        assert!(
            message.contains("Their memory is never readable here; say so"),
            "bug: the refusal tells the model to say so rather than estimate: {message}"
        );
        assert!(
            message.contains(
                "Their wellness (sleep, HRV, resting heart rate, weight, readiness and daily \
                 notes) reads here only once they share it with the coach"
            ) && message.contains("Group info → What your human coach can do"),
            "bug: the refusal says the wellness takes the athlete's grant, and where: {message}"
        );
    }
}

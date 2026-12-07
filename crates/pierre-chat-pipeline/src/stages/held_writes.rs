// ABOUTME: Names the own writes a topic holds after it read other members' data, with the way back to them
// ABOUTME: Rendered after the tool index in the cached head, so the model never reads a held save as a missing tool (carnet#2033)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_tool_runtime::chat_catalogue::{HeldWrites, TurnReaders};

/// Name the own writes a topic holds because it read other members' data
/// (carnet#2033), or nothing when it holds none.
///
/// A withheld tool is in neither the declarations nor the tool index
/// ([`render_tool_index`](super::prompt_builder::render_tool_index)), and a
/// tool that now requires `athlete` reads as one that never wrote the
/// athlete's own account, so without this the model can only conclude it has
/// no such tool. On 2026-12-06 a coach who is also self-coached asked Home to
/// save a changed plan, two days after asking it about the roster; the agent
/// answered that it could read the plan but not write it, and offered a list
/// to copy by hand. The way back is a new topic, which the athlete can only
/// take if they are told it exists. Where others read the turn (`readers`), a
/// new topic is no way back: a group room's cards and a group chat's recent
/// room words are read again in every topic opened there, so the way back is
/// the athlete's own conversation with Dravr.
///
/// The names are sorted, and `readers` is an input of the tool index too, so
/// the block moves only when the index does and is byte-stable for as long
/// as the topic holds them: it sits in the cached head.
///
/// LIMITATION(registre#2041): `render_held_writes` sends the athlete to a new
/// topic (« + », `/reset`) or to their own conversation with Dravr instead of
/// the write coming back in the conversation where it was asked.
#[must_use]
pub(crate) fn render_held_writes(held: &HeldWrites, readers: TurnReaders) -> String {
    if held.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(2);
    if !held.withheld.is_empty() {
        lines.push(format!(
            "Held here and missing from your list: {}.",
            held.withheld.join(", ")
        ));
    }
    if !held.named_only.is_empty() {
        lines.push(format!(
            "Still in your list, but only for a coached athlete you name with `athlete`; \
             on the athlete's own account they are held: {}.",
            held.named_only.join(", ")
        ));
    }
    let way_back = if readers == TurnReaders::CallerAlone {
        "that a new topic brings it back (« + » in the app, /reset in a messaging app)"
    } else {
        "that they can ask for it in their own conversation with Dravr"
    };
    format!(
        "\n\n## Held in this topic\n\n     This topic drew on other athletes' data, so what \
         these tools would write onto the athlete's own account could carry someone \
         else's data. {} When the athlete asks for what one of them does on their own \
         account, tell them it is held in this topic because the topic drew on other \
         athletes' data, and {way_back}. Never say the tool does not exist.\n",
        lines.join(" ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    // carnet#2033: a held own write is named with the way back, never left
    // for the model to read as a tool that does not exist.
    #[test]
    fn a_held_write_is_named_with_the_new_topic_that_brings_it_back() {
        assert_eq!(
            render_held_writes(&HeldWrites::default(), TurnReaders::CallerAlone),
            "",
            "bug: a turn that holds nothing renders a block"
        );
        let block = render_held_writes(
            &HeldWrites {
                withheld: names(&["remember_fact", "save_training_plan"]),
                named_only: Vec::new(),
            },
            TurnReaders::CallerAlone,
        );
        assert!(
            block.contains("missing from your list: remember_fact, save_training_plan."),
            "bug: the withheld tools are not named: {block}"
        );
        assert!(
            !block.contains("only for a coached athlete"),
            "bug: a turn with no athlete-only write says it has one: {block}"
        );
        assert!(
            block.contains("« + »") && block.contains("/reset"),
            "bug: the way back is not given for the app and messaging: {block}"
        );
        assert!(
            block.contains("Never say the tool does not exist"),
            "bug: the block lets the model call a held tool missing: {block}"
        );
    }

    // carnet#2033: a coach who read one coached athlete keeps the plan save
    // for that athlete, so it stays listed; their own plan is held all the
    // same, and the block says so.
    #[test]
    fn a_save_offered_only_for_a_named_athlete_is_named_as_held_for_the_athletes_own_plan() {
        let block = render_held_writes(
            &HeldWrites {
                withheld: names(&["remember_fact"]),
                named_only: names(&["save_training_plan"]),
            },
            TurnReaders::CallerAlone,
        );
        assert!(
            block.contains("missing from your list: remember_fact."),
            "bug: the withheld tool is not named: {block}"
        );
        assert!(
            block.contains(
                "only for a coached athlete you name with `athlete`; on the athlete's own \
                 account they are held: save_training_plan."
            ),
            "bug: an athlete-only save reads as one that writes the athlete's own plan: {block}"
        );
    }

    // carnet#2033: a room's cards and recent words are read again in every
    // topic opened there, so a new topic would hold the same writes; the
    // athlete is sent to their own conversation instead.
    #[test]
    fn in_a_room_the_way_back_is_the_athletes_own_conversation() {
        let block = render_held_writes(
            &HeldWrites {
                withheld: names(&["remember_fact"]),
                named_only: Vec::new(),
            },
            TurnReaders::GroupRoom,
        );
        assert!(
            block.contains("remember_fact"),
            "bug: the held tool is not named in a room: {block}"
        );
        assert!(
            block.contains("their own conversation with Dravr"),
            "bug: a room's athlete is not sent to their own conversation: {block}"
        );
        assert!(
            !block.contains("/reset") && !block.contains("« + »"),
            "bug: a room's athlete is told a new topic brings the write back: {block}"
        );
        assert!(
            block.contains("Never say the tool does not exist"),
            "bug: the block lets the model call a held tool missing in a room: {block}"
        );
    }
}

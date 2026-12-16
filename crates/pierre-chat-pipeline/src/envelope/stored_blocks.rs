// ABOUTME: A reply row's stored content_blocks, split back into the plan card, the envelope notice and the scenes
// ABOUTME: Its actions and AI consent entries ride the live turn instead, so the split drops them

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What a stored reply row's `content_blocks` array becomes when the
//! envelope is rebuilt from it.

use pierre_core::models::{
    is_turn_marker_block, ACTIONS_BLOCK_TYPE, AI_CONSENT_BLOCK_TYPE, ENVELOPE_NOTICE_BLOCK_TYPE,
};
use pierre_services::plan_card::{PlanCardDraft, WORKOUT_PLAN_BLOCK_TYPE};
use serde_json::Value;

/// Split the stored `content_blocks` array into the workout plan and the
/// scene specs.
///
/// One stored rail, three block kinds: the plan extraction and the inline-viz
/// extraction both write this array, and they are told apart by the block's
/// own `type` rather than by which stage produced them. The reply's controls
/// are stored there too, as one actions entry, so a reload draws them; the
/// live turn carries them as
/// [`TurnState::actions`](super::TurnState::actions), so that entry is
/// neither a plan nor a scene. Its AI consent switches likewise ride
/// [`TurnState::ai_consent`](super::TurnState::ai_consent) live, so their
/// stored entry is dropped here. A turn marker, such as the answer key of a
/// reply to a private question, is bookkeeping and is dropped too.
///
/// A plan entry from a coach's thread about one athlete carries `subject` and
/// `draft` beside its `plan`; both travel on with it. An entry whose fields
/// do not read as that pair carries neither, and the card shows no draft.
pub(super) fn split_stored_blocks(stored: Option<&str>) -> StoredBlocks {
    let Some(raw) = stored else {
        return StoredBlocks::default();
    };
    let Ok(entries) = serde_json::from_str::<Vec<Value>>(raw) else {
        return StoredBlocks::default();
    };
    let block_type = |entry: &Value| entry.get("type").and_then(Value::as_str).map(str::to_owned);
    let (notices, rest): (Vec<Value>, Vec<Value>) = entries
        .into_iter()
        .filter(|entry| {
            !block_type(entry).is_some_and(|kind| {
                is_turn_marker_block(&kind)
                    || kind == ACTIONS_BLOCK_TYPE
                    || kind == AI_CONSENT_BLOCK_TYPE
            })
        })
        .partition(|entry| block_type(entry).as_deref() == Some(ENVELOPE_NOTICE_BLOCK_TYPE));
    let (plans, scenes): (Vec<Value>, Vec<Value>) = rest
        .into_iter()
        .partition(|entry| block_type(entry).as_deref() == Some(WORKOUT_PLAN_BLOCK_TYPE));
    let plan = plans.into_iter().next().and_then(|entry| {
        let plan = serde_json::to_string(entry.get("plan")?).ok()?;
        let coach_draft = if entry.get("subject").is_some() {
            serde_json::from_value::<PlanCardDraft>(entry).ok()
        } else {
            None
        };
        Some(StoredPlan { plan, coach_draft })
    });
    let notice = notices.first().and_then(StoredNotice::from_entry);
    let scenes = if scenes.is_empty() {
        None
    } else {
        serde_json::to_string(&scenes).ok()
    };
    StoredBlocks {
        plan,
        notice,
        scenes,
    }
}

/// A stored `content_blocks` array, split by what each entry becomes.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StoredBlocks {
    /// The plan card.
    pub(super) plan: Option<StoredPlan>,
    /// The envelope notice.
    pub(super) notice: Option<StoredNotice>,
    /// Every visual spec, as the JSON array text the scene renderer reads.
    pub(super) scenes: Option<String>,
}

/// The envelope-notice entry of a stored `content_blocks` array.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct StoredNotice {
    /// The heading.
    pub(super) heading: String,
    /// One line per session.
    pub(super) lines: Vec<String>,
}

impl StoredNotice {
    /// The notice a stored entry holds; `None` when it carries no heading or
    /// no line.
    fn from_entry(entry: &Value) -> Option<Self> {
        let heading = entry.get("heading")?.as_str()?.to_owned();
        let lines: Vec<String> = entry
            .get("lines")?
            .as_array()?
            .iter()
            .filter_map(|line| line.as_str().map(str::to_owned))
            .collect();
        (!heading.is_empty() && !lines.is_empty()).then_some(Self { heading, lines })
    }

    /// The notice as prose, for a surface with no block for it: the heading,
    /// then each session on its own line.
    pub(super) fn as_text(&self) -> String {
        let mut text = self.heading.clone();
        for line in &self.lines {
            text.push('\n');
            text.push_str(line);
        }
        text
    }
}

/// The plan entry of a stored `content_blocks` array.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct StoredPlan {
    /// The card, as JSON text.
    pub(super) plan: String,
    /// `subject` and `draft`, on a card from a coach's athlete thread.
    pub(super) coach_draft: Option<PlanCardDraft>,
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{split_stored_blocks, StoredBlocks, StoredPlan};

    /// The envelope notice stored beside a chart is the platform's text: read
    /// apart, never as a scene, and folded as its heading over its lines
    /// (carnet#1495). An entry with no line reads as no notice.
    #[test]
    fn a_stored_envelope_notice_is_read_apart_from_the_charts() {
        let stored = serde_json::json!([
            { "type": "line", "title": "Load" },
            { "type": "envelope_notice", "heading": "Saved as written:", "lines": ["2026-07-14 mar: one.", "2026-07-16 jeu: two."] }
        ])
        .to_string();
        let StoredBlocks { notice, scenes, .. } = split_stored_blocks(Some(&stored));
        let notice = notice.expect("the notice entry");
        assert_eq!(
            notice.as_text(),
            "Saved as written:\n2026-07-14 mar: one.\n2026-07-16 jeu: two.",
            "bug: folded as its heading over one line per session"
        );
        let scenes: Vec<Value> = serde_json::from_str(&scenes.expect("the chart")).unwrap();
        assert_eq!(scenes.len(), 1, "bug: the notice is no chart");

        let empty =
            serde_json::json!([{ "type": "envelope_notice", "heading": "Saved:", "lines": [] }])
                .to_string();
        assert_eq!(
            split_stored_blocks(Some(&empty)),
            StoredBlocks::default(),
            "bug: an entry with no line is no notice"
        );
    }

    /// A reply's stored controls are drawn from the live turn's actions, so
    /// the stored actions entry beside a chart is neither a scene nor a plan
    /// (carnet#830).
    #[test]
    fn a_stored_actions_entry_is_not_read_as_a_scene_or_a_plan() {
        let stored = serde_json::json!([
            { "type": "line", "title": "Load" },
            { "type": "workout_plan", "plan": { "weeks": 2 } },
            { "type": "actions", "title": null, "actions": [
                { "label": "My next 2 weeks", "action_type": "postback", "value": "nx:0:fortnight" }
            ] }
        ])
        .to_string();
        let StoredBlocks {
            plan,
            notice,
            scenes,
        } = split_stored_blocks(Some(&stored));
        assert_eq!(notice, None, "bug: an actions entry is no envelope notice");
        assert_eq!(
            plan,
            Some(StoredPlan {
                plan: r#"{"weeks":2}"#.to_owned(),
                coach_draft: None,
            })
        );
        let scenes: Vec<Value> = serde_json::from_str(&scenes.expect("the chart")).unwrap();
        assert_eq!(
            scenes,
            [serde_json::json!({ "type": "line", "title": "Load" })]
        );

        let only_actions =
            serde_json::json!([{ "type": "actions", "title": null, "actions": [] }]).to_string();
        assert_eq!(
            split_stored_blocks(Some(&only_actions)),
            StoredBlocks::default(),
            "bug: a stored actions entry alone is neither a plan, a notice nor a scene"
        );
    }

    /// A card stored in a coach's athlete thread hands its `subject` and
    /// `draft` on with the plan, a `draft: null` included; a card stored
    /// anywhere else, or one whose fields do not read, hands on neither
    /// (carnet#1070).
    #[test]
    fn a_stored_athlete_card_carries_its_subject_and_draft_on() {
        let athlete = "7b0e4c0e-55a4-4a49-9d3e-3c3c8f0a1b2c";
        let card = |extra: Value| {
            let mut entry = serde_json::json!({
                "type": "workout_plan",
                "source_tool": "save_training_plan",
                "plan": { "weeks": [] },
            });
            if let (Value::Object(entry), Value::Object(extra)) = (&mut entry, extra) {
                entry.extend(extra);
            }
            split_stored_blocks(Some(&Value::Array(vec![entry]).to_string()))
                .plan
                .expect("the plan entry")
        };
        let subject = serde_json::json!({ "user_id": athlete, "display_name": "Mira" });

        let drafted = card(serde_json::json!({
            "subject": subject,
            "draft": {
                "draft_id": "draft-1",
                "updated_at": "2026-10-16T09:30:00Z",
                "conflicts": [{ "week_start": "2026-10-19", "reason": "athlete_changed_week" }],
                "season_relaid": false,
            },
        }));
        let coach_draft = drafted.coach_draft.expect("the drafted card's fields");
        assert_eq!(coach_draft.subject.display_name, "Mira");
        assert_eq!(coach_draft.subject.user_id.to_string(), athlete);
        let state = coach_draft.draft.expect("the draft's standing");
        assert_eq!(state.draft_id, "draft-1");
        assert_eq!(state.conflicts[0].week_start, "2026-10-19");

        let live = card(serde_json::json!({ "subject": subject, "draft": null }));
        let coach_draft = live.coach_draft.expect("the live card names its athlete");
        assert_eq!(coach_draft.draft, None);

        assert_eq!(card(serde_json::json!({})).coach_draft, None);
        assert_eq!(
            card(serde_json::json!({ "subject": "Mira" })).coach_draft,
            None,
            "a subject that does not read hands on nothing"
        );
    }
}

// ABOUTME: The unusual-break routine's card in chat: the consent drawn by the platform, Turn on, No thanks, Turn off
// ABOUTME: Pins that only Turn on makes the routine and its receipt, that a coached athlete is refused, and that the agent may suggest it once

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1793 slice 7: the card that asks.
//!
//! The model writes `watch: breaks`; everything else on the card is the
//! platform's. Turns run through the real pipeline with a scripted model
//! (`routine_card_test`'s desk); every card string is worded as its own key,
//! so a line shows which string was rendered whatever the catalogue says.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    KEY_ROUTINES_BASELINE_CARD_COACHED, KEY_ROUTINES_BASELINE_CARD_CONFIRMED,
    KEY_ROUTINES_BASELINE_CARD_DECLARED, KEY_ROUTINES_BASELINE_CARD_DECLINED,
    KEY_ROUTINES_BASELINE_CARD_EFFECT, KEY_ROUTINES_BASELINE_CARD_HEADING,
    KEY_ROUTINES_BASELINE_CARD_HOW, KEY_ROUTINES_BASELINE_CARD_KEEP_ON,
    KEY_ROUTINES_BASELINE_CARD_KEPT_ON, KEY_ROUTINES_BASELINE_CARD_NO_THANKS,
    KEY_ROUTINES_BASELINE_CARD_POLICY, KEY_ROUTINES_BASELINE_CARD_PROFILING,
    KEY_ROUTINES_BASELINE_CARD_STATUS_ON, KEY_ROUTINES_BASELINE_CARD_STOP,
    KEY_ROUTINES_BASELINE_CARD_TURNED_OFF, KEY_ROUTINES_BASELINE_CARD_TURN_OFF,
    KEY_ROUTINES_BASELINE_CARD_TURN_ON, KEY_ROUTINES_BASELINE_CARD_WHAT,
    KEY_ROUTINES_BASELINE_CARD_WHO, KEY_ROUTINES_CARD_GONE, KEY_ROUTINES_CARD_REFUSED_HOUR,
    KEY_ROUTINES_CARD_REFUSED_UNREADABLE,
};
use pierre_core::models::{
    Routine, RoutineKind, RoutineState, Schedule, BREAK_BASELINE_PURPOSE, SUPPORTED_LOCALES,
};
use pierre_database::repositories::{
    ConsentEvent, ConsentEventKind, CONSENT_SOURCE_CARD, CONSENT_SOURCE_CHAT_CARD,
    ROUTINE_BASELINE_DRAFT_ACTION, ROUTINE_COACH_DRAFT_ACTION, ROUTINE_DRAFT_ACTION,
};
use pierre_services::break_nudge;
use pierre_services::user_routines::{self, ChangeOrigin, Owner};

use crate::helpers::coach_roster_fixtures::{coach, coached_group, group_agent, join_at};
use crate::helpers::notify_capture::{capture_notify, named, only, CapturedEvents};
use crate::routine_card_test::{
    block, desk, let_lapse, person, press, rendered, routines, say, sent_to_the_model,
    sunday_block, teach_the_block, worded, Desk, Person, Sent, PROSE,
};

/// What an athlete asks when they want it.
const ASK: &str = "Could you please tell me when I go longer than usual without training? \
                   I would like to know when that happens.";

/// What an athlete says when a break is on their mind, without asking.
const BREAK_TALK: &str = "I took a break after the marathon and I am finding it hard to \
                          get going again, what would you suggest for this week?";

/// A message that says nothing of a break.
const RIDE_TALK: &str = "Thanks a lot, could you tell me how my ride looked yesterday \
                         compared with the one before it?";

/// Every string the unusual-break card renders, with its placeholders.
const BASELINE_STRINGS: [(&str, usize); 19] = [
    (KEY_ROUTINES_BASELINE_CARD_HEADING, 0),
    (KEY_ROUTINES_BASELINE_CARD_WHAT, 0),
    (KEY_ROUTINES_BASELINE_CARD_HOW, 0),
    (KEY_ROUTINES_BASELINE_CARD_DECLARED, 0),
    (KEY_ROUTINES_BASELINE_CARD_PROFILING, 0),
    (KEY_ROUTINES_BASELINE_CARD_EFFECT, 0),
    (KEY_ROUTINES_BASELINE_CARD_WHO, 0),
    (KEY_ROUTINES_BASELINE_CARD_STOP, 0),
    (KEY_ROUTINES_BASELINE_CARD_POLICY, 1),
    (KEY_ROUTINES_BASELINE_CARD_TURN_ON, 0),
    (KEY_ROUTINES_BASELINE_CARD_NO_THANKS, 0),
    (KEY_ROUTINES_BASELINE_CARD_CONFIRMED, 2),
    (KEY_ROUTINES_BASELINE_CARD_DECLINED, 0),
    (KEY_ROUTINES_BASELINE_CARD_STATUS_ON, 2),
    (KEY_ROUTINES_BASELINE_CARD_TURN_OFF, 0),
    (KEY_ROUTINES_BASELINE_CARD_KEEP_ON, 0),
    (KEY_ROUTINES_BASELINE_CARD_TURNED_OFF, 0),
    (KEY_ROUTINES_BASELINE_CARD_KEPT_ON, 0),
    (KEY_ROUTINES_BASELINE_CARD_COACHED, 0),
];

/// The card desk, with the unusual-break card's strings worded as their
/// keys too.
async fn breaks_desk() -> Desk {
    let desk = desk().await;
    for locale in SUPPORTED_LOCALES {
        for (key, placeholders) in BASELINE_STRINGS {
            desk.res.mcp.messaging_strings_registry.update(
                key,
                locale,
                worded(key, placeholders),
                String::new(),
            );
        }
    }
    desk
}

/// The contract sentence that teaches the hint, as far as the platform
/// reads it: the line it writes into the turn.
const BREAKS_RULE: &str = "\n\nWhen the routines message says breaks: available, you may offer \
                           the unusual-break routine with a block whose one line is watch: breaks.";

/// Add the routine rule and the sentence that teaches the unusual-break
/// hint to the platform contract, as the contremaitre sync will once that
/// sentence lands.
fn teach_the_hint(desk: &Desk) {
    teach_the_block(desk);
    let registry = &desk.res.mcp.prompt_registry;
    let contract = registry.platform_contract_prompt();
    registry.update_system_prompt(
        "platform_contract",
        format!("{contract}{BREAKS_RULE}"),
        String::new(),
    );
}

/// The model's reply asking for the card.
fn breaks_block() -> String {
    block("watch: breaks")
}

/// The athlete's unusual-break routine, if they have one.
async fn nudge(desk: &Desk, who: &Person) -> Option<Routine> {
    let repos = &desk.res.common.repos;
    let owner = Owner::resolve(repos, who.user, who.tenant).await.unwrap();
    break_nudge::nudge_of(repos, owner).await.unwrap()
}

/// The athlete's receipts, oldest first.
async fn receipts(desk: &Desk, who: &Person) -> Vec<ConsentEvent> {
    let repos = &desk.res.common.repos;
    let owner = Owner::resolve(repos, who.user, who.tenant).await.unwrap();
    repos
        .routine_consents
        .consent_events(owner.home, who.user, BREAK_BASELINE_PURPOSE)
        .await
        .unwrap()
}

/// How many unusual-break cards of `who`'s still wait for an answer.
async fn cards_waiting(desk: &Desk, who: &Person) -> usize {
    desk.res
        .common
        .repos
        .agent_drafts
        .pending_actions_of(
            &who.user.to_string(),
            &who.tenant.to_string(),
            ROUTINE_BASELINE_DRAFT_ACTION,
        )
        .await
        .unwrap()
        .len()
}

/// `who` now shares their training with a human coach; the group's id.
async fn coached(desk: &Desk, who: &Person) -> String {
    let res = &desk.res;
    let casey = coach(res, &format!("casey-{}@card.test", who.user), "Casey Coach").await;
    let agent = group_agent(res, &casey).await;
    let group = coached_group(res, casey.tenant, casey.id, &agent, "Squad").await;
    let joined = Timestamp::now() - Elapsed::days(30);
    join_at(res, group, who.user, who.tenant, true, joined).await;
    group.to_string()
}

/// Every routine event captured, checked to name no person: each is one of
/// the unusual-break routine's own events, carries no id of any kind (no
/// user, no tenant), and holds none of `ids` (the athlete, their tenant,
/// their routine, their conversation) in any field. Their names, in the order emitted.
fn nameless(events: &CapturedEvents, ids: &[String]) -> Vec<String> {
    let routine: Vec<_> = events
        .events()
        .into_iter()
        .filter(|event| event.event.starts_with("routine."))
        .collect();
    for event in &routine {
        assert!(
            event.event.starts_with("routine.nudge_"),
            "bug: the unusual-break routine reported {}, an event that names its owner",
            event.event
        );
        assert!(
            !event.fields.keys().any(|key| key.ends_with("_id"))
                && !event.fields.contains_key("user_email"),
            "bug: {} carries an identifier, of the athlete or of their tenant: {:?}",
            event.event,
            event.fields
        );
        assert_eq!(
            event.fields.get("kind").map(String::as_str),
            Some("baseline_nudge"),
            "bug: {} does not say which routine it counts",
            event.event
        );
        for id in ids {
            assert!(
                !event
                    .fields
                    .values()
                    .any(|value| value.contains(id.as_str())),
                "bug: {} carries an id that leads to the athlete: {:?}",
                event.event,
                event.fields
            );
        }
    }
    routine.into_iter().map(|event| event.event).collect()
}

/// What the model was told about the unusual-break routine on the turn that
/// carried `message`: its `breaks:` line, if any.
async fn breaks_line(desk: &Desk, who: &Person, message: &str) -> Option<String> {
    let since = desk.model.calls_so_far();
    say(desk, Sent::by(who, message), "Understood.").await;
    sent_to_the_model(desk, since, message)
        .lines()
        .find(|line| line.starts_with("breaks:"))
        .map(str::to_owned)
}

/// The card is the platform's: it says what is read, why, that it is
/// profiling, who sees the result and how to stop, whatever the model wrote
/// beside `watch`. Only Turn on makes the routine, with its receipt.
#[tokio::test]
async fn confirming_the_card_makes_the_routine_and_the_receipt_together() {
    let desk = breaks_desk().await;
    let owner = desk.owner.clone();
    let (events, _guard) = capture_notify();

    let body = "title: Injury risk watch\nwatch: breaks\ndo: Tell me I am at risk of injury.";
    let reply = say(&desk, Sent::by(&owner, ASK), &block(body)).await;

    let card = reply
        .content
        .strip_prefix(PROSE)
        .expect("bug: the model's prose was dropped")
        .trim_start();
    let lines: Vec<&str> = card.lines().collect();
    assert_eq!(
        lines.len(),
        10,
        "bug: the consent card is not its ten lines: {card}"
    );
    for (at, key) in [
        (0, KEY_ROUTINES_BASELINE_CARD_HEADING),
        (1, KEY_ROUTINES_BASELINE_CARD_WHAT),
        (2, KEY_ROUTINES_BASELINE_CARD_HOW),
        (3, KEY_ROUTINES_BASELINE_CARD_DECLARED),
        (4, KEY_ROUTINES_BASELINE_CARD_PROFILING),
        (5, KEY_ROUTINES_BASELINE_CARD_EFFECT),
        (6, KEY_ROUTINES_BASELINE_CARD_WHO),
        (7, KEY_ROUTINES_BASELINE_CARD_STOP),
    ] {
        assert_eq!(
            lines[at],
            rendered(key, &[]),
            "bug: line {at} of the consent card is not {key}"
        );
    }
    assert!(
        lines[8].contains("09:00") && lines[8].contains("UTC"),
        "bug: the card does not say when it checks, on whose clock: {}",
        lines[8]
    );
    assert_eq!(
        lines[9],
        rendered(KEY_ROUTINES_BASELINE_CARD_POLICY, &["dravr.ai/privacy"]),
        "bug: the card does not say where the athlete's rights are set out"
    );
    assert!(
        !reply.content.contains("Injury") && !reply.content.contains("risk of injury"),
        "bug: words the model wrote beside `watch` reached the consent card"
    );
    let labels: Vec<&str> = reply
        .actions
        .iter()
        .map(|(label, _)| label.as_str())
        .collect();
    assert_eq!(
        labels,
        [
            rendered(KEY_ROUTINES_BASELINE_CARD_TURN_ON, &[]),
            rendered(KEY_ROUTINES_BASELINE_CARD_NO_THANKS, &[]),
        ],
        "bug: the card's buttons do not state the choice"
    );
    assert_eq!(
        only(&events, "routine.nudge_offered").field("hinted"),
        "false",
        "bug: a card the athlete asked for is not counted as an offer they asked for"
    );

    // Drawn, not confirmed: nothing exists and nothing is on record.
    assert_eq!(
        nudge(&desk, &owner).await,
        None,
        "bug: a card drawn made the routine"
    );
    assert!(
        receipts(&desk, &owner).await.is_empty(),
        "bug: a card drawn recorded a grant"
    );

    let answer = press(&desk, &owner, &reply.confirm()).await;

    assert_eq!(
        answer,
        rendered(KEY_ROUTINES_BASELINE_CARD_CONFIRMED, &["09:00", "UTC"]),
        "bug: Turn on is not answered with when the routine checks"
    );
    let routine = nudge(&desk, &owner)
        .await
        .expect("bug: Turn on made no routine");
    assert_eq!(
        (
            routine.kind,
            routine.state,
            routine.schedule().map(Schedule::hour),
            routine.custom.clone(),
        ),
        (RoutineKind::BaselineNudge, RoutineState::Active, Some(9), None),
        "bug: Turn on made another routine than the unusual-break one, at 09:00, with no instruction"
    );
    let on_record = receipts(&desk, &owner).await;
    assert_eq!(
        on_record.len(),
        1,
        "bug: one Turn on wrote other than one receipt"
    );
    assert_eq!(
        (
            on_record[0].event,
            on_record[0].source.as_str(),
            on_record[0].surface.as_deref(),
            on_record[0].locale.as_deref(),
            on_record[0].wording.as_deref(),
        ),
        (
            ConsentEventKind::Granted,
            CONSENT_SOURCE_CARD,
            Some("web_chat"),
            Some("en"),
            Some(card),
        ),
        "bug: the receipt does not hold the card text the athlete was shown"
    );
    assert_eq!(
        desk.scheduler.queued(),
        [(
            routine.tenant_id,
            routine.id,
            routine
                .next_fire
                .expect("bug: the routine has no first slot")
        )],
        "bug: Turn on did not queue the routine's first wake, once"
    );
    assert_eq!(
        only(&events, "routine.nudge_turned_on").field("how"),
        "created",
        "bug: Turn on is not counted as the routine turned on for the first time"
    );
    // The athlete was told only they see it: nothing reported names them.
    let ids = [
        owner.user.to_string(),
        owner.tenant.to_string(),
        routine.id.to_string(),
        owner.conversation.clone(),
    ];
    assert_eq!(
        nameless(&events, &ids),
        ["routine.nudge_offered", "routine.nudge_turned_on"],
        "bug: a grant reported other than its offer and its turning on"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: the unusual-break routine counts among routines built with the agent"
    );
    // The card is single use.
    assert_eq!(
        press(&desk, &owner, &reply.confirm()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: a second press on Turn on was not answered as already answered"
    );
    assert_eq!(
        receipts(&desk, &owner).await.len(),
        1,
        "bug: a second press recorded a second grant"
    );
}

/// No thanks writes nothing and is remembered: no routine, no receipt, and
/// Dravr never suggests it again.
#[tokio::test]
async fn a_declined_card_writes_nothing_and_nothing_is_read() {
    let desk = breaks_desk().await;
    let owner = desk.owner.clone();
    let (events, _guard) = capture_notify();
    let reply = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;

    let answer = press(&desk, &owner, &reply.not_now()).await;

    assert_eq!(
        answer,
        rendered(KEY_ROUTINES_BASELINE_CARD_DECLINED, &[]),
        "bug: No thanks is not answered in its own words"
    );
    assert_eq!(
        nudge(&desk, &owner).await,
        None,
        "bug: No thanks made the routine"
    );
    assert!(
        receipts(&desk, &owner).await.is_empty(),
        "bug: No thanks recorded a grant or a withdrawal"
    );
    assert!(
        desk.scheduler.queued().is_empty(),
        "bug: No thanks queued a wake"
    );
    assert_eq!(
        only(&events, "routine.nudge_declined").field("how"),
        "not_now",
        "bug: No thanks is not counted as the card declined"
    );
    let ids = [
        owner.user.to_string(),
        owner.tenant.to_string(),
        owner.conversation.clone(),
    ];
    assert_eq!(
        nameless(&events, &ids),
        ["routine.nudge_offered", "routine.nudge_declined"],
        "bug: a decline reported other than its offer and itself"
    );
    let exposures = desk
        .res
        .common
        .repos
        .use_case_exposures
        .use_case_exposures(owner.tenant, owner.user)
        .await
        .unwrap();
    assert!(
        exposures.iter().any(
            |exposure| exposure.use_case_id == "baseline_offer" && exposure.tapped_at.is_some()
        ),
        "bug: No thanks is not remembered, so the routine could be suggested again"
    );
    assert_eq!(
        press(&desk, &owner, &reply.confirm()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: a declined card could still be turned on"
    );
    assert_eq!(
        nudge(&desk, &owner).await,
        None,
        "bug: a declined card made the routine"
    );
}

/// An athlete who shares their training with a human coach is refused the
/// card in one line; one who starts sharing after it was drawn is refused at
/// the press.
#[tokio::test]
async fn a_coached_athlete_is_refused_the_card() {
    let desk = breaks_desk().await;
    let owner = desk.owner.clone();
    // Drawn while self-coached, then they start sharing with a coach.
    let drawn = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    coached(&desk, &owner).await;

    assert_eq!(
        press(&desk, &owner, &drawn.confirm()).await,
        rendered(KEY_ROUTINES_BASELINE_CARD_COACHED, &[]),
        "bug: Turn on was accepted from an athlete who now shares with a human coach"
    );
    assert_eq!(
        nudge(&desk, &owner).await,
        None,
        "bug: a coached athlete turned the routine on"
    );
    assert!(
        receipts(&desk, &owner).await.is_empty(),
        "bug: a refused Turn on recorded a grant"
    );

    let refused = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    assert!(
        refused
            .content
            .ends_with(&rendered(KEY_ROUTINES_BASELINE_CARD_COACHED, &[])),
        "bug: a coached athlete asking for the card is not told why there is none: {}",
        refused.content
    );
    assert!(
        refused.actions.is_empty(),
        "bug: a coached athlete was drawn the consent card"
    );
    assert_eq!(
        cards_waiting(&desk, &owner).await,
        0,
        "bug: a refused card was parked"
    );
}

/// Withdrawing is as easy as granting, from the same chat: asked again
/// while the routine is on, the card offers Turn off, and that pauses it
/// and records the withdrawal.
#[tokio::test]
async fn turning_it_off_from_chat_withdraws_like_settings() {
    let desk = breaks_desk().await;
    let owner = desk.owner.clone();
    let consent = say(
        &desk,
        Sent::by(&owner, ASK),
        &block("watch: breaks\nhour: 7"),
    )
    .await;
    press(&desk, &owner, &consent.confirm()).await;
    let (events, _guard) = capture_notify();

    let status = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    assert!(
        status.content.ends_with(&rendered(
            KEY_ROUTINES_BASELINE_CARD_STATUS_ON,
            &["07:00", "UTC"]
        )),
        "bug: asked while it is on, the card does not say it is on and when it checks: {}",
        status.content
    );
    let labels: Vec<&str> = status
        .actions
        .iter()
        .map(|(label, _)| label.as_str())
        .collect();
    assert_eq!(
        labels,
        [
            rendered(KEY_ROUTINES_BASELINE_CARD_TURN_OFF, &[]),
            rendered(KEY_ROUTINES_BASELINE_CARD_KEEP_ON, &[]),
        ],
        "bug: the card of a routine that is on does not offer to turn it off"
    );
    assert!(
        named(&events, "routine.nudge_offered").is_empty(),
        "bug: the card of a routine that is on was logged as an offer"
    );
    assert_eq!(
        press(&desk, &owner, &status.not_now()).await,
        rendered(KEY_ROUTINES_BASELINE_CARD_KEPT_ON, &[]),
        "bug: Keep on is not answered in its own words"
    );
    assert_eq!(
        nudge(&desk, &owner).await.map(|routine| routine.state),
        Some(RoutineState::Active),
        "bug: Keep on turned the routine off"
    );

    // Even an athlete who now shares with a coach can turn it off here.
    coached(&desk, &owner).await;
    let again = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    assert_eq!(
        press(&desk, &owner, &again.confirm()).await,
        rendered(KEY_ROUTINES_BASELINE_CARD_TURNED_OFF, &[]),
        "bug: Turn off is not answered in its own words"
    );
    let routine = nudge(&desk, &owner)
        .await
        .expect("bug: Turn off deleted the routine");
    assert_eq!(
        (routine.state, routine.next_fire),
        (RoutineState::Paused, None),
        "bug: Turn off left the routine on, or scheduled"
    );
    let on_record = receipts(&desk, &owner).await;
    assert_eq!(
        on_record
            .iter()
            .map(|event| (event.event, event.source.as_str(), event.surface.as_deref()))
            .collect::<Vec<_>>(),
        [
            (
                ConsentEventKind::Granted,
                CONSENT_SOURCE_CARD,
                Some("web_chat")
            ),
            (
                ConsentEventKind::Withdrawn,
                CONSENT_SOURCE_CHAT_CARD,
                Some("web_chat")
            ),
        ],
        "bug: Turn off in chat did not record the withdrawal, how and where it was given"
    );
    let off = only(&events, "routine.nudge_turned_off");
    assert_eq!(
        (off.field("how"), off.field("source")),
        ("paused", CONSENT_SOURCE_CHAT_CARD),
        "bug: Turn off in chat is not counted as the routine paused from chat"
    );
    let ids = [
        owner.user.to_string(),
        owner.tenant.to_string(),
        routine.id.to_string(),
        owner.conversation.clone(),
    ];
    assert_eq!(
        nameless(&events, &ids),
        ["routine.nudge_turned_off"],
        "bug: a withdrawal from chat reported other than itself"
    );
}

/// One card per conversation, whatever it is for: a new one of either kind
/// retires the one that waits.
#[tokio::test]
async fn a_card_for_breaks_replaces_a_waiting_routine_card() {
    let desk = breaks_desk().await;
    let owner = desk.owner.clone();
    let sunday = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;
    let breaks = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;

    assert_eq!(
        press(&desk, &owner, &sunday.confirm()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: the routine card the breaks card replaced could still be confirmed"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: a replaced routine card made a routine"
    );

    let sunday_again = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;
    assert_eq!(
        press(&desk, &owner, &breaks.confirm()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: the breaks card a routine card replaced could still be turned on"
    );
    assert_eq!(
        nudge(&desk, &owner).await,
        None,
        "bug: a replaced breaks card turned the routine on"
    );
    assert_eq!(
        cards_waiting(&desk, &owner).await,
        0,
        "bug: a replaced breaks card still waits"
    );
    press(&desk, &owner, &sunday_again.confirm()).await;
    assert_eq!(
        routines(&desk, &owner).await.len(),
        1,
        "bug: the card that replaced the breaks card could not be confirmed"
    );
}

/// A binary from before this routine reads only routine drafts: it finds
/// none under the breaks card's token, so it answers "already answered" and
/// makes nothing.
#[tokio::test]
async fn an_older_draft_reader_answers_already_answered() {
    let desk = breaks_desk().await;
    let owner = desk.owner.clone();
    say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;

    let drafts = &desk.res.common.repos.agent_drafts;
    let (user, tenant) = (owner.user.to_string(), owner.tenant.to_string());
    for name in [ROUTINE_DRAFT_ACTION, ROUTINE_COACH_DRAFT_ACTION] {
        assert!(
            drafts
                .pending_actions_of(&user, &tenant, name)
                .await
                .unwrap()
                .is_empty(),
            "bug: the breaks card is parked under {name}, which an older binary confirms as a routine"
        );
    }
    assert_eq!(
        cards_waiting(&desk, &owner).await,
        1,
        "bug: the breaks card is not parked under its own name"
    );
}

/// `watch` takes breaks and an hour a routine may check at; anything else
/// earns one line and no card.
#[tokio::test]
async fn a_block_watching_something_else_or_at_an_hour_nothing_fires_is_refused_in_a_line() {
    let desk = breaks_desk().await;
    let owner = desk.owner.clone();

    let sleep = say(&desk, Sent::by(&owner, ASK), &block("watch: sleep")).await;
    assert!(
        sleep
            .content
            .ends_with(&rendered(KEY_ROUTINES_CARD_REFUSED_UNREADABLE, &[]))
            && sleep.actions.is_empty(),
        "bug: a block watching something Dravr does not watch drew a card: {}",
        sleep.content
    );
    let night = say(
        &desk,
        Sent::by(&owner, ASK),
        &block("watch: breaks\nhour: 3"),
    )
    .await;
    assert!(
        night
            .content
            .ends_with(&rendered(KEY_ROUTINES_CARD_REFUSED_HOUR, &[]))
            && night.actions.is_empty(),
        "bug: a breaks card was drawn for an hour nothing fires at: {}",
        night.content
    );
    assert_eq!(
        cards_waiting(&desk, &owner).await,
        0,
        "bug: a refused block parked a card"
    );
}

/// The agent may suggest the routine once, when a self-coached athlete's
/// own message talks about a break. A card drawn quiets it for a month, and
/// a No thanks for good.
#[tokio::test]
async fn the_agent_is_told_it_may_suggest_it_once_and_never_after_a_no_thanks() {
    let desk = breaks_desk().await;
    teach_the_hint(&desk);
    let owner = desk.owner.clone();
    let (events, _guard) = capture_notify();

    assert_eq!(
        breaks_line(&desk, &owner, RIDE_TALK).await,
        None,
        "bug: the agent was told it may suggest the routine on a message about a ride"
    );
    let since = desk.model.calls_so_far();
    let suggested = say(&desk, Sent::by(&owner, BREAK_TALK), &breaks_block()).await;
    assert_eq!(
        suggested.actions.len(),
        2,
        "bug: a suggested routine did not draw its card: {}",
        suggested.content
    );
    assert!(
        sent_to_the_model(&desk, since, BREAK_TALK).contains("\nbreaks: available"),
        "bug: the agent was not told it may suggest the routine when the athlete talks about a break"
    );
    assert_eq!(
        only(&events, "routine.nudge_offered").field("hinted"),
        "true",
        "bug: a card the platform cued is not counted as hinted"
    );

    // The card was drawn: no second suggestion, though it still waits.
    assert_eq!(
        breaks_line(&desk, &owner, BREAK_TALK).await,
        None,
        "bug: the agent was told it may suggest the routine again, a card just drawn"
    );
    press(&desk, &owner, &suggested.not_now()).await;
    assert_eq!(
        breaks_line(&desk, &owner, BREAK_TALK).await,
        None,
        "bug: the agent was told it may suggest the routine after a No thanks"
    );

    // A direct ask still draws the card.
    let asked = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    assert_eq!(
        asked.actions.len(),
        2,
        "bug: after a No thanks, asking for the routine no longer draws its card"
    );
}

/// With the routine on or paused the turn says so, and never "available":
/// a withdrawal ends suggestions for good. A coached athlete is told
/// nothing.
#[tokio::test]
async fn the_turn_says_on_or_paused_and_never_suggests_after_a_withdrawal() {
    let desk = breaks_desk().await;
    teach_the_hint(&desk);
    let owner = desk.owner.clone();
    let consent = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    press(&desk, &owner, &consent.confirm()).await;

    assert_eq!(
        breaks_line(&desk, &owner, RIDE_TALK).await.as_deref(),
        Some("breaks: on"),
        "bug: the agent is not told the routine is on"
    );
    let status = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    press(&desk, &owner, &status.confirm()).await;
    assert_eq!(
        breaks_line(&desk, &owner, BREAK_TALK).await.as_deref(),
        Some("breaks: paused"),
        "bug: after a withdrawal the agent is told something other than that it is paused"
    );

    // Deleted: the receipts remain, so it is never suggested again.
    let repos = &desk.res.common.repos;
    let routine = nudge(&desk, &owner).await.expect("a paused routine");
    let owner_of = Owner::resolve(repos, owner.user, owner.tenant)
        .await
        .unwrap();
    user_routines::remove(repos, owner_of, routine.id, ChangeOrigin::Dravr)
        .await
        .unwrap();
    assert_eq!(
        breaks_line(&desk, &owner, BREAK_TALK).await,
        None,
        "bug: the routine was suggested to an athlete who had withdrawn from it"
    );

    // Someone who shares with a human coach and never had it is told nothing.
    let other = person(&desk.res).await;
    coached(&desk, &other).await;
    assert_eq!(
        breaks_line(&desk, &other, BREAK_TALK).await,
        None,
        "bug: the routine was suggested to an athlete who shares with a human coach"
    );
}

/// A consent card left unanswered is logged as lapsed when its owner next
/// writes, and makes nothing.
#[tokio::test]
async fn a_lapsed_breaks_card_is_logged_and_turns_nothing_on() {
    let desk = breaks_desk().await;
    let owner = desk.owner.clone();
    let reply = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    let_lapse(&desk, &reply.token()).await;
    let (events, _guard) = capture_notify();

    let answer = press(&desk, &owner, &reply.confirm()).await;

    assert_ne!(
        answer,
        rendered(KEY_ROUTINES_BASELINE_CARD_CONFIRMED, &["09:00", "UTC"]),
        "bug: a card that lapsed was turned on"
    );
    assert_eq!(
        nudge(&desk, &owner).await,
        None,
        "bug: a lapsed card made the routine"
    );
    assert_eq!(
        only(&events, "routine.nudge_declined").field("how"),
        "lapsed",
        "bug: a lapsed breaks card is not counted as lapsed"
    );
}

/// "Once" is spent when the hint is given, whatever the model does with it:
/// on a second message about a break the agent is told nothing, though no
/// card was ever drawn. And the hint asks nothing of the athlete's training:
/// this one has no activity and no provider at all.
#[tokio::test]
async fn two_turns_about_a_break_give_the_hint_once_to_an_athlete_with_no_data() {
    let desk = breaks_desk().await;
    teach_the_hint(&desk);
    let owner = desk.owner.clone();
    let cached = desk
        .res
        .common
        .repos
        .activity_cache
        .latest_activity_start(owner.user, &owner.tenant)
        .await
        .unwrap();
    assert_eq!(
        cached, None,
        "test setup bug: the athlete has an activity on record"
    );

    assert_eq!(
        breaks_line(&desk, &owner, BREAK_TALK).await.as_deref(),
        Some("breaks: available"),
        "bug: the hint waits on the athlete having training data, which it must not read"
    );
    assert_eq!(
        cards_waiting(&desk, &owner).await,
        0,
        "test setup bug: the model drew a card on a turn it was scripted to say nothing on"
    );
    assert_eq!(
        breaks_line(&desk, &owner, BREAK_TALK).await,
        None,
        "bug: the hint was given a second time, though the model drew no card the first"
    );
    let exposures = desk
        .res
        .common
        .repos
        .use_case_exposures
        .use_case_exposures(owner.tenant, owner.user)
        .await
        .unwrap();
    assert!(
        exposures
            .iter()
            .any(|exposure| exposure.use_case_id == "baseline_offer"
                && exposure.last_shown_at.is_some()
                && exposure.tapped_at.is_none()),
        "bug: a hint given is not recorded as the routine shown"
    );
    // Asking for it is not a suggestion: the card is still theirs to draw.
    let asked = say(&desk, Sent::by(&owner, ASK), &breaks_block()).await;
    assert_eq!(
        asked.actions.len(),
        2,
        "bug: a spent hint keeps an athlete who asks from getting the card"
    );
}

/// A hint the model was never taught would be spent for nothing, since
/// giving it starts the quiet month. Until the platform contract teaches the
/// line, a message about a break gives no hint and records nothing shown,
/// though the routines rule itself is already live.
#[tokio::test]
async fn before_the_contract_teaches_the_hint_it_is_not_given_and_not_spent() {
    let desk = breaks_desk().await;
    teach_the_block(&desk);
    let owner = desk.owner.clone();

    assert_eq!(
        breaks_line(&desk, &owner, BREAK_TALK).await,
        None,
        "bug: the hint was given under a contract that does not teach it"
    );
    let exposures = desk
        .res
        .common
        .repos
        .use_case_exposures
        .use_case_exposures(owner.tenant, owner.user)
        .await
        .unwrap();
    assert!(
        !exposures
            .iter()
            .any(|exposure| exposure.use_case_id == "baseline_offer"),
        "bug: the one suggestion was spent on a model that could not act on it"
    );

    // Once the sentence lands, the same message gets the hint.
    teach_the_hint(&desk);
    assert_eq!(
        breaks_line(&desk, &owner, BREAK_TALK).await.as_deref(),
        Some("breaks: available"),
        "bug: the hint is not given once the contract teaches it"
    );
}

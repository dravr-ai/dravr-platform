// ABOUTME: A routine drafted in chat: the block becomes a card, and only its owner's Confirm makes a routine
// ABOUTME: Drives real turns against a scripted model, then presses the card's buttons as postbacks (carnet#1793)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1793: the agent drafts a routine, a card confirms it.
//!
//! Every test runs whole turns through `pierre_chat_pipeline::execute`. The
//! model is a script: its reply ends on a `dravr-routine` block, as the
//! contract's rule teaches it to. The card's buttons are then pressed the way
//! a surface sends a press, as a turn whose whole text is the postback.
//!
//! Two properties are pinned by name:
//!
//! - nothing is active until confirmed
//!   (`a_drafted_routine_is_not_a_routine_until_confirm_is_pressed`);
//! - the model cannot activate a routine
//!   (`the_model_writing_the_confirm_postback_confirms_nothing`).
//!
//! The card's words are registered here under their own keys, so each
//! assertion reads which string was rendered, never what it says in English.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::slice;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp, Weekday};
use pierre_chat_pipeline::surface_profile::A2A_TRANSPORT;
use pierre_chat_pipeline::{
    execute, CommandPersistence, InputSource, PipelineHooks, ReplyBlock, ServedTurn, SurfaceId,
    SurfaceProfile, SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_contremaitre::messaging_strings::{
    KEY_PRIVATELY_CARD_DRAFTED_IN_HOME, KEY_ROUTINES_CARD_ATHLETE_GONE,
    KEY_ROUTINES_CARD_READS_NOTE, KEY_ROUTINES_CARD_REFUSED_ATHLETE_AMBIGUOUS,
    KEY_ROUTINES_CARD_REFUSED_ATHLETE_MISSING, KEY_ROUTINES_CARD_REFUSED_ATHLETE_SELF,
    KEY_ROUTINES_CARD_REFUSED_ATHLETE_UNKNOWN, KEY_ROUTINES_CARD_REFUSED_COACH_ASK,
    KEY_ROUTINES_CARD_REFUSED_SCOPE_FIXED, KEY_ROUTINES_CARD_WHERE_ATHLETE,
    KEY_ROUTINES_CARD_WHO_ATHLETE, KEY_ROUTINES_CARD_WHO_ROSTER,
};
use pierre_contremaitre::messaging_strings::{
    KEY_ROUTINES_CARD_ASKS, KEY_ROUTINES_CARD_CHANGED, KEY_ROUTINES_CARD_CHANGED_EVENT,
    KEY_ROUTINES_CARD_CONFIRM, KEY_ROUTINES_CARD_CONFIRMED, KEY_ROUTINES_CARD_CONFIRMED_EVENT,
    KEY_ROUTINES_CARD_DECLINED, KEY_ROUTINES_CARD_ELSEWHERE, KEY_ROUTINES_CARD_EVENT_NOTE,
    KEY_ROUTINES_CARD_EVENT_NOTE_ATHLETE, KEY_ROUTINES_CARD_EVENT_NOTE_ROSTER,
    KEY_ROUTINES_CARD_EXPIRED, KEY_ROUTINES_CARD_GONE, KEY_ROUTINES_CARD_HEADING_CHANGE,
    KEY_ROUTINES_CARD_HEADING_CREATE, KEY_ROUTINES_CARD_LIMIT, KEY_ROUTINES_CARD_NOT_NOW,
    KEY_ROUTINES_CARD_NO_BUTTONS, KEY_ROUTINES_CARD_PENDING, KEY_ROUTINES_CARD_REFUSED_DAYS,
    KEY_ROUTINES_CARD_REFUSED_EVENT, KEY_ROUTINES_CARD_REFUSED_HOUR,
    KEY_ROUTINES_CARD_REFUSED_INSTRUCTION, KEY_ROUTINES_CARD_REFUSED_MIXED,
    KEY_ROUTINES_CARD_REFUSED_SCOPE, KEY_ROUTINES_CARD_REFUSED_TITLE,
    KEY_ROUTINES_CARD_REFUSED_UNREADABLE, KEY_ROUTINES_CARD_ROUTINE_MISSING,
    KEY_ROUTINES_CARD_WHAT, KEY_ROUTINES_CARD_WHEN, KEY_ROUTINES_CARD_WHEN_EVENT,
    KEY_ROUTINES_CARD_WHERE, KEY_ROUTINES_CARD_WHERE_ROSTER_EVENT, KEY_ROUTINES_CARD_WHO_ME,
    KEY_ROUTINES_CARD_WHO_ROSTER_EVENT, KEY_ROUTINES_DAYS_EVERY_DAY, KEY_ROUTINES_DAYS_FRI,
    KEY_ROUTINES_DAYS_MON, KEY_ROUTINES_DAYS_SAT, KEY_ROUTINES_DAYS_SUN, KEY_ROUTINES_DAYS_THU,
    KEY_ROUTINES_DAYS_TUE, KEY_ROUTINES_DAYS_WED, KEY_ROUTINES_DAYS_WEEKDAYS,
    KEY_ROUTINES_DAYS_WEEKENDS, KEY_ROUTINES_EVENT_ANY, KEY_ROUTINES_EVENT_ANY_ATHLETE,
    KEY_ROUTINES_EVENT_ANY_MIN, KEY_ROUTINES_EVENT_CYCLING, KEY_ROUTINES_EVENT_CYCLING_ATHLETE,
    KEY_ROUTINES_EVENT_CYCLING_MIN, KEY_ROUTINES_EVENT_RUNNING, KEY_ROUTINES_EVENT_RUNNING_ATHLETE,
    KEY_ROUTINES_EVENT_RUNNING_MIN, KEY_ROUTINES_EVENT_SWIMMING,
    KEY_ROUTINES_EVENT_SWIMMING_ATHLETE, KEY_ROUTINES_EVENT_SWIMMING_MIN,
};
use pierre_core::models::messaging::{ChannelType, MessageContent};
use pierre_core::models::PostPurpose;
use pierre_core::models::{
    ActivityFilter, CarriedRead, ConversationSubject, ConversationTurnId, CustomDraft,
    CustomRoutine, PersistedReplyBlock, Review, Routine, RoutineKind, RoutineScope, RoutineState,
    RoutineTrigger, Schedule, SportFamily, TenantId, Weekdays, MAX_ACTIVE_CUSTOM_ROUTINES,
    NOTICE_FINISH_REASON, SUPPORTED_LOCALES,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    NewSubjectConversation, PendingAgentDraft, ROUTINE_COACH_DRAFT_ACTION, ROUTINE_DRAFT_ACTION,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::messaging_ingress::block_render::render_reply;
use pierre_mcp_server::services::messaging_ingress::surface::messaging_surface_request;
use pierre_providers::ai_scope::{self, Provenance};
use pierre_services::user_routines::{
    self, About, Change, ChangeOrigin, Owner, RoutineScheduler, Written,
};
use pierre_test_support::delegation::{add_group_member, create_coached_group, create_group_agent};
use serde_json::json;
use uuid::Uuid;

use crate::common;
use crate::helpers::notify_capture::{capture_notify, named, only};
use crate::helpers::recording_llm::RecordingProvider;

/// What the owner asks for. Long and plain enough that the local detector
/// settles the language, and it says something recurs.
const ASK: &str = "Every Sunday evening, could you please review my last seven days of training \
                   and tell me the one thing I should focus on next week?";
/// A message that asks for a routine by name, with no recurrence word.
const ASK_BY_NAME: &str = "Could you please set up a routine for me that looks at how my \
                           training went and tells me what to focus on next?";
/// An ordinary message, with no cue and no request.
const PLAIN: &str = "Thanks a lot, could you also tell me how my training looked over the last \
                     few days and whether anything stands out to you?";

const INSTRUCTION: &str = "Review my last seven days and tell me the one thing to focus on.";

/// What the model says before its block.
pub(crate) const PROSE: &str = "Here is what I can set up for you.";

/// The contract rule that teaches the block, as far as the platform reads
/// it: the fence's name.
const RULE: &str =
    "\n\nSet up a routine with a card: end your reply on a fenced dravr-routine block.";

/// The model's reply proposing the Sunday review.
pub(crate) fn sunday_block() -> String {
    block(&format!(
        "title: Sunday week review\ndays: sun\nhour: 18\ndo: {INSTRUCTION}\nask: no"
    ))
}

/// A reply ending on a routine block of `body`.
pub(crate) fn block(body: &str) -> String {
    format!("{PROSE}\n\n```dravr-routine\n{body}\n```")
}

/// Every string a card renders, with how many placeholders it takes.
const CARD_STRINGS: [(&str, usize); 69] = [
    (KEY_ROUTINES_CARD_HEADING_CREATE, 1),
    (KEY_ROUTINES_CARD_HEADING_CHANGE, 1),
    (KEY_ROUTINES_CARD_WHEN, 3),
    (KEY_ROUTINES_CARD_WHO_ME, 0),
    (KEY_ROUTINES_CARD_WHAT, 1),
    (KEY_ROUTINES_CARD_WHERE, 0),
    (KEY_ROUTINES_CARD_ASKS, 0),
    (KEY_ROUTINES_CARD_PENDING, 0),
    (KEY_ROUTINES_CARD_CONFIRM, 0),
    (KEY_ROUTINES_CARD_NOT_NOW, 0),
    (KEY_ROUTINES_CARD_CONFIRMED, 4),
    (KEY_ROUTINES_CARD_CHANGED, 3),
    (KEY_ROUTINES_CARD_DECLINED, 0),
    (KEY_ROUTINES_CARD_EXPIRED, 0),
    (KEY_ROUTINES_CARD_GONE, 0),
    (KEY_ROUTINES_CARD_ELSEWHERE, 0),
    (KEY_ROUTINES_CARD_LIMIT, 1),
    (KEY_ROUTINES_CARD_ROUTINE_MISSING, 0),
    (KEY_ROUTINES_CARD_REFUSED_HOUR, 0),
    (KEY_ROUTINES_CARD_REFUSED_DAYS, 0),
    (KEY_ROUTINES_CARD_REFUSED_INSTRUCTION, 2),
    (KEY_ROUTINES_CARD_REFUSED_SCOPE, 0),
    (KEY_ROUTINES_CARD_REFUSED_TITLE, 1),
    (KEY_ROUTINES_CARD_REFUSED_UNREADABLE, 0),
    (KEY_ROUTINES_CARD_NO_BUTTONS, 0),
    (KEY_ROUTINES_DAYS_EVERY_DAY, 0),
    (KEY_ROUTINES_DAYS_WEEKDAYS, 0),
    (KEY_ROUTINES_DAYS_WEEKENDS, 0),
    (KEY_ROUTINES_DAYS_MON, 0),
    (KEY_ROUTINES_DAYS_TUE, 0),
    (KEY_ROUTINES_DAYS_WED, 0),
    (KEY_ROUTINES_DAYS_THU, 0),
    (KEY_ROUTINES_DAYS_FRI, 0),
    (KEY_ROUTINES_DAYS_SAT, 0),
    (KEY_ROUTINES_DAYS_SUN, 0),
    (KEY_ROUTINES_CARD_WHEN_EVENT, 1),
    (KEY_ROUTINES_CARD_EVENT_NOTE, 0),
    (KEY_ROUTINES_CARD_CONFIRMED_EVENT, 2),
    (KEY_ROUTINES_CARD_CHANGED_EVENT, 2),
    (KEY_ROUTINES_CARD_REFUSED_EVENT, 2),
    (KEY_ROUTINES_CARD_REFUSED_MIXED, 0),
    (KEY_ROUTINES_EVENT_ANY, 0),
    (KEY_ROUTINES_EVENT_ANY_MIN, 1),
    (KEY_ROUTINES_EVENT_RUNNING, 0),
    (KEY_ROUTINES_EVENT_RUNNING_MIN, 1),
    (KEY_ROUTINES_EVENT_CYCLING, 0),
    (KEY_ROUTINES_EVENT_CYCLING_MIN, 1),
    (KEY_ROUTINES_EVENT_SWIMMING, 0),
    (KEY_ROUTINES_EVENT_SWIMMING_MIN, 1),
    (KEY_ROUTINES_CARD_WHO_ATHLETE, 1),
    (KEY_ROUTINES_CARD_WHO_ROSTER, 1),
    (KEY_ROUTINES_CARD_WHERE_ATHLETE, 1),
    (KEY_ROUTINES_CARD_READS_NOTE, 0),
    (KEY_ROUTINES_CARD_REFUSED_ATHLETE_UNKNOWN, 1),
    (KEY_ROUTINES_CARD_REFUSED_ATHLETE_AMBIGUOUS, 2),
    (KEY_ROUTINES_CARD_REFUSED_ATHLETE_SELF, 0),
    (KEY_ROUTINES_CARD_REFUSED_ATHLETE_MISSING, 0),
    (KEY_PRIVATELY_CARD_DRAFTED_IN_HOME, 0),
    (KEY_ROUTINES_CARD_REFUSED_COACH_ASK, 0),
    (KEY_ROUTINES_CARD_EVENT_NOTE_ATHLETE, 0),
    (KEY_ROUTINES_CARD_EVENT_NOTE_ROSTER, 0),
    (KEY_ROUTINES_CARD_WHO_ROSTER_EVENT, 0),
    (KEY_ROUTINES_CARD_WHERE_ROSTER_EVENT, 0),
    (KEY_ROUTINES_EVENT_ANY_ATHLETE, 0),
    (KEY_ROUTINES_EVENT_RUNNING_ATHLETE, 0),
    (KEY_ROUTINES_EVENT_CYCLING_ATHLETE, 0),
    (KEY_ROUTINES_EVENT_SWIMMING_ATHLETE, 0),
    (KEY_ROUTINES_CARD_REFUSED_SCOPE_FIXED, 0),
    (KEY_ROUTINES_CARD_ATHLETE_GONE, 0),
];

/// What `key` renders to with `args`, as the tests word every string.
///
/// The key in brackets, then what it was given: a line then shows which
/// string was rendered and with what, whatever the catalogue words it as.
pub(crate) fn rendered(key: &str, args: &[&str]) -> String {
    if args.is_empty() {
        format!("[{key}]")
    } else {
        format!("[{key}] {}", args.join("|"))
    }
}

/// `key` as the tests word it: [`rendered`] with its own placeholders.
pub(crate) fn worded(key: &str, placeholders: usize) -> String {
    let slots: Vec<String> = (0..placeholders).map(|n| format!("{{{n}}}")).collect();
    rendered(key, &slots.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Records every wake it is asked to queue, in place of the routine engine.
///
/// A fake on purpose: what the engine does with a queued wake is pinned in
/// `routine_custom_test` against the real engine. Here the question is only
/// whether, and when, the card asks for one.
#[derive(Default)]
pub(crate) struct RecordingScheduler {
    queued: Mutex<Vec<(TenantId, Uuid, Timestamp)>>,
}

impl RecordingScheduler {
    pub(crate) fn queued(&self) -> Vec<(TenantId, Uuid, Timestamp)> {
        self.queued.lock().unwrap().clone()
    }
}

#[async_trait]
impl RoutineScheduler for RecordingScheduler {
    async fn wake_at(&self, tenant_id: TenantId, routine_id: Uuid, fire: Timestamp) {
        self.queued
            .lock()
            .unwrap()
            .push((tenant_id, routine_id, fire));
    }

    async fn own_plan_quiet_at(&self, _tenant: TenantId, athlete: Uuid, _quiet_at: Timestamp) {
        panic!("bug: a routine card changed the plan of athlete {athlete}");
    }
}

/// One person in the test: who they are and the conversation they write in.
#[derive(Clone)]
pub(crate) struct Person {
    pub(crate) user: Uuid,
    pub(crate) tenant: TenantId,
    pub(crate) conversation: String,
}

pub(crate) struct Desk {
    pub(crate) res: Arc<ServerContext>,
    pub(crate) model: Arc<RecordingProvider>,
    pub(crate) scheduler: Arc<RecordingScheduler>,
    pub(crate) owner: Person,
}

pub(crate) async fn person(res: &Arc<ServerContext>) -> Person {
    let email = format!("routine-card-{}@routines.test", Uuid::new_v4());
    let (user, _, tenant) =
        common::create_test_user_with_plan(&res.agent.database, &email, "professional")
            .await
            .unwrap();
    let conversation = conversation(res, user, tenant).await;
    Person {
        user,
        tenant,
        conversation,
    }
}

async fn conversation(res: &Arc<ServerContext>, user: Uuid, tenant: TenantId) -> String {
    res.common
        .repos
        .chat
        .create_conversation(
            &user.to_string(),
            tenant,
            "Routines",
            "mock-model",
            None,
            None,
        )
        .await
        .unwrap()
        .id
}

/// A server whose model is a script and whose card strings are their keys.
pub(crate) async fn desk() -> Desk {
    common::init_server_config();
    common::init_test_http_clients();
    let model = Arc::new(RecordingProvider::answering("Understood."));
    let res = common::create_test_server_resources_with_chat_provider(model.clone())
        .await
        .unwrap();
    for locale in SUPPORTED_LOCALES {
        for (key, placeholders) in CARD_STRINGS {
            res.mcp.messaging_strings_registry.update(
                key,
                locale,
                worded(key, placeholders),
                String::new(),
            );
        }
    }
    let owner = person(&res).await;
    Desk {
        res,
        model,
        scheduler: Arc::new(RecordingScheduler::default()),
        owner,
    }
}

/// Add the rule that teaches the block to the platform contract, as the
/// contremaitre sync will once the rule lands.
pub(crate) fn teach_the_block(desk: &Desk) {
    let registry = &desk.res.mcp.prompt_registry;
    let contract = registry.platform_contract_prompt();
    registry.update_system_prompt(
        "platform_contract",
        format!("{contract}{RULE}"),
        String::new(),
    );
}

/// Take the rule back out of the platform contract: the contract as it was
/// before the rule landed, which is also a deploy whose prompt sync has not
/// caught up.
fn forget_the_block(desk: &Desk) {
    let registry = &desk.res.mcp.prompt_registry;
    let contract = registry.platform_contract_prompt();
    registry.update_system_prompt(
        "platform_contract",
        contract.replace("dravr-routine", "routine"),
        String::new(),
    );
}

fn web() -> SurfaceProfile {
    SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Web,
        locale: "en".to_owned(),
        transport: None,
        prose_contract: None,
    })
}

/// One turn, as a surface would send it.
pub(crate) struct Sent<'a> {
    from: &'a Person,
    content: &'a str,
    origin: TurnOrigin,
    is_direct_message: bool,
    channel: &'static str,
    profile: SurfaceProfile,
    /// What the turn starts from having drawn on: the reads a topic's
    /// replayed history would carry into it.
    drawn: Option<Provenance>,
}

impl<'a> Sent<'a> {
    pub(crate) fn by(from: &'a Person, content: &'a str) -> Self {
        Self {
            from,
            content,
            origin: TurnOrigin::Athlete,
            is_direct_message: true,
            channel: "web",
            profile: web(),
            drawn: None,
        }
    }

    /// The same turn, sent in a room others read.
    pub(crate) fn in_a_room(self) -> Self {
        Self {
            is_direct_message: false,
            ..self
        }
    }
}

async fn run(desk: &Desk, sent: Sent<'_>) -> ServedTurn {
    let mut ctx = desk.res.chat_pipeline_context();
    let scheduler: Arc<dyn RoutineScheduler> = desk.scheduler.clone();
    ctx.routine_scheduler = Some(scheduler);
    execute(
        &ctx,
        TurnRequest {
            conversation_id: sent.from.conversation.clone(),
            user_id: sent.from.user,
            conversation_tenant_id: sent.from.tenant,
            tool_tenant_id: sent.from.tenant,
            content: sent.content.to_owned(),
            origin: sent.origin,
            input_source: InputSource::Typed,
            turn_id: ConversationTurnId::new(),
            ambient_context: None,
            quote: None,
            channel_type: sent.channel,
            is_direct_message: sent.is_direct_message,
            ambient_group_fallback: false,
            command_persistence: CommandPersistence::Always,
            sender_id: None,
            transport: Transport::WebApp,
            grant: OAuthScope::self_grant(),
            caller: None,
            hooks: PipelineHooks {
                supplied_findings: sent.drawn,
                ..PipelineHooks::none()
            },
        },
        &sent.profile,
    )
    .await
    .expect("bug: the turn failed")
}

/// What a turn the model answered came back with.
pub(crate) struct Reply {
    /// The stored reply's text.
    pub(crate) content: String,
    /// Every control the reply carries, as `(label, value)`.
    pub(crate) actions: Vec<(String, String)>,
    /// The envelope itself.
    served: ServedTurn,
}

impl Reply {
    /// The claim token of the card the reply ends on.
    pub(crate) fn token(&self) -> String {
        self.confirm()
            .strip_prefix("rt:ok:")
            .expect("bug: the card's first button is not Confirm")
            .to_owned()
    }

    /// The Confirm button's postback.
    pub(crate) fn confirm(&self) -> String {
        self.card()[0].1.clone()
    }

    /// The Not now button's postback.
    pub(crate) fn not_now(&self) -> String {
        self.card()[1].1.clone()
    }

    fn card(&self) -> &[(String, String)] {
        assert_eq!(
            self.actions.len(),
            2,
            "bug: a reply proposing a routine carries other than its card's two buttons: {:?}",
            self.actions
        );
        &self.actions
    }
}

/// `owner` says `content`, and the model answers `reply`.
pub(crate) async fn say(desk: &Desk, sent: Sent<'_>, reply: &str) -> Reply {
    desk.model.answer_with(reply);
    let served = run(desk, sent).await;
    let ServedTurn::Pipeline(envelope) = &served else {
        panic!("bug: a message the model should answer was answered as a command");
    };
    let actions = envelope
        .assistant
        .blocks
        .iter()
        .filter_map(|block| match block {
            ReplyBlock::Actions { actions, .. } => Some(actions),
            _ => None,
        })
        .flatten()
        .map(|action| (action.label.clone(), action.value.clone()))
        .collect();
    Reply {
        content: envelope.assistant.message.content.clone(),
        actions,
        served,
    }
}

/// `from` presses a button: a turn whose whole text is `postback`. The one
/// platform line it is answered with.
pub(crate) async fn press(desk: &Desk, from: &Person, postback: &str) -> String {
    let calls = desk.model.calls_so_far();
    let served = run(desk, Sent::by(from, postback)).await;
    assert_eq!(
        desk.model.calls_so_far(),
        calls,
        "bug: a press on a routine card reached a model"
    );
    match served {
        ServedTurn::Command { command, .. } => command.text,
        ServedTurn::Pipeline(_) => panic!("bug: a press on a routine card was answered by a model"),
    }
}

/// The routines `who` built with the agent, wherever they live.
pub(crate) async fn routines(desk: &Desk, who: &Person) -> Vec<Routine> {
    let repos = &desk.res.common.repos;
    let owner = Owner::resolve(repos, who.user, who.tenant).await.unwrap();
    user_routines::listed(repos, owner)
        .await
        .unwrap()
        .into_iter()
        .map(|listed| listed.routine)
        .filter(|routine| routine.kind == RoutineKind::Custom)
        .collect()
}

/// How many routine drafts of `who`'s still wait for an answer.
async fn drafts_waiting(desk: &Desk, who: &Person) -> usize {
    desk.res
        .common
        .repos
        .agent_drafts
        .pending_actions_of(
            &who.user.to_string(),
            &who.tenant.to_string(),
            ROUTINE_DRAFT_ACTION,
        )
        .await
        .unwrap()
        .len()
}

/// Make the draft `token` elapse an hour ago, as a day's wait would.
pub(crate) async fn let_lapse(desk: &Desk, token: &str) {
    lapse_since(desk, token, Elapsed::hours(1)).await;
}

/// Make the draft `token` have elapsed `ago`.
async fn lapse_since(desk: &Desk, token: &str, ago: Elapsed) {
    const EXPIRE: &str = "UPDATE guardian_pending_actions SET expires_at = $1 WHERE id = $2";
    macro_rules! expire {
        ($pool:expr, $past:expr) => {
            sqlx::query(EXPIRE)
                .bind($past)
                .bind(token)
                .execute($pool)
                .await
                .unwrap()
                .rows_affected()
        };
    }
    let past = (Timestamp::now() - ago).epoch_seconds();
    let moved = match desk.res.agent.database.backend() {
        DatabaseBackend::SQLite(db) => expire!(db.pool(), past),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => expire!(db.pool(), past),
    };
    assert_eq!(moved, 1, "test setup bug: no draft waits under that token");
}

/// What `routine` runs, without its review: a confirmed change restarts the
/// count of its unanswered posts, which is not something the change moved.
fn unreviewed(routine: &Routine) -> Option<CustomRoutine> {
    routine.custom.clone().map(|custom| CustomRoutine {
        review: Review::default(),
        ..custom
    })
}

/// A routine `who` already confirmed, created the way a card creates one.
async fn existing(desk: &Desk, who: &Person, title: &str, hour: u32) -> Routine {
    let repos = &desk.res.common.repos;
    let draft = CustomDraft::try_new(
        Weekdays::of(&[Weekday::Mon, Weekday::Wed, Weekday::Fri]),
        hour,
        "Ask me how my legs feel before I look at the plan.",
        Some(title),
        RoutineScope::Me,
        true,
    )
    .expect("test setup bug: a valid routine was refused");
    let owner = Owner::resolve(repos, who.user, who.tenant).await.unwrap();
    match user_routines::create(repos, None, owner, &draft, About::Me, Timestamp::now())
        .await
        .unwrap()
    {
        Written::Done(routine) => *routine,
        other => panic!("test setup bug: a routine was not created: {other:?}"),
    }
}

/// What the model was sent on the turn's own completion: the call carrying
/// the owner's `message` and the turn clock, which no side call carries.
pub(crate) fn sent_to_the_model(desk: &Desk, since: usize, message: &str) -> String {
    desk.model
        .requests_since(since)
        .into_iter()
        .find(|request| {
            request.conversation.contains(message)
                && request
                    .conversation
                    .contains("Current date and time for this turn:")
        })
        .map_or_else(
            || panic!("bug: no model call carried the owner's message"),
            |request| request.conversation,
        )
}

/// The proof that nothing is active until confirmed: a drafted card, whether
/// it is left unanswered or left to expire, writes no routine and schedules
/// nothing.
#[tokio::test]
async fn a_drafted_routine_is_not_a_routine_until_confirm_is_pressed() {
    let desk = desk().await;
    let owner = desk.owner.clone();

    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;

    assert!(
        !reply.content.contains("dravr-routine") && !reply.content.contains("```"),
        "bug: the block reached the stored reply: {}",
        reply.content
    );
    assert!(
        reply.content.starts_with(PROSE),
        "bug: the model's own sentence was lost: {}",
        reply.content
    );
    let summary = [
        rendered(KEY_ROUTINES_CARD_HEADING_CREATE, &["Sunday week review"]),
        rendered(
            KEY_ROUTINES_CARD_WHEN,
            &[&rendered(KEY_ROUTINES_DAYS_SUN, &[]), "18:00", "UTC"],
        ),
        rendered(KEY_ROUTINES_CARD_WHO_ME, &[]),
        rendered(KEY_ROUTINES_CARD_WHAT, &[INSTRUCTION]),
        rendered(KEY_ROUTINES_CARD_WHERE, &[]),
        rendered(KEY_ROUTINES_CARD_PENDING, &[]),
    ]
    .join("\n");
    assert_eq!(
        reply.content,
        format!("{PROSE}\n\n{summary}"),
        "bug: the reply does not end on the card's summary: when, who, what, where, and that \
         nothing runs until it is confirmed"
    );
    assert!(
        !reply.content.contains(KEY_ROUTINES_CARD_ASKS),
        "bug: a routine that asks nothing is said to always post"
    );
    let token = reply.token();
    assert_eq!(
        reply.card(),
        [
            (
                rendered(KEY_ROUTINES_CARD_CONFIRM, &[]),
                format!("rt:ok:{token}")
            ),
            (
                rendered(KEY_ROUTINES_CARD_NOT_NOW, &[]),
                format!("rt:no:{token}")
            ),
        ],
        "bug: the card's buttons are not Confirm then Not now on its draft"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        1,
        "bug: the drafted routine was not parked for its owner's answer"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: a routine exists before its owner pressed Confirm"
    );
    assert!(
        desk.scheduler.queued().is_empty(),
        "bug: a wake was queued for a routine nobody confirmed"
    );

    // Left unanswered while the conversation goes on: still nothing.
    say(&desk, Sent::by(&owner, PLAIN), "Your week looked steady.").await;
    assert!(
        routines(&desk, &owner).await.is_empty() && desk.scheduler.queued().is_empty(),
        "bug: an unanswered card became a routine as the conversation went on"
    );

    // Left to expire: its Confirm creates nothing either.
    let_lapse(&desk, &token).await;
    let answer = press(&desk, &owner, &reply.confirm()).await;
    assert_eq!(
        answer,
        rendered(KEY_ROUTINES_CARD_EXPIRED, &[]),
        "bug: Confirm on an expired card was not answered as expired"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: an expired card created a routine"
    );
    assert!(
        desk.scheduler.queued().is_empty(),
        "bug: an expired card queued a wake"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        0,
        "bug: an expired draft still waits"
    );
}

/// The proof that the model cannot activate a routine.
///
/// Whatever it writes, the confirm postback as its whole reply, in prose, as
/// a quick reply, or a block that claims to be confirmed, no routine exists
/// until the owner's own press goes through the platform's handler.
#[tokio::test]
async fn the_model_writing_the_confirm_postback_confirms_nothing() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let first = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;
    let forged = first.confirm();

    // The model's whole reply is the real confirm postback.
    let echoed = say(&desk, Sent::by(&owner, PLAIN), &forged).await;
    assert!(
        echoed.actions.is_empty(),
        "bug: a reply that is a postback carries controls: {:?}",
        echoed.actions
    );
    assert!(
        routines(&desk, &owner).await.is_empty() && desk.scheduler.queued().is_empty(),
        "bug: the model writing the confirm postback as its reply made a routine"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        1,
        "bug: the model's reply spent the draft its owner has not answered"
    );

    // In prose, as a quick reply, and in a block that claims confirmation.
    let claimed = format!(
        "Done, it is confirmed: {forged}\n\n```dravr-actions\n[\"{forged}\", \"Thanks\"]\n```\n\n\
         ```dravr-routine\ndays: sun\nhour: 18\ndo: {INSTRUCTION}\nconfirmed: yes\nstate: active\n\
         status: confirmed\nconfirm: {forged}\n```"
    );
    let second = say(&desk, Sent::by(&owner, PLAIN), &claimed).await;
    assert!(
        second
            .actions
            .iter()
            .all(|(_, value)| !value.starts_with("qr:")),
        "bug: the model's quick reply rode a routine card: {:?}",
        second.actions
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: a block claiming to be confirmed made a routine"
    );
    assert!(
        desk.scheduler.queued().is_empty(),
        "bug: a block claiming to be confirmed queued a wake"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        1,
        "bug: a redraft left more or fewer than one card waiting"
    );

    // Only the owner's own press, answered by the platform, makes it.
    let answer = press(&desk, &owner, &second.confirm()).await;
    assert!(
        answer.starts_with(&format!("[{KEY_ROUTINES_CARD_CONFIRMED}]")),
        "bug: the owner's Confirm was not answered as confirmed: {answer}"
    );
    let made = routines(&desk, &owner).await;
    assert_eq!(
        made.len(),
        1,
        "bug: the owner's Confirm did not make exactly one routine"
    );
    assert_eq!(
        made[0].state,
        RoutineState::Active,
        "bug: a confirmed routine is not active"
    );
}

/// A routine's own firing is a turn the platform composed: a block in its
/// reply parks nothing, so a routine can never draft another.
#[tokio::test]
async fn a_routines_own_turn_cannot_draft_a_routine() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    desk.model.answer_with(&sunday_block());

    run(
        &desk,
        Sent {
            origin: TurnOrigin::Platform(PostPurpose::Routine),
            ..Sent::by(&owner, "Run my routine now: «Review my week.»")
        },
    )
    .await;

    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        0,
        "bug: a turn the platform composed parked a routine draft"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: a turn the platform composed made a routine"
    );
}

#[tokio::test]
async fn confirm_from_another_conversation_or_another_user_creates_nothing() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;

    let elsewhere = Person {
        conversation: conversation(&desk.res, owner.user, owner.tenant).await,
        ..owner.clone()
    };
    assert_eq!(
        press(&desk, &elsewhere, &reply.confirm()).await,
        rendered(KEY_ROUTINES_CARD_ELSEWHERE, &[]),
        "bug: a card pressed from another conversation was not sent back to its own"
    );
    let stranger = person(&desk.res).await;
    assert_eq!(
        press(&desk, &stranger, &reply.confirm()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: someone else's press on a card was answered as anything but an unknown card"
    );
    assert_eq!(
        press(&desk, &stranger, &reply.not_now()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: someone else could discard a card that is not theirs"
    );

    assert!(
        routines(&desk, &owner).await.is_empty() && routines(&desk, &stranger).await.is_empty(),
        "bug: a press from the wrong place or the wrong person made a routine"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        1,
        "bug: a press from the wrong place or the wrong person spent the draft"
    );
    assert!(
        press(&desk, &owner, &reply.confirm())
            .await
            .starts_with(&format!("[{KEY_ROUTINES_CARD_CONFIRMED}]")),
        "bug: the owner could no longer confirm in the card's own conversation"
    );
}

#[tokio::test]
async fn confirm_creates_the_routine_and_queues_its_first_wake() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let reply = say(
        &desk,
        Sent::by(&owner, ASK),
        &block(&format!(
            "title: Sunday week review\ndays: weekends\nhour: 7pm\ndo: {INSTRUCTION}\nask: yes"
        )),
    )
    .await;
    assert!(
        reply
            .content
            .contains(&format!("[{KEY_ROUTINES_CARD_ASKS}]")),
        "bug: the card does not say a question routine always posts"
    );

    let before = Timestamp::now();
    let answer = press(&desk, &owner, &reply.confirm()).await;

    let made = routines(&desk, &owner).await;
    assert_eq!(made.len(), 1, "bug: Confirm made other than one routine");
    let routine = &made[0];
    let custom = routine
        .custom
        .as_ref()
        .expect("bug: a built routine has no instruction");
    let schedule = routine
        .schedule()
        .expect("bug: a confirmed routine is not scheduled");
    assert_eq!(
        (
            schedule.days(),
            schedule.hour(),
            custom.instruction.as_str(),
            custom.title.as_str(),
            custom.asks,
            routine.scope,
        ),
        (
            Weekdays::of(&[Weekday::Sat, Weekday::Sun]),
            19,
            INSTRUCTION,
            "Sunday week review",
            true,
            RoutineScope::Me,
        ),
        "bug: the routine is not the one the card showed"
    );
    let fire = routine
        .next_fire
        .expect("bug: a confirmed routine has no first firing");
    assert!(
        fire > before,
        "bug: the first firing is not after the moment it was confirmed"
    );
    assert_eq!(
        desk.scheduler.queued(),
        [(routine.tenant_id, routine.id, fire)],
        "bug: the routine's first wake was not queued once, for its own firing"
    );
    assert!(
        answer.starts_with(&rendered(
            KEY_ROUTINES_CARD_CONFIRMED,
            &[
                "Sunday week review",
                &rendered(KEY_ROUTINES_DAYS_WEEKENDS, &[]),
                "19:00",
                ""
            ]
        )),
        "bug: the answer does not name the routine, its days and its hour: {answer}"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        0,
        "bug: a confirmed draft still waits"
    );
}

#[tokio::test]
async fn a_second_tap_on_confirm_creates_no_second_routine() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;

    press(&desk, &owner, &reply.confirm()).await;
    let again = press(&desk, &owner, &reply.confirm()).await;

    assert_eq!(
        again,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: a second Confirm was not answered as a card already answered"
    );
    assert_eq!(
        routines(&desk, &owner).await.len(),
        1,
        "bug: a second Confirm made a second routine"
    );
    assert_eq!(
        desk.scheduler.queued().len(),
        1,
        "bug: a second Confirm queued a second wake"
    );
    assert_eq!(
        press(&desk, &owner, &reply.not_now()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: Not now on a confirmed card was not answered as already answered"
    );
    assert_eq!(
        routines(&desk, &owner).await.len(),
        1,
        "bug: Not now on a confirmed card removed the routine"
    );
}

#[tokio::test]
async fn not_now_discards_the_draft_and_says_so() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;

    let answer = press(&desk, &owner, &reply.not_now()).await;

    assert_eq!(
        answer,
        rendered(KEY_ROUTINES_CARD_DECLINED, &[]),
        "bug: Not now was not answered as declined"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        0,
        "bug: a declined draft still waits"
    );
    assert_eq!(
        press(&desk, &owner, &reply.confirm()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: a declined card could still be confirmed"
    );
    assert!(
        routines(&desk, &owner).await.is_empty() && desk.scheduler.queued().is_empty(),
        "bug: a declined card made a routine"
    );
}

#[tokio::test]
async fn a_redraft_replaces_the_waiting_card_and_the_old_buttons_are_dead() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let first = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;

    let second = say(&desk, Sent::by(&owner, PLAIN), &block("hour: 6")).await;

    assert_ne!(
        second.token(),
        first.token(),
        "bug: the redrafted card reuses the first card's draft"
    );
    assert!(
        second.content.contains(&rendered(
            KEY_ROUTINES_CARD_WHEN,
            &[&rendered(KEY_ROUTINES_DAYS_SUN, &[]), "06:00", "UTC"]
        )),
        "bug: the redraft did not keep the day and move the hour: {}",
        second.content
    );
    assert!(
        second
            .content
            .contains(&rendered(KEY_ROUTINES_CARD_WHAT, &[INSTRUCTION])),
        "bug: a redraft of the hour alone lost the instruction: {}",
        second.content
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        1,
        "bug: a redraft left two cards waiting"
    );
    assert_eq!(
        press(&desk, &owner, &first.confirm()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: the replaced card's Confirm still answers"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: the replaced card's Confirm made a routine"
    );

    press(&desk, &owner, &second.confirm()).await;
    let made = routines(&desk, &owner).await;
    assert_eq!(
        made.first().and_then(Routine::schedule).map(Schedule::hour),
        Some(6),
        "bug: the routine was not made from the redrafted card"
    );
}

#[tokio::test]
async fn confirm_at_three_active_answers_the_limit_and_keeps_the_draft() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let mut held = Vec::new();
    for at in 0..MAX_ACTIVE_CUSTOM_ROUTINES {
        held.push(existing(&desk, &owner, &format!("Routine {at}"), 7).await);
    }
    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;

    let answer = press(&desk, &owner, &reply.confirm()).await;

    assert_eq!(
        answer,
        rendered(
            KEY_ROUTINES_CARD_LIMIT,
            &[&MAX_ACTIVE_CUSTOM_ROUTINES.to_string()]
        ),
        "bug: Confirm at the limit was not answered with the limit and its count"
    );
    assert_eq!(
        routines(&desk, &owner).await.len(),
        held.len(),
        "bug: a routine past the limit was made"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        1,
        "bug: Confirm at the limit spent the draft, so its owner cannot press again"
    );

    // The owner pauses one in Settings, then presses Confirm again.
    let repos = &desk.res.common.repos;
    let resolved = Owner::resolve(repos, owner.user, owner.tenant)
        .await
        .unwrap();
    let pause = Change {
        paused: Some(true),
        ..Change::default()
    };
    user_routines::change(
        repos,
        None,
        resolved,
        held[0].id,
        &pause,
        ChangeOrigin::Dravr,
        Timestamp::now(),
    )
    .await
    .unwrap();
    let answer = press(&desk, &owner, &reply.confirm()).await;
    assert!(
        answer.starts_with(&format!("[{KEY_ROUTINES_CARD_CONFIRMED}]")),
        "bug: the same card could not be confirmed once a routine was paused: {answer}"
    );
    assert_eq!(
        routines(&desk, &owner).await.len(),
        held.len() + 1,
        "bug: the routine was not made once there was room"
    );
}

#[tokio::test]
async fn an_edit_names_its_routine_by_reference_and_changes_only_what_was_asked() {
    let desk = desk().await;
    teach_the_block(&desk);
    let owner = desk.owner.clone();
    let legs = existing(&desk, &owner, "Morning legs check", 7).await;
    let calls = desk.model.calls_so_far();
    let message = "Could you please move my morning legs check a little earlier, to six \
                   o'clock in the morning instead of seven?";

    let reply = say(&desk, Sent::by(&owner, message), &block("ref: r1\nhour: 6")).await;

    let told = sent_to_the_model(&desk, calls, message);
    assert!(
        told.contains("r1 · mon wed fri 07:00 · on · \"Morning legs check\""),
        "bug: the model was not told the routine it may refer to: {told}"
    );
    assert!(
        !told.contains(&legs.id.to_string()) && !told.contains(&legs.id.simple().to_string()),
        "bug: the model was shown the routine's id"
    );
    assert!(
        reply.content.contains(&rendered(
            KEY_ROUTINES_CARD_HEADING_CHANGE,
            &["Morning legs check"]
        )),
        "bug: a change is not headed as a change to the routine it names: {}",
        reply.content
    );
    assert_eq!(
        routines(&desk, &owner).await,
        slice::from_ref(&legs),
        "bug: the routine changed before its owner confirmed the change"
    );

    let answer = press(&desk, &owner, &reply.confirm()).await;

    assert!(
        answer.starts_with(&format!(
            "[{KEY_ROUTINES_CARD_CHANGED}] Morning legs check|"
        )),
        "bug: a confirmed change was not answered as changed: {answer}"
    );
    let after = routines(&desk, &owner).await;
    assert_eq!(after.len(), 1, "bug: a change made a second routine");
    let (schedule, was) = (after[0].schedule().unwrap(), legs.schedule().unwrap());
    assert_eq!(
        (
            after[0].id,
            schedule.hour(),
            schedule.days(),
            unreviewed(&after[0])
        ),
        (legs.id, 6, was.days(), unreviewed(&legs)),
        "bug: the change moved more than the hour it was asked to"
    );
    assert_eq!(
        desk.scheduler.queued(),
        [(after[0].tenant_id, legs.id, after[0].next_fire.unwrap())],
        "bug: the moved routine's next wake was not queued"
    );
}

/// A routine deleted between the card and its Confirm: there is nothing to
/// change, and the answer says so.
#[tokio::test]
async fn confirming_a_change_to_a_deleted_routine_says_it_is_gone() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let legs = existing(&desk, &owner, "Morning legs check", 7).await;
    let reply = say(&desk, Sent::by(&owner, PLAIN), &block("ref: r1\nhour: 6")).await;
    let repos = &desk.res.common.repos;
    let resolved = Owner::resolve(repos, owner.user, owner.tenant)
        .await
        .unwrap();
    user_routines::remove(repos, resolved, legs.id, ChangeOrigin::Dravr)
        .await
        .unwrap();

    let answer = press(&desk, &owner, &reply.confirm()).await;

    assert_eq!(
        answer,
        rendered(KEY_ROUTINES_CARD_ROUTINE_MISSING, &[]),
        "bug: a change to a deleted routine was not answered as a routine that is gone"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: a change to a deleted routine made one"
    );
}

#[tokio::test]
async fn a_reference_to_a_routine_that_is_not_theirs_is_answered_as_unreadable() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let stranger = person(&desk.res).await;
    let theirs = existing(&desk, &stranger, "Their routine", 7).await;

    let reply = say(&desk, Sent::by(&owner, PLAIN), &block("ref: r1\nhour: 6")).await;

    assert!(
        reply.actions.is_empty(),
        "bug: a reference to no routine of the owner's made a card: {:?}",
        reply.actions
    );
    assert_eq!(
        reply.content,
        format!(
            "{PROSE}\n\n{}",
            rendered(KEY_ROUTINES_CARD_REFUSED_UNREADABLE, &[])
        ),
        "bug: a block that names no routine of its owner's was not answered as one that could \
         not be read"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        0,
        "bug: a reference to no routine of the owner's parked a draft"
    );
    assert_eq!(
        routines(&desk, &stranger).await,
        [theirs],
        "bug: someone else's routine was touched"
    );
}

#[tokio::test]
async fn a_block_in_a_group_room_is_stripped_and_parks_nothing() {
    let desk = desk().await;
    let owner = desk.owner.clone();

    let reply = say(&desk, Sent::by(&owner, ASK).in_a_room(), &sunday_block()).await;

    assert_eq!(
        reply.content, PROSE,
        "bug: a block in a room others read was not stripped whole"
    );
    assert!(
        reply.actions.is_empty(),
        "bug: a room was shown one member's routine card"
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        0,
        "bug: a block in a room parked a draft"
    );
}

/// `/confirm <token>` and `/deny <token>` are the agent draft's commands.
/// Typed on a routine draft's token they make no routine and spend nothing:
/// the card still waits, and only its own buttons answer it.
#[tokio::test]
async fn the_agents_confirm_and_deny_commands_leave_a_routine_draft_waiting() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;
    desk.model.answer_with("Understood.");

    for command in ["/confirm", "/agent create confirm", "/deny"] {
        run(
            &desk,
            Sent::by(&owner, &format!("{command} {}", reply.token())),
        )
        .await;
        assert!(
            routines(&desk, &owner).await.is_empty(),
            "bug: `{command} <token>` made a routine from a routine draft"
        );
        assert!(
            desk.scheduler.queued().is_empty(),
            "bug: `{command} <token>` queued a wake"
        );
        assert_eq!(
            drafts_waiting(&desk, &owner).await,
            1,
            "bug: `{command} <token>` spent a routine draft it cannot answer"
        );
    }

    let answer = press(&desk, &owner, &reply.confirm()).await;
    assert!(
        answer.starts_with(&format!("[{KEY_ROUTINES_CARD_CONFIRMED}]")),
        "bug: the card's own Confirm no longer works after the agent's commands were typed on \
         its token: {answer}"
    );
    assert_eq!(
        routines(&desk, &owner).await.len(),
        1,
        "bug: the owner's Confirm did not make exactly one routine"
    );
}

/// The contract's rule is the feature's switch: until it teaches the block,
/// the turn is told nothing about routines, whatever the owner has.
#[tokio::test]
async fn before_the_contract_teaches_the_block_the_turn_is_told_nothing() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    existing(&desk, &owner, "Morning legs check", 7).await;
    forget_the_block(&desk);

    let calls = desk.model.calls_so_far();
    say(&desk, Sent::by(&owner, ASK), "Your week looked steady.").await;
    let told = sent_to_the_model(&desk, calls, ASK);
    assert!(
        !told.contains("Routines for this turn:") && !told.contains("offer: yes"),
        "bug: the turn was told about routines before the contract teaches the block: {told}"
    );

    teach_the_block(&desk);
    let calls = desk.model.calls_so_far();
    say(&desk, Sent::by(&owner, ASK), "Your week looked steady.").await;
    let told = sent_to_the_model(&desk, calls, ASK);
    assert!(
        told.contains(
            "Routines for this turn:\nr1 · mon wed fri 07:00 · on · \"Morning legs check\" · \
             do: Ask me how my legs feel before I look at the plan.\noffer: yes"
        ),
        "bug: once the contract teaches the block, the turn is not told the owner's routines \
         and the cued offer: {told}"
    );
}

/// The keyword cue is answered with at most one card a week: once a card
/// was offered, the cue stays quiet, whatever became of the card.
#[tokio::test]
async fn the_cue_offers_once_and_stays_quiet_after_a_card() {
    let desk = desk().await;
    teach_the_block(&desk);
    let owner = desk.owner.clone();

    let calls = desk.model.calls_so_far();
    say(&desk, Sent::by(&owner, PLAIN), "Your week looked steady.").await;
    assert!(
        !sent_to_the_model(&desk, calls, PLAIN).contains("Routines for this turn:"),
        "bug: a message with no cue, from someone with no routine, added a routines message"
    );

    let calls = desk.model.calls_so_far();
    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;
    assert!(
        sent_to_the_model(&desk, calls, ASK).contains("Routines for this turn:\noffer: yes"),
        "bug: a message that says something recurs did not cue an offer"
    );

    let calls = desk.model.calls_so_far();
    say(&desk, Sent::by(&owner, ASK), "Your week looked steady.").await;
    let told = sent_to_the_model(&desk, calls, ASK);
    assert!(
        told.contains("waiting card · sun 18:00 · \"Sunday week review\"")
            && !told.contains("offer: yes"),
        "bug: with a card waiting, the turn was not shown it, or was cued to offer another: {told}"
    );

    press(&desk, &owner, &reply.not_now()).await;
    let calls = desk.model.calls_so_far();
    say(&desk, Sent::by(&owner, ASK), "Your week looked steady.").await;
    let told = sent_to_the_model(&desk, calls, ASK);
    assert!(
        !told.contains("offer: yes") && !told.contains("waiting card"),
        "bug: a declined card was offered again within the week: {told}"
    );
}

#[tokio::test]
async fn a_block_about_someone_else_or_with_a_half_hour_is_refused_in_a_line() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let cases = [
        (
            format!("scope: athlete\ndays: sun\nhour: 18\ndo: {INSTRUCTION}"),
            format!("[{KEY_ROUTINES_CARD_REFUSED_SCOPE}]"),
        ),
        (
            format!("days: sun\nhour: 6:30\ndo: {INSTRUCTION}"),
            format!("[{KEY_ROUTINES_CARD_REFUSED_HOUR}]"),
        ),
        (
            format!("days: sun\nhour: 4\ndo: {INSTRUCTION}"),
            format!("[{KEY_ROUTINES_CARD_REFUSED_HOUR}]"),
        ),
        (
            format!("days: someday\nhour: 18\ndo: {INSTRUCTION}"),
            format!("[{KEY_ROUTINES_CARD_REFUSED_DAYS}]"),
        ),
        (
            "days: sun\nhour: 18\ndo: Too short".to_owned(),
            rendered(KEY_ROUTINES_CARD_REFUSED_INSTRUCTION, &["10", "500"]),
        ),
        (
            "days: sun\nhour: 18".to_owned(),
            rendered(KEY_ROUTINES_CARD_REFUSED_INSTRUCTION, &["10", "500"]),
        ),
        (
            format!(
                "title: {}\ndays: sun\nhour: 18\ndo: {INSTRUCTION}",
                "t".repeat(61)
            ),
            rendered(KEY_ROUTINES_CARD_REFUSED_TITLE, &["60"]),
        ),
        (
            format!("days: sun\nhour: 18\ndo: {INSTRUCTION}\nask: maybe"),
            rendered(KEY_ROUTINES_CARD_REFUSED_UNREADABLE, &[]),
        ),
        (
            "ref: the legs one\nhour: 6".to_owned(),
            rendered(KEY_ROUTINES_CARD_REFUSED_UNREADABLE, &[]),
        ),
        (
            "ref: r4\nhour: 6".to_owned(),
            rendered(KEY_ROUTINES_CARD_REFUSED_UNREADABLE, &[]),
        ),
    ];
    for (body, refusal) in cases {
        let reply = say(&desk, Sent::by(&owner, PLAIN), &block(&body)).await;
        assert!(
            reply.content.starts_with(PROSE) && reply.content.contains(&refusal),
            "bug: the block {body:?} was not refused with {refusal:?}: {}",
            reply.content
        );
        assert!(
            reply.actions.is_empty(),
            "bug: a refused block still carries a card"
        );
        assert_eq!(
            drafts_waiting(&desk, &owner).await,
            0,
            "bug: a refused block {body:?} parked a draft"
        );
    }
}

/// On a channel the card's buttons are native buttons under its summary:
/// the summary goes out as the reply's words, and the egress turns the
/// untitled controls into a card that follows them. The desk binds no agent,
/// so the product's name heads the card; it never repeats the summary.
#[tokio::test]
async fn a_routine_card_reaches_telegram_as_buttons_under_its_summary() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let telegram = SurfaceProfile::resolve(&messaging_surface_request(
        ChannelType::Telegram,
        "en".to_owned(),
        None,
    ));

    let reply = say(
        &desk,
        Sent {
            channel: "telegram",
            profile: telegram.clone(),
            ..Sent::by(&owner, ASK)
        },
        &sunday_block(),
    )
    .await;

    let ServedTurn::Pipeline(envelope) = &reply.served else {
        panic!("bug: the model's reply was served as a command");
    };
    let rendered = render_reply(
        &telegram.render,
        &envelope.assistant,
        envelope.answered_by.as_deref(),
        &desk.res.mcp.messaging_strings_registry,
        "en",
    );
    assert_eq!(
        envelope.answered_by, None,
        "fixture precondition: the desk binds no agent, so none answers"
    );
    let cards: Vec<_> = rendered
        .attachments
        .iter()
        .filter_map(|content| match content {
            MessageContent::Card {
                title,
                body,
                actions,
            } => Some((title, body, actions)),
            _ => None,
        })
        .collect();
    assert_eq!(
        cards.len(),
        1,
        "bug: the reply reaches Telegram without its card"
    );
    let (title, body, actions) = cards[0];
    assert_eq!(
        (title.as_str(), body.as_str()),
        ("Dravr", ""),
        "bug: with no agent the card is headed by the product and carries no copy of the summary"
    );
    let token = reply.token();
    assert_eq!(
        actions
            .iter()
            .map(|action| (action.action_type.as_str(), action.value.as_str()))
            .collect::<Vec<_>>(),
        [
            ("postback", format!("rt:ok:{token}").as_str()),
            ("postback", format!("rt:no:{token}").as_str()),
        ],
        "bug: the card's two buttons do not reach Telegram as postbacks"
    );
    assert!(
        actions.iter().all(|action| action.value.len() <= 64),
        "bug: a button's postback does not fit Telegram's callback data"
    );
    let words = rendered.prose.join("\n");
    assert!(
        words.contains(KEY_ROUTINES_CARD_PENDING) && words.contains("18:00"),
        "bug: the card's summary does not reach Telegram as the reply's words: {words}"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: a card sent to a channel made a routine before any press"
    );
}

/// A surface that draws no buttons gets no card: nothing is parked, and the
/// reply says where a routine can be set up.
#[tokio::test]
async fn a_surface_without_buttons_is_told_where_to_confirm() {
    let desk = desk().await;
    teach_the_block(&desk);
    let owner = desk.owner.clone();
    existing(&desk, &owner, "Morning legs check", 7).await;
    let text_only = SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::A2a,
        locale: "en".to_owned(),
        transport: Some(A2A_TRANSPORT),
        prose_contract: None,
    });
    let calls = desk.model.calls_so_far();

    let reply = say(
        &desk,
        Sent {
            channel: "a2a",
            profile: text_only,
            ..Sent::by(&owner, ASK)
        },
        &sunday_block(),
    )
    .await;

    assert!(
        reply.content.starts_with(PROSE)
            && reply
                .content
                .contains(&format!("[{KEY_ROUTINES_CARD_NO_BUTTONS}]")),
        "bug: a surface that draws no buttons was not told where to set a routine up: {}",
        reply.content
    );
    assert!(
        !reply.content.contains(KEY_ROUTINES_CARD_PENDING)
            && !reply.content.contains("rt:ok:")
            && reply.actions.is_empty(),
        "bug: a card nobody can press was offered: {}",
        reply.content
    );
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        0,
        "bug: a draft was parked for a card nobody can press"
    );
    assert!(
        !sent_to_the_model(&desk, calls, ASK).contains("Routines for this turn:"),
        "bug: a surface that draws no buttons was told about routines it cannot confirm"
    );
}

/// The four offer events, each once, each carrying the cue of the card's
/// first draft.
#[tokio::test]
async fn each_offer_is_logged_once_with_its_cue() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let (events, _guard) = capture_notify();

    // A cued offer, redrafted, then declined.
    let first = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;
    let offered = only(&events, "routine.offered");
    assert_eq!(
        (
            offered.field("cue"),
            offered.field("offer"),
            offered.field("user_id"),
            offered.field("tenant_id"),
        ),
        (
            "keyword",
            "create",
            owner.user.to_string().as_str(),
            owner.tenant.to_string().as_str(),
        ),
        "bug: a card offered on a message that says something recurs is not logged as cued"
    );
    let second = say(&desk, Sent::by(&owner, ASK_BY_NAME), &block("hour: 6")).await;
    let edited = only(&events, "routine.edited");
    assert_eq!(
        (edited.field("cue"), edited.field("offer")),
        ("keyword", "create"),
        "bug: a redraft is not logged with the first draft's cue"
    );
    assert_eq!(
        named(&events, "routine.offered").len(),
        1,
        "bug: a redraft was logged as a second offer"
    );
    press(&desk, &owner, &first.confirm()).await;
    press(&desk, &owner, &second.not_now()).await;
    press(&desk, &owner, &second.not_now()).await;
    let declined = only(&events, "routine.declined");
    assert_eq!(
        (
            declined.field("cue"),
            declined.field("offer"),
            declined.field("how")
        ),
        ("keyword", "create", "not_now"),
        "bug: Not now is not logged once, as pressed, with the offer's cue"
    );
    assert!(
        named(&events, "routine.accepted").is_empty(),
        "bug: a dead card's Confirm or a declined card was logged as accepted"
    );

    // A requested routine, confirmed; then a change to it, confirmed.
    let asked = say(&desk, Sent::by(&owner, ASK_BY_NAME), &sunday_block()).await;
    press(&desk, &owner, &asked.confirm()).await;
    press(&desk, &owner, &asked.confirm()).await;
    let accepted = only(&events, "routine.accepted");
    assert_eq!(
        (
            accepted.field("cue"),
            accepted.field("offer"),
            accepted.field("kind"),
            accepted.field("user_id"),
        ),
        ("asked", "create", "custom", owner.user.to_string().as_str()),
        "bug: Confirm on a requested routine is not logged once, as asked for"
    );
    let change = say(&desk, Sent::by(&owner, PLAIN), &block("ref: r1\nhour: 6")).await;
    press(&desk, &owner, &change.confirm()).await;
    let offers: Vec<(String, String)> = named(&events, "routine.offered")
        .iter()
        .map(|event| {
            (
                event.field("cue").to_owned(),
                event.field("offer").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        offers,
        [
            ("keyword".to_owned(), "create".to_owned()),
            ("asked".to_owned(), "create".to_owned()),
            ("asked".to_owned(), "change".to_owned()),
        ],
        "bug: each card was not logged as offered once, with its cue and what it offers"
    );
    let accepted: Vec<String> = named(&events, "routine.accepted")
        .iter()
        .map(|event| event.field("offer").to_owned())
        .collect();
    assert_eq!(
        accepted,
        ["create", "change"],
        "bug: a confirmed change is not logged as an accepted change"
    );
    assert_eq!(
        only(&events, "routine.modified").field("field"),
        "hour",
        "bug: a confirmed change of hour is not reported as the setting that moved"
    );

    // A change that only makes the routine one that asks a question.
    let asks = say(&desk, Sent::by(&owner, PLAIN), &block("ref: r1\nask: yes")).await;
    press(&desk, &owner, &asks.confirm()).await;
    let fields: Vec<String> = named(&events, "routine.modified")
        .iter()
        .map(|event| event.field("field").to_owned())
        .collect();
    assert_eq!(
        fields,
        ["hour", "asks"],
        "bug: a confirmed change of the question flag is not reported as the setting that moved"
    );
    assert_eq!(
        named(&events, "routine.accepted").len(),
        3,
        "bug: the confirmed change of the question flag was not logged as accepted"
    );
    let after = routines(&desk, &owner).await;
    assert!(
        after[0].custom.as_ref().is_some_and(|custom| custom.asks),
        "bug: the confirmed change did not make the routine one that asks"
    );
}

/// A card nobody answered is logged as lapsed when its owner next writes,
/// once.
#[tokio::test]
async fn a_lapsed_card_is_logged_when_its_owner_next_writes() {
    let desk = desk().await;
    teach_the_block(&desk);
    let owner = desk.owner.clone();
    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;
    let_lapse(&desk, &reply.token()).await;
    let (events, _guard) = capture_notify();

    say(&desk, Sent::by(&owner, PLAIN), "Your week looked steady.").await;

    let declined = only(&events, "routine.declined");
    assert_eq!(
        (
            declined.field("cue"),
            declined.field("offer"),
            declined.field("how")
        ),
        ("keyword", "create", "lapsed"),
        "bug: a card that expired unanswered is not logged as lapsed"
    );

    say(&desk, Sent::by(&owner, PLAIN), "Your week looked steady.").await;
    assert_eq!(
        press(&desk, &owner, &reply.confirm()).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: a card already logged as lapsed still answers as waiting"
    );
    assert_eq!(
        named(&events, "routine.declined").len(),
        1,
        "bug: one lapsed card was logged more than once"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: a lapsed card made a routine"
    );
}

/// Parking a draft sweeps every elapsed row, whoever parked it. A card that
/// lapsed unanswered outlives that sweep until its lapse is logged, and is
/// storage like any other row a month later.
#[tokio::test]
async fn someone_elses_card_does_not_sweep_a_lapsed_one_before_it_is_logged() {
    let desk = desk().await;
    teach_the_block(&desk);
    let owner = desk.owner.clone();
    let stranger = person(&desk.res).await;
    let reply = say(&desk, Sent::by(&owner, ASK), &sunday_block()).await;
    let_lapse(&desk, &reply.token()).await;

    say(&desk, Sent::by(&stranger, ASK), &sunday_block()).await;

    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        1,
        "bug: another person's card swept a lapsed one before its lapse was logged"
    );
    let (events, _guard) = capture_notify();
    say(&desk, Sent::by(&owner, PLAIN), "Your week looked steady.").await;
    assert_eq!(
        only(&events, "routine.declined").field("how"),
        "lapsed",
        "bug: the lapsed card that outlived the sweep was not logged on its owner's next turn"
    );

    // A month past its expiry with nobody back to log it: swept.
    let old = say(&desk, Sent::by(&owner, ASK_BY_NAME), &sunday_block()).await;
    lapse_since(&desk, &old.token(), Elapsed::days(31)).await;
    say(&desk, Sent::by(&stranger, PLAIN), &block("hour: 6")).await;
    assert_eq!(
        drafts_waiting(&desk, &owner).await,
        0,
        "bug: a card that lapsed a month ago is kept for ever"
    );
}

/// What the owner asks for when a routine should follow each long ride.
const ASK_AFTER_RIDES: &str = "After each ride of ninety minutes or more, could you please tell                                me whether I fuelled enough for the duration of that ride?";
const FUELLING: &str = "Tell me whether I fuelled enough for this ride.";

/// The model's reply proposing the fuelling check.
fn fuelling_block() -> String {
    block(&format!(
        "title: Fuelling check\non: activity\nsport: ride\nmin: 90\ndo: {FUELLING}"
    ))
}

/// A routine that runs after an activity is confirmed with the same card: it
/// says after which activities, in place of days and an hour, and Confirm
/// makes a routine with no slot and no wake.
#[tokio::test]
async fn a_confirmed_event_card_creates_a_routine_with_no_wake() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let after_rides = rendered(KEY_ROUTINES_EVENT_CYCLING_MIN, &["90"]);

    let reply = say(&desk, Sent::by(&owner, ASK_AFTER_RIDES), &fuelling_block()).await;

    assert!(
        reply
            .content
            .contains(&rendered(KEY_ROUTINES_CARD_WHEN_EVENT, &[&after_rides])),
        "bug: the card does not say after which activities the routine runs: {}",
        reply.content
    );
    assert!(
        reply
            .content
            .contains(&format!("[{KEY_ROUTINES_CARD_EVENT_NOTE}]")),
        "bug: the card does not say it runs once per activity and stays quiet when its owner is busy"
    );
    assert!(
        !reply
            .content
            .contains(&format!("[{KEY_ROUTINES_CARD_WHEN}]")),
        "bug: a routine an activity fires is shown with days and an hour: {}",
        reply.content
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: an event routine existed before its card was confirmed"
    );

    let answer = press(&desk, &owner, &reply.confirm()).await;

    let made = routines(&desk, &owner).await;
    assert_eq!(made.len(), 1, "bug: Confirm made other than one routine");
    let routine = &made[0];
    assert_eq!(
        (
            routine.trigger,
            routine.next_slot,
            routine.next_fire,
            routine.state,
            routine
                .custom
                .as_ref()
                .map(|custom| custom.instruction.as_str()),
        ),
        (
            Some(RoutineTrigger::ActivityLanded(
                ActivityFilter::try_new(Some(SportFamily::Cycling), Some(90)).unwrap()
            )),
            None,
            None,
            RoutineState::Active,
            Some(FUELLING),
        ),
        "bug: the routine is not the one the card showed, or was given a slot"
    );
    assert!(
        desk.scheduler.queued().is_empty(),
        "bug: a wake was queued for a routine an activity fires: {:?}",
        desk.scheduler.queued()
    );
    assert_eq!(
        answer,
        rendered(
            KEY_ROUTINES_CARD_CONFIRMED_EVENT,
            &["Fuelling check", &after_rides]
        ),
        "bug: the answer does not name the routine and the activities it runs after"
    );
}

/// A routine keeps the trigger it was created with: a card may change an
/// event routine's sport or shortest activity, never give it an hour, and a
/// block that asks for both a schedule and an activity makes no card.
#[tokio::test]
async fn an_event_routine_is_edited_by_its_filter_and_never_given_a_schedule() {
    let desk = desk().await;
    teach_the_block(&desk);
    let owner = desk.owner.clone();
    let created = say(&desk, Sent::by(&owner, ASK_AFTER_RIDES), &fuelling_block()).await;
    press(&desk, &owner, &created.confirm()).await;
    let fuelling = routines(&desk, &owner).await.remove(0);
    let calls = desk.model.calls_so_far();
    let shorter = "Could you please make my fuelling check run after rides of an hour or                    more, instead of only after the ninety minute ones?";

    let reply = say(&desk, Sent::by(&owner, shorter), &block("ref: r1\nmin: 1h")).await;

    let told = sent_to_the_model(&desk, calls, shorter);
    assert!(
        told.contains("r1 · after each ride ≥ 90 min · on · \"Fuelling check\""),
        "bug: the model was not told when the event routine it may refer to runs: {told}"
    );
    let an_hour = rendered(KEY_ROUTINES_EVENT_CYCLING_MIN, &["60"]);
    assert!(
        reply
            .content
            .contains(&rendered(KEY_ROUTINES_CARD_WHEN_EVENT, &[&an_hour])),
        "bug: the change card does not show the new shortest activity on the same sport: {}",
        reply.content
    );
    let answer = press(&desk, &owner, &reply.confirm()).await;
    assert_eq!(
        answer,
        rendered(
            KEY_ROUTINES_CARD_CHANGED_EVENT,
            &["Fuelling check", &an_hour]
        ),
        "bug: a confirmed change to an event routine was not answered as changed"
    );
    let after = routines(&desk, &owner).await;
    assert_eq!(
        (
            after.len(),
            after[0].id,
            after[0].trigger,
            unreviewed(&after[0])
        ),
        (
            1,
            fuelling.id,
            Some(RoutineTrigger::ActivityLanded(
                ActivityFilter::try_new(Some(SportFamily::Cycling), Some(60)).unwrap()
            )),
            unreviewed(&fuelling)
        ),
        "bug: the change moved more than the shortest activity it was asked to"
    );

    for (body, key) in [
        ("ref: r1\nhour: 7", KEY_ROUTINES_CARD_REFUSED_MIXED),
        (
            "on: activity\ndays: sat\ndo: Tell me how the long ride went.",
            KEY_ROUTINES_CARD_REFUSED_MIXED,
        ),
        (
            "on: activity\nmin: 5\ndo: Tell me how that session went.",
            KEY_ROUTINES_CARD_REFUSED_EVENT,
        ),
        (
            "on: activity\nsport: golf\ndo: Tell me how that round went.",
            KEY_ROUTINES_CARD_REFUSED_EVENT,
        ),
    ] {
        let refused = say(&desk, Sent::by(&owner, shorter), &block(body)).await;
        assert!(
            refused.actions.is_empty(),
            "bug: a block no routine can be made from still earned a card: {body}"
        );
        assert!(
            refused.content.contains(&format!("[{key}]")),
            "bug: {body} was not refused with [{key}]: {}",
            refused.content
        );
    }
    assert_eq!(
        routines(&desk, &owner).await,
        after,
        "bug: a refused block changed the routine"
    );
    assert!(
        desk.scheduler.queued().is_empty(),
        "bug: an edit of an event routine queued a wake: {:?}",
        desk.scheduler.queued()
    );
}

// ── Routines a human coach builds about their athletes (carnet#1886) ────────

/// What the coach asks for about one athlete.
const ASK_ABOUT_ALEX: &str = "Every Monday morning, could you please summarise how the last seven \
                              days of training went for Alex and tell me what to raise with her?";
const ALEX_INSTRUCTION: &str = "Summarise the last seven days and tell me the one thing to raise.";

/// The desk's owner as a human coach: the group they coach.
struct Squad {
    group: Uuid,
}

/// Make the desk's owner the human coach of a group.
async fn squad(desk: &Desk) -> Squad {
    let repos = &desk.res.common.repos;
    let coach = &desk.owner;
    let agent = create_group_agent(repos, coach.user, coach.tenant)
        .await
        .unwrap();
    let group = create_coached_group(repos, coach.user, coach.tenant, &agent, "Squad", coach.user)
        .await
        .unwrap();
    Squad { group }
}

/// An athlete called `name` on the coach's roster, sharing with them or not.
async fn member(desk: &Desk, squad: &Squad, name: &str, shares: bool) -> Person {
    let repos = &desk.res.common.repos;
    let athlete = person(&desk.res).await;
    repos
        .users
        .update_display_name(athlete.user, name)
        .await
        .unwrap();
    add_group_member(repos, squad.group, athlete.user, athlete.tenant)
        .await
        .unwrap();
    if !shares {
        repos
            .groups
            .update_coach_sharing_consent(&squad.group.to_string(), athlete.user, false)
            .await
            .unwrap();
    }
    athlete
}

/// The coach, writing in their thread about `athlete`.
async fn thread_about(desk: &Desk, squad: &Squad, athlete: &Person, name: &str) -> Person {
    let repos = &desk.res.common.repos;
    let group = repos
        .groups
        .get_group(&squad.group.to_string(), desk.owner.tenant)
        .await
        .unwrap()
        .expect("test setup bug: the squad is gone");
    let opened = repos
        .chat
        .open_subject_conversation(&NewSubjectConversation {
            user_id: &desk.owner.user.to_string(),
            tenant_id: desk.owner.tenant,
            title: name,
            model: "mock-model",
            agent_id: &group.agent_id,
            subject: ConversationSubject {
                athlete_user_id: athlete.user,
                group_id: squad.group,
            },
        })
        .await
        .unwrap();
    Person {
        conversation: opened.conversation.id,
        ..desk.owner.clone()
    }
}

/// How many drafts about someone else `who` has waiting.
async fn coach_drafts_waiting(desk: &Desk, who: &Person) -> usize {
    desk.res
        .common
        .repos
        .agent_drafts
        .pending_actions_of(
            &who.user.to_string(),
            &who.tenant.to_string(),
            ROUTINE_COACH_DRAFT_ACTION,
        )
        .await
        .unwrap()
        .len()
}

/// The block for a Monday 07:00 routine about the athlete called `name`.
fn about_block(name: &str) -> String {
    block(&format!(
        "title: Weekly look\nscope: athlete\nathlete: {name}\ndays: mon\nhour: 7\n\
         do: {ALEX_INSTRUCTION}"
    ))
}

/// The summary of a card about the athlete the roster calls `name`.
fn athlete_summary(name: &str) -> String {
    [
        rendered(KEY_ROUTINES_CARD_HEADING_CREATE, &["Weekly look"]),
        rendered(
            KEY_ROUTINES_CARD_WHEN,
            &[&rendered(KEY_ROUTINES_DAYS_MON, &[]), "07:00", "UTC"],
        ),
        rendered(KEY_ROUTINES_CARD_WHO_ATHLETE, &[name]),
        rendered(KEY_ROUTINES_CARD_WHAT, &[ALEX_INSTRUCTION]),
        rendered(KEY_ROUTINES_CARD_WHERE_ATHLETE, &[name]),
        rendered(KEY_ROUTINES_CARD_READS_NOTE, &[]),
        rendered(KEY_ROUTINES_CARD_PENDING, &[]),
    ]
    .join("\n")
}

#[tokio::test]
async fn a_coach_names_an_athlete_and_the_card_says_who() {
    let desk = desk().await;
    let coach = desk.owner.clone();
    let squad = squad(&desk).await;
    let alex = member(&desk, &squad, "Alex Tremblay", true).await;

    // The coach said "Alex": the roster's own name is what the card prints.
    let reply = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &about_block("alex"),
    )
    .await;

    assert_eq!(
        reply.content,
        format!("{PROSE}\n\n{}", athlete_summary("Alex Tremblay")),
        "bug: the card does not say who it is about, where it posts and that it reads what \
         the athlete shares when it runs"
    );
    assert!(
        !reply.content.contains(&alex.user.to_string()),
        "bug: the card shows the athlete's id"
    );
    assert_eq!(
        (
            coach_drafts_waiting(&desk, &coach).await,
            drafts_waiting(&desk, &coach).await
        ),
        (1, 0),
        "bug: a draft about an athlete is not parked under its own name alone"
    );

    let answer = press(&desk, &coach, &reply.confirm()).await;

    assert!(
        answer.starts_with(&format!("[{KEY_ROUTINES_CARD_CONFIRMED}]")),
        "bug: Confirm on a card about an athlete was not answered as confirmed: {answer}"
    );
    let made = routines(&desk, &coach).await;
    assert_eq!(made.len(), 1, "bug: Confirm made other than one routine");
    assert_eq!(
        (made[0].scope, made[0].subject, made[0].tenant_id),
        (RoutineScope::Athlete, Some(alex.user), coach.tenant),
        "bug: the routine is not about the athlete the card named, in the coach's own tenant"
    );
    assert!(
        routines(&desk, &alex).await.is_empty(),
        "bug: a routine about an athlete was filed on the athlete"
    );
}

#[tokio::test]
async fn a_name_two_athletes_share_gets_a_question_not_a_card() {
    let desk = desk().await;
    let coach = desk.owner.clone();
    let squad = squad(&desk).await;
    member(&desk, &squad, "Alex Tremblay", true).await;
    member(&desk, &squad, "Alex Roy", true).await;

    let reply = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &about_block("Alex"),
    )
    .await;

    assert_eq!(
        reply.content,
        format!(
            "{PROSE}\n\n{}",
            rendered(
                KEY_ROUTINES_CARD_REFUSED_ATHLETE_AMBIGUOUS,
                &["Alex", "Alex Roy, Alex Tremblay"]
            )
        ),
        "bug: a name two athletes share was not answered by asking which one"
    );
    assert!(
        reply.actions.is_empty(),
        "bug: an ambiguous name earned a card"
    );
    assert_eq!(
        coach_drafts_waiting(&desk, &coach).await,
        0,
        "bug: an ambiguous name parked a draft"
    );
    // The whole name settles it.
    let settled = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &about_block("Alex Roy"),
    )
    .await;
    assert!(
        settled
            .content
            .contains(&rendered(KEY_ROUTINES_CARD_WHO_ATHLETE, &["Alex Roy"])),
        "bug: the whole name did not settle which athlete: {}",
        settled.content
    );
}

#[tokio::test]
async fn a_name_off_the_roster_gets_no_card() {
    let desk = desk().await;
    let coach = desk.owner.clone();
    let squad = squad(&desk).await;
    member(&desk, &squad, "Alex Tremblay", true).await;
    // Someone with an account who is on nobody's roster here.
    let stranger = person(&desk.res).await;
    desk.res
        .common
        .repos
        .users
        .update_display_name(stranger.user, "Zoe Stranger")
        .await
        .unwrap();
    desk.res
        .common
        .repos
        .users
        .update_display_name(coach.user, "Casey Coach")
        .await
        .unwrap();

    for (name, refusal) in [
        (
            "Zoe",
            rendered(KEY_ROUTINES_CARD_REFUSED_ATHLETE_UNKNOWN, &["Zoe"]),
        ),
        (
            "Casey",
            rendered(KEY_ROUTINES_CARD_REFUSED_ATHLETE_SELF, &[]),
        ),
    ] {
        let reply = say(&desk, Sent::by(&coach, ASK_ABOUT_ALEX), &about_block(name)).await;
        assert_eq!(
            reply.content,
            format!("{PROSE}\n\n{refusal}"),
            "bug: the name {name:?} was not refused in its own line"
        );
        assert!(reply.actions.is_empty(), "bug: {name:?} earned a card");
    }
    let unnamed = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &block(&format!(
            "scope: athlete\ndays: mon\nhour: 7\ndo: {ALEX_INSTRUCTION}"
        )),
    )
    .await;
    assert_eq!(
        unnamed.content,
        format!(
            "{PROSE}\n\n{}",
            rendered(KEY_ROUTINES_CARD_REFUSED_ATHLETE_MISSING, &[])
        ),
        "bug: a routine about an athlete that names none was not asked which one"
    );
    assert_eq!(
        coach_drafts_waiting(&desk, &coach).await,
        0,
        "bug: a refused name parked a draft"
    );
}

/// The card never shows a consent state: an athlete on the roster who does
/// not share earns the same card, word for word, as one who does.
#[tokio::test]
async fn a_card_about_an_athlete_who_does_not_share_is_still_offered() {
    let desk = desk().await;
    let coach = desk.owner.clone();
    let squad = squad(&desk).await;
    member(&desk, &squad, "Alex Tremblay", true).await;
    let ben = member(&desk, &squad, "Ben Stone", false).await;

    let shares = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &about_block("Alex"),
    )
    .await;
    press(&desk, &coach, &shares.not_now()).await;
    let does_not = say(&desk, Sent::by(&coach, ASK_ABOUT_ALEX), &about_block("Ben")).await;

    assert_eq!(
        does_not.content,
        shares.content.replace("Alex Tremblay", "Ben Stone"),
        "bug: the card of an athlete who does not share reads differently from one who does"
    );
    let answer = press(&desk, &coach, &does_not.confirm()).await;
    assert!(
        answer.starts_with(&format!("[{KEY_ROUTINES_CARD_CONFIRMED}]")),
        "bug: Confirm told the coach something of what the athlete shares: {answer}"
    );
    let made = routines(&desk, &coach).await;
    assert_eq!(
        made.iter()
            .map(|routine| routine.subject)
            .collect::<Vec<_>>(),
        [Some(ben.user)],
        "bug: a routine about an athlete who does not share was not created"
    );
}

#[tokio::test]
async fn a_card_drafted_in_an_athlete_thread_is_about_that_athlete_with_no_name() {
    let desk = desk().await;
    let squad = squad(&desk).await;
    let alex = member(&desk, &squad, "Alex Tremblay", true).await;
    let in_thread = thread_about(&desk, &squad, &alex, "Alex Tremblay").await;

    // No scope and no name: the thread says who.
    let reply = say(
        &desk,
        Sent::by(&in_thread, ASK_ABOUT_ALEX),
        &block(&format!(
            "title: Weekly look\ndays: mon\nhour: 7\ndo: {ALEX_INSTRUCTION}"
        )),
    )
    .await;

    assert_eq!(
        reply.content,
        format!("{PROSE}\n\n{}", athlete_summary("Alex Tremblay")),
        "bug: a card drafted in a thread about an athlete is not about that athlete. The turn \
         drew on them through the coach's own view, which must not drop the card"
    );
    press(&desk, &in_thread, &reply.confirm()).await;
    let made = routines(&desk, &desk.owner).await;
    assert_eq!(
        made.iter()
            .map(|routine| (routine.scope, routine.subject))
            .collect::<Vec<_>>(),
        [(RoutineScope::Athlete, Some(alex.user))],
        "bug: the confirmed routine is not about the thread's athlete"
    );
}

/// The card waiting in `coach`'s Home, the thread the server designated as
/// theirs: the coach writing there, the card's text, and its Confirm
/// button's postback.
async fn card_in_home(desk: &Desk, coach: &Person) -> (Person, String, String) {
    let repos = &desk.res.common.repos;
    let user = coach.user.to_string();
    let home = repos
        .chat
        .personal_conversation(&user, coach.tenant)
        .await
        .unwrap()
        .expect("bug: the coach has no Home after a card was posted there");
    let rows = repos
        .chat
        .get_messages(&home.id, &user, coach.tenant)
        .await
        .unwrap();
    let card = rows.last().expect("bug: Home holds no row");
    assert_eq!(
        (card.role.as_str(), card.finish_reason.as_deref()),
        ("assistant", Some(NOTICE_FINISH_REASON)),
        "bug: the card in Home is not a notice the platform wrote, kept out of later prompts"
    );
    let blocks: Vec<PersistedReplyBlock> = serde_json::from_str(
        card.content_blocks
            .as_deref()
            .expect("bug: the card in Home carries no buttons"),
    )
    .unwrap();
    let buttons: Vec<String> = blocks
        .into_iter()
        .filter_map(|block| match block {
            PersistedReplyBlock::Actions { actions, .. } => Some(actions),
            _ => None,
        })
        .flatten()
        .map(|action| action.value)
        .collect();
    assert_eq!(
        buttons.len(),
        2,
        "bug: the card in Home carries other than Confirm and Not now: {buttons:?}"
    );
    assert!(
        buttons[0].starts_with("rt:ok:") && buttons[1].starts_with("rt:no:"),
        "bug: the card in Home's buttons are not Confirm then Not now: {buttons:?}"
    );
    let at_home = Person {
        conversation: home.id,
        ..coach.clone()
    };
    (at_home, card.content.clone(), buttons[0].clone())
}

/// carnet#2048 (G8): in a thread about an athlete the coach no longer
/// reaches, a card about the coach is still posted in their Home, and one
/// about that athlete is dropped without a word, the live turn having said
/// why.
#[tokio::test]
async fn a_card_in_an_unreached_thread_about_the_coach_is_posted_in_home() {
    let desk = desk().await;
    let squad = squad(&desk).await;
    let alex = member(&desk, &squad, "Alex Tremblay", false).await;
    let in_thread = thread_about(&desk, &squad, &alex, "Alex Tremblay").await;

    let about_alex = say(
        &desk,
        Sent::by(&in_thread, ASK_ABOUT_ALEX),
        &about_block("Alex"),
    )
    .await;
    assert_eq!(
        about_alex.content, PROSE,
        "bug: a card about the athlete the coach no longer reaches was not dropped without a word"
    );
    assert!(
        about_alex.actions.is_empty(),
        "bug: a card about the unreached athlete was offered in the thread"
    );

    let about_me = block(&format!(
        "scope: me\ndays: mon\nhour: 7\ndo: {ALEX_INSTRUCTION}"
    ));
    let reply = say(&desk, Sent::by(&in_thread, ASK_ABOUT_ALEX), &about_me).await;
    assert_eq!(
        reply.content,
        format!(
            "{PROSE}\n\n{}",
            rendered(KEY_PRIVATELY_CARD_DRAFTED_IN_HOME, &[])
        ),
        "bug: a card about the coach drafted in an unreached thread does not say it is in Home"
    );
    let (home, card, _) = card_in_home(&desk, &in_thread).await;
    assert_ne!(
        home.conversation, in_thread.conversation,
        "bug: the coach's Home is their unreached thread"
    );
    assert!(
        card.contains(&rendered(KEY_ROUTINES_CARD_WHO_ME, &[])),
        "bug: the card in Home is not about the coach: {card}"
    );
}

/// carnet#2048: a card drafted in a coach's thread about one athlete and
/// about anyone else — another athlete, the roster, the coach — is parked
/// under the coach's Home and posted there with no model turn. The thread
/// hears where it is, and only a press in Home confirms it.
#[tokio::test]
async fn a_card_in_an_athlete_thread_about_someone_else_is_posted_in_home() {
    let desk = desk().await;
    let squad = squad(&desk).await;
    let alex = member(&desk, &squad, "Alex Tremblay", true).await;
    let ben = member(&desk, &squad, "Ben Stone", true).await;
    let in_thread = thread_about(&desk, &squad, &alex, "Alex Tremblay").await;
    let drafted_in_home = rendered(KEY_PRIVATELY_CARD_DRAFTED_IN_HOME, &[]);

    let cases = [
        (
            about_block("Ben"),
            athlete_summary("Ben Stone"),
            (RoutineScope::Athlete, Some(ben.user)),
        ),
        (
            block(&format!(
                "scope: roster\ndays: mon\nhour: 7\ndo: {ALEX_INSTRUCTION}"
            )),
            rendered(KEY_ROUTINES_CARD_WHO_ROSTER, &["40"]),
            (RoutineScope::Roster, None),
        ),
        (
            block(&format!(
                "scope: me\ndays: mon\nhour: 7\ndo: {ALEX_INSTRUCTION}"
            )),
            rendered(KEY_ROUTINES_CARD_WHO_ME, &[]),
            (RoutineScope::Me, None),
        ),
    ];
    for (position, (reply_block, says, about)) in cases.into_iter().enumerate() {
        let reply = say(&desk, Sent::by(&in_thread, ASK_ABOUT_ALEX), &reply_block).await;
        assert_eq!(
            reply.content,
            format!("{PROSE}\n\n{drafted_in_home}"),
            "bug: {reply_block:?} drafted in a thread about Alex does not say it is in Home"
        );
        assert!(
            reply.actions.is_empty(),
            "bug: {reply_block:?} put a card in the thread"
        );

        let (home, card, confirm) = card_in_home(&desk, &in_thread).await;
        assert_ne!(
            home.conversation, in_thread.conversation,
            "bug: the coach's Home is their thread about Alex"
        );
        assert!(
            card.contains(&says),
            "bug: the card in Home does not say whom it is about ({says}): {card}"
        );
        if position == 0 {
            // No model turn ran in Home: the card is the only row there.
            let rows = desk
                .res
                .common
                .repos
                .chat
                .get_messages(&home.conversation, &home.user.to_string(), home.tenant)
                .await
                .unwrap();
            assert_eq!(
                rows.iter().map(|row| row.role.as_str()).collect::<Vec<_>>(),
                ["assistant"],
                "bug: posting the card in Home ran a turn there"
            );
        }

        // The draft is Home's: the thread it was asked in confirms nothing.
        let elsewhere = press(&desk, &in_thread, &confirm).await;
        assert_eq!(
            elsewhere,
            rendered(KEY_ROUTINES_CARD_ELSEWHERE, &[]),
            "bug: the card posted in Home was confirmed from the thread"
        );
        let answer = press(&desk, &home, &confirm).await;
        assert!(
            answer.starts_with(&format!("[{KEY_ROUTINES_CARD_CONFIRMED}]")),
            "bug: Confirm on the card in Home was not answered as confirmed: {answer}"
        );
        let made = routines(&desk, &desk.owner).await;
        assert_eq!(
            made.len(),
            position + 1,
            "bug: a card confirmed in Home made other than one routine"
        );
        assert!(
            made.iter()
                .any(|routine| (routine.scope, routine.subject) == about),
            "bug: no routine confirmed in Home is about whom its card said ({about:?})"
        );
    }
    // Naming the thread's own athlete is not naming someone else.
    let named = say(
        &desk,
        Sent::by(&in_thread, ASK_ABOUT_ALEX),
        &about_block("Alex"),
    )
    .await;
    assert_eq!(
        named.card().len(),
        2,
        "bug: the thread's own athlete, named, earned no card"
    );
}

#[tokio::test]
async fn someone_who_coaches_nobody_gets_no_card_about_others() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let refusal = rendered(KEY_ROUTINES_CARD_REFUSED_SCOPE, &[]);

    for body in [
        format!("scope: roster\ndays: mon\nhour: 7\ndo: {ALEX_INSTRUCTION}"),
        format!("scope: athlete\nathlete: Alex\ndays: mon\nhour: 7\ndo: {ALEX_INSTRUCTION}"),
        format!("athlete: Alex\ndays: mon\nhour: 7\ndo: {ALEX_INSTRUCTION}"),
    ] {
        let reply = say(&desk, Sent::by(&owner, ASK_ABOUT_ALEX), &block(&body)).await;
        assert_eq!(
            reply.content,
            format!("{PROSE}\n\n{refusal}"),
            "bug: {body:?} from someone who coaches nobody was not refused"
        );
        assert!(reply.actions.is_empty(), "bug: {body:?} earned a card");
    }
    // A coach whose access was withdrawn reads nobody either.
    let squad = squad(&desk).await;
    member(&desk, &squad, "Alex Tremblay", true).await;
    desk.res
        .common
        .repos
        .users
        .set_manages_roster(owner.user, false)
        .await
        .unwrap();
    let reply = say(
        &desk,
        Sent::by(&owner, ASK_ABOUT_ALEX),
        &about_block("Alex"),
    )
    .await;
    assert_eq!(
        reply.content,
        format!("{PROSE}\n\n{refusal}"),
        "bug: a coach whose access is off was offered a card about an athlete"
    );
}

/// A roster card, the one thing a routine about athletes cannot be, and a
/// roster card an activity fires.
#[tokio::test]
async fn a_roster_card_says_how_many_it_reads_one_that_asks_is_refused_and_one_follows_an_activity()
{
    let desk = desk().await;
    let coach = desk.owner.clone();
    let squad = squad(&desk).await;
    member(&desk, &squad, "Alex Tremblay", true).await;

    let asks = format!("scope: roster\ndays: mon\nhour: 7\nask: yes\ndo: {ALEX_INSTRUCTION}");
    let reply = say(&desk, Sent::by(&coach, ASK_ABOUT_ALEX), &block(&asks)).await;
    assert_eq!(
        reply.content,
        format!(
            "{PROSE}\n\n{}",
            rendered(KEY_ROUTINES_CARD_REFUSED_COACH_ASK, &[])
        ),
        "bug: a roster routine that asks a question was not refused in its own line"
    );
    let event = format!("scope: tous\non: activity\nsport: ride\ndo: {ALEX_INSTRUCTION}");
    let reply = say(&desk, Sent::by(&coach, ASK_ABOUT_ALEX), &block(&event)).await;
    let after = rendered(KEY_ROUTINES_EVENT_CYCLING_ATHLETE, &[]);
    for line in [
        rendered(KEY_ROUTINES_CARD_WHEN_EVENT, &[&after]),
        rendered(KEY_ROUTINES_CARD_WHO_ROSTER_EVENT, &[]),
        rendered(KEY_ROUTINES_CARD_WHERE_ROSTER_EVENT, &[]),
        rendered(KEY_ROUTINES_CARD_READS_NOTE, &[]),
        rendered(KEY_ROUTINES_CARD_EVENT_NOTE_ROSTER, &[]),
    ] {
        assert!(
            reply.content.contains(&line),
            "bug: a roster card an activity fires does not carry {line}: {}",
            reply.content
        );
    }
    assert!(
        !reply
            .content
            .contains(&rendered(KEY_ROUTINES_EVENT_CYCLING, &[])),
        "bug: a roster card says the activity is its owner's own: {}",
        reply.content
    );
    let reply = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &block(&format!(
            "title: Friday roster\nscope: roster\ndays: fri\nhour: 16\ndo: {ALEX_INSTRUCTION}"
        )),
    )
    .await;
    assert!(
        reply
            .content
            .contains(&rendered(KEY_ROUTINES_CARD_WHO_ROSTER, &["40"]))
            && reply
                .content
                .contains(&rendered(KEY_ROUTINES_CARD_WHERE, &[]))
            && reply
                .content
                .contains(&rendered(KEY_ROUTINES_CARD_READS_NOTE, &[])),
        "bug: a roster card does not say how many athletes it reads, where it posts, and that \
         it reads what each shares then: {}",
        reply.content
    );
    press(&desk, &coach, &reply.confirm()).await;
    let made = routines(&desk, &coach).await;
    assert_eq!(
        made.iter()
            .map(|routine| (routine.scope, routine.subject))
            .collect::<Vec<_>>(),
        [(RoutineScope::Roster, None)],
        "bug: the confirmed routine is not about the roster"
    );

    // A routine keeps whom it is about: an edit that names someone is refused.
    let edit = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &block("ref: r1\nscope: athlete\nathlete: Alex"),
    )
    .await;
    assert_eq!(
        edit.content,
        format!(
            "{PROSE}\n\n{}",
            rendered(KEY_ROUTINES_CARD_REFUSED_SCOPE_FIXED, &[])
        ),
        "bug: an edit that would change whom a routine is about was not refused"
    );
    // An edit that says nothing of it keeps the roster, and says so on its card.
    let moved = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &block("ref: r1\nhour: 17"),
    )
    .await;
    assert!(
        moved
            .content
            .contains(&rendered(KEY_ROUTINES_CARD_WHO_ROSTER, &["40"])),
        "bug: an edit of a roster routine lost whom it is about: {}",
        moved.content
    );
}

/// A reads `member` as `through` says, the way a topic's replayed history
/// carries a read into a turn.
async fn having_drawn_on(read: CarriedRead) -> Provenance {
    let provenance = Provenance::new();
    ai_scope::tracking(provenance.clone(), async {
        ai_scope::note_member_read(read);
    })
    .await;
    provenance
}

/// Phil's ruling of 2026-11-29 on carnet#1511 call 12: a card is kept when
/// every member the turn drew on was read through the coach's own view of
/// them, for a routine about athletes and for one about the coach. A read
/// through a room's view still drops it, without a word.
#[tokio::test]
async fn a_coach_card_survives_a_roster_read_earlier_in_the_turn() {
    let desk = desk().await;
    let coach = desk.owner.clone();
    let squad = squad(&desk).await;
    let alex = member(&desk, &squad, "Alex Tremblay", true).await;
    let as_coach = || CarriedRead::coach(alex.user, squad.group, coach.user).beyond_activities();

    // The coach's morning brief sits in the topic: a routine about the coach.
    let own = say(
        &desk,
        Sent {
            drawn: Some(having_drawn_on(as_coach()).await),
            ..Sent::by(&coach, ASK)
        },
        &sunday_block(),
    )
    .await;
    assert_eq!(
        own.card().len(),
        2,
        "bug: a coach's card for a routine about themselves vanished because the topic holds \
         an athlete read through their own coach view"
    );
    press(&desk, &coach, &own.not_now()).await;

    // And a routine about the athlete.
    let about = say(
        &desk,
        Sent {
            drawn: Some(having_drawn_on(as_coach()).await),
            ..Sent::by(&coach, ASK_ABOUT_ALEX)
        },
        &about_block("Alex"),
    )
    .await;
    assert_eq!(
        about.card().len(),
        2,
        "bug: a card about an athlete vanished after a coach read"
    );
    press(&desk, &coach, &about.not_now()).await;

    // A member read through a room's view is nobody's coach view.
    let peer = say(
        &desk,
        Sent {
            drawn: Some(having_drawn_on(CarriedRead::peer(alex.user, Some(squad.group))).await),
            ..Sent::by(&coach, ASK)
        },
        &sunday_block(),
    )
    .await;
    assert_eq!(
        peer.content, PROSE,
        "bug: a card was offered on a turn that drew on a member through a room's view"
    );
    assert!(peer.actions.is_empty(), "bug: a room read kept the card");
}

#[tokio::test]
async fn confirm_after_the_athlete_left_creates_nothing() {
    let desk = desk().await;
    let coach = desk.owner.clone();
    let squad = squad(&desk).await;
    let alex = member(&desk, &squad, "Alex Tremblay", true).await;
    let reply = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &about_block("Alex"),
    )
    .await;

    desk.res
        .common
        .repos
        .groups
        .remove_member(&squad.group.to_string(), alex.user)
        .await
        .unwrap();
    let answer = press(&desk, &coach, &reply.confirm()).await;

    assert_eq!(
        answer,
        rendered(KEY_ROUTINES_CARD_ATHLETE_GONE, &[]),
        "bug: Confirm for an athlete who left the roster was not answered as gone"
    );
    assert!(
        routines(&desk, &coach).await.is_empty(),
        "bug: a routine was created about an athlete who left the roster"
    );
    assert!(
        desk.scheduler.queued().is_empty(),
        "bug: a wake was queued for a routine that was not created"
    );
}

/// The rollback guard: a binary from before coach routines reads back only
/// drafts parked under `routine.draft`, and would confirm one as a routine
/// about its owner. A coach's draft is not there for it to read.
#[tokio::test]
async fn an_older_reader_does_not_see_a_coach_draft() {
    let desk = desk().await;
    let coach = desk.owner.clone();
    let squad = squad(&desk).await;
    member(&desk, &squad, "Alex Tremblay", true).await;

    let reply = say(
        &desk,
        Sent::by(&coach, ASK_ABOUT_ALEX),
        &about_block("Alex"),
    )
    .await;

    let token = reply.token();
    let parked = desk
        .res
        .common
        .repos
        .agent_drafts
        .pending_action(&token, &coach.user.to_string(), &coach.tenant.to_string())
        .await
        .unwrap()
        .expect("bug: the card's draft was not parked");
    assert_eq!(
        parked.tool_name, ROUTINE_COACH_DRAFT_ACTION,
        "bug: a draft about an athlete is parked under the name an older binary reads back"
    );
    assert_eq!(
        drafts_waiting(&desk, &coach).await,
        0,
        "bug: a reader of `routine.draft` alone finds a draft about an athlete"
    );
    assert_eq!(
        parked.arguments["scope"], "athlete",
        "bug: the parked draft does not say whom it is about"
    );
}

/// The rollback note of change offers (carnet#1793): a reader that does not
/// know the name a card was parked under answers its Confirm and Not now as
/// already answered, and spends nothing. That is what a binary from before
/// change offers does with a change card still on screen. Its third button,
/// `rt:rm`, is no postback that binary knows, so it reaches it as typed text.
#[tokio::test]
async fn an_older_reader_answers_a_change_card_as_already_answered() {
    let desk = desk().await;
    let owner = desk.owner.clone();
    let token = Uuid::new_v4().simple().to_string();
    let parked = PendingAgentDraft {
        id: token.clone(),
        tenant_id: owner.tenant.to_string(),
        user_id: owner.user.to_string(),
        tool_name: "routine.card_from_a_newer_binary".to_owned(),
        arguments: json!({ "routine_id": Uuid::new_v4(), "title": "Legs check" }),
        deny_reason: "awaiting_confirmation".to_owned(),
    };
    let drafts = &desk.res.common.repos.agent_drafts;
    drafts
        .create_pending_action(&parked, Timestamp::now() + Elapsed::days(7))
        .await
        .unwrap();

    for choice in ["ok", "no", "rm"] {
        assert_eq!(
            press(&desk, &owner, &format!("rt:{choice}:{token}")).await,
            rendered(KEY_ROUTINES_CARD_GONE, &[]),
            "bug: a card of a kind this reader does not know was not answered as already answered"
        );
    }
    let still = drafts
        .pending_action(&token, &owner.user.to_string(), &owner.tenant.to_string())
        .await
        .unwrap();
    assert!(
        still.is_some(),
        "bug: a press on a card this reader does not know spent it"
    );
    assert!(
        routines(&desk, &owner).await.is_empty(),
        "bug: a card this reader does not know made a routine"
    );
}

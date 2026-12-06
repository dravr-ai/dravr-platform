// ABOUTME: The plan-push target is resolved from the athlete's connections, not hardcoded (carnet#721)
// ABOUTME: Mock calendar providers are pushed to and reconciled through the real tools without touching the reconciler

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::common::offline_provider_registry;

use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp, Weekday};
use pierre_core::ai_policy::SourceClass;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::periodization::PhaseKind;
use pierre_core::models::{
    Activity, Athlete, CalendarEventRef, ConnectionType, PlannedSession, PrescribedWorkout,
    TenantId, UserOAuthToken,
};
use pierre_core::pagination::{CursorPage, PaginationParams};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::training_plans::PlanAuthor;
use pierre_database::repositories::{PlanOutlineInput, PlanWeekInput, SavePlanBundleParams};
use pierre_memory::training_plans::{GoalRace, PlanPhase, PlannedDay, RacePriority};
use pierre_providers::ai_scope::{self, Provenance};
use pierre_providers::core::{
    ActivityQueryParams, FitnessProvider, OAuth2Credentials, ProviderConfig,
};
use pierre_providers::registry::ProviderRegistry;
use pierre_providers::spi::{
    OAuthEndpoints, OAuthParams, OAuthRefresh, ProviderBundle, ProviderCapabilities,
    ProviderDescriptor,
};
use pierre_services::plan_calendar_push::{
    resolve_calendar_target, CalendarCandidates, CalendarResolution,
};
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalResponse, UniversalToolExecutor};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::{create_test_server_resources, create_test_user};

const MOCK_A: &str = "mock_calendar_a";
const MOCK_B: &str = "mock_calendar_b";
const READ_ONLY: &str = "mock_read_only";
/// A calendar that stores a derived key for each entry, as Wahoo does, and
/// holds no week notes.
const OPAQUE: &str = "mock_opaque_keys";

/// The key `OPAQUE` stores for Dravr's key: deterministic and one-way.
fn opaque_key(external_id: &str) -> String {
    let mut hasher = DefaultHasher::new();
    external_id.hash(&mut hasher);
    format!("opaque-{:016x}", hasher.finish())
}

/// What a mock calendar holds: provider, event id, the session written.
static CALENDARS: Mutex<Vec<(String, String, PlannedSession)>> = Mutex::new(Vec::new());

fn events_of(provider: &str, user_id: Uuid) -> Vec<(String, PlannedSession)> {
    CALENDARS
        .lock()
        .unwrap()
        .iter()
        .filter(|(name, _, session)| {
            name == provider && session.external_id.contains(&user_id.to_string())
        })
        .map(|(_, id, session)| (id.clone(), session.clone()))
        .collect()
}

struct MockDescriptor {
    name: &'static str,
    capabilities: ProviderCapabilities,
}

impl ProviderDescriptor for MockDescriptor {
    fn name(&self) -> &'static str {
        self.name
    }
    fn display_name(&self) -> &'static str {
        self.name
    }
    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities
    }
    fn oauth_endpoints(&self) -> Option<OAuthEndpoints> {
        None
    }
    fn oauth_params(&self) -> Option<OAuthParams> {
        None
    }
    fn oauth_refresh(&self) -> Option<OAuthRefresh> {
        None
    }
    fn api_base_url(&self) -> &'static str {
        "http://localhost/mock"
    }
    fn default_scopes(&self) -> &'static [&'static str] {
        &[]
    }
    /// The mock calendars serve every transport; an undeclared descriptor
    /// would stay first-party.
    fn transport_policy(&self) -> TransportPolicy {
        TransportPolicy::AnyTransport
    }
}

/// A second calendar provider: the four calendar methods and nothing else.
struct MockCalendar {
    name: &'static str,
    config: ProviderConfig,
}

#[async_trait]
impl FitnessProvider for MockCalendar {
    fn name(&self) -> &'static str {
        self.name
    }
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
    fn calendar_key(&self, external_id: &str) -> String {
        if self.name == OPAQUE {
            opaque_key(external_id)
        } else {
            external_id.to_owned()
        }
    }
    async fn set_credentials(&self, _credentials: OAuth2Credentials) -> AppResult<()> {
        Ok(())
    }
    async fn is_authenticated(&self) -> bool {
        true
    }
    async fn refresh_token_if_needed(&self) -> AppResult<()> {
        Ok(())
    }
    async fn get_athlete(&self) -> AppResult<Athlete> {
        Err(AppError::internal("not read by this test"))
    }
    async fn get_activities_with_params(
        &self,
        _params: &ActivityQueryParams,
    ) -> AppResult<Vec<Activity>> {
        Ok(Vec::new())
    }
    async fn get_activities_cursor(
        &self,
        _params: &PaginationParams,
    ) -> AppResult<CursorPage<Activity>> {
        Ok(CursorPage::new(Vec::new(), None, None, false))
    }
    async fn get_activity(&self, id: &str) -> AppResult<Activity> {
        Err(AppError::not_found(id.to_owned()))
    }
    async fn list_calendar_events(
        &self,
        from: CivilDate,
        to: CivilDate,
    ) -> AppResult<Vec<CalendarEventRef>> {
        Ok(CALENDARS
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _, s)| name == self.name && s.date >= from && s.date <= to)
            .map(|(_, id, s)| CalendarEventRef {
                provider_event_id: id.clone(),
                external_id: Some(self.calendar_key(&s.external_id)),
                date: s.date,
                updated_at: None,
            })
            .collect())
    }

    async fn push_planned_session(&self, session: &PlannedSession) -> AppResult<String> {
        let id = format!("{}-{}", self.name, Uuid::new_v4());
        CALENDARS
            .lock()
            .unwrap()
            .push((self.name.to_owned(), id.clone(), session.clone()));
        Ok(id)
    }

    async fn update_planned_session(
        &self,
        provider_event_id: &str,
        session: &PlannedSession,
    ) -> AppResult<()> {
        let mut calendars = CALENDARS.lock().unwrap();
        let entry = calendars
            .iter_mut()
            .find(|(name, id, _)| name == self.name && id == provider_event_id)
            .ok_or_else(|| AppError::not_found(provider_event_id.to_owned()))?;
        entry.2 = session.clone();
        Ok(())
    }

    async fn delete_planned_sessions(&self, provider_event_ids: &[String]) -> AppResult<u64> {
        let mut calendars = CALENDARS.lock().unwrap();
        let before = calendars.len();
        calendars.retain(|(name, id, _)| !(name == self.name && provider_event_ids.contains(id)));
        Ok((before - calendars.len()) as u64)
    }
}

fn mock_factory(config: ProviderConfig) -> Box<dyn FitnessProvider> {
    let name = match config.name.as_str() {
        MOCK_A => MOCK_A,
        MOCK_B => MOCK_B,
        OPAQUE => OPAQUE,
        _ => READ_ONLY,
    };
    Box::new(MockCalendar { name, config })
}

struct Fixture {
    executor: Arc<UniversalToolExecutor>,
    user_id: Uuid,
    tenant: TenantId,
}

/// An athlete connected to `connected`, on a server whose registry knows two
/// calendar-writing mocks and one read-only one beside the built-ins.
async fn fixture(connected: &[&str]) -> Result<Fixture> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = create_test_server_resources().await?;
    let mut registry = offline_provider_registry();
    let calendar = ProviderCapabilities::ACTIVITIES.union(ProviderCapabilities::CALENDAR_WRITE);
    for (name, capabilities) in [
        (
            MOCK_A,
            calendar.union(ProviderCapabilities::CALENDAR_WEEK_NOTES),
        ),
        (
            MOCK_B,
            calendar.union(ProviderCapabilities::CALENDAR_WEEK_NOTES),
        ),
        (OPAQUE, calendar),
        (
            READ_ONLY,
            ProviderCapabilities::ACTIVITIES.union(ProviderCapabilities::PLANNED_WORKOUTS),
        ),
    ] {
        registry.register_provider_bundle(ProviderBundle::new(
            Box::new(MockDescriptor { name, capabilities }),
            mock_factory,
        ));
    }
    let mut context = (*resources).clone();
    context.fitness.provider_registry = Arc::new(registry);
    let executor = Arc::new(
        UniversalToolExecutor::new(Arc::new(context)).with_scopes(OAuthScope::self_grant()),
    );
    let resources = &executor.resources;

    let (user_id, user) = create_test_user(resources.database()).await?;
    let repos = resources.repos();
    let tenant = repos
        .tenants
        .list_for_user(user.id)
        .await?
        .first()
        .expect("user has a tenant")
        .id;
    for provider in connected {
        repos
            .oauth_tokens
            .upsert_token(&UserOAuthToken::new(
                user_id,
                tenant.to_string(),
                (*provider).to_owned(),
                "access".to_owned(),
                Some("refresh".to_owned()),
                Some(Timestamp::now() + Elapsed::hours(6)),
                None,
            ))
            .await?;
        repos
            .provider_connections
            .register_connection(user_id, tenant, provider, &ConnectionType::OAuth, None)
            .await?;
    }
    Ok(Fixture {
        executor,
        user_id,
        tenant,
    })
}

impl Fixture {
    async fn execute(&self, tool_name: &str, params: Value) -> Result<UniversalResponse> {
        Ok(self
            .executor
            .execute_tool(UniversalRequest {
                tool_name: tool_name.to_owned(),
                parameters: params,
                user_id: self.user_id.to_string(),
                protocol: "test".to_owned(),
                tenant_id: Some(self.tenant.to_string()),
            })
            .await?)
    }

    async fn ok(&self, tool_name: &str, params: Value) -> Result<Value> {
        let resp = self.execute(tool_name, params).await?;
        assert!(resp.success, "{tool_name} must succeed: {:?}", resp.error);
        Ok(resp.result.expect("result payload"))
    }

    /// The structured body of a call refused in-band (`reason`, `error` and
    /// whatever the refusal carries).
    async fn refusal_body(&self, tool_name: &str, params: Value) -> Value {
        let resp = self
            .execute(tool_name, params)
            .await
            .expect("the call reaches the tool");
        assert!(!resp.success, "{tool_name} must be refused");
        resp.result.expect("an in-band refusal carries its body")
    }

    /// The refusal text of a call that must fail.
    async fn refused(&self, tool_name: &str, params: Value) -> String {
        match self.execute(tool_name, params).await {
            Ok(resp) => {
                assert!(!resp.success, "{tool_name} must be refused");
                format!("{:?}", resp.error)
            }
            Err(err) => format!("{err:?}"),
        }
    }

    async fn live(&self, provider: &str) -> Vec<PrescribedWorkout> {
        self.executor
            .resources
            .repos()
            .prescribed_workouts
            .list_live_calendar_events(self.tenant, self.user_id, provider, None)
            .await
            .expect("list live")
    }

    async fn save_plan(&self) {
        self.save_plan_with_focus("").await;
    }

    /// The two-session plan, with `focus` as its week's focus (a week note on
    /// a calendar that holds them).
    async fn save_plan_with_focus(&self, focus: &str) {
        let monday = {
            let mut day = Timestamp::now().utc_date() + Elapsed::days(7);
            while day.weekday() != Weekday::Mon {
                day += Elapsed::days(1);
            }
            day
        };
        let iso = |offset: i64| (monday + Elapsed::days(offset)).to_string();
        let day = |offset: i64, sport: &str, workout: &str| PlannedDay {
            date: iso(offset),
            sport: sport.to_owned(),
            workout: workout.to_owned(),
            title: None,
            duration_min: (sport != "rest").then_some(60),
            intensity: String::new(),
            steps: Vec::new(),
            fueling: None,
            template_slug: None,
            template_params: None,
            template_source: None,
            template_preset: None,
            envelope: None,
            coach_original: None,
            coach_added: false,
            coach_call: None,
        };
        let days = vec![
            day(0, "run", "Easy run"),
            day(1, "rest", ""),
            day(2, "bike", "Endurance ride"),
        ];
        let goal = GoalRace {
            name: "Fall race".to_owned(),
            date: iso(70),
            discipline: "gravel".to_owned(),
            priority: RacePriority::A,
        };
        let phases = vec![PlanPhase {
            kind: PhaseKind::Base,
            start: iso(0),
            weeks: 10,
            intent: "rebuild volume".to_owned(),
            target_hours: None,
            purpose: String::new(),
            volume_share_of_peak: None,
            tid_target: None,
            hard_sessions_max: None,
            session_mix: BTreeMap::new(),
            flavour_override: None,
            loading_pattern: None,
            skeleton_id: None,
        }];
        let week_start = iso(0);
        self.executor
            .resources
            .repos()
            .training_plans
            .save_plan_bundle(&SavePlanBundleParams {
                tenant_id: &self.tenant.to_string(),
                user_id: &self.user_id.to_string(),
                author: PlanAuthor::none(),
                goal_fact_id: None,
                replace_season: false,
                outline: Some(PlanOutlineInput {
                    goal_race: Some(&goal),
                    races: Some(&[]),
                    strategy: "steady base",
                    phases: &phases,
                    source_conversation_id: None,
                    flavour: None,
                    season_start: None,
                    season_end: None,
                }),
                weeks: &[PlanWeekInput {
                    week_start: &week_start,
                    focus,
                    days: &days,
                    adjustment_reason: "",
                    phase_index: None,
                }],
                transport_policy: TransportPolicy::AnyTransport,
            })
            .await
            .expect("save plan bundle");
    }
}

fn session() -> Value {
    json!({
        "name": "Easy spin",
        "sport": "run",
        "intensity_distribution": "polarized",
        "structure": [{ "label": "Steady", "duration_seconds": 1800, "target_zone": "Z2" }],
    })
}

fn prescription_date() -> String {
    (Timestamp::now().utc_date() + Elapsed::days(10)).to_string()
}

#[tokio::test]
async fn a_second_calendar_provider_is_pushed_to_and_reconciled_without_touching_the_reconciler(
) -> Result<()> {
    let fx = fixture(&[MOCK_B]).await?;
    fx.save_plan().await;

    let first = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(first["provider"], MOCK_B, "{first}");
    assert_eq!(first["created"].as_u64(), Some(2), "the two training days");
    assert_eq!(events_of(MOCK_B, fx.user_id).len(), 2);
    assert_eq!(
        fx.live(MOCK_B).await.len(),
        2,
        "ledger rows are per provider"
    );
    assert!(fx.live(MOCK_A).await.is_empty());

    let again = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(again["created"].as_u64(), Some(0), "{again}");
    assert_eq!(again["unchanged"].as_u64(), Some(2), "{again}");
    assert_eq!(events_of(MOCK_B, fx.user_id).len(), 2, "nothing duplicated");

    let plan = fx.ok("get_training_plan", json!({})).await?;
    assert_eq!(plan["calendar"]["provider"], MOCK_B, "{plan}");
    assert_eq!(
        plan["calendar"]["entries"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(plan["calendar"]["stale"].as_bool(), Some(false));
    Ok(())
}

/// The `provider` values a `choose_calendar` refusal offers.
fn offered(body: &Value) -> Vec<String> {
    assert_eq!(body["reason"], "choose_calendar", "{body}");
    body["calendars"]
        .as_array()
        .expect("calendars offered")
        .iter()
        .map(|calendar| calendar["provider"].as_str().expect("provider").to_owned())
        .collect()
}

/// carnet#1393: with several calendars and none chosen, a push asks which
/// instead of guessing; a named push writes and keeps later unnamed ones
/// where its entries are; a recorded choice then wins over that ledger and
/// is read back by `get_connection_status`.
#[tokio::test]
async fn several_calendars_ask_which_and_the_athletes_choice_is_kept() -> Result<()> {
    let fx = fixture(&[MOCK_B, MOCK_A]).await?;
    fx.save_plan().await;

    let asked = fx.refusal_body("push_training_plan", json!({})).await;
    assert_eq!(offered(&asked), [MOCK_A, MOCK_B], "{asked}");
    let ask = asked["error"].as_str().expect("message");
    assert!(ask.contains("set_preferred_calendar"), "{ask}");
    assert!(
        fx.live(MOCK_A).await.is_empty() && fx.live(MOCK_B).await.is_empty(),
        "an ask writes nothing"
    );
    let prescribe_asked = fx
        .refusal_body(
            "prescribe_workout",
            json!({ "date": prescription_date(), "session": session() }),
        )
        .await;
    assert_eq!(offered(&prescribe_asked), [MOCK_A, MOCK_B]);

    let named = fx
        .ok("push_training_plan", json!({ "provider": MOCK_B }))
        .await?;
    assert_eq!(named["provider"], MOCK_B, "{named}");
    assert_eq!(named["created"].as_u64(), Some(2), "{named}");
    let kept = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        kept["provider"], MOCK_B,
        "the calendar holding Dravr's entries keeps the unnamed push: {kept}"
    );

    let recorded = fx
        .ok("set_preferred_calendar", json!({ "provider": MOCK_A }))
        .await?;
    assert_eq!(recorded["provider"], MOCK_A, "{recorded}");
    assert!(recorded.get("previous").is_none(), "{recorded}");
    let status = fx.ok("get_connection_status", json!({})).await?;
    assert_eq!(status["calendar"]["chosen"], MOCK_A, "{status}");
    assert_eq!(
        status["calendar"]["connected"],
        json!([MOCK_A, MOCK_B]),
        "{status}"
    );

    let chosen = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        chosen["provider"], MOCK_A,
        "the athlete's choice wins over the ledger: {chosen}"
    );
    let plan = fx.ok("get_training_plan", json!({})).await?;
    assert_eq!(
        plan["calendar"]["provider"], MOCK_A,
        "the read follows the choice"
    );
    assert!(plan["calendar"].get("calendar_note").is_none(), "{plan}");
    assert!(chosen.get("calendar_note").is_none(), "{chosen}");
    assert_eq!(fx.live(MOCK_A).await.len(), 2);
    assert_eq!(
        fx.live(MOCK_B).await.len(),
        2,
        "the other calendar's entries stay"
    );

    let switched = fx
        .ok("set_preferred_calendar", json!({ "provider": MOCK_B }))
        .await?;
    assert_eq!(switched["previous"], MOCK_A, "{switched}");
    let note = switched["note"].as_str().expect("note");
    assert!(note.contains("stays"), "{note}");
    Ok(())
}

#[tokio::test]
async fn only_a_connected_calendar_can_be_recorded() -> Result<()> {
    let fx = fixture(&[MOCK_A, READ_ONLY]).await?;
    let not_a_calendar = fx
        .refused("set_preferred_calendar", json!({ "provider": READ_ONLY }))
        .await;
    assert!(
        not_a_calendar.contains("calendar_write"),
        "{not_a_calendar}"
    );
    let unconnected = fx
        .refusal_body("set_preferred_calendar", json!({ "provider": MOCK_B }))
        .await;
    assert_eq!(
        unconnected["reason"], "calendar_not_connected",
        "{unconnected}"
    );
    assert_eq!(
        unconnected["calendars"][0]["provider"], MOCK_A,
        "names the calendar that can be recorded: {unconnected}"
    );
    let missing = fx.refused("set_preferred_calendar", json!({})).await;
    assert!(missing.contains("provider is required"), "{missing}");
    let none_recorded = fx
        .executor
        .resources
        .repos()
        .calendar_preferences
        .get_calendar_preference(fx.tenant, fx.user_id)
        .await?;
    assert_eq!(none_recorded, None, "a refused call records nothing");
    let status = fx.ok("get_connection_status", json!({})).await?;
    assert!(
        status.get("calendar").is_none(),
        "one calendar and no choice: nothing to report: {status}"
    );
    Ok(())
}

/// A chosen calendar the athlete disconnects is passed over, never followed,
/// and the reply says where the write went instead.
#[tokio::test]
async fn a_disconnected_choice_is_passed_over_with_a_note() -> Result<()> {
    let fx = fixture(&[MOCK_A, MOCK_B]).await?;
    fx.save_plan().await;
    fx.ok("set_preferred_calendar", json!({ "provider": MOCK_A }))
        .await?;
    fx.ok("push_training_plan", json!({ "provider": MOCK_B }))
        .await?;
    fx.executor
        .resources
        .repos()
        .provider_connections
        .remove_connection(fx.user_id, fx.tenant, MOCK_A)
        .await?;

    let pushed = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(pushed["provider"], MOCK_B, "{pushed}");
    let note = pushed["calendar_note"].as_str().expect("a note");
    assert!(
        note.contains(MOCK_A) && note.contains("not connected"),
        "{note}"
    );
    assert!(note.contains(MOCK_B), "says where it went: {note}");

    let prescribed = fx
        .ok(
            "prescribe_workout",
            json!({ "date": prescription_date(), "session": session() }),
        )
        .await?;
    assert_eq!(prescribed["provider"], MOCK_B, "{prescribed}");
    assert!(
        prescribed["calendar_note"]
            .as_str()
            .is_some_and(|note| note.contains("not connected")),
        "{prescribed}"
    );
    let status = fx.ok("get_connection_status", json!({})).await?;
    assert_eq!(status["calendar"]["chosen"], MOCK_A, "{status}");
    assert_eq!(status["calendar"]["connected"], json!([MOCK_B]), "{status}");

    // The read says it too: the calendar block reads the calendar it went to.
    let plan = fx.ok("get_training_plan", json!({})).await?;
    assert_eq!(plan["calendar"]["provider"], MOCK_B, "{plan}");
    assert_eq!(
        plan["calendar"]["connected"], true,
        "the calendar read is held: {plan}"
    );
    let read_note = plan["calendar"]["calendar_note"]
        .as_str()
        .expect("the block notes the passed-over choice");
    assert!(
        read_note.contains(MOCK_A) && read_note.contains("not connected"),
        "{read_note}"
    );
    Ok(())
}

/// owl phase 1 (carnet#1539): what `get_training_plan` serves of an agent's
/// writing is recorded as such, a calendar entry with no live plan and the
/// live plan alike, and nothing is when it serves neither.
#[tokio::test]
async fn the_plan_read_records_each_agent_written_thing_it_serves() -> Result<()> {
    let fx = fixture(&[MOCK_A]).await?;
    let agent_written =
        |read: &Provenance| read.source_classes().contains(&SourceClass::AgentWritten);

    let bare = Provenance::new();
    ai_scope::tracking(bare.clone(), fx.ok("get_training_plan", json!({}))).await?;
    assert!(
        !agent_written(&bare),
        "no plan, no entry: nothing an agent wrote"
    );

    fx.ok(
        "prescribe_workout",
        json!({ "date": prescription_date(), "session": session(), "provider": MOCK_A }),
    )
    .await?;
    let entry = Provenance::new();
    let read = ai_scope::tracking(entry.clone(), fx.ok("get_training_plan", json!({}))).await?;
    assert!(read["plan"].is_null(), "still no live plan: {read}");
    assert!(
        agent_written(&entry),
        "the calendar entry is an agent's prescription: {read}"
    );

    fx.save_plan().await;
    let live = Provenance::new();
    let read = ai_scope::tracking(live.clone(), fx.ok("get_training_plan", json!({}))).await?;
    assert!(!read["plan"].is_null(), "the plan is live: {read}");
    assert!(
        agent_written(&live),
        "the live plan is an agent's writing: {read}"
    );
    Ok(())
}

#[tokio::test]
async fn a_prescription_stays_on_its_provider_and_withdraws_from_it() -> Result<()> {
    let fx = fixture(&[MOCK_A, MOCK_B]).await?;

    let prescribed = fx
        .ok(
            "prescribe_workout",
            json!({ "date": prescription_date(), "session": session(), "provider": MOCK_B }),
        )
        .await?;
    assert_eq!(prescribed["provider"], MOCK_B, "{prescribed}");
    let id = prescribed["prescription_id"].as_str().unwrap().to_owned();
    assert_eq!(fx.live(MOCK_B).await.len(), 1);
    assert!(fx.live(MOCK_A).await.is_empty());

    let wrong = fx
        .refused(
            "withdraw_prescribed_workout",
            json!({ "prescription_id": id, "provider": MOCK_A }),
        )
        .await;
    assert!(
        wrong.contains(MOCK_B),
        "names the entry's provider: {wrong}"
    );
    assert_eq!(
        fx.live(MOCK_B).await.len(),
        1,
        "a refused call removes nothing"
    );

    let replaced_elsewhere = fx
        .refused(
            "prescribe_workout",
            json!({
                "date": prescription_date(), "session": session(),
                "replaces": id, "provider": MOCK_A,
            }),
        )
        .await;
    assert!(replaced_elsewhere.contains(MOCK_B), "{replaced_elsewhere}");

    let withdrawn = fx
        .ok(
            "withdraw_prescribed_workout",
            json!({ "prescription_id": id }),
        )
        .await?;
    assert_eq!(withdrawn["provider"], MOCK_B, "{withdrawn}");
    assert!(fx.live(MOCK_B).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_athlete_with_no_calendar_capable_connection_is_told_which_capability_is_missing(
) -> Result<()> {
    let fx = fixture(&[READ_ONLY]).await?;
    fx.save_plan().await;

    for (tool, params) in [
        ("push_training_plan", json!({})),
        (
            "prescribe_workout",
            json!({ "date": prescription_date(), "session": session() }),
        ),
    ] {
        let refusal = fx.refused(tool, params).await;
        assert!(
            refusal.contains("calendar_write"),
            "{tool} must name the missing capability: {refusal}"
        );
        assert!(
            refusal.contains(MOCK_A),
            "{tool} lists who has it: {refusal}"
        );
    }
    assert!(fx.live(MOCK_A).await.is_empty() && fx.live(MOCK_B).await.is_empty());

    // Reading the plan is not a write: the calendar block is just empty, and
    // the calendar it names is said to be unconnected, never read as the
    // athlete's active one (2026-11-26 connector sweep: a disconnected
    // intervals_icu read as the plan's calendar).
    let plan = fx.ok("get_training_plan", json!({})).await?;
    assert_eq!(
        plan["calendar"]["entries"].as_array().map(Vec::len),
        Some(0),
        "{plan}"
    );
    assert_eq!(
        plan["calendar"]["connected"], false,
        "bug: a calendar no connection backs read as active: {plan}"
    );
    assert!(
        plan["calendar"]["calendar_note"]
            .as_str()
            .is_some_and(|note| note.contains("not connected")),
        "{plan}"
    );
    Ok(())
}

#[tokio::test]
async fn a_named_provider_that_does_not_write_a_calendar_is_refused() -> Result<()> {
    let fx = fixture(&[READ_ONLY, MOCK_A]).await?;
    fx.save_plan().await;

    let refusal = fx
        .refused("push_training_plan", json!({ "provider": READ_ONLY }))
        .await;
    assert!(refusal.contains("calendar_write"), "{refusal}");
    assert_eq!(events_of(READ_ONLY, fx.user_id), []);
    Ok(())
}

#[tokio::test]
async fn a_calendar_storing_derived_keys_adopts_entries_its_ledger_lost_instead_of_duplicating(
) -> Result<()> {
    let fx = fixture(&[OPAQUE]).await?;
    fx.save_plan().await;
    let first = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(first["created"].as_u64(), Some(2), "{first}");

    // The writes landed but their ledger rows did not: the calendar still
    // holds both entries, under the derived keys only.
    let repos = fx.executor.resources.repos();
    for row in fx.live(OPAQUE).await {
        repos
            .prescribed_workouts
            .set_prescribed_workout_status(fx.tenant, row.id, PrescribedWorkout::STATUS_WITHDRAWN)
            .await?;
    }
    assert!(fx.live(OPAQUE).await.is_empty());

    let again = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        again["created"].as_u64(),
        Some(0),
        "adopted, not created: {again}"
    );
    assert_eq!(again["updated"].as_u64(), Some(2), "{again}");
    assert_eq!(events_of(OPAQUE, fx.user_id).len(), 2, "nothing duplicated");
    assert_eq!(fx.live(OPAQUE).await.len(), 2, "the ledger has them back");
    Ok(())
}

#[tokio::test]
async fn a_week_note_goes_only_to_a_calendar_that_holds_week_notes() -> Result<()> {
    let fx = fixture(&[OPAQUE]).await?;
    fx.save_plan_with_focus("Aerobic base").await;
    let pushed = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        pushed["created"].as_u64(),
        Some(2),
        "sessions only: {pushed}"
    );
    assert!(
        pushed["failed"].as_array().is_some_and(Vec::is_empty),
        "{pushed}"
    );
    let plan = fx.ok("get_training_plan", json!({})).await?;
    assert_eq!(
        plan["calendar"]["stale"].as_bool(),
        Some(false),
        "a note the calendar cannot hold never reads as pending: {plan}"
    );

    let fx = fixture(&[MOCK_A]).await?;
    fx.save_plan_with_focus("Aerobic base").await;
    let pushed = fx.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        pushed["created"].as_u64(),
        Some(3),
        "sessions and the note: {pushed}"
    );
    Ok(())
}

#[test]
fn intervals_icu_declares_the_capability_and_stays_the_target_of_an_athlete_connected_to_it() {
    let registry = offline_provider_registry();
    assert!(registry
        .calendar_write_providers()
        .contains(&"intervals_icu"));
    assert_eq!(
        write_target(&registry, &["strava", "intervals_icu"], &[], None),
        "intervals_icu"
    );
}

/// Resolve a write with no recorded choice, panicking on an ask.
fn write_target(
    registry: &ProviderRegistry,
    connected: &[&str],
    live: &[&str],
    requested: Option<&str>,
) -> String {
    match write(registry, connected, live, requested).expect("resolved") {
        CalendarResolution::Target(target) => target.backend,
        CalendarResolution::Choose { calendars, .. } => {
            panic!("asked among {calendars:?} instead of choosing")
        }
    }
}

fn write(
    registry: &ProviderRegistry,
    connected: &[&str],
    live: &[&str],
    requested: Option<&str>,
) -> AppResult<CalendarResolution> {
    resolve_calendar_target(
        registry,
        &CalendarCandidates {
            connected,
            live,
            preferred: None,
        },
        requested,
    )
}

/// Garmin's API connection writes its calendar (carnet#1385); connecting it
/// beside a calendar the athlete already pushes to moves nothing, and naming
/// Garmin while its usr/pwd connection serves the reads still writes through
/// the API connection.
#[test]
fn garmin_writes_its_calendar_without_taking_an_athletes_existing_one() {
    let registry = offline_provider_registry();
    assert!(registry.calendar_write_providers().contains(&"garmin"));
    assert!(!registry
        .calendar_write_providers()
        .contains(&"sciotte_garmin"));

    assert_eq!(write_target(&registry, &["garmin"], &[], None), "garmin");
    for beside in ["intervals_icu", "wahoo"] {
        let fresh = write(&registry, &["garmin", beside], &[], None).expect("resolved");
        assert_eq!(
            fresh,
            CalendarResolution::Choose {
                calendars: vec![beside.to_owned(), "garmin".to_owned()],
                passed_over: None,
            },
            "an athlete who never pushed is asked, the calendar provider offered before Garmin"
        );
    }
    assert_eq!(
        write_target(
            &registry,
            &["garmin", "intervals_icu"],
            &["intervals_icu"],
            None
        ),
        "intervals_icu",
        "the calendar holding Dravr's entries stays the target"
    );
    assert_eq!(
        write_target(
            &registry,
            &["sciotte_garmin", "garmin", "intervals_icu"],
            &["intervals_icu"],
            Some("sciotte_garmin"),
        ),
        "garmin"
    );
    let mirror_only =
        write(&registry, &["sciotte_garmin"], &[], Some("sciotte_garmin")).unwrap_err();
    assert!(
        mirror_only.message.contains("(garmin)"),
        "{}",
        mirror_only.message
    );
}

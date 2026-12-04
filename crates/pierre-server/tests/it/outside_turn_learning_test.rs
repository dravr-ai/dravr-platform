// ABOUTME: A turn served to an outside caller (A2A, an API key, a third-party OAuth app) learns nothing
// ABOUTME: Drives real turns through the chat pipeline: no fact extraction and no advice capture reach the model
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1966: the agent's memory is first-party only, its writes as its
//! reads, so a turn an outside caller drives spawns no learning job.
//!
//! No fact is extracted from it (`upsert_user_fact`) and no pending advice is
//! captured from its reply (`insert_pending_advice`), whatever its grant.
//!
//! Both passes are detached tasks that call the model, so the turns run
//! against a model that records every request, and the assertions are on what
//! reached it and on the tenant's learning ledger. A turn in the athlete's own
//! web app is the control: it shows both passes run through this fixture, so
//! their absence on an outside turn is the gate's doing.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use tokio::time::{sleep, Instant};
use uuid::Uuid;

use common::{create_test_server_resources_with_chat_provider, create_test_user_with_plan};
use helpers::recording_llm::{RecordedRequest, RecordingProvider};
use pierre_chat_pipeline::{
    ChatPipelineContext, CommandPersistence, InputSource, PipelineHooks, SurfaceId, SurfaceProfile,
    SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_core::models::{ConversationTurnId, TenantId, CHANNEL_TYPE_API};
use pierre_core::permissions::impersonation::{CallerCredential, CredentialKind};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::advice_capture::looks_like_recommendation;

/// A reply worth learning from: it passes the advice gate.
const ADVICE_REPLY: &str =
    "This week I recommend two easy 45-minute runs before you add any climbing.";

/// What the athlete says on the control turn: a fact worth extracting.
const WEB_MESSAGE: &str = "My resting heart rate is 41 and I run with my kids on Sundays.";

const LOCALE: &str = "en";

/// How long a detached learning pass is given to reach the model.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long to keep watching for a pass that must NOT run, once the control
/// turn's pass, spawned after every outside turn, has been seen.
const SETTLE: Duration = Duration::from_millis(500);

/// One outside caller: how its turn is served, and the line it sends.
struct Outside {
    transport: Transport,
    channel_type: &'static str,
    caller: CallerCredential,
    message: &'static str,
}

fn outside_callers() -> Vec<Outside> {
    vec![
        Outside {
            transport: Transport::A2a,
            channel_type: "a2a",
            caller: CallerCredential {
                kind: CredentialKind::OAuthGrant,
                client_id: Some("a2a-agent".to_owned()),
                binding: None,
                package_grant_id: None,
            },
            message: "My resting heart rate is 44 and I ride to work every day.",
        },
        Outside {
            transport: Transport::ApiKey,
            channel_type: CHANNEL_TYPE_API,
            caller: CallerCredential {
                kind: CredentialKind::ApiKey,
                client_id: None,
                binding: None,
                package_grant_id: None,
            },
            message: "My resting heart rate is 47 and I swim on Tuesday mornings.",
        },
        // A third-party OAuth app's token reaches the chat route as a session
        // does and is served over the web app's transport: its credential is
        // what makes it outside.
        Outside {
            transport: Transport::WebApp,
            channel_type: "web",
            caller: CallerCredential {
                kind: CredentialKind::OAuthGrant,
                client_id: Some("third-party-app".to_owned()),
                binding: None,
                package_grant_id: None,
            },
            message: "My resting heart rate is 49 and I climb on Thursday evenings.",
        },
    ]
}

struct Fixture {
    resources: Arc<ServerContext>,
    ctx: ChatPipelineContext,
    tenant_id: TenantId,
    user_id: Uuid,
    provider: Arc<RecordingProvider>,
}

async fn setup(email: &str) -> Fixture {
    let provider = Arc::new(RecordingProvider::answering(ADVICE_REPLY));
    // Wired as production wires it: both learning passes need the shared chat
    // provider and skip cleanly without one.
    let resources = create_test_server_resources_with_chat_provider(provider.clone())
        .await
        .unwrap();
    let (user_id, _user, tenant_id) =
        create_test_user_with_plan(&resources.agent.database, email, "professional")
            .await
            .unwrap();
    let ctx = resources.chat_pipeline_context();
    Fixture {
        resources,
        ctx,
        tenant_id,
        user_id,
        provider,
    }
}

impl Fixture {
    async fn conversation(&self) -> String {
        self.resources
            .common
            .repos
            .chat
            .create_conversation(
                &self.user_id.to_string(),
                self.tenant_id,
                "Training",
                "mock-model",
                None,
                None,
            )
            .await
            .unwrap()
            .id
    }

    /// Run one turn of `content` over `transport`, asked through `caller`.
    ///
    /// Under the athlete's whole grant: the grant never keeps it from
    /// learning, so only the transport and the credential can.
    async fn turn(
        &self,
        content: &str,
        transport: Transport,
        channel_type: &str,
        caller: Option<CallerCredential>,
    ) {
        let conversation_id = self.conversation().await;
        pierre_chat_pipeline::execute(
            &self.ctx,
            TurnRequest {
                origin: TurnOrigin::Athlete,
                input_source: InputSource::Typed,
                conversation_id,
                user_id: self.user_id,
                conversation_tenant_id: self.tenant_id,
                tool_tenant_id: self.tenant_id,
                content: content.to_owned(),
                turn_id: ConversationTurnId::new(),
                ambient_context: None,
                quote: None,
                channel_type,
                transport,
                is_direct_message: true,
                ambient_group_fallback: false,
                command_persistence: CommandPersistence::Always,
                sender_id: None,
                caller,
                hooks: PipelineHooks::none(),
                grant: OAuthScope::self_grant(),
            },
            &SurfaceProfile::resolve(&SurfaceRequest {
                surface: SurfaceId::Web,
                locale: LOCALE.to_owned(),
                transport: None,
                prose_contract: None,
            }),
        )
        .await
        .expect("the turn is served");
    }

    /// The learning runs the tenant's ledger holds, whatever their outcome.
    async fn learning_runs(&self) -> i64 {
        let runs = self
            .resources
            .common
            .repos
            .memory_extraction_jobs
            .extraction_run_stats(self.tenant_id.into(), Timestamp::now().epoch_millis(), 0)
            .await
            .unwrap()
            .last_24h;
        runs.persisted + runs.empty + runs.failed
    }

    /// Wait until the tenant's ledger holds at least `count` learning runs;
    /// `false` when [`PATIENCE`] runs out first.
    async fn wait_for_learning_runs(&self, count: i64) -> bool {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            if self.learning_runs().await >= count {
                return true;
            }
            sleep(Duration::from_millis(25)).await;
        }
        false
    }

    /// Whether `request` is the Tier 2 fact extraction over a turn.
    fn is_fact_extraction(&self, request: &RecordedRequest) -> bool {
        request
            .system
            .starts_with(&self.ctx.memory_extraction_prompt)
    }

    /// Whether `request` is the playbook advice capture over a turn.
    fn is_advice_capture(&self, request: &RecordedRequest) -> bool {
        request.system == self.ctx.prompt_registry.advice_extraction_prompt().trim()
    }
}

/// carnet#1966: an A2A turn, an API-key turn and a third-party OAuth app's
/// turn extract no fact and capture no pending advice; a web turn does both.
#[tokio::test]
async fn an_outside_turn_extracts_no_fact_and_captures_no_advice() {
    let fx = setup("outside-turn-learns-nothing@test.com").await;
    assert!(
        looks_like_recommendation(ADVICE_REPLY),
        "premise: the reply passes the advice gate, so a capture would reach the model"
    );
    let callers = outside_callers();

    for outside in &callers {
        fx.turn(
            outside.message,
            outside.transport,
            outside.channel_type,
            Some(outside.caller.clone()),
        )
        .await;
    }

    // The control, spawned after every outside turn: the athlete's own app.
    let web_from = fx.provider.calls_so_far();
    fx.turn(
        WEB_MESSAGE,
        Transport::WebApp,
        "web",
        Some(CallerCredential {
            kind: CredentialKind::FirstPartySession,
            client_id: None,
            binding: None,
            package_grant_id: None,
        }),
    )
    .await;
    let extraction = fx
        .provider
        .request_matching(web_from, PATIENCE, |r| fx.is_fact_extraction(r))
        .await
        .expect("premise: the web turn's fact extraction reaches the model");
    assert!(
        extraction.conversation.contains(WEB_MESSAGE),
        "premise: the extractor reads the web turn's message"
    );
    fx.provider
        .request_matching(web_from, PATIENCE, |r| fx.is_advice_capture(r))
        .await
        .expect("premise: the web turn's reply is captured as pending advice");
    assert!(
        fx.wait_for_learning_runs(1).await,
        "premise: the web turn's learning job finished its run"
    );

    // The outside turns spawned before the control, so a job any of them
    // spawned would be on the ledger or before the model by now.
    sleep(SETTLE).await;
    assert_eq!(
        fx.learning_runs().await,
        1,
        "bug: an outside turn spawned a learning job; only the web turn may"
    );
    let learning: Vec<RecordedRequest> = fx
        .provider
        .requests_since(0)
        .into_iter()
        .filter(|r| fx.is_fact_extraction(r) || fx.is_advice_capture(r))
        .collect();
    for outside in &callers {
        assert!(
            !learning
                .iter()
                .any(|r| r.conversation.contains(outside.message)),
            "bug: a turn served over {:?} ({:?}) reached a learning pass",
            outside.transport,
            outside.caller.kind
        );
    }
}

// ABOUTME: A chain whose head's account is empty: announced once, left alone by the next instance, closed when it answers
// ABOUTME: Two chains over one store stand for two revisions of the server sharing the database
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The head of the dev chain ran out of credit on 2026-12-08. Every new
//! instance asked it again at boot and announced the same failure as news,
//! 18 times in one day (carnet#2152).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use embacle::types::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider as EmbacleLlmProvider,
    RunnerError,
};
use pierre_core::errors::AppError;
use pierre_core::models::llm_account::LlmAccountOutage;
use pierre_llm::account_ledger::AccountOutageStore;
use pierre_llm::config::LlmProviderType;
use pierre_llm::health::{BootVerdict, SkipReason, SkippedTier};
use pierre_llm::tier_bench::probe_request;
use pierre_llm::{ChatProvider, EmbacleProvider, QuotaCooldowns};
use pierre_test_support::log_capture::capture_events;
use tokio::time;

use crate::chain_guard_lock::fresh_chain_guard;

const PER_TIER: Duration = Duration::from_secs(5);

/// A tier that answers, or refuses for want of credit while `empty`.
struct Account {
    label: &'static str,
    empty: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
    models: Vec<String>,
}

#[async_trait]
impl EmbacleLlmProvider for Account {
    fn name(&self) -> &'static str {
        self.label
    }

    fn display_name(&self) -> &str {
        self.label
    }

    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::SYSTEM_MESSAGES
    }

    fn default_model(&self) -> &str {
        &self.models[0]
    }

    fn available_models(&self) -> &[String] {
        &self.models
    }

    async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, RunnerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.empty.load(Ordering::SeqCst) {
            return Err(RunnerError::rate_limit(
                self.label,
                "Your credit balance is too low to access the Anthropic API.",
            ));
        }
        Ok(ChatResponse {
            replay_blocks: None,
            content: "pong".to_owned(),
            model: self.models[0].clone(),
            usage: None,
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, RunnerError> {
        Err(RunnerError::internal("not streamed in this test"))
    }

    async fn health_check(&self) -> Result<bool, RunnerError> {
        Ok(true)
    }
}

/// The table, as the tests need it: the one account's open outage.
#[derive(Default)]
struct Table(Mutex<Option<LlmAccountOutage>>);

#[async_trait]
impl AccountOutageStore for Table {
    async fn open_outages(&self) -> Result<Vec<LlmAccountOutage>, AppError> {
        Ok(self.0.lock().unwrap().iter().cloned().collect())
    }

    async fn note_empty(&self, outage: &LlmAccountOutage) -> Result<bool, AppError> {
        Ok(self.0.lock().unwrap().replace(outage.clone()).is_none())
    }

    async fn note_recovered(
        &self,
        account: &str,
        _recovered_at_ms: i64,
        asked_at_ms: i64,
    ) -> Result<Option<LlmAccountOutage>, AppError> {
        Ok(self.0.lock().unwrap().take_if(|outage| {
            outage.account == account && outage.last_refused_at_ms <= asked_at_ms
        }))
    }
}

/// One revision of the server: a head on the `empty` account, and a tier
/// behind it that answers. Returns the chain and the head's call count.
fn revision(empty: &Arc<AtomicBool>) -> (ChatProvider, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let tier = |label, empty, calls| {
        let runner = Account {
            label,
            empty,
            calls,
            models: vec![format!("{label}-model")],
        };
        EmbacleProvider::from_runner(Box::new(runner), label).of_kind(LlmProviderType::Anthropic)
    };
    let head = tier("anthropic", Arc::clone(empty), Arc::clone(&calls)).on_account("sk-test-head");
    let next = tier("anthropic#2", Arc::default(), Arc::default()).on_account("sk-test-next");
    let chain = EmbacleProvider::chain(vec![head, next], QuotaCooldowns::default());
    (ChatProvider::Embacle(chain.expect("two tiers")), calls)
}

#[tokio::test]
async fn the_next_revision_leaves_the_empty_account_alone_at_boot() {
    let _chain_guard = fresh_chain_guard().await;
    let empty = Arc::new(AtomicBool::new(true));
    let table = Arc::new(Table::default());

    let (first, first_calls) = revision(&empty);
    first.load_account_outages(table.clone()).await.unwrap();
    let (log, capturing) = capture_events();
    first.probe_and_bench_boot_tiers(PER_TIER, None).await;
    drop(capturing);
    assert_eq!(
        first_calls.load(Ordering::SeqCst),
        1,
        "an account not known to be empty is asked"
    );
    let events = log.drain();
    let event = |name: &str| events.iter().find(|e| e.field("event") == Some(name));
    let announced = event("llm.account_empty").expect("the empty account is announced");
    assert_eq!(
        announced.field("provider"),
        Some("anthropic"),
        "the announcement names the tier"
    );
    assert_eq!(
        announced.field("reason"),
        Some("spent_credit"),
        "the announcement says why"
    );
    assert_eq!(
        announced.field("resets_at"),
        Some("unknown"),
        "a spent credit states no reset, and none is made up"
    );
    assert!(
        !events.iter().any(|e| {
            e.field("event") == Some("embacle.call_completed") && e.field("ok") == Some("false")
        }),
        "the same refusal must not also be announced as a failed call"
    );

    let (second, second_calls) = revision(&empty);
    let known = second.load_account_outages(table.clone()).await.unwrap();
    assert_eq!(known, 1, "the outage the first revision saved is read");
    let boot = second.probe_and_bench_boot_tiers(PER_TIER, None).await;
    assert_eq!(second_calls.load(Ordering::SeqCst), 0, "known to be empty");
    assert_eq!(
        boot.skipped,
        [SkippedTier {
            provider: "anthropic",
            position: 0,
            reason: SkipReason::AccountEmpty,
        }],
        "the skip says it is the account, not the tier"
    );
    assert_eq!(
        boot.verdict(),
        BootVerdict::Healthy {
            served_by: "anthropic#2-model".to_owned()
        },
        "the tier behind the empty head serves"
    );
}

#[tokio::test]
async fn a_turn_that_finds_the_account_empty_is_served_and_pages_once() {
    let _chain_guard = fresh_chain_guard().await;
    let empty = Arc::new(AtomicBool::new(true));
    let table = Arc::new(Table::default());
    let (chain, calls) = revision(&empty);
    chain.load_account_outages(table.clone()).await.unwrap();

    let (log, capturing) = capture_events();
    for _ in 0..2 {
        let reply = chain.complete(&probe_request()).await.unwrap();
        assert_eq!(
            reply.model, "anthropic#2-model",
            "the turn is served by the tier behind"
        );
    }
    // The save runs beside the turn.
    time::sleep(Duration::from_millis(50)).await;
    drop(capturing);

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "asked once, then passed over"
    );
    let events = log.drain();
    let count = |name: &str| {
        events
            .iter()
            .filter(|e| e.field("event") == Some(name))
            .count()
    };
    assert_eq!(count("llm.account_empty"), 1, "two turns, one announcement");
    assert_eq!(
        count("embacle.fallback_triggered"),
        0,
        "the hop past an empty account is not announced as well"
    );
    let row = table.0.lock().unwrap().clone().expect("saved");
    assert!(
        !row.account.contains("sk-test"),
        "a row never holds the key"
    );
}

#[tokio::test]
async fn an_account_due_for_a_check_that_answers_is_closed() {
    let _chain_guard = fresh_chain_guard().await;
    let empty = Arc::new(AtomicBool::new(true));
    let table = Arc::new(Table::default());
    let (first, _) = revision(&empty);
    first.load_account_outages(table.clone()).await.unwrap();
    first.probe_and_bench_boot_tiers(PER_TIER, None).await;

    // Credit is back and the next check is due.
    empty.store(false, Ordering::SeqCst);
    if let Some(outage) = table.0.lock().unwrap().as_mut() {
        outage.next_check_at_ms = outage.emptied_at_ms - 1;
    }

    let (second, calls) = revision(&empty);
    second.load_account_outages(table.clone()).await.unwrap();
    let (log, capturing) = capture_events();
    second.probe_and_bench_boot_tiers(PER_TIER, None).await;
    drop(capturing);

    assert_eq!(calls.load(Ordering::SeqCst), 1, "a due account is asked");
    assert!(table.0.lock().unwrap().is_none(), "its outage is closed");
    assert!(
        log.drain()
            .iter()
            .any(|e| e.field("event") == Some("llm.account_recovered")),
        "its return is announced"
    );
}

/// The refusals of an empty account are not the primary failing: counted on
/// the breaker, the re-ask of each hour would open it again and announce it.
#[tokio::test]
async fn the_refusals_of_an_empty_head_never_open_the_circuit() {
    let _chain_guard = fresh_chain_guard().await;
    let empty = Arc::new(AtomicBool::new(true));

    let (log, capturing) = capture_events();
    for _ in 0..4 {
        // A new chain has no cooldown yet: each asks the head once, as the
        // re-ask of each hour does, over the one breaker of the process.
        let (chain, calls) = revision(&empty);
        chain.complete(&probe_request()).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the head is asked");
    }
    drop(capturing);
    assert!(
        !log.drain()
            .iter()
            .any(|e| e.field("event") == Some("llm.circuit_opened")),
        "an empty account opens no circuit"
    );
}

/// A lone account has no chain around its call to report what it answered.
#[tokio::test]
async fn a_lone_account_that_is_empty_is_saved_and_announced() {
    let empty = Arc::new(AtomicBool::new(true));
    let table = Arc::new(Table::default());
    let runner = Account {
        label: "anthropic",
        empty: Arc::clone(&empty),
        calls: Arc::default(),
        models: vec!["a-model".to_owned()],
    };
    let tier = EmbacleProvider::from_runner(Box::new(runner), "anthropic")
        .of_kind(LlmProviderType::Anthropic)
        .on_account("sk-test-lone");
    let chain = EmbacleProvider::chain(vec![tier], QuotaCooldowns::default()).expect("one tier");
    let lone = ChatProvider::Embacle(chain);
    lone.load_account_outages(table.clone()).await.unwrap();

    let (log, capturing) = capture_events();
    for _ in 0..2 {
        let error = lone.complete(&probe_request()).await.unwrap_err();
        assert!(
            error.message.contains("credit balance is too low"),
            "the caller is told why: {error}"
        );
    }
    // The save runs beside the call.
    time::sleep(Duration::from_millis(50)).await;
    drop(capturing);
    assert!(table.0.lock().unwrap().is_some(), "the outage is saved");
    let announced = log
        .drain()
        .iter()
        .filter(|e| e.field("event") == Some("llm.account_empty"))
        .count();
    assert_eq!(announced, 1, "two refusals, one announcement");
}

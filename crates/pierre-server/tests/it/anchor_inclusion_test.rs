// ABOUTME: carnet#2044 — the deletion receipts route serves the anchor leaf's audit path, and it proves that leaf under the anchored tree
// ABOUTME: The first checkpoint, a later one, and an anchor older than the newest checkpoint; none served with no record_log wired

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The admin receipts route proves the anchor, not only names it.
//!
//! A v2 checkpoint cut appends its anchor's leaf first, at the size the
//! checkpoint before it left. `GET /admin/deletion-receipts` serves that
//! leaf's index and audit path beside the newest anchor row, and
//! `pierre-cli deletion verify-receipts` checks it with
//! `verify_anchor_inclusion`. These tests cut real checkpoints in three
//! successive hours, each over a different receipt, and check that what the
//! route serves verifies under the tree each anchor row names. They cover
//! the first checkpoint (leaf 0), later ones, an anchor row older than the
//! newest checkpoint, whose tree the path must be cut to, a route with no
//! `record_log` wired, which serves no path, a page after the first, which
//! serves none either, and a row that does not name its checkpoint's tree,
//! which the route refuses.

use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Extension;
use dravr_barrage::digest::Sha256;
use dravr_barrage::keyed::Signer;
use dravr_barrage::record_log::checkpoint::{Anchor, Checkpoint};
use dravr_barrage::record_log::{cut_checkpoint, RecordLog};
use dravr_barrage::store::memory::MemoryActivityRecordStore;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::cageux_config::CageuxConfigRegistry;
use pierre_contremaitre::harness_config_registry::HarnessConfigRegistry;
use pierre_contremaitre::persona_contracts::PersonaContractRegistry;
use pierre_contremaitre::{
    EvidenceRegistry, PromptRegistry, ToolDescriptionRegistry, TrainingCatalogueRegistry,
};
use pierre_core::admin::models::{AdminPermissions, ValidatedAdminToken};
use pierre_database::repositories::ReceiptAnchor;
use pierre_mcp_server::constants::system_config::STARTER_MONTHLY_LIMIT;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_admin::handlers::deletion_ledger::{
    handle_list_deletion_receipts, ReceiptPageQuery,
};
use pierre_routes_admin::{AdminApiContext, AdminApiContextInit};
use pierre_services::barrage_keys::{memory_records, LocalSigner, CHECKPOINT_ORIGIN};
use pierre_services::receipt_anchor::{verify_anchor_inclusion, AnchorInclusion};
use pierre_tool_runtime::guardian::GuardianConfigRegistry;
use serde_json::Value;
use uuid::Uuid;

use crate::common::create_test_server_resources;

/// The admin context the composition root builds, over this server, with
/// `record_log` wired as it wires the server's record store.
fn admin_context(
    resources: &Arc<ServerContext>,
    record_log: Option<Arc<dyn RecordLog>>,
) -> Arc<AdminApiContext> {
    let mut context = AdminApiContext::new(AdminApiContextInit {
        database: resources.agent.database.clone(),
        repos: resources.common.repos.clone(),
        jwt_secret: "test_admin_jwt_secret_for_anchor_inclusion".to_owned(),
        auth_manager: resources.auth.auth_manager.clone(),
        jwks_manager: resources.auth.jwks_manager.clone(),
        admin_api_key_monthly_limit: STARTER_MONTHLY_LIMIT,
        harness_config_registry: Arc::new(HarnessConfigRegistry::bootstrap()),
        guardian_config_registry: Arc::new(GuardianConfigRegistry::bootstrap()),
        prompt_registry: Arc::new(PromptRegistry::new()),
        tool_description_registry: Arc::new(ToolDescriptionRegistry::new()),
        evidence_registry: Arc::new(EvidenceRegistry::new()),
        messaging_strings_registry: Arc::clone(&resources.mcp.messaging_strings_registry),
        cageux_config_registry: Arc::new(CageuxConfigRegistry::from_env()),
        persona_contract_registry: Arc::new(PersonaContractRegistry::new()),
        training_catalogue_registry: Arc::new(TrainingCatalogueRegistry::new()),
        contremaitre_config: None,
        app_behavior: resources.common.config.app_behavior.clone(),
    });
    context.record_log = record_log;
    Arc::new(context)
}

fn super_admin() -> ValidatedAdminToken {
    ValidatedAdminToken {
        token_id: format!("test:{}", Uuid::new_v4()),
        service_name: "anchor-inclusion-test".to_owned(),
        permissions: AdminPermissions::super_admin(),
        is_super_admin: true,
        tenant_id: None,
        user_info: None,
        operator_user_id: None,
    }
}

/// The anchor row and its leaf's audit path on the route's first page.
async fn served(context: Arc<AdminApiContext>) -> (ReceiptAnchor, Option<AnchorInclusion>) {
    served_after(context, 0).await
}

/// The anchor row and its leaf's audit path on the route's page of the
/// receipts after `after_seq`.
async fn served_after(
    context: Arc<AdminApiContext>,
    after_seq: i64,
) -> (ReceiptAnchor, Option<AnchorInclusion>) {
    let response = handle_list_deletion_receipts(
        State(context),
        Extension(super_admin()),
        Query(ReceiptPageQuery {
            after_seq,
            limit: None,
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "bug: the receipts route refuses a super-admin"
    );
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let anchor = serde_json::from_value(body["data"]["anchor"].clone())
        .expect("premise: an anchor row is recorded");
    let inclusion = serde_json::from_value(body["data"]["anchor_inclusion"].clone()).unwrap();
    (anchor, inclusion)
}

/// The anchor of a receipt `seq` with a hash of its own, so each hour's
/// anchor leaf differs from the others.
fn receipt(seq: u64) -> Anchor {
    Anchor {
        seq,
        hash: Sha256::of(format!("receipt {seq}").as_bytes()),
    }
}

/// Cut the checkpoint of the hour `hours` from now over `anchor`, signed by
/// `signer`.
async fn cut(
    records: &MemoryActivityRecordStore,
    signer: &LocalSigner,
    anchor: Anchor,
    hours: i64,
) -> Checkpoint {
    let signers: [&dyn Signer; 1] = [signer];
    cut_checkpoint(
        records,
        &signers,
        anchor,
        CHECKPOINT_ORIGIN,
        Timestamp::now() + Elapsed::hours(hours),
    )
    .await
    .unwrap()
    .expect("premise: each hour cuts its own checkpoint")
}

/// Record the anchor row naming `checkpoint` over `anchor`, as the worker
/// does after its cut.
async fn record(resources: &ServerContext, anchor: Anchor, checkpoint: &Checkpoint) {
    resources
        .common
        .repos
        .account_deletion
        .record_anchor(&ReceiptAnchor {
            receipt_seq: i64::try_from(anchor.seq).unwrap(),
            receipt_hash: anchor.hash.to_hex(),
            checkpoint_id: checkpoint.id,
            tree_size: i64::try_from(checkpoint.size).unwrap(),
            tree_root: checkpoint.root.to_hex(),
            note: checkpoint.note.clone(),
            anchored_at: Timestamp::now(),
        })
        .await
        .unwrap();
}

/// What the route serves for the anchor of `checkpoint` over `anchor` is
/// that anchor, its leaf at `index`, proven under the tree it names.
async fn assert_proven(
    context: Arc<AdminApiContext>,
    anchor: Anchor,
    checkpoint: &Checkpoint,
    index: u64,
) {
    let (row, inclusion) = served(context).await;
    assert_eq!(
        (row.checkpoint_id, row.receipt_seq),
        (checkpoint.id, i64::try_from(anchor.seq).unwrap()),
        "bug: the route serves another anchor than the newest row"
    );
    let inclusion = inclusion.expect("bug: an anchor is served with no audit path");
    assert_eq!(
        inclusion.leaf_index, index,
        "bug: the anchor's leaf is not where its cut appended it"
    );
    assert_eq!(
        verify_anchor_inclusion(&row, &inclusion),
        Ok(()),
        "bug: the served audit path does not prove the anchor's leaf"
    );
}

/// The first checkpoint's anchor is its leaf 0; a later anchor sits at the
/// size the checkpoint before it left; an anchor row older than the newest
/// checkpoint is proven under its own tree, not the newest one.
#[tokio::test]
async fn the_route_serves_an_audit_path_that_proves_each_anchor() {
    let resources = create_test_server_resources().await.unwrap();
    let records = Arc::new(memory_records());
    let shared = Arc::clone(&records);
    let log: Arc<dyn RecordLog> = shared;
    let signer = LocalSigner::random().unwrap();
    let context = || admin_context(&resources, Some(Arc::clone(&log)));

    let first = cut(&records, &signer, receipt(1), 0).await;
    record(&resources, receipt(1), &first).await;
    assert_proven(context(), receipt(1), &first, 0).await;

    // The next hour's checkpoint is cut before its row is written: the row
    // served is still the first, proven under the first tree.
    let second = cut(&records, &signer, receipt(2), 1).await;
    assert!(
        second.size > first.size,
        "premise: the newest tree outgrew the anchored one"
    );
    assert_proven(context(), receipt(1), &first, 0).await;

    record(&resources, receipt(2), &second).await;
    assert_proven(context(), receipt(2), &second, first.size).await;

    let third = cut(&records, &signer, receipt(3), 2).await;
    record(&resources, receipt(3), &third).await;
    assert_proven(context(), receipt(3), &third, second.size).await;
}

/// A route with no `record_log` wired serves the anchor with no audit path,
/// which `verify-receipts` refuses rather than pass.
#[tokio::test]
async fn an_unwired_route_serves_no_audit_path() {
    let resources = create_test_server_resources().await.unwrap();
    let records = memory_records();
    let signer = LocalSigner::random().unwrap();
    let checkpoint = cut(&records, &signer, receipt(1), 0).await;
    record(&resources, receipt(1), &checkpoint).await;

    let (row, inclusion) = served(admin_context(&resources, None)).await;

    assert_eq!(
        row.checkpoint_id, checkpoint.id,
        "bug: the route serves another anchor than the one recorded"
    );
    assert_eq!(
        inclusion, None,
        "bug: an audit path is served with no record_log to build it from"
    );
}

/// The audit path reads the whole tree, so only the first page carries it;
/// a later page still names the anchor.
#[tokio::test]
async fn only_the_first_page_serves_the_audit_path() {
    let resources = create_test_server_resources().await.unwrap();
    let records = Arc::new(memory_records());
    let shared = Arc::clone(&records);
    let log: Arc<dyn RecordLog> = shared;
    let signer = LocalSigner::random().unwrap();
    let checkpoint = cut(&records, &signer, receipt(1), 0).await;
    record(&resources, receipt(1), &checkpoint).await;

    let context = admin_context(&resources, Some(log));
    let (_, first_page) = served(Arc::clone(&context)).await;
    assert!(
        first_page.is_some(),
        "premise: the first page serves the anchor leaf's audit path"
    );

    let (row, inclusion) = served_after(context, 1).await;

    assert_eq!(
        row.checkpoint_id, checkpoint.id,
        "bug: a later page does not name the anchor"
    );
    assert_eq!(
        inclusion, None,
        "bug: a later page reads the whole tree for an audit path"
    );
}

/// An anchor row whose tree is not its checkpoint's is refused, not served
/// with a path that proves another tree.
#[tokio::test]
async fn a_row_naming_another_tree_is_refused() {
    let resources = create_test_server_resources().await.unwrap();
    let records = Arc::new(memory_records());
    let shared = Arc::clone(&records);
    let log: Arc<dyn RecordLog> = shared;
    let signer = LocalSigner::random().unwrap();
    let checkpoint = cut(&records, &signer, receipt(1), 0).await;
    let forged = Checkpoint {
        root: Sha256::of(b"another tree"),
        ..checkpoint
    };
    record(&resources, receipt(1), &forged).await;

    let refused = handle_list_deletion_receipts(
        State(admin_context(&resources, Some(log))),
        Extension(super_admin()),
        Query(ReceiptPageQuery {
            after_seq: 0,
            limit: None,
        }),
    )
    .await;

    let Err(error) = refused else {
        panic!("bug: an anchor row naming another tree is served with an audit path");
    };
    assert!(
        error.to_string().contains("names a tree of"),
        "bug: the refusal does not name the row's mismatched tree: {error}"
    );
}

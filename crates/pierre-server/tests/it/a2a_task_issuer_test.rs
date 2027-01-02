// ABOUTME: An A2A task is served to the client that made it: a second app of the same athlete is told it does not exist
// ABOUTME: Every task method, with the creating app and Dravr's own apps allowed beside each denial, and rows recording no client

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#2196: one athlete, several connected applications.
//!
//! `a2a_cross_user_isolation_test` pins the line between two athletes. This
//! suite pins the line between two applications one athlete connected, and
//! between those and an A2A client the athlete registered. Each denial sits
//! beside the same call by a caller who must get through.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use dravr_tronc::dates::Timestamp;
use pierre_a2a::ClientRegistrationRequest;
use pierre_auth::auth::DelegatedGrant;
use pierre_auth::oauth2_server::first_party::WEB_CLIENT_ID;
use pierre_core::models::a2a::{
    user_task_key, A2APushNotificationConfig, A2ATask, TaskIssuer, MAX_PUSH_CONFIGS_PER_TASK,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use crate::a2a_cross_user_isolation_test::{a2a_router_from, assert_denied, rpc};
use crate::common;

/// The application that makes the tasks.
const APP: &str = "mcp_client_maker";
/// Another application the same athlete connected.
const OTHER_APP: &str = "mcp_client_other";
/// A read-only tool that needs no provider connection.
const HARMLESS_TOOL: &str = "get_connection_status";
/// The push config seeded on a task.
const CONFIG: &str = "cfg-seeded";

/// One athlete with two connected applications, a Dravr app, and an A2A
/// client they registered; each field a bearer.
struct Athlete {
    resources: Arc<ServerContext>,
    routes: Router,
    user_id: Uuid,
    app: String,
    other_app: String,
    dravr_app: String,
    machine: String,
    machine_client: String,
}

async fn athlete(email: &str) -> Athlete {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user, _session) = common::create_test_tenant(&resources, email).await.unwrap();
    let machine_client = resources
        .a2a
        .a2a_client_manager
        .register_client(
            ClientRegistrationRequest {
                name: "machine".to_owned(),
                description: "the athlete's registered client".to_owned(),
                capabilities: vec!["fitness-data-analysis".to_owned()],
                redirect_uris: Vec::new(),
                contact_email: email.to_owned(),
            },
            user.id,
        )
        .await
        .unwrap()
        .client_id;
    let tenant = resources
        .common
        .repos
        .tenants
        .list_for_user(user.id)
        .await
        .unwrap()
        .first()
        .map(|tenant| tenant.id.to_string());
    let scopes = ["fitness:read".to_owned(), "profile:read".to_owned()];
    let auth = &resources.auth;
    let user_token = |client_id: &str| {
        auth.auth_manager
            .generate_oauth_access_token(
                &auth.jwks_manager,
                &DelegatedGrant {
                    client_id,
                    scopes: &scopes,
                    audience: None,
                },
                &user.id,
                tenant.clone(),
            )
            .unwrap()
    };
    let machine = auth
        .auth_manager
        .generate_client_credentials_token(&auth.jwks_manager, &machine_client, &scopes, None, None)
        .unwrap();
    Athlete {
        app: user_token(APP),
        other_app: user_token(OTHER_APP),
        dravr_app: user_token(WEB_CLIENT_ID),
        machine,
        machine_client,
        routes: a2a_router_from(&resources),
        user_id: user.id,
        resources,
    }
}

impl Athlete {
    /// A submitted task filed under `key`, made with `issuer`.
    async fn seed(&self, key: &str, issuer: Option<&str>) -> String {
        let issuer = issuer.map(|client_id| TaskIssuer {
            client_id,
            grant_id: None,
        });
        self.resources
            .common
            .repos
            .a2a
            .create_task(
                key,
                None,
                "message",
                &json!({}),
                Some("ctx"),
                issuer.as_ref(),
            )
            .await
            .unwrap()
    }

    /// A submitted task `client_id` made with the athlete's grant.
    async fn seed_for(&self, client_id: &str) -> String {
        self.seed(&user_task_key(self.user_id), Some(client_id))
            .await
    }

    async fn stored(&self, id: &str) -> A2ATask {
        self.resources
            .common
            .repos
            .a2a
            .get_task(id)
            .await
            .unwrap()
            .expect("the task is stored")
    }

    async fn call(&self, bearer: &str, method: &str, params: Value) -> Value {
        rpc(&self.routes, bearer, method, params).await
    }

    /// Whether `bearer` reads the task with `GetTask`; a refusal must be the
    /// one an unknown id gets.
    async fn reads(&self, bearer: &str, id: &str) -> bool {
        let got = self.call(bearer, "GetTask", json!({ "id": id })).await;
        if got["result"]["id"] == id {
            return true;
        }
        assert_denied(&got, "GetTask");
        false
    }

    /// The ids `ListTasks` serves `bearer`, newest first.
    async fn lists(&self, bearer: &str) -> Vec<String> {
        let listed = self.call(bearer, "ListTasks", json!({})).await;
        listed["result"]["tasks"]
            .as_array()
            .unwrap_or_else(|| panic!("a task list: {listed}"))
            .iter()
            .map(|task| task["id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The status of opening the task's event stream over the REST binding.
    async fn subscribes(&self, bearer: &str, id: &str) -> StatusCode {
        self.routes
            .clone()
            .oneshot(
                Request::get(format!("/a2a/tasks/{id}:subscribe"))
                    .header("A2A-Version", "1.0")
                    .header("authorization", format!("Bearer {bearer}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }
}

/// A message calling [`HARMLESS_TOOL`], on `task` when one is named.
fn tool_message(task: Option<&str>) -> Value {
    let mut message = json!({
        "messageId": Uuid::new_v4().to_string(),
        "role": "ROLE_USER",
        "parts": [{ "data": { "tool_name": HARMLESS_TOOL, "parameters": {} } }],
    });
    if let Some(task) = task {
        message["taskId"] = json!(task);
    }
    json!({ "message": message })
}

#[tokio::test]
async fn a_task_records_the_app_that_made_it_and_is_filed_under_the_athlete() {
    let me = athlete("issuer-record@example.com").await;

    let sent = me.call(&me.app, "SendMessage", tool_message(None)).await;
    let id = sent["result"]["task"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a task: {sent}"));
    let stored = me.stored(id).await;
    assert_eq!(
        stored.issuer_client_id.as_deref(),
        Some(APP),
        "bug: the task does not record the app that made it"
    );
    assert_eq!(
        stored.client_id,
        user_task_key(me.user_id),
        "never under the client the athlete registered"
    );

    let sent = me
        .call(&me.machine, "SendMessage", tool_message(None))
        .await;
    let id = sent["result"]["task"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a task: {sent}"));
    let stored = me.stored(id).await;
    assert_eq!(
        stored.issuer_client_id.as_deref(),
        Some(me.machine_client.as_str()),
        "bug: the task does not record the machine client that made it"
    );
    assert_eq!(
        stored.client_id, me.machine_client,
        "bug: a machine client's task is not filed under the client"
    );
}

#[tokio::test]
async fn get_list_and_subscribe_serve_the_creating_app_and_not_a_second_one() {
    let me = athlete("issuer-reads@example.com").await;
    let mine = me.seed_for(APP).await;
    let theirs = me.seed_for(OTHER_APP).await;

    assert!(me.reads(&me.app, &mine).await, "the app that made it");
    assert!(!me.reads(&me.other_app, &mine).await, "a second app");
    assert!(me.reads(&me.other_app, &theirs).await, "its own");
    assert!(!me.reads(&me.app, &theirs).await, "and the other way");

    assert_eq!(
        me.lists(&me.app).await,
        vec![mine.clone()],
        "bug: an app does not list its own task alone"
    );
    assert_eq!(
        me.lists(&me.other_app).await,
        vec![theirs.clone()],
        "bug: the second app does not list its own task alone"
    );

    assert_eq!(
        me.subscribes(&me.app, &mine).await,
        StatusCode::OK,
        "bug: an app cannot subscribe to its own task"
    );
    assert_eq!(
        me.subscribes(&me.other_app, &mine).await,
        StatusCode::NOT_FOUND,
        "bug: a second app's subscription is not answered as an unknown task"
    );
}

/// The client is matched in the query, before the page is cut: newer tasks of
/// another app neither fill the page nor announce a next one.
#[tokio::test]
async fn a_page_is_cut_from_the_callers_own_tasks() {
    let me = athlete("issuer-page@example.com").await;
    let mine = me.seed_for(APP).await;
    for _ in 0..3 {
        me.seed_for(OTHER_APP).await;
    }

    let page = me
        .call(&me.app, "ListTasks", json!({ "pageSize": 1 }))
        .await;
    assert_eq!(page["result"]["tasks"][0]["id"], mine.as_str(), "{page}");
    assert_eq!(page["result"]["nextPageToken"], "", "{page}");

    let page = me
        .call(&me.other_app, "ListTasks", json!({ "pageSize": 1 }))
        .await;
    assert_eq!(page["result"]["nextPageToken"], "o1", "{page}");
}

#[tokio::test]
async fn cancel_and_continue_are_the_creating_apps_alone() {
    let me = athlete("issuer-writes@example.com").await;
    let to_cancel = me.seed_for(APP).await;
    let to_continue = me.seed_for(APP).await;

    let refused = me
        .call(&me.other_app, "CancelTask", json!({ "id": to_cancel }))
        .await;
    assert_denied(&refused, "CancelTask");
    let refused = me
        .call(
            &me.other_app,
            "SendMessage",
            tool_message(Some(&to_continue)),
        )
        .await;
    assert_denied(&refused, "SendMessage on a task");
    assert!(
        me.stored(&to_continue).await.history.is_none(),
        "the refused message is not on the task"
    );

    let canceled = me
        .call(&me.app, "CancelTask", json!({ "id": to_cancel }))
        .await;
    assert_eq!(
        canceled["result"]["status"]["state"], "TASK_STATE_CANCELED",
        "{canceled}"
    );
    let continued = me
        .call(&me.app, "SendMessage", tool_message(Some(&to_continue)))
        .await;
    assert_eq!(
        continued["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "{continued}"
    );
}

#[tokio::test]
async fn the_push_config_methods_are_the_creating_apps_alone() {
    let me = athlete("issuer-push@example.com").await;
    let task = me.seed_for(APP).await;
    let repo = &me.resources.common.repos.a2a;
    let now = Timestamp::now();
    repo.create_push_config(&A2APushNotificationConfig {
        config_id: CONFIG.to_owned(),
        task_id: task.clone(),
        url: "https://webhooks.example.com/a2a".to_owned(),
        token: None,
        auth_scheme: None,
        auth_credentials: None,
        created_at: now,
        updated_at: now,
    })
    .await
    .unwrap();

    let one = json!({ "taskId": task, "configId": CONFIG });
    for (method, params) in [
        (
            "CreateTaskPushNotificationConfig",
            json!({ "taskId": task, "config": { "url": "https://example.com/hook" } }),
        ),
        ("ListTaskPushNotificationConfigs", json!({ "taskId": task })),
        ("GetTaskPushNotificationConfig", one.clone()),
        ("DeleteTaskPushNotificationConfig", one.clone()),
    ] {
        let refused = me.call(&me.other_app, method, params).await;
        assert_denied(&refused, method);
    }
    assert_eq!(
        repo.list_push_configs(&task).await.unwrap().len(),
        1,
        "the refused calls neither added a config nor removed one"
    );

    let listed = me
        .call(
            &me.app,
            "ListTaskPushNotificationConfigs",
            json!({ "taskId": task }),
        )
        .await;
    assert_eq!(
        listed["result"]["configs"].as_array().map(Vec::len),
        Some(1),
        "{listed}"
    );
    let got = me
        .call(&me.app, "GetTaskPushNotificationConfig", one.clone())
        .await;
    assert!(got["error"].is_null(), "{got}");
    let deleted = me
        .call(&me.app, "DeleteTaskPushNotificationConfig", one)
        .await;
    assert!(deleted["error"].is_null(), "{deleted}");
    assert!(
        repo.list_push_configs(&task).await.unwrap().is_empty(),
        "bug: a deleted push configuration is still stored"
    );
}

/// The most a task may hold is refused by name on both ways a client adds
/// one, and replacing a config the task holds still works there.
#[tokio::test]
async fn a_full_task_refuses_another_push_config_and_still_replaces_one() {
    let me = athlete("issuer-push-cap@example.com").await;
    let task = me.seed_for(APP).await;
    // A literal public address, so admitting it looks no name up.
    let config = |id: &str| json!({ "id": id, "url": "https://93.184.216.34/hook" });
    let most = usize::from(MAX_PUSH_CONFIGS_PER_TASK);
    for place in 0..most {
        let created = me
            .call(
                &me.app,
                "CreateTaskPushNotificationConfig",
                json!({ "taskId": task, "config": config(&format!("cfg-{place}")) }),
            )
            .await;
        assert!(created["error"].is_null(), "{created}");
    }

    let refused = me
        .call(
            &me.app,
            "CreateTaskPushNotificationConfig",
            json!({ "taskId": task, "config": config("cfg-over") }),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    let mut send = tool_message(Some(&task));
    send["configuration"] = json!({ "pushNotificationConfig": config("cfg-inline") });
    let refused = me.call(&me.app, "SendMessage", send).await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");

    let replaced = me
        .call(
            &me.app,
            "CreateTaskPushNotificationConfig",
            json!({ "taskId": task, "config": config("cfg-0") }),
        )
        .await;
    assert!(
        replaced["error"].is_null(),
        "bug: a full task refuses to replace a config it holds: {replaced}"
    );
    assert_eq!(
        me.resources
            .common
            .repos
            .a2a
            .list_push_configs(&task)
            .await
            .unwrap()
            .len(),
        most,
        "bug: a refused config was stored"
    );
}

/// A send whose inline push address is refused opens no task.
#[tokio::test]
async fn a_send_with_a_refused_push_address_leaves_no_task() {
    let me = athlete("issuer-push-refused@example.com").await;
    let mut send = tool_message(None);
    send["configuration"] = json!({
        "pushNotificationConfig": { "url": "http://127.0.0.1:9/hook" }
    });
    for method in ["SendMessage", "SendStreamingMessage"] {
        let refused = me.call(&me.app, method, send.clone()).await;
        assert_eq!(refused["error"]["code"], -32602, "{method}: {refused}");
    }
    assert!(
        me.lists(&me.app).await.is_empty(),
        "bug: a refused send left a task open"
    );
}

/// A client-credentials token and the athlete's connected apps are separate
/// clients: neither reads the other's tasks, and each reads its own.
#[tokio::test]
async fn a_registered_client_and_a_connected_app_do_not_read_each_others_tasks() {
    let me = athlete("issuer-machine@example.com").await;
    let sent = me.call(&me.app, "SendMessage", tool_message(None)).await;
    let apps = sent["result"]["task"]["id"].as_str().unwrap().to_owned();
    let sent = me
        .call(&me.machine, "SendMessage", tool_message(None))
        .await;
    let machines = sent["result"]["task"]["id"].as_str().unwrap().to_owned();

    assert!(
        !me.reads(&me.machine, &apps).await,
        "bug: the machine client reads the app's task"
    );
    assert!(
        !me.reads(&me.app, &machines).await,
        "bug: the app reads the machine client's task"
    );
    assert!(
        me.reads(&me.app, &apps).await,
        "bug: the app lost its own task"
    );
    assert!(
        me.reads(&me.machine, &machines).await,
        "bug: the machine client lost its own task"
    );
    assert_eq!(
        me.lists(&me.machine).await,
        vec![machines.clone()],
        "bug: the machine client does not list its own task alone"
    );
    assert_eq!(
        me.lists(&me.app).await,
        vec![apps.clone()],
        "bug: the app does not list its own task alone"
    );

    let both = me.lists(&me.dravr_app).await;
    assert!(
        both.contains(&apps) && both.contains(&machines),
        "Dravr's own app shows the athlete both: {both:?}"
    );
}

/// A row from before the client was recorded: whose it was cannot be told, so
/// no third party reads it, under whichever key it was filed, and the athlete
/// still does in Dravr's own app.
#[tokio::test]
async fn a_task_recording_no_client_is_read_by_dravrs_own_apps_alone() {
    let me = athlete("issuer-legacy@example.com").await;
    let under_athlete = me.seed(&user_task_key(me.user_id), None).await;
    let under_client = me.seed(&me.machine_client, None).await;

    for id in [&under_athlete, &under_client] {
        for bearer in [&me.app, &me.other_app, &me.machine] {
            assert!(!me.reads(bearer, id).await, "a third party read {id}");
        }
        assert!(me.reads(&me.dravr_app, id).await, "the athlete lost {id}");
    }
    for bearer in [&me.app, &me.other_app, &me.machine] {
        assert!(
            me.lists(bearer).await.is_empty(),
            "bug: a third party lists a task recording no client"
        );
    }
    assert_eq!(
        me.lists(&me.dravr_app).await.len(),
        2,
        "bug: Dravr's own app does not list both tasks"
    );
}

// ABOUTME: HTTP tests for /api/admin/feedback — what athletes told the team, as an admin reads it back
// ABOUTME: Both kinds in one paged list, whole items, tenant scope, refusals, the screenshot and the cross-tenant audit row (carnet#2203)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::slice;
use std::sync::Arc;

use axum::Router;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use common::{create_test_server_resources, generate_test_token};
use dravr_tronc::dates::{Elapsed, Timestamp};
use helpers::axum_test::AxumTestRequest;
use pierre_core::models::{
    AddMessageParams, Tenant, TenantId, UpsertMessageFeedbackParams, User, UserStatus,
};
use pierre_core::permissions::UserRole;
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::{
    AuditEventFilter, AuditEventRecord, FeedbackAbout, FeedbackWriter, NewFeedbackMessage,
};
use pierre_mcp_server::constants::system_config::STARTER_MONTHLY_LIMIT;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::feedback::FeedbackRoutes;
use pierre_routes_admin::{AdminApiContext, AdminApiContextInit, AdminRoutes};
use pierre_test_support::account::accept_current_terms;
use serde_json::{json, Value};
use uuid::Uuid;

const LIST: &str = "/api/admin/feedback";

struct Athlete {
    user_id: Uuid,
    tenant_id: TenantId,
    auth: String,
}

struct Fixture {
    resources: Arc<ServerContext>,
    router: Router,
    admin: Athlete,
}

fn admin_router(resources: &Arc<ServerContext>) -> Router {
    let mut context = AdminApiContext::new(AdminApiContextInit {
        database: resources.agent.database.clone(),
        repos: resources.common.repos.clone(),
        jwt_secret: resources.auth.admin_jwt_secret.to_string(),
        auth_manager: resources.auth.auth_manager.clone(),
        jwks_manager: resources.auth.jwks_manager.clone(),
        admin_api_key_monthly_limit: STARTER_MONTHLY_LIMIT,
        harness_config_registry: resources.fitness.harness_config_registry.clone(),
        guardian_config_registry: resources.fitness.guardian_config_registry.clone(),
        prompt_registry: resources.mcp.prompt_registry.clone(),
        tool_description_registry: resources.mcp.tool_description_registry.clone(),
        evidence_registry: resources.mcp.evidence_registry.clone(),
        messaging_strings_registry: resources.mcp.messaging_strings_registry.clone(),
        cageux_config_registry: resources.fitness.cageux_config_registry.clone(),
        persona_contract_registry: resources.fitness.persona_contract_registry.clone(),
        training_catalogue_registry: resources.mcp.training_catalogue_registry.clone(),
        contremaitre_config: None,
        app_behavior: resources.common.config.app_behavior.clone(),
    });
    context.originals = Some(Arc::clone(&resources.common.originals));
    AdminRoutes::cookie_admin_routes::<ServerContext>(context, resources)
}

/// An account of `role` that owns a tenant of its own.
async fn account(resources: &Arc<ServerContext>, email: &str, role: UserRole) -> Athlete {
    let password_hash = bcrypt::hash("password123", 4).unwrap();
    let mut user = User::new(email.to_owned(), password_hash, None);
    user.role = role;
    user.user_status = UserStatus::Active;
    user.approved_by = Some(user.id);
    user.approved_at = Some(Timestamp::now());
    let repos = &resources.common.repos;
    repos.users.create(&user).await.unwrap();
    accept_current_terms(repos, user.id).await.unwrap();
    let tenant_id = TenantId::generate();
    repos
        .tenants
        .create(&Tenant {
            id: tenant_id,
            name: format!("Workspace of {email}"),
            slug: format!("tenant-{tenant_id}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user.id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    repos
        .users
        .update_tenant_id(user.id, tenant_id)
        .await
        .unwrap();
    let auth = format!("Bearer {}", generate_test_token(resources, &user).await);
    Athlete {
        user_id: user.id,
        tenant_id,
        auth,
    }
}

async fn fixture() -> Fixture {
    common::init_server_config();
    let resources = create_test_server_resources().await.unwrap();
    let admin = account(&resources, "feedback-admin@example.com", UserRole::Admin).await;
    let router = admin_router(&resources).merge(FeedbackRoutes::routes(Arc::clone(&resources)));
    Fixture {
        resources,
        router,
        admin,
    }
}

impl Fixture {
    async fn athlete(&self, email: &str) -> Athlete {
        account(&self.resources, email, UserRole::User).await
    }

    async fn get_as(&self, auth: &str, path: &str) -> (u16, Value) {
        let response = AxumTestRequest::get(path)
            .header("authorization", auth)
            .send(self.router.clone())
            .await;
        let status = response.status();
        let body = if status == 200 {
            response.json()
        } else {
            Value::Null
        };
        (status, body)
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.get_as(&self.admin.auth, path).await;
        assert_eq!(status, 200, "bug: an admin reads {path}");
        body
    }

    /// One reply from an agent in `owner`'s own conversation.
    async fn reply(&self, owner: &Athlete, content: &str, channel: Option<&str>) -> FeedbackAbout {
        self.chat_message(owner, "assistant", content, channel)
            .await
    }

    /// One message of `role` in a conversation of `owner`'s own.
    async fn chat_message(
        &self,
        owner: &Athlete,
        role: &str,
        content: &str,
        channel: Option<&str>,
    ) -> FeedbackAbout {
        let chat = &self.resources.common.repos.chat;
        let owner_id = owner.user_id.to_string();
        let conversation = chat
            .create_conversation(&owner_id, owner.tenant_id, "Thread", "gemini", None, None)
            .await
            .unwrap();
        let message = chat
            .add_message(&AddMessageParams {
                tenant_id: owner.tenant_id,
                conversation_id: &conversation.id,
                user_id: &owner_id,
                role,
                content,
                token_count: None,
                finish_reason: Some("stop"),
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: channel,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
        FeedbackAbout {
            conversation_id: conversation.id,
            message_id: message.id,
        }
    }

    /// Rate `reply` as its athlete and return the rating's id.
    async fn rate(
        &self,
        owner: &Athlete,
        reply: &FeedbackAbout,
        rating: &str,
        comment: Option<&str>,
    ) -> String {
        self.resources
            .common
            .repos
            .chat
            .upsert_message_feedback(&UpsertMessageFeedbackParams {
                tenant_id: owner.tenant_id,
                conversation_id: &reply.conversation_id,
                message_id: &reply.message_id,
                user_id: &owner.user_id.to_string(),
                rating,
                comment,
            })
            .await
            .unwrap()
            .id
    }

    /// Store a message in `owner`'s feedback thread and return its id.
    async fn write(
        &self,
        owner: &Athlete,
        writer: FeedbackWriter<'_>,
        body: &str,
        about: Option<&FeedbackAbout>,
        at: Timestamp,
    ) -> String {
        self.resources
            .common
            .repos
            .feedback_messages
            .insert_feedback_message(&NewFeedbackMessage {
                tenant_id: owner.tenant_id,
                user_id: owner.user_id,
                writer,
                body,
                screen: Some("/home"),
                app_version: Some("1.2.3"),
                locale: Some("fr"),
                about,
                image: None,
                image_keyed: false,
                at,
            })
            .await
            .unwrap()
            .id
    }

    async fn audit_rows(&self) -> Vec<AuditEventRecord> {
        self.resources
            .common
            .repos
            .admin_audit
            .list(
                &AuditEventFilter {
                    tenant_id: None,
                    before: None,
                    before_id: None,
                    action_prefix: Some("athlete_feedback.".to_owned()),
                    outcome: None,
                    actor_user_id: None,
                },
                50,
            )
            .await
            .unwrap()
    }
}

const TEAM: FeedbackWriter<'static> = FeedbackWriter::Team {
    slack_user_id: "U0TEAM",
};

fn ids(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn both_kinds_come_back_as_one_list_and_every_page_boundary_holds() {
    let fx = fixture().await;
    let a = fx.athlete("pages@example.com").await;
    let now = Timestamp::now();
    let mut given = Vec::new();
    // Ratings are stamped as they are stored, so messages are placed around
    // them: two older, one sharing nothing, one newer.
    for (age, body) in [(120, "older"), (60, "old")] {
        given.push(
            fx.write(
                &a,
                FeedbackWriter::Athlete,
                body,
                None,
                now - Elapsed::seconds(age),
            )
            .await,
        );
    }
    for rating in ["up", "down"] {
        let reply = fx.reply(&a, "You rode 9 h this week.", None).await;
        given.push(fx.rate(&a, &reply, rating, None).await);
    }
    given.push(
        fx.write(
            &a,
            FeedbackWriter::Athlete,
            "newest",
            None,
            Timestamp::now() + Elapsed::seconds(60),
        )
        .await,
    );
    // A team reply is no athlete's feedback, so it is never a row.
    fx.write(&a, TEAM, "Thanks!", None, now - Elapsed::seconds(30))
        .await;
    given.reverse();

    assert_eq!(
        ids(&fx.get(LIST).await),
        given,
        "bug: newest first, both kinds"
    );

    for limit in 1..=5 {
        let mut read = Vec::new();
        let mut path = format!("{LIST}?limit={limit}");
        loop {
            let page = fx.get(&path).await;
            let rows = ids(&page);
            assert!(rows.len() <= limit, "bug: a page holds its limit");
            read.extend(rows);
            let Some(next) = page["next"].as_object() else {
                break;
            };
            path = format!(
                "{LIST}?limit={limit}&before={}&before_id={}",
                next["before"].as_str().unwrap().replace('+', "%2B"),
                next["before_id"].as_str().unwrap()
            );
        }
        assert_eq!(read, given, "bug: pages of {limit} skip or repeat a row");
    }

    let (status, _) = fx
        .get_as(&fx.admin.auth, &format!("{LIST}?before_id=x"))
        .await;
    assert_eq!(status, 400, "bug: half a cursor names no place");
}

#[tokio::test]
async fn the_filters_keep_a_kind_a_rating_or_an_athlete() {
    let fx = fixture().await;
    let a = fx.athlete("first_rider@example.com").await;
    let b = fx.athlete("second@example.com").await;
    let reply = fx.reply(&a, "Rest today.", None).await;
    let up = fx.rate(&a, &reply, "up", None).await;
    let reply = fx.reply(&b, "Ride hard today.", None).await;
    let down = fx.rate(&b, &reply, "down", Some("Too hard")).await;
    let message = fx
        .write(
            &b,
            FeedbackWriter::Athlete,
            "The app is slow",
            None,
            Timestamp::now() + Elapsed::seconds(5),
        )
        .await;

    for (query, expected) in [
        ("show=up", vec![up.clone()]),
        ("show=down", vec![down.clone()]),
        ("show=message", vec![message.clone()]),
        ("athlete=FIRST_", vec![up]),
        ("athlete=second%40", vec![message, down]),
        ("athlete=firstXrider", vec![]),
    ] {
        assert_eq!(
            ids(&fx.get(&format!("{LIST}?{query}")).await),
            expected,
            "bug: {query}"
        );
    }
    let (status, _) = fx.get_as(&fx.admin.auth, &format!("{LIST}?show=all")).await;
    assert_eq!(
        status, 400,
        "bug: an unknown filter is refused, not ignored"
    );
}

#[tokio::test]
async fn a_rating_is_read_with_the_one_reply_it_is_about() {
    let fx = fixture().await;
    let a = fx.athlete("rating@example.com").await;
    let long = "é".repeat(900);
    let reply = fx.reply(&a, &long, Some("telegram")).await;
    let id = fx.rate(&a, &reply, "down", Some("Too long")).await;
    let row = &fx.get(LIST).await["items"][0];
    assert_eq!(
        row["reply"].as_str().unwrap().chars().count(),
        400,
        "bug: a list row cuts the reply, on characters"
    );
    assert_eq!(
        row["replied"], false,
        "bug: the team has not written back yet"
    );

    fx.write(&a, TEAM, "We cut it", Some(&reply), Timestamp::now())
        .await;
    fx.write(&a, TEAM, "About something else", None, Timestamp::now())
        .await;

    let item = fx.get(&format!("{LIST}/rating/{id}")).await;
    assert_eq!(item["reply"], long, "bug: the item carries the reply whole");
    assert_eq!(item["rating"], "down", "bug: the rating as given");
    assert_eq!(item["words"], "Too long", "bug: the reason as written");
    assert_eq!(
        item["channel"], "telegram",
        "bug: the channel the reply went out on"
    );
    assert_eq!(
        item["message_id"], reply.message_id,
        "bug: the reply the rating names"
    );
    assert_eq!(
        item["replied"], true,
        "bug: a team message about the reply answers it"
    );
    let bodies: Vec<&str> = item["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["We cut it"], "bug: only replies about this reply");
    assert!(
        !item.to_string().contains("U0TEAM"),
        "bug: the replier's Slack id is not on the wire"
    );
}

#[tokio::test]
async fn a_list_row_cuts_a_message_and_its_reply_and_the_item_carries_both_whole() {
    let fx = fixture().await;
    let a = fx.athlete("long@example.com").await;
    let (words, reply) = ("é".repeat(900), "ü".repeat(900));
    let about = fx.reply(&a, &reply, Some("web")).await;
    let id = fx
        .write(
            &a,
            FeedbackWriter::Athlete,
            &words,
            Some(&about),
            Timestamp::now(),
        )
        .await;

    let row = &fx.get(LIST).await["items"][0];
    let item = fx.get(&format!("{LIST}/message/{id}")).await;
    for (field, whole) in [("words", &words), ("reply", &reply)] {
        assert_eq!(
            row[field].as_str().unwrap().chars().count(),
            400,
            "bug: a list row cuts {field}, on characters"
        );
        assert_eq!(
            item[field].as_str(),
            Some(whole.as_str()),
            "bug: the item carries {field} whole"
        );
    }
}

#[tokio::test]
async fn a_rating_on_a_persons_own_message_quotes_nothing() {
    let fx = fixture().await;
    let a = fx.athlete("own-words@example.com").await;
    let written = fx.chat_message(&a, "user", "My knee hurts", None).await;
    let id = fx.rate(&a, &written, "up", None).await;

    let row = &fx.get(LIST).await["items"][0];
    assert_eq!(row["id"], id, "bug: the rating is still listed");
    let item = fx.get(&format!("{LIST}/rating/{id}")).await;
    for read in [row, &item] {
        assert_eq!(
            read["reply"],
            Value::Null,
            "bug: only an agent's reply is shown, never what a person wrote in a chat"
        );
    }
}

#[tokio::test]
async fn a_message_is_read_with_what_followed_it() {
    let fx = fixture().await;
    let a = fx.athlete("message@example.com").await;
    let now = Timestamp::now();
    fx.write(&a, TEAM, "Before it", None, now - Elapsed::seconds(60))
        .await;
    let id = fx
        .write(&a, FeedbackWriter::Athlete, "It crashed", None, now)
        .await;
    assert_eq!(
        fx.get(LIST).await["items"][0]["replied"],
        false,
        "bug: a reply sent before the message does not answer it"
    );
    fx.write(&a, TEAM, "Fixed", None, now + Elapsed::seconds(60))
        .await;
    fx.write(
        &a,
        FeedbackWriter::Athlete,
        "Thanks",
        None,
        now + Elapsed::seconds(90),
    )
    .await;

    let item = fx.get(&format!("{LIST}/message/{id}")).await;
    assert_eq!(item["words"], "It crashed", "bug: the message as written");
    assert_eq!(
        item["screen"], "/home",
        "bug: the screen it was written from"
    );
    assert_eq!(item["app_version"], "1.2.3", "bug: the build that sent it");
    assert_eq!(item["locale"], "fr", "bug: the language that sent it");
    assert_eq!(
        item["reply"],
        Value::Null,
        "bug: a message about no reply quotes none"
    );
    let lines: Vec<(&str, &str)> = item["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["author"].as_str().unwrap(), r["body"].as_str().unwrap()))
        .collect();
    assert_eq!(
        lines,
        [("team", "Fixed"), ("athlete", "Thanks")],
        "bug: what followed, oldest first"
    );
}

#[tokio::test]
async fn an_item_that_is_gone_or_of_another_kind_is_not_found() {
    let fx = fixture().await;
    let a = fx.athlete("gone@example.com").await;
    let reply = fx.reply(&a, "Rest.", None).await;
    let rating = fx.rate(&a, &reply, "up", None).await;
    let team = fx.write(&a, TEAM, "Hello", None, Timestamp::now()).await;
    for path in [
        format!("message/{rating}"),
        format!("message/{team}"),
        format!("thread/{rating}"),
        format!("rating/{}", Uuid::new_v4()),
    ] {
        let (status, _) = fx.get_as(&fx.admin.auth, &format!("{LIST}/{path}")).await;
        assert_eq!(status, 404, "bug: {path}");
    }
}

#[tokio::test]
async fn a_picked_tenant_holds_for_the_list_and_for_one_item() {
    let fx = fixture().await;
    let a = fx.athlete("tenant-a@example.com").await;
    let b = fx.athlete("tenant-b@example.com").await;
    let reply = fx.reply(&a, "Rest.", None).await;
    let rating = fx.rate(&a, &reply, "up", None).await;
    let message = fx
        .write(&b, FeedbackWriter::Athlete, "Hi", None, Timestamp::now())
        .await;

    for (tenant, expected) in [(a.tenant_id, &rating), (b.tenant_id, &message)] {
        let body = fx.get(&format!("{LIST}?tenant_id={tenant}")).await;
        assert_eq!(
            ids(&body),
            slice::from_ref(expected),
            "bug: one tenant's rows only"
        );
        assert_eq!(
            body["scope"],
            json!({ "kind": "tenant", "tenant_id": tenant.to_string() }),
            "bug: the answer states the tenant it covered"
        );
    }
    for (kind, id, own, other) in [
        ("rating", &rating, a.tenant_id, b.tenant_id),
        ("message", &message, b.tenant_id, a.tenant_id),
    ] {
        for (tenant, expected) in [(own, 200), (other, 404)] {
            let (status, _) = fx
                .get_as(
                    &fx.admin.auth,
                    &format!("{LIST}/{kind}/{id}?tenant_id={tenant}"),
                )
                .await;
            assert_eq!(status, expected, "bug: {kind} read in tenant {tenant}");
        }
    }
}

#[tokio::test]
async fn no_one_but_an_admin_reads_feedback() {
    let fx = fixture().await;
    let a = fx.athlete("not-admin@example.com").await;
    let id = fx
        .write(&a, FeedbackWriter::Athlete, "Mine", None, Timestamp::now())
        .await;
    for path in [
        LIST.to_owned(),
        format!("{LIST}?tenant_id={}", a.tenant_id),
        format!("{LIST}/message/{id}"),
        format!("{LIST}/message/{id}/image"),
    ] {
        let (status, _) = fx.get_as(&a.auth, &path).await;
        assert_eq!(status, 403, "bug: an athlete is refused {path}");
        let anonymous = AxumTestRequest::get(&path)
            .send(fx.router.clone())
            .await
            .status();
        assert_eq!(anonymous, 401, "bug: no session is refused {path}");
    }
    assert!(fx.audit_rows().await.is_empty(), "bug: nothing was read");
}

#[tokio::test]
async fn reading_another_tenants_feedback_is_on_the_trail() {
    let fx = fixture().await;
    let a = fx.athlete("audited@example.com").await;
    let id = fx
        .write(
            &a,
            FeedbackWriter::Athlete,
            "Secret",
            None,
            Timestamp::now(),
        )
        .await;

    fx.get(&format!("{LIST}?tenant_id={}", fx.admin.tenant_id))
        .await;
    assert!(
        fx.audit_rows().await.is_empty(),
        "bug: an admin's own tenant is no cross-tenant read"
    );

    fx.get(LIST).await;
    fx.get(LIST).await;
    let rows = fx.audit_rows().await;
    assert_eq!(
        rows.len(),
        1,
        "bug: one row, however often the list refetches"
    );
    assert_eq!(
        rows[0].action, "athlete_feedback.read_cross_tenant",
        "bug: the read has its own action key"
    );
    assert_eq!(
        rows[0].metadata["route"], LIST,
        "bug: the row names the route read"
    );

    fx.get(&format!("{LIST}/message/{id}")).await;
    let rows = fx.audit_rows().await;
    assert_eq!(rows.len(), 2, "bug: opening an item is its own read");
    assert_eq!(
        rows[0].metadata["target"]["scope"],
        json!({ "kind": "tenant", "tenant_id": a.tenant_id.to_string() }),
        "bug: the row names the tenant the item was read from"
    );
    assert!(
        !rows[0].metadata.to_string().contains("Secret"),
        "bug: the trail never quotes the athlete"
    );
}

#[tokio::test]
async fn an_admin_sees_the_screenshot_a_message_carries() {
    let png: &[u8] = b"\x89PNG\r\n\x1a\nnot a real picture, but a PNG by its header";
    let fx = fixture().await;
    let a = fx.athlete("screenshot@example.com").await;
    let created: Value = AxumTestRequest::post("/api/me/feedback")
        .header("authorization", &a.auth)
        .json(&json!({ "body": "", "image": { "media_type": "image/png", "data": STANDARD.encode(png) } }))
        .send(fx.router.clone())
        .await
        .json();
    let id = created["message"]["id"].as_str().unwrap();
    let row = &fx.get(LIST).await["items"][0];
    assert_eq!(
        row["has_image"], true,
        "bug: the row says a screenshot came"
    );
    assert_eq!(row["words"], Value::Null, "bug: no words came with it");

    let image = AxumTestRequest::get(&format!("{LIST}/message/{id}/image"))
        .header("authorization", &fx.admin.auth)
        .send(fx.router.clone())
        .await;
    assert_eq!(image.status(), 200, "bug: an admin reads the screenshot");
    assert_eq!(
        image.header("content-type"),
        Some("image/png"),
        "bug: served as the type it was kept as"
    );
    assert_eq!(
        image.header("x-content-type-options"),
        Some("nosniff"),
        "bug: a browser must not guess another type"
    );
    assert_eq!(
        image.bytes().as_slice(),
        png,
        "bug: the bytes as the athlete sent them"
    );

    let plain = fx
        .write(&a, FeedbackWriter::Athlete, "Words", None, Timestamp::now())
        .await;
    let (status, _) = fx
        .get_as(&fx.admin.auth, &format!("{LIST}/message/{plain}/image"))
        .await;
    assert_eq!(status, 404, "bug: a message without one has none to show");
}

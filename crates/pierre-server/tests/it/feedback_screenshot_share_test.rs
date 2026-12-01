// ABOUTME: The feedback screenshot's Slack upload has finished by the time the feedback request answers (carnet#1352)
// ABOUTME: Drives POST /api/me/feedback with an image against a loopback Slack that records each step of the external upload
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! An athlete's screenshot is shared into the feedback room with Slack's
//! external upload: reserve a URL, post the bytes to it, complete the
//! upload into the room. Under Cloud Run `cpu_idle` an instance has no CPU
//! once the request answers, so the whole upload runs inside the feedback
//! request. This pins that all three steps reached Slack before the 201.

#[cfg(feature = "client-messaging")]
mod feedback_screenshot_share {
    use std::sync::{Arc, Mutex, PoisonError};

    use axum::extract::{Request, State};
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    use dravr_canot::channel::MessagingChannel;
    use dravr_canot::error::MessagingResult;
    use dravr_contremaitre::config::NOTIFY_ROUTING_YAML;
    use pierre_contremaitre::notify_routing::NOTIFY_ROUTING_PROVIDER;
    use pierre_core::models::messaging::ChannelType;
    use pierre_mcp_server::routes::feedback::FeedbackRoutes;
    use pierre_services::channel_adapters::ChannelAdapterFactory;
    use secrecy::SecretString;
    use serde_json::{json, Value};
    use serial_test::serial;
    use tokio::net::TcpListener;

    use crate::common::{
        create_test_server_resources_with_config_on_adapters, create_test_user_with_plan,
        generate_test_token, test_server_config,
    };
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::offline_channel::OfflineSendAdapters;

    const FEEDBACK_ROOM: &str = "C0SCREENSHOTS";

    /// The smallest bytes a PNG's own header marks as one.
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot a real picture, but a PNG by its header";

    /// Route `feedback.recorded` to [`FEEDBACK_ROOM`] for one test, and put
    /// the pinned table back when it ends.
    struct FeedbackRoom;

    impl FeedbackRoom {
        fn routed() -> Self {
            NOTIFY_ROUTING_PROVIDER
                .reload(&format!(
                    "version: 1\ndefaults:\n  channel: \"C0DEFAULT\"\nevents:\n  \
                     feedback.recorded:\n    channel: \"{FEEDBACK_ROOM}\"\n"
                ))
                .expect("the feedback routing table parses");
            Self
        }
    }

    impl Drop for FeedbackRoom {
        fn drop(&mut self) {
            NOTIFY_ROUTING_PROVIDER
                .reload(NOTIFY_ROUTING_YAML)
                .expect("the pinned routing rules parse");
        }
    }

    /// The paths a loopback Slack was asked, in arrival order.
    type Asked = Arc<Mutex<Vec<String>>>;

    /// A loopback Slack Web API that takes the external upload: the
    /// reservation names an upload URL on this same origin, the bytes and the
    /// completion are accepted. Returns its origin and the paths it was asked.
    async fn slack_taking_uploads() -> (String, Asked) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let asked = Asked::default();
        let answer = |state: State<(String, Asked)>, request: Request| async move {
            let State((origin, asked)) = state;
            let path = request.uri().path().to_owned();
            asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(path.clone());
            if path == "/api/files.getUploadURLExternal" {
                Json(
                    json!({ "ok": true, "upload_url": format!("{origin}/upload/F1"), "file_id": "F1" }),
                )
            } else {
                Json(json!({ "ok": true }))
            }
        };
        let app = Router::new()
            .route("/api/files.getUploadURLExternal", post(answer))
            .route("/upload/F1", post(answer))
            .route("/api/files.completeUploadExternal", post(answer))
            .with_state((origin.clone(), Arc::clone(&asked)));
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (origin, asked)
    }

    /// The offline factory, with the server's own Slack calls at `origin`.
    struct OpsSlackAt {
        origin: String,
        offline: OfflineSendAdapters,
    }

    impl ChannelAdapterFactory for OpsSlackAt {
        fn build(
            &self,
            channel_type: ChannelType,
            config: &Value,
        ) -> MessagingResult<Arc<dyn MessagingChannel>> {
            self.offline.build(channel_type, config)
        }

        fn status_api_base(&self) -> Option<String> {
            self.offline.status_api_base()
        }

        fn destination_api_base(&self, channel_type: ChannelType) -> Option<String> {
            if channel_type == ChannelType::Slack {
                Some(self.origin.clone())
            } else {
                self.offline.destination_api_base(channel_type)
            }
        }

        fn discord_gateway_url(&self) -> Option<String> {
            self.offline.discord_gateway_url()
        }
    }

    /// The test runs on one thread, so an upload spawned to run after the
    /// response instead of awaited inside it would not have reached Slack
    /// when the request answers.
    #[tokio::test]
    #[serial]
    async fn the_screenshot_upload_has_finished_when_the_feedback_request_answers() {
        let (origin, asked) = slack_taking_uploads().await;
        let mut config = test_server_config();
        config.webhooks.slack_bot_token = Some(SecretString::from("xoxb-feedback-screenshot"));
        let resources = create_test_server_resources_with_config_on_adapters(
            config,
            Arc::new(OpsSlackAt {
                origin,
                offline: OfflineSendAdapters::default(),
            }),
        )
        .await
        .unwrap();
        let _room = FeedbackRoom::routed();
        let (_, user, _) = create_test_user_with_plan(
            &resources.agent.database,
            "feedback-screenshot-share@example.com",
            "starter",
        )
        .await
        .unwrap();
        let token = generate_test_token(&resources, &user).await;

        let response = AxumTestRequest::post("/api/me/feedback")
            .header("Authorization", &format!("Bearer {token}"))
            .json(&json!({
                "body": "The week view skips my ride",
                "image": { "media_type": "image/png", "data": STANDARD.encode(PNG) }
            }))
            .send(FeedbackRoutes::routes(Arc::clone(&resources)))
            .await;

        assert_eq!(
            response.status_code(),
            StatusCode::CREATED,
            "bug: feedback with a screenshot is not accepted"
        );
        let asked = asked.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            asked,
            [
                "/api/files.getUploadURLExternal",
                "/upload/F1",
                "/api/files.completeUploadExternal",
            ],
            "bug: the screenshot upload had not finished when the feedback request answered"
        );
    }
}

// ABOUTME: GET /.well-known/apple-app-site-association — the universal links the iOS app claims on app.dravr.ai
// ABOUTME: Claims only an athlete's room (`/#home/athlete/*`), the link the coach's morning brief carries (carnet#2062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The Apple App Site Association document (carnet#2062).
//!
//! The coach's morning brief links each athlete it lists to their room on the
//! web, `{frontend_url}/#home/athlete/<id>`. Served here, the document lets
//! iOS hand that link to Dravr's app when it is installed, instead of
//! Safari; the web keeps working for everyone else.
//!
//! The room is a fragment URL, so the claim is a `components` entry matching
//! the path `/` and the fragment [`ATHLETE_ROOM_FRAGMENT_PREFIX`]`*`, never a
//! path. Nothing else on the host is claimed. The app id is composed from
//! the iOS app's own team and bundle constants, never a copy of them.
//!
//! nginx forwards every `/.well-known/` path to this server, whatever the
//! host (`docker/images/frontend/nginx.conf`), and the service worker never
//! answers one, so the document is served on app.dravr.ai as JSON, with no
//! redirect, as Apple's fetcher requires.

use axum::{routing::get, Json, Router};
use pierre_auth::oauth2_server::first_party::{MOBILE_BUNDLE_ID, MOBILE_TEAM_ID};
use serde_json::{json, Value};

/// Where Apple's fetcher reads the document.
pub const APPLE_APP_SITE_ASSOCIATION_PATH: &str = "/.well-known/apple-app-site-association";

/// The hash route of an athlete's room in a coach's Home, before the
/// athlete's id: what the brief's links open and what the iOS app claims.
pub const ATHLETE_ROOM_FRAGMENT_PREFIX: &str = "home/athlete/";

/// Router for the association document.
#[derive(Debug)]
pub struct AppSiteAssociationRoutes;

impl AppSiteAssociationRoutes {
    /// Mount `GET /.well-known/apple-app-site-association`.
    ///
    /// Takes no server state: every byte it serves is compiled in.
    pub fn routes() -> Router {
        Router::new().route(APPLE_APP_SITE_ASSOCIATION_PATH, get(association))
    }
}

/// Serve the document as `application/json`.
async fn association() -> Json<Value> {
    Json(document())
}

/// The document: one app, one claimed URL shape.
#[must_use]
pub fn document() -> Value {
    json!({
        "applinks": {
            "details": [{
                "appIDs": [format!("{MOBILE_TEAM_ID}.{MOBILE_BUNDLE_ID}")],
                "components": [{
                    "/": "/",
                    "#": format!("{ATHLETE_ROOM_FRAGMENT_PREFIX}*"),
                    "comment": "An athlete's room, as the coach's morning brief links it"
                }]
            }]
        }
    })
}

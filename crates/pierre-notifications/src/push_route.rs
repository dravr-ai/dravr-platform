// ABOUTME: The routing fields a push carries so that a tap opens where the feed's row would
// ABOUTME: Only the route's screen, action and id and the athlete's id leave the server, never a name
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use crate::{PushOptions, SubjectAthlete};

/// The route keys a product event's push carries as routing fields when its
/// route sets them as strings: where tapping the notification opens, as the
/// feed's own `data` names it.
const PUSH_ROUTE_FIELDS: [&str; 3] = ["screen", "action", "id"];

/// The push routing field naming the athlete a coach's notice is about, by
/// id: a coach's decision push sends it back, and a tap on any other opens
/// that athlete.
pub(crate) const PUSH_ATHLETE_FIELD: &str = "athlete_user_id";

/// `push` with the string-valued [`PUSH_ROUTE_FIELDS`] of `route` added as
/// routing fields, and the id of the athlete it is about
/// ([`PUSH_ATHLETE_FIELD`]), so a tap opens where the feed's row would.
/// Nothing else of the event leaves the server, the athlete's name included:
/// its parameters may name people.
pub(crate) fn with_route(push: &PushOptions, route: &serde_json::Value) -> PushOptions {
    let push = PUSH_ROUTE_FIELDS
        .into_iter()
        .filter_map(|key| Some((key, route.get(key)?.as_str()?)))
        .fold(push.clone(), |push, (key, value)| push.field(key, value));
    match SubjectAthlete::from_data(Some(route)) {
        Some(athlete) => push.field(PUSH_ATHLETE_FIELD, athlete.id.to_string()),
        None => push,
    }
}

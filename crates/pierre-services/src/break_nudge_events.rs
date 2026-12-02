// ABOUTME: The unusual-break routine's telemetry: six events that count what happened and name no person
// ABOUTME: Emitted outside every span, so no request's user, conversation or routine id is inherited on the way to the sinks

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What the unusual-break routine reports (carnet#1793, carnet#1797).
//!
//! The consent card tells the athlete that only they see the result. The
//! notify sink mirrors events to analytics and to a team chat, so for this
//! routine an event must not say who it is about: no user id, no routine id,
//! no conversation, and no tenant either: a sign-up gets a tenant of its own,
//! so a tenant id beside these events leads back to one athlete. An event
//! carries the kind and one field saying what happened, and is counted
//! globally.
//!
//! ## Why each event is a root event
//!
//! The notify layer folds the fields of every enclosing span into an event,
//! and a request's span carries its user, its conversation and its turn. An
//! event emitted from inside a chat turn or a Settings request would inherit
//! them, whatever its own fields say. Every event here is emitted with no
//! parent span, so it reaches the sinks with exactly the fields written
//! below.
//!
//! These replace, for this kind only, the `routine.*` events every other
//! routine reports, which name their owner.

use pierre_core::models::RoutineKind;
use tracing::info;

/// The kind every event here carries.
const KIND: &str = RoutineKind::BaselineNudge.as_str();

/// A morning that said nothing, as `routine.nudge_quiet` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuietMorning<'reason> {
    /// A usual break, one already told, or one the athlete explained.
    Empty,
    /// Nothing to work from, or standing by under a human coach.
    Skipped,
    /// A gate held a finding, for the reason it names.
    Held(&'reason str),
}

/// The routine wrote its message, on `destination`.
pub fn told(destination: &str) {
    info!(
        target: "notify",
        parent: None,
        event = "routine.nudge_told",
        kind = KIND,
        destination,
        "unusual-break message written"
    );
}

/// A morning of the routine said nothing.
pub fn quiet(morning: QuietMorning<'_>) {
    let (outcome, reason) = match morning {
        QuietMorning::Empty => ("empty", ""),
        QuietMorning::Skipped => ("skipped", ""),
        QuietMorning::Held(reason) => ("held", reason),
    };
    info!(
        target: "notify",
        parent: None,
        event = "routine.nudge_quiet",
        kind = KIND,
        outcome,
        reason,
        "unusual-break morning said nothing"
    );
}

/// An athlete turned the routine on from its card: a first grant, or a
/// paused routine `resumed` by a new card.
pub fn turned_on(resumed: bool) {
    info!(
        target: "notify",
        parent: None,
        event = "routine.nudge_turned_on",
        kind = KIND,
        how = if resumed { "resumed" } else { "created" },
        "unusual-break routine turned on"
    );
}

/// An athlete withdrew: the routine was paused, or `deleted`, from `source`.
pub fn turned_off(deleted: bool, source: &str) {
    info!(
        target: "notify",
        parent: None,
        event = "routine.nudge_turned_off",
        kind = KIND,
        how = if deleted { "deleted" } else { "paused" },
        source,
        "unusual-break routine turned off"
    );
}

/// The consent card was drawn; `hinted` when the platform had told the agent
/// on that turn that it could suggest the routine.
pub fn offered(hinted: bool) {
    info!(
        target: "notify",
        parent: None,
        event = "routine.nudge_offered",
        kind = KIND,
        hinted,
        "unusual-break card offered"
    );
}

/// The consent card was turned down: `not_now` for a No thanks, `lapsed` for
/// a card that expired unanswered.
pub fn declined(how: &str) {
    info!(
        target: "notify",
        parent: None,
        event = "routine.nudge_declined",
        kind = KIND,
        how,
        "unusual-break card declined"
    );
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fmt;
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing::subscriber::with_default;
    use tracing::{info_span, Event, Subscriber};
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::registry::LookupSpan;
    use tracing_subscriber::{Layer, Registry};
    use uuid::Uuid;

    use super::*;

    /// One notify event as a sink would receive it: its own fields, and how
    /// many spans it would inherit fields from.
    #[derive(Debug, Clone)]
    struct Seen {
        fields: BTreeMap<String, String>,
        enclosing_spans: usize,
    }

    #[derive(Default)]
    struct Fields(BTreeMap<String, String>);

    impl Visit for Fields {
        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }
    }

    /// Records every notify event with the span scope a sink would merge.
    struct Sink(Arc<Mutex<Vec<Seen>>>);

    impl<S> Layer<S> for Sink
    where
        S: Subscriber + for<'span> LookupSpan<'span>,
    {
        fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
            if event.metadata().target() != "notify" {
                return;
            }
            let mut fields = Fields::default();
            event.record(&mut fields);
            let enclosing_spans = ctx.event_scope(event).into_iter().flatten().count();
            self.0.lock().expect("the sink's lock").push(Seen {
                fields: fields.0,
                enclosing_spans,
            });
        }
    }

    #[test]
    fn every_event_names_the_kind_and_no_person_and_no_tenant() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let subscriber = Registry::default().with(Sink(Arc::clone(&seen)));
        let (user, routine, conversation) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let tenant = Uuid::new_v4();
        with_default(subscriber, || {
            // A request's span, as a chat turn or a Settings call carries
            // one: the notify layer folds these fields into what it sends.
            let request = info_span!(
                "request",
                user_id = %user,
                tenant_id = %tenant,
                routine_id = %routine,
                conversation_id = %conversation,
                id = %routine
            );
            let _inside = request.enter();
            told("in_app");
            quiet(QuietMorning::Empty);
            quiet(QuietMorning::Skipped);
            quiet(QuietMorning::Held("daily_cap"));
            turned_on(false);
            turned_on(true);
            turned_off(false, "settings");
            turned_off(true, "chat_card");
            offered(true);
            declined("not_now");
        });
        let seen = seen.lock().expect("the sink's lock").clone();
        assert_eq!(seen.len(), 10, "bug: an event was not emitted on notify");
        for event in &seen {
            let name = &event.fields["event"];
            assert_eq!(
                event.enclosing_spans, 0,
                "bug: {name} is emitted inside a span, so a sink would add that request's \
                 user, routine and conversation to it"
            );
            assert_eq!(
                event.fields.get("kind").map(String::as_str),
                Some("baseline_nudge"),
                "bug: {name} does not say which routine it counts"
            );
            for id in [user, tenant, routine, conversation] {
                assert!(
                    !event
                        .fields
                        .values()
                        .any(|value| value.contains(&id.to_string())),
                    "bug: {name} carries an id that leads to a person"
                );
            }
            // A tenant can hold one person: no id of any kind is carried.
            let ids: Vec<&String> = event
                .fields
                .keys()
                .filter(|key| key.ends_with("_id"))
                .collect();
            assert!(
                ids.is_empty() && !event.fields.contains_key("user_email"),
                "bug: {name} carries an identifier: {ids:?}"
            );
        }
        let outcomes: Vec<(&str, &str)> = seen
            .iter()
            .filter(|event| event.fields["event"] == "routine.nudge_quiet")
            .map(|event| {
                (
                    event.fields["outcome"].as_str(),
                    event.fields["reason"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            outcomes,
            [("empty", ""), ("skipped", ""), ("held", "daily_cap")],
            "bug: a quiet morning does not say how it ended, or why it was held"
        );
    }
}

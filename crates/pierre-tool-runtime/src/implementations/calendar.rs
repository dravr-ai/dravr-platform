// ABOUTME: Shared helpers for the tools that write to an athlete's provider calendar
// ABOUTME: The authed provider, the destructive annotation set, and the step contract (schema + bounds) every structured session shares
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ConnectionType, ProviderConnection, RelativeIntensity, TenantId, WorkoutStep,
};
use pierre_mcp_schema::PropertySchema;
use pierre_providers::backend_resolver::{self, write_backend};
use pierre_providers::core::FitnessProvider;
use pierre_providers::spi::ProviderCapabilities;
use pierre_providers::ProviderRegistry;
use pierre_services::plan_calendar_push::{
    calendar_read_target, chosen_calendar, connected_calendars, named_calendar,
    resolve_calendar_target, CalendarCandidates, CalendarResolution,
};
use serde_json::Value;
use uuid::Uuid;

use super::oauth_authorize::with_grant_link;
use crate::context::ToolExecutionContext;
use crate::protocol::auth::AuthService;

/// The `provider` property `push_training_plan`, `prescribe_workout` and
/// `withdraw_prescribed_workout` share.
pub(super) fn provider_property() -> PropertySchema {
    PropertySchema {
        property_type: "string".to_owned(),
        description: Some(
            "Calendar to write to (e.g. intervals_icu), this call only. Omitted: the one the \
             athlete chose, else the one with Dravr's entries, else their only one; else asks."
                .to_owned(),
        ),
        ..Default::default()
    }
}

/// The `provider` property of `withdraw_prescribed_workout`, which acts on
/// the provider the ledger filed the entry under. That tool ships with the
/// data tools.
#[cfg(feature = "tools-data")]
pub(super) fn entry_provider_property() -> PropertySchema {
    PropertySchema {
        property_type: "string".to_owned(),
        description: Some(
            "Provider the entry is on. Optional: the ledger already knows it; naming a \
             different provider is refused."
                .to_owned(),
        ),
        ..Default::default()
    }
}

/// The `provider` argument, when the caller stated one.
pub(super) fn provider_arg(args: &Value) -> Option<&str> {
    args.get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// Which of an athlete's connections a calendar is chosen among.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CalendarConnections {
    /// Only those the athlete made themselves: what the athlete's own write
    /// goes through. A calendar they read only through a human coach's link
    /// takes that coach's writes, never theirs.
    Own,
    /// Every one, the delegated connection a human coach's link registers
    /// included: what an athlete's read of the ledger looks under, and what
    /// their own write falls back to when they hold no calendar themselves.
    WithLink,
    /// Every one, narrowed to the calendars a coach writes through Dravr when
    /// the athlete holds any: what a group's human coach writes for the
    /// athlete, and reads back. A calendar a coach cannot write (Garmin,
    /// Wahoo) is never the one offered or chosen for them, even when the
    /// athlete chose it for their own pushes.
    ForCoach,
}

/// `user_id`'s provider connections under `tenant_id`.
async fn connections(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<Vec<ProviderConnection>> {
    context
        .resources
        .repos()
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
}

/// The backends `rows` hold a connection to among `which`.
fn backends_among<'a>(
    registry: &ProviderRegistry,
    rows: &'a [ProviderConnection],
    which: CalendarConnections,
) -> Vec<&'a str> {
    let all: Vec<&'a str> = rows
        .iter()
        .filter(|connection| {
            which != CalendarConnections::Own
                || connection.connection_type != ConnectionType::Delegated
        })
        .map(|connection| connection.provider.as_str())
        .collect();
    if which != CalendarConnections::ForCoach {
        return all;
    }
    let coach_writes: Vec<&'a str> = all
        .iter()
        .copied()
        .filter(|backend| {
            registry
                .get_capabilities(backend)
                .is_some_and(|caps| caps.supports_coach_calendar_write())
        })
        .collect();
    // An athlete holding no calendar a coach writes keeps every connection,
    // so the coach's writer refuses the write by name rather than the athlete
    // being told to connect a calendar.
    if coach_writes.is_empty() {
        all
    } else {
        coach_writes
    }
}

/// The calendar `user_id` chose for Dravr's pushes under `tenant_id`, as
/// recorded (carnet#1393).
///
/// # Errors
///
/// Returns the repository error when the preference cannot be read.
pub(super) async fn recorded_calendar(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<Option<String>> {
    Ok(context
        .resources
        .repos()
        .calendar_preferences
        .get_calendar_preference(tenant_id, user_id)
        .await?
        .map(|preference| preference.provider))
}

/// Whether `rows` hold `backend` only through a human coach's link: a
/// delegated connection, and no connection of the athlete's own, which would
/// win over every link.
fn only_through_a_link(rows: &[ProviderConnection], backend: &str) -> bool {
    let mut on_backend = rows
        .iter()
        .filter(|connection| connection.provider == backend)
        .peekable();
    on_backend.peek().is_some()
        && on_backend.all(|connection| connection.connection_type == ConnectionType::Delegated)
}

/// Whether `user_id` holds the calendar on `backend` only through a human
/// coach's link, so that only the coach writes it.
///
/// # Errors
///
/// Returns the repository error when the connections cannot be read.
pub(super) async fn holds_only_through_a_link(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    backend: &str,
) -> AppResult<bool> {
    let rows = connections(context, tenant_id, user_id).await?;
    Ok(only_through_a_link(&rows, backend))
}

/// What [`ledger_calendars`] looks at when none of the athlete's connections
/// writes a calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WithoutConnection {
    /// Nothing: a write has no target to choose.
    Skip,
    /// Every calendar provider: a read of the ledger still finds what Dravr
    /// left on a calendar the athlete has since disconnected.
    EveryCalendar,
}

/// The calendars the athlete's push ledger holds live entries on, among the
/// calendar-capable `backends`. Read only when more than one of them writes
/// a calendar and the athlete's recorded choice (`preferred`) lands on none
/// of them, the one case where the ledger decides the target
/// ([`resolve_calendar_target`]), or when none does and `without` says to
/// look at every calendar provider; empty otherwise.
async fn ledger_calendars<'a>(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    backends: &[&'a str],
    preferred: Option<&str>,
    without: WithoutConnection,
) -> AppResult<Vec<&'a str>> {
    let registry = context.resources.provider_registry();
    if chosen_calendar(registry, backends, preferred).is_some() {
        return Ok(Vec::new());
    }
    let mut writable: Vec<&'a str> = backends
        .iter()
        .copied()
        .filter(|backend| {
            registry
                .get_capabilities(backend)
                .is_some_and(|caps| caps.supports_calendar_write())
        })
        .collect();
    writable.sort_unstable();
    writable.dedup();
    let candidates = match (writable.len(), without) {
        (0, WithoutConnection::EveryCalendar) => registry.calendar_write_providers(),
        (0 | 1, _) => return Ok(Vec::new()),
        _ => writable,
    };
    let ledger = &context.resources.repos().prescribed_workouts;
    let mut live = Vec::new();
    for backend in candidates {
        if !ledger
            .list_live_calendar_events(tenant_id, user_id, backend, None)
            .await?
            .is_empty()
        {
            live.push(backend);
        }
    }
    Ok(live)
}

/// Where a calendar write goes: the backend the caller named, else, among
/// the athlete's providers in `which` that declare calendar-write, the one
/// they chose, the one their ledger already writes, or their only one — or
/// that they must be asked which, when several qualify and none of those
/// decides ([`resolve_calendar_target`]).
///
/// # Errors
///
/// Returns the refusal [`resolve_calendar_target`] gives: an unsuitable named
/// provider, or an athlete with no calendar-capable connection.
pub(super) async fn calendar_target(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    requested: Option<&str>,
    which: CalendarConnections,
) -> AppResult<CalendarResolution> {
    let registry = context.resources.provider_registry();
    let requested = match requested {
        Some(name) => Some(named_write_backend(context, tenant_id, user_id, name).await?),
        None => None,
    };
    let rows = connections(context, tenant_id, user_id).await?;
    let backends = backends_among(registry, &rows, which);
    let (preferred, live) = if requested.is_none() {
        let preferred = recorded_calendar(context, tenant_id, user_id).await?;
        let live = ledger_calendars(
            context,
            tenant_id,
            user_id,
            &backends,
            preferred.as_deref(),
            WithoutConnection::Skip,
        )
        .await?;
        (preferred, live)
    } else {
        (None, Vec::new())
    };
    let resolution = resolve_calendar_target(
        registry,
        &CalendarCandidates {
            connected: &backends,
            live: &live,
            preferred: preferred.as_deref(),
        },
        requested.as_deref(),
    )?;
    refuse_an_owed_grant(context, tenant_id, user_id, resolution).await
}

/// `resolution`, unless it targets a pair's grant the athlete still owes (a
/// Garmin grant that is not live, its connection kept beside the session):
/// that write is refused with the grant's authorization link
/// ([`with_grant_link`], JF's directive 8), as a write naming the provider
/// is, rather than sent to a grant that cannot take it.
///
/// # Errors
///
/// The grant-owed refusal for such a target.
async fn refuse_an_owed_grant(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    resolution: CalendarResolution,
) -> AppResult<CalendarResolution> {
    let CalendarResolution::Target(target) = &resolution else {
        return Ok(resolution);
    };
    let resources = context.resources.as_ref();
    let registry = resources.provider_registry();
    let owed = backend_resolver::grant_owed(
        resources.repos(),
        registry,
        user_id,
        tenant_id,
        &target.backend,
    )
    .await;
    match owed {
        Some(grant) if grant == target.backend => {
            let refused = backend_resolver::grant_owed_refusal(registry, grant);
            Err(with_grant_link(resources, user_id, tenant_id, refused).await)
        }
        _ => Ok(resolution),
    }
}

/// Whether any of `user_id`'s connections, of whatever kind, is the one
/// `backend` names under the name the athlete knows: a recorded calendar
/// passed over for a write is either no longer connected, or connected and
/// not one this write may go to.
///
/// # Errors
///
/// Returns the repository error when the connections cannot be read.
pub(super) async fn holds_connection_to(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    backend: &str,
) -> AppResult<bool> {
    let known_as = backend_resolver::user_facing_name(backend);
    Ok(connections(context, tenant_id, user_id)
        .await?
        .iter()
        .any(|connection| backend_resolver::user_facing_name(&connection.provider) == known_as))
}

/// Why the athlete's recorded calendar was passed over, and how a reply
/// says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PassedOver {
    /// The recorded calendar's display name.
    brand: String,
    /// Who chose it, as a note names them: "the athlete", or their name to
    /// their human coach.
    chooser: String,
    /// Whether the athlete still holds a connection to it: then it is passed
    /// over because this write or read may not use it, not because it is gone.
    connected: bool,
}

impl PassedOver {
    /// Why `chosen`, the calendar `chooser` recorded for `user_id`, was
    /// passed over.
    ///
    /// # Errors
    ///
    /// Returns the repository error when the connections cannot be read.
    pub(super) async fn read(
        context: &ToolExecutionContext,
        tenant_id: TenantId,
        user_id: Uuid,
        chooser: String,
        chosen: &str,
    ) -> AppResult<Self> {
        Ok(Self {
            brand: brand(context, chosen),
            chooser,
            connected: holds_connection_to(context, tenant_id, user_id, chosen).await?,
        })
    }

    /// "Wahoo, the calendar the athlete chose for Dravr's pushes, is not
    /// connected".
    pub(super) fn clause(&self) -> String {
        let why = if self.connected {
            "cannot take this write"
        } else {
            "is not connected"
        };
        format!(
            "{}, the calendar {} chose for Dravr's pushes, {why}",
            self.brand, self.chooser
        )
    }

    /// The note on a write that went to `went` instead. Only a calendar that
    /// is gone is worth reconnecting; one still connected that this write may
    /// not use keeps taking the pushes it can.
    pub(super) fn write_note(&self, context: &ToolExecutionContext, went: &str) -> String {
        let went = brand(context, went);
        if self.connected {
            format!("{}, so this went to {went}.", self.clause())
        } else {
            format!(
                "{}, so this went to {went}. Tell them; reconnecting it, or recording another \
                 calendar with set_preferred_calendar, settles where the next push goes.",
                self.clause()
            )
        }
    }

    /// The note on a read of the ledger that looks under `read` instead.
    pub(super) fn read_note(&self, context: &ToolExecutionContext, read: &str) -> String {
        let read = brand(context, read);
        let why = if self.connected {
            "is not one these pushes write"
        } else {
            "is not connected"
        };
        format!(
            "{}, the calendar {} chose for Dravr's pushes, {why}, so this reads what Dravr put \
             on {read}.",
            self.brand, self.chooser
        )
    }
}

/// `backend`'s display name, for a reply; the backend name when it has none.
pub(super) fn brand(context: &ToolExecutionContext, backend: &str) -> String {
    context
        .resources
        .provider_registry()
        .get_display_name(backend)
        .unwrap_or(backend)
        .to_owned()
}

/// What recording a named calendar as the athlete's choice resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CalendarToRecord {
    /// The backend to record: one of the athlete's connected calendars.
    Calendar(String),
    /// A calendar provider the athlete holds no connection to among those
    /// chosen from.
    NotConnected {
        /// The backend that was named, resolved.
        backend: String,
        /// The calendars the athlete may record instead, ranked.
        connected: Vec<String>,
    },
}

/// The calendars `user_id` holds among `which`, ranked as they are offered
/// ([`connected_calendars`]). `get_connection_status` reports them, and that
/// tool ships with the connection tools.
///
/// # Errors
///
/// Returns the repository error when the connections cannot be read.
#[cfg(feature = "tools-connection")]
pub(super) async fn calendars_held(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    which: CalendarConnections,
) -> AppResult<Vec<String>> {
    let registry = context.resources.provider_registry();
    let rows = connections(context, tenant_id, user_id).await?;
    let backends = backends_among(registry, &rows, which);
    Ok(connected_calendars(registry, &backends)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

/// The backend a calendar write to `name` goes to ([`write_backend`]).
///
/// # Errors
///
/// The refusal of a write only the provider's own grant makes while the
/// athlete's grant is not live, carrying that grant's authorization link
/// ([`with_grant_link`]).
async fn named_write_backend(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    name: &str,
) -> AppResult<String> {
    let resources = context.resources.as_ref();
    match write_backend(
        resources.repos(),
        resources.provider_registry(),
        user_id,
        tenant_id,
        name,
        ProviderCapabilities::CALENDAR_WRITE,
    )
    .await
    {
        Ok(backend) => Ok(backend),
        Err(refused) => Err(with_grant_link(resources, user_id, tenant_id, refused).await),
    }
}

/// What recording `name`, as the athlete or their coach names it, as the
/// athlete's calendar resolves to among `which`.
///
/// # Errors
///
/// Returns the refusal of a named provider that writes no calendar
/// ([`named_calendar`]), or a repository error.
pub(super) async fn calendar_to_record(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    name: &str,
    which: CalendarConnections,
) -> AppResult<CalendarToRecord> {
    let registry = context.resources.provider_registry();
    let requested = named_write_backend(context, tenant_id, user_id, name).await?;
    let rows = connections(context, tenant_id, user_id).await?;
    let backends = backends_among(registry, &rows, which);
    let backend = named_calendar(registry, &backends, &requested)?;
    let connected = connected_calendars(registry, &backends);
    if connected.contains(&backend.as_str()) {
        return Ok(CalendarToRecord::Calendar(backend));
    }
    Ok(CalendarToRecord::NotConnected {
        backend,
        connected: connected.into_iter().map(str::to_owned).collect(),
    })
}

/// The calendar a read of the push ledger looks under, and who writes it.
pub(super) struct LedgerCalendar {
    /// The calendar's backend.
    pub(super) backend: String,
    /// Whether the athlete holds it only through a human coach's link, so
    /// that only the coach pushes to it.
    pub(super) through_link: bool,
    /// The calendar the athlete chose, when the read passed it over: not
    /// among the connections read under (carnet#1393).
    pub(super) passed_over: Option<String>,
    /// Whether a connection read under backs `backend`: false when the read
    /// fell back to a calendar the athlete no longer, or never, connected.
    pub(super) connected: bool,
}

/// The calendar a read of the push ledger looks under: the athlete's
/// connected target, their human coach's link included, falling back to the
/// first calendar-write provider so an athlete who never connected one reads
/// an empty ledger, not an error. `which` is whose writes it is read as:
/// [`CalendarConnections::WithLink`] for the athlete,
/// [`CalendarConnections::ForCoach`] for their human coach.
///
/// # Errors
///
/// Returns an error when the connections or the recorded calendar cannot be
/// read, or no provider declares calendar-write at all.
pub(super) async fn calendar_ledger_target(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    which: CalendarConnections,
) -> AppResult<LedgerCalendar> {
    let rows = connections(context, tenant_id, user_id).await?;
    let backends = backends_among(context.resources.provider_registry(), &rows, which);
    let preferred = recorded_calendar(context, tenant_id, user_id).await?;
    let live = ledger_calendars(
        context,
        tenant_id,
        user_id,
        &backends,
        preferred.as_deref(),
        WithoutConnection::EveryCalendar,
    )
    .await?;
    let registry = context.resources.provider_registry();
    let backend = calendar_read_target(
        registry,
        &CalendarCandidates {
            connected: &backends,
            live: &live,
            preferred: preferred.as_deref(),
        },
    )?;
    let passed_over = preferred
        .filter(|chosen| chosen_calendar(registry, &backends, Some(chosen.as_str())).is_none());
    Ok(LedgerCalendar {
        through_link: only_through_a_link(&rows, &backend),
        connected: backends.contains(&backend.as_str()),
        backend,
        passed_over,
    })
}

/// Build the athlete's authenticated provider for exactly the calendar
/// `backend`, or the refusal an athlete who has not connected it gets.
///
/// The backend was chosen by capability ([`write_backend`]), so it is
/// authenticated as named: resolving it again would send a Garmin workout to
/// the session that serves the athlete's reads (carnet#1494).
pub(super) async fn calendar_provider(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    user_id: Uuid,
    backend: &str,
) -> AppResult<Box<dyn FitnessProvider>> {
    let tenant_str = tenant_id.to_string();
    AuthService::new(context.resources.clone())
        .create_exact_provider(backend, user_id, Some(tenant_str.as_str()))
        .await
        .map_err(|resp| {
            AppError::invalid_input(resp.error.unwrap_or_else(|| {
                let brand = context
                    .resources
                    .provider_registry()
                    .get_display_name(backend)
                    .unwrap_or(backend);
                format!("Connect a {brand} account first — it is the calendar being written to")
            }))
        })
}

/// Longest label, target, or other short text on a step or a plan day.
pub(super) const MAX_SHORT_TEXT_LEN: usize = 200;
/// Longest coaching cue on a step.
pub(super) const MAX_NOTE_LEN: usize = 1_000;
/// Upper bounds on one structured session. A session is serialized into the
/// ledger row and rendered into the calendar event body, so an unbounded
/// payload inflates both; these keep one degenerate call from doing that
/// while staying far above any real coached session.
pub(super) const MAX_SESSION_STEPS: usize = 50;
pub(super) const MAX_STEP_REPEAT: u32 = 100;
pub(super) const MAX_STEP_DURATION_SECONDS: u32 = 6 * 60 * 60;
pub(super) const MAX_STEP_DISTANCE_METERS: f64 = 1_000_000.0;

/// Reject a text field longer than `max` Unicode scalar values.
pub(super) fn bounded(field: &str, value: &str, max: usize) -> AppResult<()> {
    let len = value.chars().count();
    (len <= max).ok_or_else(|| {
        AppError::invalid_input(format!("{field} is too long ({len} chars; max {max})"))
    })
}

/// Reject a text field that is blank or over-long.
pub(super) fn required_text(field: &str, value: &str, max: usize) -> AppResult<()> {
    if value.trim().is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field} must not be empty"
        )));
    }
    bounded(field, value, max)
}

/// What a step's `target_zone` must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetRule {
    /// Any non-empty label: the provider renders a target it cannot resolve
    /// as a timed step, and the label still reaches the athlete as the cue.
    /// `prescribe_workout`'s rule, and that tool ships with the data tools.
    #[cfg(feature = "tools-data")]
    AnyLabel,
    /// A label inside [`RelativeIntensity`]'s grammar, so the provider can
    /// compute a planned load for the step — the reason a plan day carries
    /// steps at all. An RPE band is inside the grammar too; a calendar whose
    /// workout text has no RPE target (Intervals.icu) takes it as a timed
    /// step, which is why the rejection below does not offer it.
    Resolvable,
}

/// The vocabulary a resolvable target comes from, for the rejection.
const TARGET_VOCABULARY: &str = "a zone (Z1-Z7, or 'Z2 HR'), a named zone (recovery, endurance, \
                                 tempo, threshold, VO2max, anaerobic, sprint), 'sweet spot', or a \
                                 percent band ('75%', '88-93% FTP', '95-100% threshold HR', \
                                 '90-95% threshold pace')";

/// Validate one step and return the seconds it contributes to its session.
///
/// `at` is the step's path in the payload (`session.structure[2]`), so a
/// model fixing a 12-step payload learns which one to change rather than
/// re-guessing.
///
/// # Errors
///
/// Returns the first bound the step breaks, naming the field.
pub(super) fn validate_step(at: &str, step: &WorkoutStep, rule: TargetRule) -> AppResult<u64> {
    let field = |name: &str| format!("{at}.{name}");
    required_text(&field("label"), &step.label, MAX_SHORT_TEXT_LEN)?;
    required_text(&field("target_zone"), &step.target_zone, MAX_SHORT_TEXT_LEN)?;
    if rule == TargetRule::Resolvable && RelativeIntensity::parse(&step.target_zone).is_none() {
        return Err(AppError::invalid_input(format!(
            "{} '{}' is not a target the calendar can resolve — use {TARGET_VOCABULARY}",
            field("target_zone"),
            step.target_zone
        )));
    }
    if let Some(note) = step.note.as_deref() {
        bounded(&field("note"), note, MAX_NOTE_LEN)?;
    }
    if !(1..=MAX_STEP_DURATION_SECONDS).contains(&step.duration_seconds) {
        return Err(AppError::invalid_input(format!(
            "{} must be between 1 and {MAX_STEP_DURATION_SECONDS}, got {}",
            field("duration_seconds"),
            step.duration_seconds
        )));
    }
    if !(1..=MAX_STEP_REPEAT).contains(&step.repeat) {
        return Err(AppError::invalid_input(format!(
            "{} must be between 1 and {MAX_STEP_REPEAT}, got {}",
            field("repeat"),
            step.repeat
        )));
    }
    if let Some(group) = step.repeat_group {
        if !usize::try_from(group).is_ok_and(|g| (1..=MAX_SESSION_STEPS).contains(&g)) {
            return Err(AppError::invalid_input(format!(
                "{} must be between 1 and {MAX_SESSION_STEPS}, got {group}",
                field("repeat_group")
            )));
        }
    }
    if let Some(distance) = step.distance_meters {
        if !distance.is_finite() || distance <= 0.0 || distance > MAX_STEP_DISTANCE_METERS {
            return Err(AppError::invalid_input(format!(
                "{} must be between 0 and {MAX_STEP_DISTANCE_METERS}, got {distance}",
                field("distance_meters")
            )));
        }
    }
    Ok(u64::from(step.duration_seconds) * u64::from(step.repeat))
}

/// Schema for one step of a structured session — the shape
/// `prescribe_workout`'s `session.structure` and a plan day's `steps` share,
/// so the model learns one vocabulary and both calendars get the same DSL.
pub(super) fn step_schema() -> PropertySchema {
    let mut p = HashMap::new();
    p.insert(
        "label".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some(
                "What this step is (\"Warm-up\", \"Montées\", \"Interval\", \"Cool-down\")."
                    .to_owned(),
            ),
            ..Default::default()
        },
    );
    p.insert(
        "duration_seconds".to_owned(),
        PropertySchema {
            property_type: "integer".to_owned(),
            description: Some(format!(
                "Required. How long ONE repetition lasts, in whole seconds, at least 1 and at \
                 most {MAX_STEP_DURATION_SECONDS}; for a distance-based step, its estimated \
                 duration."
            )),
            ..Default::default()
        },
    );
    p.insert(
        "target_zone".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some(format!(
                "Intensity RELATIVE to the athlete's thresholds, not absolute watts: \
                 {TARGET_VOCABULARY}. save_training_plan refuses a step whose target is \
                 outside this grammar; prescribe_workout takes any label, and one its \
                 calendar cannot resolve arrives there as a timed step carrying the label."
            )),
            ..Default::default()
        },
    );
    p.insert(
        "repeat".to_owned(),
        PropertySchema {
            property_type: "integer".to_owned(),
            description: Some(format!(
                "Repetitions of this step, from 1 to {MAX_STEP_REPEAT}; omit for a single block."
            )),
            ..Default::default()
        },
    );
    p.insert(
        "repeat_group".to_owned(),
        PropertySchema {
            property_type: "integer".to_owned(),
            description: Some(format!(
                "Which repeated set this step belongs to, numbered 1, 2, 3 in step order (at \
                 most {MAX_SESSION_STEPS}): every step of a set shares its number, so \
                 3 x (1 min on, 1 min off) straight into 3 x (30 s on, 30 s off) stays two \
                 sets. Omit when no two adjacent sets share a repeat count."
            )),
            ..Default::default()
        },
    );
    p.insert(
        "distance_meters".to_owned(),
        PropertySchema {
            property_type: "number".to_owned(),
            description: Some(format!(
                "Metres for a distance-based step, above 0 and at most \
                 {MAX_STEP_DISTANCE_METERS}; duration_seconds is still required."
            )),
            ..Default::default()
        },
    );
    p.insert(
        "note".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some(
                "Coaching cue for this step; it reaches the athlete's calendar entry.".to_owned(),
            ),
            ..Default::default()
        },
    );
    PropertySchema {
        property_type: "object".to_owned(),
        description: Some(format!(
            "One step of the session; a session has at most {MAX_SESSION_STEPS} steps."
        )),
        properties: Some(p.into_iter().collect()),
        required: Some(vec![
            "label".to_owned(),
            "duration_seconds".to_owned(),
            "target_zone".to_owned(),
        ]),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_test_support::providers::offline_provider_registry;

    fn connection(provider: &str, connection_type: ConnectionType) -> ProviderConnection {
        ProviderConnection::new(
            Uuid::new_v4(),
            Uuid::new_v4().to_string(),
            provider.to_owned(),
            connection_type,
        )
    }

    /// The description of `field` on a step, as the model reads it.
    fn step_field_description(field: &str) -> String {
        step_schema()
            .properties
            .and_then(|p| p.get(field).and_then(|s| s.description.clone()))
            .unwrap_or_else(|| panic!("step_schema describes {field}"))
    }

    /// carnet#1193: every bound `validate_step` enforces is stated in the
    /// schema, so the model meets it before a rejected save costs a round.
    #[test]
    fn the_step_schema_states_every_bound_the_validator_enforces() {
        let duration = step_field_description("duration_seconds");
        assert!(duration.contains("Required"), "{duration}");
        assert!(duration.contains("at least 1"), "{duration}");
        assert!(
            duration.contains(&MAX_STEP_DURATION_SECONDS.to_string()),
            "{duration}"
        );
        assert!(duration.contains("distance-based"), "{duration}");

        let target = step_field_description("target_zone");
        assert!(target.contains(TARGET_VOCABULARY), "{target}");
        assert!(target.contains("not absolute watts"), "{target}");

        let repeat = step_field_description("repeat");
        assert!(repeat.contains(&MAX_STEP_REPEAT.to_string()), "{repeat}");
        let group = step_field_description("repeat_group");
        assert!(group.contains(&MAX_SESSION_STEPS.to_string()), "{group}");
        let distance = step_field_description("distance_meters");
        assert!(
            distance.contains(&MAX_STEP_DISTANCE_METERS.to_string()),
            "{distance}"
        );
        let step = step_schema().description.unwrap_or_default();
        assert!(step.contains(&MAX_SESSION_STEPS.to_string()), "{step}");
    }

    /// Every example the target description gives is one the validator takes.
    #[test]
    fn the_target_vocabulary_examples_resolve() {
        for example in [
            "Z2",
            "Z2 HR",
            "sweet spot",
            "88-93% FTP",
            "90-95% threshold pace",
        ] {
            assert!(
                TARGET_VOCABULARY.contains(example),
                "{example} is in the vocabulary"
            );
            assert!(
                RelativeIntensity::parse(example).is_some(),
                "{example} resolves"
            );
        }
    }

    #[test]
    fn a_calendar_held_only_through_a_link_is_the_coachs_to_write() {
        let linked = [connection("intervals_icu", ConnectionType::Delegated)];
        assert!(only_through_a_link(&linked, "intervals_icu"));
        assert_eq!(
            backends_among(
                &offline_provider_registry(),
                &linked,
                CalendarConnections::Own
            ),
            Vec::<&str>::new()
        );
        assert_eq!(
            backends_among(
                &offline_provider_registry(),
                &linked,
                CalendarConnections::WithLink
            ),
            ["intervals_icu"]
        );
    }

    #[test]
    fn an_own_connection_or_none_at_all_is_no_link_only_calendar() {
        let own_and_link = [
            connection("intervals_icu", ConnectionType::Delegated),
            connection("intervals_icu", ConnectionType::Manual),
        ];
        assert!(!only_through_a_link(&own_and_link, "intervals_icu"));
        let other_backend = [connection("trainingpeaks", ConnectionType::Delegated)];
        assert!(!only_through_a_link(&other_backend, "intervals_icu"));
        assert!(!only_through_a_link(&[], "intervals_icu"));
    }
}

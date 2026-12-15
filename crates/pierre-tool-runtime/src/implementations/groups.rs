// ABOUTME: Group-aware MCP tool — fetch a consenting peer member's activities.
// ABOUTME: Gated by shared membership, then the coaching gates (the group's coach) or peer consent + kill-switch (a peer).
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Group tools
//!
//! [`GetGroupMemberActivitiesTool`] lets the AI agent pull a *consenting* group
//! member's activities on demand (e.g. a named past race) inside a group chat.
//!
//! The single-user data tools (`get_activities`) always execute as the
//! requesting user and silently return the requester's own data when asked for
//! a peer, so this is the only path that reads a peer's data. It hard-gates on
//! the requester's standing in a group they share with the target
//! (`list_groups_for_user` is requester-scoped, so a match proves
//! co-membership without trusting the conversation tenant), then on the
//! consent that standing calls for:
//! - **the group's human coach** (`coaching_groups.coach_user_id`) reads a
//!   member through the one answer every coach read of a coached athlete asks
//!   ([`read_subject::coached_read`], training class): the coach rule (coach
//!   access and the attachment), a live membership, the member's
//!   `coach_sharing_consent` and one home tenant. Its refusal is the one a
//!   scoped read of the same athlete answers with (carnet#1425). Joining
//!   grants the consent (ADR-002: membership is consent to share with the
//!   coach), the member can revoke it, and the group's peer switch does not
//!   govern it;
//! - **any other member** reads a peer only when the target's
//!   `peer_sharing_consent` is `true` AND the group's `peer_data_sharing`
//!   kill-switch is `true` ([`member_reads::peer_read_allowed`]), and the
//!   target does not owe the Terms (carnet#1081): one who does reads as no
//!   match ([`member_reads::peer_reads`]).
//!
//! Which groups the requester reads as their coach is the one coach rule's
//! answer ([`roster_access`], carnet#1511), asked once for the scan; the
//! coaching gates ask it again for the member a coach is about to read. A
//! requester still attached to a group whose coach access is off reads
//! nothing as its coach: the group's members are neither matched nor named
//! for them, and a name that resolves to no one is refused as coach access
//! being off ([`NO_COACH_ACCESS`]) — the same answer whether or not a member
//! of that group carries the name, and only where the scan covered that
//! group: narrowed to another group, by its room or by `group_id`, a miss
//! is a miss. The groups they belong to are still read as any member reads
//! them, a group they are also attached to included.
//!
//! In a group's room the scan is pinned to that room's group server-side,
//! whatever `group_id` the model passes (carnet#1420): every member of the
//! room reads the reply, and another group's member shared with that group,
//! not this one, so they resolve as no match there. Only a conversation no
//! room is published to — the caller's own chat, a coach's athlete thread —
//! scans every group the caller shares.
//!
//! The peer's activities are fetched under the peer's OWN connection tenant
//! (cross-tenant lookup), matching how their 1-1 chat resolves data — the same
//! correction applied to the group snapshot fetcher in [`crate::group_fitness`].
//! They are read under the peer's own provider AI consents, never the
//! requester's: what the peer withheld from AI never reaches the requester's
//! model, and what they consented to is not hidden by the requester's own
//! choice (carnet#1419).

use crate::annotations::{annotations, Effect, Reach};
use crate::tool_data::ToolData;
use dravr_barrage::Stream;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{json, Value};
use tracing::info;

use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::AppResult;
use pierre_core::models::groups::GroupMember;
use pierre_core::models::{Activity, CarriedRead};
use pierre_core::untrusted::{display_line, ACTIVITY_NAME_MAX_CHARS};
use pierre_mcp_schema::PropertySchema;
use pierre_providers::core::ActivityQueryParams;
use pierre_runtime_context::DataContext;
use pierre_tools_core::ToolResult;
use uuid::Uuid;

use super::athlete_link::ProposeAthleteLinkTool;
use super::call_room::{call_room, CallRoom};
use super::coach_scope;
use super::group_member_plan::GetGroupMemberPlanStatusTool;
use super::group_roster::GetRosterOverviewTool;
use super::provider_roster::GetProviderRosterTool;
use crate::activity_fetch::{connection_grant_beside_session, fetch_provider_activities};
use crate::coach_assistant;
use crate::context::ToolExecutionContext;
use crate::conversions::{
    answers_with, object_schema, ok_typed, task_capable, tool_definition, tool_result_to_response,
};
use crate::read_subject::{self, DataClass};
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use pierre_database::repositories::CoachReadClass;
use pierre_providers::ai_scope;
use pierre_providers::backend_resolver;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use pierre_services::athlete_display_name::fetch_user_display_name;
use pierre_services::coach_roster::{roster_access, RosterAccess, NO_COACH_ACCESS};
use pierre_services::coached_athlete::CoachedAthleteAccess;
use pierre_services::member_reads;
use pierre_services::provider_notice;

/// The tool's name, as its refusals name it.
const TOOL_NAME: &str = "get_group_member_activities";

/// Number of peer activities returned when `limit` is omitted.
const DEFAULT_PEER_ACTIVITY_LIMIT: usize = 30;
/// Hard cap on returned peer activities (token-budget guard).
const MAX_PEER_ACTIVITY_LIMIT: usize = 100;

/// Factory for group-scoped tools, registered under the `tools-groups` feature.
#[must_use]
pub fn create_group_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(GetGroupMemberActivitiesTool),
        Box::new(GetGroupMemberPlanStatusTool),
        Box::new(GetRosterOverviewTool),
        Box::new(GetProviderRosterTool),
        Box::new(ProposeAthleteLinkTool),
    ]
}

/// A group member that matched the caller's `member` query, carried with the
/// group context needed to authorize and explain the result.
struct MemberMatch {
    group_id: Uuid,
    group_name: String,
    group_allows_sharing: bool,
    /// The requester is this group's human coach, so the member's coach
    /// consent decides rather than the peer gates.
    requester_is_coach: bool,
    display_name: String,
    member: GroupMember,
}

/// A group the requester may read peers of: one they belong to, or one they
/// agent. Both repository shapes collapse to the three facts the resolver
/// needs.
struct ReadableGroup {
    id: Uuid,
    name: String,
    peer_data_sharing: bool,
    requester_is_coach: bool,
}

/// The groups a call scans, and the groups the coach rule kept out of it.
struct Readable {
    groups: Vec<ReadableGroup>,
    /// The active groups the requester is attached to as their coach while
    /// their coach access is off ([`RosterAccess::NoCoachAccess`]): none is
    /// read as its coach. Empty for anyone else.
    coach_access_off: Vec<Uuid>,
}

/// Every group the requester belongs to, plus every group the coach rule
/// lets them read as its coach ([`roster_access`]: coach access, and the
/// active groups they are attached to) — a coach has no membership row (the
/// coach invite attaches `coaching_groups.coach_user_id` and nothing else),
/// yet their prompt view already lists the consenting roster, so their fetch
/// must resolve the same names. When `pin` is given the set is narrowed to
/// that one group ([`ScanScope::pin`]).
///
/// A requester attached to a group while their coach access is off gets no
/// coach side: that group is scanned only when they also belong to it, and
/// then as a member reads it.
async fn readable_groups(
    data: &DataContext,
    requester: Uuid,
    pin: Option<&str>,
) -> AppResult<Readable> {
    let mut groups: Vec<ReadableGroup> = data
        .repos()
        .groups
        .list_groups_for_user(requester)
        .await?
        .into_iter()
        .map(|g| ReadableGroup {
            id: g.id,
            name: g.name,
            peer_data_sharing: g.peer_data_sharing,
            requester_is_coach: false,
        })
        .collect();
    let mut coach_access_off = Vec::new();
    match roster_access(data.repos(), requester).await? {
        RosterAccess::Granted(coached) => {
            for coached in coached {
                // A coach who is also a member of the group they coach reads
                // it as its coach.
                if let Some(existing) = groups.iter_mut().find(|g| g.id == coached.id) {
                    existing.requester_is_coach = true;
                } else {
                    groups.push(ReadableGroup {
                        id: coached.id,
                        name: coached.name,
                        peer_data_sharing: coached.peer_data_sharing,
                        requester_is_coach: true,
                    });
                }
            }
        }
        RosterAccess::NoCoachAccess(attached) => {
            coach_access_off = attached.into_iter().map(|group| group.id).collect();
        }
        RosterAccess::NotACoach => {}
    }
    if let Some(pin) = pin {
        groups.retain(|g| g.id.to_string() == pin);
    }
    Ok(Readable {
        groups,
        coach_access_off,
    })
}

/// The groups a call resolves the named member in.
enum ScanScope {
    /// No room is published to: every group the caller shares, or the one
    /// the model's `group_id` names.
    Private(Option<String>),
    /// A group's room: that group alone, whatever `group_id` says.
    Room(String),
}

impl ScanScope {
    /// The one group the scan is narrowed to, when it is narrowed.
    fn pin(&self) -> Option<&str> {
        match self {
            Self::Private(pin) => pin.as_deref(),
            Self::Room(group) => Some(group),
        }
    }

    /// Whether a name that resolved to no one here is answered as coach
    /// access being off, for a requester attached to `attached` as their
    /// coach while it is off: when the scan covered one of those groups —
    /// every group they share, or the one group it was narrowed to. A scan
    /// narrowed to any other group, by its room or by `group_id`, read that
    /// group alone, so a miss there is a miss.
    fn answers_coach_access_off(&self, attached: &[Uuid]) -> bool {
        self.pin().map_or(!attached.is_empty(), |pin| {
            attached.iter().any(|id| id.to_string() == pin)
        })
    }
}

/// The scope `context`'s call resolves a member in. The outer `Err` is a
/// repository failure; the inner `Err` the refusal.
///
/// A room's reply is read by every member, so the room pins the scan
/// server-side: `group_id` is the model's to pass and never what keeps
/// another group's member out of the room. A conversation that does not
/// resolve for the caller may be any room, so it is refused, not scanned.
async fn scan_scope(
    context: &ToolExecutionContext,
    arg_group: Option<&str>,
) -> AppResult<Result<ScanScope, ToolResult>> {
    Ok(match call_room(context).await? {
        CallRoom::Private => Ok(ScanScope::Private(arg_group.map(str::to_owned))),
        CallRoom::Group(group) => Ok(ScanScope::Room(group)),
        CallRoom::Unresolved => Err(coach_scope::refusal(
            "room_unresolved",
            "A group member's training is not read here — this conversation could not be \
             confirmed as private to you or as that group's room. Call `answer_privately` when \
             it is offered, so the asker is answered privately.",
        )),
    })
}

/// What a scan of the requester's readable groups found.
struct Scan {
    /// The peers whose display name matched.
    matches: Vec<MemberMatch>,
    /// Whether the requester themself matched — the signal for the
    /// self-query redirect.
    requester_matched: bool,
    /// The groups the coach rule kept out of the scan
    /// ([`Readable::coach_access_off`]).
    coach_access_off: Vec<Uuid>,
}

/// Scan the requester's readable groups for members whose display name
/// contains `query_lower`.
///
/// `list_groups_for_user` is requester-scoped and cross-tenant, so any match
/// proves shared membership without trusting a conversation tenant; a `pin`
/// narrows the scan to that one group, so the consent read is the member's
/// consent for THAT group and never one granted elsewhere.
async fn scan_shared_rosters(
    data: &DataContext,
    requester: Uuid,
    query_lower: &str,
    pin: Option<&str>,
) -> AppResult<Scan> {
    let Readable {
        groups,
        coach_access_off,
    } = readable_groups(data, requester, pin).await?;
    let mut matches: Vec<MemberMatch> = Vec::new();
    let mut requester_matched = false;
    for group in &groups {
        let members = data
            .repos()
            .groups
            .list_members(&group.id.to_string())
            .await?;
        for member in members {
            if member.left_at.is_some() {
                continue;
            }
            let display_name = fetch_user_display_name(data.repos(), member.user_id).await;
            if !display_name.to_lowercase().contains(query_lower) {
                continue;
            }
            if member.user_id == requester {
                requester_matched = true;
                continue;
            }
            matches.push(MemberMatch {
                group_id: group.id,
                group_name: group.name.clone(),
                group_allows_sharing: group.peer_data_sharing,
                requester_is_coach: group.requester_is_coach,
                display_name,
                member,
            });
        }
    }
    Ok(Scan {
        matches,
        requester_matched,
        coach_access_off,
    })
}

/// The refusal for a name no member of the scanned groups carries.
///
/// In a room it never says whether the name belongs to another group: the
/// room reads the reply, so it says the same for every name, and the asker
/// is answered privately, where whether they may read that member is decided
/// (carnet#2048).
fn no_match(query: &str, scope: &ScanScope) -> Value {
    json!({ "reason": "no_match", "error": no_match_message(query, scope) })
}

/// What [`no_match`] tells the model.
fn no_match_message(query: &str, scope: &ScanScope) -> String {
    match scope {
        ScanScope::Private(_) => format!(
            "No group member matching '{query}' was found in your group(s). \
             They must be a member of a group you share."
        ),
        ScanScope::Room(_) => format!(
            "No member of this room's group matches '{query}'. Another group's members are \
             never read here, where every member reads the reply: call `answer_privately` when \
             it is offered, so the asker is answered privately."
        ),
    }
}

/// Collapse the match set to one member's rows, or an error payload
/// explaining why resolution failed (none found / ambiguous across distinct
/// users).
///
/// The rows are every group the member was matched in, those whose consent
/// covers the requester first, so the read is authorized through the most
/// permissive shared context and a refusal reports it.
fn resolve_unique_peer<'matches>(
    matches: &'matches [MemberMatch],
    query: &str,
    scope: &ScanScope,
) -> Result<Vec<&'matches MemberMatch>, Value> {
    let Some(first) = matches.first() else {
        return Err(no_match(query, scope));
    };

    // Ambiguous only when DISTINCT users match — the same peer appearing in
    // several shared groups is not ambiguous.
    let first_id = first.member.user_id;
    if matches.iter().any(|m| m.member.user_id != first_id) {
        let mut names: Vec<String> = matches.iter().map(|m| m.display_name.clone()).collect();
        names.sort();
        names.dedup();
        return Err(json!({
            "reason": "ambiguous",
            "error": format!(
                "'{query}' is ambiguous — multiple members match: {}. Use a more specific name.",
                names.join(", ")
            )
        }));
    }

    let mut rows: Vec<&MemberMatch> = matches.iter().collect();
    rows.sort_by_key(|row| !shares_with_requester(row));
    Ok(rows)
}

/// Whether the member's consent in this group covers the requester: their
/// coach consent for the group's coach, their peer consent under the group's
/// switch for anyone else. It orders the rows only; the read itself is
/// authorized by [`authorize`].
const fn shares_with_requester(row: &MemberMatch) -> bool {
    if row.requester_is_coach {
        row.member.coach_sharing_consent
    } else {
        member_reads::peer_read_allowed(row.group_allows_sharing, &row.member)
    }
}

/// The member the requester may read, and how.
struct AuthorizedRead {
    /// The member's display name.
    display_name: String,
    /// The id of the group the read is authorized through.
    group_id: Uuid,
    /// That group's name.
    group_name: String,
    /// What the coaching gates answered, when the requester reads them as
    /// that group's human coach; `None` for a peer's read.
    as_coach: Option<CoachedAthleteAccess>,
    /// The membership the read is authorized through: whose record, in
    /// which group, a peer's read goes on.
    membership: GroupMember,
}

/// Authorize the requester's read of the member `rows` hold, trying each row
/// in turn: the group's human coach through [`read_subject::coached_read`]
/// (the gates every coach read of a coached athlete asks, training class),
/// anyone else by the peer rule. When no row authorizes it, the first row's
/// refusal is the answer, so the most permissive shared context is reported.
///
/// The outer `Err` is a repository failure; the inner `Err` the refusal.
async fn authorize(
    data: &DataContext,
    requester: Uuid,
    rows: &[&MemberMatch],
    query: &str,
    scope: &ScanScope,
) -> AppResult<Result<AuthorizedRead, ToolResult>> {
    let mut first_refusal = None;
    for row in rows {
        let refused = if row.requester_is_coach {
            match read_subject::coached_read(
                data.repos(),
                requester,
                row.member.user_id,
                row.group_id,
                DataClass::Training,
            )
            .await?
            {
                Ok(access) => {
                    return Ok(Ok(AuthorizedRead {
                        display_name: access.display_name.clone(),
                        group_id: row.group_id,
                        group_name: access.group.name.clone(),
                        as_coach: Some(access),
                        membership: row.member.clone(),
                    }));
                }
                // The two gates that fail before the member is shown to be
                // the requester's (a membership that changed since the scan)
                // read as no match.
                Err(refused) => refused.tool_error(TOOL_NAME, |_| no_match_message(query, scope)),
            }
        } else {
            match peer_read(data, row, query, scope).await? {
                Ok(read) => return Ok(Ok(read)),
                Err(refused) => refused,
            }
        };
        first_refusal.get_or_insert(refused);
    }
    Ok(Err(first_refusal.unwrap_or_else(|| {
        ToolResult::error(no_match(query, scope))
    })))
}

/// A fellow member's read of `row`, by the peer rule. A member who owes the
/// Terms reads as no match, never named (carnet#1081).
///
/// The outer `Err` is a repository failure; the inner `Err` the refusal.
async fn peer_read(
    data: &DataContext,
    row: &MemberMatch,
    query: &str,
    scope: &ScanScope,
) -> AppResult<Result<AuthorizedRead, ToolResult>> {
    if !member_reads::peer_read_allowed(row.group_allows_sharing, &row.member) {
        return Ok(Err(ToolResult::error(peer_refusal(row))));
    }
    if !member_reads::peer_reads(data.repos(), row.group_allows_sharing, Some(&row.member)).await? {
        return Ok(Err(ToolResult::error(no_match(query, scope))));
    }
    Ok(Ok(AuthorizedRead {
        display_name: row.display_name.clone(),
        group_id: row.group_id,
        group_name: row.group_name.clone(),
        as_coach: None,
        membership: row.member.clone(),
    }))
}

/// Why a fellow member may not read `resolved`: the group's peer switch is
/// off, or the member has not shared with the group.
fn peer_refusal(resolved: &MemberMatch) -> Value {
    if !resolved.group_allows_sharing {
        return json!({
            "reason": "sharing_disabled",
            "error": format!(
                "Peer data sharing is disabled for group '{}'.",
                resolved.group_name
            )
        });
    }
    json!({
        "reason": "no_consent",
        "error": format!(
            "{} hasn't shared their data with the group yet. They can opt in with `/group consent yes`.",
            resolved.display_name
        )
    })
}

/// Project an activity to the compact shape the agent reasons over. Mirrors the
/// fields an agent asks about (distance, duration, climbing, power, HR) without
/// the full activity payload's timeseries/laps token cost.
fn project_activity(a: &Activity) -> GroupMemberActivity {
    GroupMemberActivity {
        id: a.id().to_owned(),
        name: display_line(a.name(), ACTIVITY_NAME_MAX_CHARS),
        sport: format!("{:?}", a.sport_type()),
        start_date: a.start_date().to_rfc3339(),
        distance_km: a.distance_meters().map(|m| m / 1000.0),
        duration_seconds: a.duration_seconds(),
        elevation_gain_m: a.elevation_gain(),
        average_heart_rate: a.average_heart_rate(),
        max_heart_rate: a.max_heart_rate(),
        average_power: a.average_power(),
        max_power: a.max_power(),
        calories: a.calories(),
        provider: backend_resolver::activity_origin(a.provider(), a.source()).to_owned(),
    }
}

/// One of a group member's activities, as the consent-gated peer read
/// reports it.
///
/// A deliberately narrow projection: this is another athlete's data, shown
/// because they consented to share it with the group, so it carries what a
/// training partner would compare against and nothing more. No GPS track, no
/// notes, no device details.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GroupMemberActivity {
    /// Provider-scoped activity identifier.
    pub id: String,
    /// The activity's title.
    pub name: String,
    /// Sport, as the provider classified it.
    pub sport: String,
    /// RFC 3339 start timestamp.
    pub start_date: String,
    /// Distance in kilometres; absent for an activity with no distance.
    pub distance_km: Option<f64>,
    /// Moving time in seconds, exact enough to derive pace from.
    pub duration_seconds: u64,
    /// Elevation gained in metres; absent when the device recorded none.
    pub elevation_gain_m: Option<f64>,
    /// Mean heart rate; absent without a strap.
    pub average_heart_rate: Option<u32>,
    /// Peak heart rate; absent without a strap.
    pub max_heart_rate: Option<u32>,
    /// Mean power in watts; absent without a meter.
    pub average_power: Option<u32>,
    /// Peak power in watts; absent without a meter.
    pub max_power: Option<u32>,
    /// Energy in kilocalories, as the provider estimated it.
    pub calories: Option<u32>,
    /// Which provider the activity came from.
    pub provider: String,
}

/// What `get_group_member_activities` answers with.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GroupMemberActivitiesResult {
    /// The member whose activities these are, by display name — never their
    /// account identifier.
    pub member: String,
    /// The group the consent was granted through.
    pub group: String,
    /// How many activities came back, after de-duplication and the limit.
    pub count: usize,
    /// The activities, newest first.
    pub activities: Vec<GroupMemberActivity>,
}

/// Fetch a consenting group member's activities (consent-gated peer fetch).
#[derive(Debug)]
pub struct GetGroupMemberActivitiesTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for GetGroupMemberActivitiesTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "member".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "The member's display name as the group roster shows it, e.g. 'Raph'."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "group_id".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Id of one group you share, to search only it. In a group's room only that \
                     room's group is ever searched, whatever is passed."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "sport_type".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("Sport filter, e.g. 'ride'.".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "after".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some(
                    "Unix epoch-second lower bound; with `before`, bounds a specific past \
                     race or date range."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "before".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Unix epoch-second upper bound.".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "limit".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Max activities to return (1-100, default 30).".to_owned()),
                ..Default::default()
            },
        );

        let schema = object_schema(properties, Some(vec!["member".to_owned()]));

        answers_with::<GroupMemberActivitiesResult>(task_capable(tool_definition(
            "get_group_member_activities",
            "Fetch a consenting group member's recent or past activities: a peer's data, \
             where get_activities returns only the caller's own. Returns an error (not data), \
             whose `reason` says why, if the member has not shared their data with you: with \
             the group via `/group consent yes`, or with you as the group's coach (joining \
             grants it, `/group consent coach no` revokes it).",
            schema,
            annotations(
                "Get group member activities",
                Effect::ReadOnly,
                Reach::AthleteAccount,
            ),
        )))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let Some(member_query) = args
                .get("member")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(ToolResult::error(json!({
                    "error": "Missing required 'member' argument (the group member's roster display name)."
                })));
            };

            let requester = context.user_id;
            let runtime = &context.resources;
            let data = runtime.data();

            // Resolve the target peer in the groups this conversation may
            // read: the room's own, or every group the requester shares.
            let query_lower = member_query.to_lowercase();
            let arg_group = args
                .get("group_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let scope = match scan_scope(&context, arg_group).await? {
                Ok(scope) => scope,
                Err(refused) => return Ok(refused),
            };
            let Scan {
                mut matches,
                requester_matched,
                coach_access_off,
            } = scan_shared_rosters(&data, requester, &query_lower, scope.pin()).await?;
            let for_coach_assistant = coach_assistant::serving_coach_assistant();

            // A self-lookup used to fall through to the generic "no member
            // matching" error — a dead end with no gradient out, since no
            // retry of your own name can ever succeed. Name the actual
            // mistake and the tool that serves it instead.
            if matches.is_empty() && requester_matched {
                return Ok(ToolResult::error(json!({
                    "reason": "self",
                    "error": format!(
                        "'{member_query}' is you, the requester. This tool reads a \
                         consenting PEER's activities; your own activities come from \
                         `get_activities`. Where `get_activities` is not available, \
                         the requester is this group's coach and their own training is \
                         not read here: call `answer_privately` when it is offered, so \
                         they are answered privately."
                    )
                })));
            }

            // Attached to a group as its coach with coach access off: no
            // member was matched for them as its coach, so a miss says that
            // and never whether one of that group's members carries the name.
            if matches.is_empty() && scope.answers_coach_access_off(&coach_access_off) {
                return Ok(coach_scope::refusal(
                    NO_COACH_ACCESS,
                    read_subject::COACH_ACCESS_OFF,
                ));
            }

            // The AI assistant a coach connects reads a member as their coach
            // only, and only one who allowed it (carnet#1511): a peer's
            // in-group sharing never reaches an outside assistant, and a
            // member left out answers as no one, so it never learns which.
            if for_coach_assistant {
                matches.retain(|row| row.requester_is_coach && coach_assistant::includes(&row.member));
                if matches.is_empty() {
                    let mut message = coach_assistant::not_included_message(member_query);
                    // The no-group note is for an admin who leads no active
                    // group (Q24); an admin who leads one just missed a name.
                    if coach_assistant::says_admin_no_group_note(ctx.is_admin)
                        && matches!(
                            roster_access(data.repos(), requester).await?,
                            RosterAccess::NotACoach
                        )
                    {
                        message.push(' ');
                        message.push_str(coach_assistant::ADMIN_NO_GROUP_NOTE);
                    }
                    return Ok(ToolResult::error(json!({ "reason": "no_match", "error": message })));
                }
            }

            let rows = match resolve_unique_peer(&matches, member_query, &scope) {
                Ok(rows) => rows,
                Err(payload) => return Ok(ToolResult::error(payload)),
            };
            let peer_id = rows[0].member.user_id;

            // Authorization: the gates the requester's standing calls for.
            let resolved = match authorize(&data, requester, &rows, member_query, &scope).await? {
                Ok(resolved) => resolved,
                Err(refused) => return Ok(refused),
            };

            info!(
                requester = %requester,
                peer = %peer_id,
                as_coach = resolved.as_coach.is_some(),
                in_room = matches!(scope, ScanScope::Room(_)),
                "get_group_member_activities: authorized consent-gated member fetch"
            );
            // The read goes on the member's own record before anything of
            // theirs is read: a coach's as a coach read (carnet#1445), a
            // fellow member's as a peer read (carnet#1543).
            if let Some(access) = &resolved.as_coach {
                read_subject::record_coach_read(
                    data.repos(),
                    access,
                    requester,
                    TOOL_NAME,
                    CoachReadClass::Training,
                )
                .await?;
            } else {
                read_subject::record_peer_read(
                    data.repos(),
                    &resolved.membership,
                    requester,
                    TOOL_NAME,
                )
                .await?;
            }
            // What the turn derives from here on carries this member's data,
            // read as the coach or as a peer (carnet#1174, carnet#1511 call 19).
            ai_scope::note_member_read(if resolved.as_coach.is_some() {
                CarriedRead::coach(peer_id, resolved.group_id, requester)
            } else {
                CarriedRead::peer(peer_id, Some(resolved.group_id))
            });

            // Query params.
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(DEFAULT_PEER_ACTIVITY_LIMIT)
                .clamp(1, MAX_PEER_ACTIVITY_LIMIT);
            let before = args.get("before").and_then(Value::as_i64);
            let after = args.get("after").and_then(Value::as_i64);
            let sport_filter = args
                .get("sport_type")
                .and_then(Value::as_str)
                .map(str::to_lowercase);
            let params = ActivityQueryParams {
                limit: Some(limit),
                offset: None,
                before,
                after,
            };

            // Fetch under the peer's OWN connection tenant(s) — cross-tenant lookup,
            // so a peer whose Strava lives in a non-host tenant still resolves.
            // Errors propagate: a repo failure answered with an empty `ok` would
            // read downstream as "the peer didn't train".
            let connections = data
                .repos()
                .provider_connections
                .get_for_user(peer_id, None)
                .await?;
            if connections.is_empty() {
                return Ok(ToolResult::error(json!({
                    "reason": "no_source",
                    "error": format!(
                        "{} has no connected training data source, so there are no \
                         activities to fetch for them.",
                        resolved.display_name
                    )
                })));
            }
            // `fetch_provider_activities` returns `None` when the live fetch
            // fails and the stale cache is empty. Every connection failing is an
            // outage, and it must be reported as one: the old unconditional
            // `ok(count: 0)` taught the agent the peer had not trained.
            // A successful fetch that genuinely finds nothing in the window
            // still answers `ok` with a zero count — that emptiness is real.
            // Each connection is read under the member's own AI consents in
            // the tenant it lives under, never the requester's (carnet#1419).
            // A grant beside a usr/pwd session of its provider is passed
            // over: its name resolves to the session (carnet#1494), so
            // a read of it too would read the session a second time, and the
            // session's own read serves the grant's stored rows.
            let mut activities = Vec::new();
            let mut any_fetch_succeeded = false;
            for conn in &connections {
                if connection_grant_beside_session(runtime, peer_id, conn).await {
                    continue;
                }
                let fetch = fetch_provider_activities(
                    runtime,
                    &conn.provider,
                    peer_id,
                    &conn.tenant_id,
                    &params,
                );
                // A tenant id that does not parse reads the notice defaults, as
                // a call made without a tenant does.
                let tenant = Uuid::parse_str(&conn.tenant_id).unwrap_or_default();
                // The peer's data: what it owes is owed on them (carnet#1464).
                // Boxed: the scope would otherwise ride inline in the tool's
                // own future.
                let fetch = Box::pin(ai_scope::reading_about(peer_id, fetch));
                if let Some(fetched) =
                    provider_notice::under_subject_ai_consent(data.repos(), tenant, peer_id, fetch)
                        .await
                {
                    any_fetch_succeeded = true;
                    activities.extend(fetched);
                }
            }
            if !any_fetch_succeeded {
                return Ok(ToolResult::error(json!({
                    "reason": "fetch_failed",
                    "error": format!(
                        "Couldn't fetch {}'s activities right now — their data source \
                         did not respond. This is a temporary failure, not evidence \
                         they haven't trained.",
                        resolved.display_name
                    )
                })));
            }

            let (mut activities, _) = merge_duplicates(activities, &DedupConfig::from_env());
            if let Some(sport) = &sport_filter {
                activities.retain(|a| format!("{:?}", a.sport_type()).to_lowercase().contains(sport));
            }
            activities.sort_by_key(|a| Reverse(a.start_date()));
            activities.truncate(limit);

            let rendered: Vec<GroupMemberActivity> =
                activities.iter().map(project_activity).collect();
            ok_typed(
                "get_group_member_activities",
                GroupMemberActivitiesResult {
                    member: resolved.display_name.clone(),
                    group: resolved.group_name.clone(),
                    count: rendered.len(),
                    activities: rendered,
                },
            )
        }
        .await;
        tool_result_to_response(result)
    }
}

// Guardian security classifications (see `crate::security`). Co-located here so
// each impl sits under this module's existing feature gate; the compiler forces
// every registered tool to classify (the registry stores `Arc<dyn RuntimeTool>`).
// A coach's tool over other members' data: listed and run over every
// transport for a human coach or an admin (`crate::tool_access`), and
// externally it shows only the members who allowed their coach's assistant
// (`crate::coach_assistant`).
// A coach's group: its members' sessions by name, and their plans.
crate::declare_security!(
    GetGroupMemberActivitiesTool => empty; coach_in_any_group_room,
    reads: ToolData::own(&[Stream::Workout, Stream::WorkoutRoute])
        .with_athlete_text(),
);

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{ActivityBuilder, SportType};

    use super::*;

    #[test]
    fn a_peer_activity_carries_its_exact_duration() {
        let start = Timestamp::parse_from_rfc3339("2026-10-13T17:00:00Z").unwrap();
        let run = ActivityBuilder::new("r1", "Course", SportType::Run, start, 3_239, "strava")
            .distance_meters(6_100.0)
            .build();
        assert_eq!(project_activity(&run).duration_seconds, 3_239);
    }

    #[test]
    fn a_session_read_peer_activity_names_the_service_not_the_backend() {
        let start = Timestamp::parse_from_rfc3339("2026-10-13T17:00:00Z").unwrap();
        for origin in ["garmin", "strava", "coros", "trainingpeaks"] {
            let ride =
                ActivityBuilder::new("g1", "Sortie", SportType::Ride, start, 3_600, "sciotte")
                    .source(origin)
                    .build();
            let projected = project_activity(&ride);
            assert_eq!(projected.provider, origin);
            let said = serde_json::to_string(&projected).unwrap();
            assert!(!said.to_lowercase().contains("sciotte"), "{said}");
        }
        let oauth = ActivityBuilder::new("s1", "Ride", SportType::Ride, start, 3_600, "strava")
            .source("garmin")
            .build();
        assert_eq!(
            project_activity(&oauth).provider,
            "strava",
            "a device is no connection"
        );
    }
}

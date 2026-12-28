// ABOUTME: The group a turn's prompt carries: its members' cards, for a sender who may still read the group
// ABOUTME: Resolves the readable cards of a group-bound conversation and narrows a coach's to the athlete named
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What a group-bound conversation gives a turn's prompt: the group, and the
//! cards of the members its sender may read.

use std::collections::BTreeSet;

use pierre_core::errors::AppResult;
use pierre_core::models::groups::{GroupMember, MemberFitnessSnapshot};
use pierre_core::models::TenantId;
use pierre_database::repositories::CoachReadSurface;
use pierre_tool_runtime::coach_group_view::{gate_group_view, record_peer_view};
use pierre_tool_runtime::group_fitness::fetch_member_snapshots_in;
use tracing::{info, warn};
use uuid::Uuid;

use super::peer_grounding::mentioned_peers;
use crate::room_relay::shares_with_the_room;
use crate::ChatPipelineContext;

/// Resolve group context strictly from the conversation record's
/// `group_id`.
///
/// Group context (member snapshots, group-scoped prompt injection) is
/// opt-in: a conversation must be explicitly created with
/// `group_id = Some(...)` to receive it. 1:1 personal conversations —
/// where `group_id` is `None` — never auto-attach to a group the user
/// happens to belong to. Doing so would leak another group member's
/// fitness data into a private chat and confuse the LLM about whose
/// activities the user is asking about.
///
/// Returns `(Some(group_id), snapshots)` when the conversation is
/// group-scoped and members are found, or `(None, empty_vec)` otherwise.
///
/// `left_out` is a member whose card the turn must not carry: the group's
/// coach on their seat, whose own training is not the group's. Their data is
/// never read, so nothing it owes reaches the reply (carnet#1464).
///
/// When `viewer`, the turn's sender, is the group's human coach, the cards
/// are the coach's view of the group ([`gate_group_view`]): each member who
/// shares with the coach is asked the coach-read gate, and each read it lets
/// through goes on the member's record as a `group_room` read, once a day,
/// before their snapshot is fetched under their home tenant (carnet#1445). A
/// member it refuses gets no card and nothing of theirs is read. Any other
/// sender's turn reads every member but one owing the Terms (carnet#1081), as
/// `GroupService::inject_group_context`'s visibility rule then filters; each
/// member it shows them goes on the member's record as a peer's `group_room`
/// read, once a day ([`record_peer_view`], carnet#1543).
///
/// `room_reads_reply` is set when the whole room reads the reply as it is
/// posted, a messaging group chat bound to the group: the coach's cards are
/// then only those of the members who share with the room
/// ([`crate::room_relay::shares_with_the_room`]), so the reply never draws
/// on data the coach alone may read, and no other member is asked the gate
/// or read (carnet#1511 design call 6). In the app the coach's view stays
/// whole: the transcript serves the reply to each member by their own rule.
///
/// # Errors
///
/// Returns the repository error from the check that the sender may read the
/// group, from the coach's gate or from a read's record: the turn is refused
/// rather than run for a sender nobody could check, or read with a read left
/// off a member's record. A failed member or group lookup reads nobody, and
/// is otherwise swallowed (the context degrades to no card).
pub async fn resolve_group_context(
    ctx: &ChatPipelineContext,
    conversation_group_id: Option<&str>,
    tool_tenant_id: TenantId,
    viewer: Uuid,
    left_out: Option<Uuid>,
    room_reads_reply: bool,
) -> AppResult<(Option<String>, Vec<MemberFitnessSnapshot>)> {
    let Some(gid) = conversation_group_id else {
        return Ok((None, Vec::new()));
    };

    let members = ctx.repos.groups.list_members(gid).await.unwrap_or_default();
    // Whether the sender is the group's human coach decides whose cards the
    // turn may read, so a group that cannot be read reads no one.
    let group = match ctx.repos.groups.get_group(gid, tool_tenant_id).await {
        Ok(Some(group)) => group,
        Ok(None) => return Ok((Some(gid.to_owned()), Vec::new())),
        Err(e) => {
            warn!(group_id = %gid, error = %e, "group context: the group is unreadable; no member card is read");
            return Ok((Some(gid.to_owned()), Vec::new()));
        }
    };
    // A thread outlives its owner's membership. Once they may no longer read
    // the group, a turn in it is answered as a private one: no group block, no
    // member's card (carnet#2195).
    if !ctx
        .repos
        .groups
        .admits_member_or_coach(gid, viewer, tool_tenant_id)
        .await?
    {
        info!(group_id = %gid, "group context: the sender may not read this group; the turn carries none of it");
        return Ok((None, Vec::new()));
    }
    let readers: Vec<(Uuid, TenantId)> = if group.coach_user_id == Some(viewer) {
        let asked: Vec<GroupMember> = members
            .iter()
            .filter(|member| !room_reads_reply || shares_with_the_room(&group, member))
            .cloned()
            .collect();
        gate_group_view(
            &ctx.repos,
            &group,
            &asked,
            viewer,
            tool_tenant_id,
            CoachReadSurface::GroupRoom,
        )
        .await?
        .readable
    } else {
        // The cards this sender is shown are their peers' reads, each on the
        // member's record once a day before anything is read (carnet#1543),
        // none of a member who owes the Terms (carnet#1081).
        record_peer_view(
            &ctx.repos,
            &group,
            &members,
            viewer,
            CoachReadSurface::GroupRoom,
        )
        .await?
        .iter()
        .map(|m| (m.user_id, tool_tenant_id))
        .collect()
    };
    let readers: Vec<(Uuid, TenantId)> = readers
        .into_iter()
        .filter(|&(member, _)| Some(member) != left_out)
        .collect();

    let snapshots = fetch_member_snapshots_in(&ctx.tool_runtime, &readers).await;
    Ok((Some(gid.to_owned()), snapshots))
}

/// The members whose cards a coach's room turn carries, when its message is
/// about one athlete: the roster members `message` names, when they are all
/// one athlete. `None` carries every card.
///
/// A coach writing about one athlete gets an answer from that athlete's card
/// alone, so nothing another member's card holds informs the reply, and the
/// Garmin attribution the reply owes is that athlete's (carnet#1464). A
/// message naming no one, or two members, is about the room: every card is
/// carried, and every card's data is owed. Matching is the same deterministic
/// name match peer grounding runs ([`mentioned_peers`]), the coach excluded.
#[must_use]
pub(crate) fn card_scope(
    message: &str,
    roster: &[MemberFitnessSnapshot],
    coach: Uuid,
) -> Option<BTreeSet<Uuid>> {
    let [named] = mentioned_peers(message, roster, coach).try_into().ok()?;
    let scope: BTreeSet<Uuid> = roster
        .iter()
        .filter(|member| member.user_id != coach && member.display_name == named.display_name)
        .map(|member| member.user_id)
        .collect();
    (!scope.is_empty()).then_some(scope)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::groups::OvertrainingRiskLevel;

    use super::*;

    /// A roster member named `name`, with no training.
    fn member(name: &str) -> MemberFitnessSnapshot {
        MemberFitnessSnapshot {
            user_id: Uuid::new_v4(),
            display_name: name.to_owned(),
            ctl: None,
            atl: None,
            tsb: None,
            form_ctl: None,
            weekly_volume_km: Some(0.0),
            previous_week_volume_km: None,
            weekly_activity_count: Some(0),
            weekly_duration_seconds: Some(0),
            primary_sport: None,
            vdot: None,
            overtraining_risk: OvertrainingRiskLevel::Low,
            days_since_last_activity: None,
            last_activity_per_provider: HashMap::new(),
            recent_activities: Vec::new(),
            needs_reauth_providers: Vec::new(),
            served_stale: false,
            timezone: None,
            deep_fatigue_mornings: Vec::new(),
            computed_at: Timestamp::now(),
            garmin_contribution: None,
        }
    }

    /// A coach's message naming one athlete carries her card alone; one
    /// naming two members, no one, or only the coach carries every card
    /// (carnet#1464).
    #[test]
    fn a_coachs_message_scopes_the_cards_to_the_one_athlete_it_names() {
        let roster = [
            member("Cole Coach"),
            member("Mira Lambert"),
            member("Olga Petrova"),
        ];
        let (coach, mira) = (roster[0].user_id, roster[1].user_id);

        assert_eq!(
            card_scope("Comment va Mira ?", &roster, coach),
            Some(BTreeSet::from([mira])),
            "a message naming one athlete carries her card alone"
        );
        for (message, about) in [
            ("Mira et Olga ont bien roulé ?", "two members"),
            ("Comment va le groupe ?", "no one"),
            ("Cole a besoin de repos ?", "only the coach"),
        ] {
            assert_eq!(
                card_scope(message, &roster, coach),
                None,
                "a message naming {about} is about the room: every card is carried"
            );
        }
    }
}

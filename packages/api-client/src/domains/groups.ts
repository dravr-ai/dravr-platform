// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Groups domain API - create, read, manage, invite and leave a coaching group
// ABOUTME: Joining a group is the /group join command; chat creation is also /group create

import type { AxiosInstance } from 'axios';
import type {
  CoachingGroup,
  CreateGroupRequest,
  UpdateGroupRequest,
  UpdateMemberRoleRequest,
  UpdatePeerConsentRequest,
  CreateInviteRequest,
  GroupMember,
  GroupInvite,
  GroupAggregateStats,
  GroupWeeklyReport,
  GroupHealthFlag,
  GroupMembersResponse,
  GroupInvitesResponse,
  GroupStatsResponse,
  GroupWeeklyReportResponse,
  GroupHealthFlagsResponse,
  GroupPermissionsResponse,
  MemberGroupsResponse,
  GroupTranscriptEntry,
  GroupTranscriptPage,
  GroupTranscriptResponse,
  DelegatedConnection,
  DelegatedConnectionsResponse,
  DelegationRosterResponse,
  ProposeDelegatedConnectionRequest,
  ConfirmDelegatedConnectionRequest,
  CoachConsentsResponse,
  UpdateCoachConsentsRequest,
  CoachSharing,
  CoachSharingState,
  CoachReads,
  ClaimGroupCoachResponse,
  CreateGroupChatConnectionRequest,
  GroupChatConnectCode,
  GroupChatConnection,
  HeldGroupInviteResponse,
  HoldGroupInviteResponse,
  JoinHeldInviteResponse,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';

/**
 * Entries per page when a thread reads the room back: the most one page of the
 * transcript route holds, so the fewest round trips cover a thread's history.
 */
const ROOM_PAGE_SIZE = 200;

// Re-export types for consumers
export type {
  CoachingGroup,
  CreateGroupRequest,
  UpdateGroupRequest,
  GroupMember,
  GroupInvite,
  GroupAggregateStats,
  GroupWeeklyReport,
  GroupHealthFlag,
  GroupMembersResponse,
  GroupInvitesResponse,
  GroupStatsResponse,
  GroupWeeklyReportResponse,
  GroupHealthFlagsResponse,
  GroupPermissionsResponse,
  MemberGroupsResponse,
  DelegatedConnection,
  DelegatedConnectionsResponse,
  DelegationRosterResponse,
  ProposeDelegatedConnectionRequest,
  ConfirmDelegatedConnectionRequest,
  CoachConsentsResponse,
  UpdateCoachConsentsRequest,
  CoachSharing,
  CoachSharingState,
  CoachReads,
  CreateGroupChatConnectionRequest,
  GroupChatConnectCode,
  GroupChatConnection,
};

/**
 * Creates the groups API methods bound to an axios instance.
 */
export function createGroupsApi(axios: AxiosInstance) {
  /**
   * Read one page of the group's shared room transcript as the authenticated
   * member: the newest page, or with `before` the page ahead of that entry.
   *
   * The server keeps an unconsented member on the roster and every entry in
   * the room, withholding the words and the author of theirs — one
   * visibility rule, every surface, and a placeholder where a withheld entry
   * sits rather than a gap.
   */
  async function getTranscript(
    groupId: string,
    page: GroupTranscriptPage = {},
  ): Promise<GroupTranscriptResponse> {
    const params: GroupTranscriptPage = {};
    if (page.limit !== undefined) params.limit = page.limit;
    if (page.before !== undefined) params.before = page.before;
    const response = await axios.get<GroupTranscriptResponse>(
      ENDPOINTS.GROUPS.TRANSCRIPT(groupId),
      Object.keys(params).length === 0 ? undefined : { params },
    );
    return response.data;
  }

  return {
    // ==================== GROUP CRUD ====================

    /**
     * Create a group, the caller optionally as its human coach. A response
     * with no `coach_user_id` after `coach_is_me` means coach access is
     * pending — the server never grants it here.
     */
    async createGroup(request: CreateGroupRequest): Promise<CoachingGroup> {
      const response = await axios.post<CoachingGroup>(ENDPOINTS.GROUPS.CREATE, request);
      return response.data;
    },

    /**
     * Get a specific group by ID, as the caller reads it. Its human coach also
     * reads `solo_athlete` while the room holds exactly one athlete
     * (carnet#1249); create and update answer in the same shape.
     */
    async getGroup(groupId: string): Promise<CoachingGroup> {
      const response = await axios.get<CoachingGroup>(ENDPOINTS.GROUPS.GROUP(groupId));
      return response.data;
    },

    /** Update a group (admin/owner only) */
    async updateGroup(groupId: string, request: UpdateGroupRequest): Promise<CoachingGroup> {
      const response = await axios.put<CoachingGroup>(ENDPOINTS.GROUPS.GROUP(groupId), request);
      return response.data;
    },

    /** Delete (archive) a group (owner only) */
    async deleteGroup(groupId: string): Promise<void> {
      await axios.delete(ENDPOINTS.GROUPS.GROUP(groupId));
    },

    // ==================== MEMBERSHIP ====================

    /** Leave a group */
    async leaveGroup(groupId: string): Promise<void> {
      await axios.post(ENDPOINTS.GROUPS.LEAVE(groupId));
    },

    // ==================== HUMAN COACH ====================

    /**
     * Detach the group's human coach (admin/owner only). The coach is invited
     * by issuing a `kind: 'coach'` invite via {@link createInvite}; redemption
     * goes through the `/group join <code>` command like any other invite code.
     */
    async removeCoach(groupId: string): Promise<void> {
      await axios.delete(ENDPOINTS.GROUPS.COACH(groupId));
    },

    /**
     * Become the coach of a group the caller owns and that has no coach yet,
     * through the rule a coach-access grant applies: the caller must hold
     * coach access (carnet#1650).
     */
    async claimCoach(groupId: string): Promise<ClaimGroupCoachResponse> {
      const response = await axios.put<ClaimGroupCoachResponse>(ENDPOINTS.GROUPS.COACH(groupId));
      return response.data;
    },

    /**
     * Have the server hold the invite a `/groups/join/<code>` link carried,
     * against the signed-in account, pending or active (carnet#1648). A 400 or
     * 404 means the code is dead; a 403 with `details.reason`
     * `coach_invite_not_for_account` means a coach link this account may not
     * redeem, never worth retrying either; a 429, a 5xx or no answer is.
     */
    async holdInvite(code: string): Promise<HoldGroupInviteResponse> {
      const response = await axios.put<HoldGroupInviteResponse>(ENDPOINTS.GROUPS.HELD_INVITE, { code });
      return response.data;
    },

    /** The invite the server holds for the signed-in account, if any (carnet#1650). */
    async heldInvite(): Promise<HeldGroupInviteResponse> {
      const response = await axios.get<HeldGroupInviteResponse>(ENDPOINTS.GROUPS.HELD_INVITE);
      return response.data;
    },

    /**
     * Join the group the server holds an invite to for the caller (an active
     * account). Every decided outcome answers 200; a failed call keeps the
     * hold, and so does a `group_full` refusal.
     */
    async joinHeldInvite(): Promise<JoinHeldInviteResponse> {
      const response = await axios.post<JoinHeldInviteResponse>(ENDPOINTS.GROUPS.JOIN_HELD_INVITE);
      return response.data;
    },

    /** List members of a group */
    async listMembers(groupId: string): Promise<GroupMembersResponse> {
      const response = await axios.get<GroupMembersResponse>(ENDPOINTS.GROUPS.MEMBERS(groupId));
      return response.data;
    },

    /** Remove a member from a group (admin/owner only) */
    async removeMember(groupId: string, userId: string): Promise<void> {
      await axios.delete(ENDPOINTS.GROUPS.MEMBER(groupId, userId));
    },

    /** Update a member's role (owner only) */
    async updateMemberRole(
      groupId: string,
      userId: string,
      request: UpdateMemberRoleRequest,
    ): Promise<void> {
      await axios.put(ENDPOINTS.GROUPS.MEMBER_ROLE(groupId, userId), request);
    },

    /** Update own peer sharing consent */
    async updatePeerConsent(groupId: string, request: UpdatePeerConsentRequest): Promise<void> {
      await axios.put(ENDPOINTS.GROUPS.MY_CONSENT(groupId), request);
    },

    /** Whether the group's human coach sees the caller's training */
    async getCoachSharing(groupId: string): Promise<CoachSharingState> {
      const response = await axios.get<CoachSharingState>(ENDPOINTS.GROUPS.MY_COACH_SHARING(groupId));
      return response.data;
    },

    /** The caller stops or resumes sharing their training with the group's human coach */
    async updateCoachSharing(groupId: string, request: CoachSharing): Promise<CoachSharingState> {
      const response = await axios.put<CoachSharingState>(
        ENDPOINTS.GROUPS.MY_COACH_SHARING(groupId),
        request,
      );
      return response.data;
    },

    /** The caller's own record of the group's human coach reading their data */
    async getCoachReads(groupId: string): Promise<CoachReads> {
      const response = await axios.get<CoachReads>(ENDPOINTS.GROUPS.MY_COACH_READS(groupId));
      return response.data;
    },

    // ==================== CHAT APP CONNECTION ====================

    /**
     * Whether the group's room is connected to a chat app's group chat, and
     * whether the caller may change it (carnet#1683). Every member reads it.
     */
    async getChatConnection(groupId: string): Promise<GroupChatConnection> {
      const response = await axios.get<GroupChatConnection>(ENDPOINTS.GROUPS.CHAT_CONNECTION(groupId));
      return response.data;
    },

    /**
     * Mint a one-time code that connects the room to the group chat the agent's
     * bot is added to (owner or human coach only). A 409 means the room is
     * already connected; a 400 names a chat app the server does not connect.
     */
    async createChatConnection(
      groupId: string,
      request: CreateGroupChatConnectionRequest,
    ): Promise<GroupChatConnectCode> {
      const response = await axios.post<GroupChatConnectCode>(
        ENDPOINTS.GROUPS.CHAT_CONNECTION(groupId),
        request,
      );
      return response.data;
    },

    /** Disconnect the room from its group chat (owner or human coach only); a 404 means it was not connected. */
    async deleteChatConnection(groupId: string): Promise<void> {
      await axios.delete(ENDPOINTS.GROUPS.CHAT_CONNECTION(groupId));
    },

    // ==================== INVITES ====================

    /** Create a new invite for a group (admin/owner only) */
    async createInvite(groupId: string, request?: CreateInviteRequest): Promise<GroupInvite> {
      const response = await axios.post<GroupInvite>(ENDPOINTS.GROUPS.INVITES(groupId), request);
      return response.data;
    },

    /** List invites for a group */
    async listInvites(groupId: string): Promise<GroupInvitesResponse> {
      const response = await axios.get<GroupInvitesResponse>(ENDPOINTS.GROUPS.INVITES(groupId));
      return response.data;
    },

    /** Deactivate an invite (admin/owner only) */
    async deactivateInvite(groupId: string, inviteId: string): Promise<void> {
      await axios.delete(ENDPOINTS.GROUPS.INVITE(groupId, inviteId));
    },

    // ==================== COACHING-PLATFORM LINKS ====================

    /**
     * The group's live coaching-platform links: every one for the group's coach,
     * only their own for a member (`viewer` says which).
     */
    async listDelegatedConnections(groupId: string): Promise<DelegatedConnectionsResponse> {
      const response = await axios.get<DelegatedConnectionsResponse>(
        ENDPOINTS.GROUPS.DELEGATED_CONNECTIONS(groupId),
      );
      return response.data;
    },

    /**
     * The coach's coaching-platform roster, each athlete with its link in
     * this group and a suggested member: the platform the coach connected
     * (the response's `provider` names it). Cached ten minutes on the server;
     * `refresh` reads it live. A refusal carries `details.reason`.
     */
    async getDelegationRoster(
      groupId: string,
      options?: { refresh?: boolean },
    ): Promise<DelegationRosterResponse> {
      const response = await axios.get<DelegationRosterResponse>(
        ENDPOINTS.GROUPS.DELEGATION_ROSTER(groupId),
        options?.refresh ? { params: { refresh: true } } : undefined,
      );
      return response.data;
    },

    /** The coach links a roster athlete to a live member; the member confirms. */
    async proposeDelegatedConnection(
      groupId: string,
      request: ProposeDelegatedConnectionRequest,
    ): Promise<DelegatedConnection> {
      const response = await axios.post<DelegatedConnection>(
        ENDPOINTS.GROUPS.DELEGATED_CONNECTIONS(groupId),
        request,
      );
      return response.data;
    },

    /**
     * The member confirms a proposed link, consenting to their workouts on
     * the coaching platform being read through the coach's account, and
     * granting whichever of the link's offered consents `consents` names.
     * With no `consents` the request carries no body and grants nothing.
     */
    async confirmDelegatedConnection(
      groupId: string,
      connectionId: string,
      consents?: ConfirmDelegatedConnectionRequest,
    ): Promise<DelegatedConnection> {
      const response = await axios.post<DelegatedConnection>(
        ENDPOINTS.GROUPS.DELEGATED_CONNECTION_CONFIRM(groupId, connectionId),
        consents,
      );
      return response.data;
    },

    /**
     * What the caller, a live member, lets the group's coach do beyond
     * reading their training, and what the relationship offers.
     */
    async getCoachConsents(groupId: string): Promise<CoachConsentsResponse> {
      const response = await axios.get<CoachConsentsResponse>(ENDPOINTS.GROUPS.MY_COACH_CONSENTS(groupId));
      return response.data;
    },

    /**
     * The member grants or revokes what the group's coach may do; a consent
     * left out stays as it stands. Granting `wellness_read` over a standing
     * grant keeps it under the consent's current wording (stamped again);
     * revoking it deletes the wellness their links synced. Answers with the
     * consents as they now stand.
     */
    async updateCoachConsents(
      groupId: string,
      consents: UpdateCoachConsentsRequest,
    ): Promise<CoachConsentsResponse> {
      const response = await axios.put<CoachConsentsResponse>(
        ENDPOINTS.GROUPS.MY_COACH_CONSENTS(groupId),
        consents,
      );
      return response.data;
    },

    /**
     * End a link: the member declines or unlinks, the coach withdraws or
     * unlinks. The server derives which from the caller and the link's state.
     */
    async endDelegatedConnection(groupId: string, connectionId: string): Promise<void> {
      await axios.delete(ENDPOINTS.GROUPS.DELEGATED_CONNECTION(groupId, connectionId));
    },

    /**
     * The groups the caller is an active member of, each with their role and
     * human coach: the membership read the native iOS app's Settings coach
     * section uses (`useMyGroups` in ui-logic binds it).
     */
    async getMyGroups(): Promise<MemberGroupsResponse> {
      const response = await axios.get<MemberGroupsResponse>(ENDPOINTS.GROUPS.MINE);
      return response.data;
    },

    // ==================== PERMISSIONS ====================

    /** Check if the current user can create groups */
    async getPermissions(): Promise<GroupPermissionsResponse> {
      const response = await axios.get<GroupPermissionsResponse>(ENDPOINTS.GROUPS.PERMISSIONS);
      return response.data;
    },

    // ==================== ANALYTICS ====================

    /** Get aggregate stats for a group */
    async getStats(groupId: string): Promise<GroupStatsResponse> {
      const response = await axios.get<GroupStatsResponse>(ENDPOINTS.GROUPS.STATS(groupId));
      return response.data;
    },

    /**
     * Get the weekly report for a group (admin/owner only).
     *
     * The route wraps the report in `{ report, metadata }`, mirroring
     * {@link getStats}; the wrapper is what comes back so callers read the
     * same shape the server sends.
     */
    async getWeeklyReport(groupId: string): Promise<GroupWeeklyReportResponse> {
      const response = await axios.get<GroupWeeklyReportResponse>(
        ENDPOINTS.GROUPS.REPORT(groupId),
      );
      return response.data;
    },

    /** Get health flags for a group's members (admin/owner only) */
    async getHealthFlags(groupId: string): Promise<GroupHealthFlagsResponse> {
      const response = await axios.get<GroupHealthFlagsResponse>(ENDPOINTS.GROUPS.HEALTH(groupId));
      return response.data;
    },

    /** Read one page of the group's shared room transcript (see {@link getTranscript}). */
    getTranscript,

    /**
     * The room a group thread renders: its entries, oldest first, reaching
     * back to `since` — the oldest row of the caller's own conversation.
     *
     * The newest page always comes back, so a thread with no history of its
     * own still opens on what the room said last; older pages follow, each
     * read from the oldest entry the one before it held, until a page reaches
     * `since` or the room runs out. The per-member conversation the thread
     * also holds starts at `since`, so every row it shows sits among the room
     * said around it — no stretch of the thread shows one member's side only.
     * A withheld entry comes back as the server's placeholder, never dropped.
     */
    async readRoom(groupId: string, since?: string | null): Promise<GroupTranscriptEntry[]> {
      const reachBack = since ? Date.parse(since) : Number.NaN;
      const pages: GroupTranscriptEntry[][] = [];
      let before: string | undefined;
      for (;;) {
        const { entries } = await getTranscript(groupId, { limit: ROOM_PAGE_SIZE, before });
        pages.unshift(entries);
        const oldest = entries[0];
        if (!oldest || entries.length < ROOM_PAGE_SIZE || oldest.id === before) break;
        // No own history to reach back to, or this page already reaches it.
        if (Number.isNaN(reachBack) || Date.parse(oldest.created_at) <= reachBack) break;
        before = oldest.id;
      }
      return pages.flat();
    },
  };
}

export type GroupsApi = ReturnType<typeof createGroupsApi>;

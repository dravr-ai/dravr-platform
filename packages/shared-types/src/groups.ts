// ABOUTME: Shared TypeScript types for group coaching features
// ABOUTME: Groups, members, invites, roles, analytics, and request/response types

import type { GarminContribution } from './garmin-attribution.js';

// ========== ENUMS ==========

/** Role within a coaching group */
export type GroupRole = 'owner' | 'admin' | 'member';

/** What redeeming a group invite grants: athlete membership or coach attachment */
export type GroupInviteKind = 'member' | 'coach';

/** Overtraining risk level for a member */
export type OvertrainingRiskLevel = 'low' | 'moderate' | 'high';

/** Group-level metric trend direction */
export type GroupTrend = 'improving' | 'stable' | 'declining';

/** Detail level for member summary generation */
export type SummaryDetailLevel = 'roster' | 'weekly' | 'detailed';

/** Alert flag type for group members */
export type MemberFlag =
  | 'overreaching'
  | 'fresh_form'
  | 'personal_record'
  | 'deep_fatigue'
  | 'inactive'
  | 'volume_drop';

/** Severity level for health flags */
export type HealthFlagSeverity = 'info' | 'warning' | 'critical';

/** When the group's agent replies in the bound channel chat */
export type GroupRespondMode = 'all' | 'mentions';

/**
 * Where the group's weekly digest goes: nowhere (the default), posted into the
 * group's bound chat, or to the owner and admins only
 */
export type GroupDigestMode = 'off' | 'chat' | 'managers';

// ========== CORE TYPES ==========

/** A coaching group binding an agent persona to multiple athletes */
export interface CoachingGroup {
  id: string;
  tenant_id: string;
  name: string;
  description: string | null;
  agent_id: string;
  /** The AI agent's title as the caller reads it, or null when the agent cannot be resolved */
  agent_title: string | null;
  /** The AI agent's `@handle`, without the `@`, or null when it has none */
  agent_handle: string | null;
  owner_id: string;
  /** Human professional coach attached to oversee this group, if any */
  coach_user_id: string | null;
  /** The human coach's display name, else their email; null when no coach is attached */
  coach_display_name: string | null;
  peer_data_sharing: boolean;
  /** 'all' answers every member message; 'mentions' only explicitly-addressed ones */
  respond_mode: GroupRespondMode;
  /** 'off' sends nothing; 'chat' posts into the bound chat; 'managers' reaches only the owner and admins */
  digest_mode: GroupDigestMode;
  max_members: number;
  is_active: boolean;
  created_at: string;
  updated_at: string;
  /**
   * The room's one athlete (carnet#1249): sent only to the group's human
   * coach (`coach_user_id`), and only while exactly one active member other
   * than the coach remains — the room where the coach can draft that
   * athlete's plan with the agent privately. Absent for every other reader
   * and every other room.
   */
  solo_athlete?: SoloAthlete;
}

/**
 * The one athlete of a one-coach, one-athlete room.
 *
 * Mirrors `SoloAthleteResponse` in `pierre-services/src/coached_athlete.rs`.
 */
export interface SoloAthlete {
  user_id: string;
  /** The athlete's roster name: their display name, else the local part of their email. */
  display_name: string;
}

/**
 * A member within a coaching group, shaped as the members endpoint serialises it.
 * The server lists active members only — it filters on `left_at IS NULL` — and
 * keeps `tenant_id` and `left_at` off the wire, so neither belongs here.
 */
export interface GroupMember {
  id: string;
  group_id: string;
  user_id: string;
  role: GroupRole;
  peer_sharing_consent: boolean;
  consent_given_at: string;
  joined_at: string;
  display_name: string | null;
}

/** An invite code for joining a group */
export interface GroupInvite {
  id: string;
  group_id: string;
  tenant_id: string;
  code: string;
  /** Whether redeeming this invite grants membership or coach attachment */
  kind: GroupInviteKind;
  created_by: string;
  expires_at: string | null;
  max_uses: number | null;
  use_count: number;
  is_active: boolean;
  /** Whether redeeming it also approves a pending account: a coach's signup code */
  approves_signup: boolean;
  created_at: string;
  /**
   * How far the link got, for the group's owner and coach: present on the list
   * read (`GET /api/groups/:id/invites`), absent from the invite a create
   * returns (carnet#1650).
   */
  funnel?: GroupInviteFunnel;
}

/**
 * How far one invite link got, as Coach Home's pending row shows it: sent,
 * opened, account created, joined (carnet#1650). "Joined" is not here: the
 * athlete is then a member, and the group leaves the awaiting list.
 */
export interface GroupInviteFunnel {
  /**
   * Times the link's invite card was opened. Opens by the coach who sent it,
   * or by the group's owner or coach, are not counted.
   */
  open_count: number;
  /** When the card was last opened; null when it never was */
  last_opened_at: string | null;
  /**
   * Accounts the server holds this invite for that have not joined yet:
   * signed up, or signed in, from the link (carnet#1648's hold).
   */
  held_count: number;
  /** When the latest of those accounts took the hold; null when none holds it */
  last_held_at: string | null;
  /** Of `held_count`, how many were refused because the group is full */
  full_count: number;
}

/** Whether an invite link still works, as its public card reads it. */
export type GroupInvitePreviewStatus = 'live' | 'expired' | 'used_up' | 'inactive';

/**
 * Body of the public, rate-limited `GET /api/invites/:code`: what the invite
 * card at `/groups/join/<code>` shows before any form (carnet#1649). The code
 * is a bearer secret, so this is all it reveals: who sent the link, to which
 * group, and whether it still works. No ids, no member count. An unknown code
 * answers 404, the same for every code.
 */
export interface GroupInvitePreview {
  status: GroupInvitePreviewStatus;
  /** A member's invite, or the group's coach seat */
  kind: GroupInviteKind;
  /**
   * Who sent the link: their first name and last initial, e.g. "Jeremy B.";
   * null when they have no display name (never a stand-in, never the email)
   */
  inviter_name: string | null;
  /** One or two initials for the avatar, e.g. "JB"; null with the name */
  inviter_initials: string | null;
  group_name: string;
  /**
   * Whether the group has a human coach. Joining shares training with the
   * group's coach (ADR-002), so the card says what joining shares only when
   * there is one, and says the group has none otherwise.
   */
  has_coach: boolean;
  /** That coach's first name and last initial; null without a coach or a name */
  coach_name: string | null;
  /** When a live link stops working; null when it never expires */
  expires_at: string | null;
}

// ========== REQUEST TYPES ==========

/** Request to update a coaching group */
export interface UpdateGroupRequest {
  name?: string;
  description?: string;
  agent_id?: string;
  peer_data_sharing?: boolean;
  respond_mode?: GroupRespondMode;
  /** The group's attached human coach may send this field and no other */
  digest_mode?: GroupDigestMode;
  is_active?: boolean;
}

/**
 * Request to create a coaching group (onboarding's group step).
 * `coach_is_me` makes the caller its human coach when they hold coach access;
 * otherwise the group is created with no `coach_user_id` — access pending.
 */
export interface CreateGroupRequest {
  name: string;
  description?: string;
  /** The agent the group answers with, picked while creating the group */
  agent_id: string;
  coach_is_me?: boolean;
}

/** Request to update a member's role */
export interface UpdateMemberRoleRequest {
  role: GroupRole;
}

/** Request to update peer sharing consent */
export interface UpdatePeerConsentRequest {
  consent: boolean;
}

/**
 * The caller's own coach sharing in a group, read and set under
 * `/members/me/coach-sharing`: whether the group's human coach sees their
 * training, plan and messages in the group's chat. Joining grants it; the
 * member list the other members read never carries it.
 */
export interface CoachSharing {
  consent: boolean;
}

/**
 * The caller's coach sharing as the server answers its read and its write.
 * `assistant_notice_due` asks the apps to tell the member, once, that AI tools
 * the coach connects to Dravr read them by name while they share. Keeping or
 * stopping through the coach-sharing write from Dravr's own app answers it;
 * the same write over an API key leaves it due.
 */
export interface CoachSharingState extends CoachSharing {
  assistant_notice_due: boolean;
}

/** What a read of the athlete by their human coach read (carnet#1445). */
export type CoachReadDataClass = 'training' | 'wellness';

/**
 * One read of the caller's data by the group's human coach, through their
 * agent: who read, which kind of data, through which tool, and when.
 */
export interface CoachRead {
  /** The coach who read, by display name; null once their account is gone. */
  coach_name: string | null;
  /** The tool the coach's agent read the data through. */
  tool: string;
  /** Which kind of the athlete's data the read reached. */
  data_class: CoachReadDataClass;
  /** When the coach read it (RFC 3339). */
  read_at: string;
  /**
   * Whether the server marked the read as served to an AI tool the coach
   * connects to Dravr from outside it, whose company received the data.
   */
  served_to_assistant: boolean;
  /**
   * Whether a Dravr admin made the read acting as the coach in a support
   * session, rather than the coach.
   */
  support_read: boolean;
}

/**
 * The caller's own record of their human coach's reads in a group, read
 * under `/members/me/coach-reads`, newest first. A read is listed for
 * `retention_months`, then purged.
 */
export interface CoachReads {
  reads: CoachRead[];
  retention_months: number;
}

/** Request to create an invite */
export interface CreateInviteRequest {
  expires_in_days?: number;
  max_uses?: number;
  /** Athlete membership (default) or coach attachment */
  kind?: GroupInviteKind;
  /**
   * Also approve the pending account that redeems it (carnet#1128). Only a
   * coach with coach access may set it; it then needs `max_uses` (1-50) and
   * `expires_in_days` (1-30).
   */
  approves_signup?: boolean;
}

// ========== RESPONSE TYPES ==========

/** Aggregate statistics for a coaching group */
export interface GroupAggregateStats {
  total_members: number;
  active_members: number;
  /**
   * Mean kilometres this Monday week over the members whose week is read;
   * `null` when no member's week is read, which is never a zero.
   */
  avg_weekly_volume_km: number | null;
  avg_ctl: number | null;
  flagged_members: number;
  weekly_trend: GroupTrend;
}

/**
 * Health flag for a group member needing attention. It carries no sentence:
 * each client phrases `evidence` in its reader's language.
 */
export interface GroupHealthFlag {
  user_id: string;
  display_name: string;
  flag_type: MemberFlag;
  severity: HealthFlagSeverity;
  evidence: FlagEvidence;
}

/** The measurement that raised a health flag, for locale-aware phrasing */
export type FlagEvidence =
  | { kind: 'form_share'; form_pct: number; tsb: number }
  | { kind: 'overtraining_risk' }
  | { kind: 'inactive_days'; days: number }
  | { kind: 'volume_below_group'; pct_below: number };

/** A member whose form reads fresh against their own chronic base */
export interface FreshMember {
  user_id: string;
  display_name: string;
  /** Form as a percentage of CTL */
  form_pct: number;
  /** The TSB the percentage was read from */
  tsb: number;
}

/**
 * Weekly report for a coaching group: numbers only, phrased by each client.
 * The concerns are the group's health flags; the recommended actions follow
 * from `stats.flagged_members` and `stats.weekly_trend`.
 */
export interface GroupWeeklyReport {
  stats: GroupAggregateStats;
  fresh_members: FreshMember[];
}

// ========== LIST RESPONSES ==========

/** Response for listing group members */
export interface GroupMembersResponse {
  members: GroupMember[];
}

/** Response for listing group invites */
export interface GroupInvitesResponse {
  invites: GroupInvite[];
}

/**
 * Which members a group analytics response covers: those who share their
 * training with the caller, plus the caller — whatever the caller's role —
 * against how many the group holds.
 */
export interface GroupAnalyticsScope {
  visible_members: number;
  roster_members: number;
  /**
   * What Garmin contributed to the covered members' sessions: the client
   * prints the line Garmin's brand guidelines owe the figures beneath their
   * title (carnet#1154). `null` when nothing; absent from a server that
   * predates it.
   */
  garmin_contribution?: GarminContribution | null;
}

/** Response for group stats */
export interface GroupStatsResponse {
  stats: GroupAggregateStats;
  scope: GroupAnalyticsScope;
}

/** Response for a group's weekly report */
export interface GroupWeeklyReportResponse {
  report: GroupWeeklyReport;
  scope: GroupAnalyticsScope;
}

/** Response for a group's member health flags */
export interface GroupHealthFlagsResponse {
  flags: GroupHealthFlag[];
  total: number;
  scope: GroupAnalyticsScope;
}

/** One group the caller is an active member of (`GET /api/groups/mine`) */
export interface MemberGroup {
  id: string;
  name: string;
  /** The caller's role in the group */
  role: GroupRole;
  /** The group's attached human coach; null when none */
  coach_user_id: string | null;
  /** The coach's display name, else their email; null when no coach */
  coach_display_name: string | null;
}

/** Response for `GET /api/groups/mine`: most recently updated group first */
export interface MemberGroupsResponse {
  groups: MemberGroup[];
}

/** Group creation permission check result */
export interface GroupPermissionsResponse {
  can_create: boolean;
  policy: string;
  /**
   * Whether the tenant's plan tier enables the weekly digest. Same flag the
   * routine engine reads before it sends one; the group detail surfaces render the weekly
   * report and health-flag panels off it rather than deriving a tier locally.
   */
  weekly_digest: boolean;
}

/**
 * Body of `PUT /api/user/group-invite`: the server now holds the invite a
 * `/groups/join/<code>` link carried, against the signed-in account, until
 * that account is active and joins (carnet#1648).
 */
export interface HoldGroupInviteResponse {
  held: boolean;
  /** A member's invite, or the group's coach seat. */
  kind: GroupInviteKind;
}

/**
 * Body of `POST /api/chat/groups/join`: what came of the invite the server
 * holds for the caller. Every decided outcome answers 200 and drops the hold;
 * a failed call keeps it for the next page load.
 */
export type JoinHeldInviteResponse =
  /** No invite is held for the caller. */
  | { outcome: 'none' }
  /**
   * Joined now. The caller's conversation is filed in the group's room, with
   * the join notice — the welcome and what joining shares with the coach —
   * written into it as an unread assistant message. `conversation_id` is
   * `null` when the room could not be filed: the membership stands, and the
   * room is filed when the caller first opens it from the list.
   */
  | {
      outcome: 'joined';
      /** Joined as a member, or attached as the group's human coach. */
      kind: GroupInviteKind;
      group_id: string;
      group_name: string;
      conversation_id: string | null;
    }
  /** The caller was already in the group, as the invite's kind: nothing to show. */
  | { outcome: 'already_member'; kind: GroupInviteKind; group_id: string; group_name: string }
  /**
   * The invite could not be used; `message` is localized. `group_full` keeps
   * the hold, so the athlete can try again from Home once a seat opens
   * (carnet#1650); every other refusal (`invalid`) drops it.
   */
  | { outcome: 'refused'; reason: JoinHeldInviteRefusal; message: string };

/** Why a held invite's join was refused. */
export type JoinHeldInviteRefusal = 'group_full' | 'invalid';

/**
 * Where a held invite stands: `pending` waits for the account to join (the web
 * app joins on its next load; Home offers the join), `group_full` was refused
 * because the group is full and is kept for a retry (carnet#1650).
 */
export type HeldGroupInviteState = 'pending' | 'group_full';

/** The invite the server holds for the signed-in account. */
export interface HeldGroupInvite {
  /** A member's invite, or the group's coach seat */
  kind: GroupInviteKind;
  group_name: string;
  /** Who sent the link, as the invite card shows it; null without a display name */
  inviter_name: string | null;
  /** One or two initials for the avatar; null with the name */
  inviter_initials: string | null;
  /** Whether the group has a human coach, who reads a member's training */
  has_coach: boolean;
  /** That coach's first name and last initial; null without a coach or a name */
  coach_name: string | null;
  /** When the account took the hold */
  held_at: string;
  state: HeldGroupInviteState;
}

/**
 * Body of `GET /api/user/group-invite`: the invite the server holds for the
 * caller, or null (carnet#1650). Home reads it to offer « Rejoindre le groupe
 * de <coach> » to an account that holds an invite and has not joined.
 */
export interface HeldGroupInviteResponse {
  held: HeldGroupInvite | null;
}

/**
 * Body of `PUT /api/groups/:id/coach`: the caller, the group's owner holding
 * coach access, became the coach of their coachless group (carnet#1650).
 */
export interface ClaimGroupCoachResponse {
  group: CoachingGroup;
}

// ========== CHAT APP CONNECTION (a group's room in a chat app's group chat) ==========

/** A chat app whose group chat a coaching group's room can be connected to (carnet#1683). */
export type GroupChatChannel = 'telegram' | 'whatsapp';

/**
 * Body of `GET /api/groups/:id/chat-connection`: whether the group's room is
 * connected to a group chat in a chat app, and whether the caller may connect
 * or disconnect it (the group's owner or its human coach). Every member reads
 * it; only `can_manage` callers are offered the controls.
 */
export interface GroupChatConnection {
  connected: boolean;
  /** The chat app the room is connected to; null while it is not connected. */
  channel: GroupChatChannel | null;
  /** The group chat's title as the chat app names it; null when unknown or not connected. */
  chat_title: string | null;
  /** When the room was connected (RFC 3339); null while it is not connected. */
  connected_at: string | null;
  /** Whether the caller may connect or disconnect the room. */
  can_manage: boolean;
}

/** Body of `POST /api/groups/:id/chat-connection`: which chat app to connect the room to. */
export interface CreateGroupChatConnectionRequest {
  channel: GroupChatChannel;
}

/**
 * Answer to `POST /api/groups/:id/chat-connection`: a one-time code that
 * connects the room to the group chat the agent's bot is added to. The deep
 * link opens the chat app's "add to group" picker with the code attached; a
 * bot already in the chat takes `command` typed there instead. The code stops
 * working at `expires_at`. A 409 means the room is already connected.
 */
export interface GroupChatConnectCode {
  channel: GroupChatChannel;
  code: string;
  /** Opens the chat app on the "add the bot to a group" picker, carrying the code. */
  deep_link_url: string;
  /** What to type in a group chat the bot is already in, e.g. `/group link ABC123`. */
  command: string;
  /** The deep link as a server-rendered SVG QR code; null when none was drawn. */
  qr_svg: string | null;
  /** When the code stops working (RFC 3339). */
  expires_at: string;
}

/**
 * One roster row of the group transcript. Membership is never hidden --
 * an unconsented member appears here with `peer_sharing_consent: false`
 * while their entries are withheld from the transcript itself.
 */
export interface TranscriptMember {
  user_id: string;
  display_name: string | null;
  role: string;
  peer_sharing_consent: boolean;
}

/**
 * Who spoke in a room entry: a member, the agent answering one (`coach`), or
 * the group's human coach correcting one of the agent's replies
 * (`correction`).
 */
export type TranscriptSpeaker = 'member' | 'coach' | 'correction';

/**
 * The agent reply a coach's correction is linked to. It is attributed to the
 * same member as the correction, so whoever reads the correction reads it.
 */
export interface CorrectedReply {
  /** The reply's room entry id: its room row on another member's thread. */
  entry_id: string;
  /** The reply's chat message: its own row on the thread of the member it answered. */
  message_id: string | null;
  /** The reply's opening, one line. */
  excerpt: string;
}

/**
 * The human coach who wrote a correction (carnet#1211).
 *
 * Mirrors `CorrectorResponse` in `routes/chat/group_transcript.rs`: read from
 * the review recorded with the correction, so it stays the coach who wrote it
 * after the group's coach is reassigned.
 */
export interface TranscriptCorrector {
  user_id: string;
  /** The coach's display name, else their email. */
  display_name: string | null;
}

/**
 * One utterance of the shared room, oldest first in the listing.
 *
 * Mirrors `TranscriptEntryResponse` in `routes/chat/group_transcript.rs`. An
 * entry the author's sharing consent withholds from the reader keeps its
 * place — id, speaker, time — and carries no author and no words, so a client
 * shows a placeholder where it sits rather than a silent gap.
 */
export interface GroupTranscriptEntry {
  /** Entry id — the cursor the page before it is read from. */
  id: string;
  speaker: TranscriptSpeaker;
  /** The reader may not see this entry: author and content are `null`. */
  withheld: boolean;
  /** Attributed to the reader: their own words, or the agent's reply to them. */
  own: boolean;
  /** The member the entry is attributed to; `null` when withheld. */
  author_user_id: string | null;
  /** The author's display name, else their email; `null` when withheld. */
  author_display_name: string | null;
  /** The utterance; `null` when withheld. */
  content: string | null;
  /**
   * The chat message a turn entry was fanned out from, so a thread that
   * already holds that row shows it from its own conversation; `null` for
   * ambient room chatter and for a withheld entry.
   */
  message_id: string | null;
  /**
   * Where the entry was written: `app`, or the chat app the room is connected
   * to (`telegram`), so a client shows « via Telegram » (carnet#1860). `null`
   * for a withheld entry, one the platform wrote on its own, and one written
   * before origins were recorded.
   */
  origin?: string | null;
  /** The reply a `correction` entry corrects; `null` or absent on every other entry and on a withheld one. */
  corrects?: CorrectedReply | null;
  /**
   * The coach who wrote a `correction` entry; `null` or absent on every other
   * entry, on a withheld one, and on a correction whose coach's account was
   * deleted.
   */
  corrector?: TranscriptCorrector | null;
  created_at: string;
}

/** The shared room view every surface reads: the roster plus one page of entries. */
export interface GroupTranscriptResponse {
  group_id: string;
  members: TranscriptMember[];
  entries: GroupTranscriptEntry[];
}

/** Which page of the room to read. */
export interface GroupTranscriptPage {
  /** Entries per page; the server clamps it to `1..=200`. */
  limit?: number;
  /** Id of the oldest entry already held: the page holds the entries before it. */
  before?: string;
}

// ========== DELEGATED CONNECTIONS (a coaching platform through the group's coach) ==========

/**
 * A live link's state: `proposed` waits for the member's answer,
 * `confirmed` is being read through the coach's account.
 */
export type DelegationStatus = 'proposed' | 'confirmed';

/** Which side of a group's links the caller sees. */
export type DelegationViewer = 'coach' | 'member';

/**
 * A group coach's link between an athlete on their coaching-platform roster
 * and a member of the group. Once the member confirms, the member's workouts
 * on that platform are read through the coach's own account there. What the
 * link shares beyond that read, the member alone grants and revokes.
 */
export interface DelegatedConnection {
  id: string;
  group_id: string;
  /** The coaching platform as the athlete knows it (`trainingpeaks`, `intervals_icu`). */
  provider: string;
  coach_user_id: string;
  /** The coach's display name, else their email. */
  coach_display_name: string;
  member_user_id: string;
  /** The member as the group's member list names them. */
  member_display_name: string;
  /** The athlete's id on the coach's roster. */
  provider_athlete_id: string;
  /** The athlete's name on the coach's roster, when it has one. */
  provider_athlete_name: string | null;
  status: DelegationStatus;
  proposed_at: string;
  confirmed_at: string | null;
  /**
   * Why a confirmed link reads nothing until the coach links the member
   * again: the roster athlete it names is not the member by email. `null`
   * while it reads, and for a proposal.
   */
  read_refused: DelegationReadRefusal | null;
  /**
   * Whether the member lets their coach put workouts on their calendar. Read
   * from the member's coach relationship ({@link CoachConsentsResponse}): the
   * link carries no consent of its own, and is changed only there.
   */
  calendar_write: boolean;
  /** Whether the link's platform takes a coach's calendar writes, so `calendar_write` applies to it. */
  calendar_write_supported: boolean;
  /**
   * Whether the member lets their coach read their wellness (sleep, HRV,
   * weight…), this link's sync through the coach's account included, read
   * from their coach relationship.
   */
  wellness_read: boolean;
  /** Whether the coach's account reads wellness on the link's platform, so the link syncs it under `wellness_read`. */
  wellness_read_supported: boolean;
  /**
   * Why the link syncs none of the member's wellness: a wellness source of
   * their own already gives Dravr it. The member reads it granted or not; the
   * coach only once the member shared their wellness. `null` when nothing of
   * theirs keeps it from syncing, and on a platform that offers no wellness.
   */
  wellness_read_skipped: WellnessReadSkip | null;
}

/** Why a confirmed link reads nothing: its roster athlete is not its member by email. */
export type DelegationReadRefusal = 'athlete_email_missing' | 'athlete_email_mismatch' | 'member_email_unverified';

/**
 * Why a link syncs none of the member's wellness: their own connection to the
 * link's platform, or their own Garmin or WHOOP connection.
 */
export type WellnessReadSkip = 'own_connection' | 'own_wellness_source';

/** A group's live links: every one for its coach, their own for a member. */
export interface DelegatedConnectionsResponse {
  connections: DelegatedConnection[];
  total: number;
  viewer: DelegationViewer;
}

/**
 * A coaching platform a coach's own account reads group athletes through, as
 * the athlete knows it.
 */
export type CoachPlatformProvider = 'trainingpeaks' | 'intervals_icu';

/** One athlete on the coach's coaching-platform roster, as the linking picker shows it. */
export interface DelegationRosterAthlete {
  provider_athlete_id: string;
  display_name: string | null;
  /** The live link that holds this athlete in the group, when there is one. */
  connection: DelegatedConnection | null;
  /**
   * The unlinked member whose verified email is the athlete's roster email,
   * when the platform gives the coach access to the athlete; preselects the picker.
   */
  suggested_member_user_id: string | null;
}

/** The coach's coaching-platform roster for one group. */
export interface DelegationRosterResponse {
  /** The platform the roster was read from. */
  provider: CoachPlatformProvider;
  athletes: DelegationRosterAthlete[];
}

/** A coach's request to link a roster athlete to a live member. */
export interface ProposeDelegatedConnectionRequest {
  /** The platform the roster athlete is on: the roster's `provider`. */
  provider: CoachPlatformProvider;
  provider_athlete_id: string;
  member_user_id: string;
}

/**
 * What the member grants as they confirm a link. A consent left out is not
 * granted, and one the platform does not offer is ignored, so a confirm with
 * no body grants nothing.
 */
export interface ConfirmDelegatedConnectionRequest {
  calendar_write?: boolean;
  wellness_read?: boolean;
}

/**
 * What a member lets their group's human coach do beyond reading their
 * training, held on their coach relationship (not on a link), and what the
 * relationship offers. It applies whether the member reaches the coaching
 * platform through a link or through a connection of their own.
 */
export interface CoachConsentsResponse {
  /** The coach puts workouts on the member's coaching-platform calendar. */
  calendar_write: boolean;
  /** When the member last granted or revoked `calendar_write` (RFC 3339). */
  calendar_write_at: string | null;
  /** The group has a coach and a coaching platform takes a coach's calendar writes. */
  calendar_write_supported: boolean;
  /**
   * The coach, through Dravr, reads the member's sleep, HRV, resting heart
   * rate, weight, readiness and daily notes from every app they connect, a
   * link's sync through the coach's account included.
   */
  wellness_read: boolean;
  /** When the member last granted or revoked `wellness_read` (RFC 3339); every grant is stamped, a standing one included. */
  wellness_read_at: string | null;
  /** The group has a human coach, so the member can be asked for `wellness_read`. */
  wellness_read_supported: boolean;
  /** Why the member's links sync none of their wellness whatever they grant; `null` when nothing does. */
  wellness_read_skipped: WellnessReadSkip | null;
  /**
   * The member's standing wellness grant predates the consent's widening to
   * every app they connect: both apps say so and ask whether to keep it.
   * Keeping it is a fresh grant (`wellness_read: true`), which clears this.
   */
  wellness_notice_due: boolean;
  /**
   * The member lets the AI assistant their group's human coach connects to
   * Dravr (an MCP client, an A2A agent) include them in the coach's roster
   * tools. Off until the member turns it on in Dravr's own app; it does not
   * govern the coach's reads of the member by name, which coach sharing does.
   */
  assistant_read: boolean;
  /** When the member last turned `assistant_read` on or off (RFC 3339); `null` while they never did. */
  assistant_read_at: string | null;
  /** The group has an active human coach other than the member, so the member can be asked for `assistant_read`. */
  assistant_read_supported: boolean;
  /**
   * The coach is told, on To handle and in the morning brief, when none of
   * the sessions planned on consecutive planned days has a matching activity.
   * On by default under coach sharing; the member turns it off.
   */
  missed_session_check: boolean;
  /**
   * When the member last answered for `missed_session_check` (RFC 3339):
   * turned it on or off, or "Keep on" on the card that says it is on; `null`
   * while they never did.
   */
  missed_session_check_at: string | null;
  /** The group has an active human coach other than the member, so the member can turn `missed_session_check` off. */
  missed_session_check_supported: boolean;
  /**
   * Both apps tell the member, once, that `missed_session_check` is on: it is
   * offered, they share with the coach, and they never answered. Any answer,
   * "Keep on" (`missed_session_check: true` while already on) included,
   * clears this.
   */
  missed_session_notice_due: boolean;
  /**
   * The coach is told, on To handle and in the morning brief, when nothing is
   * planned for the member and their current break is longer than any in
   * their own last 8 weeks of training. Learning the member's pattern is
   * profiling, so it is off until the member grants it from Dravr's own app.
   */
  routine_detection: boolean;
  /**
   * When the member last answered for `routine_detection` (RFC 3339): a grant,
   * a revoke, or "Not now" on the card that asks for it; `null` while they
   * never did.
   */
  routine_detection_at: string | null;
  /** The group has an active human coach other than the member, so the member can be asked for `routine_detection`. */
  routine_detection_supported: boolean;
  /**
   * Both apps ask the member, once, for `routine_detection`: it is offered,
   * they share with the coach, and they never answered. Any answer, "Not now"
   * (`routine_detection: false`) included, clears this.
   */
  routine_detection_notice_due: boolean;
  /**
   * The coach may read the member's health records (lab results, clinical
   * records, blood glucose) now: granted and not lapsed. Its own grant, read
   * only alongside `wellness_read`; the member's own Sensitive health records
   * switch in Privacy & Data still applies.
   */
  sensitive_t2_read: boolean;
  /** When the member last granted or revoked `sensitive_t2_read` (RFC 3339). */
  sensitive_t2_read_at: string | null;
  /** When a `sensitive_t2_read` grant lapses (RFC 3339); `null` while it holds until revoked. */
  sensitive_t2_read_until: string | null;
  /** The group has a human coach, so the member can be asked for `sensitive_t2_read`. */
  sensitive_t2_read_supported: boolean;
}

/**
 * The member grants (`true`) or revokes (`false`) what their group's coach
 * may do. A consent left out stays as it stands. Granting `wellness_read`
 * over a standing grant stamps it again; revoking it deletes the wellness
 * their links synced. A grant is taken only from Dravr's own app; a revoke
 * from anywhere.
 */
export interface UpdateCoachConsentsRequest {
  calendar_write?: boolean;
  wellness_read?: boolean;
  /** Granted only from Dravr's own app; a revoke is accepted from anywhere. */
  assistant_read?: boolean;
  /** Turn the coach's missed-session check on or off. */
  missed_session_check?: boolean;
  /**
   * Grant or revoke the coach being told of a break unusual for the member.
   * Granted only from Dravr's own app; every answer is stamped, `false` while
   * already off ("Not now" on the card) included.
   */
  routine_detection?: boolean;
  /** Grant or revoke the coach's reads of the member's health records. */
  sensitive_t2_read?: boolean;
  /** How long a `sensitive_t2_read` grant holds: 30 days, or left out for until revoked. */
  sensitive_days?: 30;
}

/**
 * Why a linking step was refused, as the server sends it in the error's
 * `details.reason`, with the coaching platform it is about in
 * `details.provider` when one is known. The clients branch on it; the message
 * is not localized.
 */
export type DelegationRefusalReason =
  | 'coach_platform_not_connected'
  | 'coach_platform_not_coach_account'
  | 'coach_platform_email_missing'
  | 'coach_platform_email_mismatch'
  | 'dravr_email_unverified'
  | 'coach_platform_reconnect_needed'
  | 'coach_platform_api_key_required'
  | 'coach_platform_terms_outdated'
  | 'unsupported_provider'
  | 'invalid_athlete'
  | 'athlete_not_on_roster'
  | 'athlete_no_access'
  | DelegationReadRefusal
  | 'member_is_coach'
  | 'already_proposed'
  | 'athlete_already_linked'
  | 'own_connection'
  | 'already_linked'
  | 'consent_grant_needs_app';

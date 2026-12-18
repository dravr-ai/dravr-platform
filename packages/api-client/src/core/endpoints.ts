// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: API endpoint URL constants shared between platforms
// ABOUTME: Centralizes all endpoint definitions to avoid duplication

/**
 * API endpoint constants.
 * All endpoints are relative to the base URL configured in the platform adapter.
 */
export const ENDPOINTS = {
  // ==================== AUTH ====================
  AUTH: {
    /** First-party token endpoint: redeems a sign-in code, refreshes a session */
    TOKEN: '/oauth/token',
    /** Hosted sign-in: the authorization endpoint the apps open (carnet#787) */
    AUTHORIZE: '/oauth2/authorize',
    /** Firebase authentication */
    FIREBASE: '/api/auth/firebase',
    /** Logout */
    LOGOUT: '/api/auth/logout',
    /** User registration */
    REGISTER: '/api/auth/register',
    /** Public sign-up configuration: whether sign-up is open, and the bot-check site key */
    SIGNUP_CONFIG: '/api/auth/signup-config',
    /** Restore session from httpOnly cookie */
    SESSION: '/api/auth/session',
    /** Self-service forgot password (send reset code) */
    FORGOT_PASSWORD: '/api/auth/forgot-password',
    /** Complete password reset with code */
    COMPLETE_RESET: '/api/auth/complete-reset',
    /** Re-send the post-registration address-confirmation link */
    RESEND_VERIFICATION: '/api/auth/resend-verification',
  },

  // ==================== CHAT ====================
  CHAT: {
    /** List/create conversations */
    CONVERSATIONS: '/api/chat/conversations',
    /** Get/update/delete a conversation */
    CONVERSATION: (id: string) => `/api/chat/conversations/${id}`,
    /** Get/send messages in a conversation */
    MESSAGES: (id: string) => `/api/chat/conversations/${id}/messages`,
    /** List (GET) / add (POST) the participants of a conversation */
    PARTICIPANTS: (id: string) => `/api/chat/conversations/${id}/participants`,
    /** Remove (DELETE) one participant from a conversation */
    PARTICIPANT: (conversationId: string, userId: string) =>
      `/api/chat/conversations/${conversationId}/participants/${userId}`,
    /** Claim verdicts attached to messages in this conversation */
    VERDICTS: (id: string) => `/api/chat/conversations/${id}/verdicts`,
    /** Set (POST) or clear (DELETE) the caller's thumbs up/down feedback on a message */
    MESSAGE_FEEDBACK: (conversationId: string, messageId: string) =>
      `/api/chat/conversations/${conversationId}/messages/${messageId}/feedback`,
    /** Advance (POST) or clear (DELETE) the caller's read marker on a conversation */
    READ: (id: string) => `/api/chat/conversations/${id}/read`,
    STOP: (id: string) => `/api/chat/conversations/${id}/stop`,
    /** The use-case starters an empty thread offers, ranked from the athlete's state */
    STARTERS: '/api/chat/starters',
    /** The caller's one personal thread, resolved by the server; a look never forges one */
    PERSONAL: '/api/chat/personal',
    /** Open a new topic in the personal thread — Home's "+" */
    PERSONAL_TOPICS: '/api/chat/personal/topics',
    /** The caller's conversation in a group's room (POST): the one they hold, else one opened now */
    GROUP_ROOM: (groupId: string) => `/api/chat/groups/${groupId}/room`,
    /** Open or reopen (POST) the coach's plan thread for one athlete of a group they coach */
    ATHLETE_THREAD: (athleteUserId: string) => `/api/chat/athletes/${athleteUserId}/thread`,
    /** A coached athlete's live plan, read-only, as their coach reads it from Group info */
    ATHLETE_PLAN: (athleteUserId: string) => `/api/chat/athletes/${athleteUserId}/plan`,
    /** A coached athlete's thresholds per sport, as their coach reads them from Group info (`GET`, `?group_id=`) */
    ATHLETE_PHYSIOLOGY: (athleteUserId: string) => `/api/chat/athletes/${athleteUserId}/physiology`,
    /** Set (`PUT`) one of a coached athlete's thresholds, as their coach (`?group_id=`) */
    ATHLETE_PHYSIOLOGY_ANCHOR: (athleteUserId: string, sport: string, anchor: string) =>
      `/api/chat/athletes/${athleteUserId}/physiology/${sport}/${anchor}`,
    /** The plan thread's athlete: their live plan and the coach's draft over it */
    SUBJECT_PLAN: (conversationId: string) => `/api/chat/conversations/${conversationId}/subject-plan`,
    /** Publish (POST) the coach's draft as the athlete's live plan */
    SUBJECT_PLAN_PUBLISH: (conversationId: string) =>
      `/api/chat/conversations/${conversationId}/subject-plan/publish`,
    /** Discard (DELETE) the coach's draft; the athlete's live plan stays as it is */
    SUBJECT_PLAN_DRAFT: (conversationId: string) =>
      `/api/chat/conversations/${conversationId}/subject-plan/draft`,
    /** The workout families the thread's athlete's agent offers, for the coach's editor (carnet#1515) */
    SUBJECT_FAMILIES: (conversationId: string) =>
      `/api/chat/conversations/${conversationId}/subject-plan/families`,
    /** Preview (POST) a session built from a family, measured on the athlete's anchors; nothing is saved */
    SUBJECT_SESSION_PREVIEW: (conversationId: string) =>
      `/api/chat/conversations/${conversationId}/subject-plan/session-preview`,
    /** Save (PUT) a session built from a family over session `position` of a date in the coach's draft */
    SUBJECT_DRAFT_DAY: (conversationId: string, date: string, position: number) =>
      `/api/chat/conversations/${conversationId}/subject-plan/draft/days/${date}/${position}`,
    /** Save (PUT) a session the coach wrote by hand, or a rest day, over session `position` (carnet#1714, #1716) */
    SUBJECT_DRAFT_HAND_DAY: (conversationId: string, date: string, position: number) =>
      `/api/chat/conversations/${conversationId}/subject-plan/draft/days/${date}/${position}/session`,
    /** Restore (POST) session `position` to how it stood before the coach's first edit, or remove it when the coach added it */
    SUBJECT_DRAFT_DAY_RESTORE: (conversationId: string, date: string, position: number) =>
      `/api/chat/conversations/${conversationId}/subject-plan/draft/days/${date}/${position}/restore`,
    /** Remove (POST) session `position` from a date that holds more than one (carnet#1716) */
    SUBJECT_DRAFT_DAY_REMOVE: (conversationId: string, date: string, position: number) =>
      `/api/chat/conversations/${conversationId}/subject-plan/draft/days/${date}/${position}/remove`,
    /** Make or take off (PUT) the coach's call on session `position`, « C'est mon choix » (carnet#1814) */
    SUBJECT_DRAFT_DAY_COACH_CALL: (conversationId: string, date: string, position: number) =>
      `/api/chat/conversations/${conversationId}/subject-plan/draft/days/${date}/${position}/coach-call`,
    /** Add (POST) a session at the end of a date's entries in the coach's draft (carnet#1716) */
    SUBJECT_DRAFT_SESSIONS: (conversationId: string, date: string) =>
      `/api/chat/conversations/${conversationId}/subject-plan/draft/days/${date}/sessions`,
    /** Put (POST) the live plan's entries back on a date of the coach's draft, whole: « Refuser » (carnet#1815) */
    SUBJECT_DRAFT_DATE_REVERT: (conversationId: string, date: string) =>
      `/api/chat/conversations/${conversationId}/subject-plan/draft/dates/${date}/revert`,
    /** The changes the coach and the thread's agent made to the athlete's plan, newest first (carnet#1815) */
    SUBJECT_PLAN_HISTORY: (conversationId: string) =>
      `/api/chat/conversations/${conversationId}/subject-plan/history`,
  },

  // ==================== SLASH COMMANDS ====================
  /**
   * The slash commands the calling athlete may actually run.
   *
   * Resolved per caller by the same availability predicates `/help` asks each
   * handler, so a palette built from it never offers a command the caller
   * would be refused. Not under CHAT because a command is not a turn — the
   * palette opens before there is anything to send, and outside a conversation
   * there is no conversation id to hang it from.
   */
  COMMANDS: '/api/commands',

  // ==================== COACH ROSTER ====================
  COACH_ROSTER: {
    /** The human coach's athletes, one page, with their attention reasons */
    ROSTER: '/api/coach/roster',
    /** Mark one attention reason handled ("Traité") */
    ATTENTION_DISMISS: '/api/coach/attention/dismiss',
    /** Undo a dismissal */
    ATTENTION_RESTORE: '/api/coach/attention/restore',
    /** The coach's morning brief: its settings and last run (GET), and a change to them (PUT) */
    BRIEF: '/api/coach/brief',
    /** The coach opened one athlete's detail */
    BRIEF_OPENED: '/api/coach/brief/opened',
    /** The athletes whose words in their room the coach has not read: the « Mes athlètes » badge */
    UNREAD: '/api/coach/unread',
  },

  // ==================== ROUTINES ====================
  ROUTINES: {
    /** Every routine the caller has, built in or built with the agent */
    LIST: '/api/routines',
    /** One routine: a change to it (PATCH), or its removal (DELETE) */
    ITEM: (routineId: string) => `/api/routines/${encodeURIComponent(routineId)}`,
  },

  // ==================== COACH REPLIES ====================
  COACH_REPLIES: {
    /** One page of the agent's group replies the human coach reviews */
    LIST: '/api/coach/replies',
    /** The coach's flags and corrections per week */
    WEEKLY: '/api/coach/replies/weekly',
    /** Flag one reply */
    FLAGS: (replyId: string) => `/api/coach/replies/${encodeURIComponent(replyId)}/flags`,
    /** Post a correction on one reply */
    CORRECTIONS: (replyId: string) => `/api/coach/replies/${encodeURIComponent(replyId)}/corrections`,
  },

  // ==================== COACHES ====================
  COACHES: {
    /** List the caller's coaches */
    LIST: '/api/agents',
    /** Get/update/delete a coach */
    COACH: (id: string) => `/api/agents/${id}`,
    /** Record coach usage */
    USAGE: (id: string) => `/api/agents/${id}/usage`,
    /** Onboarding coach proposal (inferred profile + top-3 coaches) */
    PROPOSAL: '/api/agents/proposal',
    /** A coach's version history, newest first */
    VERSIONS: (id: string) => `/api/agents/${id}/versions`,
    /** A stored version compared with the coach's current content */
    VERSION_DIFF: (id: string, version: number) => `/api/agents/${id}/versions/${version}/diff`,
    /** Restore a stored version's content */
    VERSION_REVERT: (id: string, version: number) => `/api/agents/${id}/versions/${version}/revert`,
    /** Submit the caller's own coach to the Store review queue */
    SUBMIT: (id: string) => `/api/agents/${id}/submit`,
    /** Fork a team coach into the caller's own editable copy */
    FORK: (id: string) => `/api/agents/${id}/fork`,
  },

  // ==================== OAUTH ====================
  OAUTH: {
    /** Launch OAuth: 302s the browser to the provider. Open a popup directly on
     *  this — fetching the URL first leaves the popup blank for the round trip. */
    AUTHORIZE: (provider: string) => `/api/oauth/authorize/${provider}`,
    /** Disconnect provider (revoke tokens) */
    DISCONNECT: (provider: string) => `/api/oauth/providers/${provider}/disconnect`,
    /** List the caller's connected MCP OAuth apps (approved on the consent screen) */
    CONNECTED_APPS: '/api/me/oauth-grants',
    /** Revoke one connected MCP OAuth app grant by id */
    CONNECTED_APP: (id: string) => `/api/me/oauth-grants/${id}`,
    /** One connected app grant's signed receipts, newest first */
    CONNECTED_APP_RECEIPTS: (id: string) => `/api/me/oauth-grants/${id}/receipts`,
    /** Every receipt of the caller's grants, newest first, a page at a time */
    GRANT_RECEIPTS: '/api/me/oauth-grant-receipts',
    /** The caller's live standing policies ("always allow this app this preset") */
    STANDING_POLICIES: '/api/me/oauth-standing-policies',
    /** Remove one standing policy by id */
    STANDING_POLICY: (id: string) => `/api/me/oauth-standing-policies/${id}`,
    /** The asks outside apps were refused and the athlete can approve here (GET, session only; carnet#1833) */
    STEP_UPS: '/api/me/step-ups',
    /** The consent wording of one ask and the passkey ceremony that signs it (POST) */
    STEP_UP_APPROVAL_OPTIONS: (id: string) => `/api/me/step-ups/${encodeURIComponent(id)}/approval/options`,
    /** Approve one ask with that ceremony's assertion (POST `{ceremony_id, response, streams?}`) */
    STEP_UP_APPROVAL: (id: string) => `/api/me/step-ups/${encodeURIComponent(id)}/approval`,
    /** Decline one ask; no passkey (POST) */
    STEP_UP_DECLINE: (id: string) => `/api/me/step-ups/${encodeURIComponent(id)}/decline`,
  },

  // ==================== ACCESS FEED ====================
  ACCESS_FEED: {
    /** The athlete's "Who read your data" feed over the last 30 days (GET, session only). */
    FEED: '/api/me/access-feed',
  },

  // ==================== PROVIDERS ====================
  PROVIDERS: {
    /** Get all providers with connection status (OAuth and non-OAuth) */
    STATUS: '/api/providers',
    /** Link an Intervals.icu account with athlete id + API key (non-OAuth) */
    INTERVALS_ICU_LINK: '/api/providers/intervals_icu/link-credentials',
    /** Disconnect the linked Intervals.icu account */
    INTERVALS_ICU_DISCONNECT: '/api/providers/intervals_icu/disconnect',
    /** Give (PUT) or withdraw (DELETE) the consent to AI use of a provider's data */
    AI_CONSENT: (provider: string) => `/api/providers/${provider}/ai-consent`,
    TRANSFER_CONSENT: (provider: string) => `/api/providers/${provider}/transfer-consent`,
    /** Read (GET) or answer (POST) the one-time question about the agent's tier consents */
    AGENT_CONSENT_PROMPT: '/api/consents/agent-prompt',
    /**
     * WebSocket of a sign-in parked at a provider's robot check (ADR-034),
     * opened with the takeover token offered as a subprotocol, never in the
     * URL (`sciotteTakeoverProtocols`). Under `/ws`, which the web
     * app's nginx and Vite proxy carry as an upgrade.
     */
    SCIOTTE_TAKEOVER_SOCKET: '/ws/providers/sciotte/takeover',
  },

  // ==================== STORE ====================
  STORE: {
    /** Browse/list store coaches */
    COACHES: '/api/store/agents',
    /** Get specific store coach */
    COACH: (id: string) => `/api/store/agents/${id}`,
    /** Search store coaches */
    SEARCH: '/api/store/search',
    /** Install/uninstall a coach */
    INSTALL: (id: string) => `/api/store/agents/${id}/install`,
    /** List installed coaches */
    INSTALLATIONS: '/api/store/installations',
  },

  // ==================== NOTIFICATIONS ====================
  NOTIFICATIONS: {
    /** List notifications (feed) */
    FEED: '/api/notifications',
    /** Get unread notification count */
    UNREAD_COUNT: '/api/notifications/unread-count',
    /** Mark all notifications as read */
    READ_ALL: '/api/notifications/read-all',
    /** Mark a single notification as read */
    READ: (id: string) => `/api/notifications/${id}/read`,
    /** Delete a notification */
    DELETE: (id: string) => `/api/notifications/${id}`,
    /** Get/update notification preferences */
    PREFERENCES: '/api/notifications/preferences',
  },

  // ==================== GROUPS ====================
  GROUPS: {
    /** Create a group */
    CREATE: '/api/groups',
    /** Get/update/delete a group */
    GROUP: (id: string) => `/api/groups/${id}`,
    /** List/manage members */
    MEMBERS: (id: string) => `/api/groups/${id}/members`,
    /** Specific member */
    MEMBER: (groupId: string, userId: string) => `/api/groups/${groupId}/members/${userId}`,
    /** Update member role */
    MEMBER_ROLE: (groupId: string, userId: string) =>
      `/api/groups/${groupId}/members/${userId}/role`,
    /** Update own peer sharing consent */
    MY_CONSENT: (id: string) => `/api/groups/${id}/members/me/consent`,
    /** The caller's own coach sharing: read it (GET), stop or resume it (PUT) */
    MY_COACH_SHARING: (id: string) => `/api/groups/${id}/members/me/coach-sharing`,
    /** The caller's own record of their human coach's reads of their data */
    MY_COACH_READS: (id: string) => `/api/groups/${id}/members/me/coach-reads`,
    /** The shared room transcript (membership-gated, consent-filtered) */
    TRANSCRIPT: (id: string) => `/api/chat/groups/${id}/transcript`,
    /** List/create invites */
    INVITES: (id: string) => `/api/groups/${id}/invites`,
    /** Specific invite */
    INVITE: (groupId: string, inviteId: string) => `/api/groups/${groupId}/invites/${inviteId}`,
    /**
     * The group's human coach: DELETE detaches them (admin/owner only), PUT
     * makes the caller, its owner holding coach access, the coach of their
     * coachless group
     */
    COACH: (id: string) => `/api/groups/${id}/coach`,
    /**
     * The group's room in a chat app's group chat: GET reads it, POST mints a
     * one-time connect code, DELETE disconnects it (owner or human coach)
     */
    CHAT_CONNECTION: (id: string) => `/api/groups/${id}/chat-connection`,
    /** The invite the server holds for the caller: PUT holds a code, GET reads it */
    HELD_INVITE: '/api/user/group-invite',
    /** Join the group of the invite the server holds for the caller */
    JOIN_HELD_INVITE: '/api/chat/groups/join',
    /** The groups the caller is an active member of */
    MINE: '/api/groups/mine',
    /** Check group creation permissions */
    PERMISSIONS: '/api/groups/permissions',
    /** Leave a group */
    LEAVE: (id: string) => `/api/groups/${id}/leave`,
    /** Group aggregate stats */
    STATS: (id: string) => `/api/groups/${id}/stats`,
    /** Group weekly report */
    REPORT: (id: string) => `/api/groups/${id}/report`,
    /** Group health flags */
    HEALTH: (id: string) => `/api/groups/${id}/health`,
    /** A group's live coaching-platform links; POST proposes one (coach only) */
    DELEGATED_CONNECTIONS: (id: string) => `/api/groups/${id}/delegated-connections`,
    /** End one link (the coach or the linked member) */
    DELEGATED_CONNECTION: (groupId: string, connectionId: string) =>
      `/api/groups/${groupId}/delegated-connections/${connectionId}`,
    /** The linked member confirms a proposed link, with the consents they grant */
    DELEGATED_CONNECTION_CONFIRM: (groupId: string, connectionId: string) =>
      `/api/groups/${groupId}/delegated-connections/${connectionId}/confirm`,
    /** The caller's coach consents in the group: read them (GET), grant or revoke them (PUT) */
    MY_COACH_CONSENTS: (id: string) => `/api/groups/${id}/members/me/coach-consents`,
    /** The coach's coaching-platform roster, with each athlete's link in the group */
    DELEGATION_ROSTER: (id: string) => `/api/groups/${id}/delegated-connections/roster`,
  },

  // ==================== USER ====================
  USER: {
    /** User profile */
    PROFILE: '/api/user/profile',
    /** User stats */
    STATS: '/api/user/stats',
    /** MCP tokens */
    MCP_TOKENS: '/api/user/mcp-tokens',
    /** Specific MCP token */
    MCP_TOKEN: (id: string) => `/api/user/mcp-tokens/${id}`,
    /** Change password */
    CHANGE_PASSWORD: '/api/user/change-password',
    /** The athlete's passkeys, oldest first (GET) (carnet#1849). */
    PASSKEYS: '/api/user/passkeys',
    /** Email the account address a link to add a passkey, or to replace them all (POST). */
    PASSKEY_ENROLMENT: '/api/user/passkeys/enrolment',
    /** Cancel a passkey still on its hold (DELETE); one past it goes through the removal proof. */
    PASSKEY: (id: string) => `/api/user/passkeys/${encodeURIComponent(id)}`,
    /** The passkey assertion a removal asks for (POST). */
    PASSKEY_REMOVAL_OPTIONS: (id: string) => `/api/user/passkeys/${encodeURIComponent(id)}/removal/options`,
    /** Remove a passkey past its hold with that assertion (POST). */
    PASSKEY_REMOVAL: (id: string) => `/api/user/passkeys/${encodeURIComponent(id)}/removal`,
    /** Analytics consent */
    ANALYTICS_CONSENT: '/api/user/analytics-consent',
    /**
     * Self-serve account deletion: GET previews what it asks for and what
     * blocks it, POST deletes the signed-in account.
     */
    ACCOUNT_DELETION: '/api/user/account-deletion',
    /**
     * The signed-in athlete's own data as one JSON file (Law 25 s.27,
     * GDPR Article 20); metered per account.
     */
    EXPORT: '/api/user/export',
    /**
     * The originals bundle the export leaves out (carnet#1541): GET answers
     * the latest, POST asks for one, optionally sealed with a passphrase;
     * session only, 3 a day.
     */
    EXPORT_ORIGINALS: '/api/user/export/originals',
    /** One originals bundle of the signed-in athlete. */
    EXPORT_ORIGINALS_BUNDLE: (id: string) => `/api/user/export/originals/${encodeURIComponent(id)}`,
    /**
     * Its download: a short signed URL as JSON, or the file itself streamed
     * from a server that signs none.
     */
    EXPORT_ORIGINALS_DOWNLOAD: (id: string) =>
      `/api/user/export/originals/${encodeURIComponent(id)}/download`,
    /**
     * The athlete's statutory access requests to a company (carnet#1646):
     * GET lists them newest first, POST writes a draft; session only.
     */
    DATA_ACCESS_REQUESTS: '/api/user/data-access-requests',
    /** One request: GET reads it, PATCH edits a draft. */
    DATA_ACCESS_REQUEST: (id: string) => `/api/user/data-access-requests/${encodeURIComponent(id)}`,
    /** One request's letter (GET, `?locale=`). */
    DATA_ACCESS_REQUEST_LETTER: (id: string) => `/api/user/data-access-requests/${encodeURIComponent(id)}/letter`,
    /** The athlete sent the letter on a day (POST). */
    DATA_ACCESS_REQUEST_SENT: (id: string) => `/api/user/data-access-requests/${encodeURIComponent(id)}/sent`,
    /** A GDPR company extended its deadline (POST). */
    DATA_ACCESS_REQUEST_EXTENSION: (id: string) =>
      `/api/user/data-access-requests/${encodeURIComponent(id)}/extension`,
    /** The company answered on a day (POST). */
    DATA_ACCESS_REQUEST_ANSWERED: (id: string) =>
      `/api/user/data-access-requests/${encodeURIComponent(id)}/answered`,
    /** The athlete closed the request (POST). */
    DATA_ACCESS_REQUEST_CLOSE: (id: string) => `/api/user/data-access-requests/${encodeURIComponent(id)}/close`,
    /**
     * Clear what a deleted account left on an identity the signed-in account
     * now holds: its own proven email, or a provider account it was refused
     * for. A pending account reaches it.
     */
    IMPORT_TOMBSTONES_CLEAR: '/api/user/import-tombstones/clear',
    SIGNUP_CODE_REDEEM: '/api/user/signup-code/redeem',
    /**
     * The accept screen's one write (carnet#1081): the signed-in account
     * accepts the current Terms and Privacy Policy and confirms it is 16+.
     * A pending account reaches it.
     */
    LEGAL_ACCEPTANCE: '/api/user/legal-acceptance',
    /**
     * Reply language (`users.locale`) — the language the coach answers in.
     * Clients PUT this whenever the viewer changes the app language, so the
     * chrome and the coach never speak two different languages.
     */
    LOCALE: '/api/user/locale',
    /**
     * Theme preference (`users.theme`) — `light`/`dark` pins a scheme across
     * devices, `null` clears the pin back to following the system. Clients
     * PUT this whenever the viewer changes the theme control.
     */
    THEME: '/api/user/theme',
    /** Coaching persona (output format / cadence) */
    COACHING_PERSONA: '/api/user/coaching-persona',
    /** Coaching role — whether the user coaches others; never the reply style */
    COACHING_ROLE: '/api/user/coaching-role',
    /** LLM settings */
    LLM_SETTINGS: '/api/user/llm-settings',
    /** Validate LLM settings */
    LLM_SETTINGS_VALIDATE: '/api/user/llm-settings/validate',
    /** Provider-specific LLM settings */
    LLM_SETTINGS_PROVIDER: (provider: string) => `/api/user/llm-settings/${provider}`,
    /** User OAuth apps */
    OAUTH_APPS: '/api/users/oauth-apps',
    /** Specific OAuth app */
    OAUTH_APP: (provider: string) => `/api/users/oauth-apps/${provider}`,
    /** PAR-Q+ pre-participation questions (GET) and answers (POST) */
    PARQ: '/api/me/parq',
    /** About-you onboarding answers — North Star, primary sport, goal */
    ABOUT_YOU: '/api/me/about-you',
    /** Onboarding status — cheap self-read the web uses to gate routing right after login */
    ONBOARDING_STATUS: '/api/me/onboarding-status',
    /** Durable per-step onboarding progress — clients PUT a step's status as it completes */
    ONBOARDING_STEP: (stepId: string) => `/api/me/onboarding/steps/${encodeURIComponent(stepId)}`,
    /** The caller's coach-access request: GET where it stands, POST to ask in one tap */
    COACH_ACCESS_REQUEST: '/api/me/coach-access-request',
    /** The pending coach's « Préparer ton coaching » checklist (carnet#1529). */
    COACH_SETUP: '/api/me/coach-setup',
    /** IANA timezone setter — clients PUT this right after login so the chat prompt can render {{CURRENT_DATE}} in the user's local calendar */
    TIMEZONE: '/api/users/me/timezone',
  },
  // ==================== USAGE ====================
  USAGE: {
    /** The calling user's quota counters and resource caps */
    STATUS: '/api/usage/status',
  },
  // ==================== API KEYS ====================
  API_KEYS: {
    /** List (GET) or create (POST) the caller's API keys */
    LIST: '/api/keys',
    /** Revoke one key (DELETE) */
    KEY: (id: string) => `/api/keys/${id}`,
    /** One key's usage over a window */
    USAGE: (id: string) => `/api/keys/${id}/usage`,
  },
  // ==================== BILLING ====================
  BILLING: {
    /** Start a hosted checkout for a paid tier (POST) */
    CHECKOUT: '/api/billing/checkout',
    /** Open the provider's customer portal on the caller's own subscription (POST) */
    PORTAL: '/api/billing/portal',
    /** Start the caller's paused plan again, once the portal holds a card (POST) */
    RESUME: '/api/billing/resume',
    /** The caller's subscription row; 404 when there is none */
    SUBSCRIPTION: '/api/billing/subscription',
    /** The caller's invoices, newest first */
    INVOICES: '/api/billing/invoices',
    /** Every plan, with what it costs and includes; needs no session */
    PLANS: '/api/billing/plans',
    /** Where the caller's extra replies stand (GET), and their opt-in and monthly cap (PUT) */
    EXTRA_REPLIES: '/api/billing/extra-replies',
    /** Whether the caller is asked to choose a plan (GET), and choosing the free one (PUT) */
    PLAN_STEP: '/api/billing/plan-step',
    /** The effective tier and every quota counter the chat write path checks */
    MY_QUOTA: '/api/users/me/quota',
  },
  // ==================== ATHLETE HOME ====================
  /** The athlete's own training data, read for the Home page */
  ATHLETE: {
    /** Newest activities from the durable activity cache, across providers (`?limit=`, 1..=20, default 5) */
    RECENT_ACTIVITIES: '/api/me/activities/recent',
    /** A completed workout's `.fit` file, as the raw `POST` body: each session becomes the athlete's activity */
    ACTIVITY_UPLOAD: '/api/me/activities/upload',
    /**
     * One workout's view: its Home row, the figures the cache holds, its
     * splits and laps. Addressed by provider and the provider's own id, like
     * the route below.
     */
    ACTIVITY_DETAIL: (provider: string, activityId: string) =>
      `/api/me/activities/${encodeURIComponent(provider)}/${encodeURIComponent(activityId)}`,
    /**
     * One activity's privacy-trimmed route. Addressed by provider and the
     * provider's own id, because an id is only unique within its provider.
     */
    ACTIVITY_ROUTE: (provider: string, activityId: string) =>
      `/api/me/activities/${encodeURIComponent(provider)}/${encodeURIComponent(activityId)}/route`,
    /**
     * The conversation an activity's view opened about it (`PUT`, body
     * `{ conversation_id }`, `null` to forget it). Addressed like the view.
     */
    ACTIVITY_CONVERSATION: (provider: string, activityId: string) =>
      `/api/me/activities/${encodeURIComponent(provider)}/${encodeURIComponent(activityId)}/conversation`,
    /** The active plan projected for a card, and the athlete's today (`?locale=`) */
    TRAINING_PLAN: '/api/me/training-plan',
    /** Form today and its band, the form trend, load against baseline, recovery days */
    TRAINING_STATUS: '/api/me/training-status',
    /** Distance, time and climbing per sport for each of the last twelve weeks */
    TRAINING_VOLUME: '/api/me/training-volume',
    /** What the athlete chose about Home — today, whether the plan suggestion is set aside (`GET`, `PUT`) */
    HOME_PREFERENCES: '/api/me/home-preferences',
    /** Home's Getting started list: connect, then the first-run flows, done or not (`GET`) */
    /** The athlete's units, metric unless they chose imperial (`GET`, `PUT`) */
    UNITS: '/api/me/units',
    /** The cohort the athlete is in, its last day and whether it holds now, for Home's alpha banner (`GET`) */
    COHORT: '/api/me/cohort',
    /** What the athlete chose about the workouts Dravr writes — whether Dravr credits itself in their names (`GET`, `PUT`) */
    WORKOUT_PREFERENCES: '/api/me/workout-preferences',
    /** Which of the athlete's workouts the agent reacts to — every activity, key sessions only (the default) or off (`GET`, `PUT`) */
    REACTIONS: '/api/me/reactions',
    /** The athlete's own anchors per sport family, with range, source and date (`GET`, `?locale=`) */
    PHYSIOLOGY: '/api/me/physiology',
    /** Set (`PUT`) one of the athlete's own anchors, answered as the read is (`?locale=`) */
    PHYSIOLOGY_ANCHOR: (sport: string, anchor: string) => `/api/me/physiology/${sport}/${anchor}`,
    /** How often the coach checks in on its own — asked in onboarding, changed in Settings (`GET`, `PUT`) */
    CHECK_IN: '/api/me/check-in',
    /** The connected calendar Dravr's pushes go to, chosen in Connections (`GET`, `PUT`, `DELETE`) */
    PREFERRED_CALENDAR: '/api/me/preferred-calendar',
    /** Cached workouts and the plan's weeks over the athlete's days `?from=&to=` (`YYYY-MM-DD`, at most 42 days) */
    CALENDAR: '/api/me/calendar',
  },
  // ==================== OWN PLAN ====================
  /**
   * The athlete's own plan as their Plan tab reads and edits it (carnet#1841).
   * Every write is refused to an outside credential (403 `external_transport`);
   * a session is addressed by its date and 0-based `position` among the date's entries.
   */
  OWN_PLAN: {
    /** The live plan, their agent's proposals over it, what « Envoyer » would send (`GET`, `?locale=`) */
    PLAN: '/api/me/plan',
    /** The workout families « Idées » offers (`GET`, `?locale=`) */
    FAMILIES: '/api/me/plan/families',
    /** A family build measured on the athlete's anchors, nothing written (`POST`, `?locale=`) */
    SESSION_PREVIEW: '/api/me/plan/session-preview',
    /** The changes made to the plan from the Plan tab and by their agent there, newest first (`GET`, `?before=&limit=`) */
    HISTORY: '/api/me/plan/history',
    /** Add (`POST`) a session after a date's entries; the first add starts the season */
    DAY_SESSIONS: (date: string) => `/api/me/plan/days/${encodeURIComponent(date)}/sessions`,
    /** Save (`PUT`) a family build over session `position` of a date */
    DAY: (date: string, position: number) => `/api/me/plan/days/${encodeURIComponent(date)}/${position}`,
    /** Save (`PUT`) session `position` written by hand, or a rest entry */
    DAY_HAND: (date: string, position: number) =>
      `/api/me/plan/days/${encodeURIComponent(date)}/${position}/session`,
    /** Put (`POST`) session `position` back as it stood, or remove it when the athlete added it */
    DAY_RESTORE: (date: string, position: number) =>
      `/api/me/plan/days/${encodeURIComponent(date)}/${position}/restore`,
    /** Make or take off (`PUT`) the athlete's call on session `position`, « C'est mon choix » */
    DAY_CALL: (date: string, position: number) =>
      `/api/me/plan/days/${encodeURIComponent(date)}/${position}/call`,
    /** Remove (`POST`) session `position`; never the date's last entry */
    DAY_REMOVE: (date: string, position: number) =>
      `/api/me/plan/days/${encodeURIComponent(date)}/${position}/remove`,
    /** Move (`POST`) session `position` to another date */
    DAY_MOVE: (date: string, position: number) =>
      `/api/me/plan/days/${encodeURIComponent(date)}/${position}/move`,
    /** Accept (`POST`) what their agent proposed on a date, and on the other date of a session it moves */
    PROPOSAL_ACCEPT: (date: string) => `/api/me/plan/proposals/dates/${encodeURIComponent(date)}/accept`,
    /** Refuse (`POST`) what their agent proposed on a date: the live entries put back in the overlay */
    PROPOSAL_REFUSE: (date: string) => `/api/me/plan/proposals/dates/${encodeURIComponent(date)}/refuse`,
    /** What « Envoyer » would send, checked against the provider; nothing written (`POST`) */
    SEND_REVIEW: '/api/me/plan/send/review',
    /** « Envoyer »: the live plan put on the athlete's calendar (`POST`) */
    SEND: '/api/me/plan/send',
    /** The athlete's own plan thread, the Plan tab's Dravr tab: found or opened (`POST`) */
    THREAD: '/api/me/plan/thread',
  },
  // ==================== AGENT PROPOSALS ====================
  /** What outside apps proposed for the athlete to review (carnet#1544); session only, an outside credential gets 403 */
  AGENT_PROPOSALS: {
    /** What outside apps proposed, in one state (`GET`, `?state=pending|confirmed|rejected&limit`) */
    LIST: '/api/me/agent-proposals',
    /** Decide pending records (`POST {ids, decision: confirm|reject}`) */
    REVIEW: '/api/me/agent-proposals/review',
  },
  // ==================== HEALTH RECORDS ====================
  /** The athlete's own health records and lab reports (owl phase 5); session only, an outside credential gets 403 */
  HEALTH_RECORDS: {
    /** The served records of one kind (`GET`, `?kind=labs|clinical|glucose|self_reports&since&until&limit`) */
    LIST: '/api/me/health-records',
    /** The records read from a lab report, waiting for the athlete's answer (`GET`) */
    REVIEW: '/api/me/health-records/review',
    /** Confirm a pending record (`POST`, 204; 404 for any other record) */
    CONFIRM: (id: string) => `/api/me/health-records/${encodeURIComponent(id)}/confirm`,
    /** Reject a pending record (`POST`, 204; 404 for any other record) */
    REJECT: (id: string) => `/api/me/health-records/${encodeURIComponent(id)}/reject`,
    /** Upload a lab report's PDF as the raw body (`POST`, 201 new / 200 already held), or list them (`GET`) */
    LAB_DOCUMENTS: '/api/me/lab-documents',
    /** Delete one lab report and its records (`DELETE`, 204) */
    LAB_DOCUMENT: (id: string) => `/api/me/lab-documents/${encodeURIComponent(id)}`,
  },
  // ==================== DEVICE HEALTH ====================
  /** The phone's own health store (HealthKit, Health Connect), read on the device (owl phase 9); session only */
  DEVICE_HEALTH: {
    /** One page of raw samples, barrage's `DeviceSamples` (`POST`, at most 2 000 samples), answering the counts */
    SYNC: (source: string) => `/api/device-health/${encodeURIComponent(source)}/sync`,
    /** Everything synced from the store (`DELETE`), answering the counts removed */
    DATA: (source: string) => `/api/device-health/${encodeURIComponent(source)}/data`,
  },
  // ==================== GEAR LEDGER ====================
  /** The shoes the athlete declares, and the pair each activity was run in (carnet#711) */
  GEAR: {
    /** Every pair, retired ones included (`GET`); declare one (`POST`) */
    LIST: '/api/me/gear',
    /** One pair: change what was declared (`PATCH`), or delete it while nothing is attributed (`DELETE`) */
    ITEM: (gearId: string) => `/api/me/gear/${encodeURIComponent(gearId)}`,
    /** Retire a pair: it keeps its distance and history and is offered for no activity (`POST`) */
    RETIRE: (gearId: string) => `/api/me/gear/${encodeURIComponent(gearId)}/retire`,
    /** Put a retired pair back in use (`POST`) */
    RESTORE: (gearId: string) => `/api/me/gear/${encodeURIComponent(gearId)}/restore`,
    /**
     * The pair one activity was run in (`GET`), or the athlete's choice of
     * one or of none (`PUT`, body `{ gear_id }`). Addressed like the
     * activity's view.
     */
    ACTIVITY: (provider: string, activityId: string) =>
      `/api/me/activities/${encodeURIComponent(provider)}/${encodeURIComponent(activityId)}/gear`,
  },
  // ==================== IMPORTS ====================
  /** Importing the athlete's own history from a service's export (carnet#1218); session only */
  IMPORTS: {
    /** Whether imports run here, the sources, each source's running or latest import (`GET`) */
    LIST: '/api/imports',
    /** Start an import, from a link or waiting for one (`POST`, body `{ url? }`) */
    START: (source: string) => `/api/imports/${encodeURIComponent(source)}`,
    /** Whether an import can start from a link (`POST`, body `{ url }`) */
    CHECK: (source: string) => `/api/imports/${encodeURIComponent(source)}/check`,
    /** The source's running or latest import (`GET`) */
    CURRENT: (source: string) => `/api/imports/${encodeURIComponent(source)}/current`,
    /** Everything imported from the source (`DELETE`) */
    DATA: (source: string) => `/api/imports/${encodeURIComponent(source)}/data`,
    /** A page of the rows an import did not import (`GET`, `?offset=&limit=`) */
    REPORT: (source: string, importId: string) =>
      `/api/imports/${encodeURIComponent(source)}/${encodeURIComponent(importId)}/report`,
    /** Cancel an import (`POST`) */
    CANCEL: (source: string, importId: string) =>
      `/api/imports/${encodeURIComponent(source)}/${encodeURIComponent(importId)}/cancel`,
    /** Where a waiting upload's bytes go, for its owner to resume (`GET`) */
    UPLOAD_SESSION: (source: string, importId: string) =>
      `/api/imports/${encodeURIComponent(source)}/${encodeURIComponent(importId)}/upload-session`,
    /** The whole file, where the store takes no direct writes (`PUT`) */
    UPLOAD: (source: string, importId: string) =>
      `/api/imports/${encodeURIComponent(source)}/${encodeURIComponent(importId)}/upload`,
    /** The upload landed: read it (`POST`) */
    UPLOADED: (source: string, importId: string) =>
      `/api/imports/${encodeURIComponent(source)}/${encodeURIComponent(importId)}/uploaded`,
  },
  // ==================== PERSONAS ====================
  PERSONAS: {
    /** The « Style de coaching » cards, rendered from the live contract registry */
    LIST: '/api/personas',
  },
  // ==================== I18N ====================
  I18N: {
    /** The live string catalogue for one locale, revalidated by ETag */
    BUNDLE: (locale: string) => `/api/i18n/${locale}`,
  },
  // ==================== FEATURE FLAGS ====================
  FEATURE_FLAGS: {
    /** Effective feature flags for the calling user, plus the known-flag registry */
    ME: '/api/me/features',
  },
  // ==================== CALENDAR SOURCES ====================
  /** The calendars Dravr reads when it plans: connected accounts and the calendars that count (carnet#2035) */
  CALENDAR_SOURCES: {
    /** The athlete's sources and their calendars, read live (`GET`) */
    LIST: '/api/me/calendar-sources',
    /** Where to send the athlete to connect a `kind` account (`GET`, `?return_to=` for the iPhone app) */
    CONNECT: (kind: string) => `/api/me/calendar-sources/connect/${encodeURIComponent(kind)}`,
    /** Which of a source's calendars count (`PUT`, body `{ calendars }`) */
    SELECTION: (id: string) => `/api/me/calendar-sources/${encodeURIComponent(id)}/selection`,
    /** What Dravr sees over the next days, read live (`GET`) */
    DIGEST: '/api/me/calendar-sources/digest',
    /** Forget a source and withdraw its grant (`DELETE`) */
    SOURCE: (id: string) => `/api/me/calendar-sources/${encodeURIComponent(id)}`,
  },
  // ==================== WHAT'S NEW ====================
  /** Product updates: the email choice, Home's one question, and the published posts (carnet#2015, #2016) */
  WHATS_NEW: {
    /** The caller's email choice and whether Home still asks (`GET`), or a change to it (`PUT`) */
    PREFERENCES: '/api/me/product-updates',
    /** « Pas maintenant » on Home's question (`POST`, body `{ surface }`) */
    DISMISS_ASK: '/api/me/product-updates/ask/dismiss',
    /** The published posts, newest first, in the caller's language (`GET`, `?cursor=&limit=`) */
    POSTS: '/api/whats-new',
  },

  /** End-user messaging channel linking (onboarding) — not the admin channel-config surface */
  MESSAGING: {
    /** Secret-free connectable-channel list for the onboarding picker */
    CHANNELS_AVAILABLE: '/api/messaging/channels/available',
    /** Start linking a channel — returns linking URL/code (+ QR for deep-link) */
    LINK_INIT: (channel: string) => `/api/messaging/link/init/${encodeURIComponent(channel)}`,
    /** The channels the user has already linked (poll to detect link completion) */
    LINKS: '/api/messaging/links',
    /** Unlink a channel */
    LINK: (channel: string) => `/api/messaging/links/${encodeURIComponent(channel)}`,
  },
} as const;

/** Type for endpoint keys */
export type EndpointKeys = typeof ENDPOINTS;

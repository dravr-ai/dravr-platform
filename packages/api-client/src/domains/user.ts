// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: User domain API - profile, stats, MCP tokens, OAuth apps
// ABOUTME: Handles user account management and settings

import type { AxiosInstance } from 'axios';
import type {
  AccountDeletionPreview,
  ClearImportTombstoneResponse,
  CoachAccessRequestResponse,
  CoachingPersona,
  DeleteAccountRequest,
  DeleteAccountResponse,
  LegalAcceptanceInput,
  LegalAcceptanceSurface,
  LegalStatus,
  McpToken,
  MemoryEvidenceSource,
  MemoryFactKind,
  MemoryFactStatus,
  OAuthApp,
  OAuthAppCredentials,
  ParqAnswer,
  ParqQuestion,
  PasskeyAssertionJson,
  PasskeyLinkPurpose,
  PasskeyLinkResponse,
  PasskeyListResponse,
  PasskeyChallenge,
  PasskeySummary,
  RedeemSignupCodeResponse,
  ThemePreference,
  User,
} from '@pierre/shared-types';
import { parseCoachSetupResponse, type CoachSetupResponse } from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';

// Re-export types for consumers
export type { CoachingPersona, McpToken, User };

// Types - aligned with actual backend responses

/**
 * A locale the platform speaks end to end: `SUPPORTED_LOCALES` on
 * `PUT /api/user/locale`, and one column in the five-locale messaging string
 * table. `fr` is the default the server falls back to.
 */
export type SupportedLocale = 'fr' | 'en' | 'es' | 'de' | 'pt';

/** Echo returned by `PUT /api/user/locale` confirming what was stored. */
export interface UpdateLocaleResponse {
  message: string;
  locale: SupportedLocale;
}

export interface UserStats {
  connected_providers: number;
  days_active: number;
}

export interface McpTokensResponse {
  tokens: McpToken[];
}

export interface CreateMcpTokenRequest {
  name: string;
  expires_in_days?: number;
}

export interface UserOAuthAppsResponse {
  apps: OAuthApp[];
}

export interface SaveLlmCredentialsRequest {
  provider: string;
  api_key: string;
  base_url?: string;
  default_model?: string;
  scope?: 'user' | 'tenant';
}

export interface SaveLlmCredentialsResponse {
  success: boolean;
  id: string | null;
  message: string;
}

export interface UpdateProfileResponse {
  message: string;
  user: { id: string; email: string; display_name?: string };
}

/**
 * Response from `GET /api/me/onboarding-status`.
 *
 * `needs_provider_connection` is `true` when the caller has zero rows in
 * `provider_connections` and must complete the onboarding flow before the
 * messaging endpoints will accept their requests.
 */
/** A single onboarding step's persisted status (server-driven progress). */
export interface OnboardingStepState {
  /** Step id: `profile_type`, `connect_provider`, `coach_proposal`, `messaging_channel`, `messaging_configure`. */
  step_id: string;
  /** `complete` or `skipped`. */
  status: string;
}

export interface OnboardingStatusResponse {
  needs_provider_connection: boolean;
  /** How many onboarding topics (North Star + 6 pillars) the user has covered. */
  pillars_covered: number;
  /** Total onboarding topics (North Star + 6 pillars = 7). */
  pillars_total: number;
  /** `true` once all pillar context + North Star are captured. */
  onboarding_complete: boolean;
  /** Durable per-step progress; only steps the user has reached appear. */
  steps: OnboardingStepState[];
  /** The messaging channel the user chose during onboarding, if any. */
  chosen_channel: string | null;
  /** The user answered "I coach others" — the group step is part of their journey. */
  coaches_others: boolean;
  /**
   * A team-issued coach-seat invitation settled the role question and the
   * seat before onboarding began: the bar shows both as settled by it.
   * Absent from an older server, which reads as false.
   */
  settled_by_invite?: boolean;
  /**
   * Whether this person trains, decided on the server (carnet#2060): `false`
   * for a coach who answered that they coach others and do not train, `true`
   * once the role question is answered otherwise, `null` while the answer is
   * not recorded or could not be read. Read `null` as training: nothing is
   * taken away on a guess.
   * No client derives it from `steps`.
   */
  trains: boolean | null;
  /**
   * Whether this person owns their plan (carnet#1864): no human coach
   * receives their training in any group. `false` while they share with a
   * group's coach who holds coach access, whether or not that coach has
   * written any of it; `null` when their groups or that access could not be
   * read; read `null` as coached. A coach is never their own coach: the
   * groups they coach leave it `true`. Says nothing of whether they train
   * (`trains`).
   */
  self_coached: boolean | null;
}

/**
 * Creates the user API methods bound to an axios instance.
 */
export function createUserApi(axios: AxiosInstance) {
  return {
    /**
     * Update user profile.
     */
    async updateProfile(data: { display_name: string }): Promise<UpdateProfileResponse> {
      const response = await axios.put<UpdateProfileResponse>(ENDPOINTS.USER.PROFILE, data);
      return response.data;
    },

    /**
     * Get user stats.
     */
    async getStats(): Promise<UserStats> {
      const response = await axios.get<UserStats>(ENDPOINTS.USER.STATS);
      return response.data;
    },

    /**
     * Persist the user's IANA timezone so the chat prompt can render
     * `{{CURRENT_DATE}}` in their local calendar day. Callers pass
     * `Intl.DateTimeFormat().resolvedOptions().timeZone`; the server
     * validates the string parses as a known timezone before storing
     * it. Best-effort — non-fatal failures (e.g. timezone column
     * absent on an older deploy) should not block login flows.
     */
    async setTimezone(timezone: string): Promise<{ timezone: string }> {
      const response = await axios.put<{ timezone: string }>(ENDPOINTS.USER.TIMEZONE, {
        timezone,
      });
      return response.data;
    },

    /**
     * Change password.
     */
    async changePassword(currentPassword: string, newPassword: string): Promise<{ message: string }> {
      const response = await axios.put<{ message: string }>(ENDPOINTS.USER.CHANGE_PASSWORD, {
        current_password: currentPassword,
        new_password: newPassword,
      });
      return response.data;
    },

    // ==================== PASSKEYS ====================

    /** The athlete's passkeys, oldest first; 503 on a server without passkeys. */
    async listPasskeys(): Promise<PasskeySummary[]> {
      const response = await axios.get<PasskeyListResponse>(ENDPOINTS.USER.PASSKEYS);
      return response.data.passkeys;
    },

    /**
     * Email the account address a single-use link: `enrol` adds a passkey,
     * `recover` adds one that replaces all the others. The link is never in
     * the answer; 429 once the hourly budget is spent.
     */
    async requestPasskeyLink(purpose: PasskeyLinkPurpose): Promise<PasskeyLinkResponse> {
      const response = await axios.post<PasskeyLinkResponse>(ENDPOINTS.USER.PASSKEY_ENROLMENT, { purpose });
      return response.data;
    },

    /** Cancel a passkey still on its hold; 403 for one past it. */
    async cancelPasskey(id: string): Promise<void> {
      await axios.delete(ENDPOINTS.USER.PASSKEY(id));
    },

    /**
     * The assertion that removing passkey `id` asks for; 403 when the athlete
     * holds no passkey past its hold to give it.
     */
    async getPasskeyRemovalOptions(id: string): Promise<PasskeyChallenge> {
      const response = await axios.post<PasskeyChallenge>(ENDPOINTS.USER.PASSKEY_REMOVAL_OPTIONS(id));
      return response.data;
    },

    /** Remove passkey `id` with the assertion `ceremonyId` asked for; 403 when it does not confirm. */
    async removePasskey(id: string, ceremonyId: string, response: PasskeyAssertionJson): Promise<void> {
      await axios.post(ENDPOINTS.USER.PASSKEY_REMOVAL(id), { ceremony_id: ceremonyId, response });
    },

    // ==================== ACCOUNT DELETION ====================

    /**
     * What deleting the signed-in account asks for (the email, and the
     * password unless the account signs in only through Google or Apple),
     * which providers it disconnects, and what blocks it.
     */
    async getAccountDeletionPreview(): Promise<AccountDeletionPreview> {
      const response = await axios.get<AccountDeletionPreview>(ENDPOINTS.USER.ACCOUNT_DELETION);
      return response.data;
    },

    /**
     * Delete the signed-in account and every row it owns; each provider is
     * disconnected and revoked at the provider first. A refusal rejects with
     * the server's `error` code (`AccountDeletionRefusal`) in the body.
     */
    async deleteAccount(request: DeleteAccountRequest): Promise<DeleteAccountResponse> {
      const response = await axios.post<DeleteAccountResponse>(
        ENDPOINTS.USER.ACCOUNT_DELETION,
        request
      );
      return response.data;
    },

    // ==================== IMPORT TOMBSTONES ====================

    /**
     * Start fresh with an identity a deleted account left behind: clear the
     * tombstone a refusal named (`tombstoneId`), or, without one, the one
     * naming the signed-in account's own email. Clearing an email tombstone
     * re-runs admission, so `user_status` may come back `active`. An email
     * tombstone is refused (400) until the address is confirmed.
     */
    async clearImportTombstone(tombstoneId?: string): Promise<ClearImportTombstoneResponse> {
      const response = await axios.post<ClearImportTombstoneResponse>(
        ENDPOINTS.USER.IMPORT_TOMBSTONES_CLEAR,
        tombstoneId ? { tombstone_id: tombstoneId } : {}
      );
      return response.data;
    },

    /**
     * Redeem a signup code for the signed-in Pending account (carnet#1128).
     * Reached from the waiting screen, so it works before approval.
     */
    async redeemSignupCode(code: string): Promise<RedeemSignupCodeResponse> {
      const response = await axios.post<RedeemSignupCodeResponse>(
        ENDPOINTS.USER.SIGNUP_CODE_REDEEM,
        { code }
      );
      return response.data;
    },

    // ==================== LEGAL ACCEPTANCE ====================

    /**
     * Accept the current Terms of Service and Privacy Policy and confirm the
     * age, from the accept screen an account that owes an acceptance is shown
     * (carnet#1081). Answers the account's legal status after it. A pending
     * account reaches it; versions other than the current ones are refused
     * with a 400 carrying `details.action` `accept_legal_terms`.
     */
    async acceptLegal(
      input: LegalAcceptanceInput,
      surface: LegalAcceptanceSurface
    ): Promise<LegalStatus> {
      const response = await axios.post<LegalStatus>(ENDPOINTS.USER.LEGAL_ACCEPTANCE, {
        ...input,
        surface,
      });
      return response.data;
    },

    // ==================== ANALYTICS CONSENT ====================

    /**
     * Update analytics consent preference.
     */
    async updateAnalyticsConsent(enabled: boolean): Promise<{ message: string; enabled: boolean }> {
      const response = await axios.put<{ message: string; enabled: boolean }>(
        ENDPOINTS.USER.ANALYTICS_CONSENT,
        { enabled }
      );
      return response.data;
    },

    // ==================== LOCALE ====================

    /**
     * Set the language the coach answers in (`users.locale`).
     *
     * The server owns reply language; the clients own chrome language. This
     * is the one call that keeps them equal — the language switcher fires it
     * on every change. The server accepts `fr`, `en`, `es`, `de` and `pt` and
     * rejects anything else with `400`, so an unsupported tag surfaces as a
     * failed switch rather than a silently ignored preference.
     */
    async updateLocale(locale: SupportedLocale): Promise<UpdateLocaleResponse> {
      const response = await axios.put<UpdateLocaleResponse>(ENDPOINTS.USER.LOCALE, {
        locale,
      });
      return response.data;
    },

    // ==================== THEME ====================

    /**
     * Persist the viewer's theme choice (`users.theme`) via
     * `PUT /api/user/theme`. `light` / `dark` pin a scheme across devices;
     * `null` means "follow the system". The server answers `204 No Content`,
     * so there is nothing to return — callers fire this alongside the local
     * theme flip and must never let a failed write block that flip.
     */
    async updateTheme(theme: ThemePreference): Promise<void> {
      await axios.put(ENDPOINTS.USER.THEME, { theme });
    },

    // ==================== COACHING PERSONA ====================

    /**
     * Update the user's coaching persona — output format / citation
     * density / notification cadence preference. Persona is orthogonal to
     * the chosen coach personality; the same coach speaks differently
     * to a Casual user versus a PowerAthlete user.
     */
    async setCoachingPersona(
      persona: CoachingPersona,
    ): Promise<{ message: string; persona: CoachingPersona }> {
      const response = await axios.put<{ message: string; persona: CoachingPersona }>(
        ENDPOINTS.USER.COACHING_PERSONA,
        { persona },
      );
      return response.data;
    },

    /**
     * Record the onboarding role answer — whether the user coaches others.
     * A role, never a style: it leaves the coaching persona (reply style)
     * alone, so a coach's own conversation keeps their own voice
     * (carnet#827).
     */
    async setCoachingRole(coachesOthers: boolean): Promise<{ coaches_others: boolean }> {
      const response = await axios.put<{ coaches_others: boolean }>(
        ENDPOINTS.USER.COACHING_ROLE,
        { coaches_others: coachesOthers },
      );
      return response.data;
    },

    /** The caller's latest coach-access request, or `null` when they never asked. */
    async getCoachAccessRequest(): Promise<CoachAccessRequestResponse> {
      const response = await axios.get<CoachAccessRequestResponse>(
        ENDPOINTS.USER.COACH_ACCESS_REQUEST,
      );
      return response.data;
    },

    /**
     * Ask for coach access in one tap, naming the group the coach made so a
     * grant attaches them to it. Returns the request already waiting when
     * one is pending. Grants nothing by itself: an admin decides.
     */
    async requestCoachAccess(groupId?: string): Promise<CoachAccessRequestResponse> {
      const response = await axios.post<CoachAccessRequestResponse>(
        ENDPOINTS.USER.COACH_ACCESS_REQUEST,
        groupId ? { group_id: groupId } : {},
      );
      return response.data;
    },

    /**
     * Withdraw the coach-access request waiting (carnet#1522). The request is
     * deleted, so the coach may ask again at once; the answer is their latest
     * request left — an earlier decided one, or `null`.
     */
    async cancelCoachAccessRequest(): Promise<CoachAccessRequestResponse> {
      const response = await axios.delete<CoachAccessRequestResponse>(
        ENDPOINTS.USER.COACH_ACCESS_REQUEST,
      );
      return response.data;
    },

    /**
     * The pending coach's checklist (carnet#1529): the seat, the athlete
     * invited, a coaching platform linked — each done from server state —
     * with the groups, the athlete who joined and the platform it read.
     */
    async getCoachSetup(): Promise<CoachSetupResponse> {
      const response = await axios.get<unknown>(ENDPOINTS.USER.COACH_SETUP);
      const parsed = parseCoachSetupResponse(response.data);
      if (parsed === null) {
        throw new Error(`Unexpected response shape from ${ENDPOINTS.USER.COACH_SETUP}`);
      }
      return parsed;
    },

    // ==================== MCP TOKENS ====================

    /**
     * List MCP tokens.
     */
    async getMcpTokens(): Promise<McpTokensResponse> {
      const response = await axios.get<McpTokensResponse>(ENDPOINTS.USER.MCP_TOKENS);
      return response.data;
    },

    /**
     * Create a new MCP token.
     */
    async createMcpToken(request: CreateMcpTokenRequest): Promise<McpToken> {
      const response = await axios.post<McpToken>(ENDPOINTS.USER.MCP_TOKENS, request);
      return response.data;
    },

    /**
     * Revoke an MCP token.
     */
    async revokeMcpToken(tokenId: string): Promise<{ success: boolean }> {
      const response = await axios.delete<{ success: boolean }>(ENDPOINTS.USER.MCP_TOKEN(tokenId));
      return response.data;
    },

    // ==================== OAUTH APPS ====================

    /**
     * Get user's registered OAuth apps.
     */
    async getOAuthApps(): Promise<UserOAuthAppsResponse> {
      const response = await axios.get<UserOAuthAppsResponse>(ENDPOINTS.USER.OAUTH_APPS);
      return response.data;
    },

    /**
     * Register an OAuth app. The answer's `redirect_uri` is the server's
     * callback, the URL to register in the provider app.
     */
    async registerOAuthApp(credentials: OAuthAppCredentials): Promise<{
      success: boolean;
      provider: string;
      redirect_uri: string;
      message: string;
    }> {
      const response = await axios.post<{
        success: boolean;
        provider: string;
        redirect_uri: string;
        message: string;
      }>(ENDPOINTS.USER.OAUTH_APPS, credentials);
      return response.data;
    },

    /**
     * Delete an OAuth app.
     */
    async deleteOAuthApp(provider: string): Promise<void> {
      await axios.delete(ENDPOINTS.USER.OAUTH_APP(provider));
    },

    // ==================== LLM SETTINGS ====================

    /**
     * Save LLM credentials for a provider.
     *
     * LIMITATION(registre#230): `saveLlmCredentials`, `validateLlmCredentials` and
     * `deleteLlmCredentials` have no production caller. The athlete-facing
     * AI-provider surface was removed from both clients — nobody brings their own
     * model — and the endpoints and these three methods are kept by decision, for a
     * re-add. Per-tenant provider configuration continues through the admin
     * console.
     */
    async saveLlmCredentials(
      data: SaveLlmCredentialsRequest
    ): Promise<SaveLlmCredentialsResponse> {
      const response = await axios.put<SaveLlmCredentialsResponse>(
        ENDPOINTS.USER.LLM_SETTINGS,
        data
      );
      return response.data;
    },

    /**
     * Validate LLM credentials without saving.
     */
    async validateLlmCredentials(
      data: { provider: string; api_key: string; base_url?: string }
    ): Promise<{ valid: boolean; provider?: string; models?: string[]; error?: string }> {
      const response = await axios.post<{ valid: boolean; provider?: string; models?: string[]; error?: string }>(
        ENDPOINTS.USER.LLM_SETTINGS_VALIDATE,
        data
      );
      return response.data;
    },

    /**
     * Delete LLM credentials for a provider.
     */
    async deleteLlmCredentials(
      provider: string
    ): Promise<{ success: boolean; message: string }> {
      const response = await axios.delete<{ success: boolean; message: string }>(
        ENDPOINTS.USER.LLM_SETTINGS_PROVIDER(provider)
      );
      return response.data;
    },

    /**
     * List the harness memory facts the platform has stored about the
     * authenticated user. Powers the Sprint C5 "what the coach
     * remembers" panel.
     */
    async listMemoryFacts(params?: {
      agent_id?: string;
      kind?: string;
      limit?: number;
      /** `draft` lists the facts waiting for the athlete; the default is the kept ones. */
      status?: MemoryFactStatus;
    }): Promise<MemoryFactListResponse> {
      const query = new URLSearchParams();
      if (params?.agent_id) query.append('agent_id', params.agent_id);
      if (params?.status) query.append('status', params.status);
      if (params?.kind) query.append('kind', params.kind);
      if (params?.limit !== undefined) query.append('limit', String(params.limit));
      const path = query.toString()
        ? `/api/memory/facts?${query.toString()}`
        : '/api/memory/facts';
      const response = await axios.get<MemoryFactListResponse>(path);
      return response.data;
    },

    /**
     * GDPR-grade Forget for a single stored fact. Returns `{ deleted }`
     * indicating whether a row was actually removed; the post-condition
     * is idempotent ("the fact is gone") regardless.
     */
    async forgetMemoryFact(factId: string): Promise<ForgetMemoryFactResponse> {
      const response = await axios.delete<ForgetMemoryFactResponse>(
        `/api/memory/facts/${encodeURIComponent(factId)}`,
      );
      return response.data;
    },

    /**
     * Keep a draft fact: from now on the coach reads it. Fails with 409 when
     * a newer fact about the same thing was saved since the draft was written,
     * so the draft no longer says what is current.
     */
    async approveMemoryFact(factId: string): Promise<ApproveMemoryFactResponse> {
      const response = await axios.post<ApproveMemoryFactResponse>(
        `/api/memory/facts/${encodeURIComponent(factId)}/approve`,
      );
      return response.data;
    },

    /** The seven PAR-Q+ pre-participation questions. */
    async getParqQuestions(): Promise<{ questions: ParqQuestion[] }> {
      const response = await axios.get<{ questions: ParqQuestion[] }>(ENDPOINTS.USER.PARQ);
      return response.data;
    },

    /**
     * Submit PAR-Q answers. Each "yes" raises a coach-visible medical flag with a
     * 12-month freshness horizon; a "yes" never blocks sign-up.
     */
    async submitParq(answers: ParqAnswer[]): Promise<{ flags_raised: number }> {
      const response = await axios.post<{ flags_raised: number }>(ENDPOINTS.USER.PARQ, {
        answers,
      });
      return response.data;
    },

    /**
     * Persist the about-you onboarding answers as onboarding facts. Every field
     * is optional — a partial answer is worth strictly more than none.
     */
    async saveAboutYou(answers: {
      north_star?: string;
      primary_sport?: string;
      goal?: string;
    }): Promise<{ facts_written: number }> {
      const response = await axios.post<{ facts_written: number }>(
        ENDPOINTS.USER.ABOUT_YOU,
        answers,
      );
      return response.data;
    },

    /**
     * Cheap self-read the web uses to decide, right after login,
     * whether to render the onboarding screen or route to the main UI.
     *
     * Returns `{ needs_provider_connection: true }` when the caller has zero
     * rows in `provider_connections` — the same source of truth the messaging
     * endpoints use, so the gate and the redirect can never drift.
     */
    async getOnboardingStatus(): Promise<OnboardingStatusResponse> {
      const response = await axios.get<OnboardingStatusResponse>(
        ENDPOINTS.USER.ONBOARDING_STATUS,
      );
      return response.data;
    },

    /**
     * Persist an onboarding step's completion status so the flow is durable and
     * follows the user across devices (rather than living only in localStorage).
     * `agentId` is set only for the coach-proposal step: the agent the athlete
     * picked (or the first proposed one on Skip), which the server makes their
     * selected agent and binds their personal thread to. Absent, the server
     * changes neither.
     * `teamAgentIds` is also the coach-proposal step's: every agent the athlete
     * starts with (the lead included), each joined to their team before the
     * lead is selected; an id the athlete cannot be given refuses the whole
     * write. Returns nothing (204); most steps treat failure as non-fatal —
     * the local flag still advances the flow — but the team step awaits it.
     */
    async setOnboardingStep(
      stepId: string,
      status: 'complete' | 'skipped' | 'not_applicable',
      options?: { agentId?: string; teamAgentIds?: string[] },
    ): Promise<void> {
      // An undefined field is dropped by JSON serialization, so a step that
      // carries neither sends `{ status }` alone.
      await axios.put(ENDPOINTS.USER.ONBOARDING_STEP(stepId), {
        status,
        agent_id: options?.agentId,
        team_agent_ids: options?.teamAgentIds,
      });
    },
  };
}

/**
 * Wire shape for a single user_facts row served to the memory panel.
 *
 * `kind` is the server's `FactKind` serde string, typed by the shared
 * {@link MemoryFactKind} vocabulary rather than re-spelled here. `agent_title` is
 * the coach behind `agent_id`, joined by the server so the panel can name the
 * coach; a fact no coach authored, or whose coach is gone, carries none.
 */
export interface MemoryFactRow {
  id: string;
  agent_id: string | null;
  agent_title: string | null;
  kind: MemoryFactKind;
  /** What the fact says, as a `PredicateCode` slug (`training_for`, `states`, ...). */
  predicate_code: string;
  /** The athlete's own words for the value, in their language. */
  object: string;
  /** The whole fact as one sentence in the athlete's locale, rendered by the server. */
  sentence: string;
  confidence: number;
  source_msg_id: string | null;
  updated_at: string;
  /** `draft` until the athlete keeps it; only `approved` facts reach the coach. */
  status: MemoryFactStatus;
  /** The words the fact was taken from, quoted verbatim; `null` for a form answer. */
  evidence: string | null;
  /** Whose words {@link evidence} quotes. */
  evidence_source: MemoryEvidenceSource | null;
}

export interface MemoryFactListResponse {
  facts: MemoryFactRow[];
  total: number;
}

export interface ForgetMemoryFactResponse {
  deleted: boolean;
}

export interface ApproveMemoryFactResponse {
  fact: MemoryFactRow;
}

/**
 * True when {@link UserApi.approveMemoryFact} refused a draft because a newer
 * fact about the same thing was saved after it: the draft can only be discarded.
 */
export function isSupersededDraftError(error: unknown): boolean {
  const response = (error as { response?: { status?: number } } | null)?.response;
  return response?.status === 409;
}

export type UserApi = ReturnType<typeof createUserApi>;

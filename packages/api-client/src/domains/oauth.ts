// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: OAuth domain API - provider connections and authorization
// ABOUTME: Handles OAuth flow initiation and connection status

import type { AxiosInstance, AxiosResponse, AxiosRequestConfig } from 'axios';
import type {
  AiConsentStateResponse,
  AgentConsentPromptAnswer,
  AgentConsentPromptState,
  ExtendedProviderStatus,
  ProvidersStatusResponse,
  ApiMetadata,
  BrowserSigninCatalog,
  BrowserSigninCookie,
  OAuthGrant,
  OAuthGrantReceipt,
  OAuthGrantReceiptPage,
  OAuthStandingPolicy,
  SciotteCancelResponse,
  SciotteLoginResponse,
  SciotteTarget,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';

// Backpressure retry parameters for the session-read provider. The platform
// answers HTTP 503 + `Retry-After` when the dedicated session-read
// service sheds load; clients retry with jittered exponential backoff so a
// thundering herd at t+Retry-After doesn't re-saturate the service on every
// synchronized tick. Values are fixed per-release — admins tune the
// limit on the service (DRAVR_SCIOTTE_MAX_CONCURRENT and friends),
// not the client.
const SCIOTTE_RETRY_MAX_ATTEMPTS = 3;
const SCIOTTE_RETRY_BASE_MS = 1000;
const SCIOTTE_RETRY_JITTER_MS = 500;
const SCIOTTE_BUSY_STATUS = 503;

interface SciotteBusyErrorShape {
  response?: {
    status?: number;
    headers?: Record<string, string | number | undefined>;
    data?: { error?: string; reason?: string; details?: { retry_after_secs?: number } };
  };
}

/** What a credential sign-in step carries beyond its body. */
export interface SciotteRequestOptions {
  /**
   * Aborts the step: the window that started it was closed. The connection
   * drops, and the server drops the login it was running.
   */
  signal?: AbortSignal;
  /**
   * Names the sign-in window's opening the step belongs to, sent as
   * `attempt_id`. Closing the window cancels that attempt by the same id
   * ({@link createOAuthApi}'s `sciotteCancel`).
   */
  attemptId?: string;
}

/** `body`, carrying `attempt_id` when the step names an attempt. */
function withAttempt<TBody extends object>(
  body: TBody,
  options: SciotteRequestOptions,
): TBody & { attempt_id?: string } {
  return options.attemptId === undefined ? body : { ...body, attempt_id: options.attemptId };
}

/** Waits `ms`, or rejects at once when `signal` fires first. */
function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(signal.reason);
      return;
    }
    const onAbort = () => {
      clearTimeout(timer);
      reject(signal?.reason);
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

/**
 * POST wrapper that retries on HTTP 503 from the session-read backpressure
 * limiter. Honours the server's `Retry-After` header as the lower bound
 * on the delay and adds random jitter so concurrent clients don't
 * synchronise their retries. Any non-503 error propagates immediately;
 * the final axios error is re-thrown after `SCIOTTE_RETRY_MAX_ATTEMPTS`
 * so the caller's existing error handling still surfaces it to the UI.
 */
async function postWithSciotteBackpressureRetry<TResponse, TBody>(
  axios: AxiosInstance,
  path: string,
  body: TBody,
  config: AxiosRequestConfig,
): Promise<AxiosResponse<TResponse>> {
  let attempt = 0;
  while (true) {
    try {
      return await axios.post<TResponse>(path, body, config);
    } catch (err) {
      const typed = err as SciotteBusyErrorShape;
      const status = typed.response?.status;
      if (status !== SCIOTTE_BUSY_STATUS || attempt >= SCIOTTE_RETRY_MAX_ATTEMPTS) {
        throw err;
      }
      const retryAfterHeader = typed.response?.headers?.['retry-after'];
      // The server's refusal carries the wait in `details`, the same value
      // it sends as the header.
      const retryAfterFromBody = typed.response?.data?.details?.retry_after_secs;
      const retryAfterSecs =
        Number(retryAfterHeader ?? retryAfterFromBody ?? 0) || 0;
      const exponentialMs = SCIOTTE_RETRY_BASE_MS * 2 ** attempt;
      const jitterMs = Math.random() * SCIOTTE_RETRY_JITTER_MS;
      const delayMs = Math.max(retryAfterSecs * 1000, exponentialMs) + jitterMs;
      attempt += 1;
      // A closed window ends the wait too, not only the request.
      await sleep(delayMs, config.signal as AbortSignal | undefined);
    }
  }
}

// Re-export for consumers
export type { ExtendedProviderStatus, ProvidersStatusResponse };

export interface MobileOAuthInitResponse {
  authorization_url: string;
  state: string;
  code_verifier?: string;
  metadata: ApiMetadata;
}

/** What an OAuth start carries beyond the provider. */
export interface OAuthStartOptions {
  /**
   * The athlete ticked the provider's notice on this attempt (the card's
   * `consent_required`, WHOOP's owner authorization). The server refuses a
   * start whose notice is outstanding without it.
   */
  tosConsent?: boolean;
  /**
   * The athlete's sign-in for the provider could not complete (a provider
   * challenge, or the sign-in service down), so this start is its fallback.
   * The server then authorizes even a dead grant instead of sending the
   * athlete back into that sign-in (carnet#1667).
   */
  signInBlocked?: boolean;
  /**
   * The consents the connect offers without requiring them that the athlete
   * ticked, by key (the card's `connect_consents`): Garmin's AI use and
   * workout transfer, or Garmin's AI use alone on a relay of Garmin
   * recordings (intervals.icu, Strava, TrainingPeaks). The connect goes
   * through with none (carnet#1157, carnet#1390, carnet#1953).
   */
  consents?: readonly string[];
}

/** The query string an OAuth start carries for `options`, with its `?`, or empty. */
function oauthStartQuery(options: OAuthStartOptions, params = new URLSearchParams()): string {
  if (options.tosConsent) params.set('tos_consent', 'true');
  if (options.signInBlocked) params.set('sign_in_blocked', 'true');
  if (options.consents?.length) params.set('consents', options.consents.join(','));
  const query = params.toString();
  return query ? `?${query}` : '';
}

/** The subprotocol the takeover socket speaks; the server echoes it back. */
export const SCIOTTE_TAKEOVER_PROTOCOL = 'pierre-takeover';

/** How to open a takeover socket: where, and the subprotocols that carry its token. */
export interface SciotteTakeoverSocket {
  url: string;
  protocols: string[];
}

/**
 * The takeover socket's URL on the origin of `base` (an absolute http(s) URL
 * of the API): `ws://` under `http://`, `wss://` under `https://`. It carries
 * no token: a URL reaches proxy and request logs. `null` when `base` is not
 * an absolute http(s) URL.
 */
export function sciotteTakeoverSocketUrl(base: string): string | null {
  const match = /^(https?):\/\/([^/?#]+)/i.exec(base);
  if (!match) return null;
  const scheme = match[1].toLowerCase() === 'https' ? 'wss' : 'ws';
  return `${scheme}://${match[2]}${ENDPOINTS.PROVIDERS.SCIOTTE_TAKEOVER_SOCKET}`;
}

/**
 * The subprotocols a takeover socket offers: the fixed one the server echoes,
 * and the takeover token beside it (`pierre-takeover.<token>`). The upgrade's
 * `Sec-WebSocket-Protocol` header carries the token, which no log records.
 * A JWT's characters are all valid in a subprotocol.
 */
export function sciotteTakeoverProtocols(token: string): string[] {
  return [SCIOTTE_TAKEOVER_PROTOCOL, `${SCIOTTE_TAKEOVER_PROTOCOL}.${token}`];
}

/**
 * Creates the OAuth API methods bound to an axios instance.
 */
export function createOAuthApi(axios: AxiosInstance) {
  return {
    /**
     * URL a browser can be navigated to in order to start the OAuth flow.
     *
     * Synchronous by design: it names a real same-origin page that redirects
     * onward, so the click handler can navigate to it at once (the web app
     * goes there in its own tab) with nothing awaited first. Fetching an
     * authorization URL first and navigating after the await left the window
     * empty for the whole round trip — which iPhone users reported as a
     * broken connect.
     */
    authorizeUrl(provider: string, options: OAuthStartOptions = {}): string {
      const base = (axios.defaults.baseURL ?? '').replace(/\/$/, '');
      return `${base}${ENDPOINTS.OAUTH.AUTHORIZE(provider)}${oauthStartQuery(options)}`;
    },

    /**
     * Initialize mobile OAuth flow for a provider.
     * Returns the authorization URL and PKCE parameters.
     */
    async initMobileOAuth(
      provider: string,
      redirectUri?: string,
      options: OAuthStartOptions = {}
    ): Promise<MobileOAuthInitResponse> {
      const params = new URLSearchParams();
      if (redirectUri) {
        params.set('redirect_uri', redirectUri);
      }
      const url = `${ENDPOINTS.OAUTH.MOBILE_INIT(provider)}${oauthStartQuery(options, params)}`;

      const response = await axios.get<MobileOAuthInitResponse>(url);
      return response.data;
    },

    /**
     * Get all providers (OAuth and non-OAuth) with connection status.
     * Includes synthetic providers and other non-OAuth data sources.
     */
    async getProvidersStatus(): Promise<ProvidersStatusResponse> {
      const response = await axios.get<ProvidersStatusResponse>(ENDPOINTS.PROVIDERS.STATUS);
      return response.data;
    },

    /**
     * Disconnect a provider by deleting stored OAuth tokens.
     */
    async disconnectProvider(provider: string): Promise<void> {
      await axios.delete(ENDPOINTS.OAUTH.DISCONNECT(provider));
    },

    /**
     * The account's answer to the consent to AI use of `provider`'s data, or
     * of a consent class such as `sensitive_t2` (which has no card): `true`
     * given, `false` not given, `null` when no such consent is asked.
     */
    async getAiConsent(provider: string): Promise<boolean | null> {
      const response = await axios.get<AiConsentStateResponse>(ENDPOINTS.PROVIDERS.AI_CONSENT(provider));
      return response.data.ai_consent;
    },

    /**
     * The one-time question asking the athlete to let their agent read its
     * memory and their health records: whether it is due, and the standing
     * answers (carnet#1544).
     */
    async getAgentConsentPrompt(): Promise<AgentConsentPromptState> {
      const response = await axios.get<AgentConsentPromptState>(ENDPOINTS.PROVIDERS.AGENT_CONSENT_PROMPT);
      return response.data;
    },

    /**
     * Answer the one-time question: give the ticked consents, or dismiss it.
     * It is not asked again either way.
     */
    async answerAgentConsentPrompt(answer: AgentConsentPromptAnswer): Promise<AgentConsentPromptState> {
      const response = await axios.post<AgentConsentPromptState>(ENDPOINTS.PROVIDERS.AGENT_CONSENT_PROMPT, answer);
      return response.data;
    },

    /**
     * Give the account's consent to AI use of `provider`'s data (the card's
     * `ai_consent`), in the current version of its notice.
     */
    async grantAiConsent(provider: string): Promise<void> {
      await axios.put(ENDPOINTS.PROVIDERS.AI_CONSENT(provider));
    },

    /**
     * Withdraw the account's consent to AI use of `provider`'s data. No model
     * reads that provider's data afterwards; the data stays visible and the
     * connection stays active.
     */
    async withdrawAiConsent(provider: string): Promise<void> {
      await axios.delete(ENDPOINTS.PROVIDERS.AI_CONSENT(provider));
    },

    /**
     * Let Dravr send `provider` the athlete's data (the card's
     * `transfer_consent`): Garmin then receives the workouts the agent plans.
     */
    async grantTransferConsent(provider: string): Promise<void> {
      await axios.put(ENDPOINTS.PROVIDERS.TRANSFER_CONSENT(provider));
    },

    /**
     * Stop Dravr sending `provider` the athlete's data. Nothing more is
     * written to that provider; the connection stays active.
     */
    async withdrawTransferConsent(provider: string): Promise<void> {
      await axios.delete(ENDPOINTS.PROVIDERS.TRANSFER_CONSENT(provider));
    },

    /**
     * List the caller's connected MCP OAuth apps (external clients they approved
     * on the OAuth consent screen), most recent first.
     */
    async listConnectedApps(): Promise<OAuthGrant[]> {
      const response = await axios.get<{ grants: OAuthGrant[] }>(
        ENDPOINTS.OAUTH.CONNECTED_APPS
      );
      return response.data.grants;
    },

    /**
     * Revoke one connected MCP OAuth app; that client must re-consent on its
     * next authorization.
     */
    async revokeConnectedApp(id: string): Promise<void> {
      await axios.delete(ENDPOINTS.OAUTH.CONNECTED_APP(id));
    },

    /**
     * One connected app grant's signed receipts (issue, revoke, expire),
     * newest first, a page at a time; a grant deleted with its client keeps
     * them.
     */
    async listConnectedAppReceipts(id: string, page: OAuthGrantReceiptPage = {}): Promise<OAuthGrantReceipt[]> {
      const response = await axios.get<{ receipts: OAuthGrantReceipt[] }>(
        ENDPOINTS.OAUTH.CONNECTED_APP_RECEIPTS(id),
        { params: page },
      );
      return response.data.receipts;
    },

    /**
     * Every signed receipt of the caller's connected app grants, newest
     * first, a page at a time: the grant history.
     */
    async listGrantReceipts(page: OAuthGrantReceiptPage = {}): Promise<OAuthGrantReceipt[]> {
      const response = await axios.get<{ receipts: OAuthGrantReceipt[] }>(
        ENDPOINTS.OAUTH.GRANT_RECEIPTS,
        { params: page },
      );
      return response.data.receipts;
    },

    /**
     * The caller's live standing policies ("Always allow this app this
     * preset"), newest first.
     */
    async listStandingPolicies(): Promise<OAuthStandingPolicy[]> {
      const response = await axios.get<{ policies: OAuthStandingPolicy[] }>(
        ENDPOINTS.OAUTH.STANDING_POLICIES,
      );
      return response.data.policies;
    },

    /**
     * Remove one standing policy: its preset grant is no longer renewed
     * without the consent screen; the grants it renewed stay as they are.
     */
    async removeStandingPolicy(id: string): Promise<void> {
      await axios.delete(ENDPOINTS.OAUTH.STANDING_POLICY(id));
    },

    /**
     * Link an Intervals.icu account using the athlete id + personal API key:
     * the coach's path (only the key reads the athletes they coach), and the
     * only one while the card offers no authorization. The server validates
     * the pair against the live API before storing it.
     */
    async linkIntervalsIcu(params: {
      athlete_id: string;
      api_key: string;
      /**
       * The offered consents the athlete ticked on this connect
       * (the card's `connect_consents`): Garmin's AI use, for the Garmin watch's
       * workouts Intervals.icu relays (carnet#1953). None is an answer too.
       */
      consents?: readonly string[];
    }): Promise<IntervalsIcuLinkResponse> {
      const response = await axios.post<IntervalsIcuLinkResponse>(
        ENDPOINTS.PROVIDERS.INTERVALS_ICU_LINK,
        params,
      );
      return response.data;
    },

    /**
     * Disconnect the linked Intervals.icu account.
     */
    async disconnectIntervalsIcu(): Promise<void> {
      await axios.delete(ENDPOINTS.PROVIDERS.INTERVALS_ICU_DISCONNECT);
    },

    /**
     * Start the session-read credential login flow (headless browser).
     * Returns status: 'connected', 'two_factor_choice', 'otp_required', 'number_match', or failed.
     */
    async sciotteLogin(params: {
      email: string;
      password: string;
      method: 'email' | 'google' | 'apple';
      target: SciotteTarget;
      /** The user ticked the provider's exposure notice on this attempt (TrainingPeaks, COROS). */
      tos_consent?: boolean;
      /** The offered consents the athlete ticked on this connect (the card's `connect_consents`). */
      consents?: readonly string[];
    }, options: SciotteRequestOptions = {}): Promise<SciotteLoginResponse> {
      const response = await postWithSciotteBackpressureRetry<
        SciotteLoginResponse,
        typeof params & { attempt_id?: string }
      >(axios, '/api/providers/sciotte/login', withAttempt(params, options), {
        timeout: 1_200_000,
        signal: options.signal,
      });
      return response.data;
    },

    /**
     * Select a 2FA option during the credential login.
     */
    async sciotteSelect2FA(optionId: string, options: SciotteRequestOptions = {}): Promise<SciotteLoginResponse> {
      const response = await postWithSciotteBackpressureRetry<
        SciotteLoginResponse,
        { option_id: string; attempt_id?: string }
      >(
        axios,
        '/api/providers/sciotte/select-2fa',
        withAttempt({ option_id: optionId }, options),
        { timeout: 1_200_000, signal: options.signal },
      );
      return response.data;
    },

    /**
     * Submit OTP code during the credential login.
     */
    async sciotteSubmitOTP(code: string, options: SciotteRequestOptions = {}): Promise<SciotteLoginResponse> {
      const response = await postWithSciotteBackpressureRetry<
        SciotteLoginResponse,
        { code: string; attempt_id?: string }
      >(
        axios,
        '/api/providers/sciotte/submit-otp',
        withAttempt({ code }, options),
        { timeout: 1_200_000, signal: options.signal },
      );
      return response.data;
    },

    /**
     * The takeover socket of a sign-in a provider's robot check parked: its
     * URL on the API's own origin — or on `fallbackOrigin` when the client's
     * base URL is relative (a web app served beside its API) — and the
     * subprotocols that carry `token`. `null` when neither origin is an
     * absolute http(s) URL.
     */
    sciotteTakeoverSocket(token: string, fallbackOrigin?: string): SciotteTakeoverSocket | null {
      const base = axios.defaults.baseURL ?? '';
      const url = sciotteTakeoverSocketUrl(base) ?? (fallbackOrigin ? sciotteTakeoverSocketUrl(fallbackOrigin) : null);
      return url ? { url, protocols: sciotteTakeoverProtocols(token) } : null;
    },

    /**
     * Cancel the sign-in attempt a closed window left running: the server
     * stops its step and releases its parked flow. Best effort, so it is
     * sent once and never retried on a busy answer.
     */
    async sciotteCancel(attemptId: string): Promise<SciotteCancelResponse> {
      const response = await axios.post<SciotteCancelResponse>(
        '/api/providers/sciotte/cancel',
        { attempt_id: attemptId },
      );
      return response.data;
    },

    /**
     * How each provider is signed in to from the athlete's own browser
     * (carnet#1617): the page the extension or WebView opens, the URLs that
     * say the athlete is signed in, and the domain of the session's cookies.
     */
    async browserSigninCatalog(): Promise<BrowserSigninCatalog> {
      const response = await axios.get<BrowserSigninCatalog>('/api/providers/browser-signin');
      return response.data;
    },

    /**
     * Hand Dravr the cookies the athlete's browser holds once signed in to
     * `target`: stored as the provider's connection once a read through them
     * succeeds, answering as a sign-in does (`connected`).
     */
    async browserSignin(
      target: SciotteTarget,
      cookies: BrowserSigninCookie[],
      options: { tosConsent?: boolean; consents?: readonly string[]; signal?: AbortSignal } = {},
    ): Promise<SciotteLoginResponse> {
      const response = await axios.post<SciotteLoginResponse>(
        `/api/providers/browser-signin/${target}`,
        { cookies, tos_consent: options.tosConsent ?? false, consents: options.consents ?? [] },
        { signal: options.signal },
      );
      return response.data;
    },
  };
}

export interface IntervalsIcuLinkResponse {
  /** `"connected"` on success. */
  status: string;
  /** Always `"intervals_icu"`. */
  provider: string;
  /** The athlete the API key resolved to, echoed back for confirmation. */
  athlete: { id: string; name?: string | null };
}

export type OAuthApi = ReturnType<typeof createOAuthApi>;

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Classifies a failed API call into a kind the UI can translate, from status not prose
// ABOUTME: One classifier, so an offline device never reads back as a rejected password

import { LEGAL_ACCEPTANCE_REQUIRED_CODE } from '@pierre/api-client';
import { formatDate } from '@pierre/chat-utils';
import { providerBrand, sciotteTargetForBackend } from '@pierre/shared-constants';
import type { UserStatus } from '@pierre/shared-types';

/**
 * What went wrong, in terms a screen can turn into a sentence.
 *
 * Deliberately a closed set of kinds rather than a message: the caller owns
 * the wording, because the same failure reads differently on a login form
 * ("wrong password") and on a settings page ("your session expired"). The
 * classifier only says which of those happened.
 */
export type ApiErrorKind =
  | 'offline'
  | 'network'
  | 'timeout'
  | 'credentials'
  | 'unauthorized'
  /**
   * A 403. Always a refusal re-authenticating cannot fix: the transport
   * intercepts the one 403 that re-auth *does* fix — RFC 6750's
   * `insufficient_scope` — and drives sign-in before the rejection ever
   * reaches a screen. So a `forbidden` here means the athlete is signed in
   * correctly and the answer is still no, and the wording must never suggest
   * signing in again.
   */
  | 'forbidden'
  | 'notFound'
  | 'validation'
  /** Over a usage limit (429). Recovers by waiting or by freeing something up. */
  | 'quota'
  | 'server'
  | 'unknown';

export interface ClassifiedApiError {
  kind: ApiErrorKind;
  /**
   * Detail the SERVER supplied, when it actually answered. Never a stringified
   * Error — the two hand-rolled extractors this replaces both ended with
   * `${prefix}: ${err}`, which put "AxiosError: Network Error" in front of
   * athletes and leaked internals into the UI.
   */
  detail?: string;
  /** Present only when a response came back. Absent means the request never landed. */
  status?: number;
  /**
   * The limit the server counted, when it named one. Only ever set on a
   * `quota` kind, and the reason that kind exists: which limit was hit is the
   * whole actionable part, since "delete a conversation" and "resets tomorrow"
   * are different instructions.
   */
  quota?: QuotaDetails;
}

/**
 * A translator, as the web's `t` is.
 *
 * Takes the interpolation bag because a quota sentence has to name the numbers
 * it hit. A caller holding a bare `(key) => string` still satisfies this — TS
 * accepts a function that ignores an argument — so the narrower callers that
 * predate the quota path need no change.
 */
export type ApiErrorTranslate = (key: string, params?: Record<string, string | number>) => string;

/**
 * What the server says when a caller is over one of its usage limits.
 *
 * A refusal at the monthly replies carries more than these — `coach_pool`
 * when the spent allowance is the coach's pool, `extra_replies` when the
 * payer's extra replies sell — and {@link classifyApiError} hands the whole
 * object on untouched, so a screen that words those reads them there.
 */
interface QuotaDetails {
  limit_type?: string;
  current?: number;
  limit?: number;
  /** When the counted window starts again (RFC 3339); may be empty. */
  resets_at?: unknown;
  /**
   * Why the limit applies here, when the server narrows it: a conversation-cap
   * refusal for a turn into an archived thread names `conversation_archived`,
   * because "delete one to start a new one" is the wrong instruction there.
   */
  reason?: unknown;
  /** The coaching platform a delegated-link refusal is about. */
  provider?: unknown;
  /** The 1-based step a coach editor refusal is about (carnet#1727). */
  step?: unknown;
  /** The step target a coach editor refusal is about, as written. */
  target?: unknown;
  /** What the server says the client should do instead, e.g. `open_billing_portal`. */
  action?: unknown;
}

/** The `details.reason` of a cap refusal for a turn into an archived thread. */
const ARCHIVED_CONVERSATION_REASON = 'conversation_archived';

/**
 * The `limit_type` of a refusal at the plan's monthly replies
 * (`pierre_services::reply_allowance::LIMIT_TYPE`).
 */
export const MONTHLY_REPLIES_LIMIT_TYPE = 'monthly_replies';

/**
 * The error shape this module reads, duck-typed rather than imported.
 *
 * Deliberately not `AxiosError`: this package must stay usable from React
 * Native, from a plain `fetch` caller, and from a test that hands over a bare
 * object literal. `TurnRequestError` — the refusal a chat turn produces, which
 * cannot ride axios because the body is read frame by frame — presents this
 * same `response` shape for exactly this reason, so one classifier reads both
 * carriers and no screen unwraps a transport.
 */
interface AxiosShape {
  code?: string;
  message?: string;
  response?: {
    status?: number;
    data?: {
      message?: string;
      error?: string;
      error_description?: string;
      code?: string;
      details?: QuotaDetails;
    };
  };
}

/**
 * OAuth's name for a rejected credential. The server returns it with a 400,
 * not a 401, so status alone would file it as a validation error and the login
 * form would tell the athlete to check their formatting.
 */
const INVALID_GRANT = 'invalid_grant';

/** The HTTP status of a failed request, when the error carries one. */
export function apiErrorStatus(err: unknown): number | undefined {
  return ((err ?? {}) as AxiosShape).response?.status;
}

/**
 * Classify a thrown API error.
 *
 * `online` is threaded in rather than read from `navigator` here so the
 * function stays pure and testable.
 *
 * Classification is by status code and transport state. The previous login
 * path matched on server prose (`errorMsg.includes('Invalid')`), which broke
 * the moment the server localised its own errors: a French backend saying
 * "Identifiants invalides" contains no "Invalid", so a wrong password fell
 * through to the generic failure.
 */
export function classifyApiError(
  err: unknown,
  opts: { online?: boolean } = {},
): ClassifiedApiError {
  const e = (err ?? {}) as AxiosShape;
  const data = e.response?.data;
  const detail = data?.message || data?.error_description || data?.error || undefined;
  const status = e.response?.status;

  // No response at all: the request never reached a server. Keyed off the
  // presence of `response`, not of `status` — a rejection that carries a body
  // but no status code did reach a server, and reading it as a dead network
  // would tell an athlete with a rejected password to check their signal.
  if (e.response === undefined) {
    if (opts.online === false) {
      return { kind: 'offline' };
    }
    if (e.code === 'ECONNABORTED' || e.code === 'ETIMEDOUT') {
      return { kind: 'timeout' };
    }
    return { kind: 'network' };
  }

  if (status === undefined) {
    return { kind: 'unknown', detail };
  }

  if (data?.error === INVALID_GRANT) {
    return { kind: 'credentials', detail, status };
  }
  if (status === 401) {
    return { kind: 'unauthorized', detail, status };
  }
  if (status === 403) {
    return { kind: 'forbidden', detail, status };
  }
  if (status === 404) {
    return { kind: 'notFound', detail, status };
  }
  if (status === 408) {
    return { kind: 'timeout', detail, status };
  }
  // Before the status ladder, because the server's own name for the condition
  // is more specific than a status inferred from it. `QuotaExceeded` maps to
  // 429 today, so this reads as belt and braces — but tested below the 400 arm
  // it would be unreachable the moment that mapping moved, which is exactly
  // when a caller would need it.
  if (status === 429 || data?.code === 'QuotaExceeded') {
    return { kind: 'quota', detail, status, quota: data?.details };
  }
  if (status === 422 || status === 400) {
    return { kind: 'validation', detail, status };
  }
  if (status >= 500) {
    return { kind: 'server', detail, status };
  }
  return { kind: 'unknown', detail, status };
}

/**
 * The machine reason a refusal names in its `details.reason`, when it names one.
 *
 * Some routes refuse for several reasons under one status — a 409 is both
 * "already linked" and "you connect it yourself" — and send which one in
 * `details.reason`, since the message is English for an API caller. A screen
 * that words each reason itself reads it here instead of unwrapping axios.
 */
export function refusalReason(err: unknown): string | undefined {
  const reason = (err as AxiosShape | null | undefined)?.response?.data?.details?.reason;
  return typeof reason === 'string' ? reason : undefined;
}

/**
 * The action a refusal names in its `details.action`, when it names one: what
 * the server tells the client to do instead (re-read and accept the legal
 * versions, open the billing portal). Read here, beside {@link refusalReason},
 * instead of unwrapping axios in each screen.
 */
export function refusalAction(err: unknown): string | undefined {
  const action = (err as AxiosShape | null | undefined)?.response?.data?.details?.action;
  return typeof action === 'string' ? action : undefined;
}

/** Statuses a hop in front of the API answers when it gave up waiting. */
const GATEWAY_GAVE_UP = new Set([502, 504]);

/**
 * Whether a sign-in step that waits on the athlete's phone lost its answer
 * rather than failed: the request never got one (a phone drops it when the
 * athlete leaves the tab to approve the prompt), a hop in front of the API
 * gave up waiting, or the server said another step still runs on the sign-in
 * (`stepInProgress`, its `details.reason`). The step may still be running, or
 * have ended, on the server; the window looks again to find out.
 */
export function signInAnswerLost(err: unknown, stepInProgress: string): boolean {
  if (refusalReason(err) === stepInProgress) return true;
  const status = apiErrorStatus(err);
  if (status !== undefined) return GATEWAY_GAVE_UP.has(status);
  const kind = classifyApiError(err).kind;
  return kind === 'network' || kind === 'timeout' || kind === 'offline';
}

/**
 * The `details.reason` of a signup code the server will not take
 * (`pierre_services::signup_codes::INVALID_SIGNUP_CODE_REASON`, carnet#1128).
 * One reason for unknown, revoked, expired and used up alike.
 */
export const INVALID_SIGNUP_CODE_REASON = 'invalid_signup_code';

/**
 * The `details.reason` of a sign-up refused for want of a passed bot check
 * (`HUMAN_CHECK_REASON` in `pierre_routes_auth::signup_guards`).
 */
export const HUMAN_CHECK_REASON = 'human_check_required';

/** Whether a refusal asks for the bot check the create-account form carries. */
export function isHumanCheckRequired(err: unknown): boolean {
  return refusalReason(err) === HUMAN_CHECK_REASON;
}

/** Whether a refusal says the signup code itself was not valid. */
export function isInvalidSignupCode(err: unknown): boolean {
  return refusalReason(err) === INVALID_SIGNUP_CODE_REASON;
}

/**
 * The `details.reason` of a coach invite link held by an account that may not
 * coach its group (`pierre_services::group_invite_hold::COACH_INVITE_NOT_FOR_ACCOUNT_REASON`,
 * carnet#1650). The link never works for that account, so nothing is retried.
 */
export const COACH_INVITE_NOT_FOR_ACCOUNT_REASON = 'coach_invite_not_for_account';

/** Whether a refusal says a coach invite link is not for the signed-in account. */
export function isCoachInviteNotForAccount(err: unknown): boolean {
  return refusalReason(err) === COACH_INVITE_NOT_FOR_ACCOUNT_REASON;
}

/**
 * Why the server refused the account rather than the credential: its state
 * (`AccountPending`, `AccountSuspended`), or `'legal'` for an account with no
 * acceptance of the Terms and Privacy Policy in force
 * (`LegalAcceptanceRequired`). `'legal'` is no user status: it is answered by
 * the accept screen, never written into `user_status`.
 */
export type AccountRefusal = Exclude<UserStatus, 'active'> | 'legal';

/**
 * The account refusal a 403 names, when the server refused the account
 * rather than the credential. The session is good and stays; the screen shows
 * the account's state, or the accept screen, instead of signing the athlete
 * out.
 */
export function accountStatusRefusal(err: unknown): AccountRefusal | null {
  const response = (err as AxiosShape | null | undefined)?.response;
  if (response?.status !== 403) return null;
  if (response.data?.code === 'AccountPending') return 'pending';
  if (response.data?.code === 'AccountSuspended') return 'suspended';
  if (response.data?.code === LEGAL_ACCEPTANCE_REQUIRED_CODE) return 'legal';
  return null;
}

/**
 * The provider a refusal is about, from `details.provider` — a delegated-link
 * refusal names the coaching platform it concerns, which the sentence names.
 */
export function refusalProvider(err: unknown): string | undefined {
  const provider = (err as AxiosShape | null | undefined)?.response?.data?.details?.provider;
  return typeof provider === 'string' ? provider : undefined;
}

/**
 * The step a coach editor refusal names, from `details.step` (1-based) and
 * `details.target` — a hand-written step whose target the calendar cannot
 * read. `undefined` when the refusal names none.
 */
export function refusalStep(err: unknown): { step: number; target: string } | undefined {
  const details = (err as AxiosShape | null | undefined)?.response?.data?.details;
  const step = details?.step;
  const target = details?.target;
  return typeof step === 'number' && typeof target === 'string' ? { step, target } : undefined;
}

/**
 * The machine code a refusal carries in its body's `code`, when it carries one
 * — the server's `ErrorCode` name (`QuotaExceeded`, `ProviderAuthRequired`).
 */
export function refusalCode(err: unknown): string | undefined {
  const code = (err as AxiosShape | null | undefined)?.response?.data?.code;
  return typeof code === 'string' ? code : undefined;
}

/**
 * The `code` of a refusal because a connected provider's session has expired
 * or was revoked (`ErrorCode::ProviderAuthRequired`, a 403). Its
 * `details.provider` is the backend's id — `sciotte_garmin`, `strava` — which
 * the athlete must never read; {@link describeProviderAuthRefusal} names the
 * service instead.
 */
export const PROVIDER_AUTH_REQUIRED_CODE = 'ProviderAuthRequired';

/** Whether a refusal says a connected provider needs reconnecting. */
export function isProviderAuthRefusal(err: unknown): boolean {
  return refusalCode(err) === PROVIDER_AUTH_REQUIRED_CODE;
}

/**
 * The service a provider-auth refusal is about, as the athlete knows it, or
 * `null` when the refusal names no provider this client can brand.
 *
 * A session-read backend's id (`sciotte_garmin`) is first resolved to the service
 * it signs in to (`garmin`); a plain provider id is branded as it is.
 */
function providerAuthBrand(err: unknown): string | null {
  const provider = refusalProvider(err);
  if (provider === undefined) {
    return null;
  }
  return providerBrand(sciotteTargetForBackend(provider) ?? provider);
}

/**
 * The key that makes repeated provider-auth refusals one notice, or
 * `undefined` when the error is not one.
 *
 * One expired session fails every parallel read of that provider at once — a
 * dashboard drawing five Garmin routes gets five identical 403s — so the key
 * is the code plus the service, not the request: the same refusal from N
 * reads collapses, while a second provider keeps its own notice.
 */
export function providerAuthRefusalKey(err: unknown): string | undefined {
  if (!isProviderAuthRefusal(err)) {
    return undefined;
  }
  const brand = providerAuthBrand(err);
  return `${PROVIDER_AUTH_REQUIRED_CODE}:${brand ?? ''}`;
}

/**
 * The translated sentence for a refusal because a connected provider needs
 * reconnecting, or `undefined` when the error is not one.
 *
 * Read before the server's own detail: that detail is an English sentence
 * written for an API caller, and its provider is a backend id. The sentence
 * names the service by its brand, and says only "a connected app" when the
 * refusal names none this client knows.
 */
export function describeProviderAuthRefusal(err: unknown, t: ApiErrorTranslate): string | undefined {
  if (!isProviderAuthRefusal(err)) {
    return undefined;
  }
  const brand = providerAuthBrand(err);
  return brand === null
    ? t('errors.providerReconnectUnnamed')
    : t('errors.providerReconnect', { provider: brand });
}

/**
 * The i18n key each kind reads as by default.
 *
 * A screen that needs different wording maps the kind itself — the login form
 * reads `unauthorized` as a bad password rather than an expired session — but
 * everything else gets a translated sentence without restating the table.
 */
export const API_ERROR_KEYS: Record<ApiErrorKind, string> = {
  offline: 'errors.offline',
  network: 'errors.network',
  timeout: 'errors.timeout',
  credentials: 'auth.invalidCredentials',
  unauthorized: 'errors.unauthorized',
  forbidden: 'errors.forbidden',
  notFound: 'errors.notFound',
  validation: 'errors.validation',
  quota: 'errors.usageQuotaReached',
  server: 'errors.serverError',
  unknown: 'errors.unknown',
};

/**
 * The sentence for the specific limit the caller hit.
 *
 * Which limit it was is the only actionable part — "delete a conversation" and
 * "resets tomorrow" are different instructions — so the generic quota key is
 * the fallback, not the answer.
 */
function quotaKey(quota: QuotaDetails): string {
  switch (quota.limit_type) {
    // Its sentence names the day the replies come back, so without a day
    // it reads as the generic limit rather than "back on Invalid Date".
    case MONTHLY_REPLIES_LIMIT_TYPE:
      return resetInstant(quota.resets_at) === null
        ? API_ERROR_KEYS.quota
        : 'errors.monthlyReplyLimitReached';
    case 'max_active_conversations':
      return quota.reason === ARCHIVED_CONVERSATION_REASON
        ? 'errors.archivedConversationLimitReached'
        : 'errors.conversationLimitReached';
    case 'daily_messages':
      return 'errors.dailyMessageLimitReached';
    case 'daily_tokens':
      return 'errors.dailyTokenLimitReached';
    case 'weekly_messages':
      return 'errors.weeklyMessageLimitReached';
    default:
      return API_ERROR_KEYS.quota;
  }
}

/**
 * `resetsAt` when it is an instant a date can be read from, else `null` —
 * `AppError::quota_exceeded` accepts an empty instant, and a refusal may name
 * none at all.
 */
export function resetInstant(resetsAt: unknown): string | null {
  if (typeof resetsAt !== 'string' || resetsAt === '') return null;
  return Number.isNaN(Date.parse(resetsAt)) ? null : resetsAt;
}

/**
 * The sentence for the limit `quota` names, translated with its own numbers:
 * the counts every quota sentence takes, and the day the monthly replies come
 * back, in the reader's `language` and own timezone — the day the server's
 * own reply names. Without a `language` the device's locale spells the day.
 *
 * The one wording of a quota refusal: an HTTP refusal and a chat turn's
 * `failed` frame both reach it, so the two carriers never word one limit
 * differently.
 */
export function describeQuota(quota: QuotaDetails, t: ApiErrorTranslate, language?: string): string {
  const params: Record<string, string | number> = {
    current: quota.current ?? 0,
    limit: quota.limit ?? 0,
  };
  const resetsAt = resetInstant(quota.resets_at);
  if (quota.limit_type === MONTHLY_REPLIES_LIMIT_TYPE && resetsAt !== null) {
    params.date = formatDate(resetsAt, language ?? new Intl.DateTimeFormat().resolvedOptions().locale);
  }
  return t(quotaKey(quota), params);
}

/**
 * Whether the server's own message is safe to show instead of the generic one.
 *
 * Only for the kinds where the server is describing something the athlete did
 * — a validation complaint is worth reading, a 500's internals are not.
 */
export function prefersServerDetail(kind: ApiErrorKind): boolean {
  return (
    kind === 'validation' ||
    kind === 'forbidden' ||
    kind === 'notFound' ||
    // An uncategorised status that still carried a sentence: the server is
    // explaining something we have no better words for. A 5xx is deliberately
    // NOT here — that is where stack traces and internals leak from.
    kind === 'unknown'
  );
}

/**
 * A translated sentence for a failed call, in one line.
 *
 * `fallbackKey` is what the screen wants said when the failure is specific to
 * it and none of the transport kinds apply — "could not link Intervals.icu"
 * rather than a bare "something went wrong".
 *
 * Transport kinds always win over the server's detail: a device with no radio
 * has to read as offline no matter what the last cached response said. This
 * replaces two byte-identical `extractErrorMessage` helpers that both ended in
 * `` `${prefix}: ${err}` ``, printing "AxiosError: Network Error" to athletes.
 */
export function describeApiError(
  err: unknown,
  opts: { online?: boolean; t: ApiErrorTranslate; fallbackKey: string; language?: string },
): string {
  const { kind, detail } = classifyApiError(err, { online: opts.online });
  if (kind === 'offline' || kind === 'network' || kind === 'timeout' || kind === 'server') {
    return opts.t(API_ERROR_KEYS[kind]);
  }
  const quotaSentence = describeQuotaRefusal(err, opts.t, opts.language);
  if (quotaSentence !== undefined) {
    return quotaSentence;
  }
  const reconnectSentence = describeProviderAuthRefusal(err, opts.t);
  if (reconnectSentence !== undefined) {
    return reconnectSentence;
  }
  if (detail && prefersServerDetail(kind)) {
    return detail;
  }
  return opts.t(opts.fallbackKey);
}

/**
 * The translated sentence for a refusal that names the limit it hit, or
 * `undefined` when the error is not one.
 *
 * A limit the server counted is described from its own numbers, translated —
 * never from its prose, which is the one place the counts are not localised.
 * A chat turn's failure note reads this before falling back to the error's own
 * message, so a turn refused at a cap speaks the athlete's language on both
 * clients rather than printing the server's English.
 */
export function describeQuotaRefusal(
  err: unknown,
  t: ApiErrorTranslate,
  language?: string,
): string | undefined {
  const { quota } = classifyApiError(err);
  if (quota?.limit_type === undefined) {
    return undefined;
  }
  return describeQuota(quota, t, language);
}

/**
 * Why a hosted sign-in did not end in a session (carnet#787).
 *
 * `callback`: the sign-in came back without a code — the `error` the
 * authorization server put on the redirect, or the client's own refusal of
 * the callback (`state_mismatch` when the `state` is not the one this device
 * sent, `invalid_request` when no code came back or no sign-in was pending).
 * `exchange`: the code came back but redeeming it failed.
 */
export type SignInFailure =
  | { kind: 'callback'; error: string }
  | { kind: 'exchange'; err: unknown };

/**
 * Turn a failed hosted sign-in into a sentence the athlete can act on.
 *
 * The password is typed on the server's page now, so a wrong one never
 * reaches the app: the page answers it itself. What does reach the app is a
 * refused sign-in or a code that would not redeem, and neither means "check
 * what you typed" — so a rejected grant reads as a sign-in that failed,
 * never as bad credentials.
 *
 * `access_denied` is the one refusal a signed-in athlete can be given for a
 * first-party sign-in: a pending account is let in (it lands on the approval
 * screen), so the refusal is the suspended account's, and it says so. The
 * server's `error_description` is English prose and is never shown.
 */
export function describeSignInFailure(
  failure: SignInFailure,
  opts: { online?: boolean; t: ApiErrorTranslate },
): string {
  if (failure.kind === 'callback') {
    switch (failure.error) {
      case 'access_denied':
        return opts.t('shell.accountSuspendedBody');
      case 'server_error':
      case 'temporarily_unavailable':
        return opts.t('errors.serverError');
      default:
        return opts.t('auth.loginFailed');
    }
  }
  const { kind } = classifyApiError(failure.err, { online: opts.online });
  if (kind === 'offline') {
    return opts.t('errors.offline');
  }
  if (kind === 'network' || kind === 'timeout') {
    return opts.t('errors.network');
  }
  // A 429 on the code exchange is the request limiter, not a password
  // attempt: "try again a bit later" is the instruction that fits it.
  if (kind === 'server' || kind === 'quota') {
    return opts.t('errors.serverError');
  }
  return opts.t('auth.loginFailed');
}

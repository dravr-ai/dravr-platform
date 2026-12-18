// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Proves a failed call is named by transport and status, never by the server's prose
// ABOUTME: The offline case is the one that used to read back to athletes as a wrong password

import { describe, it, expect } from 'vitest';
import { formatDate } from '@pierre/chat-utils';
import i18next from 'i18next';
import en from '../../i18n/src/locales/en/translation.json';
import {
  isInvalidSignupCode,
  isCoachInviteNotForAccount,
  apiErrorStatus,
  classifyApiError,
  describeApiError,
  describeQuotaRefusal,
  describeSignInFailure,
  refusalReason,
  refusalAction,
  signInAnswerLost,
  accountStatusRefusal,
  refusalCode,
  isProviderAuthRefusal,
  providerAuthRefusalKey,
  describeProviderAuthRefusal,
  API_ERROR_KEYS,
} from '../src/apiError';

/** An axios-shaped rejection that reached a server. */
const responded = (status: number, data?: Record<string, unknown>) => ({
  response: { status, data },
});

describe('classifyApiError', () => {
  it('names a dead radio "offline", not a rejected credential', () => {
    // The exact shape a fetch failure has: no response at all.
    const err = new Error('Network Error');
    expect(classifyApiError(err, { online: false })).toEqual({ kind: 'offline' });
  });

  it('separates a dead radio from a reachable-but-failing network', () => {
    const err = new Error('Network Error');
    expect(classifyApiError(err, { online: true }).kind).toBe('network');
    expect(classifyApiError(err, { online: false }).kind).toBe('offline');
  });

  it('reads an aborted connection as a timeout', () => {
    expect(classifyApiError({ code: 'ECONNABORTED' }, { online: true }).kind).toBe('timeout');
    expect(classifyApiError({ code: 'ETIMEDOUT' }, { online: true }).kind).toBe('timeout');
  });

  it('files OAuth invalid_grant as a credential problem despite its 400', () => {
    const c = classifyApiError(responded(400, { error: 'invalid_grant' }), { online: true });
    expect(c.kind).toBe('credentials');
    expect(c.status).toBe(400);
  });

  it('maps status codes to kinds', () => {
    const cases: Array<[number, string]> = [
      [401, 'unauthorized'],
      [403, 'forbidden'],
      [404, 'notFound'],
      [408, 'timeout'],
      [422, 'validation'],
      [400, 'validation'],
      [500, 'server'],
      [503, 'server'],
    ];
    for (const [status, kind] of cases) {
      expect(classifyApiError(responded(status), { online: true }).kind).toBe(kind);
    }
  });

  it('classifies a LOCALISED server error correctly', () => {
    // The regression this replaced: the login form matched
    // `errorMsg.includes('Invalid')`, so a French backend answering
    // "Identifiants invalides" contained no "Invalid" and a wrong password
    // fell through to the generic failure. Status is language-independent.
    const fr = classifyApiError(responded(401, { error: 'Identifiants invalides' }), {
      online: true,
    });
    expect(fr.kind).toBe('unauthorized');
    const de = classifyApiError(responded(401, { error: 'Ungültige Anmeldedaten' }), {
      online: true,
    });
    expect(de.kind).toBe('unauthorized');
  });

  it('surfaces the server detail it was given', () => {
    expect(
      classifyApiError(responded(422, { message: 'Password too short' }), { online: true }).detail,
    ).toBe('Password too short');
    // error_description is the OAuth spelling and must not be lost.
    expect(
      classifyApiError(responded(400, { error_description: 'code expired' }), { online: true })
        .detail,
    ).toBe('code expired');
  });

  it('reports no status when the request never landed', () => {
    expect(classifyApiError(new Error('boom'), { online: true }).status).toBeUndefined();
  });

  it('survives a non-object rejection', () => {
    expect(classifyApiError(undefined, { online: true }).kind).toBe('network');
    expect(classifyApiError(null, { online: false }).kind).toBe('offline');
  });

  it('reads a usage limit off the status or off the code', () => {
    // The conversation cap answers with the code on some paths, so a caller
    // that read only the status let a coach click fail silently.
    expect(classifyApiError(responded(429), { online: true }).kind).toBe('quota');
    expect(classifyApiError(responded(400, { code: 'QuotaExceeded' }), { online: true }).kind).toBe(
      'quota',
    );
  });

  it('carries the counted limit through, since which limit it was is the actionable part', () => {
    const c = classifyApiError(
      responded(429, {
        details: { limit_type: 'daily_messages', current: 50, limit: 50 },
      }),
      { online: true },
    );
    expect(c.quota).toEqual({ limit_type: 'daily_messages', current: 50, limit: 50 });
  });

  it('hands a monthly replies refusal\'s pool and extra replies on untouched, for the screen that words them', () => {
    const details = {
      limit_type: 'monthly_replies',
      current: 400,
      limit: 400,
      resets_at: '2027-01-14T00:00:00Z',
      coach_pool: true,
      extra_replies: { state: 'live', cap: 50, used: 50, resets_at: '2027-01-14T00:00:00Z' },
    };
    expect(classifyApiError(responded(429, { code: 'QuotaExceeded', details }), { online: true }).quota).toEqual(
      details,
    );
  });

  it('leaves quota unset on every other kind', () => {
    expect(classifyApiError(responded(403), { online: true }).quota).toBeUndefined();
    expect(classifyApiError(responded(500), { online: true }).quota).toBeUndefined();
  });

  it('classifies a refused chat turn identically to a refused axios call', () => {
    // A turn cannot ride axios — its body is read frame by frame — so
    // TurnRequestError wears the same `response` shape rather than making
    // every screen unwrap a second carrier. Same facts in, same kind out.
    class TurnShaped extends Error {
      constructor(
        private readonly status: number,
        private readonly body: unknown,
      ) {
        super('refused');
      }
      get response() {
        return { status: this.status, data: this.body };
      }
    }
    const turn = new TurnShaped(403, { code: 'PermissionDenied', message: 'Not the owner' });
    const axiosLike = responded(403, { code: 'PermissionDenied', message: 'Not the owner' });
    expect(classifyApiError(turn, { online: true })).toEqual(
      classifyApiError(axiosLike, { online: true }),
    );
    expect(classifyApiError(turn, { online: true }).kind).toBe('forbidden');
  });
});

describe('describeApiError', () => {
  // Echoes the key so the assertion names which sentence was chosen.
  const t = (key: string) => key;

  it('says offline even when the error carries a server detail', () => {
    const err = { response: { status: 500, data: { error: 'upstream exploded' } } };
    expect(describeApiError(err, { online: false, t, fallbackKey: 'x.y' })).toBe(
      API_ERROR_KEYS.server,
    );
    // With no response at all and no radio, the transport kind wins outright.
    expect(
      describeApiError(new Error('Network Error'), { online: false, t, fallbackKey: 'x.y' }),
    ).toBe(API_ERROR_KEYS.offline);
  });

  it('shows the server detail only for kinds where it describes the user', () => {
    expect(
      describeApiError(responded(422, { message: 'Key must be 32 chars' }), {
        online: true,
        t,
        fallbackKey: 'x.y',
      }),
    ).toBe('Key must be 32 chars');
    // A 500's internals are never shown.
    expect(
      describeApiError(responded(500, { message: 'NullPointerException at Foo.java:41' }), {
        online: true,
        t,
        fallbackKey: 'x.y',
      }),
    ).toBe(API_ERROR_KEYS.server);
  });

  it('falls back to the caller key when nothing else fits', () => {
    expect(
      describeApiError(responded(401), { online: true, t, fallbackKey: 'shell.intervalsLinkFailed' }),
    ).toBe('shell.intervalsLinkFailed');
  });

  it('names the specific limit that was hit, with its numbers', () => {
    // Interpolation is echoed so the assertion shows both the key chosen and
    // the counts handed to it.
    const withParams = (key: string, params?: Record<string, string | number>) =>
      params ? `${key}(${params.current}/${params.limit})` : key;
    const cases: Array<[string, string]> = [
      ['max_active_conversations', 'errors.conversationLimitReached'],
      ['daily_messages', 'errors.dailyMessageLimitReached'],
      ['daily_tokens', 'errors.dailyTokenLimitReached'],
      ['weekly_messages', 'errors.weeklyMessageLimitReached'],
    ];
    for (const [limitType, key] of cases) {
      expect(
        describeApiError(responded(429, { details: { limit_type: limitType, current: 3, limit: 5 } }), {
          online: true,
          t: withParams,
          fallbackKey: 'x.y',
        }),
      ).toBe(`${key}(3/5)`);
    }
  });

  it('words a cap refusal for an archived thread as the archive, not as a new conversation', () => {
    const withParams = (key: string, params?: Record<string, string | number>) =>
      params ? `${key}(${params.current}/${params.limit})` : key;
    const archived = responded(429, {
      details: { limit_type: 'max_active_conversations', current: 5, limit: 5, reason: 'conversation_archived' },
    });
    expect(describeApiError(archived, { online: true, t: withParams, fallbackKey: 'x.y' })).toBe(
      'errors.archivedConversationLimitReached(5/5)',
    );
    // A chat turn's failure note reads the same sentence straight off the refusal.
    expect(describeQuotaRefusal(archived, withParams)).toBe('errors.archivedConversationLimitReached(5/5)');
  });

  it('reads no quota sentence off a refusal that names no limit', () => {
    expect(describeQuotaRefusal(responded(403), (key) => key)).toBeUndefined();
    expect(describeQuotaRefusal(new Error('socket hang up'), (key) => key)).toBeUndefined();
  });

  it('falls back to the generic quota sentence for a limit it has no wording for', () => {
    const withParams = (key: string, params?: Record<string, string | number>) =>
      params ? `${key}(${params.current}/${params.limit})` : key;
    expect(
      describeApiError(responded(429, { details: { limit_type: 'monthly_widgets', limit: 9 } }), {
        online: true,
        t: withParams,
        fallbackKey: 'x.y',
      }),
    ).toBe(`${API_ERROR_KEYS.quota}(0/9)`);
  });

  it('words the monthly replies by their limit and the day they come back, in the reader\'s language', () => {
    // Midday UTC, so the day is the 14th in every zone a test runner sits in.
    const resetsAt = '2027-01-14T12:00:00Z';
    const spent = responded(429, {
      code: 'QuotaExceeded',
      details: { limit_type: 'monthly_replies', current: 60, limit: 60, resets_at: resetsAt },
    });
    const said: Array<[string, Record<string, string | number> | undefined]> = [];
    const capture = (key: string, params?: Record<string, string | number>) => {
      said.push([key, params]);
      return key;
    };

    expect(describeQuotaRefusal(spent, capture, 'fr')).toBe('errors.monthlyReplyLimitReached');
    const [, params] = said[0];
    // A number, for the catalogue's `{{limit, number}}`; the day in French.
    expect(params?.limit).toBe(60);
    expect(params?.date).toBe(formatDate(resetsAt, 'fr'));
    expect(params?.date).toContain('janv.');
    // describeApiError reads the same sentence, with the language it was given.
    expect(describeApiError(spent, { t: capture, fallbackKey: 'x.y', language: 'fr' })).toBe(
      'errors.monthlyReplyLimitReached',
    );
    expect(said[1][1]?.date).toBe(params?.date);
  });

  it('reads the monthly replies sentence through the real English catalogue', () => {
    const english = i18next.createInstance();
    void english.init({
      lng: 'en',
      resources: { en: { translation: en } },
      initAsync: false,
      interpolation: { escapeValue: false },
    });
    const spent = responded(429, {
      code: 'QuotaExceeded',
      details: { limit_type: 'monthly_replies', current: 1200, limit: 1200, resets_at: '2027-01-14T12:00:00Z' },
    });
    expect(describeQuotaRefusal(spent, (key, params) => english.t(key, params ?? {}), 'en')).toBe(
      "You've used your 1,200 replies for this period. They come back on Jan 14, 2027.",
    );
  });

  it('reads the monthly replies as the generic limit when the refusal names no day', () => {
    const withParams = (key: string, params?: Record<string, string | number>) =>
      params ? `${key}(${params.current}/${params.limit}${params.date === undefined ? '' : ` ${params.date}`})` : key;
    // The refusal constructor accepts an empty instant, and a day that does
    // not parse must not read "back on Invalid Date".
    for (const resetsAt of [undefined, '', 'next month', 42]) {
      const spent = responded(429, {
        details: { limit_type: 'monthly_replies', current: 60, limit: 60, resets_at: resetsAt },
      });
      expect(describeQuotaRefusal(spent, withParams, 'en'), String(resetsAt)).toBe(`${API_ERROR_KEYS.quota}(60/60)`);
    }
  });

  it('spells the day in the device locale when no language is given', () => {
    const resetsAt = '2027-01-14T12:00:00Z';
    const said: Array<Record<string, string | number> | undefined> = [];
    describeQuotaRefusal(
      responded(429, { details: { limit_type: 'monthly_replies', current: 5, limit: 5, resets_at: resetsAt } }),
      (key, params) => {
        said.push(params);
        return key;
      },
    );
    expect(said[0]?.date).toBe(formatDate(resetsAt, new Intl.DateTimeFormat().resolvedOptions().locale));
  });

  it('gives a role refusal the sentence naming what was refused', () => {
    // The server stopped replacing this with one constant, so the athlete
    // reads the actual reason. A refusal that cannot say what it refused is
    // indistinguishable from a bug.
    expect(
      describeApiError(
        responded(403, {
          code: 'PermissionDenied',
          message: 'Your plan does not include group coaching',
        }),
        { online: true, t, fallbackKey: 'errors.forbidden' },
      ),
    ).toBe('Your plan does not include group coaching');
    // And when the server said nothing usable, the translated key — never the
    // axios sentence "Request failed with status code 403".
    expect(describeApiError(responded(403), { online: true, t, fallbackKey: 'errors.forbidden' })).toBe(
      'errors.forbidden',
    );
  });

  it('never returns a stringified Error', () => {
    // The two helpers this replaced ended in `${prefix}: ${err}`, which put
    // "AxiosError: Network Error" in front of athletes.
    const out = describeApiError(new Error('AxiosError: Network Error'), {
      online: true,
      t,
      fallbackKey: 'x.y',
    });
    expect(out).not.toContain('Error');
    expect(out).toBe(API_ERROR_KEYS.network);
  });
});

describe('isInvalidSignupCode', () => {
  it('reads the invalid-code reason, not the English message', () => {
    const err = responded(400, {
      message: 'anything at all',
      details: { reason: 'invalid_signup_code' },
    });
    expect(isInvalidSignupCode(err)).toBe(true);
  });

  it('is false for every other refusal', () => {
    expect(isInvalidSignupCode(responded(400, { message: "This code isn't valid." }))).toBe(false);
    expect(isInvalidSignupCode(responded(400, { details: { reason: 'own_connection' } }))).toBe(false);
    expect(isInvalidSignupCode(new Error('Network Error'))).toBe(false);
  });
});

describe('isCoachInviteNotForAccount', () => {
  it('reads the coach-link reason, not the English message', () => {
    const err = responded(403, {
      message: 'This coach link is not for your account.',
      details: { reason: 'coach_invite_not_for_account' },
    });
    expect(isCoachInviteNotForAccount(err)).toBe(true);
  });

  it('is false for every other refusal, a bare 403 included', () => {
    expect(isCoachInviteNotForAccount(responded(403, { message: 'Forbidden' }))).toBe(false);
    expect(isCoachInviteNotForAccount(responded(400, { details: { reason: 'invalid_signup_code' } }))).toBe(false);
    expect(isCoachInviteNotForAccount(new Error('Network Error'))).toBe(false);
  });
});

describe('accountStatusRefusal', () => {
  it('names the account state a 403 refused', () => {
    const refused = (code: string) => ({ response: { status: 403, data: { code } } });
    expect(accountStatusRefusal(refused('AccountPending'))).toBe('pending');
    expect(accountStatusRefusal(refused('AccountSuspended'))).toBe('suspended');
    expect(accountStatusRefusal(refused('LegalAcceptanceRequired'))).toBe('legal');
  });

  it('is null for any other refusal, and for the code under another status', () => {
    expect(accountStatusRefusal({ response: { status: 403, data: { code: 'PermissionDenied' } } })).toBeNull();
    expect(accountStatusRefusal({ response: { status: 401, data: { code: 'AccountPending' } } })).toBeNull();
    expect(accountStatusRefusal({ response: { status: 401, data: { code: 'LegalAcceptanceRequired' } } })).toBeNull();
    expect(accountStatusRefusal(new Error('Network Error'))).toBeNull();
    expect(accountStatusRefusal(null)).toBeNull();
  });
});

describe('refusalAction', () => {
  it('reads the action a refusal names in details.action', () => {
    const err = responded(409, {
      code: 'ResourceAlreadyExists',
      message: 'Resource already exists',
      details: { action: 'open_billing_portal' },
    });
    expect(refusalAction(err)).toBe('open_billing_portal');
  });

  it('is undefined when the refusal names none, or never reached a server', () => {
    expect(refusalAction(responded(409, { details: { reason: 'own_connection' } }))).toBeUndefined();
    expect(refusalAction(responded(409, { details: { action: 7 } }))).toBeUndefined();
    expect(refusalAction(new Error('Network Error'))).toBeUndefined();
    expect(refusalAction(null)).toBeUndefined();
  });
});

describe('refusalReason', () => {
  it('reads the reason a refusal names in details.reason', () => {
    const err = responded(409, {
      code: 'ResourceAlreadyExists',
      message: 'Resource already exists',
      details: { reason: 'own_connection' },
    });
    expect(refusalReason(err)).toBe('own_connection');
  });

  it('is undefined when the refusal names none, or never reached a server', () => {
    expect(refusalReason(responded(400, { message: 'bad' }))).toBeUndefined();
    expect(refusalReason(responded(429, { details: { limit: 3 } }))).toBeUndefined();
    expect(refusalReason(responded(409, { details: { reason: 7 } }))).toBeUndefined();
    expect(refusalReason(new Error('Network Error'))).toBeUndefined();
    expect(refusalReason(null)).toBeUndefined();
  });
});

describe('describeSignInFailure', () => {
  const t = (key: string) => key;

  it('reads a refused sign-in for a suspended account as the suspension, never as bad credentials', () => {
    expect(describeSignInFailure({ kind: 'callback', error: 'access_denied' }, { t })).toBe(
      'shell.accountSuspendedBody',
    );
  });

  it('reads a callback this device did not start as a failed sign-in', () => {
    expect(describeSignInFailure({ kind: 'callback', error: 'state_mismatch' }, { t })).toBe('auth.loginFailed');
    expect(describeSignInFailure({ kind: 'callback', error: 'invalid_request' }, { t })).toBe('auth.loginFailed');
  });

  it('reads the server failing the authorization as a server error', () => {
    expect(describeSignInFailure({ kind: 'callback', error: 'server_error' }, { t })).toBe('errors.serverError');
    expect(describeSignInFailure({ kind: 'callback', error: 'temporarily_unavailable' }, { t })).toBe(
      'errors.serverError',
    );
  });

  it('never reads a code that would not redeem as a wrong password', () => {
    // The password was checked on the hosted page; an invalid_grant here is a
    // spent or expired code, which is a sign-in to start again.
    expect(
      describeSignInFailure({ kind: 'exchange', err: responded(400, { error: 'invalid_grant' }) }, { t }),
    ).toBe('auth.loginFailed');
  });

  it('keeps transport failures apart from refusals on the exchange', () => {
    const err = new Error('Network Error');
    expect(describeSignInFailure({ kind: 'exchange', err }, { online: false, t })).toBe('errors.offline');
    expect(describeSignInFailure({ kind: 'exchange', err }, { online: true, t })).toBe('errors.network');
    expect(describeSignInFailure({ kind: 'exchange', err: responded(503) }, { t })).toBe('errors.serverError');
    expect(describeSignInFailure({ kind: 'exchange', err: responded(429) }, { t })).toBe('errors.serverError');
  });
});

describe('apiErrorStatus', () => {
  it('reads the status a failed request carries', () => {
    expect(apiErrorStatus({ response: { status: 429 } })).toBe(429);
  });

  it('is undefined when the request never got a response', () => {
    expect(apiErrorStatus({ code: 'ETIMEDOUT' })).toBeUndefined();
    expect(apiErrorStatus(new Error('offline'))).toBeUndefined();
    expect(apiErrorStatus(null)).toBeUndefined();
  });
});

describe('provider-auth refusals', () => {
  /** Names the key and the provider it was given, so the assertion reads which sentence was chosen. */
  const t = (key: string, params?: Record<string, string | number>) =>
    params?.provider !== undefined ? `${key}(${params.provider})` : key;
  const ENGLISH = 'A connected fitness provider needs to be (re)authenticated';
  const expired = (provider?: unknown) =>
    responded(403, {
      code: 'ProviderAuthRequired',
      message: ENGLISH,
      ...(provider === undefined ? {} : { details: { provider } }),
    });

  it('reads the refusal by its code, never by its English message', () => {
    expect(refusalCode(expired('strava'))).toBe('ProviderAuthRequired');
    expect(isProviderAuthRefusal(expired('strava'))).toBe(true);
    // The same sentence under another code is not one.
    expect(isProviderAuthRefusal(responded(403, { code: 'PermissionDenied', message: ENGLISH }))).toBe(false);
    expect(isProviderAuthRefusal(new Error('Network Error'))).toBe(false);
    expect(refusalCode(responded(403, { code: 7 }))).toBeUndefined();
  });

  it('names a session-read backend by the service it signs in to, and a plain id by its brand', () => {
    expect(describeProviderAuthRefusal(expired('sciotte_garmin'), t)).toBe('errors.providerReconnect(Garmin)');
    expect(describeProviderAuthRefusal(expired('garmin'), t)).toBe('errors.providerReconnect(Garmin)');
    expect(describeProviderAuthRefusal(expired('strava'), t)).toBe('errors.providerReconnect(Strava)');
  });

  it('says "a connected app" when the refusal names no provider this client can brand', () => {
    expect(describeProviderAuthRefusal(expired(), t)).toBe('errors.providerReconnectUnnamed');
    expect(describeProviderAuthRefusal(expired('sciotte_unheard_of'), t)).toBe('errors.providerReconnectUnnamed');
    expect(describeProviderAuthRefusal(expired(42), t)).toBe('errors.providerReconnectUnnamed');
  });

  it('is what describeApiError says, in place of the server sentence a 403 otherwise reads as', () => {
    expect(describeApiError(expired('sciotte_garmin'), { online: true, t, fallbackKey: 'errors.forbidden' })).toBe(
      'errors.providerReconnect(Garmin)',
    );
    expect(describeProviderAuthRefusal(responded(403, { message: 'nope' }), t)).toBeUndefined();
  });

  it('keys the same expired session the same way across requests, and a second provider apart', () => {
    // A backend id and the service it signs in to are one session as the athlete sees it.
    expect(providerAuthRefusalKey(expired('sciotte_garmin'))).toBe(providerAuthRefusalKey(expired('garmin')));
    expect(providerAuthRefusalKey(expired('strava'))).not.toBe(providerAuthRefusalKey(expired('garmin')));
    expect(providerAuthRefusalKey(responded(403, { code: 'PermissionDenied' }))).toBeUndefined();
  });
});

describe('a sign-in step that lost its answer', () => {
  const RUNNING = 'sign_in_step_in_progress';
  const refusal = (status: number, reason?: string) => ({
    response: { status, data: reason ? { details: { reason } } : {} },
  });

  it('is a request that got no answer at all', () => {
    expect(signInAnswerLost(new Error('Network Error'), RUNNING)).toBe(true);
    expect(signInAnswerLost({ code: 'ECONNABORTED' }, RUNNING)).toBe(true);
  });

  it('is the server saying another step still runs on the sign-in', () => {
    expect(signInAnswerLost(refusal(409, RUNNING), RUNNING)).toBe(true);
  });

  it('is a hop in front of the API that gave up waiting', () => {
    expect(signInAnswerLost(refusal(502), RUNNING)).toBe(true);
    expect(signInAnswerLost(refusal(504), RUNNING)).toBe(true);
  });

  it('is never a refusal the server gave', () => {
    expect(signInAnswerLost(refusal(400, 'login_flow_expired'), RUNNING)).toBe(false);
    expect(signInAnswerLost(refusal(409, 'login_cancelled'), RUNNING)).toBe(false);
    expect(signInAnswerLost(refusal(503), RUNNING)).toBe(false);
    expect(signInAnswerLost(refusal(500), RUNNING)).toBe(false);
  });
});

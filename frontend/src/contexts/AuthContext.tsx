// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useState, useEffect, useCallback, useRef } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { accountStatusRefusal, classifyApiError, type SignInFailure } from '@pierre/ui-logic';
import {
  LEGAL_ACCEPTANCE_REQUIRED_EVENT,
  readSignInCallback,
  type CompleteSignIn,
  type LegalAcceptanceRequiredDetail,
} from '@pierre/api-client';
import { hasAdminRole } from '@pierre/shared-types';
import type { LoginResponse, ViewMode } from '@pierre/shared-types';
import { authApi, adminApi, pierreApi, userApi } from '../services/api';
import { AuthContext } from './auth';
import type { User, ImpersonationState } from './auth';
import { consumeDeepLink, endSessionRoute, peekDeepLink, restoreDeepLink } from '../utils/sessionRoute';
import {
  isSignInCallbackPath,
  signInRedirectUri,
  storePendingSignIn,
  takePendingSignIn,
  webPkceCrypto,
} from '../utils/signIn';
import { clearSignupAttribution, readSignupAttribution } from '../utils/signupAttribution';
import { legalStatusFromRefusal } from '../utils/legalAcceptance';
import { forgetLanguageChoice, i18n } from '@pierre/i18n';

const STORAGE_KEYS = {
  USER: 'pierre_user',
  IMPERSONATION: 'pierre_impersonation',
  VIEW_MODE: 'pierre_view_mode',
} as const;

/** The mode an admin chose, with the account that chose it. */
interface ViewModeChoice {
  userId: string;
  mode: ViewMode;
}

/**
 * The account a mode is kept for. The session sends both ids; an older
 * cached user may carry only `user_id`.
 */
function viewModeOwner(user: User): string | null {
  return user.id || user.user_id || null;
}

/** The choice this browser kept, if it is well formed. */
function readViewModeChoice(): ViewModeChoice | null {
  try {
    const raw = localStorage.getItem(STORAGE_KEYS.VIEW_MODE);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (
      typeof parsed === 'object' &&
      parsed !== null &&
      typeof (parsed as ViewModeChoice).userId === 'string' &&
      ((parsed as ViewModeChoice).mode === 'admin' || (parsed as ViewModeChoice).mode === 'athlete')
    ) {
      return parsed as ViewModeChoice;
    }
  } catch {
    // An unreadable entry is no choice: the admin is asked again.
  }
  return null;
}

const defaultImpersonationState: ImpersonationState = {
  isImpersonating: false,
  targetUser: null,
  sessionId: null,
  originalUser: null,
};

/** What every sign-in hands the session: its CSRF token, its JWT when it carries one, and the user. */
interface SessionGrant {
  csrfToken: string;
  accessToken: string | undefined;
  user: User;
}

/**
 * Read the browser's IANA timezone via `Intl.DateTimeFormat` and PUT it
 * to the server so the chat prompt can resolve `{{CURRENT_DATE}}`
 * locally. Best-effort: failures are logged to the console but never
 * surfaced as errors, since the date anchor's UTC fallback keeps chat
 * working when the timezone capture path is unavailable.
 *
 * Only runs for active users. Pending/suspended accounts are gated out of
 * feature endpoints by the account-status policy, so PUT /users/me/timezone
 * returns 401 for them — which the api-client's global 401 interceptor turns
 * into a forced logout, bouncing the user off the "pending approval" screen
 * straight back to login. Timezone only matters for chat (active users), so
 * skip it for everyone else.
 */
async function captureUserTimezone(userStatus: string | undefined): Promise<void> {
  if (userStatus !== 'active') {
    return;
  }
  try {
    const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (tz) {
      await userApi.setTimezone(tz);
    }
  } catch (err) {
    // Non-fatal: log and continue. The next login attempt will retry.
    // eslint-disable-next-line no-console
    console.warn('Failed to persist user timezone:', err);
  }
}

/** How the hosted sign-in's return leg ended. */
type SignInOutcome =
  | { ok: true; response: LoginResponse; deepLink: string | null }
  | { ok: false; failure: SignInFailure; deepLink: string | null };

/**
 * Read the return leg of the hosted sign-in and redeem its code.
 *
 * The pending sign-in is taken from sessionStorage as it is read, since its
 * verifier redeems one code. A callback with no pending sign-in in this tab,
 * or whose `state` is not the one this tab sent, was not started here and is
 * refused before anything is sent.
 */
async function redeemSignInCallback(search: string): Promise<SignInOutcome> {
  const pending = takePendingSignIn();
  const deepLink = pending?.deepLink ?? null;
  const params = new URLSearchParams(search);
  const callback = readSignInCallback(params, pending?.state ?? '');
  if (callback.kind === 'error') {
    return { ok: false, failure: { kind: 'callback', error: callback.error }, deepLink };
  }
  if (!pending) {
    return { ok: false, failure: { kind: 'callback', error: 'state_mismatch' }, deepLink };
  }
  try {
    const response = await authApi.completeSignIn({
      code: callback.code,
      codeVerifier: pending.codeVerifier,
      redirectUri: pending.redirectUri,
    });
    return { ok: true, response, deepLink };
  } catch (err: unknown) {
    return { ok: false, failure: { kind: 'exchange', err }, deepLink };
  }
}

/**
 * The return leg in flight, keyed by its query. React's StrictMode runs the
 * mount effect twice in development; the second run must share the first's
 * redemption rather than find the pending sign-in already taken.
 */
let callbackInFlight: { search: string; outcome: Promise<SignInOutcome> } | null = null;

function finishSignInCallback(search: string): Promise<SignInOutcome> {
  if (callbackInFlight?.search === search) {
    return callbackInFlight.outcome;
  }
  const outcome = redeemSignInCallback(search);
  const entry = { search, outcome };
  callbackInFlight = entry;
  void outcome.finally(() => {
    // Released on the next macrotask, not at settle: the StrictMode re-run
    // that shares this redemption may still be about to ask for it.
    setTimeout(() => {
      if (callbackInFlight === entry) callbackInFlight = null;
    }, 0);
  });
  return outcome;
}

export function AuthProvider({ children }: { children: React.ReactNode }) {
  const [user, setUser] = useState<User | null>(null);
  const [token, setToken] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState(true);
  const [impersonation, setImpersonation] = useState<ImpersonationState>(defaultImpersonationState);
  const [signInFailure, setSignInFailure] = useState<SignInFailure | null>(null);
  // Read once at load so a reload keeps the mode; establishSession() drops it,
  // so every sign-in asks again (carnet#1631).
  const [viewModeChoice, setViewModeChoice] = useState<ViewModeChoice | null>(readViewModeChoice);
  const queryClient = useQueryClient();

  // Guard against re-entrant logout calls (prevents infinite loop when
  // the logout POST itself returns 401 and fires another auth failure event)
  const isLoggingOutRef = useRef(false);

  // Set while a registration's own sign-in code is being redeemed: a refused
  // exchange there is a sign-in that failed, not a session to end.
  const isRedeemingRegistrationRef = useRef(false);

  // Every cached answer belonged to the account whose session just ended —
  // a sign-out, or a dead session found on load or by a 401. Kept, the next
  // account signed in on this tab (a Google sign-in never reloads the page)
  // would be shown them until each refetched. Cleared once the signed-out
  // screen has replaced the signed-in one, so no mounted read refetches into
  // the emptied cache; the same rule as the mobile QueryProvider.
  const hadUserRef = useRef(false);
  useEffect(() => {
    if (user) {
      hadUserRef.current = true;
      return;
    }
    if (hadUserRef.current) {
      hadUserRef.current = false;
      queryClient.clear();
    }
  }, [user, queryClient]);

  useEffect(() => {
    let cancelled = false;

    const restoreSession = () => {
      // Show cached user immediately for instant UI render
      const storedUser = localStorage.getItem(STORAGE_KEYS.USER);
      const storedImpersonation = localStorage.getItem(STORAGE_KEYS.IMPERSONATION);

      const cachedUser: User | null =
        storedUser && storedUser !== 'undefined' ? (JSON.parse(storedUser) as User) : null;
      if (cachedUser) {
        setUser(cachedUser);
      }
      if (storedImpersonation) {
        setImpersonation(JSON.parse(storedImpersonation));
      }

      // Restore session from httpOnly cookie (gets fresh JWT for WebSocket)
      if (storedUser) {
        authApi.getSession()
          .then((session) => {
            setUser(session.user);
            setToken(session.access_token);
            consumeDeepLink();
            pierreApi.adapter.authStorage.setCsrfToken(session.csrf_token);
            localStorage.setItem(STORAGE_KEYS.USER, JSON.stringify(session.user));
          })
          .catch((err: unknown) => {
            // A spent request budget (429) is not a dead session: the cookie is
            // valid and the refusal names when it lifts, so the athlete stays
            // signed in on the cached user. Signing them out would only send
            // them to a login that answers the same 429.
            if (classifyApiError(err).kind === 'quota') {
              return;
            }
            // A pending or suspended account (403) authenticated: the session
            // is good and the account is not admitted. The athlete stays signed
            // in on the cached user, now in that state, so the app shows the
            // pending or suspended screen instead of the login.
            const refusedStatus = accountStatusRefusal(err);
            // An account owing an acceptance (403) authenticated too: it stays
            // signed in on the cached user, whose status is untouched, and the
            // accept screen answers it.
            if (refusedStatus === 'legal' && cachedUser) {
              return;
            }
            if (refusedStatus !== null && refusedStatus !== 'legal' && cachedUser) {
              const held: User = { ...cachedUser, user_status: refusedStatus };
              setUser(held);
              localStorage.setItem(STORAGE_KEYS.USER, JSON.stringify(held));
              return;
            }
            // Cookie expired or invalid — clear cached user. The route the dead
            // session was on goes with it, so signing back in lands on the role
            // default rather than on wherever the tab was left.
            endSessionRoute();
            setUser(null);
            setToken(null);
            localStorage.removeItem(STORAGE_KEYS.USER);
            forgetViewMode();
          })
          .finally(() => {
            setIsLoading(false);
          });
      } else {
        setIsLoading(false);
      }
    };

    if (isSignInCallbackPath()) {
      // The hosted sign-in's return leg. The cached user is not shown: the
      // loading screen holds until the code is redeemed or refused.
      void finishSignInCallback(window.location.search).then(async (outcome) => {
        if (cancelled) return;
        // Leave /auth/callback for the route the sign-in interrupted, so a
        // reload never replays a spent code.
        restoreDeepLink(outcome.deepLink);
        if (outcome.ok) {
          const { access_token, csrf_token, user: signedIn } = outcome.response;
          await establishSession({ csrfToken: csrf_token, accessToken: access_token, user: signedIn });
          setIsLoading(false);
          return;
        }
        setSignInFailure(outcome.failure);
        // A refused return leg does not end a session this browser already
        // holds: restore it as any other page load would.
        restoreSession();
      });
    } else {
      restoreSession();
    }

    // Listen for auth failures from pierreApi's 401 interceptor
    const handleAuthFailure = () => {
      // Skip if already logging out, already on login page, or on the hosted
      // sign-in's return leg: a refused code exchange there is a sign-in that
      // failed, not a session to end, and the callback reports it itself.
      if (isLoggingOutRef.current) return;
      if (window.location.pathname.includes('/login')) return;
      if (isSignInCallbackPath()) return;
      if (isRedeemingRegistrationRef.current) return;
      logout();
    };

    window.addEventListener('pierre:auth:failure', handleAuthFailure);

    return () => {
      cancelled = true;
      window.removeEventListener('pierre:auth:failure', handleAuthFailure);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /** Drop the admin's mode: the session it was chosen for is over or replaced. */
  function forgetViewMode() {
    setViewModeChoice(null);
    localStorage.removeItem(STORAGE_KEYS.VIEW_MODE);
  }

  const chooseViewMode = useCallback(
    (mode: ViewMode) => {
      if (!user || !hasAdminRole(user)) return;
      const owner = viewModeOwner(user);
      if (!owner) return;
      const choice: ViewModeChoice = { userId: owner, mode };
      setViewModeChoice(choice);
      localStorage.setItem(STORAGE_KEYS.VIEW_MODE, JSON.stringify(choice));
    },
    [user],
  );

  // A choice counts only for the admin who made it: another account signed in
  // on this browser, or an account no longer admin, has none.
  const viewMode: ViewMode | null =
    user && hasAdminRole(user) && viewModeChoice !== null && viewModeChoice.userId === viewModeOwner(user)
      ? viewModeChoice.mode
      : null;

  /**
   * Establish a session a sign-in produced — a redeemed hosted sign-in code or
   * a Google (Firebase) sign-in alike — so every sign-in leaves the same state
   * behind and re-arms the same guards.
   */
  async function establishSession({ csrfToken, accessToken, user: userData }: SessionGrant) {
    // Re-arm the logout guard for this new session. logout() latches it and
    // never releases it, so that a burst of 401s from a dead session collapses
    // into a single logout; a successful login is what makes a future logout
    // meaningful again.
    isLoggingOutRef.current = false;
    setSignInFailure(null);
    forgetViewMode();

    // Store CSRF token via pierreApi's auth storage (writes to localStorage)
    await pierreApi.adapter.authStorage.setCsrfToken(csrfToken);

    // Keep JWT in React state only (for WebSocket auth) — httpOnly cookie handles REST
    if (accessToken) {
      setToken(accessToken);
    }

    // Store user info in state and localStorage (for instant UI render on refresh)
    setUser(userData);
    localStorage.setItem(STORAGE_KEYS.USER, JSON.stringify(userData));
    consumeDeepLink();

    // Best-effort: forward the browser's IANA timezone so the chat
    // prompt can render {{CURRENT_DATE}} in the user's local calendar
    // day (otherwise the resolver falls back to UTC and the agent
    // misreads "today"). A failure here must not break login — swallow
    // it and log to the browser console.
    void captureUserTimezone(userData.user_status);
  }

  const startSignIn = useCallback(async () => {
    setSignInFailure(null);
    const request = await authApi.beginSignIn(signInRedirectUri(), webPkceCrypto, i18n.language);
    storePendingSignIn({
      codeVerifier: request.codeVerifier,
      state: request.state,
      redirectUri: request.redirectUri,
      // The round trip returns to /auth/callback with no hash, so the link
      // the athlete followed travels beside the verifier.
      deepLink: peekDeepLink(),
    });
    window.location.assign(request.authorizeUrl);
  }, []);

  /**
   * Redeem the code a registration came back with (carnet#1147), with the
   * verifier the form kept in memory, and establish the session it grants.
   *
   * No pending sign-in is written: the code never travels through
   * `/auth/callback`, so that return leg keeps refusing a code this tab did
   * not start. Rejects when the exchange is refused; the caller falls back to
   * the sign-in screen, since the account exists either way.
   */
  const completeSignInWithCode = async ({
    code,
    codeVerifier,
    redirectUri,
  }: Pick<CompleteSignIn, 'code' | 'codeVerifier' | 'redirectUri'>) => {
    isRedeemingRegistrationRef.current = true;
    try {
      const response = await authApi.completeSignIn({ code, codeVerifier, redirectUri });
      const { access_token, csrf_token, user: signedIn } = response;
      await establishSession({ csrfToken: csrf_token, accessToken: access_token, user: signedIn });
    } finally {
      isRedeemingRegistrationRef.current = false;
    }
  };

  const clearSignInFailure = useCallback(() => setSignInFailure(null), []);

  const loginWithFirebase = async (idToken: string, turnstileToken?: string) => {
    // A Google sign-in creates the account when none exists, so it carries the
    // campaign the visitor landed with, as a register does. Spent once the
    // sign-in succeeds: the account exists either way.
    const attribution = readSignupAttribution();
    const response = await authApi.loginWithFirebase({
      idToken,
      ...(turnstileToken ? { turnstileToken } : {}),
      ...(attribution ? { attribution } : {}),
    });
    clearSignupAttribution();
    // The popup sign-in never reloads the page, so a tab that signed out and
    // back in with Google keeps this provider: it must re-arm the logout
    // guard exactly as the hosted sign-in does, or the next Sign out is
    // swallowed and the session cookie survives it.
    const { csrf_token, jwt_token, user: userData } = response;
    await establishSession({ csrfToken: csrf_token, accessToken: jwt_token, user: userData });
    return response;
  };

  const logout = useCallback(() => {
    // Prevent re-entrant calls (logout POST returning 401 would trigger this again)
    if (isLoggingOutRef.current) return;
    isLoggingOutRef.current = true;

    // If impersonating, also clear impersonation state
    if (impersonation.isImpersonating) {
      setImpersonation(defaultImpersonationState);
      localStorage.removeItem(STORAGE_KEYS.IMPERSONATION);
    }

    setUser(null);
    setToken(null);
    // A refusal reported before this session began is not news at its end.
    setSignInFailure(null);
    // The mode was this sign-in's; the next one asks again.
    forgetViewMode();
    // The dashboard route belonged to the session that just ended. Left in the
    // address bar it survived onto the login screen, and the next sign-in —
    // password or Google alike — reopened it (#chat) instead of Home.
    endSessionRoute();
    // The language picked in this browser belonged to this account; left
    // behind it would be written onto the next account signed in here.
    void forgetLanguageChoice();

    // Send logout request first (while CSRF token is still available),
    // then clear local storage. authApi.logout() also clears authStorage
    // in its finally block, so we only need to remove the user key here.
    authApi.logout()
      .catch((error) => {
        console.error('Logout API call failed:', error);
        // Continue with local cleanup even if API fails
      })
      .finally(() => {
        localStorage.removeItem(STORAGE_KEYS.USER);
        // Deliberately NOT clearing isLoggingOutRef here. Releasing it when the
        // POST settles only guards against CONCURRENT re-entry, while the 401s
        // that trigger logout arrive sequentially — each later one found the
        // flag clear and fired another full logout (5 observed against a dead
        // session). Once logout has begun, further auth failures are redundant;
        // establishSession() re-arms the flag for the next session.
      });
  }, [impersonation.isImpersonating]);

  const startImpersonation = useCallback(async (targetUserId: string, reason?: string) => {
    if (!user || !hasAdminRole(user)) {
      throw new Error('Only admins can impersonate users');
    }

    const response = await adminApi.startImpersonation(targetUserId, reason);

    // Store original user before switching
    const newImpersonationState: ImpersonationState = {
      isImpersonating: true,
      targetUser: response.target_user,
      sessionId: response.session_id,
      originalUser: user,
    };

    setImpersonation(newImpersonationState);
    localStorage.setItem(STORAGE_KEYS.IMPERSONATION, JSON.stringify(newImpersonationState));

    // Update token to impersonation token (React state only)
    setToken(response.token);
  }, [user]);

  const endImpersonation = useCallback(async () => {
    if (!impersonation.isImpersonating) {
      return;
    }

    try {
      await adminApi.endImpersonation();
    } catch (error) {
      console.error('Failed to end impersonation on server:', error);
      // Continue with local cleanup even if API fails
    }

    // Restore original user
    if (impersonation.originalUser) {
      setUser(impersonation.originalUser);
      localStorage.setItem(STORAGE_KEYS.USER, JSON.stringify(impersonation.originalUser));
    }

    // Clear impersonation state
    setImpersonation(defaultImpersonationState);
    localStorage.removeItem(STORAGE_KEYS.IMPERSONATION);

    // Re-login to get fresh tokens for the original user
    // The user will need to log in again for simplicity
    // In a more sophisticated implementation, we could store the original token
    window.location.reload();
  }, [impersonation]);

  // Patch the signed-in user from what it holds now, and keep the copy a
  // reload restores in step.
  const patchUser = useCallback((patchOf: (current: User) => Partial<User>) => {
    setUser((current) => {
      if (!current) return current;
      const next = { ...current, ...patchOf(current) };
      localStorage.setItem(STORAGE_KEYS.USER, JSON.stringify(next));
      return next;
    });
  }, []);

  const updateUser = useCallback((patch: Partial<User>) => patchUser(() => patch), [patchUser]);

  // A request refused because the account owes the Terms and Privacy
  // acceptance (403 LegalAcceptanceRequired, carnet#1081), from any screen or
  // the turn stream: the session is good and stays. Re-read it — the session
  // route is open to an owing account and carries `legal` — so the accept
  // screen comes up with the versions the server names. When that read fails
  // or carries no `legal`, the screen comes up from the refusal's own
  // `details.required`, never a blank screen behind refused requests. One
  // read at a time: a dashboard drawing several routes gets several refusals
  // at once.
  const legalReread = useRef<Promise<void> | null>(null);
  useEffect(() => {
    const handleLegalRequired = (event: Event) => {
      if (legalReread.current) return;
      const { required } = (event as CustomEvent<LegalAcceptanceRequiredDetail | null>).detail ?? {
        required: null,
      };
      const fromRefusal = () => {
        if (required) patchUser((current) => ({ legal: legalStatusFromRefusal(required, current.legal) }));
      };
      legalReread.current = authApi
        .getSession()
        .then(({ user: current }) => {
          if (current.legal) updateUser({ legal: current.legal });
          else fromRefusal();
        })
        .catch(fromRefusal)
        .finally(() => {
          legalReread.current = null;
        });
    };
    window.addEventListener(LEGAL_ACCEPTANCE_REQUIRED_EVENT, handleLegalRequired);
    return () => window.removeEventListener(LEGAL_ACCEPTANCE_REQUIRED_EVENT, handleLegalRequired);
  }, [patchUser, updateUser]);

  const value = {
    user,
    token,
    isAuthenticated: !!user,
    isLoading,
    loading: isLoading, // For test compatibility
    startSignIn,
    completeSignInWithCode,
    signInFailure,
    clearSignInFailure,
    loginWithFirebase,
    logout,
    updateUser,
    impersonation,
    viewMode,
    chooseViewMode,
    startImpersonation,
    endImpersonation,
  };

  return (
    <AuthContext.Provider value={value}>
      {children}
    </AuthContext.Provider>
  );
}

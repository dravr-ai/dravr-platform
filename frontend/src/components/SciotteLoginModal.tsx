// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Login modal for a session-read provider — collects credentials, Pierre runs Chrome in-process
// ABOUTME: Google/Apple/email login with 2FA and a robot check's takeover; a failure offers the sign-in extension, then the card's OAuth

import { lazy, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { oauthApi } from '../services/api';
import { offeredConsents, startOAuthInThisTab } from '../utils/oauthReturn';
import type { ConnectConsentOffer } from '../utils/pendingConnectConsents';
import ConnectConsentFields from './ConnectConsentFields';
import { ExtensionSignInError, signInWithExtension } from '../utils/signinExtension';
import { useSigninExtension } from '../hooks/useSigninExtension';
import OAuthAppSetupModal from './OAuthAppSetupModal';
import SigninExtensionStep from './SigninExtensionStep';
import DravrAppSigninStep from './DravrAppSigninStep';
import { useTranslation } from '@pierre/i18n';
import { ProviderIcon } from './ProviderConnectionCards';
import {
  describeApiError,
  isSignInPhaseLive,
  refusalReason,
  signInAnswerLost,
  signInTurnedDown,
  useAbortOnClose,
  useSignInAttempt,
  type TakeoverResult,
} from '@pierre/ui-logic';
import { useOnlineStatus } from '../hooks/useOnlineStatus';
import { useDialog } from '../hooks/useDialog';
import { useTheme } from '../hooks/useTheme';
import { ALERT_TONE, Button, RevealButton } from './ui';
import { ProviderNotice } from './ProviderNotice';
import {
  IDENTITY_PROVIDER_BRAND,
  SCIOTTE_CODE_REJECTED,
  SCIOTTE_LOGIN_CHALLENGE,
  SCIOTTE_LOGIN_FLOW_EXPIRED,
  SCIOTTE_LOGIN_PRESETS,
  SCIOTTE_SIGN_IN_NOT_REMEMBERED,
  SCIOTTE_NUMBER_MATCH_REPOLL_MS,
  SCIOTTE_RESUME_WINDOW_MS,
  SCIOTTE_STEP_IN_PROGRESS,
  SCIOTTE_ANOTHER_WAY_OPTION,
  SCIOTTE_PHONE_PROMPT_OPTION,
  loginIdentifierField,
  providerGlyphInk,
  dravrAppConnectLink,
  dravrAppDevice,
  signInExtensionStep,
  signinExtensionBrowser,
} from '@pierre/shared-constants';
import type { BrowserSigninCatalog, SciotteLoginResponse, SciotteTarget } from '@pierre/shared-types';
import { parseLinkToken } from '../utils/tokenLink';
import { holdReload } from '../utils/reloadHold';

/** The takeover's viewer (ADR-034): loaded only when a robot check parks a sign-in. */
const TakeoverViewer = lazy(() => import('./takeover/TakeoverViewer'));

/** What the athlete types into the provider's sign-in fields is sent as
 * typed: a phone keyboard neither capitalizes, autocorrects nor curls it. */
const VERBATIM_ENTRY = { autoCapitalize: 'none', autoCorrect: 'off', spellCheck: false } as const;

// `logging-in` is the credential login, with its elapsed-time copy;
// `verifying` is a continuation of it (a code, a 2FA pick), which is not;
// `takeover` is the athlete answering a provider's robot check themselves.
type LoginPhase = 'choose' | 'credentials' | 'browser' | 'logging-in' | 'verifying' | 'two-factor' | 'waiting-approval' | 'number-match' | 'otp' | 'takeover' | 'success' | 'error';

/** The takeover token a `takeover_required` answer's link carries in its fragment. */
function takeoverToken(takeoverUrl: string): string | null {
  const hash = takeoverUrl.indexOf('#');
  return hash === -1 ? null : parseLinkToken(takeoverUrl.slice(hash));
}

interface TwoFactorOption {
  id: string;
  label: string;
}
type LoginMethod = 'email' | 'google' | 'apple';

interface SciotteLoginModalProps {
  isOpen: boolean;
  onClose: () => void;
  /** The sign-in stored its session: the connect is done, and no authorization follows it. */
  onConnected: () => void;
  /** Target platform: "strava", "garmin", "trainingpeaks" or "coros" */
  target?: SciotteTarget;
  /**
   * The account has not yet accepted this provider's exposure notice
   * (the card's `consent_required`): the notice and its required checkbox
   * come before the credentials, and the login carries the acceptance.
   */
  consentRequired?: boolean;
  /**
   * The sign-in is the one-time copy of a connected card's history (the
   * card's "Bring in your history" sheet): the window says so under its
   * title and on success. The server tells the copy from a connection by
   * itself; this changes the words only.
   */
  historyMode?: boolean;
  /**
   * The card's OAuth, while a seat is free (`oauthFallbackTarget`): the step
   * a failed sign-in offers after the sign-in extension's, ahead of the Dravr
   * app's (carnet#1477, JF 2026-12-03, carnet#2192). Secondary beside the
   * extension's step, so no browser dead-ends; primary once the extension was
   * tried or cannot be. It receives the offered boxes ticked here, for the
   * authorization to carry.
   */
  onFallBackToOAuth?: (consents: readonly string[]) => void;
  /**
   * The boxes this connect offers without requiring them whose consent is
   * not given yet, as the card serves them (`connectConsentAsk`): Garmin's AI
   * use and workout transfer, or a relay's Garmin AI use. They sit under the
   * provider's required notice, unticked, and the keys ticked go with the
   * sign-in, whichever way it runs, and with the own-Strava-app
   * authorization; none is an answer too (carnet#1157, carnet#1390,
   * carnet#1953).
   */
  offer?: ConnectConsentOffer | null;
}

// AppError serialises as { code, message, ... }; legacy/in-band errors sometimes
// expose { error }. Prefer message (current shape) then error, then the axios
// error itself as a last resort.
const METHOD_LABELS: Record<LoginMethod, { titleKey: string; emailPlaceholderKey: string }> = {
  email: { titleKey: 'shell.sciotteStravaAccount', emailPlaceholderKey: 'shell.stravaEmail' },
  google: { titleKey: 'shell.sciotteGoogleAccount', emailPlaceholderKey: 'shell.googleEmail' },
  apple: { titleKey: 'shell.sciotteAppleAccount', emailPlaceholderKey: 'shell.appleEmail' },
};

/** No offered box ticked, as each opening starts. */
const NOTHING_TICKED: ReadonlySet<string> = new Set();

export default function SciotteLoginModal({
  isOpen,
  onClose,
  onConnected,
  target = 'strava',
  consentRequired = false,
  historyMode = false,
  onFallBackToOAuth,
  offer = null,
}: SciotteLoginModalProps) {
  const { t } = useTranslation();
  const { scheme } = useTheme();
  const online = useOnlineStatus();
  // Credentials and a 2FA code, in an overlay that had no dialog semantics at
  // all: nothing announced it as a dialog, Escape did nothing, and Tab left
  // the password field for the page underneath.
  const titleId = useId();
  const otpErrorId = useId();
  const [phase, setPhase] = useState<LoginPhase>('choose');
  // The offered boxes the athlete ticked in this window, which every way in
  // carries: the login, the extension's hand-over, the athlete's own Strava
  // app and the OAuth a failed sign-in falls back to. In the offer's order.
  const [ticked, setTicked] = useState<ReadonlySet<string>>(NOTHING_TICKED);
  const consents = useMemo(
    () => (offer ? offer.consents.filter((c) => ticked.has(c.key)).map((c) => c.key) : []),
    [offer, ticked]
  );
  const toggleConsent = (key: string, checked: boolean) =>
    setTicked((current) => {
      const next = new Set(current);
      if (checked) next.add(key);
      else next.delete(key);
      return next;
    });
  const fallBackToOAuth = onFallBackToOAuth ? () => onFallBackToOAuth(consents) : undefined;
  // Closing the window ends the sign-in it started, on the server too.
  const beginRequest = useAbortOnClose(isOpen);
  // Each opening of the window is one sign-in attempt, named on every step.
  // Closing it while the server holds that attempt cancels it there: the
  // aborted request alone never gets past the hops in front of the API.
  const attemptId = useSignInAttempt(isOpen, {
    active: isSignInPhaseLive(phase),
    mintAttemptId: () => crypto.randomUUID(),
    cancel: oauthApi.sciotteCancel,
  });
  const [method, setMethod] = useState<LoginMethod>('email');
  const [status, setStatus] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [otpCode, setOtpCode] = useState('');
  // The provider refused the last code: the same sign-in takes another one.
  const [codeRejected, setCodeRejected] = useState(false);
  const [twoFactorOptions, setTwoFactorOptions] = useState<TwoFactorOption[]>([]);
  const [showPassword, setShowPassword] = useState(false);
  const [matchNumber, setMatchNumber] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState(false);
  // The takeover token while a provider's robot check is the athlete's to answer.
  const [takeover, setTakeover] = useState<string | null>(null);
  const preset = SCIOTTE_LOGIN_PRESETS[target];
  const providerLabel = t(preset.labelKey);
  const accountField = loginIdentifierField(preset.identifier);
  const glyphInk = providerGlyphInk(preset.backend, scheme);
  // The notice is shown only while the account has not accepted it, and only
  // for a target that has one.
  const notice = consentRequired ? preset.notice : undefined;
  const [consentAccepted, setConsentAccepted] = useState(false);
  // When the user picks t('app.useOwnStravaApp'), we open the BYO setup
  // modal on top of this one. On save it kicks off the official OAuth flow
  // and closes this whole stack via `onConnected`. Only meaningful when
  // `target === 'strava'` — Garmin and others don't expose an OAuth backend.
  const [showOAuthSetup, setShowOAuthSetup] = useState(false);
  // The Dravr sign-in extension: the step a failed sign-in offers before the
  // card's OAuth (JF 2026-12-03, carnet#1617). The provider's sign-in then
  // runs in a real tab of the athlete's own browser, where the provider sees
  // a person, and hands its cookies over. Where it is absent and this browser
  // can add it, the step links its store page. It is offered once per
  // opening: a failed or abandoned run is not offered again, except one
  // refused for its missing remember-me cookie. A browser that cannot run it
  // is told how to use it on a computer instead (carnet#2192).
  const browser = useMemo(() => signinExtensionBrowser(navigator.userAgent), []);
  // On an iPhone or iPad the Dravr app signs in on the provider's own page
  // (carnet#2065): no extension runs there.
  const appLink = useMemo(() => (dravrAppDevice(navigator.userAgent, navigator.maxTouchPoints) ? dravrAppConnectLink(target) : null), [target]);
  const [extensionTried, setExtensionTried] = useState(false);
  // The failure on screen already names the boxes to tick, so the extension
  // step does not repeat them.
  const [rememberNamed, setRememberNamed] = useState(false);
  // The browser sign-in catalog (each provider's page, and the extension's
  // store pages), read once per opening when a failure needs it: `undefined`
  // until it answers, `null` when it could not be read. An answer with no
  // provider list reads as unread: the failure panel it feeds must never be
  // the thing that breaks.
  const [catalog, setCatalog] = useState<BrowserSigninCatalog | null | undefined>(undefined);
  const catalogRequest = useRef<Promise<BrowserSigninCatalog | null> | null>(null);
  const loadCatalog = useCallback(() => {
    catalogRequest.current ??= Promise.resolve()
      .then(() => oauthApi.browserSigninCatalog())
      .then(
        (answer) => {
          const read = Array.isArray(answer?.providers) ? answer : null;
          setCatalog(read);
          return read;
        },
        () => {
          setCatalog(null);
          return null;
        }
      );
    return catalogRequest.current;
  }, []);
  // What the extension step can be, before the catalog says whether this
  // provider has a page to sign in on and the browser a store page.
  const extensionCandidate = (installed: boolean) => signInExtensionStep({ installed, tried: extensionTried, browser });
  const catalogEntry = catalog?.providers.find((provider) => provider.provider === target);
  const storeUrl = browser ? catalog?.extension_store_urls?.[browser] : undefined;
  const offersStorePage = phase === 'error' && extensionCandidate(false) === 'install' && !!catalogEntry && !!storeUrl;
  const { installed: extensionReady, recheck: recheckExtension } = useSigninExtension(isOpen, offersStorePage);
  const candidate = extensionCandidate(extensionReady);
  const extensionStep = !catalogEntry || (candidate === 'install' && !storeUrl) ? null : candidate;
  // Until the catalog answers, the OAuth does not take the primary place the
  // extension step may still claim.
  const extensionStepPending = candidate !== null && catalog === undefined;
  useEffect(() => {
    if (isOpen && phase === 'error' && candidate !== null) void loadCatalog();
  }, [candidate, isOpen, loadCatalog, phase]);

  useEffect(() => {
    if (isOpen) {
      // Garmin and TrainingPeaks sign in with their own credentials — skip the choose phase
      setPhase(SCIOTTE_LOGIN_PRESETS[target].directCredentials ? 'credentials' : 'choose');
      setMethod('email');
      setConsentAccepted(false);
      // Each opening asks afresh. A failed or retried sign-in inside the
      // window keeps the ticks: only a new opening clears them.
      setTicked(NOTHING_TICKED);
      setStatus('');
      setError(null);
      setEmail('');
      setPassword('');
      setOtpCode('');
      setCodeRejected(false);
      setIsLoading(false);
      setTakeover(null);
      setExtensionTried(false);
      setRememberNamed(false);
      setCatalog(undefined);
      catalogRequest.current = null;
    }
  }, [isOpen, target]);

  const selectMethod = (m: LoginMethod) => {
    setMethod(m);
    setPhase('credentials');
    setError(null);
  };

  // What a refused sign-in step tells the user, in the app's words rather than
  // the server's English prose: a lapsed sign-in has to start again, and a
  // provider security check (a captcha) is the athlete's to retry later. The
  // challenged sentence is a server-rendered key, so its positional `{0}` is
  // filled here with the provider's name.
  const refusalMessage = useCallback(
    (err: unknown, fallbackKey: string) => {
      const reason = refusalReason(err);
      if (reason === SCIOTTE_LOGIN_FLOW_EXPIRED) return t('hosted.common.signInExpired');
      if (reason === SCIOTTE_LOGIN_CHALLENGE) {
        return t('hosted.common.signInChallenged').split('{0}').join(providerLabel);
      }
      if (reason === SCIOTTE_SIGN_IN_NOT_REMEMBERED) {
        return t('hosted.common.signInNotRemembered').split('{0}').join(providerLabel);
      }
      return describeApiError(err, { online, t, fallbackKey });
    },
    [online, providerLabel, t]
  );

  // The answer to the credential login — or the same answer a takeover ends
  // with, since a takeover finishes that login.
  const applyLoginAnswer = useCallback(
    (data: SciotteLoginResponse) => {
      if (data.status === 'connected') {
        setPhase('success');
        setStatus(t('app.connectedBang'));
        onConnected();
        setTimeout(onClose, 1500);
      } else if (data.status === 'two_factor_choice') {
        setTwoFactorOptions(data.options || []);
        setPhase('two-factor');
        setStatus(t('app.chooseVerificationMethodShort'));
      } else if (data.status === 'otp_required') {
        setPhase('otp');
        setStatus(t('app.enterVerificationCode'));
        setOtpCode('');
        setCodeRejected(data.reason === SCIOTTE_CODE_REJECTED);
      } else if (data.status === 'number_match') {
        // Defensive: only render the number-box UI when the server returned
        // an actual 2-3 digit number. Some upstream paths (Google /challenge/dp)
        // historically passed a placeholder string here, which made the modal
        // try to render it as a giant number and overflowed the box.
        const raw = data.number ?? null;
        const isRealNumber = !!raw && /^\d{2,3}$/.test(raw);
        setMatchNumber(isRealNumber ? raw : null);
        setPhase(isRealNumber ? 'number-match' : 'waiting-approval');
        setStatus(isRealNumber
          ? t('shell.sciotteTapMatchingNumber')
          : t('shell.sciotteApproveOnPhone'));
      } else if (data.status === 'takeover_required') {
        // The provider asks the athlete to prove they are not a robot: its
        // page streams here, for them to answer (ADR-034).
        const token = takeoverToken(data.takeover_url);
        if (token) {
          setTakeover(token);
          setPhase('takeover');
          setStatus('');
        } else {
          setError(t('auth.loginFailed'));
          setPhase('error');
        }
      } else {
        // The sign-in was turned down: wrong credentials, or an account
        // unknown by that email (one signed in to the provider with Google
        // or Apple has no password there). On an email sign-in the provider
        // refused it; on Google or Apple that account refused it before the
        // provider saw anything, so the failure names it. The athlete
        // retypes, or takes the failure's next step: the sign-in extension,
        // then the card's OAuth where it has one.
        const refusedBy = method === 'email' ? providerLabel : IDENTITY_PROVIDER_BRAND[method];
        setError(
          signInTurnedDown(t, providerLabel, refusedBy, data.error, method === 'email' && !preset.directCredentials)
        );
        setPhase('error');
      }
    },
    [method, onClose, onConnected, preset.directCredentials, providerLabel, t]
  );

  // The sign-in run in the athlete's own browser: the extension opens the
  // provider's page in a tab, the athlete signs in there as they always do,
  // and the provider's cookies come back to be stored as any sign-in's.
  const handleBrowserSignin = useCallback(async () => {
    setError(null);
    setExtensionTried(true);
    setRememberNamed(false);
    setPhase('browser');
    // Closing the window abandons the sign-in: the exchange with the
    // extension stops, and nothing below touches the closed window's state.
    const signal = beginRequest();
    try {
      const read = await loadCatalog();
      const entry = read?.providers.find((provider) => provider.provider === target);
      if (!entry) throw new ExtensionSignInError('unavailable');
      const cookies = await signInWithExtension(entry, signal);
      if (signal.aborted) return;
      setPhase('logging-in');
      const data = await oauthApi.browserSignin(target, cookies, {
        tosConsent: consentAccepted,
        ...(consents.length > 0 ? { consents } : {}),
        signal,
      });
      if (signal.aborted) return;
      applyLoginAnswer(data);
    } catch (err) {
      if (signal.aborted) return;
      // Every way it ends without a session lands on the failure, the sign-in
      // tab closed or the extension's notice unaccepted included: the
      // extension is not offered again, and the card's OAuth leads. A
      // sign-in the provider was not asked to remember is the one exception:
      // the athlete runs it again with the box ticked.
      if (refusalReason(err) === SCIOTTE_SIGN_IN_NOT_REMEMBERED) {
        setExtensionTried(false);
        setRememberNamed(true);
      }
      setError(refusalMessage(err, 'auth.loginFailed'));
      setPhase('error');
    }
  }, [applyLoginAnswer, beginRequest, consentAccepted, consents, loadCatalog, refusalMessage, target]);

  // The athlete says they added the extension from its store: ask it again,
  // and run it when it answers. A page loaded before the install, in a
  // browser that did not inject the extension's bridge into it, cannot see
  // it until it reloads.
  const confirmExtensionInstalled = useCallback(async () => {
    if (await recheckExtension()) void handleBrowserSignin();
    else window.location.reload();
  }, [handleBrowserSignin, recheckExtension]);

  const offersBoxes = (offer?.consents.length ?? 0) > 0;

  // A refused credential login — or the same refusal a takeover ends with.
  const applyLoginRefusal = useCallback(
    (err: unknown) => {
      setError(refusalMessage(err, 'auth.loginFailed'));
      setPhase('error');
    },
    [refusalMessage]
  );

  // The login's answer was lost on the way, not refused (carnet#2051): the
  // window looks for it again, each loss a new token, until
  // SCIOTTE_RESUME_WINDOW_MS after the first. A window with no attempt id
  // has nothing to ask by.
  const [loginLook, setLoginLook] = useState<number | null>(null);
  const loginResume = useRef({ since: null as number | null, looks: 0 });
  const lookAgainForLogin = useCallback(
    (err: unknown): boolean => {
      if (!attemptId() || !signInAnswerLost(err, SCIOTTE_STEP_IN_PROGRESS)) return false;
      const since = (loginResume.current.since ??= Date.now());
      if (Date.now() - since >= SCIOTTE_RESUME_WINDOW_MS) return false;
      setLoginLook((loginResume.current.looks += 1));
      return true;
    },
    [attemptId]
  );

  // Email/password login — in-process headless Chrome
  const handleEmailLogin = useCallback(
    async (e: React.FormEvent) => {
      e.preventDefault();
      if (!email || !password) return;
      if (notice && !consentAccepted) return;

      setIsLoading(true);
      setError(null);
      setPhase('logging-in');
      loginResume.current.since = null;
      setLoginLook(null);
      setStatus(t('app.connectingToProvider', { provider: t(SCIOTTE_LOGIN_PRESETS[target].labelKey) }));

      const signal = beginRequest();
      try {
        const data = await oauthApi.sciotteLogin({
          email,
          password,
          method,
          target,
          ...(notice ? { tos_consent: consentAccepted } : {}),
          ...(consents.length > 0 ? { consents } : {}),
        }, { signal, attemptId: attemptId() });
        applyLoginAnswer(data);
      } catch (err) {
        // The window was closed: nothing is left to tell.
        if (signal.aborted) return;
        // A phone drops the login when the athlete leaves the tab for the
        // provider's prompt; the login goes on and files its answer, which
        // the window asks for again (carnet#2051).
        if (lookAgainForLogin(err)) return;
        applyLoginRefusal(err);
      } finally {
        if (!signal.aborted) setIsLoading(false);
      }
    },
    [email, password, method, target, notice, consentAccepted, consents, beginRequest, attemptId, applyLoginAnswer, applyLoginRefusal, lookAgainForLogin, t]
  );

  // Ask for the login's answer the phone dropped. Its own loss, or a login
  // still running, looks again; anything else is the login's answer or
  // refusal.
  const lookForLoginAnswer = useCallback(async () => {
    const id = attemptId();
    if (!id) return;
    const signal = beginRequest();
    try {
      const data = await oauthApi.sciotteLoginAnswer(id, { signal });
      if (signal.aborted) return;
      loginResume.current.since = null;
      setLoginLook(null);
      applyLoginAnswer(data);
    } catch (err) {
      if (signal.aborted) return;
      if (lookAgainForLogin(err)) return;
      setLoginLook(null);
      applyLoginRefusal(err);
    }
  }, [attemptId, beginRequest, applyLoginAnswer, applyLoginRefusal, lookAgainForLogin]);

  // Look for the login's answer SCIOTTE_NUMBER_MATCH_REPOLL_MS later, or at
  // once when the athlete comes back to the tab, since a hidden tab's timers
  // barely run. One look per loss.
  const lookingForLogin = isOpen && phase === 'logging-in' && loginLook !== null;
  useEffect(() => {
    if (!lookingForLogin) return undefined;
    let sent = false;
    const look = () => {
      if (sent) return;
      sent = true;
      void lookForLoginAnswer();
    };
    const timer = setTimeout(look, SCIOTTE_NUMBER_MATCH_REPOLL_MS);
    const onVisible = () => {
      if (document.visibilityState === 'visible') look();
    };
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, [loginLook, lookingForLogin]); // eslint-disable-line react-hooks/exhaustive-deps

  // The takeover's last word: read as the login's own answer, or its refusal.
  // One that ended with nothing to say asks the athlete to connect again.
  // Unless the answer continues the sign-in (a code, a 2FA pick), the next
  // try is a new attempt: the server may have ended this one with the
  // takeover, and refuses every later step that names it.
  const handleTakeoverOutcome = useCallback(
    (result: TakeoverResult) => {
      setTakeover(null);
      if (result.kind !== 'answer' || result.data.status === 'failed') attemptId.renew();
      if (result.kind === 'answer') {
        applyLoginAnswer(result.data);
      } else if (result.kind === 'refusal') {
        applyLoginRefusal(result.error);
      } else {
        setError(t('shell.sciotteTakeoverEnded', { provider: providerLabel }));
        setPhase('error');
      }
    },
    [applyLoginAnswer, applyLoginRefusal, attemptId, providerLabel, t]
  );

  // The takeover's socket closed with no answer: the sign-in is over, and
  // the server cancelled its attempt, so the next try is a new one.
  const handleTakeoverEnded = useCallback(() => {
    setTakeover(null);
    attemptId.renew();
    setError(t('shell.sciotteTakeoverEnded', { provider: providerLabel }));
    setPhase('error');
  }, [attemptId, providerLabel, t]);

  // A takeover closed without finishing it is a failed sign-in like any
  // other (ADR-034, JF 2026-12-03): where the window has another way in, the
  // extension's step or the card's OAuth, it ends the attempt on the server
  // and lands on the failure, which offers it. With neither, the window
  // closes, which ends the attempt too.
  const anotherWayOffered = fallBackToOAuth !== undefined || candidate !== null;
  const closeTakeover = useCallback(() => {
    const id = attemptId();
    if (id) void Promise.resolve().then(() => oauthApi.sciotteCancel(id)).catch(() => undefined);
    handleTakeoverEnded();
  }, [attemptId, handleTakeoverEnded]);
  const requestClose = phase === 'takeover' && anotherWayOffered ? closeTakeover : onClose;
  const { containerRef } = useDialog({ open: isOpen, onClose: requestClose });

  // What a refused continuation tells the user.
  const continuationError = useCallback(
    (err: unknown) => refusalMessage(err, 'shell.sciotteVerificationFailed'),
    [refusalMessage]
  );

  // How many number-match polls have answered `number_match` again.
  const [pollRound, setPollRound] = useState(0);
  // The athlete asked to leave the number match for another method; it is
  // sent once no poll is in flight, since a poll holds the flow meanwhile.
  const [anotherWayAsked, setAnotherWayAsked] = useState(false);
  // A phone-wait step lost its answer (the phone dropped the request when
  // the athlete left the tab to approve): the window looks again, each loss
  // a new token, until SCIOTTE_RESUME_WINDOW_MS after the first.
  const [resumeLook, setResumeLook] = useState<number | null>(null);
  const resume = useRef({ since: null as number | null, looks: 0 });

  // 2FA option selection
  const handleSelectTwoFactor = useCallback(
    async (optionId: string) => {
      setIsLoading(true);
      // Don't change phase for poll (number-match auto-poll) or app (waiting-approval)
      if (optionId === 'app') setPhase('waiting-approval');
      else if (optionId !== 'poll') setPhase('verifying');
      setStatus(optionId === 'app' ? t('shell.sciotteCheckPhoneTapYes') : t('shell.sciotteLoadingStatus'));

      const signal = beginRequest();
      try {
        const data = await oauthApi.sciotteSelect2FA(optionId, { signal, attemptId: attemptId() });
        resume.current.since = null;
        setResumeLook(null);

        if (data.status === 'connected') {
          setPhase('success');
          setStatus(t('app.connectedBang'));
          onConnected();
          setTimeout(onClose, 1500);
        } else if (data.status === 'two_factor_choice') {
          // Leaving a number match for another method answers the chooser.
          setTwoFactorOptions(data.options || []);
          setPhase('two-factor');
          setStatus(t('app.chooseVerificationMethodShort'));
        } else if (data.status === 'otp_required') {
          setPhase('otp');
          setStatus(t('app.enterVerificationCode'));
          setOtpCode('');
          setCodeRejected(data.reason === SCIOTTE_CODE_REJECTED);
        } else if (data.status === 'number_match') {
          // Defensive: only render the number-box UI when the server returned
          // an actual 2-3 digit number. Some upstream paths (Google /challenge/dp)
          // historically passed a placeholder string here, which made the modal
          // try to render it as a giant number and overflowed the box.
          const raw = data.number ?? null;
          const isRealNumber = !!raw && /^\d{2,3}$/.test(raw);
          setMatchNumber(isRealNumber ? raw : null);
          setPhase(isRealNumber ? 'number-match' : 'waiting-approval');
          setStatus(isRealNumber
            ? t('shell.sciotteTapMatchingNumber')
            : t('shell.sciotteApproveOnPhone'));
          if (optionId === 'poll') setPollRound((round) => round + 1);
          // A prompt still showing no number has no poll of its own.
          if (optionId === 'poll' && !isRealNumber) setResumeLook((resume.current.looks += 1));
        } else {
          // The provider's refusal is in its own words and in English; the
          // modal words it in the user's language, as the hosted pages do.
          setError(t('app.verificationFailed'));
          setPhase('error');
        }
      } catch (err) {
        if (signal.aborted) return;
        // The step waits on the athlete's phone, and its answer was lost on
        // the way, not refused: it may still run on the server, or have
        // ended there. The window stays where it is and looks again.
        const waitsOnPhone = optionId === 'poll' || optionId === 'app';
        if (waitsOnPhone && signInAnswerLost(err, SCIOTTE_STEP_IN_PROGRESS)) {
          const since = (resume.current.since ??= Date.now());
          if (Date.now() - since < SCIOTTE_RESUME_WINDOW_MS) {
            setResumeLook((resume.current.looks += 1));
            return;
          }
        }
        setError(continuationError(err));
        setPhase('error');
      } finally {
        if (!signal.aborted) setIsLoading(false);
      }
    },
    [beginRequest, attemptId, continuationError, onClose, onConnected, t]
  );

  // The second factors the platform knows by id are worded in the athlete's
  // language; any other keeps the service's label, which can carry the
  // provider's own details, such as a masked phone number (carnet#2052).
  const optionLabel = (option: { id: string; label: string }): string => {
    if (option.id === SCIOTTE_PHONE_PROMPT_OPTION) return t('shell.sciotteApproveOnPhone');
    if (option.id === SCIOTTE_ANOTHER_WAY_OPTION) return t('shell.sciotteUseAnotherMethod');
    return option.label;
  };

  // Auto-poll once when number-match phase is reached — the phone notification
  // arrives before the UI shows the number, so poll immediately
  // A code reached through the platform's own sign-in was sent by the
  // platform; one behind Google or Apple may come from their prompt or from
  // an authenticator app, so that code step names no sender.
  const codeStepLabel = method === 'email'
    ? t('shell.sciotteEnterCodeFrom', { provider: providerLabel })
    : t('shell.sciotteEnterCode');

  // While the number shows, poll: at once when it first appears, then every
  // SCIOTTE_NUMBER_MATCH_REPOLL_MS after a poll that answered it again, until
  // the athlete's tap moves the sign-in on or the modal leaves the phase.
  useEffect(() => {
    if (phase !== 'number-match' || !matchNumber || anotherWayAsked) return undefined;
    const timer = setTimeout(
      () => handleSelectTwoFactor('poll'),
      pollRound === 0 ? 0 : SCIOTTE_NUMBER_MATCH_REPOLL_MS
    );
    return () => clearTimeout(timer);
  }, [phase, matchNumber, pollRound, anotherWayAsked]); // eslint-disable-line react-hooks/exhaustive-deps

  // The window is open on a phone wait. A closed window keeps its last
  // phase until it opens again, and has nothing to look for.
  const waitingOnPhone = isOpen && (phase === 'number-match' || phase === 'waiting-approval');

  // Look again after a lost answer: SCIOTTE_NUMBER_MATCH_REPOLL_MS later, or
  // at once when the athlete comes back to the tab, since a hidden tab's
  // timers barely run. One look per loss; its own answer or loss decides
  // what follows.
  useEffect(() => {
    if (resumeLook === null || !waitingOnPhone) return undefined;
    let sent = false;
    const look = () => {
      if (sent) return;
      sent = true;
      void handleSelectTwoFactor('poll');
    };
    const timer = setTimeout(look, SCIOTTE_NUMBER_MATCH_REPOLL_MS);
    const onVisible = () => {
      if (document.visibilityState === 'visible') look();
    };
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, [resumeLook, waitingOnPhone]); // eslint-disable-line react-hooks/exhaustive-deps

  // Outside the phone wait nothing is left to look again for.
  useEffect(() => {
    if (waitingOnPhone) return;
    resume.current.since = null;
    setResumeLook(null);
  }, [waitingOnPhone]);

  // A sign-in running or parked on the server, or in the extension's tab,
  // belongs to this page: a new
  // build waits for it rather than reloading under it. So does the failure
  // it ended on, which offers the athlete another way in: a reload would
  // close the window and take the offer with it.
  useEffect(
    () => (isOpen && (isSignInPhaseLive(phase) || phase === 'browser' || phase === 'error') ? holdReload() : undefined),
    [isOpen, phase]
  );

  // Another method, once asked for: sent when no poll is in flight. A poll
  // holds the flow while it looks, so a step sent beside it would be refused;
  // the poll that is running answers first, then this leaves the prompt. A
  // poll that moved the sign-in off the number leaves nothing to ask for.
  useEffect(() => {
    if (!anotherWayAsked) return;
    if (phase !== 'number-match') {
      setAnotherWayAsked(false);
      return;
    }
    if (isLoading) return;
    setAnotherWayAsked(false);
    handleSelectTwoFactor(SCIOTTE_ANOTHER_WAY_OPTION);
  }, [anotherWayAsked, phase, isLoading]); // eslint-disable-line react-hooks/exhaustive-deps

  // Elapsed seconds + cycling status text while the sign-in browser runs.
  // The single-shot POST gives no real-time progress; this keeps the modal
  // visibly alive so it doesn't look frozen during the ~30s Chrome flow.
  const [elapsedSecs, setElapsedSecs] = useState(0);
  useEffect(() => {
    if (phase !== 'logging-in') {
      setElapsedSecs(0);
      return;
    }
    const startedAt = Date.now();
    const id = setInterval(() => {
      setElapsedSecs(Math.floor((Date.now() - startedAt) / 1000));
    }, 250);
    return () => clearInterval(id);
  }, [phase]);

  const progressLabel = (() => {
    if (phase !== 'logging-in') return status;
    if (elapsedSecs < 4) return t('app.preparingConnection');
    if (elapsedSecs < 10) return t('app.navigatingTo', { provider: providerLabel });
    if (elapsedSecs < 18) return t('app.submittingCredentials');
    if (elapsedSecs < 28) return t('app.waitingForProvider', { provider: providerLabel });
    return t('app.stillWorkingProvider');
  })();

  // OTP submission
  const handleOtpSubmit = useCallback(
    async (e: React.FormEvent) => {
      e.preventDefault();
      if (!otpCode) return;

      setIsLoading(true);
      setCodeRejected(false);
      setPhase('verifying');
      setStatus(t('app.verifyingCode'));

      const signal = beginRequest();
      try {
        const data = await oauthApi.sciotteSubmitOTP(otpCode, { signal, attemptId: attemptId() });

        if (data.status === 'connected') {
          setPhase('success');
          setStatus(t('app.connectedBang'));
          onConnected();
          setTimeout(onClose, 1500);
        } else if (data.status === 'otp_required') {
          setPhase('otp');
          setStatus(t('app.enterVerificationCode'));
          setOtpCode('');
          setCodeRejected(data.reason === SCIOTTE_CODE_REJECTED);
        } else {
          // The provider's refusal is in its own words and in English; the
          // modal words it in the user's language, as the hosted pages do.
          setError(t('shell.sciotteVerificationFailed'));
          setPhase('error');
        }
      } catch (err) {
        if (signal.aborted) return;
        setError(continuationError(err));
        setPhase('error');
      } finally {
        if (!signal.aborted) setIsLoading(false);
      }
    },
    [otpCode, beginRequest, attemptId, continuationError, onClose, onConnected, t]
  );


  if (!isOpen) return null;

  const labels = method === 'email'
    ? { titleKey: preset.titleKey, emailPlaceholderKey: preset.placeholderKey }
    : METHOD_LABELS[method];

  // The offered boxes, in a neutral frame under the provider's required
  // notice and before any way in, as on the hosted sign-in (carnet#1953):
  // marked Optional beside a required notice, so the two never read as the
  // same kind of ask. A window with a choice of ways in (Strava) shows them
  // on that choice; one that opens on its credentials shows them there.
  const offeredBoxes =
    offer && offersBoxes ? (
      <div className="mb-4 rounded-lg border ghost-border p-3" data-testid="sciotte-offered-consents">
        <ConnectConsentFields
          consents={offer.consents}
          copy={offer.copy}
          providerName={offer.providerName}
          audience={offer.audience}
          ticked={ticked}
          onToggle={toggleConsent}
          showTitle
          markOptional={notice !== undefined}
        />
      </div>
    ) : null;

  // Portalled to the body: rendered inside a spaced wrapper (Settings'
  // `space-y-6`), the fixed overlay took that wrapper's top margin and left a
  // band of the page above it undimmed and clickable.
  return createPortal(
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-scrim/60 p-4"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
    >
      <div
        ref={containerRef}
        tabIndex={-1}
        className={`flex max-h-[90dvh] w-full flex-col overflow-hidden rounded-2xl border ghost-border bg-surface-container-highest ${phase === 'takeover' ? 'max-w-xl' : 'max-w-md'}`}
      >
        {/* Header */}
        <div className="flex flex-shrink-0 items-center justify-between px-6 py-4 border-b ghost-border">
          <div className="flex items-center gap-3">
            {/* The mark of the provider being connected, in the ink the
                provider rows draw it in: the brand's own colour (a third-party
                colour, not a Boreal token) where it clears the 3:1 icon floor,
                the body ink where it does not — both from PROVIDER_GLYPH_INK.
                The tile is surface-container-lowest, which sits further from
                each of those inks than the canvas the table was measured on.
                One icon source: the same component the provider rows draw. */}
            <div
              data-testid="sciotte-provider-mark"
              className="w-8 h-8 rounded-lg border ghost-border bg-surface-container-lowest text-on-surface flex items-center justify-center flex-shrink-0"
              style={glyphInk ? { color: glyphInk } : undefined}
            >
              <ProviderIcon providerId={preset.backend} className="w-4 h-4" />
            </div>
            <div>
              <h2 id={titleId} className="text-lg font-semibold text-on-surface">{t('frag.connectTo')} {providerLabel}</h2>
              {/* The logging-in and verifying bodies already print this line
                  under their spinner; repeating it here would print it twice (carnet#1299).
                  A refused sign-in's body names its state ("Login Failed") as its
                  heading, and the status the attempt set on its way ("Connecting to
                  TrainingPeaks…") would otherwise outlive it up here (carnet#1584). */}
              {progressLabel && phase !== 'logging-in' && phase !== 'verifying' && phase !== 'error' && (
                <p className="text-xs text-on-surface/50">{progressLabel}</p>
              )}
              {historyMode && (
                <p className="text-xs text-on-surface-variant" data-testid="sciotte-history-intro">
                  {t('providers.history.modalIntro', { provider: providerLabel })}
                </p>
              )}
            </div>
          </div>
          <button
            onClick={requestClose}
            className="p-2 rounded-lg hover:bg-surface-container text-on-surface/60 hover:text-on-surface transition-colors"
            title={t('common.close')}
            aria-label={t('shell.sciotteCloseModalAria')}
          >
            <svg className="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" />
            </svg>
          </button>
        </div>

        {/* The body scrolls inside the window: a notice and the offered boxes
            above the credentials outgrow a short phone screen. */}
        <div className={`min-h-0 flex-1 overflow-y-auto ${phase === 'takeover' ? 'p-4 sm:p-6' : 'p-6'}`}>
          {/* Phase: Choose */}
          {phase === 'choose' && (
            <div className="space-y-3">
              {offeredBoxes}
              <Button
                variant="secondary"
                size="lg"
                className="w-full gap-3"
                onClick={() => selectMethod('google')}
              >
                <svg className="w-5 h-5 flex-shrink-0" viewBox="0 0 24 24">
                  <path d="M22.56 12.25c0-.78-.07-1.53-.2-2.25H12v4.26h5.92a5.06 5.06 0 01-2.2 3.32v2.77h3.57c2.08-1.92 3.28-4.74 3.28-8.1z" fill="#4285F4" />
                  <path d="M12 23c2.97 0 5.46-.98 7.28-2.66l-3.57-2.77c-.98.66-2.23 1.06-3.71 1.06-2.86 0-5.29-1.93-6.16-4.53H2.18v2.84C3.99 20.53 7.7 23 12 23z" fill="#34A853" />
                  <path d="M5.84 14.09c-.22-.66-.35-1.36-.35-2.09s.13-1.43.35-2.09V7.07H2.18C1.43 8.55 1 10.22 1 12s.43 3.45 1.18 4.93l2.85-2.22.81-.62z" fill="#FBBC05" />
                  <path d="M12 5.38c1.62 0 3.06.56 4.21 1.64l3.15-3.15C17.45 2.09 14.97 1 12 1 7.7 1 3.99 3.47 2.18 7.07l3.66 2.84c.87-2.6 3.3-4.53 6.16-4.53z" fill="#EA4335" />
                </svg>
                {t('shell.sciotteContinueGoogle')}
              </Button>

              <Button
                variant="secondary"
                size="lg"
                className="w-full gap-3"
                onClick={() => selectMethod('apple')}
              >
                <svg className="w-5 h-5 flex-shrink-0" viewBox="0 0 24 24" fill="currentColor">
                  <path d="M17.05 20.28c-.98.95-2.05.88-3.08.4-1.09-.5-2.08-.48-3.24 0-1.44.62-2.2.44-3.06-.4C2.79 15.25 3.51 7.59 9.05 7.31c1.35.07 2.29.74 3.08.8 1.18-.24 2.31-.93 3.57-.84 1.51.12 2.65.72 3.4 1.8-3.12 1.87-2.38 5.98.48 7.13-.57 1.5-1.31 2.99-2.54 4.09zM12.03 7.25c-.15-2.23 1.66-4.07 3.74-4.25.29 2.58-2.34 4.5-3.74 4.25z" />
                </svg>
                {t('shell.sciotteContinueApple')}
              </Button>

              <div className="relative my-4">
                <div className="absolute inset-0 flex items-center"><div className="w-full border-t ghost-border" /></div>
                <div className="relative flex justify-center text-xs">
                  <span className="px-3 bg-surface-container-highest text-on-surface/50">
                    {t('auth.orDivider')}
                  </span>
                </div>
              </div>

              <button
                onClick={() => { setMethod('email'); setPhase('credentials'); }}
                className="w-full flex items-center justify-center gap-3 px-4 py-3 bg-surface-container-low border ghost-border rounded-lg hover:bg-surface-container hover:ghost-border transition-all text-on-surface/80 font-medium"
              >
                <svg className="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M3 8l7.89 5.26a2 2 0 002.22 0L21 8M5 19h14a2 2 0 002-2V7a2 2 0 00-2-2H5a2 2 0 00-2 2v10a2 2 0 002 2z" />
                </svg>
                {t('shell.sciotteLoginStravaEmail')}
              </button>

              {target === 'strava' && (
                <button
                  onClick={() => setShowOAuthSetup(true)}
                  className="w-full flex items-center justify-center gap-3 px-4 py-3 bg-surface-container-low border ghost-border rounded-lg hover:bg-surface-container hover:ghost-border transition-all text-on-surface/80 font-medium"
                >
                  <svg className="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z" />
                  </svg>
                  {t('shell.sciotteUseOwnStravaApp')}
                </button>
              )}

              <p className="text-xs text-on-surface/30 text-center mt-3">
                {t('shell.sciotteEncrypted')}
              </p>
            </div>
          )}

          {/* Phase: Email credentials */}
          {phase === 'credentials' && (
            <div>
              <button onClick={() => preset.directCredentials ? onClose() : setPhase('choose')} className="flex items-center gap-1 text-sm text-on-surface/50 hover:text-on-surface/80 transition-colors mb-4">
                <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 19l-7-7 7-7" /></svg>
                {t('shell.sciotteBack')}
              </button>
              <h3 className="text-on-surface font-medium mb-4">{t(labels.titleKey)}</h3>
              {/* The exposure comes before the credentials: the account is told
                  what connecting risks, and accepts it, before typing anything. */}
              {notice && (
                <ProviderNotice
                  notice={notice}
                  id="sciotte-tos-consent"
                  accepted={consentAccepted}
                  onAcceptedChange={setConsentAccepted}
                />
              )}
              {preset.directCredentials && offeredBoxes}
              <form onSubmit={handleEmailLogin} className="space-y-4">
                <div>
                  <label htmlFor="sciotte-email" className="block text-sm text-on-surface/60 mb-1.5">
                    {t(accountField.labelKey)}
                  </label>
                  <input
                    id="sciotte-email"
                    type={accountField.inputType}
                    placeholder={t(labels.emailPlaceholderKey)}
                    value={email}
                    onChange={(e) => setEmail(e.target.value)}
                    className="input-glass w-full"
                    required
                    autoComplete={accountField.autoComplete}
                    {...VERBATIM_ENTRY}
                    // Focus would scroll the window's body past a notice or
                    // boxes above the field, which are read before it.
                    autoFocus={!notice && !(preset.directCredentials && offersBoxes)}
                    name={accountField.autoComplete}
                  />
                </div>
                <div>
                  <label htmlFor="sciotte-password" className="block text-sm text-on-surface/60 mb-1.5">{t('common.password')}</label>
                  <div className="relative">
                    <input
                      id="sciotte-password"
                      type={showPassword ? 'text' : 'password'}
                      placeholder={t('common.password')}
                      value={password}
                      onChange={(e) => setPassword(e.target.value)}
                      className="input-glass w-full pr-10"
                      required
                      autoComplete="current-password"
                      // Revealed, the field is plain text: iOS would then
                      // capitalize, autocorrect and curl the quotes of the
                      // password the provider is given.
                      {...VERBATIM_ENTRY}
                      name="password"
                    />
                    <RevealButton
                      revealed={showPassword}
                      onToggle={() => setShowPassword(!showPassword)}
                      label={showPassword ? t('auth.hidePassword') : t('auth.showPassword')}
                      inField
                    />
                  </div>
                </div>
                <Button
                  type="submit"
                  variant="primary"
                  size="lg"
                  className="w-full"
                  disabled={isLoading || !email || !password || (notice !== undefined && !consentAccepted)}
                >
                  {isLoading ? t('shell.sciotteLoggingIn') : t('shell.sciotteLogIn')}
                </Button>
              </form>
            </div>
          )}

          {/* Phase: Browser sign-in, the provider's page open in a tab */}
          {phase === 'browser' && (
            <div className="flex items-center justify-center py-12" data-testid="sciotte-browser-signin">
              <div className="text-center">
                <div className="pierre-spinner w-16 h-16 mx-auto mb-4 border-[3px]" />
                <p className="text-on-surface/80 text-sm font-medium">
                  {t('app.finishAuthInBrowser', { provider: providerLabel })}
                </p>
              </div>
            </div>
          )}

          {/* Phase: Logging in */}
          {phase === 'logging-in' && (
            <div className="flex items-center justify-center py-12">
              <div className="text-center">
                <div className="pierre-spinner w-16 h-16 mx-auto mb-4 border-[3px]" />
                <p className="text-on-surface/80 text-sm font-medium">{progressLabel}</p>
                <p className="text-on-surface/40 text-xs mt-2">
                  {elapsedSecs > 0
                    ? t('app.elapsedMayTake', { elapsed: elapsedSecs })
                    : t('app.connectingMoment')}
                </p>
              </div>
            </div>
          )}

          {/* Phase: Verifying a code or a 2FA pick — no login budget applies */}
          {phase === 'verifying' && (
            <div className="flex items-center justify-center py-12">
              <div className="text-center">
                <div className="pierre-spinner w-16 h-16 mx-auto mb-4 border-[3px]" />
                <p className="text-on-surface/80 text-sm font-medium">{status}</p>
              </div>
            </div>
          )}

          {/* Phase: Two-factor choice */}
          {phase === 'two-factor' && (
            <div>
              <div className="text-center mb-4">
                <div className={`${ALERT_TONE.warning.tone} w-12 h-12 mx-auto mb-3 rounded-full flex items-center justify-center`}>
                  <svg className="w-6 h-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z" />
                  </svg>
                </div>
                <p className="text-on-surface font-medium">2-Step Verification</p>
                <p className="text-on-surface/50 text-sm mt-1">{t('shell.sciotteChooseVerification')}</p>
              </div>
              <div className="space-y-3">
                {twoFactorOptions.map((option) => (
                  <Button
                    key={option.id}
                    variant="secondary"
                    size="lg"
                    className="w-full justify-start"
                    onClick={() => handleSelectTwoFactor(option.id)}
                    disabled={isLoading}
                  >
                    {optionLabel(option)}
                  </Button>
                ))}
              </div>
            </div>
          )}

          {/* Phase: Waiting for phone approval */}
          {phase === 'waiting-approval' && (
            <div className="flex items-center justify-center py-12">
              <div className="text-center">
                <div className="pierre-spinner w-12 h-12 mx-auto mb-4" />
                <p className="text-on-surface font-medium">{t('shell.sciotteCheckPhone')}</p>
                <p className="text-on-surface/50 text-sm mt-1">{t('shell.sciotteTapYes')}</p>
              </div>
            </div>
          )}

          {/* Phase: Number match challenge — auto-polls for approval */}
          {phase === 'number-match' && matchNumber && (
            <div className="flex items-center justify-center py-12">
              <div className="text-center">
                <div className="w-24 h-24 mx-auto mb-4 rounded-2xl bg-gradient-to-br from-info/20 to-info/10 border-2 border-info/40 flex items-center justify-center">
                  <span className={`text-5xl font-bold ${ALERT_TONE.info.ink}`}>{matchNumber}</span>
                </div>
                <p className="text-on-surface font-medium mb-1">{t('shell.sciotteTapNumber')}</p>
                <p className="text-on-surface/50 text-sm mb-4">{t('shell.sciotteGoogleNotificationHint')}</p>
                <div className="pierre-spinner w-8 h-8 mx-auto" />
                <p className="text-on-surface/30 text-xs mt-3">{t('shell.sciotteWaitingForTap')}</p>
                <p className="text-on-surface/50 text-xs mt-4">{t('shell.sciotteNoPromptHint')}</p>
                <Button
                  variant="secondary"
                  className="mt-3"
                  onClick={() => setAnotherWayAsked(true)}
                  disabled={anotherWayAsked}
                  data-testid="sciotte-another-way"
                >
                  {t('shell.sciotteUseAnotherMethod')}
                </Button>
              </div>
            </div>
          )}

          {/* Phase: OTP */}
          {phase === 'otp' && (
            <div>
              <div className="text-center mb-4">
                <div className={`${ALERT_TONE.warning.tone} w-12 h-12 mx-auto mb-3 rounded-full flex items-center justify-center`}>
                  <svg className="w-6 h-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v4h8z" />
                  </svg>
                </div>
                <p className="text-on-surface font-medium">{t('shell.sciotteVerificationRequired')}</p>
              </div>
              <form onSubmit={handleOtpSubmit} className="space-y-4">
                <label htmlFor="sciotte-otp" className="block text-on-surface/50 text-sm text-center">
                  {codeStepLabel}
                </label>
                <input
                  id="sciotte-otp"
                  type="text"
                  placeholder={t('shell.sciotteVerificationCode')}
                  value={otpCode}
                  onChange={(e) => setOtpCode(e.target.value)}
                  className="input-glass w-full text-center text-lg tracking-widest"
                  required
                  autoFocus
                  autoComplete="one-time-code"
                  inputMode="numeric"
                  maxLength={6}
                  aria-invalid={codeRejected || undefined}
                  aria-describedby={codeRejected ? otpErrorId : undefined}
                />
                {codeRejected && (
                  <p id={otpErrorId} role="alert" className="text-error text-sm text-center">
                    {t('shell.sciotteCodeRejected')}
                  </p>
                )}
                <Button type="submit" variant="primary" size="lg" className="w-full" disabled={isLoading || !otpCode}>
                  {t('shell.sciotteVerify')}
                </Button>
              </form>
            </div>
          )}

          {/* Phase: Takeover — the athlete answers the provider's robot check
              in a live view of the parked sign-in (ADR-034) */}
          {phase === 'takeover' && takeover && (
            <Suspense fallback={null}>
              <TakeoverViewer
                key={takeover}
                token={takeover}
                providerLabel={providerLabel}
                anotherWayOffered={anotherWayOffered}
                onOutcome={handleTakeoverOutcome}
                onEnded={handleTakeoverEnded}
              />
            </Suspense>
          )}

          {/* Phase: Success */}
          {phase === 'success' && (
            <div className="flex items-center justify-center py-12">
              <div className="text-center">
                <div className={`${ALERT_TONE.success.tone} w-16 h-16 mx-auto mb-4 rounded-full flex items-center justify-center`}>
                  <svg className="w-8 h-8" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M5 13l4 4L19 7" /></svg>
                </div>
                <p className={`${ALERT_TONE.success.ink} text-lg font-medium`}>{t('shell.sciotteConnected')}</p>
                <p className="text-on-surface/50 text-sm mt-1">
                  {historyMode
                    ? t('providers.history.modalCopying')
                    : t('shell.sciotteConnectedDataReady', { provider: providerLabel })}
                </p>
              </div>
            </div>
          )}

          {/* Phase: Error */}
          {phase === 'error' && (
            <div className="flex items-center justify-center py-12">
              <div className="text-center">
                <div className={`${ALERT_TONE.error.tone} w-16 h-16 mx-auto mb-4 rounded-full flex items-center justify-center`}>
                  <svg className="w-8 h-8" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-2.5L13.732 4c-.77-.833-1.964-.833-2.732 0L4.082 16.5c-.77.833.192 2.5 1.732 2.5z" /></svg>
                </div>
                <p className="text-error text-lg font-medium mb-2">{t('shell.sciotteLoginFailed')}</p>
                <p className="text-on-surface/50 text-sm max-w-sm mb-4">{error}</p>
                {/* Whatever failed, the next steps (JF 2026-12-03): the sign-in
                    extension's step, or, where this browser cannot run it,
                    how to use it on a computer (carnet#2192); then the card's
                    OAuth where it has one, which leads when no extension step
                    does (carnet#1477); then the Dravr app on an iPhone or
                    iPad, for the athlete who has it (carnet#2065); then the
                    retry. Each starts from the athlete's click, so the tab it
                    opens is never a popup the browser blocks. */}
                <div className="flex flex-col items-center gap-2">
                  {browser === null && !extensionReady && (
                    <p className="text-sm text-on-surface/70 max-w-sm" data-testid="sciotte-computer-step">
                      {t('app.signInOnComputerBody', { provider: providerLabel })}
                    </p>
                  )}
                  {extensionStep && (
                    <SigninExtensionStep
                      step={extensionStep}
                      providerLabel={providerLabel}
                      browser={browser}
                      storeUrl={storeUrl}
                      rememberHint={!!catalogEntry?.remember_cookie && !rememberNamed}
                      onRun={() => void handleBrowserSignin()}
                      onInstalled={() => void confirmExtensionInstalled()}
                    />
                  )}
                  {fallBackToOAuth && (
                    <Button
                      variant={extensionStep || extensionStepPending ? 'secondary' : 'primary'}
                      onClick={fallBackToOAuth}
                      data-testid="sciotte-oauth-fallback"
                    >
                      {t('app.continueWithProvider', { provider: providerLabel })}
                    </Button>
                  )}
                  {appLink && !extensionStep && <DravrAppSigninStep link={appLink} providerLabel={providerLabel} />}
                  <Button
                    variant="secondary"
                    onClick={() => {
                      setPhase(preset.directCredentials ? 'credentials' : 'choose');
                      setError(null);
                      // The refusal that named the boxes leaves the screen: a
                      // later failure's extension step says them again.
                      setRememberNamed(false);
                    }}
                  >
                    {t('chat.tryAgain')}
                  </Button>
                </div>
              </div>
            </div>
          )}
        </div>
      </div>

      <OAuthAppSetupModal
        isOpen={showOAuthSetup}
        onClose={() => setShowOAuthSetup(false)}
        onSaved={() => {
          setShowOAuthSetup(false);
          // Start the official Strava OAuth flow now that BYO credentials are
          // stored, in this tab: it returns to the page it started from.
          //
          // NOTE: we deliberately do NOT call `onConnected()` here. The user
          // is only being sent to Strava's consent screen; they haven't
          // authorized yet. Connection is confirmed when the connect comes
          // back and the page reloads its provider and onboarding status.
          // Calling `onConnected()` prematurely flashed "Provider connected
          // — preparing your dashboard…" before the user had even seen the
          // consent screen. The offered boxes ticked in this window travel on
          // to the authorization.
          startOAuthInThisTab(oauthApi.authorizeUrl('strava', offeredConsents(consents)));
        }}
        provider="strava"
        displayName="Strava"
        devPortalUrl="https://www.strava.com/settings/api"
      />
    </div>,
    document.body
  );
}

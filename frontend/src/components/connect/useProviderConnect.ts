// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The one connect path every provider card surface follows: what a tap does, the steps it opens, and the answer to a connect's return
// ABOUTME: Settings and the onboarding and coach cards differ only by their options: the coach key, the demo card, how they word a grant or a refusal

import { useEffect, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import {
  QUERY_KEYS,
  cardStatus,
  connectPlan,
  intervalsKeyReplacesAuthorization,
  noticeRequired,
  oauthFallbackTarget,
  providerName,
} from '@pierre/shared-constants';
import type { SciotteTarget } from '@pierre/shared-types';
import { followConnectPlan, type IntervalsDialog } from '@pierre/ui-logic';
import { ownAppDevPortal } from '@pierre/domain-utils';
import { oauthApi, type ProviderStatus } from '../../services/api';
import { track } from '../../services/analytics';
import {
  OAUTH_RESULT_FRESH_MS,
  OAUTH_RESULT_KEY,
  historySignInAfterGrant,
  offeredConsents,
  refusalAnswer,
  startOAuthInNewTab,
  startOAuthInThisTab,
  type OAuthResult,
} from '../../utils/oauthReturn';
import {
  connectConsentAsk,
  type ConnectConsentOffer,
  type ConsentAudience,
} from '../../utils/pendingConnectConsents';

/**
 * The account sign-in on screen: its target, whether the card still owes its
 * exposure notice, whether it is the one-time copy of a connected card's
 * history, the OAuth a sign-in that cannot complete falls back to
 * (`oauthFallbackTarget`, carnet#1477) — none for a history copy or a sign-in
 * a refused grant opened — and the boxes the connect still asks inside it.
 */
export interface SignInStep {
  target: SciotteTarget;
  consentRequired: boolean;
  historyMode: boolean;
  fallback: SciotteTarget | null;
  offer: ConnectConsentOffer | null;
}

/** The boxes asked in a dialog before a connect that leaves for an authorization. */
export interface ConsentStep {
  card: ProviderStatus;
  offer: ConnectConsentOffer;
}

/**
 * A step before an authorization of the card's own provider: the notice it
 * owes (WHOOP's owner authorization), or an app of the athlete's own when no
 * app of the server's can authorize it. Each carries the boxes ticked before it.
 */
export interface AuthorizeStep {
  card: ProviderStatus;
  consents: readonly string[];
}

export interface OwnAppStep extends AuthorizeStep {
  devPortalUrl: string;
}

/**
 * The Intervals.icu dialog on screen, as the card's plan opened it, with the
 * boxes ticked before it: its authorization and its key form both carry them.
 */
export interface KeyFormStep extends IntervalsDialog {
  card: ProviderStatus;
  consents: readonly string[];
}

/** Every step a connect can have on screen; at most one is open at a time. */
export interface ConnectSteps {
  signIn: SignInStep | null;
  consents: ConsentStep | null;
  notice: AuthorizeStep | null;
  ownApp: OwnAppStep | null;
  keyForm: KeyFormStep | null;
}

/** What the steps' dialogs call back into. */
export interface ConnectStepActions {
  closeSignIn: () => void;
  /** The sign-in connected in-process: no OAuth return follows. */
  signInLanded: () => void;
  /** A sign-in that could not complete hands over to `target`'s OAuth, carrying the boxes ticked in it. */
  fallBackToOAuth: (target: SciotteTarget, consents: readonly string[]) => void;
  cancelConsents: () => void;
  continueConsents: (keys: readonly string[]) => void;
  cancelNotice: () => void;
  acceptNotice: () => void;
  closeOwnApp: () => void;
  ownAppSaved: () => void;
  closeKeyForm: () => void;
  authorizeIntervals: () => void;
  /** A pasted key linked in-process: no OAuth return follows. */
  keyLinked: () => void;
}

/** What `ProviderConnectDialogs` renders. */
export interface ConnectDialogs {
  cards: readonly ProviderStatus[];
  steps: ConnectSteps;
  actions: ConnectStepActions;
}

/**
 * A refused grant the surface words itself: one the account sign-in did not
 * answer. `returnedTo` is the card the refusal came back to and still
 * authorizes from (a refused Garmin grant with a seat free), whose row says it
 * did not connect; `null` for a refusal the callback page already answered.
 */
export interface ConnectRefusal {
  name: string;
  returnedTo: ProviderStatus | null;
}

export interface ProviderConnectOptions {
  /** The cards as the surface reads them, in the server's order. */
  cards: readonly ProviderStatus[];
  /** The cards have answered once: a connect's return is read against them as the surface opens. */
  cardsLoaded: boolean;
  /** Reload the cards, resolving with them as served now. */
  reloadCards: () => Promise<readonly ProviderStatus[]>;
  /**
   * A coach's way to a coaching platform. Intervals.icu then links with the
   * coach's own API key alone — only a key reads the athletes a coach
   * coaches — so a new link opens the key form without the authorization, a
   * card the coach authorized opens the key form on its tap, and the offered
   * boxes tell the coach they cover their own workouts only.
   */
  coachKey?: boolean;
  /** A card that connects without the athlete (the demo provider) was tapped. */
  onConnectsItself?: () => void;
  /** A connect is leaving for an authorization, in this tab or a new one. */
  onConnectStart?: () => void;
  /**
   * A grant came back, named as its card shows it. A surface that words it
   * takes the result; one that does not leaves it for the open thread
   * (`useOAuthCompletion`), which announces it there.
   */
  onGranted?: (name: string) => void;
  /** A refused grant the account sign-in did not answer. */
  onRefused?: (refusal: ConnectRefusal) => void;
}

export interface ProviderConnect {
  /** What a tap on the card does, from what it shows (`cardStatus`) and how it connects (`connectPlan`). */
  connect: (card: ProviderStatus) => void;
  /** The account sign-in that copies a connected card's history (`connectPlan(card).history.signIn`). */
  openHistorySignIn: (card: ProviderStatus) => void;
  /** The Intervals.icu key form alone, for a card the athlete authorized. */
  openKeyForm: (card: ProviderStatus) => void;
  /** The card whose authorization is on its way in this tab. */
  connectingProvider: string | null;
  dialogs: ConnectDialogs;
}

const NO_STEPS: ConnectSteps = { signIn: null, consents: null, notice: null, ownApp: null, keyForm: null };

/**
 * Whether a tap on `card` opens the key form on a coach screen: an
 * Intervals.icu card the coach authorized connects, yet cannot read the
 * coach's athletes, so the key is its action.
 */
export function offersCoachKey(card: ProviderStatus, coachKey: boolean): boolean {
  return (
    coachKey &&
    card.provider === 'intervals_icu' &&
    card.connected &&
    card.connection_type === 'oauth' &&
    cardStatus(card) !== 'reconnect'
  );
}

/** The stored result of the connect that last came back, while it is fresh. */
function freshResult(): OAuthResult | null {
  let result: OAuthResult;
  try {
    const stored = localStorage.getItem(OAUTH_RESULT_KEY);
    if (!stored) return null;
    result = JSON.parse(stored);
  } catch {
    return null;
  }
  if (!result?.timestamp || Date.now() - result.timestamp > OAUTH_RESULT_FRESH_MS) return null;
  return result;
}

function forgetResult(): void {
  try {
    localStorage.removeItem(OAUTH_RESULT_KEY);
  } catch {
    // Storage refused: the freshness window ends the entry.
  }
}

/**
 * One connect path for the provider cards (carnet#1953). Settings and the
 * onboarding and coach cards render their own rows; a tap on any of them,
 * every step it opens, and the answer to a connect that comes back go
 * through here, so the two surfaces cannot drift apart on how a card connects.
 */
export function useProviderConnect(options: ProviderConnectOptions): ProviderConnect {
  const { cards, cardsLoaded, coachKey = false } = options;
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [steps, setSteps] = useState<ConnectSteps>(NO_STEPS);
  const [connectingProvider, setConnectingProvider] = useState<string | null>(null);
  // On a coach screen the boxes say they cover the coach's own workouts,
  // never those of the athletes they coach.
  const audience: ConsentAudience = coachKey ? 'coach' : 'athlete';

  // Opening a step replaces whatever step was open; closing one leaves any
  // other alone, so the key form's late "linked" never closes a sign-in the
  // athlete opened during its confirmation.
  const open = (patch: Partial<ConnectSteps>) => setSteps({ ...NO_STEPS, ...patch });
  const close = (step: keyof ConnectSteps) => setSteps((current) => ({ ...current, [step]: null }));

  // A connect that lands in-process (the sign-in, a pasted key) has no OAuth
  // return: the cards reload, and so does the onboarding status, or the
  // route guard keeps the athlete on the connect step until its next poll.
  const landed = (step: keyof ConnectSteps) => {
    void options.reloadCards();
    void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.user.onboardingStatus() });
    close(step);
  };

  // Go, in this tab, to the server's launch route, which 302s to the provider
  // and returns to the route the connect started from (`startOAuthInThisTab`).
  // `tosConsent` carries the notice just accepted, `consents` the boxes ticked.
  const launch = (card: ProviderStatus, name: string, tosConsent: boolean, consents: readonly string[]) => {
    track({ name: 'feature_engaged', props: { feature: 'provider_connect_started' } });
    setConnectingProvider(card.provider);
    options.onConnectStart?.();
    startOAuthInThisTab(oauthApi.authorizeUrl(name, { tosConsent, ...offeredConsents(consents) }));
  };

  // The authorization of `name`. For the card's own provider an app of the
  // athlete's own comes first when no app of the server's can authorize it,
  // then the notice it owes, so the athlete accepts the notice right before
  // the authorization it covers.
  const authorize = (card: ProviderStatus, name: string, consents: readonly string[]) => {
    if (name === card.provider) {
      const devPortalUrl = ownAppDevPortal(name);
      if (card.own_app_required && devPortalUrl) {
        open({ ownApp: { card, devPortalUrl, consents } });
        return;
      }
      if (noticeRequired(card.provider, card.consent_required)) {
        open({ notice: { card, consents } });
        return;
      }
    }
    launch(card, name, false, consents);
  };

  const openSignIn = (signIn: SignInStep) => open({ signIn });

  const openHistorySignIn = (card: ProviderStatus) => {
    const target = connectPlan(card).history.signIn;
    if (!target) return;
    openSignIn({ target, consentRequired: card.consent_required ?? false, historyMode: true, fallback: null, offer: null });
  };

  const openKeyForm = (card: ProviderStatus) =>
    open({
      keyForm: {
        card,
        offersAuthorize: false,
        replacesAuthorization: intervalsKeyReplacesAuthorization(card),
        consents: [],
      },
    });

  // The card's connect by its plan's primary way in, carrying the boxes
  // ticked before it (`consents`), or the boxes its sign-in asks (`offer`).
  const startConnect = (card: ProviderStatus, consents: readonly string[], offer: ConnectConsentOffer | null) =>
    followConnectPlan(card, {
      authorize: (name) => authorize(card, name, consents),
      // Only the sign-in a card's own plan opens falls back to its OAuth: one
      // a refused grant opened would bounce the athlete between the two.
      signIn: (target) =>
        openSignIn({
          target,
          consentRequired: card.consent_required ?? false,
          historyMode: false,
          fallback: oauthFallbackTarget(card),
          offer,
        }),
      // Intervals.icu's dialog: the authorization first while the server
      // offers it, the key form one tap away; the key form alone otherwise,
      // and always on a coach screen.
      intervalsDialog: (dialog) =>
        open({ keyForm: { ...dialog, card, offersAuthorize: dialog.offersAuthorize && !coachKey, consents } }),
      none: () => options.onConnectsItself?.(),
    });

  const connect = (card: ProviderStatus) => {
    if (offersCoachKey(card, coachKey)) {
      openKeyForm(card);
      return;
    }
    const status = cardStatus(card);
    // A connected WHOOP owing its owner authorization authorizes again.
    if (status === 'authorize_owed') {
      authorize(card, card.provider, []);
      return;
    }
    if (status === 'history_needed') {
      openHistorySignIn(card);
      return;
    }
    if (status !== 'connect' && status !== 'reconnect') return;
    // A connect asks the boxes the server serves on the card as not given
    // yet (Garmin's two, a relay's Garmin AI use): inside the sign-in it
    // opens, or in a dialog before it leaves for an authorization, whose
    // Continue starts it with the boxes ticked, or none. The server serves
    // none on a reconnect, so it asks nothing.
    const ask = connectConsentAsk(card, audience);
    if (ask?.place === 'dialog') {
      open({ consents: { card, offer: ask.offer } });
      return;
    }
    startConnect(card, [], ask?.offer ?? null);
  };

  // The name a card shows for the provider a connect launched. The server
  // withholds the raw card of a backend a sign-in mirrors (native `garmin`),
  // so that backend is matched through the card's `connected_backend`; native
  // `strava` reads as the Strava card's label, a backend no card serves by
  // the brand table's name for its id.
  const nameFor = (provider: string, served: readonly ProviderStatus[]) => {
    if (provider === 'strava') return t('shell.sciotteTargetStrava');
    const card = served.find((c) => c.provider === provider || c.connected_backend === provider);
    return card?.display_name ?? providerName(provider);
  };

  // The grant (by its result's timestamp) whose history sign-in was already
  // opened, so a later read does not reopen it while the result stays fresh.
  const chainedGrant = useRef<number | null>(null);

  // The result a connect came back with (`settleOAuthReturn`), read against
  // the cards as they are now. A grant reloads the onboarding status and,
  // when its card still needs its history (Garmin's API pushes only what
  // comes after it), opens the sign-in that copies it, once (carnet#1472). A
  // refusal is answered here: Strava's, and Garmin's while the seats are out,
  // by the account sign-in (`refusalAnswer`); any other by the surface.
  const answerResult = (served: readonly ProviderStatus[]) => {
    const result = freshResult();
    if (!result) return;
    if (result.success) {
      if (options.onGranted) {
        forgetResult();
        options.onGranted(nameFor(result.provider, served));
      }
      void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.user.onboardingStatus() });
      if (chainedGrant.current === result.timestamp) return;
      const chained = historySignInAfterGrant(result, served);
      if (!chained) return;
      chainedGrant.current = result.timestamp;
      openSignIn({
        target: chained.target,
        consentRequired: chained.card.consent_required ?? false,
        historyMode: true,
        fallback: null,
        offer: null,
      });
      return;
    }
    forgetResult();
    // The account belonged to a deleted Dravr account: the callback page
    // worded it and offered to start fresh. Another way in to the same
    // account would only be refused the same way.
    if (result.tombstoned) return;
    const answer = refusalAnswer(result, served);
    if (answer?.kind === 'sign_in') {
      // The dialog before the refused authorization asked its boxes, and its
      // start recorded the ticks: the sign-in asks nothing again.
      openSignIn({
        target: answer.target,
        consentRequired: answer.card?.consent_required ?? false,
        historyMode: false,
        fallback: null,
        offer: null,
      });
      return;
    }
    options.onRefused?.({
      name: nameFor(result.provider, served),
      returnedTo: answer?.kind === 'retry' ? answer.card : null,
    });
  };

  // The listeners below outlive renders; they read the latest cards and
  // callbacks through this ref rather than re-subscribing on every one.
  const latest = useRef({ answerResult, cards, reloadCards: options.reloadCards });
  latest.current = { answerResult, cards, reloadCards: options.reloadCards };

  // Read once as the surface opens on a connect's return, once the cards
  // have answered so the result names the provider by its card.
  const readOnOpen = useRef(false);
  useEffect(() => {
    if (readOnOpen.current || !cardsLoaded) return;
    readOnOpen.current = true;
    latest.current.answerResult(latest.current.cards);
  }, [cardsLoaded]);

  // A connect finished in another tab — the fallback's authorization runs in
  // a new one (carnet#1667) — reaches this one as a storage event, or when
  // the athlete comes back to it: the cards reload first, then the answer.
  // One reread at a time: a storage event and the focus that often follows it
  // would otherwise reload the cards twice for the same result.
  const rereading = useRef(false);
  useEffect(() => {
    const reread = () => {
      if (rereading.current || !freshResult()) return;
      rereading.current = true;
      void latest.current
        .reloadCards()
        .then((served) => latest.current.answerResult(served))
        .finally(() => {
          rereading.current = false;
        });
    };
    const onStorage = (event: StorageEvent) => {
      if (event.key === OAUTH_RESULT_KEY && event.newValue) reread();
    };
    window.addEventListener('storage', onStorage);
    window.addEventListener('focus', reread);
    document.addEventListener('visibilitychange', reread);
    return () => {
      window.removeEventListener('storage', onStorage);
      window.removeEventListener('focus', reread);
      document.removeEventListener('visibilitychange', reread);
    };
  }, []);

  const actions: ConnectStepActions = {
    closeSignIn: () => close('signIn'),
    signInLanded: () => landed('signIn'),
    // A sign-in that could not complete hands over to the card's OAuth
    // (carnet#1477), a reconnect's too (carnet#1667): the window closes and
    // the authorization opens in a new tab, so this one stays where it was;
    // the grant comes back through the storage event above.
    fallBackToOAuth: (target, consents) => {
      close('signIn');
      track({ name: 'feature_engaged', props: { feature: 'provider_connect_started' } });
      options.onConnectStart?.();
      startOAuthInNewTab(oauthApi.authorizeUrl(target, { signInBlocked: true, ...offeredConsents(consents) }));
    },
    cancelConsents: () => close('consents'),
    continueConsents: (keys) => {
      const step = steps.consents;
      close('consents');
      if (step) startConnect(step.card, keys, null);
    },
    cancelNotice: () => close('notice'),
    acceptNotice: () => {
      const step = steps.notice;
      close('notice');
      if (step) launch(step.card, step.card.provider, true, step.consents);
    },
    closeOwnApp: () => close('ownApp'),
    // The app is saved: the authorization goes on, past the setup, to the
    // notice when it is owed.
    ownAppSaved: () => {
      const step = steps.ownApp;
      close('ownApp');
      if (step) authorize({ ...step.card, own_app_required: false }, step.card.provider, step.consents);
    },
    closeKeyForm: () => close('keyForm'),
    authorizeIntervals: () => {
      const step = steps.keyForm;
      close('keyForm');
      if (step) launch(step.card, 'intervals_icu', false, step.consents);
    },
    keyLinked: () => landed('keyForm'),
  };

  return {
    connect,
    openHistorySignIn,
    openKeyForm,
    connectingProvider,
    dialogs: { cards, steps, actions },
  };
}

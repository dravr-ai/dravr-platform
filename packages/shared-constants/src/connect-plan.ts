// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: What a provider card offers — how it connects or reconnects, and the sign-in its history needs
// ABOUTME: The one decision the web renders from and dravr-ios's ConnectPlan.swift ports, so the clients cannot disagree on a tap, a pill or a refused grant

import type { ExtendedProviderStatus, HistoryState, SciotteTarget } from '@pierre/shared-types';
import {
  SCIOTTE_LOGIN_PRESETS,
  cardHistoryState,
  intervalsConnectPath,
  sciotteTargetForBackend,
  syncAuthorizationOwed,
  type IntervalsConnectPath,
} from './providers';

/** The fields of a provider card the connect plan reads. */
export type ConnectPlanCard = Pick<
  ExtendedProviderStatus,
  | 'provider'
  | 'connected'
  | 'connected_backend'
  | 'connection_type'
  | 'needs_reauth'
  | 'requires_oauth'
  | 'own_app_required'
  | 'consent_required'
  | 'recommended_backend'
  | 'seats_left'
  | 'history'
>;

/**
 * How a card connects, or reconnects:
 * - `oauth`: the provider's own authorization, named by the provider the
 *   authorize route takes (`garmin`, `strava`, `whoop`…), never a card's
 *   `sciotte_*` key.
 * - `sign_in`: the provider's own account sign-in, for `target`.
 * - `intervals`: the Intervals.icu dialog, along `path`.
 * - `none`: a card that connects without the athlete (the synthetic provider).
 *
 * A notice owed first, an own-app setup and a coach's delegation stay with the
 * caller, which checks them before following the plan.
 */
type ConnectPrimary =
  | { kind: 'oauth'; provider: string }
  | { kind: 'sign_in'; target: SciotteTarget }
  | { kind: 'intervals'; path: IntervalsConnectPath }
  | { kind: 'none' };

/** What a provider card offers. */
interface ConnectPlan {
  primary: ConnectPrimary;
  /**
   * The card's history: its state, and the account sign-in that brings it
   * in while it is still `needed` (`null` otherwise). A
   * Garmin grant receives only what the athlete records after connecting,
   * so that sign-in follows the grant at once (carnet#1472).
   */
  history: { state: HistoryState; signIn: SciotteTarget | null };
}

/**
 * How a card whose provider has both an authorization and an account sign-in
 * (the Strava `sciotte` card and the Garmin `sciotte_garmin` card) connects.
 *
 * A reconnect signs in, whichever backend the card is connected through: a
 * dead OAuth grant reconnects only through the hosted sign-in, as a dead
 * session does (carnet#1494). A new connection follows the server's
 * recommendation: its authorization only while the admin puts the OAuth
 * first and a seat is free, its sign-in otherwise.
 */
function dualBackendPrimary(card: ConnectPlanCard, target: SciotteTarget): ConnectPrimary {
  if (card.connected && card.needs_reauth) return { kind: 'sign_in', target };
  return card.recommended_backend === 'oauth' ? { kind: 'oauth', provider: target } : { kind: 'sign_in', target };
}

/** The targets whose card has an authorization beside its sign-in. */
const DUAL_BACKEND_TARGETS: ReadonlySet<SciotteTarget> = new Set<SciotteTarget>(['strava', 'garmin']);

function connectPrimary(card: ConnectPlanCard): ConnectPrimary {
  const target = sciotteTargetForBackend(card.provider);
  if (target && DUAL_BACKEND_TARGETS.has(target)) return dualBackendPrimary(card, target);
  if (target) return { kind: 'sign_in', target };
  if (card.provider === 'intervals_icu') return { kind: 'intervals', path: intervalsConnectPath(card) };
  if (card.requires_oauth) return { kind: 'oauth', provider: card.provider };
  return { kind: 'none' };
}

/**
 * The account sign-in that brings a connected card's history in: offered
 * while that history is `needed`, for the target the server names.
 */
function historySignIn(card: ConnectPlanCard, state: HistoryState): SciotteTarget | null {
  if (state !== 'needed') return null;
  const signIn = card.history?.sign_in_target;
  return signIn ? sciotteTargetForBackend(signIn) : null;
}

/** What `card` offers: how it connects or reconnects, and the sign-in its history needs. */
export function connectPlan(card: ConnectPlanCard): ConnectPlan {
  const state = cardHistoryState(card);
  return {
    primary: connectPrimary(card),
    history: { state, signIn: historySignIn(card, state) },
  };
}

/**
 * What a card shows, the first match winning:
 * - `authorize_owed`: connected, but sync waits on a notice (WHOOP's owner authorization).
 * - `reconnect`: connected, and its serving connection is no longer usable.
 * - `history_*`: a connected card's history state, when it has one.
 * - `connected`, else `connect`.
 */
export type CardStatus =
  | 'authorize_owed'
  | 'reconnect'
  | 'history_needed'
  | 'history_imported'
  | 'connected'
  | 'connect';

/** What `card` shows, in the order {@link CardStatus} lists. */
export function cardStatus(card: ConnectPlanCard): CardStatus {
  if (syncAuthorizationOwed(card.provider, card.connected, card.consent_required)) return 'authorize_owed';
  if (card.connected && card.needs_reauth) return 'reconnect';
  const state = cardHistoryState(card);
  if (state !== 'not_applicable') return `history_${state}`;
  return card.connected ? 'connected' : 'connect';
}

/**
 * The card a user-facing provider slug names: `garmin`, `strava`, `coros` and
 * `trainingpeaks` name the card of their sign-in backend (`sciotte_garmin`,
 * `sciotte`…); any other slug is a card key itself.
 */
export function cardForSlug<T extends Pick<ExtendedProviderStatus, 'provider'>>(
  slug: string,
  cards: readonly T[],
): T | undefined {
  const preset = (SCIOTTE_LOGIN_PRESETS as Record<string, { backend: string } | undefined>)[slug];
  const key = preset ? preset.backend : slug;
  return cards.find((card) => card.provider === key);
}

/**
 * The account sign-in a refused authorization of `provider` opens instead of
 * an error, or `null`. Only Strava falls back to it; a refused Garmin grant
 * returns to its card with a retry ({@link refusalReturnsToCard}).
 */
export function credentialFallbackOnRefusal(provider: string): SciotteTarget | null {
  return provider === 'strava' ? 'strava' : null;
}

/**
 * The prefix of a calendar connect's `provider` on its return
 * (`calendar_google`): a calendar is not a fitness provider, and its return
 * settles in Settings → Agendas, refused or not (carnet#2035).
 */
export const CALENDAR_SOURCE_PROVIDER_PREFIX = 'calendar_' as const;

/**
 * Whether a refused authorization of `provider`, started from a card, goes
 * straight back to that card: Strava's opens its sign-in, Garmin's shows the
 * card's "try again". Any other refusal stays on the callback page, which
 * gives its reason.
 */
export function refusalReturnsToCard(provider: string): boolean {
  return provider === 'strava' || provider === 'garmin' || provider.startsWith(CALENDAR_SOURCE_PROVIDER_PREFIX);
}

/**
 * `details.reason` of an authorization start refused because the provider's
 * OAuth seats are gone, and the `error` its return carries (mirrors the
 * server's `NO_SEAT_REASON`).
 */
export const OAUTH_NO_SEAT = 'no_seat' as const;

/**
 * The provider whose OAuth a failed account sign-in on `card` falls back to,
 * or `null` (carnet#1477): a card whose account sign-in goes first while an
 * OAuth seat is free — `recommended_backend` `mirror` with `seats_left` above
 * zero — that is not yet connected, or asks for a reconnect. A reconnect signs
 * in first (carnet#1494) but falls back like a new connection when that
 * sign-in cannot complete, a provider challenge above all (carnet#1667).
 * With the pool full there is no OAuth to fall back to, and a connected card
 * that needs no reconnect (a history copy) never falls back.
 */
export function oauthFallbackTarget(
  card: Pick<ConnectPlanCard, 'provider' | 'connected' | 'needs_reauth' | 'recommended_backend' | 'seats_left'>,
): SciotteTarget | null {
  const settled = card.connected && !card.needs_reauth;
  if (settled || card.recommended_backend !== 'mirror' || !card.seats_left || card.seats_left <= 0) {
    return null;
  }
  const target = sciotteTargetForBackend(card.provider);
  return target && DUAL_BACKEND_TARGETS.has(target) ? target : null;
}

/**
 * A browser the Dravr sign-in extension can be added to: desktop Chrome (and
 * the Chromium browsers that install from the Chrome Web Store under Chrome's
 * user agent), desktop Edge, desktop Firefox. Names a key of the browser
 * sign-in catalog's `extension_store_urls`.
 */
export type SigninExtensionBrowser = 'chrome' | 'edge' | 'firefox';

/**
 * The browser `userAgent` names, when the extension can be added to it, or
 * `null`: a phone or a tablet (no extension store), Safari, Opera (no Chrome
 * Web Store of its own), or a browser this does not recognise.
 *
 * The hosted sign-in pages the server renders cannot import this package, so
 * their script repeats the rule (`browserKind` in
 * `crates/pierre-routes-auth/templates/signin_extension.js`); keep the two
 * alike.
 */
export function signinExtensionBrowser(userAgent: string): SigninExtensionBrowser | null {
  if (/Android|iPhone|iPad|iPod|Mobile/i.test(userAgent)) return null;
  if (/\bEdg\//.test(userAgent)) return 'edge';
  if (/\bFirefox\//.test(userAgent)) return 'firefox';
  if (/\b(?:OPR|Opera)\//.test(userAgent)) return null;
  if (/\bChrome\//.test(userAgent)) return 'chrome';
  return null;
}

/**
 * Whether `userAgent` is an iPhone or iPad, where the Dravr app signs in on a
 * provider's own page: phones never get the extension, so after a failed
 * sign-in the app is the way in on this device, for the athlete who has it
 * (carnet#2065); the extension on a computer is named first (carnet#2192).
 * iPadOS Safari presents as a Mac by default, so a "Macintosh" agent on a
 * touch screen (`maxTouchPoints` over 1, which no Mac reports) is an iPad.
 *
 * The hosted pages repeat the rule (`appDevice` in
 * `crates/pierre-routes-auth/templates/signin_extension.js`); keep the two
 * alike.
 */
export function dravrAppDevice(userAgent: string, maxTouchPoints = 0): boolean {
  return /iPhone|iPad|iPod/i.test(userAgent) || (/Macintosh/i.test(userAgent) && maxTouchPoints > 1);
}

/**
 * The link that opens the Dravr app's own sign-in for `target`: the app's
 * `ConnectLink` takes the provider key the sign-in routes use.
 */
export function dravrAppConnectLink(target: SciotteTarget): string {
  return `dravr://connect/${target}`;
}

/**
 * The extension step a failed account sign-in offers, between the
 * credentials and the card's OAuth (JF 2026-12-03, carnet#1617):
 * - `run`: the extension is installed and not yet tried in this sign-in, so
 *   the sign-in runs on the provider's own page, in this browser;
 * - `install`: it is not installed, and this browser can add it from its
 *   store;
 * - `null`: no step. The extension was tried already (a failed run is never
 *   offered again), and the card's OAuth (or the retry) is the next step; or
 *   this browser cannot have it, and the window says how to use it on a
 *   computer ahead of them (carnet#2192).
 */
export type SignInExtensionStep = 'run' | 'install' | null;

/** The extension step a failed sign-in offers, from what the client knows. */
export function signInExtensionStep(state: {
  installed: boolean;
  tried: boolean;
  browser: SigninExtensionBrowser | null;
}): SignInExtensionStep {
  if (state.tried) return null;
  if (state.installed) return 'run';
  return state.browser ? 'install' : null;
}


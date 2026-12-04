// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Which consents a card's connect still offers and where they are asked: inside its sign-in, or in a dialog before a redirect
// ABOUTME: The server decides which boxes a card's connect offers (its `connect_consents`); the web only words and places them

import {
  connectCardName,
  connectConsentBoxes,
  connectConsentCopy,
  type ConnectConsent,
  type ConnectConsentCopy,
} from '@pierre/shared-constants';
import { connectAction } from '@pierre/ui-logic';
import type { ProviderStatus } from '../services/api';

/**
 * Who the boxes speak to: the athlete about their own data, or a coach
 * linking a coaching platform, whose box covers their own workouts and not
 * those of the athletes they coach (carnet#1953).
 */
export type ConsentAudience = 'athlete' | 'coach';

/** The boxes one connect offers, with the words around them. */
export interface ConnectConsentOffer {
  consents: readonly ConnectConsent[];
  copy: ConnectConsentCopy;
  /** The tapped card's name, for the copy's `{{provider}}`. */
  providerName: string;
  audience: ConsentAudience;
}

/**
 * Where a connect asks its boxes:
 * - `sign_in`: inside the account sign-in it opens, under the provider's
 *   required notice when there is one, sent with the login.
 * - `dialog`: in a dialog before it starts, because the connect leaves the
 *   app for an authorization (Garmin, the Strava app, Intervals.icu) or opens
 *   the Intervals.icu dialog, which may lead to that authorization.
 */
export type ConnectConsentPlace = 'sign_in' | 'dialog';

/** The boxes a connect still has to ask, and where. */
export interface ConnectConsentAsk {
  place: ConnectConsentPlace;
  offer: ConnectConsentOffer;
}

/**
 * The boxes a connect of `card` still offers, as the server serves them in
 * the card's `connect_consents` (`connectConsentBoxes`). The server serves
 * none for a connected card, so a reconnect asks nothing, and none already
 * given; a card without `connect_consents` offers no box.
 */
export function pendingConnectConsents(card: ProviderStatus): readonly ConnectConsent[] {
  return card.connect_consents ? connectConsentBoxes(card.connect_consents) : [];
}

/**
 * The boxes a connect of `card` still offers, worded for the served offer
 * (a relay's copy when it is a relay's) and the audience, or `null` when it
 * offers none ({@link pendingConnectConsents}).
 */
function connectConsentOffer(card: ProviderStatus, audience: ConsentAudience): ConnectConsentOffer | null {
  const consents = pendingConnectConsents(card);
  if (consents.length === 0) return null;
  return {
    consents,
    copy: connectConsentCopy(card.connect_consents?.as_relay === true),
    providerName: connectCardName(card),
    audience,
  };
}

/**
 * What a tap on `card` asks before or during its connect, or `null` when it
 * asks nothing. A connect that opens the account sign-in asks inside it, so
 * the provider's required notice comes first and the optional boxes after,
 * as on the hosted sign-in; any other connect asks in a dialog before it
 * starts.
 */
export function connectConsentAsk(card: ProviderStatus, audience: ConsentAudience): ConnectConsentAsk | null {
  const offer = connectConsentOffer(card, audience);
  if (!offer) return null;
  return { place: connectAction(card).kind === 'sign_in' ? 'sign_in' : 'dialog', offer };
}

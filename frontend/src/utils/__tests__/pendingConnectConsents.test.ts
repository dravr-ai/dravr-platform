// ABOUTME: Tests the consents a card's connect offers as the server serves them (`connect_consents`), and where they are asked (carnet#1953)
// ABOUTME: Covers a card serving none asking nothing, only the served keys shown, the relay copy chosen by `as_relay`, and the sign-in or dialog placement
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, expect, it } from 'vitest';
import {
  GARMIN_AI_CONSENT,
  GARMIN_CONSENT_KEYS,
  GARMIN_PRIVACY_URL,
  GARMIN_RELAY_CONSENT_KEYS,
  GARMIN_WORKOUT_TRANSFER_CONSENT,
} from '@pierre/shared-constants';
import type { ConnectConsents, ExtendedProviderStatus } from '@pierre/shared-types';
import { connectConsentAsk, pendingConnectConsents } from '../pendingConnectConsents';

/** Garmin's own two boxes, as the server serves them on a Garmin card that owes both. */
const GARMIN_OFFER: ConnectConsents = { keys: [GARMIN_AI_CONSENT, GARMIN_WORKOUT_TRANSFER_CONSENT], as_relay: false };
/** The Garmin AI box alone, worded for the relay, as the server serves it on a relay of Garmin recordings. */
const RELAY_OFFER: ConnectConsents = { keys: [GARMIN_AI_CONSENT], as_relay: true };

function card(provider: string, display_name: string, extra: Partial<ExtendedProviderStatus> = {}): ExtendedProviderStatus {
  return {
    provider,
    display_name,
    description: '',
    requires_oauth: true,
    connected: false,
    needs_reauth: false,
    capabilities: [],
    own_app_required: false,
    consent_required: false,
    ...extra,
  } as ExtendedProviderStatus;
}

const garmin = (extra: Partial<ExtendedProviderStatus> = {}) =>
  card('sciotte_garmin', 'Garmin', { recommended_backend: 'mirror', connect_consents: GARMIN_OFFER, ...extra });
const strava = (extra: Partial<ExtendedProviderStatus> = {}) =>
  card('sciotte', 'Strava', { recommended_backend: 'mirror', connect_consents: RELAY_OFFER, ...extra });
const intervals = (extra: Partial<ExtendedProviderStatus> = {}) =>
  card('intervals_icu', 'Intervals.icu', { connect_consents: RELAY_OFFER, ...extra });
const trainingpeaks = card('sciotte_trainingpeaks', 'TrainingPeaks', {
  requires_oauth: false,
  connect_consents: RELAY_OFFER,
});

const keys = (consents: readonly { key: string }[]) => consents.map((consent) => consent.key);

describe('pendingConnectConsents', () => {
  it("offers a relay's served Garmin AI box under Garmin's own label, with the relay's hint", () => {
    expect(pendingConnectConsents(strava())).toEqual([
      { key: GARMIN_AI_CONSENT, labelKey: GARMIN_CONSENT_KEYS.aiLabel, hintKey: GARMIN_RELAY_CONSENT_KEYS.aiHint },
    ]);
  });

  it("offers Garmin's own boxes, the transfer linking Garmin's privacy policy", () => {
    const boxes = pendingConnectConsents(garmin());
    expect(keys(boxes)).toEqual([GARMIN_AI_CONSENT, GARMIN_WORKOUT_TRANSFER_CONSENT]);
    expect(boxes[0].hintKey).toBe(GARMIN_CONSENT_KEYS.aiHint);
    expect(boxes[1].linkUrl).toBe(GARMIN_PRIVACY_URL);
  });

  it('shows only the keys the server serves', () => {
    const transferOwed = garmin({ connect_consents: { keys: [GARMIN_WORKOUT_TRANSFER_CONSENT], as_relay: false } });
    expect(keys(pendingConnectConsents(transferOwed))).toEqual([GARMIN_WORKOUT_TRANSFER_CONSENT]);

    const aiOwed = garmin({ connect_consents: { keys: [GARMIN_AI_CONSENT], as_relay: false } });
    expect(keys(pendingConnectConsents(aiOwed))).toEqual([GARMIN_AI_CONSENT]);
  });

  it('renders the served answer as it is, never second-guessing it from the consent state on the card', () => {
    // The server decides what is still owed; a card's own consent fields never filter its served boxes.
    const served = garmin({ ai_consent: true, transfer_consent: true });
    expect(keys(pendingConnectConsents(served))).toEqual([GARMIN_AI_CONSENT, GARMIN_WORKOUT_TRANSFER_CONSENT]);
  });

  it('offers nothing on a card the server serves no `connect_consents` on', () => {
    // Every consent given, a reconnect, or a card whose connect offers no box: the server serves none.
    expect(pendingConnectConsents(strava({ connect_consents: undefined }))).toEqual([]);
    expect(pendingConnectConsents(garmin({ connect_consents: undefined }))).toEqual([]);
    expect(pendingConnectConsents(card('whoop', 'WHOOP'))).toEqual([]);
  });

  it('drops a served key the web cannot word', () => {
    const unknown = garmin({ connect_consents: { keys: ['not_a_consent', GARMIN_AI_CONSENT], as_relay: false } });
    expect(keys(pendingConnectConsents(unknown))).toEqual([GARMIN_AI_CONSENT]);
    const none = garmin({ connect_consents: { keys: ['not_a_consent'], as_relay: false } });
    expect(pendingConnectConsents(none)).toEqual([]);
  });
});

describe('connectConsentAsk', () => {
  it('asks inside the account sign-in a connect opens, worded for the tapped relay', () => {
    expect(connectConsentAsk(strava(), 'athlete')).toEqual({
      place: 'sign_in',
      offer: {
        consents: expect.any(Array),
        copy: expect.objectContaining({ titleKey: GARMIN_RELAY_CONSENT_KEYS.title }),
        providerName: 'Strava',
        audience: 'athlete',
      },
    });
    expect(connectConsentAsk(trainingpeaks, 'athlete')).toMatchObject({
      place: 'sign_in',
      offer: { providerName: 'TrainingPeaks' },
    });
    expect(connectConsentAsk(garmin(), 'athlete')).toMatchObject({
      place: 'sign_in',
      offer: { copy: expect.objectContaining({ titleKey: GARMIN_CONSENT_KEYS.title }) },
    });
  });

  it("chooses the relay copy by the served `as_relay`, never by the card's provider", () => {
    expect(connectConsentAsk(strava(), 'athlete')?.offer.copy).toEqual({
      titleKey: GARMIN_RELAY_CONSENT_KEYS.title,
      introKey: GARMIN_RELAY_CONSENT_KEYS.intro,
      coachNoteKey: GARMIN_RELAY_CONSENT_KEYS.coachNote,
    });

    const servedAsGarmin = strava({ connect_consents: { keys: [GARMIN_AI_CONSENT], as_relay: false } });
    const asGarmin = connectConsentAsk(servedAsGarmin, 'athlete');
    expect(asGarmin?.offer.copy).toEqual({ titleKey: GARMIN_CONSENT_KEYS.title, introKey: GARMIN_CONSENT_KEYS.intro });
    expect(asGarmin?.offer.consents[0].hintKey).toBe(GARMIN_CONSENT_KEYS.aiHint);

    const servedAsRelay = garmin({ connect_consents: RELAY_OFFER });
    expect(connectConsentAsk(servedAsRelay, 'athlete')?.offer.copy.titleKey).toBe(GARMIN_RELAY_CONSENT_KEYS.title);
  });

  it('asks in a dialog before a connect that leaves for an authorization or opens the Intervals.icu dialog', () => {
    const stravaApp = strava({ recommended_backend: 'oauth' });
    const garminApi = garmin({ recommended_backend: 'oauth' });

    expect(connectConsentAsk(stravaApp, 'athlete')?.place).toBe('dialog');
    expect(connectConsentAsk(garminApi, 'athlete')?.place).toBe('dialog');
    expect(connectConsentAsk(intervals(), 'coach')).toMatchObject({
      place: 'dialog',
      offer: { providerName: 'Intervals.icu', audience: 'coach' },
    });
  });

  it('asks nothing when the card serves no box, or only boxes the web cannot word', () => {
    // Every consent given, or a reconnect: the server serves no `connect_consents`.
    expect(connectConsentAsk(strava({ connect_consents: undefined }), 'athlete')).toBeNull();
    const dead = intervals({ connected: true, needs_reauth: true, connection_type: 'oauth', connect_consents: undefined });
    expect(connectConsentAsk(dead, 'athlete')).toBeNull();

    const unworded = intervals({ connect_consents: { keys: ['not_a_consent'], as_relay: true } });
    expect(connectConsentAsk(unworded, 'athlete')).toBeNull();
  });
});

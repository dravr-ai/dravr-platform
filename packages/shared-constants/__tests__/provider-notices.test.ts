// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Proves each provider notice both clients show reads as keys the en catalogue carries, in five locales
// ABOUTME: And that a notice is asked for only when the card says so and a notice exists for that provider; a connect's offered boxes too

import { describe, it, expect } from 'vitest';
import en from '../../i18n/src/locales/en/translation.json';
import fr from '../../i18n/src/locales/fr/translation.json';
import es from '../../i18n/src/locales/es/translation.json';
import de from '../../i18n/src/locales/de/translation.json';
import pt from '../../i18n/src/locales/pt/translation.json';
import {
  AI_CONSENT_KEYS,
  GARMIN_CONSENT_KEYS,
  GARMIN_PRIVACY_URL,
  GARMIN_RELAY_CONSENT_KEYS,
  PROVIDER_NOTICES,
  TRANSFER_CONSENT_KEYS,
  aiConsentCards,
  aiConsentRelayNames,
  connectConsentBoxes,
  connectConsentCopy,
  connectConsentsFor,
  noticeRequired,
  providerCardName,
  syncAuthorizationOwed,
  transferConsentCards,
} from '../src/providers';

function lookup(catalogue: unknown, key: string): unknown {
  return key.split('.').reduce<unknown>(
    (node, part) => (node && typeof node === 'object' ? (node as Record<string, unknown>)[part] : undefined),
    catalogue,
  );
}

describe('provider notices', () => {
  it('names the three providers the server asks a notice for', () => {
    expect(Object.keys(PROVIDER_NOTICES).sort()).toEqual(['sciotte_coros', 'sciotte_trainingpeaks', 'whoop']);
  });

  it('reads every notice as text in all five locales', () => {
    for (const [provider, notice] of Object.entries(PROVIDER_NOTICES)) {
      for (const [locale, catalogue] of Object.entries({ en, fr, es, de, pt })) {
        for (const key of [notice.titleKey, notice.bodyKey, notice.consentKey]) {
          const text = lookup(catalogue, key);
          expect(typeof text, `${provider} ${locale} ${key}`).toBe('string');
          expect((text as string).length, `${provider} ${locale} ${key}`).toBeGreaterThan(10);
        }
      }
    }
  });

  it("states WHOOP's owner authorization and the EU basis", () => {
    expect(lookup(en, PROVIDER_NOTICES.whoop.consentKey)).toBe(
      'As the owner of this data, I authorize Dravr to store my WHOOP measurements, compute training metrics from them, and provide them to my AI agent. I can revoke this at any time.',
    );
    expect(lookup(en, PROVIDER_NOTICES.whoop.bodyKey)).toContain('GDPR Article 20 and the EU Data Act');
  });

  it('asks only when the card says so and a notice exists', () => {
    expect(noticeRequired('whoop', true)).toBe(true);
    expect(noticeRequired('whoop', false)).toBe(false);
    expect(noticeRequired('whoop', undefined)).toBe(false);
    expect(noticeRequired('strava', true)).toBe(false);
  });

  it('flags a connected WHOOP that owes its notice, and nothing else', () => {
    expect(syncAuthorizationOwed('whoop', true, true)).toBe(true);
    expect(syncAuthorizationOwed('whoop', false, true)).toBe(false);
    expect(syncAuthorizationOwed('whoop', true, false)).toBe(false);
    // TrainingPeaks' notice guards the login, not what sync keeps.
    expect(syncAuthorizationOwed('sciotte_trainingpeaks', true, true)).toBe(false);
  });

  it('names the authorization a connected WHOOP asks for', () => {
    expect(lookup(en, 'providers.authorizeToKeepSyncing')).toBe('Authorize {{provider}} to keep syncing');
    for (const catalogue of [fr, es, de, pt]) {
      expect(lookup(catalogue, 'providers.authorizeToKeepSyncing')).toContain('{{provider}}');
      expect(typeof lookup(catalogue, 'providers.authorizeAction')).toBe('string');
    }
  });

  it('reads every AI-consent control as text in all five locales', () => {
    const interpolated = new Set<string>([
      AI_CONSENT_KEYS.label,
      AI_CONSENT_KEYS.withdrawn,
      AI_CONSENT_KEYS.allowed,
      AI_CONSENT_KEYS.relayedThrough,
    ]);
    for (const [locale, catalogue] of Object.entries({ en, fr, es, de, pt })) {
      for (const key of Object.values(AI_CONSENT_KEYS)) {
        const text = lookup(catalogue, key);
        expect(typeof text, `${locale} ${key}`).toBe('string');
        if (interpolated.has(key)) {
          expect(text as string, `${locale} ${key}`).toContain('{{provider}}');
        }
      }
      expect(lookup(catalogue, AI_CONSENT_KEYS.relayedThrough) as string, locale).toContain('{{relays}}');
    }
  });

  it('says a first allow without "again", and names the relays a switch is shown for (carnet#1953)', () => {
    expect(lookup(en, AI_CONSENT_KEYS.allowed)).toBe('AI use allowed. Your agent reads {{provider}} data from now on.');
    expect(lookup(en, AI_CONSENT_KEYS.relayedThrough)).toBe(
      'Covers the {{provider}} workouts that reach Dravr through {{relays}}.',
    );
  });

  it('lists only connected providers whose card carries an AI consent', () => {
    const cards = [
      { provider: 'whoop', connected: true, ai_consent: true },
      { provider: 'whoop_withdrawn', connected: true, ai_consent: false },
      { provider: 'whoop_disconnected', connected: false, ai_consent: true },
      { provider: 'strava', connected: true },
    ];
    expect(aiConsentCards(cards).map((card) => card.provider)).toEqual(['whoop', 'whoop_withdrawn']);
  });

  it('lists a provider a connected backend relays, though it is not connected (carnet#1953)', () => {
    const cards = [
      { provider: 'sciotte_garmin', connected: false, ai_consent: false, relayed_by: ['intervals_icu'] },
      { provider: 'garmin_unrelayed', connected: false, ai_consent: false },
      { provider: 'garmin_empty_relay', connected: false, ai_consent: false, relayed_by: [] },
      { provider: 'relayed_no_consent', connected: false, relayed_by: ['strava'] },
    ];
    expect(aiConsentCards(cards).map((card) => card.provider)).toEqual(['sciotte_garmin']);
  });

  it('names a provider by its own card, else by its brand', () => {
    const cards = [{ provider: 'sciotte', display_name: 'Strava' }];
    expect(providerCardName('sciotte', cards)).toBe('Strava');
    expect(providerCardName('intervals_icu', cards)).toBe('Intervals.icu');
    expect(providerCardName('nolio', [])).toBe('Nolio');
  });

  it('names each relay once, as its card does: the sign-in and the authorization both read Strava', () => {
    const cards = [
      { provider: 'sciotte', display_name: 'Strava' },
      { provider: 'strava', display_name: 'Strava' },
    ];
    expect(aiConsentRelayNames(['sciotte', 'strava', 'intervals_icu'], cards)).toEqual(['Strava', 'Intervals.icu']);
    expect(aiConsentRelayNames([], cards)).toEqual([]);
  });
});

describe('Garmin connect consents (carnet#1157, carnet#1390, carnet#1953)', () => {
  const RELAY_BOX = { key: 'garmin', labelKey: GARMIN_CONSENT_KEYS.aiLabel, hintKey: GARMIN_RELAY_CONSENT_KEYS.aiHint };

  it("lists the phone app's boxes on both Garmin cards, and none elsewhere: no relay's box", () => {
    for (const card of ['sciotte_garmin', 'garmin']) {
      expect(connectConsentsFor(card).map((c) => c.key)).toEqual(['garmin', 'garmin_workout_transfer']);
    }
    for (const card of ['whoop', 'intervals_icu', 'sciotte', 'strava', 'sciotte_trainingpeaks', 'sciotte_coros']) {
      expect(connectConsentsFor(card), card).toEqual([]);
    }
    const transfer = connectConsentsFor('sciotte_garmin')[1];
    expect(transfer.linkUrl).toBe(GARMIN_PRIVACY_URL);
  });

  it("words a served Garmin offer as Garmin's own boxes, keeping only the served keys", () => {
    const both = connectConsentBoxes({ keys: ['garmin', 'garmin_workout_transfer'], as_relay: false });
    expect(both.map((c) => c.key)).toEqual(['garmin', 'garmin_workout_transfer']);
    expect(both[0]).toEqual({ key: 'garmin', labelKey: GARMIN_CONSENT_KEYS.aiLabel, hintKey: GARMIN_CONSENT_KEYS.aiHint });
    expect(both[1].linkUrl).toBe(GARMIN_PRIVACY_URL);

    const transferOnly = connectConsentBoxes({ keys: ['garmin_workout_transfer'], as_relay: false });
    expect(transferOnly.map((c) => c.key)).toEqual(['garmin_workout_transfer']);
    const aiOnly = connectConsentBoxes({ keys: ['garmin'], as_relay: false });
    expect(aiOnly.map((c) => c.key)).toEqual(['garmin']);
  });

  it("keeps the web's order whatever order the keys are served in", () => {
    const boxes = connectConsentBoxes({ keys: ['garmin_workout_transfer', 'garmin'], as_relay: false });
    expect(boxes.map((c) => c.key)).toEqual(['garmin', 'garmin_workout_transfer']);
  });

  it("words a served relay offer as the Garmin AI box alone, under Garmin's own label, never the transfer", () => {
    expect(connectConsentBoxes({ keys: ['garmin'], as_relay: true })).toEqual([RELAY_BOX]);
    expect(connectConsentBoxes({ keys: ['garmin', 'garmin_workout_transfer'], as_relay: true })).toEqual([RELAY_BOX]);
    expect(connectConsentBoxes({ keys: ['garmin'], as_relay: true })[0].linkUrl).toBeUndefined();
  });

  it('drops a served key the web cannot word, and words nothing for no key', () => {
    expect(connectConsentBoxes({ keys: ['sensitive_t2', 'garmin'], as_relay: false }).map((c) => c.key)).toEqual([
      'garmin',
    ]);
    expect(connectConsentBoxes({ keys: ['not_a_consent'], as_relay: true })).toEqual([]);
    expect(connectConsentBoxes({ keys: [], as_relay: false })).toEqual([]);
  });

  it("titles the boxes with Garmin's own copy, or the relay copy with its coach note when the offer is a relay's", () => {
    expect(connectConsentCopy(false)).toEqual({
      titleKey: GARMIN_CONSENT_KEYS.title,
      introKey: GARMIN_CONSENT_KEYS.intro,
    });
    expect(connectConsentCopy(true)).toEqual({
      titleKey: GARMIN_RELAY_CONSENT_KEYS.title,
      introKey: GARMIN_RELAY_CONSENT_KEYS.intro,
      coachNoteKey: GARMIN_RELAY_CONSENT_KEYS.coachNote,
    });
  });

  it('names the relay and what an unticked box leaves out, in English', () => {
    expect(lookup(en, GARMIN_RELAY_CONSENT_KEYS.title)).toBe('Garmin workouts through {{provider}}');
    expect(lookup(en, GARMIN_RELAY_CONSENT_KEYS.intro)).toBe(
      'If you record with a Garmin watch or bike computer, {{provider}} passes those workouts on to Dravr. ' +
        'As with a Garmin connection, Dravr asks for your OK before an AI agent reads them. ' +
        '{{provider}} connects either way.',
    );
    expect(lookup(en, GARMIN_RELAY_CONSENT_KEYS.aiHint)).toBe(
      'Without it, you still see these workouts in Dravr, but your agent leaves them out of its answers. ' +
        'You can change this at any time in Privacy & Data.',
    );
    expect(lookup(en, GARMIN_RELAY_CONSENT_KEYS.coachNote)).toBe(
      'This covers the workouts you record yourself. ' +
        'Each athlete you train gives their own consent in their Privacy & Data settings.',
    );
    expect(lookup(en, 'providers.connectConsent.optional')).toBe('Optional');
  });

  it('names the relay wherever English does, in all five locales', () => {
    for (const key of [GARMIN_RELAY_CONSENT_KEYS.title, GARMIN_RELAY_CONSENT_KEYS.intro]) {
      for (const [locale, catalogue] of Object.entries({ en, fr, es, de, pt })) {
        expect(lookup(catalogue, key) as string, `${locale} ${key}`).toContain('{{provider}}');
      }
    }
  });

  it('reads every box, the Optional marker and the transfer switch as text in all five locales', () => {
    const keys = [
      ...Object.values(GARMIN_CONSENT_KEYS),
      ...Object.values(GARMIN_RELAY_CONSENT_KEYS),
      ...Object.values(TRANSFER_CONSENT_KEYS),
      'providers.connectConsent.optional',
    ];
    for (const [locale, catalogue] of Object.entries({ en, fr, es, de, pt })) {
      for (const key of keys) {
        const text = lookup(catalogue, key);
        expect(typeof text, `${locale} ${key}`).toBe('string');
        expect((text as string).length, `${locale} ${key}`).toBeGreaterThan(3);
      }
    }
  });

  it('lists the transfer switch only for a connected card that carries one', () => {
    const cards = [
      { provider: 'sciotte_garmin', connected: true, transfer_consent: false },
      { provider: 'whoop', connected: true },
      { provider: 'sciotte_garmin', connected: false, transfer_consent: true },
    ];
    expect(transferConsentCards(cards).map((c) => c.provider)).toEqual(['sciotte_garmin']);
  });
});

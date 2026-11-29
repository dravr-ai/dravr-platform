// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins every key the own Plan tab reads through PLAN_SELF_KEYS in all five platform locale catalogues
// ABOUTME: check-i18n-keys.sh reads only literal t('…') calls, so a key reached through the table is caught here or nowhere

import { describe, expect, it } from 'vitest';
import en from '../../i18n/src/locales/en/translation.json';
import fr from '../../i18n/src/locales/fr/translation.json';
import de from '../../i18n/src/locales/de/translation.json';
import es from '../../i18n/src/locales/es/translation.json';
import pt from '../../i18n/src/locales/pt/translation.json';
import { PLAN_SELF_KEYS } from '../src/ownPlanKeys';

// The catalogues are the data under test: they are the contremaitre strings the platform embeds.
const CATALOGUES = { en, fr, de, es, pt } as const;

const lookup = (catalogue: unknown, key: string): unknown =>
  key
    .split('.')
    .reduce<unknown>((node, part) => (node !== null && typeof node === 'object' ? (node as Record<string, unknown>)[part] : undefined), catalogue);

/** Every key the table holds, its plural pairs included. */
function tableKeys(node: unknown): string[] {
  if (typeof node === 'string') return [node];
  if (node !== null && typeof node === 'object') return Object.values(node).flatMap(tableKeys);
  return [];
}

const KEYS = tableKeys(PLAN_SELF_KEYS);

describe('PLAN_SELF_KEYS', () => {
  it('holds the Plan tab\'s own keys, and names the human coach only under humanCoach', () => {
    expect(KEYS.length).toBeGreaterThan(100);
    expect(new Set(KEYS).size).toBe(KEYS.length);
    expect(KEYS.filter((key) => !key.startsWith('plan.self.'))).toEqual(['humanCoach.ownPlan.coachManaged']);
  });

  for (const [locale, catalogue] of Object.entries(CATALOGUES)) {
    it(`${locale} names every key the Plan tab reads`, () => {
      expect(KEYS.filter((key) => typeof lookup(catalogue, key) !== 'string')).toEqual([]);
    });
  }
});

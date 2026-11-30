// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins loadLazyStrings: a group lands once, survives a language change, and a failed chunk rejects and retries
// ABOUTME: Then the real loader end to end, through the build plugin's ?lazy-strings module of the French catalogue

import { readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { i18n, type I18nInstance } from '@pierre/i18n';
import planGroup from '@pierre/i18n/locales/fr/translation.json?lazy-strings=plan';
import { pickPrefixes } from '../../../scripts/lazy-string-groups';
import { loadStripSet, stripKeys } from '../../../scripts/strip-server-rendered-keys';
import { createLazyStringsLoader, loadLazyStrings, type LazyGroupLoader } from '../lazyStrings';
import { LAZY_STRING_GROUPS } from '../lazyStringGroups';

const PLAN_GROUP = {
  plan: { self: { title: 'Mon plan', check: { keepFailed: 'Impossible d’enregistrer ton choix.' } } },
  humanCoach: { ownPlan: { coachManaged: 'C’est ton coach qui envoie les séances sur ton calendrier.' } },
};

/**
 * An isolated i18next: French as the entry ships it (the group cut out),
 * English whole, as its own chunk is. `lng` picks the active language.
 */
async function instanceWith(lng: string, frenchExtra: Record<string, unknown> = {}): Promise<I18nInstance> {
  const instance = i18n.createInstance();
  await instance.init({
    lng,
    fallbackLng: 'fr',
    initAsync: false,
    resources: {
      fr: { translation: { common: { cancel: 'Annuler' }, plan: { card: { title: 'Plan' } }, ...frenchExtra } },
      en: {
        translation: {
          common: { cancel: 'Cancel' },
          plan: { card: { title: 'Plan' }, self: { title: 'My plan' } },
          humanCoach: { ownPlan: { coachManaged: 'Your coach sends the sessions to your calendar.' } },
        },
      },
    },
  });
  return instance;
}

const loaderOf = (load: LazyGroupLoader) => ({ plan: load });

describe('createLazyStringsLoader', () => {
  it('adds the group to French and keeps what French already had', async () => {
    const instance = await instanceWith('fr');
    const load = createLazyStringsLoader(instance, 'fr', loaderOf(async () => PLAN_GROUP));
    expect(instance.exists('plan.self.title'), 'bug: the fixture entry already carries the group').toBe(false);
    await load('plan');
    expect(instance.t('plan.self.title')).toBe('Mon plan');
    expect(instance.t('humanCoach.ownPlan.coachManaged')).toBe(PLAN_GROUP.humanCoach.ownPlan.coachManaged);
    expect(instance.t('plan.card.title'), 'bug: merging the group dropped a sibling of the entry').toBe('Plan');
  });

  it('loads a group once, however many callers ask and whenever', async () => {
    const instance = await instanceWith('fr');
    const chunk = vi.fn(async () => PLAN_GROUP);
    const load = createLazyStringsLoader(instance, 'fr', loaderOf(chunk));
    const first = load('plan');
    const second = load('plan');
    expect(second, 'bug: a concurrent caller started a second load').toBe(first);
    await Promise.all([first, second]);
    await load('plan');
    expect(chunk, 'bug: the group chunk was fetched more than once').toHaveBeenCalledTimes(1);
  });

  it('rejects when the chunk fails, adds nothing, and fetches again on the next call', async () => {
    const instance = await instanceWith('fr');
    const chunk = vi
      .fn<LazyGroupLoader>()
      .mockRejectedValueOnce(new Error('Failed to fetch dynamically imported module'))
      .mockResolvedValueOnce(PLAN_GROUP);
    const load = createLazyStringsLoader(instance, 'fr', loaderOf(chunk));
    await expect(load('plan'), 'bug: a failed chunk resolved, so the surface would render raw keys').rejects.toThrow(
      'Failed to fetch dynamically imported module',
    );
    expect(instance.exists('plan.self.title'), 'bug: a failed load left strings behind').toBe(false);
    await load('plan');
    expect(chunk, 'bug: a retry replayed the failure instead of fetching again').toHaveBeenCalledTimes(2);
    expect(instance.t('plan.self.title')).toBe('Mon plan');
  });

  it('never overwrites copy the live catalogue overlay already landed', async () => {
    const instance = await instanceWith('fr', { plan: { card: { title: 'Plan' }, self: { title: 'Mon plan (live)' } } });
    await createLazyStringsLoader(instance, 'fr', loaderOf(async () => PLAN_GROUP))('plan');
    expect(instance.t('plan.self.title'), 'bug: the embedded group replaced fresher live copy').toBe('Mon plan (live)');
    expect(instance.t('plan.self.check.keepFailed'), 'bug: a key the overlay lacked was not added').toBe(
      PLAN_GROUP.plan.self.check.keepFailed,
    );
  });

  it('loads French while English is active, so a switch to French re-renders with the group in place', async () => {
    const instance = await instanceWith('en');
    const load = createLazyStringsLoader(instance, 'fr', loaderOf(async () => PLAN_GROUP));
    await load('plan');
    expect(instance.t('plan.self.title'), 'bug: the active locale lost its own copy of the group').toBe('My plan');
    // react-i18next re-renders on languageChanged: the key must resolve then.
    let atChange: string | undefined;
    instance.on('languageChanged', () => {
      atChange = instance.t('plan.self.title');
    });
    await instance.changeLanguage('fr');
    expect(atChange, 'bug: French rendered the surface before its group was in place').toBe('Mon plan');
  });
});

describe('loadLazyStrings', () => {
  it('serves the French catalogue’s own plan subtrees, cut by the build plugin', () => {
    // Read from disk on purpose: a parity check between the module the plugin
    // serves this runner and the file it cuts it from.
    const french = JSON.parse(
      readFileSync(path.resolve(__dirname, '../../../../packages/i18n/src/locales/fr/translation.json'), 'utf8'),
    ) as Record<string, unknown>;
    expect(planGroup, 'bug: the ?lazy-strings=plan module is not the plan group of the French file').toEqual(
      pickPrefixes(stripKeys(french, loadStripSet()), LAZY_STRING_GROUPS.plan),
    );
  });

  it('resolves through the real chunk and leaves every group key resolvable in French', async () => {
    await loadLazyStrings('plan');
    await loadLazyStrings('plan');
    const missing = Object.keys(flatten(planGroup)).filter((key) => !i18n.exists(key, { lng: 'fr' }));
    expect(missing, 'bug: a key of the loaded group does not resolve in French').toEqual([]);
  });
});

/** Dotted keys of every leaf. */
function flatten(tree: Record<string, unknown>, prefix = ''): Record<string, unknown> {
  return Object.entries(tree).reduce<Record<string, unknown>>((flat, [name, value]) => {
    const dotted = prefix === '' ? name : `${prefix}.${name}`;
    return typeof value === 'object' && value !== null
      ? { ...flat, ...flatten(value as Record<string, unknown>, dotted) }
      : { ...flat, [dotted]: value };
  }, {});
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Loads a surface's French strings with the surface, since the build cuts them out of the entry catalogue
// ABOUTME: A surface's lazy import awaits loadLazyStrings(group); a failed chunk rejects into its error boundary

import { i18n, type I18nInstance } from '@pierre/i18n';
import type { LazyStringGroup } from './lazyStringGroups';

export type { LazyStringGroup };

/** Reads one group's subtrees of the entry catalogue, nested as in the catalogue. */
export type LazyGroupLoader = () => Promise<Record<string, unknown>>;

/** Loads a group into the catalogue; resolves once its keys resolve. */
export type LazyStringsLoader = (group: LazyStringGroup) => Promise<void>;

/** The namespace every catalogue key lives in. */
const NAMESPACE = 'translation';

/**
 * One literal `import()` per group, so the bundler emits each as its own
 * chunk. The query has `scripts/lazy-string-groups.ts` serve only that
 * group's subtrees of the French file, the ones it cut from the entry.
 */
const FRENCH_GROUPS: Record<LazyStringGroup, LazyGroupLoader> = {
  plan: async () => (await import('@pierre/i18n/locales/fr/translation.json?lazy-strings=plan')).default,
};

/**
 * A loader that adds each group to `locale`'s resources, at most once.
 *
 * Calls for a group share one load; once it has landed, every later call
 * resolves at once. A failed load is forgotten, so the next call — an error
 * boundary's retry — fetches again rather than replaying the failure.
 *
 * The group merges under what the store holds (deep, no overwrite): the live
 * catalogue overlay may have landed first with fresher copy for the same keys.
 */
export function createLazyStringsLoader(
  instance: I18nInstance,
  locale: string,
  loaders: Record<LazyStringGroup, LazyGroupLoader>,
): LazyStringsLoader {
  const loads = new Map<LazyStringGroup, Promise<void>>();
  return (group) => {
    const pending = loads.get(group);
    if (pending !== undefined) {
      return pending;
    }
    const load = loaders[group]().then((strings) => {
      instance.addResourceBundle(locale, NAMESPACE, strings, true, false);
    });
    loads.set(group, load);
    load.catch(() => {
      loads.delete(group);
    });
    return load;
  };
}

/**
 * Make a surface's strings resolve, before it renders, in every language.
 *
 * Only French loses a group at build time: it is the one catalogue compiled
 * into the entry. Every other locale is a chunk of its own, fetched before
 * i18next switches to it, and carries every group — so it needs nothing here.
 * French is loaded whatever the active language, because it is both the
 * fallback and a switch that never waits on a fetch: a user who opened the
 * surface in English and then picks Français re-renders with the group
 * already in place. A language change therefore never lands on a catalogue
 * missing a group that was asked for, and needs no listener.
 *
 * Rejects when the chunk fails to load (offline, a deploy replaced it), so
 * the surface's lazy import fails into its error boundary rather than
 * rendering raw keys.
 */
export const loadLazyStrings: LazyStringsLoader = createLazyStringsLoader(i18n, 'fr', FRENCH_GROUPS);

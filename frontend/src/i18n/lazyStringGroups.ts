// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The catalogue subtrees that leave the entry bundle and load with the surface that renders them
// ABOUTME: Read by the build plugin (scripts/lazy-string-groups.ts) only; the runtime imports the type alone

/** A surface whose strings load with it rather than before first paint. */
export type LazyStringGroup = 'plan';

/**
 * The dotted catalogue prefixes each group takes out of the entry. Every key
 * at or under a prefix moves; a prefix the catalogue does not carry yet moves
 * nothing and is not an error, so a group can be declared before its strings
 * land through dravr-contremaitre.
 *
 * A key here must be rendered only by code that loads after the group: the
 * build fails when the entry's own code names one (`scripts/lazy-string-groups.ts`).
 *
 * Kept out of the bundle on purpose: `lazyStrings.ts` imports only the type,
 * so these literals never reach the entry, where the build's own check would
 * read them as a lazy key referenced before first paint.
 */
export const LAZY_STRING_GROUPS: Readonly<Record<LazyStringGroup, readonly string[]>> = {
  // The self-coached Plan tab (PlanPage and what it renders).
  plan: ['plan.self', 'humanCoach.ownPlan'],
};

/**
 * The query a catalogue import carries to read one group's subtrees:
 * `translation.json?lazy-strings=plan`. Each value needs its own ambient
 * module declaration (`lazyStringModules.d.ts`).
 */
export const LAZY_STRINGS_QUERY = 'lazy-strings';

/**
 * The one locale compiled into the entry — French, the default and the
 * fallback (`lazyCatalogue` in `@pierre/i18n`). It is the only catalogue the
 * split cuts: every other locale is already a chunk of its own, fetched when
 * chosen, and keeps every group.
 */
export const ENTRY_LOCALE = 'fr';

/** Narrow a query value to a declared group. */
export function isLazyStringGroup(value: string): value is LazyStringGroup {
  return Object.keys(LAZY_STRING_GROUPS).includes(value);
}

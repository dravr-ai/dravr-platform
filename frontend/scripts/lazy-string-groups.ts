// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Cuts each lazy string group out of the French catalogue the entry embeds, and serves it as its own chunk
// ABOUTME: A surface's strings then load with the surface instead of growing the bundle every first visit downloads

import type { Plugin, Rollup } from 'vite';
import {
  ENTRY_LOCALE,
  LAZY_STRING_GROUPS,
  LAZY_STRINGS_QUERY,
  isLazyStringGroup,
  type LazyStringGroup,
} from '../src/i18n/lazyStringGroups';

/** A catalogue as the web imports it: `packages/i18n/src/locales/<locale>/translation.json`. */
const CATALOGUE_ID = /\/packages\/i18n\/src\/locales\/([^/]+)\/translation\.json$/;

type Tree = Record<string, unknown>;

/** The groups and their prefixes, as `LAZY_STRING_GROUPS` declares them. */
export type GroupTable = Readonly<Record<LazyStringGroup, readonly string[]>>;

function isTree(value: unknown): value is Tree {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** Whether the dotted `key` is `prefix` itself or lies under it, by whole segments. */
function isUnder(key: string, prefix: string): boolean {
  return key === prefix || key.startsWith(`${prefix}.`);
}

/**
 * Only what lies at or under one of `prefixes`, nested as in `catalogue`.
 * A prefix the catalogue does not carry contributes nothing. A new tree;
 * the moved values are the catalogue's own.
 */
export function pickPrefixes(catalogue: Tree, prefixes: readonly string[], path = ''): Tree {
  const out: Tree = {};
  for (const [name, value] of Object.entries(catalogue)) {
    const dotted = path === '' ? name : `${path}.${name}`;
    if (prefixes.some((prefix) => isUnder(dotted, prefix))) {
      out[name] = value;
    } else if (isTree(value) && prefixes.some((prefix) => isUnder(prefix, dotted))) {
      const child = pickPrefixes(value, prefixes, dotted);
      if (Object.keys(child).length > 0) {
        out[name] = child;
      }
    }
  }
  return out;
}

/**
 * `catalogue` without what [`pickPrefixes`] takes, and without any object the
 * cut left empty; an object that was empty before stays. Every other key
 * keeps its value and its order, so a catalogue that carries none of the
 * prefixes serializes byte for byte as it was. The input is not touched.
 */
export function omitPrefixes(catalogue: Tree, prefixes: readonly string[], path = ''): Tree {
  const out: Tree = {};
  for (const [name, value] of Object.entries(catalogue)) {
    const dotted = path === '' ? name : `${path}.${name}`;
    if (prefixes.some((prefix) => isUnder(dotted, prefix))) {
      continue;
    }
    if (isTree(value) && prefixes.some((prefix) => isUnder(prefix, dotted))) {
      const child = omitPrefixes(value, prefixes, dotted);
      if (Object.keys(child).length > 0 || Object.keys(value).length === 0) {
        out[name] = child;
      }
    } else {
      out[name] = value;
    }
  }
  return out;
}

/**
 * The group a catalogue import names with `?lazy-strings=<group>`, or `null`
 * for a plain import. Throws on a name no group declares: the chunk would
 * otherwise build empty and the surface render raw keys.
 */
export function requestedGroup(query: string): LazyStringGroup | null {
  const name = new URLSearchParams(query).get(LAZY_STRINGS_QUERY);
  if (name === null) {
    return null;
  }
  if (!isLazyStringGroup(name)) {
    throw new Error(`lazy-string-groups: no group named "${name}" in src/i18n/lazyStringGroups.ts`);
  }
  return name;
}

/**
 * The catalogue module a given import id gets, or `null` when this plugin
 * leaves it alone.
 *
 * - `<locale>/translation.json?lazy-strings=<group>`: that group's subtrees only.
 * - the entry locale's plain `translation.json`, when `splitEntry`: the
 *   catalogue without every group.
 * - any other locale's plain catalogue: untouched, every group included.
 */
export function transformCatalogue(json: string, id: string, splitEntry: boolean, groups: GroupTable): string | null {
  const [file, query = ''] = id.split('?', 2);
  const locale = CATALOGUE_ID.exec(file.replaceAll('\\', '/'))?.[1];
  if (locale === undefined) {
    return null;
  }
  const group = requestedGroup(query);
  if (group !== null) {
    return JSON.stringify(pickPrefixes(JSON.parse(json) as Tree, groups[group]));
  }
  if (!splitEntry || locale !== ENTRY_LOCALE) {
    return null;
  }
  return JSON.stringify(omitPrefixes(JSON.parse(json) as Tree, Object.values(groups).flat()));
}

/** A literal that names a key under `prefix`: `'plan.self.x'`, `` `plan.self.${k}` ``, or a `keyPrefix: 'plan.self'`. */
function keyLiteral(prefix: string): RegExp {
  return new RegExp(`["'\`]${prefix.replaceAll('.', '\\.')}["'\`.]`);
}

/**
 * Every chunk the browser downloads before first paint that names a key of a
 * lazy group, with the prefix it names. Before first paint means the entry
 * and everything it imports statically, which is what `index.html` loads and
 * preloads (the set `check-entry-budget.ts` weighs).
 *
 * Throws when the bundle has no entry chunk: a check that found nothing to
 * read has verified nothing.
 */
export function entryReferencesToLazyKeys(
  bundle: Rollup.OutputBundle,
  groups: GroupTable,
): Array<{ file: string; prefix: string }> {
  const chunks = new Map<string, Rollup.OutputChunk>();
  for (const output of Object.values(bundle)) {
    if (output.type === 'chunk') {
      chunks.set(output.fileName, output);
    }
  }
  const pending = [...chunks.values()].filter((chunk) => chunk.isEntry).map((chunk) => chunk.fileName);
  if (pending.length === 0) {
    throw new Error('lazy-string-groups: the bundle has no entry chunk to check for lazy keys');
  }
  const initial = new Set<string>();
  for (let file = pending.pop(); file !== undefined; file = pending.pop()) {
    if (!initial.has(file)) {
      initial.add(file);
      pending.push(...(chunks.get(file)?.imports ?? []));
    }
  }
  const prefixes = Object.values(groups).flat();
  const found: Array<{ file: string; prefix: string }> = [];
  for (const file of [...initial].sort()) {
    const code = chunks.get(file)?.code ?? '';
    for (const prefix of prefixes) {
      if (keyLiteral(prefix).test(code)) {
        found.push({ file, prefix });
      }
    }
  }
  return found;
}

/**
 * The Vite plugin. In the build and the dev server the French catalogue the
 * entry embeds loses every lazy group, and `translation.json?lazy-strings=<group>`
 * serves that group as a module of its own (`src/i18n/lazyStrings.ts` imports
 * it). Under Vitest (mode `test`) the entry catalogue keeps every key, so a
 * component test renders a lazily loaded surface without loading its group,
 * as the browser does once the surface's lazy import has resolved. The files
 * on disk, and what `@pierre/i18n` hands the phone app, are untouched.
 *
 * The build then fails if code that runs before first paint names a lazy
 * key: French would render it raw until the group loaded, and nothing loads
 * it outside the surface.
 */
export function lazyStringGroups(groups: GroupTable = LAZY_STRING_GROUPS): Plugin {
  let splitEntry = true;
  return {
    name: 'dravr:lazy-string-groups',
    enforce: 'pre',
    configResolved(config) {
      splitEntry = config.mode !== 'test';
    },
    transform(code, id) {
      const out = transformCatalogue(code, id, splitEntry, groups);
      return out === null ? null : { code: out, map: null };
    },
    generateBundle(_options, bundle) {
      const found = entryReferencesToLazyKeys(bundle, groups);
      if (found.length > 0) {
        this.error(
          'code loaded before first paint names keys that load lazily, so French would ' +
            'render them raw:\n' +
            found.map(({ file, prefix }) => `  ${file} names ${prefix}.*`).join('\n') +
            '\nRender them from the surface that loads the group, or take the prefix out of ' +
            'src/i18n/lazyStringGroups.ts.',
        );
      }
    },
  };
}

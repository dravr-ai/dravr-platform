// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Drops the keys only the server or the native app renders from every locale catalogue the web bundles, at build time
// ABOUTME: A fifth of the catalogue never reaches a browser's screen; French ships in the entry, so it cost first paint

import { readdirSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import type { Plugin } from 'vite';

/**
 * The platform's copy of dravr-contremaitre `strings/server-rendered-keys.txt`:
 * one dotted key per line, `#` comments. The contremaitre bump lane writes it
 * with the strings, and `check-contremaitre-sync.sh` holds it to the pinned
 * rev byte for byte.
 */
const LIST_FILE = resolve(import.meta.dirname, '../../packages/i18n/src/server-rendered-keys.txt');

/** The listed keys the web renders too, and so keeps; the file says why for each. */
const KEEP_FILE = resolve(import.meta.dirname, 'server-rendered-keys.keep.txt');

/** The `family.*` lines naming what only the native app renders; the file says why. */
const NATIVE_FILE = resolve(import.meta.dirname, 'native-only-keys.txt');

/** Every locale's catalogue, one `<locale>/translation.json` each. */
const LOCALES_DIR = resolve(import.meta.dirname, '../../packages/i18n/src/locales');

/** A catalogue as the web imports it: `packages/i18n/src/locales/<locale>/translation.json`. */
const CATALOGUE_ID = /\/packages\/i18n\/src\/locales\/[^/]+\/translation\.json$/;

/** The entries of a key list: every line that is neither blank nor a `#` comment. */
export function parseKeyList(text: string): string[] {
  return text
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line !== '' && !line.startsWith('#'));
}

/** Whether `key` is on the keep-list: named exactly, or under a `prefix.*` family. */
export function isKept(key: string, keep: readonly string[]): boolean {
  return keep.some((entry) => (entry.endsWith('.*') ? key.startsWith(entry.slice(0, -1)) : entry === key));
}

type Tree = Record<string, unknown>;

function isTree(value: unknown): value is Tree {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * `catalogue` without the `strip` keys, and without any object the removal
 * left empty. A new tree: the input is not touched. A key that names a
 * subtree rather than a string is left alone, since the list names leaves.
 */
export function stripKeys(catalogue: Tree, strip: ReadonlySet<string>, prefix = ''): Tree {
  const out: Tree = {};
  for (const [name, value] of Object.entries(catalogue)) {
    const dotted = prefix === '' ? name : `${prefix}.${name}`;
    if (isTree(value)) {
      const child = stripKeys(value, strip, dotted);
      // An object that was already empty stays; one the strip emptied goes.
      if (Object.keys(child).length > 0 || Object.keys(value).length === 0) {
        out[name] = child;
      }
    } else if (!strip.has(dotted)) {
      out[name] = value;
    }
  }
  return out;
}

/** Every leaf of `catalogue`, as a dotted key. */
function leafKeys(catalogue: Tree, prefix = ''): string[] {
  return Object.entries(catalogue).flatMap(([name, value]) => {
    const dotted = prefix === '' ? name : `${prefix}.${name}`;
    return isTree(value) ? leafKeys(value, dotted) : [dotted];
  });
}

/**
 * The keys under a native-only `family` that every catalogue carries. A key
 * one locale lacks is left alone: the strip names leaves each file holds.
 */
export function nativeOnlyKeys(families: readonly string[], catalogues: readonly Tree[]): string[] {
  const [first, ...rest] = catalogues.map((catalogue) => new Set(leafKeys(catalogue)));
  if (first === undefined) {
    return [];
  }
  return [...first].filter((key) => isKept(key, families) && rest.every((keys) => keys.has(key)));
}

/** The keys the web build removes: every listed key that is not kept. */
export function keysToStrip(listed: readonly string[], keep: readonly string[]): Set<string> {
  return new Set(listed.filter((key) => !isKept(key, keep)));
}

/**
 * The repo's own strip set: the server-rendered list, and every key under a
 * native-only family, less the keep-list. Throws when the server list is
 * missing or names nothing.
 */
export function loadStripSet(
  listFile = LIST_FILE,
  keepFile = KEEP_FILE,
  nativeFile = NATIVE_FILE,
  localesDir = LOCALES_DIR,
): Set<string> {
  const listed = parseKeyList(readFileSync(listFile, 'utf8'));
  if (listed.length === 0) {
    // An empty list strips nothing and reads as a working build until the
    // entry budget trips; say it here, where the cause is.
    throw new Error(`strip-server-rendered-keys: ${listFile} names no key`);
  }
  const catalogues = readdirSync(localesDir, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => JSON.parse(readFileSync(join(localesDir, entry.name, 'translation.json'), 'utf8')) as Tree);
  const native = nativeOnlyKeys(parseKeyList(readFileSync(nativeFile, 'utf8')), catalogues);
  return keysToStrip([...listed, ...native], parseKeyList(readFileSync(keepFile, 'utf8')));
}

/**
 * The Vite plugin: every locale catalogue the web imports loses the
 * server-rendered keys before Vite's own JSON handling sees it. It runs in
 * the build, the dev server and Vitest alike, so a component test renders
 * from the catalogue a browser gets. The files on disk, and what
 * `@pierre/i18n` exports, are untouched.
 */
export function stripServerRenderedKeys(): Plugin {
  let strip: Set<string> | undefined;
  return {
    name: 'dravr:strip-server-rendered-keys',
    enforce: 'pre',
    buildStart() {
      // Read once per build or server start: a list change needs a restart.
      strip = loadStripSet();
    },
    transform(code, id) {
      const file = id.split('?', 1)[0];
      if (!CATALOGUE_ID.test(file.replaceAll('\\', '/'))) {
        return null;
      }
      this.addWatchFile(LIST_FILE);
      this.addWatchFile(KEEP_FILE);
      this.addWatchFile(NATIVE_FILE);
      strip ??= loadStripSet();
      return { code: JSON.stringify(stripKeys(JSON.parse(code) as Tree, strip)), map: null };
    },
  };
}

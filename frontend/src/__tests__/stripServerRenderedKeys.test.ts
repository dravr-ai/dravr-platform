// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the build-time strip of server-rendered keys: what it removes, what the keep-list holds back
// ABOUTME: And that this runner's own catalogues are the stripped ones, in all five locales, with disk untouched

import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { EMBEDDED_RESOURCES, SUPPORTED_LANGUAGES } from '@pierre/i18n';
import {
  isKept,
  keysToStrip,
  loadStripSet,
  nativeOnlyKeys,
  parseKeyList,
  stripKeys,
} from '../../scripts/strip-server-rendered-keys';

const REPO_ROOT = path.resolve(__dirname, '../../..');
const LOCALES_DIR = path.join(REPO_ROOT, 'packages/i18n/src/locales');

/** The leaf at a dotted key, or `undefined` when any step of the path is missing. */
function leaf(tree: unknown, dotted: string): unknown {
  let node = tree;
  for (const part of dotted.split('.')) {
    if (typeof node !== 'object' || node === null) return undefined;
    node = (node as Record<string, unknown>)[part];
  }
  return node;
}

const CATALOGUE = {
  app: { title: 'Dravr' },
  messaging: {
    link: { done: 'Linked {0}', hint: 'Open {{app}}' },
    reason: { fatigue: 'Fatigue', illness: 'Illness' },
    intake: { parq: { intro: 'Before we start' } },
  },
  routines: { card: { gone: 'Gone' } },
};

describe('stripKeys', () => {
  it('removes a listed leaf and keeps its unlisted sibling', () => {
    const out = stripKeys(CATALOGUE, new Set(['messaging.link.done']));
    expect(leaf(out, 'messaging.link.done'), 'bug: a listed key survived the strip').toBeUndefined();
    expect(leaf(out, 'messaging.link.hint'), 'bug: the strip took an unlisted sibling with the listed key').toBe(
      'Open {{app}}',
    );
    expect(leaf(out, 'app.title'), 'bug: the strip touched a namespace the list never names').toBe('Dravr');
  });

  it('removes every object the strip left empty, up to the root', () => {
    const out = stripKeys(CATALOGUE, new Set(['messaging.intake.parq.intro', 'routines.card.gone']));
    expect(leaf(out, 'messaging.intake'), 'bug: an emptied parent chain was left behind as {}').toBeUndefined();
    expect(Object.keys(out), 'bug: a top-level namespace emptied by the strip is still a key').toEqual([
      'app',
      'messaging',
    ]);
    expect(leaf(out, 'messaging.reason.fatigue'), 'bug: removing an empty parent took a populated one').toBe(
      'Fatigue',
    );
  });

  it('leaves the input as it was', () => {
    const before = JSON.stringify(CATALOGUE);
    stripKeys(CATALOGUE, new Set(['messaging.link.done', 'routines.card.gone']));
    expect(JSON.stringify(CATALOGUE), 'bug: the strip mutated the catalogue it was handed').toBe(before);
  });

  it('keeps an object that was empty before the strip', () => {
    const out = stripKeys({ empty: {}, a: { b: 'x' } }, new Set(['a.b']));
    expect(out, 'bug: an object the strip did not empty was removed, or the emptied one kept').toEqual({ empty: {} });
  });
});

describe('the keep-list', () => {
  const listed = ['messaging.link.done', 'messaging.reason.fatigue', 'messaging.reason.illness', 'routines.card.gone'];

  it('holds a kept key back from the strip, exactly or as a family', () => {
    const strip = keysToStrip(listed, ['messaging.link.done', 'messaging.reason.*']);
    expect([...strip], 'bug: the strip set is not the listed keys minus the kept ones').toEqual(['routines.card.gone']);
    const out = stripKeys(CATALOGUE, strip);
    expect(leaf(out, 'messaging.link.done'), 'bug: a keep-listed key was stripped').toBe('Linked {0}');
    expect(leaf(out, 'messaging.reason.illness'), 'bug: a key under a kept family was stripped').toBe('Illness');
    expect(leaf(out, 'routines.card.gone'), 'bug: a listed key no entry keeps survived').toBeUndefined();
  });

  it('matches a family by whole segments only', () => {
    expect(isKept('messaging.reason.fatigue', ['messaging.reason.*']), 'bug: a family entry does not keep its member').toBe(true);
    expect(isKept('messaging.reasonable', ['messaging.reason.*']), 'bug: a family entry kept a key that only shares its spelling').toBe(false);
    expect(isKept('messaging.reason', ['messaging.reason.fatigue']), 'bug: an exact entry kept its parent').toBe(false);
  });

  it('reads a list file without its comments and blank lines', () => {
    expect(parseKeyList('# why\n\na.b\n  # indented\nc.d.*\n'), 'bug: a comment or blank line was read as a key').toEqual([
      'a.b',
      'c.d.*',
    ]);
  });

  it('refuses a list that names no key rather than stripping nothing', () => {
    const dir = mkdtempSync(path.join(tmpdir(), 'strip-keys-'));
    try {
      writeFileSync(path.join(dir, 'list.txt'), '# nothing\n');
      writeFileSync(path.join(dir, 'keep.txt'), '');
      expect(
        () => loadStripSet(path.join(dir, 'list.txt'), path.join(dir, 'keep.txt')),
        'bug: an empty key list loaded as a strip set, so a build would ship every key',
      ).toThrow(/names no key/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe('the native-only families', () => {
  it('names each key under a family that every catalogue carries', () => {
    const en = { companion: { today: { tabToday: 'Today' }, sources: { reconnect: 'Reconnect' } }, app: { title: 'Dravr' } };
    const fr = { companion: { today: { tabToday: "Aujourd'hui" } }, app: { title: 'Dravr' } };
    expect(nativeOnlyKeys(['companion.*'], [en, fr])).toEqual(['companion.today.tabToday']);
  });

  it('matches a family by whole segments only', () => {
    expect(nativeOnlyKeys(['companion.*'], [{ companionship: { a: 'A' } }])).toEqual([]);
  });
});

describe('the catalogues this runner bundles', () => {
  const strip = loadStripSet();
  // Read from disk on purpose: a parity check between two artefacts. The
  // plugin rewrites what this runner imports, so the file on disk is the only
  // whole catalogue left to hold the bundled one against.
  const fileFor = (language: string): unknown =>
    JSON.parse(readFileSync(path.join(LOCALES_DIR, language, 'translation.json'), 'utf8'));

  it('strips most of the list and keeps a little', () => {
    // The trim is the point of the plugin: a strip set that shrank to a
    // handful means the list or the keep-list stopped being read as written.
    expect(strip.size, 'bug: the strip set is too small to be the server-rendered list').toBeGreaterThan(500);
    expect(strip.has('hosted.common.signInExpired'), 'bug: a key the sign-in modal renders is being stripped').toBe(false);
    expect(strip.has('messaging.evidence.outside'), 'bug: a key under a kept family is being stripped').toBe(false);
  });

  it('strips the native-only families, bar the key web chat renders', () => {
    expect(strip.has('companion.today.tabToday'), 'bug: an iPhone-only string still ships in the web bundle').toBe(true);
    expect(strip.has('companion.sources.reconnect'), 'bug: the reconnect link web chat shows is being stripped').toBe(false);
  });

  it.each(SUPPORTED_LANGUAGES)('holds no stripped key in %s, and every kept one', (language) => {
    const bundled = EMBEDDED_RESOURCES[language].translation;
    const onDisk = fileFor(language);
    const survivors = [...strip].filter((key) => leaf(bundled, key) !== undefined);
    expect(survivors, `bug: ${language} still bundles server-rendered keys the web build should strip`).toEqual([]);
    const missingOnDisk = [...strip].filter((key) => typeof leaf(onDisk, key) !== 'string');
    expect(missingOnDisk, `bug: the strip changed ${language}'s file on disk, or lists keys it never had`).toEqual([]);
    expect(
      leaf(bundled, 'hosted.common.signInExpired'),
      `bug: ${language} lost a keep-listed key the sign-in modal renders`,
    ).toBe(leaf(onDisk, 'hosted.common.signInExpired'));
    expect(leaf(bundled, 'common.cancel'), `bug: ${language} lost a client key`).toBe(leaf(onDisk, 'common.cancel'));
  });
});

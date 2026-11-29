// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the build-time split of lazy string groups: what leaves the French entry catalogue, what a group chunk holds
// ABOUTME: And the build's refusal of entry code that names a lazy key, plus this runner keeping every key for component tests

import { readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import type { Rollup } from 'vite';
import { EMBEDDED_RESOURCES, SUPPORTED_LANGUAGES, lazyCatalogue } from '@pierre/i18n';
import {
  entryReferencesToLazyKeys,
  lazyStringGroups,
  omitPrefixes,
  pickPrefixes,
  requestedGroup,
  transformCatalogue,
  type GroupTable,
} from '../../../scripts/lazy-string-groups';
import { loadStripSet, stripKeys } from '../../../scripts/strip-server-rendered-keys';
import { ENTRY_LOCALE } from '../lazyStringGroups';

const REPO_ROOT = path.resolve(__dirname, '../../../..');
const LOCALES_DIR = path.join(REPO_ROOT, 'packages/i18n/src/locales');
const catalogueId = (locale: string): string => path.join(LOCALES_DIR, locale, 'translation.json');

type Tree = Record<string, unknown>;

// Read from disk on purpose: the plugin rewrites what this runner imports, so
// the file is the only whole catalogue left to hold its output against.
const diskCatalogue = (locale: string): Tree => JSON.parse(readFileSync(catalogueId(locale), 'utf8')) as Tree;

/** The value at a dotted key, or `undefined` when any step of the path is missing. */
function leaf(tree: unknown, dotted: string): unknown {
  let node = tree;
  for (const part of dotted.split('.')) {
    if (typeof node !== 'object' || node === null) return undefined;
    node = (node as Tree)[part];
  }
  return node;
}

/** Every leaf's dotted key. */
function leafKeys(tree: Tree, prefix = ''): string[] {
  return Object.entries(tree).flatMap(([name, value]) => {
    const dotted = prefix === '' ? name : `${prefix}.${name}`;
    return typeof value === 'object' && value !== null ? leafKeys(value as Tree, dotted) : [dotted];
  });
}

const CATALOGUE: Tree = {
  common: { cancel: 'Annuler' },
  plan: {
    card: { title: 'Plan' },
    self: { title: 'Mon plan', check: { keepFailed: 'Impossible' } },
    selfish: 'not a member of plan.self',
  },
  humanCoach: { ownPlan: { coachManaged: 'Ton coach' } },
  empty: {},
};

const GROUPS: GroupTable = { plan: ['plan.self', 'humanCoach.ownPlan'] };

describe('omitPrefixes and pickPrefixes', () => {
  it('cut the prefixed subtrees out and keep every sibling', () => {
    const rest = omitPrefixes(CATALOGUE, GROUPS.plan);
    expect(leaf(rest, 'plan.self'), 'bug: a group subtree stayed in the entry catalogue').toBeUndefined();
    expect(leaf(rest, 'plan.card.title'), 'bug: the cut took a sibling of the group').toBe('Plan');
    expect(leaf(rest, 'common.cancel'), 'bug: the cut touched a namespace no group names').toBe('Annuler');
    const group = pickPrefixes(CATALOGUE, GROUPS.plan);
    expect(group, 'bug: the group chunk is not exactly the prefixed subtrees').toEqual({
      plan: { self: { title: 'Mon plan', check: { keepFailed: 'Impossible' } } },
      humanCoach: { ownPlan: { coachManaged: 'Ton coach' } },
    });
  });

  it('match a prefix by whole segments only', () => {
    expect(leaf(omitPrefixes(CATALOGUE, GROUPS.plan), 'plan.selfish'), 'bug: plan.self took plan.selfish').toBe(
      'not a member of plan.self',
    );
  });

  it('drop a parent the cut emptied and keep one that was empty before', () => {
    const rest = omitPrefixes(CATALOGUE, GROUPS.plan);
    expect('humanCoach' in rest, 'bug: humanCoach, emptied by the cut, was left behind as {}').toBe(false);
    expect(rest.empty, 'bug: an object the cut never touched was dropped').toEqual({});
  });

  it('leave the input as it was', () => {
    const before = JSON.stringify(CATALOGUE);
    omitPrefixes(CATALOGUE, GROUPS.plan);
    pickPrefixes(CATALOGUE, GROUPS.plan);
    expect(JSON.stringify(CATALOGUE), 'bug: the split mutated the catalogue it was handed').toBe(before);
  });

  it('tolerate a group whose subtrees the catalogue does not carry yet', () => {
    const absent = { common: { cancel: 'Annuler' }, plan: { card: { title: 'Plan' } } };
    expect(JSON.stringify(omitPrefixes(absent, GROUPS.plan)), 'bug: cutting an absent group changed the catalogue').toBe(
      JSON.stringify(absent),
    );
    expect(pickPrefixes(absent, GROUPS.plan), 'bug: an absent group produced strings').toEqual({});
  });

  it('partition a real French catalogue: every key lands on exactly one side, value for value', () => {
    // plan.editor stands in for a group: 122 strings that exist today.
    const french = diskCatalogue('fr');
    const prefixes = ['plan.editor'];
    const rest = omitPrefixes(french, prefixes);
    const group = pickPrefixes(french, prefixes);
    expect(leaf(group, 'plan.editor'), 'bug: the group chunk is not the subtree on disk').toEqual(
      leaf(french, 'plan.editor'),
    );
    expect(leaf(rest, 'plan.editor'), 'bug: the entry catalogue kept the group').toBeUndefined();
    const restKeys = leafKeys(rest);
    const groupKeys = leafKeys(group);
    expect(groupKeys.length, 'bug: the stand-in subtree moved too few strings to be plan.editor').toBeGreaterThan(100);
    expect(
      restKeys.filter((key) => groupKeys.includes(key)),
      'bug: a key landed in both the entry and the group',
    ).toEqual([]);
    expect([...restKeys, ...groupKeys].sort(), 'bug: the split lost or invented a key').toEqual(
      leafKeys(french).sort(),
    );
    const changed = restKeys.filter((key) => leaf(rest, key) !== leaf(french, key));
    expect(changed, 'bug: a key the split kept changed its value').toEqual([]);
  });
});

describe('transformCatalogue', () => {
  const json = JSON.stringify(CATALOGUE);

  it('cuts every group out of the entry locale when the entry is split', () => {
    const out = transformCatalogue(json, catalogueId(ENTRY_LOCALE), true, GROUPS);
    expect(out, 'bug: the entry catalogue was left whole').toBe(JSON.stringify(omitPrefixes(CATALOGUE, GROUPS.plan)));
  });

  it('leaves every other locale whole, since each is already a chunk of its own', () => {
    const others = SUPPORTED_LANGUAGES.filter((language) => language !== ENTRY_LOCALE);
    expect(others.length, 'bug: there is no other locale to check').toBeGreaterThan(0);
    for (const language of others) {
      expect(transformCatalogue(json, catalogueId(language), true, GROUPS), `bug: ${language} lost a group`).toBeNull();
    }
  });

  it('leaves the entry whole when the entry is not split (Vitest)', () => {
    expect(transformCatalogue(json, catalogueId(ENTRY_LOCALE), false, GROUPS)).toBeNull();
  });

  it('serves only the group for a ?lazy-strings import, split or not', () => {
    const expected = JSON.stringify(pickPrefixes(CATALOGUE, GROUPS.plan));
    for (const split of [true, false]) {
      expect(transformCatalogue(json, `${catalogueId('fr')}?lazy-strings=plan`, split, GROUPS)).toBe(expected);
    }
  });

  it('refuses a group no table declares rather than building an empty chunk', () => {
    expect(() => transformCatalogue(json, `${catalogueId('fr')}?lazy-strings=plann`, true, GROUPS)).toThrow(
      /no group named "plann"/,
    );
    expect(requestedGroup(''), 'bug: a plain import read as a group request').toBeNull();
  });

  it('reads a Windows path and ignores files that are not a catalogue', () => {
    const windows = catalogueId('fr').replaceAll('/', '\\');
    expect(transformCatalogue(json, windows, true, GROUPS), 'bug: a backslashed catalogue path was not split').not.toBeNull();
    expect(transformCatalogue('{}', '/repo/frontend/src/data.json', true, GROUPS)).toBeNull();
    expect(transformCatalogue('{}', '/repo/packages/i18n/src/locales/fr/other.json', true, GROUPS)).toBeNull();
  });
});

describe('the plugin', () => {
  type Hooks = {
    configResolved: (config: { mode: string }) => void;
    transform: (code: string, id: string) => { code: string } | null;
  };
  const withMode = (mode: string): Hooks => {
    const plugin = lazyStringGroups(GROUPS) as unknown as Hooks;
    plugin.configResolved({ mode });
    return plugin;
  };

  it('splits the entry in the build and the dev server, not under Vitest', () => {
    const json = JSON.stringify(CATALOGUE);
    for (const mode of ['production', 'development']) {
      const out = withMode(mode).transform(json, catalogueId('fr'));
      expect(leaf(JSON.parse(out?.code ?? '{}'), 'plan.self'), `bug: ${mode} shipped the group in the entry`).toBeUndefined();
    }
    expect(withMode('test').transform(json, catalogueId('fr')), 'bug: Vitest cut a group from the entry').toBeNull();
  });
});

describe('entryReferencesToLazyKeys', () => {
  const chunk = (fileName: string, code: string, isEntry: boolean, imports: string[] = []): Rollup.OutputChunk =>
    ({ type: 'chunk', fileName, code, isEntry, imports }) as unknown as Rollup.OutputChunk;
  const bundleOf = (...chunks: Rollup.OutputChunk[]): Rollup.OutputBundle =>
    Object.fromEntries(chunks.map((c) => [c.fileName, c])) as Rollup.OutputBundle;

  it('finds a lazy key in the entry and in what it imports statically', () => {
    const found = entryReferencesToLazyKeys(
      bundleOf(
        chunk('index.js', 'import "./shared.js"; t("common.cancel")', true, ['shared.js']),
        chunk('shared.js', 't(`plan.self.${k}`); useTranslation("translation", { keyPrefix: "humanCoach.ownPlan" })', false),
        chunk('PlanPage.js', 't("plan.self.title")', false),
      ),
      GROUPS,
    );
    expect(found, 'bug: a lazy key loaded before first paint went unreported').toEqual([
      { file: 'shared.js', prefix: 'plan.self' },
      { file: 'shared.js', prefix: 'humanCoach.ownPlan' },
    ]);
  });

  it('passes a lazy key named only by a chunk the entry imports dynamically', () => {
    const found = entryReferencesToLazyKeys(
      bundleOf(
        chunk('index.js', 'import("./PlanPage.js"); t("plan.selfish"); t("plan.card.title")', true),
        chunk('PlanPage.js', "t('plan.self.title')", false),
      ),
      GROUPS,
    );
    expect(found, 'bug: a lazily loaded chunk or a look-alike key was reported').toEqual([]);
  });

  it('refuses a bundle with no entry rather than passing on nothing', () => {
    expect(() => entryReferencesToLazyKeys(bundleOf(chunk('a.js', '', false)), GROUPS)).toThrow(/no entry chunk/);
  });
});

describe('the catalogues this runner bundles', () => {
  it('keeps every key in French, so a component test renders a lazy surface without loading its group', () => {
    // The runner's French is the file minus the server-rendered keys, and
    // nothing more: no group was cut from it.
    expect(EMBEDDED_RESOURCES[ENTRY_LOCALE].translation, 'bug: Vitest cut a lazy group from the entry catalogue').toEqual(
      stripKeys(diskCatalogue(ENTRY_LOCALE), loadStripSet()),
    );
  });

  it('splits the one locale the web embeds in its entry', () => {
    expect(Object.keys(lazyCatalogue.resources), 'bug: the web embeds a locale the split does not cut').toEqual([
      ENTRY_LOCALE,
    ]);
  });
});

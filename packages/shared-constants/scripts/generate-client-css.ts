// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Generates the Boreal custom-property block the web stylesheet imports, light and dark
// ABOUTME: Reads the shared tokens, measures the pairings the clients draw, and fails closed below a WCAG floor

import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  BOREAL,
  BORDER_INK,
  CONTAINER_INKS,
  CONTAINER_INKS_DARK,
  FLOATING_SHADOW,
  PILLARS,
  PRIMARY_HOVER,
  SEMANTIC_COLORS,
  SEMANTIC_COLORS_DARK,
  ghostBorder,
  type BorealTokens,
  type ColorScheme,
  type HairlineInk,
} from '../src/design-system';
import { TEXT_FLOOR, contrast, hexToRgb, over, triple } from '../src/wcag';

const PACKAGE_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const REPO_ROOT = resolve(PACKAGE_ROOT, '../..');

/**
 * Where the web stylesheet imports its block from, repo-relative: beside
 * `frontend/src/index.css`, because Vite resolves `@import` relative to the
 * importing file.
 */
export const WEB_CSS_PATH = 'frontend/src/boreal-tokens.generated.css';

const SCHEMES: readonly ColorScheme[] = ['light', 'dark'];

/** The pillar and feedback hues that bind an ink when drawn as a tint (DESIGN.md "The Bound Ink Rule"). */
type TintHue = keyof typeof CONTAINER_INKS;

/** Everything one scheme of the client palettes holds, each value read from the shared tokens. */
export interface ClientPalette {
  tokens: BorealTokens;
  primaryHover: string;
  /** The hue each bound ink sits on as a tint: a pillar, or a feedback colour. */
  hues: Record<TintHue, string>;
  inks: Record<TintHue, string>;
  hairline: HairlineInk;
  floatingShadow: string;
}

/** One scheme's palette from the shared constants. */
export function clientPalette(scheme: ColorScheme): ClientPalette {
  const semantic = scheme === 'light' ? SEMANTIC_COLORS : SEMANTIC_COLORS_DARK;
  const pillars = PILLARS[scheme];
  return {
    tokens: BOREAL[scheme],
    primaryHover: PRIMARY_HOVER[scheme],
    hues: {
      activity: pillars.activity,
      nutrition: pillars.nutrition,
      recovery: pillars.recovery,
      mobility: pillars.mobility,
      info: semantic.info,
      success: semantic.success,
      warning: semantic.warning,
    },
    inks: scheme === 'light' ? CONTAINER_INKS : CONTAINER_INKS_DARK,
    hairline: BORDER_INK[scheme],
    floatingShadow: FLOATING_SHADOW[scheme],
  };
}

/** Both schemes, as the committed stylesheets declare them. */
export function sharedPalettes(): Record<ColorScheme, ClientPalette> {
  return { light: clientPalette('light'), dark: clientPalette('dark') };
}

/** `surfaceContainerLow` → `surface-container-low`, the CSS name of an MD3 token. */
function kebab(key: string): string {
  return key.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
}

/** One custom property. */
interface Declaration {
  name: string;
  value: string;
}

/** The Boreal colours the web's Tailwind config reads, grouped as the blocks print them. */
const BOREAL_GROUPS: ReadonlyArray<ReadonlyArray<keyof BorealTokens>> = [
  ['primary', 'onPrimary', 'primaryContainer', 'onPrimaryContainer', 'primaryFixedDim'],
  ['tertiary', 'onTertiary', 'tertiaryContainer', 'onTertiaryContainer'],
  ['error', 'onError', 'errorContainer', 'onErrorContainer'],
  [
    'surface',
    'surfaceDim',
    'surfaceBright',
    'surfaceContainerLowest',
    'surfaceContainerLow',
    'surfaceContainer',
    'surfaceContainerHigh',
    'surfaceContainerHighest',
    'surfaceVariant',
    'surfaceTint',
    'scrim',
    'onSurface',
    'onSurfaceVariant',
  ],
  ['outline', 'outlineVariant'],
];

/** A Boreal colour as the `--color-*` triple the Tailwind config composes an alpha onto. */
function color(p: ClientPalette, key: keyof BorealTokens): Declaration {
  return {
    name: `--color-${kebab(key)}`,
    value: triple(p.tokens[key]),
  };
}

/** One scheme's declarations, grouped as the blocks print them. */
function declarationGroups(p: ClientPalette): Declaration[][] {
  const [primary, tertiary, error, surfaces, outlines] = BOREAL_GROUPS.map((group) =>
    group.map((key) => color(p, key)),
  );
  const hues = Object.keys(p.hues) as TintHue[];
  return [
    [...primary, { name: '--color-primary-hover', value: triple(p.primaryHover) }],
    tertiary,
    [
      ...error,
      ...(['success', 'warning', 'info', 'activity', 'nutrition', 'recovery', 'mobility'] as const).map((hue) => ({
        name: `--color-${hue}`,
        value: triple(p.hues[hue]),
      })),
    ],
    surfaces,
    hues.map((hue) => ({ name: `--color-on-${hue}-container`, value: triple(p.inks[hue]) })),
    outlines,
    [
      { name: '--ghost-border', value: ghostBorder(p.hairline, 'default') },
      { name: '--ghost-border-strong', value: ghostBorder(p.hairline, 'strong') },
      { name: '--ghost-border-faint', value: ghostBorder(p.hairline, 'faint') },
    ],
    [{ name: '--shadow-floating', value: p.floatingShadow }],
  ];
}

/** One pairing a client draws, measured. */
export interface Measurement {
  scheme: ColorScheme;
  what: string;
  ratio: number;
  floor: number;
}

/**
 * The tint a bound ink is measured on. The envelope, per `CONTAINER_INKS` in
 * `design-system.ts`, is
 * /10 through /15 over the whole ladder, and the denser tint is the binding
 * case in both schemes: it pulls the ground toward the hue and away from the
 * ink.
 */
const TINT_ALPHA = 0.15;

/** The ladder a text role or a tinted chip can sit on, lightest to darkest in light. */
const LADDER: ReadonlyArray<keyof BorealTokens> = [
  'surfaceContainerLowest',
  'surface',
  'surfaceContainerLow',
  'surfaceContainer',
  'surfaceContainerHigh',
  'surfaceContainerHighest',
];

/** The roles drawn as text on the ladder: body, secondary, helper labels, links. */
const TEXT_ROLES: ReadonlyArray<keyof BorealTokens> = ['onSurface', 'onSurfaceVariant', 'outline', 'primary'];

/** Every pairing one scheme is held to, measured from its palette. */
export function measureClientPairings(scheme: ColorScheme, p: ClientPalette): Measurement[] {
  const t = p.tokens;
  const row = (what: string, fg: string, bg: ReturnType<typeof hexToRgb>): Measurement => ({
    scheme,
    what,
    ratio: contrast(hexToRgb(fg), bg),
    floor: TEXT_FLOOR,
  });
  const rows: Measurement[] = [];
  for (const role of TEXT_ROLES) {
    for (const tier of LADDER) {
      rows.push(row(`${kebab(role)} on ${kebab(tier)}`, t[role], hexToRgb(t[tier])));
    }
  }
  for (const hue of Object.keys(p.hues) as TintHue[]) {
    for (const tier of LADDER) {
      const ground = over(hexToRgb(p.hues[hue]), TINT_ALPHA, hexToRgb(t[tier]));
      rows.push(row(`on-${hue}-container on ${hue}/15 over ${kebab(tier)}`, p.inks[hue], ground));
    }
  }
  rows.push(row('on-primary on primary', t.onPrimary, hexToRgb(t.primary)));
  rows.push(row('on-primary on primary-hover', t.onPrimary, hexToRgb(p.primaryHover)));
  rows.push(row('on-primary-container on primary-container', t.onPrimaryContainer, hexToRgb(t.primaryContainer)));
  rows.push(row('on-error on error', t.onError, hexToRgb(t.error)));
  rows.push(row('on-error-container on error-container', t.onErrorContainer, hexToRgb(t.errorContainer)));
  return rows;
}

function block(selector: string, p: ClientPalette): string {
  const groups = declarationGroups(p).map((group) => group.map((d) => `  ${d.name}: ${d.value};`).join('\n'));
  return `${selector} {\n${groups.join('\n\n')}\n}`;
}

/**
 * Every pairing both schemes are held to, measured. Throws when one sits below
 * its floor, so no renderer of these palettes — a client stylesheet or the
 * native token export — writes a value the clients could not draw legibly.
 */
export function pairingsAboveFloor(palettes: Record<ColorScheme, ClientPalette>): Measurement[] {
  const rows = SCHEMES.flatMap((scheme) => measureClientPairings(scheme, palettes[scheme]));
  const failing = rows.filter((r) => r.ratio < r.floor);
  if (failing.length > 0) {
    const detail = failing
      .map((r) => `${r.scheme} ${r.what}: ${r.ratio.toFixed(2)}:1 < ${r.floor}:1`)
      .join('\n  ');
    throw new Error(`the client stylesheets would ship pairings under their WCAG floor:\n  ${detail}`);
  }
  return rows;
}

/** The web stylesheet's block, from the palettes: light under `:root`, dark under `html.dark`. Throws below a contrast floor. */
export function renderClientCss(palettes: Record<ColorScheme, ClientPalette> = sharedPalettes()): string {
  const rows = pairingsAboveFloor(palettes);
  const weakest = rows.reduce((min, r) => (r.ratio / r.floor < min.ratio / min.floor ? r : min));
  const body = [block(':root', palettes.light), block('html.dark', palettes.dark)].join('\n\n');

  return `/* ABOUTME: The Boreal custom properties the web app draws with: light under :root, dark under html.dark */
/* ABOUTME: Generated by packages/shared-constants/scripts/generate-client-css.ts from design-system.ts - DO NOT EDIT */
/*
 * Regenerate from the shared tokens with:
 *   cd packages/shared-constants && bun run generate:client-css
 * scripts/ci/check-hosted-css.sh regenerates it and fails a push that left it behind.
 *
 * Every --color-* holds a bare \`r g b\` triple (no commas), so a Tailwind config
 * composes an alpha onto it: rgb(var(--color-x) / <alpha-value>). One dark class
 * on the root swaps the whole set.
 *
 * ${rows.length} pairings measured from the token values (WCAG 2.x, text ${TEXT_FLOOR}:1),
 * closest to its floor: ${weakest.ratio.toFixed(2)}:1 (${weakest.scheme} ${weakest.what}).
 */
${body}
`;
}

/** `--out-dir <dir>` writes each block under `<dir>/<repo path>` — the staleness check renders into a temp dir. */
function outputRoot(argv: readonly string[]): string {
  const at = argv.indexOf('--out-dir');
  if (at === -1) {
    return REPO_ROOT;
  }
  const target = argv[at + 1];
  if (!target) {
    throw new Error('--out-dir needs a path');
  }
  return resolve(process.cwd(), target);
}

if (import.meta.main) {
  const out = resolve(outputRoot(process.argv.slice(2)), WEB_CSS_PATH);
  const css = renderClientCss();
  mkdirSync(dirname(out), { recursive: true });
  writeFileSync(out, css, 'utf8');
  console.log(`client css (web): ${css.length} bytes -> ${relative(process.cwd(), out) || out}`);
}

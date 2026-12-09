// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Proper nouns the UI renders verbatim: channel names, browsers, the wordmark, map credits
// ABOUTME: Data, not copy: identical in all five locales, never routed through t()

import type { SigninExtensionBrowser } from './connect-plan';

/**
 * How each messaging channel writes its own name.
 *
 * These are trademarks. They do not get translated and they do not vary by
 * locale, which is why they live here rather than in the translation corpus —
 * a translator seeing "Messenger" in a list of strings has no way to know it
 * is a product rather than the ordinary noun.
 *
 * Where the server supplies a channel label it stays authoritative: the
 * onboarding picker reads `display_name` off `/api/messaging/channels/available`
 * and the conversation badge reads `channel.label`. This table is for the
 * settings tab, whose per-channel credential fields are static client config
 * and have no server payload to hang a name on.
 */
export const CHANNEL_BRAND = {
  whatsapp: 'WhatsApp',
  telegram: 'Telegram',
  slack: 'Slack',
  discord: 'Discord',
  messenger: 'Messenger',
} as const;

/** A messaging channel this client knows how to configure. */
export type ChannelBrandId = keyof typeof CHANNEL_BRAND;

/**
 * How each data source and coaching platform writes its own name, keyed by the
 * provider id the server sends. The server already names a mirrored backend
 * as the athlete knows it (`sciotte_garmin` arrives as `garmin`), so this
 * table holds brands only. Trademarks, so data rather than copy, and spelled
 * as their owner spells them: WHOOP and COROS are all capitals.
 *
 * The one table on the web: a surface that names a provider
 * without a server `display_name` to hand reads it here.
 */
export const PROVIDER_BRAND = {
  garmin: 'Garmin',
  strava: 'Strava',
  wahoo: 'Wahoo',
  whoop: 'WHOOP',
  polar: 'Polar',
  coros: 'COROS',
  fitbit: 'Fitbit',
  suunto: 'Suunto',
  intervals_icu: 'Intervals.icu',
  trainingpeaks: 'TrainingPeaks',
} as const;

/**
 * The accounts an athlete signs in with, to Dravr or to a provider, as their
 * owners write them. A provider sign-in on one of these is turned down by it
 * before the provider sees anything, so the failure names it (carnet#2050).
 */
export const IDENTITY_PROVIDER_BRAND = {
  google: 'Google',
  apple: 'Apple',
} as const;

/**
 * Garmin Connect named in full, with its mark, as Garmin's API brand
 * guidelines ask of the connect card and button of the official integration:
 * never abbreviated or restyled (carnet#1154). A trademark, so data.
 */
export const GARMIN_CONNECT_BRAND = 'Garmin Connect\u2122';

/** A provider id {@link PROVIDER_BRAND} names. */
export type ProviderBrandId = keyof typeof PROVIDER_BRAND;

/** The brand of `provider`, or `null` for an id the table does not know. */
export function providerBrand(provider: string): string | null {
  return Object.prototype.hasOwnProperty.call(PROVIDER_BRAND, provider)
    ? PROVIDER_BRAND[provider as ProviderBrandId]
    : null;
}

/**
 * The name a surface prints for the provider id `id` when no server
 * `display_name` is to hand: its brand, and for an id the brand table does
 * not know, the id with its first letter capitalised.
 */
export function providerName(id: string): string {
  const known = providerBrand(id.toLowerCase());
  if (known !== null) return known;
  return id.length === 0 ? id : `${id.charAt(0).toUpperCase()}${id.slice(1)}`;
}

/**
 * How Dravr writes its own name.
 *
 * A proper noun, so it is data rather than copy: the wordmark is identical in
 * all five locales and must never travel through `t()`, where a translator
 * would see an ordinary-looking five-letter string with no way to know it is
 * the product's name. Every surface that draws the lockup — the login hero
 * among them — reads it from here so the five letters exist once.
 */
export const PRODUCT_WORDMARK = 'DRAVR' as const;

/**
 * The credits Esri's two raster layers carry on the map.
 *
 * Worded exactly as obstaque's maps print them, so the same imagery is
 * credited the same way in every dravr product: the imagery's sources for
 * World Imagery (Maxar's imagery is credited as Vantor since its rebrand), and
 * the survey agencies behind World Topographic Map. Proper nouns throughout,
 * so they are data rather than copy and never travel through `t()`.
 */
export const ESRI_WORLD_IMAGERY_ATTRIBUTION = 'Imagery © Esri, Vantor, Earthstar Geographics';
export const ESRI_WORLD_TOPO_ATTRIBUTION = '© Esri, USGS, NOAA';

/**
 * How each browser the Dravr sign-in extension installs into writes its own
 * name, keyed by `SigninExtensionBrowser`: the install button names the
 * browser ("for Chrome"). Trademarks, so data rather than copy. The hosted
 * pages' `signin_extension.js` carries the same names, since a server-rendered
 * classic script cannot import this package.
 */
export const SIGNIN_EXTENSION_BROWSER_NAMES = {
  chrome: 'Chrome',
  edge: 'Edge',
  firefox: 'Firefox',
} as const satisfies Record<SigninExtensionBrowser, string>;

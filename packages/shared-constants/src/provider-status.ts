// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The chat header's provider line — which providers still sync, that a reconnect is needed, or that none are connected
// ABOUTME: Shared so the phone and the web say the same thing in the same state

import { countKey } from '@pierre/chat-utils';
import { PROVIDERS_CONNECTED_KEYS } from './count-keys';

/** The fields the line reads off a provider row, from the providers status call. */
export interface ProviderStatusRow {
  connected: boolean;
  display_name: string;
  /** A connected provider whose session must be renewed before it syncs again. */
  needs_reauth?: boolean;
}

/**
 * The line a chat header shows when the thread has no group and no coach
 * handle to name: the providers the coach can actually read, or that there are
 * none.
 *
 * `loaded` gates it. The web app starts with an empty provider list, so a line
 * derived from that alone tells a connected athlete "no provider connected"
 * for as long as the status call is in flight.
 *
 * A connection flagged `needs_reauth` is still `connected` on the wire, but
 * the coach reads nothing new through it, so it is never named as connected:
 * only the rows still syncing are. When none is and a flagged one is, the
 * line says a reconnect is needed; the app-shell banner names which.
 *
 * One rule because the phone app once said nothing at all in this state — an athlete whose
 * Strava session had died saw an ordinary header and a coach that had quietly
 * stopped citing their activities, with nothing anywhere saying why
 * (carnet#231).
 *
 * `language` picks the participle's number through [`countKey`]; the names
 * are always at least one here, so it never meets a zero.
 */
export function providerStatusLine(
  t: (key: string, vars?: Record<string, string>) => string,
  providers: readonly ProviderStatusRow[] | null | undefined,
  loaded: boolean,
  language: string | undefined,
): string | null {
  if (!loaded) return null;
  const connected = (providers ?? []).filter((p) => p.connected);
  const syncing = connected.filter((p) => !p.needs_reauth);
  if (syncing.length === 0 && connected.length > 0) return t('providers.reconnectNeeded');
  // Two rows can carry one name — the `sciotte` mirror and the `strava` OAuth
  // row are both "Strava" — and the line names the provider, not the backend.
  const names = [...new Set(syncing.map((p) => p.display_name))];
  if (names.length === 0) return t('chat.noProviderStatus');
  return t(countKey(names.length, language, PROVIDERS_CONNECTED_KEYS), { providers: names.join(', ') });
}

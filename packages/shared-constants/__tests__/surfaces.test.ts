// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the settings destinations to SETTINGS_PANES alone, and each pane to its web route
// ABOUTME: The ids USER_SURFACES used to repeat them under resolve nowhere, and every server-named screen resolves

import { describe, expect, it } from 'vitest';
import {
  NOTIFICATION_SCREEN_SURFACES,
  SETTINGS_PANES,
  USER_SURFACES,
  settingsPaneWebRoute,
  type SettingsPaneId,
} from '../src';
import { destinationRoute } from '../src/surfaces';

/** Every pane's web route, written out so a moved route fails here. */
const PANE_ROUTES: ReadonlyArray<[SettingsPaneId, string]> = [
  ['profile', 'settings/profile'],
  ['physiology', 'settings/physiology'],
  ['connections', 'settings/connections'],
  ['agendas', 'settings/agendas'],
  ['gear', 'settings/gear'],
  ['tokens', 'settings/tokens'],
  ['api-keys', 'settings/api-keys'],
  ['coaching', 'settings/coaching'],
  ['messaging', 'settings/messaging'],
  ['notifications', 'settings/notifications'],
  ['memory', 'settings/memory'],
  ['privacy', 'settings/privacy'],
  ['about', 'settings/about'],
  ['account', 'settings/account'],
];

describe('settings destinations', () => {
  it('lists every pane the route table covers, and no other', () => {
    expect(SETTINGS_PANES.map((pane) => pane.id)).toEqual(PANE_ROUTES.map(([id]) => id));
  });

  it.each(PANE_ROUTES)('serves %s at %s', (id, web) => {
    expect(destinationRoute(id)).toBe(web);
    expect(settingsPaneWebRoute(id)).toBe(web);
  });

  it('declares no settings destination a second time among the top-level surfaces', () => {
    // USER_SURFACES used to carry profile, data-providers, coaching-style,
    // messaging, connected-apps, privacy and memory beside the panes, and the
    // app navigated through both.
    expect(USER_SURFACES.map((surface) => surface.id)).toEqual([
      'home',
      'plan',
      'chat',
      'discover',
      'notification-center',
      'whats-new',
      'usage',
      'admin-console',
    ]);
    const settingsRoutes = USER_SURFACES.filter(
      (surface) => surface.web === 'settings' || surface.web.startsWith('settings/'),
    );
    expect(settingsRoutes).toEqual([]);
  });

  it('resolves none of the ids the settings destinations were duplicated under', () => {
    for (const retired of ['data-providers', 'coaching-style', 'connected-apps']) {
      expect(destinationRoute(retired)).toBeNull();
    }
  });

  it('shares one id space between the two lists, so an id names one row', () => {
    const paneIds = new Set<string>(SETTINGS_PANES.map((pane) => pane.id));
    expect(USER_SURFACES.filter((surface) => paneIds.has(surface.id)).map((s) => s.id)).toEqual([]);
  });

  it('resolves a top-level surface through the same lookup', () => {
    expect(destinationRoute('chat')).toBe('chat');
    expect(destinationRoute('usage')).toBe('usage');
    expect(destinationRoute('plan')).toBe('plan');
    expect(destinationRoute('admin-console')).toBe('users');
    expect(destinationRoute('nowhere')).toBeNull();
  });

  it.each(Object.entries(NOTIFICATION_SCREEN_SURFACES))(
    'resolves the %s notification screen to a destination the server named (%s)',
    (_screen, id) => {
      // The server writes this map. A destination id it names that neither
      // list declares is a notification tap that navigates nowhere.
      expect(destinationRoute(id)).not.toBeNull();
    },
  );
});

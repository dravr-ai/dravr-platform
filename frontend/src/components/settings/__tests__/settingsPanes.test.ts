// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Asserts web's settings tab table is derived from the shared pane declaration, not typed twice
// ABOUTME: Icons are the one per-pane thing typed here; ids, names, hints and grouping come from the declaration

import { describe, it, expect } from 'vitest';
import { SETTINGS_PANES, settingsPaneSections } from '@pierre/shared-constants';
import { SETTINGS_TABS } from '../settingsTabs';

describe('settings pane parity — web', () => {
  it('lists exactly the declared panes, in declaration order', () => {
    const declared = SETTINGS_PANES;
    expect(SETTINGS_TABS.map((tab) => tab.id)).toEqual(declared.map((pane) => pane.id));
    expect(SETTINGS_TABS.map((tab) => tab.nameKey)).toEqual(declared.map((pane) => pane.nameKey));
    expect(SETTINGS_TABS.map((tab) => tab.hintKey)).toEqual(declared.map((pane) => pane.hintKey));
  });

  it('gives every pane an icon', () => {
    // The icons are the one thing that cannot live in the shared declaration.
    // A pane added there with no glyph here renders a hole in the rail.
    expect(SETTINGS_TABS.filter((tab) => tab.icon === undefined)).toEqual([]);
  });

  it('offers no AI-provider pane', () => {
    // The per-athlete provider pane asked for Gemini, Groq, Cohere and local
    // keys, stored them, and changed nothing about the coaching that followed.
    expect(SETTINGS_TABS.map((tab) => String(tab.id))).not.toContain('llm');
    expect(SETTINGS_PANES.map((pane) => String(pane.id))).not.toContain('llm');
    expect(SETTINGS_PANES.some((pane) => pane.nameKey === 'settingsTabs.ai')).toBe(false);
  });

  it('groups Account and About as the declaration does', () => {
    // The two panes that group several things render their sections from
    // this list, in this order.
    expect([...settingsPaneSections('account')]).toEqual([
      'account-status',
      'usage',
      'security',
      'connected-mcp-apps',
      'sign-out',
    ]);
    // What's new leads About, drawn only for an account with its flag (carnet#2016).
    expect([...settingsPaneSections('about')]).toEqual(['whats-new', 'version', 'help', 'legal']);
  });

  it('leaves a single-destination pane with no section list to disagree about', () => {
    // `holds` is only for panes that group several things. A pane with one
    // destination has nothing to order, and inventing a one-entry list for it
    // would be data nothing reads.
    const grouped = SETTINGS_PANES.filter((pane) => pane.holds !== undefined).map((pane) => pane.id);
    expect(grouped).toEqual(['about', 'account']);
  });
});

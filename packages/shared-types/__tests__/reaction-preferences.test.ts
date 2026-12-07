// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the reaction choice parser — each of the three choices read as sent, anything else refused (carnet#2022)
// ABOUTME: Red if a malformed body is read as a choice instead of refused

import { describe, expect, it } from 'vitest';
import { isReactionChoice, parseReactionPreferences, REACTION_CHOICES } from '../src/reaction-preferences';

describe('parseReactionPreferences', () => {
  it('reads each choice', () => {
    expect(parseReactionPreferences({ reactions: 'every' })).toEqual({ reactions: 'every' });
    expect(parseReactionPreferences({ reactions: 'key' })).toEqual({ reactions: 'key' });
    expect(parseReactionPreferences({ reactions: 'off' })).toEqual({ reactions: 'off' });
    expect(parseReactionPreferences({ reactions: 'off', later_field: 1 })).toEqual({ reactions: 'off' });
  });

  it('rejects a body that is not one, rather than reading it as a default', () => {
    expect(parseReactionPreferences(null)).toBeNull();
    expect(parseReactionPreferences({})).toBeNull();
    expect(parseReactionPreferences({ reactions: 'all' })).toBeNull();
    expect(parseReactionPreferences({ reactions: 'Key' })).toBeNull();
    expect(parseReactionPreferences({ reactions: null })).toBeNull();
    expect(parseReactionPreferences({ reactions: true })).toBeNull();
    expect(parseReactionPreferences({ reaction: 'key' })).toBeNull();
    expect(parseReactionPreferences([{ reactions: 'key' }])).toBeNull();
  });
});

describe('isReactionChoice', () => {
  it('accepts the three choices, in the order they are offered, and nothing else', () => {
    expect(REACTION_CHOICES).toEqual(['every', 'key', 'off']);
    for (const choice of REACTION_CHOICES) expect(isReactionChoice(choice)).toBe(true);
    expect(isReactionChoice('daily')).toBe(false);
    expect(isReactionChoice(undefined)).toBe(false);
  });
});

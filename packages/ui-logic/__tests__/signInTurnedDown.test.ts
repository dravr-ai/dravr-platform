// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins how a turned-down sign-in is worded: the provider's reason quoted, then the way on
// ABOUTME: A window offering Google and Apple points the athlete at them; a reason-less answer keeps the advice

import { describe, it, expect } from 'vitest';
import { signInTurnedDown } from '../src/signInTurnedDown';

// Echoes each key with its params, so the test reads which words were chosen.
const t = (key: string, params?: Record<string, string>): string =>
  params ? `${key}(${Object.entries(params).map(([k, v]) => `${k}=${v}`).join(',')})` : key;

describe('signInTurnedDown', () => {
  it("quotes the provider's reason and points an email sign-in at Google and Apple", () => {
    expect(signInTurnedDown(t, 'Strava', 'Strava', "  Couldn't find this account ", true)).toBe(
      "shell.sciotteTurnedDownReason(provider=Strava,reason=Couldn't find this account) "
        + 'shell.sciotteTurnedDownAdviceMethods(provider=Strava)',
    );
  });

  it('gives the plain advice where the window offers no method choice', () => {
    expect(signInTurnedDown(t, 'Garmin', 'Garmin', 'Invalid password', false)).toBe(
      'shell.sciotteTurnedDownReason(provider=Garmin,reason=Invalid password) shell.sciotteTurnedDownAdvice',
    );
  });

  // carnet#2050: Strava never saw a password Google refused.
  it('names Google, not the provider, when Google turned the sign-in down', () => {
    expect(signInTurnedDown(t, 'Strava', 'Google', 'Wrong password', false)).toBe(
      'shell.sciotteTurnedDownReason(provider=Google,reason=Wrong password) shell.sciotteTurnedDownAdvice',
    );
  });

  it('keeps the advice alone when the provider gave no reason', () => {
    expect(signInTurnedDown(t, 'Strava', 'Strava', '   ', true)).toBe('shell.sciotteTurnedDownAdviceMethods(provider=Strava)');
    expect(signInTurnedDown(t, 'Garmin', 'Garmin', null, false)).toBe('shell.sciotteTurnedDownAdvice');
  });
});

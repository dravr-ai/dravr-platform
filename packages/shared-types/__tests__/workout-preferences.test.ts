// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the workout preferences parser — either choice read as sent, anything else refused (carnet#2019)
// ABOUTME: Red if a malformed body is read as a choice instead of refused

import { describe, expect, it } from 'vitest';
import { parseWorkoutPreferences } from '../src/workout-preferences';

describe('parseWorkoutPreferences', () => {
  it('reads either choice', () => {
    expect(parseWorkoutPreferences({ credit_dravr: true })).toEqual({ credit_dravr: true });
    expect(parseWorkoutPreferences({ credit_dravr: false })).toEqual({ credit_dravr: false });
    expect(parseWorkoutPreferences({ credit_dravr: false, later_field: 1 })).toEqual({ credit_dravr: false });
  });

  it('rejects a body that is not one, rather than reading it as a default', () => {
    expect(parseWorkoutPreferences(null)).toBeNull();
    expect(parseWorkoutPreferences({})).toBeNull();
    expect(parseWorkoutPreferences({ credit_dravr: 'yes' })).toBeNull();
    expect(parseWorkoutPreferences({ credit_dravr: null })).toBeNull();
    expect(parseWorkoutPreferences({ creditDravr: true })).toBeNull();
    expect(parseWorkoutPreferences([{ credit_dravr: true }])).toBeNull();
  });
});

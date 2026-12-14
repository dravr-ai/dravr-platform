// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the own-cohort parser and the banner rule — a well-formed body reads through, a malformed one is rejected
// ABOUTME: Red if Home could show the alpha banner to an ended, staff or non-member account (carnet#2026)

import { describe, expect, it } from 'vitest';
import { alphaBannerUntil, parseOwnCohort } from '../src/cohort';

describe('parseOwnCohort', () => {
  it('reads a membership, an ended one and none', () => {
    expect(parseOwnCohort({ cohort: 'alpha', until: '2027-01-31', active: true })).toEqual({
      cohort: 'alpha',
      until: '2027-01-31',
      active: true,
    });
    expect(parseOwnCohort({ cohort: 'staff', until: null, active: true })).toEqual({
      cohort: 'staff',
      until: null,
      active: true,
    });
    expect(parseOwnCohort({ cohort: null, until: null, active: false })).toEqual({
      cohort: null,
      until: null,
      active: false,
    });
  });

  it('rejects an unknown cohort, a malformed day, a missing key or a non-object', () => {
    expect(parseOwnCohort({ cohort: 'beta', until: null, active: true })).toBeNull();
    expect(parseOwnCohort({ cohort: 'alpha', until: '31/01/2027', active: true })).toBeNull();
    expect(parseOwnCohort({ cohort: 'alpha', until: '2027-01-31' })).toBeNull();
    expect(parseOwnCohort({ until: null, active: false })).toBeNull();
    expect(parseOwnCohort(null)).toBeNull();
    expect(parseOwnCohort([])).toBeNull();
  });
});

describe('alphaBannerUntil', () => {
  it('names the last day of an alpha membership that holds now', () => {
    expect(alphaBannerUntil({ cohort: 'alpha', until: '2027-01-31', active: true })).toBe('2027-01-31');
  });

  it('shows nothing for an ended, open-ended, staff or absent membership', () => {
    expect(alphaBannerUntil({ cohort: 'alpha', until: '2027-01-31', active: false })).toBeNull();
    expect(alphaBannerUntil({ cohort: 'alpha', until: null, active: true })).toBeNull();
    expect(alphaBannerUntil({ cohort: 'staff', until: '2027-01-31', active: true })).toBeNull();
    expect(alphaBannerUntil({ cohort: null, until: null, active: false })).toBeNull();
    expect(alphaBannerUntil(null)).toBeNull();
    expect(alphaBannerUntil(undefined)).toBeNull();
  });
});

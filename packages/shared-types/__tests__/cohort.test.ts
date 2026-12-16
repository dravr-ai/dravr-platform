// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the own-cohort parser and the banner rule — a well-formed body reads through, a malformed one is rejected
// ABOUTME: Red if Home could show the alpha banner to an ended, staff or non-member account (carnet#2026)

import { describe, expect, it } from 'vitest';
import { alphaBannerUntil, parseOwnCohort } from '../src/cohort';

describe('parseOwnCohort', () => {
  it.each([
    { cohort: 'alpha', until: '2027-01-31', active: true, founding_offer: true },
    { cohort: 'alpha', until: '2027-01-31', active: false, founding_offer: true },
    { cohort: 'staff', until: null, active: true, founding_offer: false },
    { cohort: 'founding_coach', until: null, active: true, founding_offer: false },
    { cohort: null, until: null, active: false, founding_offer: false },
  ])('reads $cohort, active $active', (body) => {
    expect(parseOwnCohort(body)).toEqual(body);
  });

  it('rejects an unknown cohort, a malformed day, a missing key or a non-object', () => {
    expect(parseOwnCohort({ cohort: 'beta', until: null, active: true, founding_offer: false })).toBeNull();
    expect(parseOwnCohort({ cohort: 'alpha', until: '31/01/2027', active: true, founding_offer: false })).toBeNull();
    expect(parseOwnCohort({ cohort: 'alpha', until: '2027-01-31', founding_offer: false })).toBeNull();
    expect(parseOwnCohort({ cohort: 'alpha', until: '2027-01-31', active: true })).toBeNull();
    expect(parseOwnCohort({ until: null, active: false, founding_offer: false })).toBeNull();
    expect(parseOwnCohort(null)).toBeNull();
    expect(parseOwnCohort([])).toBeNull();
  });
});

describe('alphaBannerUntil', () => {
  it('names the last day of an alpha membership that holds now', () => {
    expect(alphaBannerUntil({ cohort: 'alpha', until: '2027-01-31', active: true, founding_offer: false })).toBe('2027-01-31');
  });

  it('shows nothing for an ended, open-ended, staff or absent membership', () => {
    expect(alphaBannerUntil({ cohort: 'alpha', until: '2027-01-31', active: false, founding_offer: false })).toBeNull();
    expect(alphaBannerUntil({ cohort: 'alpha', until: null, active: true, founding_offer: false })).toBeNull();
    expect(alphaBannerUntil({ cohort: 'staff', until: '2027-01-31', active: true, founding_offer: false })).toBeNull();
    expect(alphaBannerUntil({ cohort: null, until: null, active: false, founding_offer: false })).toBeNull();
    expect(alphaBannerUntil(null)).toBeNull();
    expect(alphaBannerUntil(undefined)).toBeNull();
  });
});

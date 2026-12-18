// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Proves a turn refused at the monthly replies reads into the right card — own plan, coach's pool or spent extras cap
// ABOUTME: Through both carriers (a failed frame and a refused turn's body), and never for any other failure

import { describe, it, expect } from 'vitest';
import { TurnFailedError, TurnRequestError } from '@pierre/api-client';
import { MONTHLY_REPLIES_LIMIT_TYPE, replyLimitCard } from '../src';

const RESETS_AT = '2027-02-01T00:00:00Z';
const CAP_RESETS_AT = '2027-01-14T00:00:00Z';

/** The details `AppError::quota_exceeded` writes for the monthly replies, plus what the allowance adds. */
function monthly(extra: Record<string, unknown> = {}): Record<string, unknown> {
  return { limit_type: MONTHLY_REPLIES_LIMIT_TYPE, current: 100, limit: 100, resets_at: RESETS_AT, ...extra };
}

/** A `failed` frame, as the turn stream raises it. */
function failed(details: unknown, code = 'QuotaExceeded'): TurnFailedError {
  return new TurnFailedError('Monthly replies used', code, details, 429);
}

describe('replyLimitCard', () => {
  it('reads the reader’s own allowance from a failed frame', () => {
    expect(replyLimitCard(failed(monthly()))).toEqual({ kind: 'own', limit: 100, resetsAt: RESETS_AT });
  });

  it('reads the same refusal arriving as a refused turn’s body', () => {
    const refused = new TurnRequestError('quota', 429, { code: 'QuotaExceeded', details: monthly() });
    expect(replyLimitCard(refused)).toEqual({ kind: 'own', limit: 100, resetsAt: RESETS_AT });
  });

  it('reads a failed frame that named no status', () => {
    const frame = new TurnFailedError('Monthly replies used', 'QuotaExceeded', monthly(), null);
    expect(replyLimitCard(frame)?.kind).toBe('own');
  });

  it('carries extras that are off, so the card can offer to turn them on', () => {
    const card = replyLimitCard(
      failed(monthly({ extra_replies: { state: 'off', cap: null, used: null, resets_at: null } })),
    );
    expect(card).toEqual({
      kind: 'own',
      limit: 100,
      resetsAt: RESETS_AT,
      extras: { state: 'off', cap: null, resetsAt: null },
    });
  });

  it('reads the coach’s pool, with no extras to offer', () => {
    expect(replyLimitCard(failed(monthly({ coach_pool: true })))).toEqual({
      kind: 'pool',
      limit: 100,
      resetsAt: RESETS_AT,
    });
  });

  it('reads a spent extras cap, dated by the cap’s own window', () => {
    const card = replyLimitCard(
      failed(monthly({ extra_replies: { state: 'live', cap: 50, used: 50, resets_at: CAP_RESETS_AT } })),
    );
    expect(card).toEqual({
      kind: 'extrasCap',
      limit: 100,
      resetsAt: CAP_RESETS_AT,
      extras: { state: 'live', cap: 50, resetsAt: CAP_RESETS_AT },
    });
  });

  it('reads live extras with room under the cap as the reader’s own allowance', () => {
    const card = replyLimitCard(
      failed(monthly({ extra_replies: { state: 'live', cap: 50, used: 12, resets_at: CAP_RESETS_AT } })),
    );
    expect(card?.kind).toBe('own');
    expect(card?.resetsAt).toBe(RESETS_AT);
  });

  it('reads held extras with a spent cap as the cap, should the wire carry one', () => {
    const card = replyLimitCard(
      failed(monthly({ extra_replies: { state: 'held', cap: 50, used: 50, resets_at: CAP_RESETS_AT } })),
    );
    expect(card?.kind).toBe('extrasCap');
  });

  it('reads held extras, which carry no cap or count today, as the reader’s own allowance', () => {
    const card = replyLimitCard(
      failed(monthly({ extra_replies: { state: 'held', cap: null, used: null, resets_at: null } })),
    );
    expect(card?.kind).toBe('own');
    expect(card?.extras?.state).toBe('held');
  });

  it('leaves a refusal with no readable day or limit to the plain quota sentence', () => {
    expect(replyLimitCard(failed(monthly({ resets_at: '' })))).toBeNull();
    expect(replyLimitCard(failed(monthly({ resets_at: 'soon' })))).toBeNull();
    expect(replyLimitCard(failed(monthly({ limit: undefined })))).toBeNull();
  });

  it('draws no card for any other failure', () => {
    expect(replyLimitCard(failed({ limit_type: 'daily_messages', limit: 50, resets_at: RESETS_AT }))).toBeNull();
    expect(replyLimitCard(failed(monthly(), 'ResourceUnavailable'))).toBeNull();
    expect(replyLimitCard(failed(null))).toBeNull();
    expect(replyLimitCard(new Error('network'))).toBeNull();
    expect(replyLimitCard(null)).toBeNull();
    expect(replyLimitCard(undefined)).toBeNull();
  });
});

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Reads a turn refused at the monthly replies into the in-thread card's model: own allowance, coach's pool, or extras cap
// ABOUTME: The same reading the server's messaging reply makes (reply_allowance::spent_allowance_reply), so the web and a chat app agree

import { TurnFailedError } from '@pierre/api-client';
import type { ExtraRepliesState } from '@pierre/shared-types';
import { MONTHLY_REPLIES_LIMIT_TYPE, resetInstant } from './apiError';

/**
 * Which spent allowance refused the turn.
 *
 * - `own`: the reader's own plan's replies.
 * - `pool`: their human coach's pool, which the reader cannot raise.
 * - `extrasCap`: the reader's extra replies sell and their monthly cap is spent.
 */
export type ReplyLimitKind = 'own' | 'pool' | 'extrasCap';

/** Where the reader's extra replies stand, when the refusal names them. */
export interface ReplyLimitExtras {
  state: ExtraRepliesState;
  /** The monthly cap; `null` unless they sell (`live`). */
  cap: number | null;
  /** When the cap's window starts again (RFC 3339), while they sell. */
  resetsAt: string | null;
}

/** What the in-thread card draws for a turn refused at the monthly replies. */
export interface ReplyLimitCardModel {
  kind: ReplyLimitKind;
  /** The replies the plan (or the coach's pool) carries this period. */
  limit: number;
  /**
   * The day the words name: when the plan's replies come back, or for
   * `extrasCap` when the extras cap starts again.
   */
  resetsAt: string;
  /** Present when the refusal names the reader's own extra replies — never for `pool`. */
  extras?: ReplyLimitExtras;
}

/** The server code a refusal at a usage limit carries. */
const QUOTA_EXCEEDED_CODE = 'QuotaExceeded';

/** The refusal's `code` and `details`, from a `failed` frame or a refused turn's body. */
function refusalOf(err: unknown): { code: unknown; details: unknown } | null {
  if (err instanceof TurnFailedError) return { code: err.code, details: err.details };
  const data = (err as { response?: { data?: { code?: unknown; details?: unknown } } } | null)
    ?.response?.data;
  return data ? { code: data.code, details: data.details } : null;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function wholeNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/**
 * The extras the refusal names. The server sends them only for the payer's
 * own allowance, and only when its plan sells them.
 */
function readExtras(value: unknown): ReplyLimitExtras | undefined {
  const extras = asRecord(value);
  if (extras === null || typeof extras.state !== 'string') return undefined;
  return {
    state: extras.state as ExtraRepliesState,
    cap: wholeNumber(extras.cap),
    resetsAt: resetInstant(extras.resets_at),
  };
}

/**
 * The card for a turn refused at the monthly replies, or `null` for any other
 * failure — and for a refusal missing the limit or a readable reset day,
 * which keeps the plain quota sentence, as the server's own reply does.
 *
 * Read in the server's order: extras whose cap is spent (live or held, with
 * `used` at or past `cap`), then the coach's pool, then the reader's own
 * plan. The server never names extras on a pooled refusal, so the first two
 * cannot both hold. Today a `held` state carries no cap or count on the
 * wire (`ExtrasStanding::details`), so it reads as `own` until it does.
 */
export function replyLimitCard(err: unknown): ReplyLimitCardModel | null {
  const refusal = refusalOf(err);
  if (refusal?.code !== QUOTA_EXCEEDED_CODE) return null;
  const details = asRecord(refusal.details);
  if (details?.limit_type !== MONTHLY_REPLIES_LIMIT_TYPE) return null;
  const limit = wholeNumber(details.limit);
  const resetsAt = resetInstant(details.resets_at);
  if (limit === null || resetsAt === null) return null;

  const extras = readExtras(details.extra_replies);
  const rawExtras = asRecord(details.extra_replies);
  const used = wholeNumber(rawExtras?.used);
  if (
    (extras?.state === 'live' || extras?.state === 'held') &&
    extras.cap !== null &&
    used !== null &&
    used >= extras.cap &&
    extras.resetsAt !== null
  ) {
    return { kind: 'extrasCap', limit, resetsAt: extras.resetsAt, extras };
  }
  if (details.coach_pool === true) return { kind: 'pool', limit, resetsAt };
  return extras === undefined ? { kind: 'own', limit, resetsAt } : { kind: 'own', limit, resetsAt, extras };
}

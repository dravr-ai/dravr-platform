// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Reads the extra-replies monthly cap an athlete typed, against the bounds the server checks
// ABOUTME: Checked before sending, because the server's refusal of a cap out of range names no reason to word

/** The cap's bounds, as `PUT /api/billing/extra-replies` checks them. */
const EXTRA_REPLIES_CAP_MIN = 1;
const EXTRA_REPLIES_CAP_MAX = 10_000;

/**
 * The cap typed, read: `null` for an empty field, the number for a whole
 * number in range, `undefined` for anything else. A pattern rather than
 * `Number()`, which takes `1e3` and `5.0`.
 */
export function parseExtraRepliesCap(typed: string): number | null | undefined {
  const trimmed = typed.trim();
  if (trimmed === '') return null;
  if (!/^\d+$/.test(trimmed)) return undefined;
  const cap = Number(trimmed);
  return cap >= EXTRA_REPLIES_CAP_MIN && cap <= EXTRA_REPLIES_CAP_MAX ? cap : undefined;
}

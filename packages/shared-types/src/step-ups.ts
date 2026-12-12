// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The wire shapes of an app's refused ask the athlete can approve in the Dravr app: the list, and the approval's challenge
// ABOUTME: With their parsers: a body of any other shape reads as null, never as a half-filled ask (carnet#1833)

import type { PasskeyChallenge, PasskeyRequestOptionsJson } from './passkeys';

/**
 * What an ask wants: a single-use look at named health streams beyond the
 * grant, or leave to propose records to named streams. The server's
 * `PendingStepUpKind`, as it serializes it.
 */
export type PendingStepUpKind = 'one_off_read' | 'agent_write';

/** One refused ask still waiting for the athlete, as `GET /api/me/step-ups` lists it. */
export interface PendingStepUp {
  /** The ask's id, which its approval and decline name. */
  id: string;
  /** The app's OAuth client id. */
  client_id: string;
  /** The name the app registered; `null` when it gave none. */
  client_name: string | null;
  /** The host the app is reached at, when the server can tell. */
  client_host: string | null;
  kind: PendingStepUpKind;
  /** owl's stream names the app asked for (`labs.summary`). */
  streams: string[];
  /** The tool the app was refused while calling. */
  tool_name: string;
  /** When the ask lapses unless the app asks again (RFC 3339). */
  expires_at: string;
}

/**
 * `POST /api/me/step-ups/{id}/approval/options`: the consent wording the
 * passkey signs, rendered by the server, and the ceremony that signs it.
 * The lines are plain text, shown as they come: the server worded them and
 * its digest covers them, the button labels and the streams offered.
 */
export interface StepUpApprovalChallenge extends PasskeyChallenge {
  /** The consent sentences, in order. */
  lines: string[];
  /** The streams offered; for a read the athlete may untick some. */
  streams: string[];
  /** The approve button's words. */
  allow_label: string;
  /** The decline button's words. */
  deny_label: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isStringList(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === 'string');
}

function isKind(value: unknown): value is PendingStepUpKind {
  return value === 'one_off_read' || value === 'agent_write';
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === 'string';
}

/** Read one listed ask, or `null` for any other shape. */
function parsePendingStepUp(value: unknown): PendingStepUp | null {
  if (
    !isRecord(value) ||
    typeof value.id !== 'string' ||
    typeof value.client_id !== 'string' ||
    !isNullableString(value.client_name ?? null) ||
    !isNullableString(value.client_host ?? null) ||
    !isKind(value.kind) ||
    !isStringList(value.streams) ||
    typeof value.tool_name !== 'string' ||
    typeof value.expires_at !== 'string'
  ) {
    return null;
  }
  return {
    id: value.id,
    client_id: value.client_id,
    client_name: (value.client_name ?? null) as string | null,
    client_host: (value.client_host ?? null) as string | null,
    kind: value.kind,
    streams: value.streams,
    tool_name: value.tool_name,
    expires_at: value.expires_at,
  };
}

/** Read a `GET /api/me/step-ups` body (`{ step_ups: [...] }`): its asks, or `null` for any other shape. */
export function parsePendingStepUpList(body: unknown): PendingStepUp[] | null {
  if (!isRecord(body) || !Array.isArray(body.step_ups)) return null;
  const asks: PendingStepUp[] = [];
  for (const value of body.step_ups) {
    const ask = parsePendingStepUp(value);
    if (ask === null) return null;
    asks.push(ask);
  }
  return asks;
}

/** Read an approval's options body, or `null` for any other shape. */
export function parseStepUpApprovalChallenge(body: unknown): StepUpApprovalChallenge | null {
  if (
    !isRecord(body) ||
    typeof body.ceremony_id !== 'string' ||
    !isRecord(body.options) ||
    !isRecord(body.options.publicKey) ||
    typeof body.options.publicKey.challenge !== 'string' ||
    !isStringList(body.lines) ||
    !isStringList(body.streams) ||
    typeof body.allow_label !== 'string' ||
    typeof body.deny_label !== 'string'
  ) {
    return null;
  }
  return {
    ceremony_id: body.ceremony_id,
    options: { publicKey: body.options.publicKey as PasskeyRequestOptionsJson },
    lines: body.lines,
    streams: body.streams,
    allow_label: body.allow_label,
    deny_label: body.deny_label,
  };
}

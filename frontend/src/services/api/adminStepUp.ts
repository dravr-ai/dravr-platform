// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: An admin console action that yields a super-admin credential, confirmed with the admin's passkey when the server asks for it
// ABOUTME: Built here, not in the barrel: only the lazy admin screens reach it, so it stays out of the entry

import { apiErrorStatus, refusalReason } from '@pierre/ui-logic';
import type { PasskeyAssertionJson, PasskeyChallenge } from '@pierre/shared-types';
import { ceremonyDeclined, getAssertion, passkeysSupported } from '../../utils/webauthn';
import { axios } from './client';

/**
 * An action as `POST /api/admin/step-up/options` names it, tagged by
 * `action`. The server binds the passkey to every field, so each holds
 * exactly what the action's own request sends.
 */
export type AdminAction =
  | {
      action: 'create_token';
      service_name: string;
      service_description?: string;
      permissions?: string[];
      expires_in_days?: number;
    }
  | { action: 'rotate_token'; token_id: string; expires_in_days?: number }
  | { action: 'promote_user'; user_id: string }
  | { action: 'reset_admin_password'; user_id: string }
  | { action: 'reinstate_admin'; user_id: string };

/** The admin's passkey answer, as the action's request carries it under `passkey`. */
export interface PasskeyProof {
  ceremony_id: string;
  response: PasskeyAssertionJson;
}

/** Why an action that takes a passkey did not run. */
export type StepUpRefusalKind =
  /** The account has no passkey. */
  | 'noPasskey'
  /** Every passkey of the account is in its first 24 hours. */
  | 'onHold'
  /** The prompt was turned down or failed, or the passkey did not verify. */
  | 'notConfirmed'
  /** This browser cannot run the ceremony. */
  | 'unsupported';

/**
 * The action did not run for want of a passkey confirmation. Not the axios
 * error: the app toasts every 403 a mutation ends with, and this one has a
 * sentence of its own on the screen that asked.
 */
export class StepUpRefusedError extends Error {
  readonly kind: StepUpRefusalKind;
  /** When the first hold ends, for `onHold`. */
  readonly approvesAfter?: string;

  constructor(kind: StepUpRefusalKind, options: { approvesAfter?: string } = {}) {
    super(`Passkey confirmation: ${kind}`);
    this.name = 'StepUpRefusedError';
    this.kind = kind;
    this.approvesAfter = options.approvesAfter;
  }
}

const FORBIDDEN = 403;
/** `details.reason` of the 403 that asks for the passkey (pierre-services `admin_step_up`). */
const PASSKEY_REQUIRED = 'passkey_required';
const REFUSAL_KINDS: Record<string, StepUpRefusalKind> = {
  no_passkey: 'noPasskey',
  passkey_on_hold: 'onHold',
  passkey_not_confirmed: 'notConfirmed',
};

/** `error`, or the passkey refusal it carries. */
function asRefusal(error: unknown): unknown {
  const reason = apiErrorStatus(error) === FORBIDDEN ? refusalReason(error) : undefined;
  const kind = reason === undefined ? undefined : REFUSAL_KINDS[reason];
  if (kind === undefined) return error;
  const details = (error as { response?: { data?: { details?: { approves_after?: unknown } } } }).response?.data?.details;
  const until = details?.approves_after;
  return new StepUpRefusedError(kind, { approvesAfter: typeof until === 'string' ? until : undefined });
}

/** The passkey's answer for `action`, over a ceremony the server opens for it. */
async function prove(action: AdminAction): Promise<PasskeyProof> {
  if (!passkeysSupported()) {
    throw new StepUpRefusedError('unsupported');
  }
  const { data: challenge } = await axios.post<PasskeyChallenge>('/api/admin/step-up/options', action);
  try {
    return { ceremony_id: challenge.ceremony_id, response: await getAssertion(challenge) };
  } catch (error) {
    if (!ceremonyDeclined(error)) {
      console.error('The passkey prompt failed:', error);
    }
    throw new StepUpRefusedError('notConfirmed');
  }
}

/**
 * Run `send` with the admin's passkey proof for `action`.
 *
 * `takesPasskey` is what the screen knows of the action: true, and the prompt
 * comes first, one request after the click that started it, while the browser
 * still counts that click. False, and `send` runs as it is; the server alone
 * decides, so when it asks for the passkey after all (the account became an
 * admin since it was listed) the prompt follows and `send` runs again.
 *
 * Throws {@link StepUpRefusedError} when the passkey is what stopped it, and the
 * request's own error otherwise.
 */
export async function confirmWithPasskey<T>(
  action: AdminAction,
  takesPasskey: boolean,
  send: (passkey?: PasskeyProof) => Promise<T>,
): Promise<T> {
  if (!takesPasskey) {
    try {
      return await send();
    } catch (error) {
      if (apiErrorStatus(error) !== FORBIDDEN || refusalReason(error) !== PASSKEY_REQUIRED) {
        throw asRefusal(error);
      }
    }
  }
  try {
    return await send(await prove(action));
  } catch (error) {
    throw asRefusal(error);
  }
}

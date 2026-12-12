// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The asks outside apps were refused, for Connected apps: the list, the review's wording and ceremony, the passkey approval, the decline
// ABOUTME: Each step settles with an outcome rather than throwing, and rereads what it changed (carnet#1833)

import { useCallback, useState } from 'react';
import { useQuery, useQueryClient, type QueryKey } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { accountStatusRefusal, apiErrorStatus, refusalReason } from '@pierre/ui-logic';
import type { PendingStepUp, StepUpApprovalChallenge } from '@pierre/shared-types';
import { userApi } from '../services/api';
import { stepUpsApi } from '../services/api/stepUps';
import { ceremonyDeclined, getAssertion, passkeysSupported } from '../utils/webauthn';
import { retryList } from './usePasskeys';

/** How a review, an approval or a decline ended. */
export type StepUpOutcome =
  | { kind: 'approved' }
  | { kind: 'declined' }
  /** The ask is no longer waiting: answered elsewhere, lapsed, or its app's grant is gone. */
  | { kind: 'gone' }
  /** No passkey past its hold can approve: none at all, or each still on hold. */
  | { kind: 'needsActivePasskey' }
  /** The athlete or the browser turned the prompt down, or the assertion did not confirm. */
  | { kind: 'notConfirmed' }
  /** This browser cannot run the ceremony. */
  | { kind: 'unsupported' }
  /** What the passkey would sign is no longer what the server would store: the ask is read again. */
  | { kind: 'changed' }
  /** The account may not approve anything now (suspended, awaiting its email proof, terms not accepted). */
  | { kind: 'accountBlocked' }
  | { kind: 'failed'; error: unknown };

/** A review that opened: the wording to show and the ceremony an Allow answers. */
export type StepUpReview = { kind: 'ready'; challenge: StepUpApprovalChallenge } | StepUpOutcome;

// How the server's answers map to outcomes. The routes are pierre-routes-identity
// `oauth2/app_approval.rs`; one table, so a change of contract is one edit.
const FORBIDDEN = 403;
const NOT_FOUND = 404;
/** The terms rebuilt at approval are not the ones the ceremony was bound to. */
const CONFLICT = 409;
/** The ask, or the grant it would extend, is gone. */
const GONE = 410;
/** `details.reason` of a 403 the account's state answers, beside `AccountSuspended` / `AccountPending`. */
export const STEP_UP_ACCOUNT_BLOCKED_REASON = 'account_blocked';
/** `details.reason` of the 403 of a passkey proof that did not verify: the only approval 403 another try may cure. */
export const STEP_UP_PROOF_NOT_CONFIRMED_REASON = 'passkey_not_confirmed';

/** The asks waiting in this tenant. A server without passkeys answers 503 at once, not retried. */
export function useStepUps() {
  return useQuery<PendingStepUp[]>({
    queryKey: QUERY_KEYS.oauth.stepUps(),
    queryFn: () => stepUpsApi.list(),
    retry: retryList,
  });
}

/** Whether a 403 is the account's state rather than the passkey or the ask. */
function accountBlocked(error: unknown): boolean {
  return accountStatusRefusal(error) !== null || refusalReason(error) === STEP_UP_ACCOUNT_BLOCKED_REASON;
}

/** Whether the athlete holds a passkey past its hold, read from the server; `true` when unknown. */
async function holdsActivePasskey(): Promise<boolean> {
  try {
    const now = Date.now();
    return (await userApi.listPasskeys()).some((passkey) => Date.parse(passkey.approves_after) <= now);
  } catch {
    return true;
  }
}

/** Whether ask `id` is no longer listed, read from the server; `false` when unknown. */
async function askGone(id: string): Promise<boolean> {
  try {
    return !(await stepUpsApi.list()).some((ask) => ask.id === id);
  } catch {
    return false;
  }
}

/** Open the review of `ask`: its wording and the ceremony bound to it. */
async function openReview(ask: PendingStepUp): Promise<StepUpReview> {
  try {
    return { kind: 'ready', challenge: await stepUpsApi.approvalOptions(ask.id) };
  } catch (error) {
    const status = apiErrorStatus(error);
    if (status === NOT_FOUND || status === GONE) return { kind: 'gone' };
    if (status === FORBIDDEN) {
      if (accountBlocked(error)) return { kind: 'accountBlocked' };
      // The ceremony opens only for a passkey past its hold; any other
      // refusal is shown as the server words it.
      return (await holdsActivePasskey()) ? { kind: 'failed', error } : { kind: 'needsActivePasskey' };
    }
    return { kind: 'failed', error };
  }
}

/**
 * Approve `ask` with the passkey: the assertion is asked for first, with no
 * request before it, so the browser still counts the click that started it.
 * `streams` are the read streams left ticked; a write sends none.
 */
async function approveAsk(
  ask: PendingStepUp,
  challenge: StepUpApprovalChallenge,
  streams: string[] | undefined,
): Promise<StepUpOutcome> {
  if (!passkeysSupported()) {
    return { kind: 'unsupported' };
  }
  let assertion;
  try {
    assertion = await getAssertion(challenge);
  } catch (error) {
    return ceremonyDeclined(error) ? { kind: 'notConfirmed' } : { kind: 'failed', error };
  }
  try {
    await stepUpsApi.approve(ask.id, challenge.ceremony_id, assertion, streams);
    return { kind: 'approved' };
  } catch (error) {
    const status = apiErrorStatus(error);
    if (status === GONE) return { kind: 'gone' };
    if (status === CONFLICT) return { kind: 'changed' };
    if (status === FORBIDDEN) {
      if (accountBlocked(error)) return { kind: 'accountBlocked' };
      if (refusalReason(error) === STEP_UP_PROOF_NOT_CONFIRMED_REASON) return { kind: 'notConfirmed' };
      // A passkey still on hold, or an app whose grant no longer allows the
      // ask: another try with the passkey would be refused the same way.
      return (await holdsActivePasskey()) ? { kind: 'failed', error } : { kind: 'needsActivePasskey' };
    }
    // The ceremony expired or was used elsewhere unless the ask is really gone.
    if (status === NOT_FOUND) return (await askGone(ask.id)) ? { kind: 'gone' } : { kind: 'notConfirmed' };
    return { kind: 'failed', error };
  }
}

/** Decline `ask`: no passkey, the server forgets it. */
async function declineAsk(ask: PendingStepUp): Promise<StepUpOutcome> {
  try {
    await stepUpsApi.decline(ask.id);
    return { kind: 'declined' };
  } catch (error) {
    const status = apiErrorStatus(error);
    if (status === NOT_FOUND || status === GONE) return { kind: 'gone' };
    if (status === FORBIDDEN && accountBlocked(error)) return { kind: 'accountBlocked' };
    return { kind: 'failed', error };
  }
}

/**
 * The steps Connected apps takes on an ask. Calls the API directly rather
 * than through `useMutation`: the app's mutation cache toasts every 403, and
 * here a 403 is a step with its own sentence (no passkey past its hold, a
 * proof that did not confirm). Every step but a review that opened rereads
 * the asks, so one no longer waiting leaves the list; an approval also
 * rereads the grants and their receipts it added to, and the passkeys whose
 * last use it moved.
 */
export function useStepUpActions() {
  const queryClient = useQueryClient();
  const [pending, setPending] = useState(false);

  const settle = useCallback(
    async <T>(
      step: () => Promise<T>,
      approved: (result: T) => boolean = () => false,
      rereadAsks: (result: T) => boolean = () => true,
    ): Promise<T> => {
      setPending(true);
      let result: T | undefined;
      try {
        result = await step();
        return result;
      } finally {
        setPending(false);
        const reread: QueryKey[] =
          result === undefined || rereadAsks(result) ? [QUERY_KEYS.oauth.stepUps()] : [];
        if (result !== undefined && approved(result)) {
          reread.push(QUERY_KEYS.oauth.connectedApps(), QUERY_KEYS.oauth.allGrantReceipts(), QUERY_KEYS.user.passkeys());
        }
        await Promise.all(reread.map((queryKey) => queryClient.invalidateQueries({ queryKey })));
      }
    },
    [queryClient],
  );

  // A review that opened rereads nothing: the dialog belongs to the listed
  // ask, and the ceremony it opened changed nothing the athlete sees.
  const review = useCallback(
    (ask: PendingStepUp): Promise<StepUpReview> =>
      settle(
        () => openReview(ask),
        () => false,
        (opened) => opened.kind !== 'ready',
      ),
    [settle],
  );

  const approve = useCallback(
    (ask: PendingStepUp, challenge: StepUpApprovalChallenge, streams?: string[]): Promise<StepUpOutcome> =>
      settle(
        () => approveAsk(ask, challenge, ask.kind === 'one_off_read' ? streams : undefined),
        (outcome) => outcome.kind === 'approved',
      ),
    [settle],
  );

  const decline = useCallback(
    (ask: PendingStepUp): Promise<StepUpOutcome> => settle(() => declineAsk(ask)),
    [settle],
  );

  return { pending, review, approve, decline };
}

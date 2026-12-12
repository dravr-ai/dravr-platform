// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's passkeys for Settings: the list, an emailed link, and removing one — a cancel on hold, a passkey proof after
// ABOUTME: Each change settles with an outcome rather than throwing, and rereads the list whatever it was (carnet#1849)

import { useCallback, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { apiErrorStatus } from '@pierre/ui-logic';
import type { PasskeyLinkPurpose, PasskeySummary } from '@pierre/shared-types';
import { userApi } from '../services/api';
import { ceremonyDeclined, getAssertion, passkeysSupported } from '../utils/webauthn';

/** How an emailed-link request ended. */
export type PasskeyLinkOutcome = { kind: 'sent' } | { kind: 'rateLimited' } | { kind: 'failed'; error: unknown };

/** How a cancel or a removal ended. */
export type PasskeyRemovalOutcome =
  | { kind: 'removed' }
  /** The passkey was already gone: the reread list shows it. */
  | { kind: 'gone' }
  /** No passkey past its hold can give the proof. */
  | { kind: 'needsActivePasskey' }
  /** The athlete or the browser turned the prompt down, or the proof did not confirm. */
  | { kind: 'notConfirmed' }
  /** This browser cannot run the ceremony. */
  | { kind: 'unsupported' }
  | { kind: 'failed'; error: unknown };

const FORBIDDEN = 403;
const NOT_FOUND = 404;
const RATE_LIMITED = 429;
/** `ResourceUnavailable`: the list's answer on a server without passkeys. */
export const PASSKEYS_UNAVAILABLE = 503;

/**
 * Server errors a passkey-backed read does not retry: an answer, not a
 * hiccup. The step-up asks' list (`useStepUps`) reads the same way.
 */
export function retryList(failureCount: number, error: Error): boolean {
  const status = apiErrorStatus(error);
  if (status !== undefined && (status < 500 || status === PASSKEYS_UNAVAILABLE)) {
    return false;
  }
  return failureCount < 3;
}

/** The athlete's passkeys, oldest first. A server without passkeys answers 503 at once. */
export function usePasskeys() {
  return useQuery<PasskeySummary[]>({
    queryKey: QUERY_KEYS.user.passkeys(),
    queryFn: () => userApi.listPasskeys(),
    retry: retryList,
  });
}

/**
 * Who is asking. In an admin's support session every passkey write is refused
 * with a 403 before the passkey is looked at, so a 403 there is that refusal,
 * never the passkey's state, and is shown as the server words it.
 */
export interface Caller {
  supportSession: boolean;
}

/** A refusal that is not one of this flow's own steps. */
function failed(error: unknown): PasskeyRemovalOutcome {
  return { kind: 'failed', error };
}

/**
 * Whether passkey `id` is gone, read from the server. A removal proof answered
 * 404 is either a passkey already gone or a ceremony that expired or was used:
 * only the list tells them apart.
 */
async function passkeyGone(id: string): Promise<boolean> {
  try {
    return !(await userApi.listPasskeys()).some((passkey) => passkey.id === id);
  } catch {
    return false;
  }
}

/**
 * The passkey proof that removes passkey `id`, past its hold. `onRefused` is
 * what a 403 on the options becomes outside a support session: no passkey
 * past its hold can give the proof.
 */
async function proveRemoval(
  id: string,
  caller: Caller,
  onRefused: () => Promise<PasskeyRemovalOutcome> = async () => ({ kind: 'needsActivePasskey' }),
): Promise<PasskeyRemovalOutcome> {
  if (!passkeysSupported()) {
    return { kind: 'unsupported' };
  }
  let challenge;
  try {
    challenge = await userApi.getPasskeyRemovalOptions(id);
  } catch (error) {
    const status = apiErrorStatus(error);
    if (status === FORBIDDEN) return caller.supportSession ? failed(error) : onRefused();
    if (status === NOT_FOUND) return { kind: 'gone' };
    return failed(error);
  }
  let assertion;
  try {
    assertion = await getAssertion(challenge);
  } catch (error) {
    return ceremonyDeclined(error) ? { kind: 'notConfirmed' } : failed(error);
  }
  try {
    await userApi.removePasskey(id, challenge.ceremony_id, assertion);
    return { kind: 'removed' };
  } catch (error) {
    const status = apiErrorStatus(error);
    if (status === FORBIDDEN) return caller.supportSession ? failed(error) : { kind: 'notConfirmed' };
    // The ceremony expired or was used elsewhere unless the passkey is really gone.
    if (status === NOT_FOUND) return (await passkeyGone(id)) ? { kind: 'gone' } : { kind: 'notConfirmed' };
    return failed(error);
  }
}

/**
 * Cancel passkey `id`. `onRefused` is what a 403 becomes outside a support
 * session: the server says the passkey is past its hold.
 */
async function cancelPasskey(
  id: string,
  caller: Caller,
  onRefused: (error: unknown) => Promise<PasskeyRemovalOutcome>,
): Promise<PasskeyRemovalOutcome> {
  try {
    await userApi.cancelPasskey(id);
    return { kind: 'removed' };
  } catch (error) {
    const status = apiErrorStatus(error);
    if (status === FORBIDDEN) return caller.supportSession ? failed(error) : onRefused(error);
    if (status === NOT_FOUND) return { kind: 'gone' };
    return failed(error);
  }
}

/** Cancel a held passkey; one whose hold ended (by the server's clock) goes through the proof. */
function cancelOrProve(id: string, caller: Caller): Promise<PasskeyRemovalOutcome> {
  return cancelPasskey(id, caller, () => proveRemoval(id, caller));
}

/**
 * Remove a passkey past its hold with the proof. When no passkey can give it,
 * the server's clock may still have this one on hold, so a cancel is tried
 * once before the athlete is told an active passkey is needed.
 */
function proveOrCancel(id: string, caller: Caller): Promise<PasskeyRemovalOutcome> {
  return proveRemoval(id, caller, () =>
    cancelPasskey(id, caller, async () => ({ kind: 'needsActivePasskey' })),
  );
}

/**
 * The changes Settings makes to the passkeys. Calls the API directly rather
 * than through `useMutation`: the app's mutation cache toasts every 403, and
 * here a 403 is an expected step — a cancel whose hold ended goes on to the
 * proof, and a refused proof has its own sentence. In a support session a 403
 * is the server's refusal and comes back as `failed`, to be shown as worded.
 */
export function usePasskeyActions(caller: Caller) {
  const queryClient = useQueryClient();
  const { supportSession } = caller;
  const [pending, setPending] = useState(false);

  const settle = useCallback(
    async <T>(change: () => Promise<T>): Promise<T> => {
      setPending(true);
      try {
        return await change();
      } finally {
        setPending(false);
        await queryClient.invalidateQueries({ queryKey: QUERY_KEYS.user.passkeys() });
      }
    },
    [queryClient],
  );

  const requestLink = useCallback(
    (purpose: PasskeyLinkPurpose): Promise<PasskeyLinkOutcome> =>
      settle(async () => {
        try {
          await userApi.requestPasskeyLink(purpose);
          return { kind: 'sent' } as const;
        } catch (error) {
          return apiErrorStatus(error) === RATE_LIMITED
            ? ({ kind: 'rateLimited' } as const)
            : ({ kind: 'failed', error } as const);
        }
      }),
    [settle],
  );

  const cancel = useCallback(
    (id: string) => settle(() => cancelOrProve(id, { supportSession })),
    [settle, supportSession],
  );
  const remove = useCallback(
    (id: string) => settle(() => proveOrCancel(id, { supportSession })),
    [settle, supportSession],
  );

  return { pending, requestLink, cancel, remove };
}

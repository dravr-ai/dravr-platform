// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Step-ups domain API — the asks outside apps were refused, their consent wording and passkey ceremony, approval and decline
// ABOUTME: Each read is checked with its shared-types parser; only the athlete's own session may call these routes (carnet#1833)

import type { AxiosInstance } from 'axios';
import {
  parsePendingStepUpList,
  parseStepUpApprovalChallenge,
  type PasskeyAssertionJson,
  type PendingStepUp,
  type StepUpApprovalChallenge,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';
import { requireShape } from '../core/shape';

export type { PendingStepUp, StepUpApprovalChallenge };

/** Creates the step-ups API methods bound to an axios instance. */
export function createStepUpsApi(axios: AxiosInstance) {
  return {
    /** The asks still waiting, in this tenant; 503 on a server without passkeys. */
    async list(): Promise<PendingStepUp[]> {
      const endpoint = ENDPOINTS.OAUTH.STEP_UPS;
      const response = await axios.get<unknown>(endpoint);
      return requireShape(parsePendingStepUpList(response.data), endpoint);
    },

    /** Ask `id`'s consent wording, rendered by the server, and the passkey ceremony bound to it. */
    async approvalOptions(id: string): Promise<StepUpApprovalChallenge> {
      const endpoint = ENDPOINTS.OAUTH.STEP_UP_APPROVAL_OPTIONS(id);
      const response = await axios.post<unknown>(endpoint);
      return requireShape(parseStepUpApprovalChallenge(response.data), endpoint);
    },

    /**
     * Approve ask `id` with the assertion `ceremonyId` asked for. `streams`
     * are the ones the athlete left ticked on a read; a write is approved
     * whole and sends none.
     */
    async approve(
      id: string,
      ceremonyId: string,
      response: PasskeyAssertionJson,
      streams?: string[],
    ): Promise<void> {
      await axios.post(ENDPOINTS.OAUTH.STEP_UP_APPROVAL(id), {
        ceremony_id: ceremonyId,
        response,
        ...(streams ? { streams } : {}),
      });
    },

    /** Decline ask `id`: the server forgets it. */
    async decline(id: string): Promise<void> {
      await axios.post(ENDPOINTS.OAUTH.STEP_UP_DECLINE(id));
    },
  };
}

export type StepUpsApi = ReturnType<typeof createStepUpsApi>;

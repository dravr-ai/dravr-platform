// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Routines domain API - every routine the caller has, a change to one, and its removal (carnet#1793)
// ABOUTME: There is no create: a routine exists only once its card is confirmed in chat

import type { AxiosInstance } from 'axios';
import type { RoutineItem, RoutineList, RoutineRemoval, RoutineUpdate } from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';

export type { RoutineItem, RoutineList, RoutineRemoval, RoutineUpdate };

/**
 * Creates the routines API methods bound to an axios instance.
 */
export function createRoutinesApi(axios: AxiosInstance) {
  return {
    /** Every routine the caller has, and where they stand against the limit on active ones. */
    async list(): Promise<RoutineList> {
      const response = await axios.get<RoutineList>(ENDPOINTS.ROUTINES.LIST);
      return response.data;
    },

    /**
     * Change one routine: only the fields given move. 409 `routine_limit`
     * when a resume would pass the limit on active routines.
     */
    async update(routineId: string, update: RoutineUpdate): Promise<RoutineItem> {
      const response = await axios.patch<RoutineItem>(ENDPOINTS.ROUTINES.ITEM(routineId), update);
      return response.data;
    },

    /** Remove one routine. A built-in is paused instead, and answers `removed: false`. */
    async remove(routineId: string): Promise<RoutineRemoval> {
      const response = await axios.delete<RoutineRemoval>(ENDPOINTS.ROUTINES.ITEM(routineId));
      return response.data;
    },
  };
}

export type RoutinesApi = ReturnType<typeof createRoutinesApi>;

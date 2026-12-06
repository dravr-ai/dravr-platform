// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: React Query hook for the athlete's workout preferences, bound to the client's athlete API (carnet#2019)
// ABOUTME: Settings reads it for the "Credit Dravr on my workouts" switch; a change shows at once and a refused one rolls back

import { useMemo } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { AthleteApi } from '@pierre/api-client';
import { DEFAULT_WORKOUT_PREFERENCES } from '@pierre/shared-types';
import type { WorkoutPreferences, WorkoutPreferencesUpdate } from '@pierre/shared-types';

/** The athlete's own choices change only when they change them; the cache stays warm. */
const PREFERENCES_STALE_MS = 5 * 60_000;

/** What `useWorkoutPreferences` hands a surface. */
export interface UseWorkoutPreferencesResult {
  /** The stored choices, or null until the server has answered. */
  preferences: WorkoutPreferences | null;
  isLoading: boolean;
  isError: boolean;
  /**
   * Store a change to the choices it names; the others keep what is stored.
   * The switch shows it at once and settles on the server's answer.
   */
  update: (change: WorkoutPreferencesUpdate) => void;
  isUpdating: boolean;
  /** The last change could not be stored; the switch shows what the server still holds. */
  saveFailed: boolean;
}

/**
 * Build `useWorkoutPreferences` over one client's athlete API.
 *
 * A change is merged into the cache before the request lands, so the switch
 * moves on the tap rather than a round trip later; a refused write rolls it
 * back to what the server holds. Only the changed choices travel: the server
 * merges them.
 */
export function createWorkoutPreferencesHook(
  athleteApi: Pick<AthleteApi, 'getWorkoutPreferences' | 'updateWorkoutPreferences'>,
) {
  return function useWorkoutPreferences(): UseWorkoutPreferencesResult {
    const queryClient = useQueryClient();
    const key = QUERY_KEYS.user.workoutPreferences();
    const query = useQuery({
      queryKey: key,
      queryFn: () => athleteApi.getWorkoutPreferences(),
      staleTime: PREFERENCES_STALE_MS,
    });

    const mutation = useMutation({
      mutationFn: (change: WorkoutPreferencesUpdate) => athleteApi.updateWorkoutPreferences(change),
      onMutate: async (change: WorkoutPreferencesUpdate) => {
        await queryClient.cancelQueries({ queryKey: key });
        const previous = queryClient.getQueryData<WorkoutPreferences>(key);
        // Before the first answer there is nothing to merge into: the switch
        // waits for the server's, rather than showing defaults as stored.
        if (previous !== undefined) {
          queryClient.setQueryData<WorkoutPreferences>(key, { ...DEFAULT_WORKOUT_PREFERENCES, ...previous, ...change });
        }
        return { previous };
      },
      onError: (_error, _change, context) => {
        if (context?.previous !== undefined) queryClient.setQueryData(key, context.previous);
        void queryClient.invalidateQueries({ queryKey: key });
      },
      onSuccess: (stored) => {
        queryClient.setQueryData(key, stored);
      },
    });

    const { mutate, isPending, isError: saveFailed } = mutation;
    return useMemo(
      () => ({
        preferences: query.data ?? null,
        isLoading: query.isLoading,
        isError: query.isError,
        update: (change: WorkoutPreferencesUpdate) => mutate(change),
        isUpdating: isPending,
        saveFailed,
      }),
      [query.data, query.isLoading, query.isError, mutate, isPending, saveFailed],
    );
  };
}

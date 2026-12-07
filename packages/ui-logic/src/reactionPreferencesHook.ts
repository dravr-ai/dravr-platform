// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: React Query hook for which of the athlete's workouts the agent reacts to, bound to the client's athlete API (carnet#2022)
// ABOUTME: Settings › Routines reads it for the reactions choice; a change shows at once and a refused one rolls back

import { useMemo } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { AthleteApi } from '@pierre/api-client';
import type { ReactionChoice, ReactionPreferences } from '@pierre/shared-types';

/** The athlete's own choice changes only when they change it; the cache stays warm. */
const REACTIONS_STALE_MS = 5 * 60_000;

/** The three answers, in the order they are offered, each with its catalogue label. */
export const REACTION_OPTIONS: readonly { value: ReactionChoice; labelKey: string }[] = [
  { value: 'every', labelKey: 'settings.reactionsEvery' },
  { value: 'key', labelKey: 'settings.reactionsKey' },
  { value: 'off', labelKey: 'settings.reactionsOff' },
];

/** The catalogue keys the reactions row in Settings › Routines reads, in one table. */
export const REACTION_KEYS = {
  name: 'routines.settings.name.reactions',
  about: 'routines.settings.about.reactions',
  select: 'settings.selectReactions',
  saveFailed: 'settings.reactionsSaveFailed',
} as const;

/** What `useReactionPreferences` hands a surface. */
export interface UseReactionPreferencesResult {
  /** The stored choice, or null until the server has answered. */
  preferences: ReactionPreferences | null;
  isLoading: boolean;
  isError: boolean;
  /** Store a choice; the control shows it at once and settles on the server's answer. */
  update: (reactions: ReactionChoice) => void;
  isUpdating: boolean;
  /** The last choice could not be stored; the control shows what the server still holds. */
  saveFailed: boolean;
}

/**
 * Build `useReactionPreferences` over one client's athlete API.
 *
 * A choice is written into the cache before the request lands, so the
 * control moves on the tap rather than a round trip later; a refused write
 * rolls it back to what the server holds.
 */
export function createReactionPreferencesHook(
  athleteApi: Pick<AthleteApi, 'getReactionPreferences' | 'updateReactionPreferences'>,
) {
  return function useReactionPreferences(): UseReactionPreferencesResult {
    const queryClient = useQueryClient();
    const key = QUERY_KEYS.user.reactions();
    const query = useQuery({
      queryKey: key,
      queryFn: () => athleteApi.getReactionPreferences(),
      staleTime: REACTIONS_STALE_MS,
    });

    const mutation = useMutation({
      mutationFn: (reactions: ReactionChoice) => athleteApi.updateReactionPreferences(reactions),
      onMutate: async (reactions: ReactionChoice) => {
        await queryClient.cancelQueries({ queryKey: key });
        const previous = queryClient.getQueryData<ReactionPreferences>(key);
        queryClient.setQueryData<ReactionPreferences>(key, { reactions });
        return { previous };
      },
      onError: (_error, _reactions, context) => {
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
        update: (reactions: ReactionChoice) => mutate(reactions),
        isUpdating: isPending,
        saveFailed,
      }),
      [query.data, query.isLoading, query.isError, mutate, isPending, saveFailed],
    );
  };
}

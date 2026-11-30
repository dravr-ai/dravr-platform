// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: React Query hooks for a user's routines, bound to each client's routines API — the list, a change to one, and its removal (carnet#1793)
// ABOUTME: A change shows at once and rolls back when refused; the built-ins' own settings (check-in cadence, the brief) are re-read with the list

import { useMutation, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { RoutinesApi } from '@pierre/api-client';
import type { RoutineItem, RoutineList, RoutineRemoval, RoutineUpdate } from '@pierre/shared-types';
import { apiErrorStatus } from './apiError';
import { applyRoutineUpdate, isRoutineItem, parseRoutineList, withRoutine, withoutRoutine } from './routines';

/** A routine runs at most hourly, and the list is re-read after every change: a minute of staleness is plenty. */
const ROUTINES_STALE_MS = 60_000;

/** A read the server failed (5xx) is tried again this many times. */
const ROUTINES_READ_RETRIES = 2;

/** What `useRoutines` hands a surface. */
export interface UseRoutinesResult {
  /** The list; undefined until it is read. */
  list: RoutineList | undefined;
  isLoading: boolean;
  isError: boolean;
  refetch: () => void;
}

/** The hooks a client binds over its routines API. */
export interface RoutinesHooks {
  useRoutines: (enabled?: boolean) => UseRoutinesResult;
  /** Change one routine: the change shows before the server answers and rolls back when it is refused. */
  useUpdateRoutine: () => {
    update: (routineId: string, update: RoutineUpdate) => Promise<RoutineItem>;
    isPending: boolean;
  };
  /** Remove one routine; a built-in is paused instead and stays in the list. */
  useRemoveRoutine: () => { remove: (routineId: string) => Promise<RoutineRemoval>; isPending: boolean };
}

/** Retry a read only when the server answered that it failed; a 4xx stands. */
function retryRead(failureCount: number, error: unknown): boolean {
  const status = apiErrorStatus(error);
  return status !== undefined && status >= 500 && failureCount < ROUTINES_READ_RETRIES;
}

/**
 * Read again everything a routine change can move: the list, and the two
 * built-ins' own settings, which a pause through this API also changes.
 */
function rereadRoutines(queryClient: QueryClient): void {
  void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.routines.all });
  void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.user.checkIn() });
  void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.coachRoster.brief() });
}

/** Build the routines hooks over one client's routines API. */
export function createRoutinesHooks(api: Pick<RoutinesApi, 'list' | 'update' | 'remove'>): RoutinesHooks {
  const key = QUERY_KEYS.routines.list();

  function useRoutines(enabled = true): UseRoutinesResult {
    const query = useQuery({
      queryKey: key,
      enabled,
      staleTime: ROUTINES_STALE_MS,
      retry: retryRead,
      queryFn: async () => {
        const answer: unknown = await api.list();
        const list = parseRoutineList(answer);
        // Refused as a failed read: the section says it could not load.
        if (list === null) throw new Error('GET /api/routines answered something that is not a routine list');
        return list;
      },
    });
    return {
      list: query.data,
      isLoading: query.isLoading,
      isError: query.isError,
      refetch: () => void query.refetch(),
    };
  }

  function useUpdateRoutine() {
    const queryClient = useQueryClient();
    const mutation = useMutation({
      mutationFn: ({ routineId, update }: { routineId: string; update: RoutineUpdate }) => api.update(routineId, update),
      onMutate: async ({ routineId, update }) => {
        await queryClient.cancelQueries({ queryKey: key });
        const previous = queryClient.getQueryData<RoutineList>(key);
        const routine = previous?.routines.find((r) => r.id === routineId);
        if (previous !== undefined && routine !== undefined) {
          queryClient.setQueryData<RoutineList>(key, withRoutine(previous, applyRoutineUpdate(routine, update)));
        }
        return { previous };
      },
      onError: (_error, _change, context) => {
        if (context?.previous !== undefined) queryClient.setQueryData(key, context.previous);
      },
      onSuccess: (answer) => {
        const current = queryClient.getQueryData<RoutineList>(key);
        if (current !== undefined && isRoutineItem(answer)) queryClient.setQueryData(key, withRoutine(current, answer));
      },
      onSettled: () => rereadRoutines(queryClient),
    });
    return {
      update: (routineId: string, update: RoutineUpdate) => mutation.mutateAsync({ routineId, update }),
      isPending: mutation.isPending,
    };
  }

  function useRemoveRoutine() {
    const queryClient = useQueryClient();
    const mutation = useMutation({
      mutationFn: (routineId: string) => api.remove(routineId),
      onSuccess: (answer, routineId) => {
        const current = queryClient.getQueryData<RoutineList>(key);
        if (current === undefined) return;
        if (answer.removed) queryClient.setQueryData(key, withoutRoutine(current, routineId));
        else if (isRoutineItem(answer.routine)) queryClient.setQueryData(key, withRoutine(current, answer.routine));
      },
      onSettled: () => rereadRoutines(queryClient),
    });
    return { remove: (routineId: string) => mutation.mutateAsync(routineId), isPending: mutation.isPending };
  }

  return { useRoutines, useUpdateRoutine, useRemoveRoutine };
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The « Mes athlètes » badge's read — how many athletes wrote in their room since the coach last read it (carnet#1988)
// ABOUTME: Shows the count the server serves, never a sum of rows; re-read on focus and whenever a room thread marks itself read

import { useQuery } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { coachRosterApi } from '../services/api';

/**
 * How many of the coach's athletes have words in their room the coach has
 * not read: `0` until the server answers, and for a failed read — a missing
 * badge is the safe reading of an unknown count.
 */
export function useCoachUnread(enabled = true): number {
  const { data } = useQuery({
    queryKey: QUERY_KEYS.coachRoster.unread(),
    queryFn: () => coachRosterApi.getUnread(),
    enabled,
    refetchOnWindowFocus: true,
  });
  return data?.unread_athletes ?? 0;
}

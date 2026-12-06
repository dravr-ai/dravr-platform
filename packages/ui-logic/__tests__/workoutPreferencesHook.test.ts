// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the shared workout-preferences hook — the read, a change shown at once, and a refused change rolled back
// ABOUTME: Turning the Dravr credit off moves the switch on the tap, only the changed choice travels, and a refused one comes back

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { createElement, type ReactNode } from 'react';
import { act, renderHook, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { WorkoutPreferences, WorkoutPreferencesUpdate } from '@pierre/shared-types';
import { createWorkoutPreferencesHook } from '../src/workoutPreferencesHook';

const getWorkoutPreferences = vi.fn<() => Promise<WorkoutPreferences>>();
const updateWorkoutPreferences = vi.fn<(change: WorkoutPreferencesUpdate) => Promise<WorkoutPreferences>>();
const useWorkoutPreferences = createWorkoutPreferencesHook({ getWorkoutPreferences, updateWorkoutPreferences });

function setup() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) =>
    createElement(QueryClientProvider, { client }, children);
  return { client, wrapper };
}

describe('createWorkoutPreferencesHook', () => {
  beforeEach(() => {
    getWorkoutPreferences.mockReset();
    updateWorkoutPreferences.mockReset();
  });

  it('is null until the server answers, then the stored choice', async () => {
    getWorkoutPreferences.mockResolvedValue({ credit_dravr: true });
    const { wrapper } = setup();
    const { result } = renderHook(() => useWorkoutPreferences(), { wrapper });

    expect(result.current.preferences).toBeNull();
    await waitFor(() => expect(result.current.preferences).toEqual({ credit_dravr: true }));
  });

  it('shows a change before the server answers, then settles on what it stored', async () => {
    getWorkoutPreferences.mockResolvedValue({ credit_dravr: true });
    let answer: (prefs: WorkoutPreferences) => void = () => {};
    updateWorkoutPreferences.mockImplementation(
      () => new Promise<WorkoutPreferences>((resolve) => {
        answer = resolve;
      }),
    );
    const { wrapper } = setup();
    const { result } = renderHook(() => useWorkoutPreferences(), { wrapper });
    await waitFor(() => expect(result.current.preferences).not.toBeNull());

    act(() => result.current.update({ credit_dravr: false }));
    await waitFor(() => expect(result.current.preferences).toEqual({ credit_dravr: false }));
    expect(updateWorkoutPreferences).toHaveBeenCalledWith({ credit_dravr: false });
    expect(result.current.isUpdating).toBe(true);

    act(() => answer({ credit_dravr: false }));
    await waitFor(() => expect(result.current.isUpdating).toBe(false));
    expect(result.current.preferences).toEqual({ credit_dravr: false });
    expect(result.current.saveFailed).toBe(false);
  });

  it('rolls a refused change back to what the server holds and says it failed', async () => {
    getWorkoutPreferences.mockResolvedValue({ credit_dravr: true });
    updateWorkoutPreferences.mockRejectedValue(new Error('503'));
    const { wrapper } = setup();
    const { result } = renderHook(() => useWorkoutPreferences(), { wrapper });
    await waitFor(() => expect(result.current.preferences).not.toBeNull());

    act(() => result.current.update({ credit_dravr: false }));
    await waitFor(() => expect(result.current.saveFailed).toBe(true));
    await waitFor(() => expect(result.current.preferences).toEqual({ credit_dravr: true }));
    expect(result.current.isUpdating).toBe(false);
  });
});

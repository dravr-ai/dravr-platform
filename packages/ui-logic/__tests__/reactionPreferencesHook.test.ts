// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the shared reaction-preferences hook — the read, a change shown at once, and a refused change rolled back
// ABOUTME: Choosing which workouts get a reaction moves the control on the tap, the choice travels as sent, and a refused one comes back

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { createElement, type ReactNode } from 'react';
import { act, renderHook, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { ReactionChoice, ReactionPreferences } from '@pierre/shared-types';
import { createReactionPreferencesHook, REACTION_OPTIONS } from '../src/reactionPreferencesHook';

const getReactionPreferences = vi.fn<() => Promise<ReactionPreferences>>();
const updateReactionPreferences = vi.fn<(reactions: ReactionChoice) => Promise<ReactionPreferences>>();
const useReactionPreferences = createReactionPreferencesHook({ getReactionPreferences, updateReactionPreferences });

function setup() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) =>
    createElement(QueryClientProvider, { client }, children);
  return { client, wrapper };
}

describe('createReactionPreferencesHook', () => {
  beforeEach(() => {
    getReactionPreferences.mockReset();
    updateReactionPreferences.mockReset();
  });

  it('offers every activity, key sessions and off, in that order', () => {
    expect(REACTION_OPTIONS.map((option) => option.value)).toEqual(['every', 'key', 'off']);
  });

  it('is null until the server answers, then the stored choice', async () => {
    getReactionPreferences.mockResolvedValue({ reactions: 'key' });
    const { wrapper } = setup();
    const { result } = renderHook(() => useReactionPreferences(), { wrapper });

    expect(result.current.preferences).toBeNull();
    await waitFor(() => expect(result.current.preferences).toEqual({ reactions: 'key' }));
  });

  it('shows a change before the server answers, then settles on what it stored', async () => {
    getReactionPreferences.mockResolvedValue({ reactions: 'key' });
    let answer: (prefs: ReactionPreferences) => void = () => {};
    updateReactionPreferences.mockImplementation(
      () => new Promise<ReactionPreferences>((resolve) => {
        answer = resolve;
      }),
    );
    const { wrapper } = setup();
    const { result } = renderHook(() => useReactionPreferences(), { wrapper });
    await waitFor(() => expect(result.current.preferences).not.toBeNull());

    act(() => result.current.update('every'));
    await waitFor(() => expect(result.current.preferences).toEqual({ reactions: 'every' }));
    expect(updateReactionPreferences).toHaveBeenCalledWith('every');
    expect(result.current.isUpdating).toBe(true);

    act(() => answer({ reactions: 'every' }));
    await waitFor(() => expect(result.current.isUpdating).toBe(false));
    expect(result.current.preferences).toEqual({ reactions: 'every' });
    expect(result.current.saveFailed).toBe(false);
  });

  it('rolls a refused change back to what the server holds and says it failed', async () => {
    getReactionPreferences.mockResolvedValue({ reactions: 'key' });
    updateReactionPreferences.mockRejectedValue(new Error('503'));
    const { wrapper } = setup();
    const { result } = renderHook(() => useReactionPreferences(), { wrapper });
    await waitFor(() => expect(result.current.preferences).not.toBeNull());

    act(() => result.current.update('off'));
    await waitFor(() => expect(result.current.saveFailed).toBe(true));
    await waitFor(() => expect(result.current.preferences).toEqual({ reactions: 'key' }));
    expect(result.current.isUpdating).toBe(false);
  });
});

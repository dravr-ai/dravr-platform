// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the routines domain — the list, a change and a removal (carnet#1793)
// ABOUTME: Runs the real domain over a stub axios, so web and mobile share the paths and bodies pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import { createRoutinesApi } from '../src/domains/routines';

const LIST = { routines: [], active_custom: 0, max_active_custom: 3, baseline_available: false };

function stubAxios() {
  const get = vi.fn().mockResolvedValue({ data: LIST });
  const patch = vi.fn().mockResolvedValue({ data: { id: 'r-1', state: 'paused' } });
  const del = vi.fn().mockResolvedValue({ data: { removed: true, routine: null } });
  return { get, patch, del, api: createRoutinesApi({ get, patch, delete: del } as unknown as AxiosInstance) };
}

describe('routines calls', () => {
  it('reads the list', async () => {
    const { get, api } = stubAxios();
    await expect(api.list()).resolves.toEqual(LIST);
    expect(get).toHaveBeenCalledWith('/api/routines');
  });

  it('patches only the fields it is given, and answers with the stored routine', async () => {
    const { patch, api } = stubAxios();
    await expect(api.update('r-1', { paused: true })).resolves.toMatchObject({ state: 'paused' });
    expect(patch).toHaveBeenCalledWith('/api/routines/r-1', { paused: true });
  });

  it('escapes the id it is given', async () => {
    const { patch, del, api } = stubAxios();
    await api.update('a/b', { hour: 6 });
    expect(patch).toHaveBeenCalledWith('/api/routines/a%2Fb', { hour: 6 });
    await api.remove('a/b');
    expect(del).toHaveBeenCalledWith('/api/routines/a%2Fb');
  });

  it('deletes one routine and answers what became of it', async () => {
    const { del, api } = stubAxios();
    await expect(api.remove('r-1')).resolves.toEqual({ removed: true, routine: null });
    expect(del).toHaveBeenCalledWith('/api/routines/r-1');
  });
});

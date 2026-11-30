// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the member-groups read — GET /api/groups/mine answers the caller's groups (carnet#1890)
// ABOUTME: Runs the real groups domain over a stub axios, so web and mobile share the path pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import { createGroupsApi } from '../src/domains/groups';

const MINE = {
  groups: [
    {
      id: 'b4b0d3a0-0000-4000-8000-000000000001',
      name: 'Coached',
      role: 'member',
      coach_user_id: '81114cf4-0000-4000-8000-000000000002',
      coach_display_name: 'Coach Home',
    },
    { id: 'b4b0d3a0-0000-4000-8000-000000000003', name: 'Free', role: 'admin', coach_user_id: null, coach_display_name: null },
  ],
};

describe('member groups', () => {
  it('reads the caller\'s groups with their role and coach', async () => {
    const get = vi.fn().mockResolvedValue({ data: MINE });
    const api = createGroupsApi({ get } as unknown as AxiosInstance);
    await expect(api.getMyGroups()).resolves.toEqual(MINE);
    expect(get).toHaveBeenCalledWith('/api/groups/mine');
  });
});

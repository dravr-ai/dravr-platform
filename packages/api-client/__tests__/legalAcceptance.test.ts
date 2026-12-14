// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the accept screen's one write: the versions shown, the age confirmation and the surface in a flat body (carnet#1081)
// ABOUTME: Runs the real user domain over a stub axios, so the body the server flattens is pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import type { LegalStatus } from '@pierre/shared-types';
import { createUserApi } from '../src/domains/user';

const STATUS: LegalStatus = {
  required: {
    terms_version: '2026-11-06',
    privacy_version: '2026-11-23',
    min_age: 16,
    terms_url: 'https://dravr.ai/terms',
    privacy_url: 'https://dravr.ai/privacy',
    effective_at: '2026-12-08',
  },
  accepted: {
    terms_version: '2026-11-06',
    privacy_version: '2026-11-23',
    accepted_at: '2026-12-07T12:00:00+00:00',
  },
  outstanding: false,
  blocking: false,
};

describe('user domain — acceptLegal', () => {
  it('posts the input and the surface flat, and answers the legal status', async () => {
    const post = vi.fn().mockResolvedValue({ data: STATUS });
    const api = createUserApi({ post } as unknown as AxiosInstance);

    const status = await api.acceptLegal(
      { terms_version: '2026-11-06', privacy_version: '2026-11-23', age_16_plus: true, locale: 'fr' },
      'web'
    );

    expect(post).toHaveBeenCalledWith('/api/user/legal-acceptance', {
      terms_version: '2026-11-06',
      privacy_version: '2026-11-23',
      age_16_plus: true,
      locale: 'fr',
      surface: 'web',
    });
    expect(status).toEqual(STATUS);
  });
});

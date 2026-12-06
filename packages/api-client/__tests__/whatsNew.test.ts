// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the What's new domain — the email choice, Home's question and the posts (carnet#2015, #2016)
// ABOUTME: Runs the real domain over a stub axios, so the paths, verbs and bodies the web sends are pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import { createWhatsNewApi } from '../src/domains/whatsNew';

const PREFERENCES = { enabled: true, email_frequency: 'off', ask_pending: true, email: 'marie@example.com' };
const PAGE = { posts: [], next_cursor: null };

function stubAxios() {
  const get = vi.fn().mockImplementation(async (url: string) =>
    url === '/api/whats-new' ? { data: PAGE } : { data: PREFERENCES },
  );
  const put = vi.fn().mockResolvedValue({ data: { ...PREFERENCES, email_frequency: 'weekly', ask_pending: false } });
  const post = vi.fn().mockResolvedValue({ data: { ...PREFERENCES, ask_pending: false } });
  return { get, put, post, api: createWhatsNewApi({ get, put, post } as unknown as AxiosInstance) };
}

describe('What\'s new calls', () => {
  it('reads the email choice', async () => {
    const { get, api } = stubAxios();
    await expect(api.getPreferences()).resolves.toEqual(PREFERENCES);
    expect(get).toHaveBeenCalledWith('/api/me/product-updates');
  });

  it('puts a change with its source and surface, and answers the stored choice', async () => {
    const { put, api } = stubAxios();
    const body = { email_frequency: 'weekly', source: 'in_app_ask', surface: 'web' } as const;
    await expect(api.updatePreferences(body)).resolves.toMatchObject({ email_frequency: 'weekly' });
    expect(put).toHaveBeenCalledWith('/api/me/product-updates', body);
  });

  it('posts « Pas maintenant » with the surface it was said on', async () => {
    const { post, api } = stubAxios();
    await expect(api.dismissAsk({ surface: 'web' })).resolves.toMatchObject({ ask_pending: false });
    expect(post).toHaveBeenCalledWith('/api/me/product-updates/ask/dismiss', { surface: 'web' });
  });

  it('lists the posts with no query when given none', async () => {
    const { get, api } = stubAxios();
    await expect(api.listPosts()).resolves.toEqual(PAGE);
    expect(get).toHaveBeenCalledWith('/api/whats-new', { params: undefined });
  });

  it('sends only the cursor and limit it is given', async () => {
    const { get, api } = stubAxios();
    await api.listPosts({ cursor: 'c-2', limit: 5 });
    expect(get).toHaveBeenCalledWith('/api/whats-new', { params: { cursor: 'c-2', limit: 5 } });
    await api.listPosts({ limit: 5 });
    expect(get).toHaveBeenLastCalledWith('/api/whats-new', { params: { limit: 5 } });
  });
});

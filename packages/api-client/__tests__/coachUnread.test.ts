// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the « Mes athlètes » badge read and a room thread's mark-read up to a room entry (carnet#1988)
// ABOUTME: Runs the real domains over a stub axios, so web and mobile share the paths and bodies pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import { createCoachRosterApi } from '../src/domains/coachRoster';
import { createChatApi } from '../src/domains/chat';
import type { PlatformAdapter } from '../src/types/platform';

const UNREAD = { unread_athletes: 1, athletes: [{ user_id: 'u-lea', group_id: 'g-lea' }] };

function stubAxios() {
  const get = vi.fn().mockResolvedValue({ data: UNREAD });
  const post = vi.fn().mockResolvedValue({ status: 204, data: '' });
  const axios = { get, post } as unknown as AxiosInstance;
  return { get, post, coach: createCoachRosterApi(axios), chat: createChatApi(axios, {} as PlatformAdapter) };
}

describe('coach unread', () => {
  it('reads the served count and the room to open for each athlete', async () => {
    const { get, coach } = stubAxios();
    await expect(coach.getUnread()).resolves.toEqual(UNREAD);
    expect(get).toHaveBeenCalledWith('/api/coach/unread');
  });
});

describe('mark read', () => {
  it('names a room entry alone, never beside a message id', async () => {
    const { post, chat } = stubAxios();
    await chat.markConversationRead('c-1', 'm-1', 'e-9');
    expect(post).toHaveBeenCalledWith('/api/chat/conversations/c-1/read', { up_to_entry_id: 'e-9' });
  });

  it('names a message, or nothing for the whole thread, as before', async () => {
    const { post, chat } = stubAxios();
    await chat.markConversationRead('c-1', 'm-1');
    expect(post).toHaveBeenLastCalledWith('/api/chat/conversations/c-1/read', { up_to_message_id: 'm-1' });
    await chat.markConversationRead('c-1');
    expect(post).toHaveBeenLastCalledWith('/api/chat/conversations/c-1/read', { up_to_message_id: undefined });
  });
});

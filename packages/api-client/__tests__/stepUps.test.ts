// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the step-ups domain — the routes each call sends, the bodies it posts, and a body of any other shape refused
// ABOUTME: Runs the real domain over a stub axios, so every client that approves an app's ask shares what is pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import { createStepUpsApi } from '../src/domains/stepUps';

const ASK = {
  id: 'ask-1',
  client_id: 'client-1',
  client_name: 'Claude',
  client_host: 'claude.ai',
  kind: 'one_off_read',
  streams: ['labs.summary'],
  tool_name: 'get_health_records',
  expires_at: '2026-12-11T10:15:00Z',
};

const CHALLENGE = {
  ceremony_id: 'ceremony-1',
  options: { publicKey: { challenge: 'AAEC', userVerification: 'required' } },
  lines: ['Claude asks to read your lab results once.'],
  streams: ['labs.summary'],
  allow_label: 'Allow',
  deny_label: 'Deny',
};

const ASSERTION = {
  id: 'cred-a',
  rawId: 'cred-a',
  type: 'public-key',
  response: { authenticatorData: 'AQID', clientDataJSON: 'e30', signature: 'BAU', userHandle: null },
  extensions: {},
};

function stubAxios(data: unknown) {
  const get = vi.fn().mockResolvedValue({ data });
  const post = vi.fn().mockResolvedValue({ data });
  const api = createStepUpsApi({ get, post } as unknown as AxiosInstance);
  return { get, post, api };
}

describe('stepUps domain', () => {
  it('lists the asks', async () => {
    const { get, api } = stubAxios({ step_ups: [ASK] });
    await expect(api.list()).resolves.toEqual([ASK]);
    expect(get).toHaveBeenCalledWith('/api/me/step-ups');
  });

  it('refuses an ask of another shape, and a body that is not the list', async () => {
    await expect(stubAxios({ step_ups: [{ ...ASK, kind: 'profile_write' }] }).api.list()).rejects.toThrow();
    await expect(stubAxios('<!doctype html>').api.list()).rejects.toThrow();
  });

  it('reads the options of one ask, its id escaped in the path', async () => {
    const { post, api } = stubAxios(CHALLENGE);
    await expect(api.approvalOptions('ask/1')).resolves.toEqual(CHALLENGE);
    expect(post).toHaveBeenCalledWith('/api/me/step-ups/ask%2F1/approval/options');
  });

  it('refuses options without the wording the passkey signs', async () => {
    const { api } = stubAxios({ ...CHALLENGE, lines: undefined });
    await expect(api.approvalOptions('ask-1')).rejects.toThrow();
  });

  it('posts the assertion with the ticked streams for a read, and none for a write', async () => {
    const { post, api } = stubAxios(null);
    await api.approve('ask-1', 'ceremony-1', ASSERTION, ['labs.summary']);
    expect(post).toHaveBeenCalledWith('/api/me/step-ups/ask-1/approval', {
      ceremony_id: 'ceremony-1',
      response: ASSERTION,
      streams: ['labs.summary'],
    });
    await api.approve('ask-2', 'ceremony-2', ASSERTION);
    expect(post).toHaveBeenLastCalledWith('/api/me/step-ups/ask-2/approval', {
      ceremony_id: 'ceremony-2',
      response: ASSERTION,
    });
  });

  it('declines one ask', async () => {
    const { post, api } = stubAxios(null);
    await api.decline('ask-1');
    expect(post).toHaveBeenCalledWith('/api/me/step-ups/ask-1/decline');
  });
});

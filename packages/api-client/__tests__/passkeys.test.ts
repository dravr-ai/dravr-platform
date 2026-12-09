// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the passkey calls of the user domain: the list, an emailed link by purpose, a cancel, the removal proof (carnet#1849)
// ABOUTME: Runs the real user domain over a stub axios, so each path, id encoding and body the server reads is pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import type { PasskeyAssertionJson, PasskeySummary } from '@pierre/shared-types';
import { createUserApi } from '../src/domains/user';

// A credential id is base64url, so `-` and `_` reach the path as they are.
const ID = 'AbC-d_9';

const PASSKEY: PasskeySummary = {
  id: ID,
  name: 'MacBook',
  created_at: '2026-12-01T10:00:00+00:00',
  last_used_at: null,
  approves_after: '2026-12-02T10:00:00+00:00',
};

const ASSERTION: PasskeyAssertionJson = {
  id: ID,
  rawId: ID,
  type: 'public-key',
  response: { authenticatorData: 'YQ', clientDataJSON: 'Yg', signature: 'Yw', userHandle: null },
  extensions: {},
};

describe('user domain — passkeys', () => {
  it('lists the passkeys out of their envelope', async () => {
    const get = vi.fn().mockResolvedValue({ data: { passkeys: [PASSKEY] } });
    const api = createUserApi({ get } as unknown as AxiosInstance);

    expect(await api.listPasskeys()).toEqual([PASSKEY]);
    expect(get).toHaveBeenCalledWith('/api/user/passkeys');
  });

  it('asks for a link by its purpose', async () => {
    const post = vi.fn().mockResolvedValue({ data: { status: 'sent', purpose: 'recover' } });
    const api = createUserApi({ post } as unknown as AxiosInstance);

    expect(await api.requestPasskeyLink('recover')).toEqual({ status: 'sent', purpose: 'recover' });
    expect(post).toHaveBeenCalledWith('/api/user/passkeys/enrolment', { purpose: 'recover' });
  });

  it('cancels a held passkey by its encoded id', async () => {
    const del = vi.fn().mockResolvedValue({ data: '' });
    const api = createUserApi({ delete: del } as unknown as AxiosInstance);

    await api.cancelPasskey('a/b+c');
    expect(del).toHaveBeenCalledWith('/api/user/passkeys/a%2Fb%2Bc');
  });

  it('asks for the removal proof, then posts the ceremony and the assertion as an object', async () => {
    const challenge = {
      ceremony_id: 'ceremony-1',
      options: { publicKey: { challenge: 'AAEC', allowCredentials: [{ id: ID, type: 'public-key' }] } },
    };
    const post = vi.fn().mockResolvedValueOnce({ data: challenge }).mockResolvedValueOnce({ data: '' });
    const api = createUserApi({ post } as unknown as AxiosInstance);

    expect(await api.getPasskeyRemovalOptions(ID)).toEqual(challenge);
    expect(post).toHaveBeenNthCalledWith(1, `/api/user/passkeys/${ID}/removal/options`);

    await api.removePasskey(ID, 'ceremony-1', ASSERTION);
    expect(post).toHaveBeenNthCalledWith(2, `/api/user/passkeys/${ID}/removal`, {
      ceremony_id: 'ceremony-1',
      response: ASSERTION,
    });
  });
});

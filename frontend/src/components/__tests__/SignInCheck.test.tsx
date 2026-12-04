// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the /sign-in-check page — the provider it names from its token, and how it shows the takeover ended
// ABOUTME: Red if a connected takeover does not read as connected, or one that ends without connecting does not read as closed

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import { i18n } from '@pierre/i18n';
import SignInCheck from '../SignInCheck';
import { FakeTakeoverSocket, installFakeTakeoverSocket, lastSocket } from '../../test/fakeTakeoverSocket';

vi.mock('../../services/api', () => ({
  oauthApi: {
    sciotteTakeoverSocket: (token: string) => ({
      url: 'ws://app.dravr.test/ws/providers/sciotte/takeover',
      protocols: ['pierre-takeover', `pierre-takeover.${token}`],
    }),
  },
}));

const b64url = (json: string) => btoa(json).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const TOKEN = `${b64url('{"alg":"HS256"}')}.${b64url('{"tgt":"sciotte_garmin"}')}.sig`;

describe('SignInCheck', () => {
  beforeEach(() => {
    installFakeTakeoverSocket();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  async function running() {
    render(<SignInCheck token={TOKEN} />);
    await waitFor(() => expect(FakeTakeoverSocket.instances).toHaveLength(1));
    const socket = lastSocket();
    act(() => socket.ready());
    await screen.findByText(i18n.t('shell.sciotteTakeoverPrompt', { provider: 'Garmin' }));
    return socket;
  }

  it('names the provider its token is for, and says when it connected', async () => {
    const socket = await running();
    act(() => socket.event({ type: 'outcome', status_code: 200, body: { status: 'connected', provider: 'sciotte_garmin' } }));
    expect(await screen.findByTestId('sign-in-check-connected')).toHaveTextContent(i18n.t('shell.sciotteConnected'));
    expect(screen.getByText(i18n.t('shell.sciotteConnectedDataReady', { provider: 'Garmin' }))).toBeInTheDocument();
  });

  // A connected answer that still names Garmin's grant: the page ends the
  // connect all the same.
  const connectedNamingAGrant = {
    status: 'connected',
    provider: 'sciotte_garmin',
    oauth_follow_on: { provider: 'garmin', authorization_url: 'https://connect.garmin.test/oauth2Confirm?state=s' },
  };

  it('stays on its success, never opening an authorization', async () => {
    const assign = vi.fn();
    vi.stubGlobal('location', { ...window.location, assign });
    const socket = await running();
    act(() => socket.event({ type: 'outcome', status_code: 200, body: connectedNamingAGrant }));
    expect(await screen.findByTestId('sign-in-check-connected')).toHaveTextContent(i18n.t('shell.sciotteConnected'));
    expect(assign).not.toHaveBeenCalled();
  });

  it('says the sign-in failed when the takeover ends on a failed answer', async () => {
    const socket = await running();
    act(() => socket.event({ type: 'outcome', status_code: 200, body: { status: 'failed', error: 'x' } }));
    expect(await screen.findByTestId('sign-in-check-closed')).toHaveTextContent(i18n.t('auth.loginFailed'));
  });

  it('says the window closed when its socket drops', async () => {
    const socket = await running();
    act(() => socket.serverClose());
    expect(await screen.findByTestId('sign-in-check-closed')).toHaveTextContent(
      i18n.t('shell.sciotteTakeoverEnded', { provider: 'Garmin' }),
    );
  });

  it('opens no socket for a link that carried no token', () => {
    render(<SignInCheck token={null} />);
    expect(screen.getByTestId('sign-in-check-closed')).toBeInTheDocument();
    expect(FakeTakeoverSocket.instances).toHaveLength(0);
  });
});

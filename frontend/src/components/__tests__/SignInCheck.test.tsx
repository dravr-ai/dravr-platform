// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the /sign-in-check page — the provider it names from its token, how it shows the takeover ended, what it tells the iOS app
// ABOUTME: Red if a connected or closed takeover reads otherwise, or the iOS app's handler is not told the answer exactly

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

  describe('in the iOS app', () => {
    let postMessage: ReturnType<typeof vi.fn>;

    beforeEach(() => {
      postMessage = vi.fn();
      vi.stubGlobal('webkit', { messageHandlers: { dravrSignInCheck: { postMessage } } });
    });

    const posted = () => postMessage.mock.calls.map(([message]) => JSON.parse(message as string));

    it('tells it the sign-in connected', async () => {
      const socket = await running();
      act(() => socket.event({ type: 'outcome', status_code: 200, body: connectedNamingAGrant }));
      await screen.findByTestId('sign-in-check-connected');
      expect(posted()).toEqual([{ type: 'connected' }]);
    });

    it('tells it only once when the socket closes after the answer', async () => {
      const socket = await running();
      act(() => socket.event({ type: 'outcome', status_code: 200, body: connectedNamingAGrant }));
      await screen.findByTestId('sign-in-check-connected');
      act(() => socket.serverClose());
      expect(posted()).toEqual([{ type: 'connected' }]);
    });

    it('tells it the check ended when its link carried no token', () => {
      render(<SignInCheck token={null} />);
      expect(screen.getByTestId('sign-in-check-closed')).toBeInTheDocument();
      expect(posted()).toEqual([{ type: 'closed' }]);
    });

    it('hands it a code step, which continues the same sign-in', async () => {
      const socket = await running();
      const outcome = { type: 'outcome', status_code: 200, body: { status: 'otp_required', provider: 'sciotte_garmin' } };
      act(() => socket.event(outcome));
      await screen.findByTestId('sign-in-check-closed');
      expect(posted()).toEqual([{ type: 'closed', outcome }]);
    });

    it('hands it a refusal as the server sent it', async () => {
      const socket = await running();
      const outcome = {
        type: 'outcome',
        status_code: 401,
        body: { error: { code: 'auth_invalid', message: 'Invalid credentials' } },
      };
      act(() => socket.event(outcome));
      await screen.findByTestId('sign-in-check-closed');
      expect(posted()).toEqual([{ type: 'closed', outcome }]);
    });

    it('tells it the check ended with no answer when its socket drops', async () => {
      const socket = await running();
      act(() => socket.serverClose());
      await screen.findByTestId('sign-in-check-closed');
      expect(posted()).toEqual([{ type: 'closed' }]);
    });
  });

  it('posts nothing and still shows the end outside the iOS app', async () => {
    vi.stubGlobal('webkit', undefined);
    const socket = await running();
    expect(() =>
      act(() => socket.event({ type: 'outcome', status_code: 200, body: { status: 'connected', provider: 'sciotte_garmin' } })),
    ).not.toThrow();
    expect(await screen.findByTestId('sign-in-check-connected')).toBeInTheDocument();
  });

  it('posts nothing and still shows the end in a web view with no handler of its own', async () => {
    const otherHandler = vi.fn();
    vi.stubGlobal('webkit', { messageHandlers: { someoneElse: { postMessage: otherHandler } } });
    const socket = await running();
    expect(() => act(() => socket.serverClose())).not.toThrow();
    expect(await screen.findByTestId('sign-in-check-closed')).toBeInTheDocument();
    expect(otherHandler).not.toHaveBeenCalled();
  });

  it('opens no socket for a link that carried no token', () => {
    render(<SignInCheck token={null} />);
    expect(screen.getByTestId('sign-in-check-closed')).toBeInTheDocument();
    expect(FakeTakeoverSocket.instances).toHaveLength(0);
  });
});

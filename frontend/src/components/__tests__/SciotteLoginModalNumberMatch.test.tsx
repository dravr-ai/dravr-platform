// ABOUTME: A number-match sign-in keeps polling while the number shows, so the athlete's phone tap is seen
// ABOUTME: Pins the re-poll after each poll that answers number_match again, and the connect it ends with,
// ABOUTME: and leaving the number for another method only once the poll in flight has answered.
// ABOUTME: A phone-wait step that loses its answer is looked at again, never ended on "Login failed"

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import SciotteLoginModal from '../SciotteLoginModal';
import { ThemeProvider } from '../../hooks/useTheme';
import { reloadHeld } from '../../utils/reloadHold';

const sciotteLogin = vi.fn();
const sciotteSelect2FA = vi.fn();

vi.mock('../../services/api', () => ({
  oauthApi: {
    sciotteLogin: (...args: unknown[]) => sciotteLogin(...args),
    sciotteSelect2FA: (...args: unknown[]) => sciotteSelect2FA(...args),
    sciotteSubmitOTP: vi.fn(),
    sciotteCancel: vi.fn().mockResolvedValue({ cancelled: false }),
    authorizeUrl: vi.fn(),
  },
}));
vi.mock('../OAuthAppSetupModal', () => ({ default: () => null }));

const NUMBER_MATCH = { status: 'number_match', number: '93' };

/** A refusal the server gave: the sign-in is over, in its own words. */
const LAPSED = {
  response: { status: 400, data: { details: { reason: 'login_flow_expired' } } },
};
/** A request that got no answer: the phone dropped it. */
const NO_ANSWER = new Error('Network Error');
/** The server's word that another step still runs on the sign-in. */
const STEP_RUNNING = {
  response: { status: 409, data: { details: { reason: 'sign_in_step_in_progress' } } },
};

async function signInToNumberMatch(onConnected = vi.fn()) {
  render(
    <ThemeProvider>
      <SciotteLoginModal isOpen onClose={vi.fn()} onConnected={onConnected} target="garmin" />
    </ThemeProvider>,
  );
  const user = userEvent.setup();
  await user.type(screen.getByLabelText(/email/i), 'athlete@example.com');
  await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
  await user.click(screen.getByRole('button', { name: 'Log In' }));
  return user;
}

describe('SciotteLoginModal — a number-match sign-in', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('polls again while the number shows, until the tap connects', async () => {
    sciotteLogin.mockResolvedValue(NUMBER_MATCH);
    sciotteSelect2FA
      .mockResolvedValueOnce(NUMBER_MATCH)
      .mockResolvedValueOnce(NUMBER_MATCH)
      .mockResolvedValueOnce({ status: 'connected', provider: 'sciotte_garmin' });
    const onConnected = vi.fn();
    render(
      <ThemeProvider>
        <SciotteLoginModal isOpen onClose={vi.fn()} onConnected={onConnected} target="garmin" />
      </ThemeProvider>,
    );

    const user = userEvent.setup();
    await user.type(screen.getByLabelText(/email/i), 'athlete@example.com');
    await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
    await user.click(screen.getByRole('button', { name: 'Log In' }));

    await vi.waitFor(() => expect(onConnected).toHaveBeenCalledTimes(1), { timeout: 8000 });
    expect(sciotteSelect2FA).toHaveBeenCalledTimes(3);
    for (const call of sciotteSelect2FA.mock.calls) expect(call[0]).toBe('poll');
  }, 15000);

  it('leaves the number for another method once the poll in flight answers', async () => {
    sciotteLogin.mockResolvedValue(NUMBER_MATCH);
    let answerPoll: (value: unknown) => void = () => undefined;
    sciotteSelect2FA
      .mockImplementationOnce(() => new Promise((resolve) => { answerPoll = resolve; }))
      .mockResolvedValueOnce({
        status: 'two_factor_choice',
        options: [{ id: 'otp', label: 'Get a code from Google Authenticator' }],
      });
    render(
      <ThemeProvider>
        <SciotteLoginModal isOpen onClose={vi.fn()} onConnected={vi.fn()} target="garmin" />
      </ThemeProvider>,
    );

    const user = userEvent.setup();
    await user.type(screen.getByLabelText(/email/i), 'athlete@example.com');
    await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
    await user.click(screen.getByRole('button', { name: 'Log In' }));

    // The first poll is in flight: asking for another method sends nothing yet,
    // since the poll holds the flow until it answers.
    await vi.waitFor(() => expect(sciotteSelect2FA).toHaveBeenCalledTimes(1));
    await user.click(await screen.findByTestId('sciotte-another-way'));
    expect(sciotteSelect2FA).toHaveBeenCalledTimes(1);

    answerPoll(NUMBER_MATCH);
    expect(
      await screen.findByRole('button', { name: 'Get a code from Google Authenticator' }),
    ).toBeInTheDocument();
    expect(sciotteSelect2FA.mock.calls.map((call) => call[0])).toEqual(['poll', 'another_way']);
  }, 15000);

  it('forgets another method a poll overtook, so a retry keeps polling its new number', async () => {
    sciotteLogin.mockResolvedValue(NUMBER_MATCH);
    let failPoll: (reason: unknown) => void = () => undefined;
    sciotteSelect2FA
      .mockImplementationOnce(() => new Promise((_, reject) => { failPoll = reject; }))
      .mockResolvedValueOnce({ status: 'connected', provider: 'sciotte_garmin' });
    const onConnected = vi.fn();
    render(
      <ThemeProvider>
        <SciotteLoginModal isOpen onClose={vi.fn()} onConnected={onConnected} target="garmin" />
      </ThemeProvider>,
    );

    const user = userEvent.setup();
    await user.type(screen.getByLabelText(/email/i), 'athlete@example.com');
    await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
    await user.click(screen.getByRole('button', { name: 'Log In' }));
    await vi.waitFor(() => expect(sciotteSelect2FA).toHaveBeenCalledTimes(1));

    // Asked for while the poll runs, then overtaken: the poll ends the sign-in.
    await user.click(await screen.findByTestId('sciotte-another-way'));
    failPoll(LAPSED);
    await user.click(await screen.findByRole('button', { name: 'Try Again' }));

    // The retry's number is polled, never left for another method unasked.
    await user.click(await screen.findByRole('button', { name: 'Log In' }));
    await vi.waitFor(() => expect(onConnected).toHaveBeenCalledTimes(1), { timeout: 8000 });
    expect(sciotteSelect2FA.mock.calls.map((call) => call[0])).toEqual(['poll', 'poll']);
  }, 15000);

  // A phone drops the request when the athlete leaves the tab to tap the
  // number. That ended the sign-in on "Login failed" while the server still
  // held it (carnet#2030).
  it('keeps the number up and looks again when a poll gets no answer', async () => {
    sciotteLogin.mockResolvedValue(NUMBER_MATCH);
    sciotteSelect2FA
      .mockRejectedValueOnce(NO_ANSWER)
      .mockRejectedValueOnce(STEP_RUNNING)
      .mockResolvedValueOnce({ status: 'connected', provider: 'sciotte_garmin' });
    const onConnected = vi.fn();
    await signInToNumberMatch(onConnected);

    await vi.waitFor(() => expect(sciotteSelect2FA).toHaveBeenCalledTimes(2), { timeout: 8000 });
    expect(screen.getByText('93')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Try Again' })).toBeNull();

    await vi.waitFor(() => expect(onConnected).toHaveBeenCalledTimes(1), { timeout: 8000 });
    expect(sciotteSelect2FA.mock.calls.map((call) => call[0])).toEqual(['poll', 'poll', 'poll']);
  }, 20000);

  it('looks again at once when the athlete comes back to the tab', async () => {
    sciotteLogin.mockResolvedValue(NUMBER_MATCH);
    let answerLook: (value: unknown) => void = () => undefined;
    sciotteSelect2FA
      .mockRejectedValueOnce(NO_ANSWER)
      .mockImplementationOnce(() => new Promise((resolve) => { answerLook = resolve; }));
    const onConnected = vi.fn();
    await signInToNumberMatch(onConnected);
    await vi.waitFor(() => expect(sciotteSelect2FA).toHaveBeenCalledTimes(1));

    // Well inside the wait before the timed look: the return itself looks.
    document.dispatchEvent(new Event('visibilitychange'));
    await vi.waitFor(() => expect(sciotteSelect2FA).toHaveBeenCalledTimes(2), { timeout: 1000 });

    answerLook({ status: 'connected', provider: 'sciotte_garmin' });
    await vi.waitFor(() => expect(onConnected).toHaveBeenCalledTimes(1));
    expect(sciotteSelect2FA).toHaveBeenCalledTimes(2);
  }, 15000);

  it('ends on a refusal the server gave, lost answers or not', async () => {
    sciotteLogin.mockResolvedValue(NUMBER_MATCH);
    sciotteSelect2FA.mockRejectedValueOnce(NO_ANSWER).mockRejectedValueOnce(LAPSED);
    await signInToNumberMatch();

    expect(await screen.findByRole('button', { name: 'Try Again' }, { timeout: 8000 })).toBeInTheDocument();
    expect(sciotteSelect2FA).toHaveBeenCalledTimes(2);
  }, 15000);

  // A closed window keeps its last phase until it opens again: the look it
  // was waiting to send must not follow the cancel its closing sent.
  it('looks no more once the window is closed', async () => {
    sciotteLogin.mockResolvedValue(NUMBER_MATCH);
    sciotteSelect2FA.mockRejectedValueOnce(NO_ANSWER);
    const modal = (isOpen: boolean) => (
      <ThemeProvider>
        <SciotteLoginModal isOpen={isOpen} onClose={vi.fn()} onConnected={vi.fn()} target="garmin" />
      </ThemeProvider>
    );
    const { rerender } = render(modal(true));
    const user = userEvent.setup();
    await user.type(screen.getByLabelText(/email/i), 'athlete@example.com');
    await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
    await user.click(screen.getByRole('button', { name: 'Log In' }));
    await vi.waitFor(() => expect(sciotteSelect2FA).toHaveBeenCalledTimes(1));

    rerender(modal(false));
    const looksAtClose = sciotteSelect2FA.mock.calls.length;
    // Past the wait before a timed look, and a return to the tab besides.
    await new Promise((resolve) => setTimeout(resolve, 2500));
    document.dispatchEvent(new Event('visibilitychange'));
    await new Promise((resolve) => setTimeout(resolve, 100));

    expect(sciotteSelect2FA).toHaveBeenCalledTimes(looksAtClose);
  }, 15000);

  // A build that arrived during the sign-in is taken once nothing holds the
  // reload back. The failure screen offers the athlete another way in, and
  // a reload there would close the window under the offer.
  it('holds a reload back through the sign-in and the failure it ends on', async () => {
    sciotteLogin.mockResolvedValue(NUMBER_MATCH);
    let refuseLook: (reason: unknown) => void = () => undefined;
    sciotteSelect2FA.mockImplementationOnce(
      () => new Promise((_resolve, reject) => { refuseLook = reject; }),
    );
    const { unmount } = render(
      <ThemeProvider>
        <SciotteLoginModal isOpen onClose={vi.fn()} onConnected={vi.fn()} target="garmin" />
      </ThemeProvider>,
    );
    expect(reloadHeld()).toBe(false);
    const user = userEvent.setup();
    await user.type(screen.getByLabelText(/email/i), 'athlete@example.com');
    await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
    await user.click(screen.getByRole('button', { name: 'Log In' }));

    expect(await screen.findByText('93')).toBeInTheDocument();
    expect(reloadHeld()).toBe(true);
    await vi.waitFor(() => expect(sciotteSelect2FA).toHaveBeenCalledTimes(1));
    refuseLook(LAPSED);
    expect(await screen.findByRole('button', { name: 'Try Again' })).toBeInTheDocument();
    expect(reloadHeld()).toBe(true);

    unmount();
    expect(reloadHeld()).toBe(false);
  }, 15000);
});

describe('SciotteLoginModal — a phone approval with no number', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  // The choice is held open while the athlete approves on their phone, for
  // minutes, and the phone drops it. The step went on server-side and its
  // answer reached nobody: the look after it is told how it ended.
  it('waits through a dropped choice and connects when the server says so', async () => {
    sciotteLogin.mockResolvedValue({
      status: 'two_factor_choice',
      options: [{ id: 'app', label: 'Tap Yes on your phone' }],
    });
    sciotteSelect2FA
      .mockRejectedValueOnce(NO_ANSWER)
      .mockRejectedValueOnce(STEP_RUNNING)
      .mockResolvedValueOnce({ status: 'connected', provider: 'sciotte_garmin' });
    const onConnected = vi.fn();
    const user = await signInToNumberMatch(onConnected);

    await user.click(await screen.findByRole('button', { name: 'Tap Yes on your phone' }));
    await vi.waitFor(() => expect(onConnected).toHaveBeenCalledTimes(1), { timeout: 8000 });
    expect(screen.queryByRole('button', { name: 'Try Again' })).toBeNull();
    expect(sciotteSelect2FA.mock.calls.map((call) => call[0])).toEqual(['app', 'poll', 'poll']);
  }, 20000);

  it('shows the number when the prompt comes to ask for one', async () => {
    sciotteLogin.mockResolvedValue({
      status: 'two_factor_choice',
      options: [{ id: 'app', label: 'Tap Yes on your phone' }],
    });
    sciotteSelect2FA
      .mockRejectedValueOnce(NO_ANSWER)
      .mockResolvedValueOnce({ status: 'number_match', number: '57' })
      .mockResolvedValue({ status: 'number_match', number: '57' });
    const user = await signInToNumberMatch();

    await user.click(await screen.findByRole('button', { name: 'Tap Yes on your phone' }));
    expect(await screen.findByText('57', {}, { timeout: 8000 })).toBeInTheDocument();
  }, 20000);
});

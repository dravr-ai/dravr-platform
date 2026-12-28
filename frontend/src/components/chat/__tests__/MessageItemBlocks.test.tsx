// ABOUTME: PHASE 6 tests — MessageItem paints the server's reply blocks through one switch
// ABOUTME: Red the moment a renderer goes back to pulling a URL, a panel or a control out of the prose
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { i18n } from '@pierre/i18n';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { ReplyBlock } from '@pierre/shared-types';
import MessageItem from '../MessageItem';
import { ToastProvider } from '../../ui';
import type { Message } from '../types';

const getProvidersStatus = vi.fn();
const getAiConsent = vi.fn();
const grantAiConsent = vi.fn();
const withdrawAiConsent = vi.fn();

// Only the consent switch reaches the OAuth API; every other import keeps the real module.
vi.mock('../../../services/api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../services/api')>()),
  oauthApi: {
    getProvidersStatus: (...a: unknown[]) => getProvidersStatus(...a),
    getAiConsent: (...a: unknown[]) => getAiConsent(...a),
    grantAiConsent: (...a: unknown[]) => grantAiConsent(...a),
    withdrawAiConsent: (...a: unknown[]) => withdrawAiConsent(...a),
  },
}));

const RECONNECT_URL = 'https://app.dravr.ai/providers/sciotte/login?token=one-time-abc';

function assistantMessage(content = 'Your load is climbing.'): Message {
  return {
    id: 'msg-1',
    role: 'assistant',
    content,
    created_at: '2026-08-24T10:00:00Z',
  };
}

/** A reply whose reads were withheld for the Garmin consent, as the server lays it out. */
function consentBlocks(relayedThrough: string[] = ['intervals_icu']): ReplyBlock[] {
  return [
    { type: 'prose', text: 'Your Garmin rides are not readable until you allow it.' },
    { type: 'ai_consent', consents: [{ provider: 'garmin', relayed_through: relayedThrough }] },
  ];
}

/** The renderer inside what the consent switch reads through: queries and the toast. */
function renderWithConsent(blocks: ReplyBlock[]) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <MessageItem message={assistantMessage()} blocks={blocks} />
      </ToastProvider>
    </QueryClientProvider>,
  );
}

describe('MessageItem reply-block switch', () => {
  it('renders the reconnect call to action from the block, not from a URL in the prose', () => {
    // The regression this turns red: the deleted
    // `/https?:\/\/\S*\/providers\/sciotte\/login\?token=\S+/` match coming
    // back. The prose here carries NO url at all — on a surface that renders a
    // reconnect control the server does not fold the sentence in — so a
    // regex-driven renderer produces no button and this fails.
    const blocks: ReplyBlock[] = [
      { type: 'prose', text: 'I need you to reconnect before I can read that.' },
      {
        type: 'reconnect',
        provider: 'whoop',
        display_name: 'WHOOP',
        url: RECONNECT_URL,
        text: 'Reconnect WHOOP to continue.',
      },
    ];

    render(<MessageItem message={assistantMessage()} blocks={blocks} />);

    const cta = screen.getByRole('link', { name: /Reconnect WHOOP/ });
    expect(cta).toHaveAttribute('href', RECONNECT_URL);
    expect(cta).toHaveAttribute('rel', 'noopener noreferrer');
    expect(screen.getByText('I need you to reconnect before I can read that.')).toBeInTheDocument();
    // The raw token URL is never printed as text beside the control.
    expect(screen.queryByText(RECONNECT_URL)).not.toBeInTheDocument();
  });

  it('says why beside the control, unless the sentence is the one with the link written in it', () => {
    const block = { type: 'reconnect' as const, provider: 'garmin', display_name: 'Garmin', url: RECONNECT_URL };
    const why = 'Your Garmin connection has expired.';
    const prose: ReplyBlock = { type: 'prose', text: 'Your week looks good.' };

    const { unmount } = render(<MessageItem message={assistantMessage()} blocks={[prose, { ...block, text: why }]} />);
    expect(screen.getByText(why)).toBeInTheDocument();
    unmount();

    render(<MessageItem message={assistantMessage()} blocks={[prose, { ...block, text: `${why} ${RECONNECT_URL}` }]} />);
    expect(screen.queryByText(new RegExp(why))).not.toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Reconnect Garmin' })).toBeInTheDocument();
  });

  it.each([
    ['fr', 'Reconnecter Garmin'],
    ['de', 'Garmin erneut verbinden'],
  ])('labels the reconnect as one sentence in %s, the provider where the language puts it', async (locale, label) => {
    await i18n.changeLanguage(locale);
    try {
      const blocks: ReplyBlock[] = [
        { type: 'reconnect', provider: 'sciotte_garmin', display_name: 'Garmin', url: RECONNECT_URL, text: 'X' },
      ];
      render(<MessageItem message={assistantMessage()} blocks={blocks} />);
      expect(screen.getByRole('link', { name: label })).toBeInTheDocument();
    } finally {
      await i18n.changeLanguage('en');
    }
  });

  it('opens the reconnect in a tab the app opened, so it can close itself on the return', async () => {
    const tab = { opener: window as unknown } as Window;
    const open = vi.spyOn(window, 'open').mockReturnValue(tab);
    try {
      const blocks: ReplyBlock[] = [
        { type: 'reconnect', provider: 'garmin', display_name: 'Garmin', url: RECONNECT_URL, text: 'Reconnect Garmin.' },
      ];
      render(<MessageItem message={assistantMessage()} blocks={blocks} />);

      await userEvent.click(screen.getByRole('link', { name: /Reconnect Garmin/ }));

      expect(open).toHaveBeenCalledWith(RECONNECT_URL, '_blank');
      // The provider's pages never reach back into the thread's tab.
      expect(tab.opener).toBeNull();
    } finally {
      open.mockRestore();
    }
  });

  it('renders the controls the actions block carried, with its own group title', async () => {
    const user = userEvent.setup();
    const onActionClick = vi.fn();
    const blocks: ReplyBlock[] = [
      { type: 'prose', text: 'Which session do you want?' },
      {
        type: 'actions',
        title: 'Pick a session',
        actions: [
          { label: 'Seuil 3x10', action_type: 'postback', value: '/plan session seuil' },
          { label: 'Open Strava', action_type: 'url', value: 'https://www.strava.com/athlete' },
        ],
      },
    ];

    render(<MessageItem message={assistantMessage()} blocks={blocks} onActionClick={onActionClick} />);

    expect(screen.getByText('Pick a session')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Open Strava' }));
    expect(onActionClick).toHaveBeenCalledWith({
      label: 'Open Strava',
      action_type: 'url',
      value: 'https://www.strava.com/athlete',
    });
  });

  it('draws the activity panel from its block and counts the real activities', () => {
    const blocks: ReplyBlock[] = [
      { type: 'activity_list', text: '1. Long run - 24 km\n2. Threshold 3x10 - 14 km' },
      { type: 'prose', text: 'Your load is climbing.' },
    ];

    render(<MessageItem message={assistantMessage()} blocks={blocks} />);

    expect(screen.getByText('Your Activities (2)')).toBeInTheDocument();
    expect(screen.getByText('Your load is climbing.')).toBeInTheDocument();
  });

  it('renders a verdict chip from the block chips alone, counting each status', () => {
    const blocks: ReplyBlock[] = [
      { type: 'prose', text: 'Your VO2max is 82.' },
      {
        type: 'verdicts',
        chips: [
          { claim: 'Your VO2max is 82.', contradicted: true },
          { claim: 'Sleep six hours is plenty.', contradicted: false },
        ],
      },
    ];

    render(<MessageItem message={assistantMessage()} blocks={blocks} />);

    expect(screen.getByText('1 contradicted · 1 unsupported')).toBeInTheDocument();
  });

  it('draws no notice inside the message — the conversation banner owns it', () => {
    const blocks: ReplyBlock[] = [
      { type: 'prose', text: 'Here is your week.' },
      {
        type: 'notice',
        notice: {
          kind: 'quota_warning',
          level: 'approaching',
          current: 45,
          limit: 50,
          resets_at: '2026-08-26T00:00:00Z',
        },
      },
    ];

    render(<MessageItem message={assistantMessage()} blocks={blocks} />);

    expect(screen.getByText('Here is your week.')).toBeInTheDocument();
    expect(screen.queryByText(/45\/50/)).not.toBeInTheDocument();
  });

  it('falls back to the transcript row when the turn sent no blocks', () => {
    // A conversation read back from history has no block list on the wire.
    render(<MessageItem message={assistantMessage('Nice negative split.')} />);
    expect(screen.getByText('Nice negative split.')).toBeInTheDocument();
  });
  it("draws an agent's welcome under the agent's name, its starters as buttons that send them", async () => {
    // carnet#735: the row an agent posts when it is bound into a thread is
    // read back from history — no block list — with its starters in the
    // persisted `actions`. It renders like any agent message.
    const user = userEvent.setup();
    const onActionClick = vi.fn();
    const starters = [
      'Que manger avant une course à 6 h du matin ?',
      'Comment faire ma charge glucidique pour un marathon ?',
      'Combien de gels pour un marathon ?',
    ];
    const welcome: Message = {
      id: 'welcome-1',
      role: 'assistant',
      content: 'Bonjour ! Agent Ravitaillement de Dravr, à ton écoute.\n\nSpécialiste du ravitaillement.',
      finish_reason: 'agent_welcome',
      created_at: '2026-10-02T10:00:00Z',
      actions: {
        title: 'Pour commencer, tu peux me demander :',
        actions: [
          ...starters.map((q) => ({ label: q, action_type: 'postback', value: q })),
          { label: "Changer d'agent", action_type: 'postback', value: '/agent' },
        ],
      },
    };

    render(
      <MessageItem message={welcome} assistantLabel="Agent Ravitaillement" onActionClick={onActionClick} />,
    );

    expect(screen.getByText('Agent Ravitaillement')).toBeInTheDocument();
    expect(screen.getByText(/Agent Ravitaillement de Dravr/)).toBeInTheDocument();
    expect(screen.getByText('Pour commencer, tu peux me demander :')).toBeInTheDocument();
    for (const q of starters) {
      // Ink links, as the empty thread draws its starters: no pill (D3, carnet#1528).
      const starter = screen.getByRole('button', { name: q });
      expect(starter).toHaveClass('text-primary');
      expect(starter.className).not.toMatch(/\bbg-/);
    }
    await user.click(screen.getByRole('button', { name: starters[1] }));
    expect(onActionClick).toHaveBeenCalledWith({
      label: starters[1],
      action_type: 'postback',
      value: starters[1],
    });

    // Changing agent is not one of the questions to ask: a row of its own (carnet#2200).
    const change = screen.getByRole('button', { name: "Changer d'agent" });
    expect(screen.getByTestId('welcome-starters')).not.toContainElement(change);
    await user.click(change);
    expect(onActionClick).toHaveBeenLastCalledWith({
      label: "Changer d'agent",
      action_type: 'postback',
      value: '/agent',
    });
  });

  it("offers only copy on an agent's welcome — no model wrote it to rate, share, regenerate or label", () => {
    // Review of carnet#735: the welcome row drew Share, both ratings,
    // Regenerate and the conversation's model label. Regenerate walked back to
    // the `/agent add` line, re-sent it and dropped the welcome from the cache;
    // a rating filed feedback against a row no model produced.
    const handlers = {
      onCopy: vi.fn(),
      onShare: vi.fn(),
      onThumbsUp: vi.fn(),
      onThumbsDown: vi.fn(),
      onRetry: vi.fn(),
    };
    const metadata = { model: 'gemini-test-model', executionTimeMs: 0 };
    const welcome: Message = {
      id: 'welcome-2',
      role: 'assistant',
      content: "Hi! Dravr's Tempo Agent here.",
      finish_reason: 'agent_welcome',
      created_at: '2026-10-02T10:00:00Z',
      actions: {
        title: 'To get started, you can ask me:',
        actions: [{ label: 'Plan my tempo week', action_type: 'postback', value: 'Plan my tempo week' }],
      },
    };

    const { unmount } = render(
      <MessageItem message={assistantMessage()} metadata={metadata} {...handlers} />,
    );
    // The control: a model's reply draws all five, and its model.
    expect(screen.getAllByRole('button')).toHaveLength(5);
    expect(screen.getByText('gemini-test-model')).toBeInTheDocument();
    unmount();

    render(<MessageItem message={welcome} metadata={metadata} {...handlers} />);
    const group = screen.getByRole('group');
    const controls = group.querySelectorAll('button');
    expect(controls).toHaveLength(1);
    controls[0].click();
    expect(handlers.onCopy).toHaveBeenCalledTimes(1);
    expect(screen.queryByText('gemini-test-model')).not.toBeInTheDocument();
  });

  it("offers only copy on a failed turn's notice — no regenerate, rating, share or model (carnet#1363)", () => {
    // The platform closes a turn that failed after its question was stored
    // with the localized `messaging.turn_interrupted` notice, which already
    // says to send the question again. Drawn as a model reply it offered retry
    // a second time as Regenerate — which re-sent the question, a duplicate
    // user row — and Good/Poor filed feedback against a row no model wrote.
    const handlers = {
      onCopy: vi.fn(),
      onShare: vi.fn(),
      onThumbsUp: vi.fn(),
      onThumbsDown: vi.fn(),
      onRetry: vi.fn(),
    };
    const metadata = { model: 'gemini-test-model', executionTimeMs: 0 };
    const notice: Message = {
      id: 'notice-1',
      role: 'assistant',
      content: "My reply was cut off before it reached you. Send your question again and I'll pick it back up.",
      finish_reason: 'interrupted',
      created_at: '2026-11-03T10:00:00Z',
    };

    render(<MessageItem message={notice} metadata={metadata} {...handlers} />);
    const controls = screen.getByRole('group').querySelectorAll('button');
    expect(controls).toHaveLength(1);
    expect(screen.queryByTitle('Regenerate response')).not.toBeInTheDocument();
    expect(screen.queryByTitle('Good response')).not.toBeInTheDocument();
    expect(screen.queryByTitle('Poor response')).not.toBeInTheDocument();
    controls[0].click();
    expect(handlers.onCopy).toHaveBeenCalledTimes(1);
    expect(handlers.onRetry).not.toHaveBeenCalled();
    expect(screen.queryByText('gemini-test-model')).not.toBeInTheDocument();
  });

  describe('the AI consent switch under a reply (carnet#1968)', () => {
    let garminConsent: boolean;

    beforeEach(() => {
      vi.clearAllMocks();
      garminConsent = false;
      getProvidersStatus.mockResolvedValue({
        providers: [{ provider: 'intervals_icu', display_name: 'Intervals.icu', connected: true }],
      });
      getAiConsent.mockImplementation(async () => garminConsent);
      grantAiConsent.mockImplementation(async () => {
        garminConsent = true;
      });
      withdrawAiConsent.mockImplementation(async () => {
        garminConsent = false;
      });
    });

    it('draws the card from the block: its title, its wording, the switch and the relay caption', async () => {
      renderWithConsent(consentBlocks());

      const card = screen.getByRole('group', { name: 'AI use of your data' });
      // The consent's own wording, as Privacy & Data shows it (carnet#1968).
      expect(card).toHaveTextContent(
        'Withdrawing stops AI use at once: your data stays visible in the app and the connection stays active.',
      );
      const toggle = await screen.findByRole('switch', { name: 'Let my AI agent read Garmin data' });
      await vi.waitFor(() => expect(toggle).toBeEnabled());
      expect(toggle).toHaveAttribute('aria-checked', 'false');
      expect(getAiConsent).toHaveBeenCalledWith('garmin');
      expect(screen.getByTestId('ai-consent-relayed-garmin')).toHaveTextContent(
        'Covers the Garmin workouts that reach Dravr through Intervals.icu.',
      );
    });

    it('shows no relay caption when nothing relays the recordings', async () => {
      renderWithConsent(consentBlocks([]));

      await screen.findByRole('switch', { name: 'Let my AI agent read Garmin data' });
      expect(screen.queryByTestId('ai-consent-relayed-garmin')).not.toBeInTheDocument();
    });

    it('gives the consent through the give endpoint and says so; turning it off withdraws it', async () => {
      const user = userEvent.setup();
      renderWithConsent(consentBlocks());
      const toggle = await screen.findByRole('switch', { name: 'Let my AI agent read Garmin data' });
      await vi.waitFor(() => expect(toggle).toBeEnabled());

      await user.click(toggle);
      expect(grantAiConsent).toHaveBeenCalledWith('garmin');
      expect(await screen.findByRole('status')).toHaveTextContent(
        'AI use allowed. Your agent reads Garmin data from now on.',
      );
      expect(toggle).toHaveAttribute('aria-checked', 'true');

      await user.click(toggle);
      expect(withdrawAiConsent).toHaveBeenCalledWith('garmin');
      await vi.waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'false'));
      // Nothing follows a change but the line under the row: no re-ask, no navigation.
      expect(screen.queryByRole('status')).not.toBeInTheDocument();
    });

    it('says so in a toast when the change fails, and keeps the server state', async () => {
      grantAiConsent.mockRejectedValueOnce(new Error('offline'));
      const user = userEvent.setup();
      renderWithConsent(consentBlocks());
      const toggle = await screen.findByRole('switch', { name: 'Let my AI agent read Garmin data' });
      await vi.waitFor(() => expect(toggle).toBeEnabled());

      await user.click(toggle);
      expect(await screen.findByText('Could not update your AI consent. Please try again.')).toBeInTheDocument();
      expect(toggle).toHaveAttribute('aria-checked', 'false');
    });
  });

  it('gives each starter chip the coarse-pointer touch target', () => {
    // DESIGN.md "Layout": 44×44 px under a coarse pointer, which the `touch-target`
    // class supplies; the plain chip was ~32 px tall on a phone browser.
    render(
      <MessageItem
        message={assistantMessage()}
        blocks={[
          { type: 'actions', actions: [{ label: 'Plan my tempo week', action_type: 'postback', value: 'x' }] },
        ]}
      />,
    );
    expect(screen.getByRole('button', { name: 'Plan my tempo week' })).toHaveClass('touch-target');
  });
});

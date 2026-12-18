// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The thread every web chat surface shares, driven through its own hook with no host chrome around it
// ABOUTME: Pins a typed send, an outside app's thread read-only, a stop reaching the running turn, a send with no thread opening one the host's way, the composer's focus rule, and that only an admin reads which model wrote a reply

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { TurnFailedError } from '@pierre/api-client';
import { MONTHLY_REPLIES_LIMIT_TYPE } from '@pierre/ui-logic';
import type {
  CoachingGroup,
  DraftState,
  Message,
  SubjectPlanResponse,
  UserRole,
  WorkoutPlan,
} from '@pierre/shared-types';
import ChatThread from '../ChatThread';
import { useChatThread, type OpenThread } from '../useChatThread';
import type { PendingComposerAction, WorkspacePlanSurface } from '../types';
import { ToastProvider } from '../../ui';

const CONVERSATION_ID = 'conv-1';

const getConversations = vi.fn();
const getConversationMessages = vi.fn();
const sendTurn = vi.fn();
const stopTurn = vi.fn();
const getSubjectPlan = vi.fn();
const listParticipants = vi.fn();
const getGroup = vi.fn();
const readRoom = vi.fn();

vi.mock('../../../services/api', () => ({
  chatApi: {
    getConversations: (...a: unknown[]) => getConversations(...a),
    getConversationMessages: (...a: unknown[]) => getConversationMessages(...a),
    getConversationVerdicts: vi.fn().mockResolvedValue({ verdicts: [] }),
    sendTurn: (...a: unknown[]) => sendTurn(...a),
    stopTurn: (...a: unknown[]) => stopTurn(...a),
    markConversationRead: vi.fn().mockResolvedValue(undefined),
    getSubjectPlan: (...a: unknown[]) => getSubjectPlan(...a),
    listParticipants: (...a: unknown[]) => listParticipants(...a),
  },
  coachesApi: { list: vi.fn().mockResolvedValue({ agents: [] }) },
  providersApi: {
    getProvidersStatus: vi.fn().mockResolvedValue({ providers: [{ provider: 'strava', connected: true }] }),
  },
  groupsApi: {
    getGroup: (...a: unknown[]) => getGroup(...a),
    readRoom: (...a: unknown[]) => readRoom(...a),
  },
}));

vi.mock('../../../services/analytics', () => ({ track: vi.fn() }));
// The viewer's role decides whether a reply names its model; each test sets it.
const viewer = vi.hoisted(() => ({ role: 'user' as UserRole }));
vi.mock('../../../hooks/useAuth', () => ({
  useAuth: () => ({ user: { id: 'viewer-1', role: viewer.role } }),
}));
// The Usage page is offered, so a reply-limit card may sell; its own suite pins the gate.
vi.mock('../../../hooks/useBillingSurface', () => ({
  useBillingSurface: () => ({ shown: true, settled: true }),
}));
vi.mock('../../../hooks/useUsageStatus', () => ({
  useUsageStatus: () => ({
    level: 'none',
    sendDisabled: false,
    text: null,
    invalidate: vi.fn(),
    applyNotice: vi.fn(),
  }),
}));

const EARLIER: Message[] = [
  { id: 'm1', role: 'user', content: 'Hi', created_at: '2026-09-30T08:00:00Z' },
  { id: 'm2', role: 'assistant', content: 'Hi, ready when you are.', created_at: '2026-09-30T08:00:04Z' },
];

type TurnOptions = { onDone?: (turn: unknown) => void };

/** A turn that stays in flight until the test ends it. */
function heldTurn() {
  let finish: (turn: unknown) => void = () => undefined;
  sendTurn.mockImplementationOnce(
    (_id: string, _content: string, options: TurnOptions) =>
      new Promise<void>(resolve => {
        finish = turn => {
          options.onDone?.(turn);
          resolve();
        };
      }),
  );
  return { finish: (turn: unknown) => finish(turn) };
}

/** A turn the server refuses through the stream's `failed` frame. */
function failingTurn(error: unknown) {
  sendTurn.mockImplementationOnce(
    (_id: string, _content: string, options: { onError?: (error: unknown) => void }) => {
      options.onError?.(error);
      return Promise.resolve();
    },
  );
}

/** A refusal at the monthly replies, as the server's `failed` frame carries it. */
function monthlyRefusal(extra: Record<string, unknown> = {}): TurnFailedError {
  return new TurnFailedError(
    'Monthly replies used',
    'QuotaExceeded',
    { limit_type: MONTHLY_REPLIES_LIMIT_TYPE, current: 100, limit: 100, resets_at: '2027-02-01T12:00:00Z', ...extra },
    429,
  );
}

function turnEnding(content: string) {
  return {
    assistant: {
      message: { id: 'm4', role: 'assistant', content, created_at: '2026-09-30T08:01:00Z' },
      blocks: [{ type: 'prose', text: content }],
      finish_reason: 'stop',
    },
    telemetry: { model: 'test-model', execution_time_ms: 10 },
  };
}

/** The smallest host: it owns the thread and draws nothing but it. */
function Host(props: {
  initial: string | null;
  openThread: OpenThread;
  focusComposerOnOpen?: boolean;
  action?: PendingComposerAction;
  /** Threads the host offers to open, the way a conversation list does; `null` is new chat. */
  switchTo?: (string | null)[];
  /** The athlete workspace's way of drawing the thread: no private lane, plan cards as one line. */
  privateLane?: boolean;
  planSurface?: WorkspacePlanSurface;
}) {
  const [conversationId, setConversationId] = useState<string | null>(props.initial);
  const [action, setAction] = useState<PendingComposerAction | null>(props.action ?? null);
  const thread = useChatThread({
    conversationId,
    onSelectConversation: setConversationId,
    openThread: props.openThread,
    pendingComposerAction: action,
    onPendingComposerActionConsumed: () => setAction(null),
    privateLane: props.privateLane,
  });
  return (
    <div className="flex h-full flex-col">
      <p data-testid="host-conversation">{conversationId ?? 'none'}</p>
      <p data-testid="host-subtitle">{thread.subtitle ?? ''}</p>
      {props.switchTo?.map(id => (
        <button key={id ?? 'none'} type="button" onClick={() => setConversationId(id)}>{`open ${id ?? 'new chat'}`}</button>
      ))}
      <ChatThread
        thread={thread}
        conversationTitle={thread.title}
        followOnOpen
        focusComposerOnOpen={props.focusComposerOnOpen ?? false}
        planSurface={props.planSurface}
      />
    </div>
  );
}

function renderThread(props: Parameters<typeof Host>[0]) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <Host {...props} />
      </ToastProvider>
    </QueryClientProvider>,
  );
}

function composer(): HTMLTextAreaElement {
  const field = document.querySelector<HTMLTextAreaElement>('textarea[data-composer="true"]');
  if (!field) throw new Error('no composer on screen');
  return field;
}

describe('ChatThread', () => {
  const openThread = vi.fn<OpenThread>();

  beforeEach(() => {
    vi.clearAllMocks();
    viewer.role = 'user';
    getConversations.mockResolvedValue({
      conversations: [{ id: CONVERSATION_ID, title: 'Half marathon', agent_id: null }],
      total: 1,
    });
    getConversationMessages.mockResolvedValue({ messages: EARLIER });
    openThread.mockResolvedValue({ id: 'conv-new' });
  });

  it('sends the typed line into the open thread, clears the composer and draws the reply', async () => {
    const turn = heldTurn();
    const user = userEvent.setup();
    renderThread({ initial: CONVERSATION_ID, openThread });

    await screen.findByText('Hi, ready when you are.');
    await user.type(composer(), 'How does my week look?');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));

    expect(sendTurn).toHaveBeenCalledTimes(1);
    expect(sendTurn.mock.calls[0][0]).toBe(CONVERSATION_ID);
    expect(sendTurn.mock.calls[0][1]).toBe('How does my week look?');
    expect(composer()).toHaveValue('');
    expect(await screen.findByText('How does my week look?')).toBeInTheDocument();

    await act(async () => {
      turn.finish(turnEnding('Your week: 42 km, all easy.'));
    });
    expect(await screen.findByText('Your week: 42 km, all easy.')).toBeInTheDocument();
    expect(openThread).not.toHaveBeenCalled();
  });

  it('draws the reply-limit card in place of the failure line, and a turn that lands takes it down', async () => {
    failingTurn(monthlyRefusal());
    const user = userEvent.setup();
    renderThread({ initial: CONVERSATION_ID, openThread });

    await screen.findByText('Hi, ready when you are.');
    await user.type(composer(), 'One more question');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));

    const card = await screen.findByTestId('reply-limit-card');
    expect(card).toHaveAttribute('data-kind', 'own');
    expect(card).toHaveTextContent(i18n.t('billing.limitCard.title', { limit: 100 }));
    expect(screen.getByRole('button', { name: i18n.t('billing.limitCard.upgrade') })).toBeInTheDocument();
    expect(screen.queryByTestId('turn-error')).not.toBeInTheDocument();

    // Commands still answer: the next turn lands and the card goes.
    const turn = heldTurn();
    await user.type(composer(), '/help');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));
    await act(async () => {
      turn.finish(turnEnding('Here is what I can do.'));
    });
    expect(await screen.findByText('Here is what I can do.')).toBeInTheDocument();
    expect(screen.queryByTestId('reply-limit-card')).not.toBeInTheDocument();
  });

  it('keeps the reply-limit card to the thread the turn was refused in', async () => {
    getConversations.mockResolvedValue({
      conversations: [
        { id: CONVERSATION_ID, title: 'Half marathon', agent_id: null },
        { id: 'conv-2', title: 'Recovery', agent_id: null },
      ],
      total: 2,
    });
    failingTurn(monthlyRefusal());
    const user = userEvent.setup();
    renderThread({ initial: CONVERSATION_ID, openThread, switchTo: ['conv-2'] });

    await screen.findByText('Hi, ready when you are.');
    await user.type(composer(), 'One more question');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));
    await screen.findByTestId('reply-limit-card');

    await user.click(screen.getByRole('button', { name: 'open conv-2' }));
    await waitFor(() => expect(screen.getByTestId('host-conversation')).toHaveTextContent('conv-2'));
    expect(screen.queryByTestId('reply-limit-card')).not.toBeInTheDocument();
  });

  it('keeps the plain failure line for every other refusal', async () => {
    failingTurn(new TurnFailedError('Daily cap', 'QuotaExceeded', { limit_type: 'daily_messages', current: 50, limit: 50 }, 429));
    const user = userEvent.setup();
    renderThread({ initial: CONVERSATION_ID, openThread });

    await screen.findByText('Hi, ready when you are.');
    await user.type(composer(), 'One more question');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));

    expect(await screen.findByTestId('turn-error')).toBeInTheDocument();
    expect(screen.queryByTestId('reply-limit-card')).not.toBeInTheDocument();
  });

  it("disables the composer on an outside app's thread, and says where to reply", async () => {
    getConversations.mockResolvedValue({
      conversations: [{ id: CONVERSATION_ID, title: 'Script thread', agent_id: null, channel_type: 'api' }],
      total: 1,
    });
    renderThread({ initial: CONVERSATION_ID, openThread });

    await screen.findByText('Hi, ready when you are.');
    const notice = i18n.t('chat.outsideAppThreadReadOnly');
    expect(notice, 'the notice has its words in the catalogue').not.toBe('chat.outsideAppThreadReadOnly');
    await waitFor(() => expect(composer()).toBeDisabled());
    expect(composer(), 'the composer says where to reply').toHaveAttribute('placeholder', notice);
  });

  it('never shows an athlete which model wrote a reply, live or reloaded', async () => {
    getConversations.mockResolvedValue({
      conversations: [{ id: CONVERSATION_ID, title: 'Half marathon', agent_id: null, model: 'stored-model' }],
      total: 1,
    });
    const turn = heldTurn();
    const user = userEvent.setup();
    renderThread({ initial: CONVERSATION_ID, openThread });

    await screen.findByText('Hi, ready when you are.');
    await user.type(composer(), 'How does my week look?');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));
    await act(async () => {
      turn.finish(turnEnding('Your week: 42 km, all easy.'));
    });
    await screen.findByText('Your week: 42 km, all easy.');

    expect(screen.queryByText(/test-model/), 'the live reply names no model').not.toBeInTheDocument();
    expect(screen.queryByText(/stored-model/), 'the reloaded reply names no model').not.toBeInTheDocument();
  });

  it('shows an admin the model under each reply, live and reloaded', async () => {
    viewer.role = 'admin';
    getConversations.mockResolvedValue({
      conversations: [{ id: CONVERSATION_ID, title: 'Half marathon', agent_id: null, model: 'stored-model' }],
      total: 1,
    });
    const turn = heldTurn();
    const user = userEvent.setup();
    renderThread({ initial: CONVERSATION_ID, openThread });

    expect(await screen.findByText(/stored-model/), 'the reloaded reply names its model').toBeInTheDocument();
    await user.type(composer(), 'How does my week look?');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));
    await act(async () => {
      turn.finish(turnEnding('Your week: 42 km, all easy.'));
    });
    await screen.findByText('Your week: 42 km, all easy.');

    expect(screen.getByText(/test-model/), 'the live reply names its model').toBeInTheDocument();
  });

  it('asks the server to stop the running turn from the composer’s stop button', async () => {
    const turn = heldTurn();
    stopTurn.mockResolvedValue(true);
    const user = userEvent.setup();
    renderThread({ initial: CONVERSATION_ID, openThread });

    await screen.findByText('Hi, ready when you are.');
    await user.type(composer(), 'How does my week look?');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));

    await user.click(await screen.findByRole('button', { name: i18n.t('chat.stopTurnAria') }));
    expect(stopTurn).toHaveBeenCalledWith(CONVERSATION_ID);
    await waitFor(() => expect(screen.getByTestId('stop-turn-button')).toBeDisabled());

    await act(async () => {
      turn.finish(turnEnding('Reply stopped.'));
    });
    expect(await screen.findByRole('button', { name: i18n.t('chat.sendMessageAria') })).toBeInTheDocument();
  });

  it('opens a thread the host’s way for a send with none open, then sends into it', async () => {
    sendTurn.mockResolvedValue(undefined);
    renderThread({
      initial: null,
      openThread,
      action: { kind: 'send', text: 'uc:1:about_me_more', display: 'Finish my profile' },
    });

    await waitFor(() => expect(sendTurn).toHaveBeenCalledTimes(1));
    // The athlete speaks first, so the thread's agent posts no welcome over the answer.
    expect(openThread).toHaveBeenCalledWith({ athlete_speaks_first: true });
    expect(screen.getByTestId('host-conversation')).toHaveTextContent('conv-new');
    expect(sendTurn.mock.calls[0][0]).toBe('conv-new');
    expect(sendTurn.mock.calls[0][1]).toBe('uc:1:about_me_more');
    expect(await screen.findByText('Finish my profile')).toBeInTheDocument();
  });

  it('keeps each thread’s unsent line to that thread when the athlete switches between them', async () => {
    // Ids of their own: a draft outlives the render, and no other test opens these.
    getConversations.mockResolvedValue({
      conversations: [
        { id: 'conv-frederic', title: 'Plan · Frederic', agent_id: null },
        { id: 'conv-room', title: 'Coaching Freddy', agent_id: null },
      ],
      total: 2,
    });
    const user = userEvent.setup();
    renderThread({ initial: 'conv-frederic', openThread, switchTo: ['conv-frederic', 'conv-room'] });

    await screen.findByText('Hi, ready when you are.');
    await user.type(composer(), 'je suis pret');

    await user.click(screen.getByRole('button', { name: 'open conv-room' }));
    await waitFor(() => expect(screen.getByTestId('host-conversation')).toHaveTextContent('conv-room'));
    expect(composer()).toHaveValue('');
    await user.type(composer(), 'Saturday works');

    await user.click(screen.getByRole('button', { name: 'open conv-frederic' }));
    await waitFor(() => expect(composer()).toHaveValue('je suis pret'));

    await user.click(screen.getByRole('button', { name: 'open conv-room' }));
    await waitFor(() => expect(composer()).toHaveValue('Saturday works'));
    expect(sendTurn).not.toHaveBeenCalled();
  });

  it('keeps a line typed in new chat there when the athlete opens an existing thread', async () => {
    getConversations.mockResolvedValue({
      conversations: [{ id: 'conv-picked', title: 'Picked by hand', agent_id: null }],
      total: 1,
    });
    const user = userEvent.setup();
    renderThread({ initial: null, openThread, switchTo: ['conv-picked', null] });

    await user.type(composer(), 'typed in a new chat');
    await user.click(screen.getByRole('button', { name: 'open conv-picked' }));
    await waitFor(() => expect(screen.getByTestId('host-conversation')).toHaveTextContent('conv-picked'));
    expect(composer()).toHaveValue('');

    await user.click(screen.getByRole('button', { name: 'open new chat' }));
    await waitFor(() => expect(composer()).toHaveValue('typed in a new chat'));
    expect(openThread).not.toHaveBeenCalled();
  });

  it('moves a line drafted with no thread open into the thread opened for it', async () => {
    openThread.mockResolvedValue({ id: 'conv-drafted' });
    renderThread({ initial: null, openThread, action: { kind: 'draft', text: 'How was my week?' } });

    await waitFor(() => expect(screen.getByTestId('host-conversation')).toHaveTextContent('conv-drafted'));
    await waitFor(() => expect(composer()).toHaveValue('How was my week?'));
    expect(sendTurn).not.toHaveBeenCalled();
  });

  it('leaves focus where it was unless the host asks the composer to take it', async () => {
    const first = renderThread({ initial: CONVERSATION_ID, openThread, focusComposerOnOpen: false });
    await screen.findByText('Hi, ready when you are.');
    expect(composer()).not.toHaveFocus();
    first.unmount();

    renderThread({ initial: CONVERSATION_ID, openThread, focusComposerOnOpen: true });
    await screen.findByText('Hi, ready when you are.');
    expect(composer()).toHaveFocus();
  });

  it.each(['api', 'a2a'])(
    'reads a thread an outside app owns (%s) but offers no composer to post on it (carnet#1966)',
    async channel_type => {
      getConversations.mockResolvedValue({
        conversations: [{ id: CONVERSATION_ID, title: 'Script', agent_id: null, channel_type }],
        total: 1,
      });
      renderThread({ initial: CONVERSATION_ID, openThread });

      await screen.findByText('Hi, ready when you are.');
      await waitFor(() => expect(composer()).toBeDisabled());
      // A line in the field: an empty composer disables Send on its own, so
      // only with text does a disabled Send say the thread is read-only.
      fireEvent.change(composer(), { target: { value: 'Post this here' } });
      expect(composer()).toHaveValue('Post this here');
      expect(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') })).toBeDisabled();
      expect(sendTurn).not.toHaveBeenCalled();
    },
  );

  it("keeps the composer on the app's own thread", async () => {
    getConversations.mockResolvedValue({
      conversations: [{ id: CONVERSATION_ID, title: 'Half marathon', agent_id: null, channel_type: 'web' }],
      total: 1,
    });
    renderThread({ initial: CONVERSATION_ID, openThread });

    await screen.findByText('Hi, ready when you are.');
    expect(composer()).not.toBeDisabled();
    fireEvent.change(composer(), { target: { value: 'Post this here' } });
    expect(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') })).toBeEnabled();
  });
});

describe("ChatThread in a coach's own threads", () => {
  const openThread = vi.fn<OpenThread>();
  const PLAN_ID = 'conv-plan-alice';
  const ROOM_ID = 'conv-room';
  const GROUP_ID = 'group-tri';
  const ALICE = { user_id: 'user-alice', display_name: 'Alice Runner' };
  const PLAN: WorkoutPlan = {
    goal_race: { name: 'Harricana 65K', date: '2027-09-11', discipline: 'trail', priority: 'A' },
    phases: [],
    weeks: [],
    weeks_deferred: 0,
  };
  const DRAFT: DraftState = { draft_id: 'draft-7', updated_at: '2026-10-16T14:05:00Z', conflicts: [], season_relaid: false };

  function subjectPlan(draft: DraftState | null): SubjectPlanResponse {
    return { athlete: ALICE, today: '2026-10-16', live: null, draft: draft ? PLAN : null, draft_state: draft, proposed_dates: [] };
  }

  function group(coachId: string): CoachingGroup {
    return {
      id: GROUP_ID,
      tenant_id: 'tenant-a',
      name: 'Tri — longue distance',
      description: null,
      agent_id: null,
      agent_title: 'Dravr',
      agent_handle: 'dravr',
      owner_id: coachId,
      coach_user_id: coachId,
      coach_display_name: 'Philippe',
      peer_data_sharing: false,
      respond_mode: 'all',
      digest_mode: 'off',
      max_members: 10,
      is_active: true,
      created_at: '2026-10-01T00:00:00Z',
      updated_at: '2026-10-01T00:00:00Z',
      solo_athlete: null,
    };
  }

  beforeEach(() => {
    vi.clearAllMocks();
    viewer.role = 'user';
    getConversations.mockResolvedValue({
      conversations: [
        {
          id: PLAN_ID,
          title: "Alice Runner's plan",
          agent_id: null,
          subject_user_id: ALICE.user_id,
          subject_display_name: ALICE.display_name,
        },
        { id: ROOM_ID, title: 'Tri — longue distance', agent_id: null, group_id: GROUP_ID, group_name: 'Tri — longue distance' },
      ],
      total: 2,
    });
    getConversationMessages.mockResolvedValue({ messages: [] });
    listParticipants.mockResolvedValue([
      { user_id: 'viewer-1', role: 'owner', added_by: 'viewer-1', added_at: '2026-10-16T12:00:00Z' },
    ]);
    getSubjectPlan.mockResolvedValue(subjectPlan(null));
    getGroup.mockResolvedValue(group('viewer-1'));
    readRoom.mockResolvedValue([]);
  });

  it("says an empty plan thread is the coach's, names the agent in the composer, and starts the plan in one tap", async () => {
    heldTurn();
    const user = userEvent.setup();
    renderThread({ initial: PLAN_ID, openThread });

    expect(await screen.findByTestId('chat-plan-thread-empty')).toHaveTextContent(
      i18n.t('humanCoach.planThread.empty', { name: 'Alice Runner' }),
    );
    expect(composer()).toHaveAttribute('placeholder', 'Write to the agent about Alice Runner’s plan…');
    expect(composer()).toHaveAccessibleName('Write to the agent about Alice Runner’s plan…');

    await user.click(await screen.findByRole('button', { name: 'Draft Alice Runner’s plan' }));
    expect(sendTurn).toHaveBeenCalledTimes(1);
    expect(sendTurn.mock.calls[0][0]).toBe(PLAN_ID);
    expect(sendTurn.mock.calls[0][1]).toBe(i18n.t('humanCoach.planThread.starterMessage', { name: 'Alice Runner' }));
    expect(screen.queryByTestId('chat-plan-thread-starter')).not.toBeInTheDocument();
  });

  it('draws the open draft with its controls in an empty plan thread, with no start beside it', async () => {
    getSubjectPlan.mockResolvedValue(subjectPlan(DRAFT));
    renderThread({ initial: PLAN_ID, openThread });

    const card = await screen.findByTestId('chat-plan-thread-open-draft');
    expect(card).toHaveTextContent('Harricana 65K');
    expect(await screen.findByRole('button', { name: 'Publish to Alice Runner' })).toBeEnabled();
    expect(screen.getByTestId('chat-plan-thread-empty')).toBeInTheDocument();
    expect(screen.queryByTestId('chat-plan-thread-starter')).not.toBeInTheDocument();
  });

  it('draws the open draft under a thread whose rows never carried it', async () => {
    getSubjectPlan.mockResolvedValue(subjectPlan(DRAFT));
    getConversationMessages.mockResolvedValue({ messages: EARLIER });
    renderThread({ initial: PLAN_ID, openThread });

    await screen.findByText('Hi, ready when you are.');
    expect(await screen.findByTestId('chat-plan-thread-open-draft')).toHaveTextContent('Harricana 65K');
    expect(screen.queryByTestId('chat-plan-thread-empty')).not.toBeInTheDocument();
  });

  it('draws no second card when a row read back already shows the open draft', async () => {
    getSubjectPlan.mockResolvedValue(subjectPlan(DRAFT));
    getConversationMessages.mockResolvedValue({
      messages: [
        {
          id: 'm-draft',
          role: 'assistant',
          content: 'Draft saved.',
          created_at: '2026-10-16T14:05:01Z',
          scene_blocks: JSON.stringify([{ kind: 'workout_plan', plan: PLAN, subject: ALICE, draft: DRAFT }]),
        },
      ],
    });
    renderThread({ initial: PLAN_ID, openThread });

    await screen.findByText('Draft saved.');
    await waitFor(() => expect(getSubjectPlan).toHaveBeenCalledWith(PLAN_ID));
    expect(await screen.findByRole('button', { name: 'Publish to Alice Runner' })).toBeEnabled();
    expect(screen.getAllByText('Harricana 65K')).toHaveLength(1);
    expect(screen.queryByTestId('chat-plan-thread-open-draft')).not.toBeInTheDocument();
  });

  it('draws the open draft again when the only row shows an earlier save of it', async () => {
    // The coach saved into the same draft since (the day editor, carnet#1515): the
    // row's card is stale and hides its controls, so the draft as it stands is drawn.
    getSubjectPlan.mockResolvedValue(subjectPlan({ ...DRAFT, updated_at: '2026-10-16T15:30:00Z' }));
    getConversationMessages.mockResolvedValue({
      messages: [
        {
          id: 'm-draft',
          role: 'assistant',
          content: 'Draft saved.',
          created_at: '2026-10-16T14:05:01Z',
          scene_blocks: JSON.stringify([{ kind: 'workout_plan', plan: PLAN, subject: ALICE, draft: DRAFT }]),
        },
      ],
    });
    renderThread({ initial: PLAN_ID, openThread });

    await screen.findByText('Draft saved.');
    expect(await screen.findByTestId('chat-plan-thread-open-draft')).toHaveTextContent('Harricana 65K');
    expect(await screen.findByRole('button', { name: 'Publish to Alice Runner' })).toBeEnabled();
  });

  describe('"Edit day" on the plan card (carnet#1515, #1714)', () => {
    const WEEK_PLAN: WorkoutPlan = {
      ...PLAN,
      weeks: [
        {
          week_start: '2026-10-12',
          focus: 'Build',
          current: true,
          days: [{ date: '2026-10-16', sport: 'ride', workout: 'Endurance', intensity: 'Z2', rest: false }],
        },
      ],
    };
    const PLAN_ROW = {
      id: 'm-plan',
      role: 'assistant' as const,
      content: 'Here is the plan.',
      created_at: '2026-10-16T14:05:01Z',
      scene_blocks: JSON.stringify([{ kind: 'workout_plan', plan: WEEK_PLAN, subject: ALICE }]),
    };

    it("offers it on the card's days once the thread's subject-plan read answered", async () => {
      getConversationMessages.mockResolvedValue({ messages: [PLAN_ROW] });
      renderThread({ initial: PLAN_ID, openThread });

      expect(await screen.findByRole('button', { name: 'Edit day' })).toBeInTheDocument();
    });

    it('offers it nowhere when the server refuses the read — not the owner, or the athlete stopped sharing', async () => {
      getSubjectPlan.mockRejectedValue(Object.assign(new Error('Not Found'), { response: { status: 404 } }));
      getConversationMessages.mockResolvedValue({ messages: [PLAN_ROW] });
      renderThread({ initial: PLAN_ID, openThread });

      await screen.findByText('Here is the plan.');
      await waitFor(() => expect(getSubjectPlan).toHaveBeenCalledWith(PLAN_ID));
      expect(screen.getByText('Harricana 65K')).toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Edit day' })).not.toBeInTheDocument();
    });
  });

  it("says who reads the coach's empty room, and the composer writes to the group", async () => {
    renderThread({ initial: ROOM_ID, openThread });

    expect(await screen.findByTestId('chat-coach-room-empty')).toHaveTextContent(
      i18n.t('humanCoach.groupRoom.empty', { group: 'Tri — longue distance' }),
    );
    await waitFor(() => expect(composer()).toHaveAttribute('placeholder', 'Write to Tri — longue distance…'));
    // The room is called after its group: the line under it says what it is.
    expect(screen.getByTestId('host-subtitle')).toHaveTextContent('Group room');
    expect(getSubjectPlan).not.toHaveBeenCalled();
  });

  it("names the room in a member's composer too, and keeps the coach's empty line for the coach", async () => {
    getGroup.mockResolvedValue(group('coach-other'));
    renderThread({ initial: ROOM_ID, openThread });

    await waitFor(() => expect(getGroup).toHaveBeenCalledWith(GROUP_ID));
    await waitFor(() => expect(readRoom).toHaveBeenCalled());
    expect(screen.queryByTestId('chat-coach-room-empty')).not.toBeInTheDocument();
    // Everyone in the room reads what is written there, so the composer says so (carnet#1531).
    await waitFor(() =>
      expect(composer()).toHaveAttribute(
        'placeholder',
        i18n.t('humanCoach.groupRoom.composerPlaceholder', { group: 'Tri — longue distance' }),
      ),
    );
  });

  it("names the coach's pool in a member's room and offers nothing to buy", async () => {
    getGroup.mockResolvedValue(group('coach-other'));
    failingTurn(monthlyRefusal({ coach_pool: true }));
    const user = userEvent.setup();
    renderThread({ initial: ROOM_ID, openThread });

    await waitFor(() => expect(getGroup).toHaveBeenCalledWith(GROUP_ID));
    await user.type(composer(), 'How was my swim?');
    await user.click(screen.getByRole('button', { name: i18n.t('chat.sendMessageAria') }));

    const card = await screen.findByTestId('reply-limit-card');
    expect(card).toHaveAttribute('data-kind', 'pool');
    expect(card).toHaveTextContent(i18n.t('humanCoach.billing.poolReached', { date: 'Feb 1, 2027' }));
    expect(screen.queryByTestId('reply-limit-card-action')).not.toBeInTheDocument();
    expect(screen.queryByTestId('reply-limit-card-extras')).not.toBeInTheDocument();
  });

  describe('beside the athlete workspace (carnet#1816)', () => {
    const LIVE_DAY = { date: '2026-10-16', sport: 'ride', workout: 'Endurance', intensity: 'Z2', rest: false };
    const live: WorkoutPlan = {
      ...PLAN,
      weeks: [{ week_start: '2026-10-12', focus: 'Build', current: true, days: [LIVE_DAY] }],
    };
    const proposed: WorkoutPlan = {
      ...PLAN,
      weeks: [
        {
          week_start: '2026-10-12',
          focus: 'Build',
          current: true,
          days: [{ ...LIVE_DAY, workout: 'Track, pure endurance' }, { ...LIVE_DAY, date: '2026-10-17', workout: 'Easy spin' }],
        },
      ],
    };
    const PROPOSAL_ROW = {
      id: 'm-proposal',
      role: 'assistant' as const,
      content: 'It is proposed on the calendar.',
      created_at: '2026-10-16T14:05:01Z',
      scene_blocks: JSON.stringify([{ kind: 'workout_plan', plan: proposed, subject: ALICE, draft: DRAFT }]),
    };

    it('draws a plan card as one line leading to the calendar, counting nothing, and no open draft at the end', async () => {
      getSubjectPlan.mockResolvedValue({ ...subjectPlan(DRAFT), live, draft: proposed, proposed_dates: ['2026-10-16', '2026-10-17'] });
      getConversationMessages.mockResolvedValue({ messages: [PROPOSAL_ROW] });
      const onShowCalendar = vi.fn();
      const user = userEvent.setup();
      renderThread({ initial: PLAN_ID, openThread, planSurface: { kind: 'workspace', onShowCalendar } });

      const entry = await screen.findByTestId('plan-change-entry');
      await waitFor(() => expect(getSubjectPlan).toHaveBeenCalledWith(PLAN_ID));
      // The calendar marks the proposed dates; the line names no count of them.
      expect(entry).toHaveTextContent(
        new RegExp(`^${i18n.t('plan.workspace.changeEntry')}·${i18n.t('plan.workspace.showOnCalendar')}$`),
      );
      expect(screen.queryByText('Harricana 65K')).not.toBeInTheDocument();
      expect(screen.queryByTestId('chat-plan-thread-open-draft')).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Publish to Alice Runner' })).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Edit day' })).not.toBeInTheDocument();

      await user.click(screen.getByRole('button', { name: i18n.t('plan.workspace.showOnCalendar') }));
      expect(onShowCalendar).toHaveBeenCalledTimes(1);
    });

    it('reads the plan again for a card whose draft is newer than the read, so the calendar draws that turn', async () => {
      getSubjectPlan.mockResolvedValue({ ...subjectPlan(DRAFT), live, draft: proposed });
      const saved = { ...DRAFT, updated_at: new Date(Date.now() + 60_000).toISOString() };
      getConversationMessages.mockResolvedValue({
        messages: [
          { ...PROPOSAL_ROW, scene_blocks: JSON.stringify([{ kind: 'workout_plan', plan: proposed, subject: ALICE, draft: saved }]) },
        ],
      });
      renderThread({ initial: PLAN_ID, openThread, planSurface: { kind: 'workspace', onShowCalendar: vi.fn() } });

      await screen.findByTestId('plan-change-entry');
      await waitFor(() => expect(getSubjectPlan).toHaveBeenCalledTimes(2));
      expect(getSubjectPlan).toHaveBeenLastCalledWith(PLAN_ID);
    });

    it('draws no open draft for a thread whose rows never carried it', async () => {
      getSubjectPlan.mockResolvedValue({ ...subjectPlan(DRAFT), live, draft: proposed });
      getConversationMessages.mockResolvedValue({ messages: EARLIER });
      renderThread({ initial: PLAN_ID, openThread, planSurface: { kind: 'workspace', onShowCalendar: vi.fn() } });

      await screen.findByText('Hi, ready when you are.');
      await waitFor(() => expect(getSubjectPlan).toHaveBeenCalledWith(PLAN_ID));
      expect(screen.queryByTestId('chat-plan-thread-open-draft')).not.toBeInTheDocument();
    });

    it('weaves no private lane into a one-athlete room when the host draws that lane itself', async () => {
      getGroup.mockResolvedValue({ ...group('viewer-1'), solo_athlete: ALICE });
      const first = renderThread({ initial: ROOM_ID, openThread });
      // By default the room's coach gets the Everyone / Only Dravr switch.
      expect(await screen.findByTestId('composer-audience-switch')).toBeInTheDocument();
      first.unmount();

      renderThread({ initial: ROOM_ID, openThread, privateLane: false });
      await waitFor(() =>
        expect(composer()).toHaveAttribute(
          'placeholder',
          i18n.t('humanCoach.groupRoom.composerPlaceholder', { group: 'Tri — longue distance' }),
        ),
      );
      expect(screen.queryByTestId('composer-audience-switch')).not.toBeInTheDocument();
    });
  });
});

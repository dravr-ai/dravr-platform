// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests a plan card in the athlete's own Plan tab thread — one line, « Plan mis à jour · Voir sur le calendrier », never the full card
// ABOUTME: Each card that mounts reads the own plan again, the cards of one thread joining one read (carnet#1843)

import { describe, it, expect, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { ReplyBlock, WorkoutPlan } from '@pierre/shared-types';
import MessageItem from '../MessageItem';
import type { Message } from '../types';

// MessageItem reads the viewer for its private-lane tag; the own thread has none.
vi.mock('../../../hooks/useAuth', () => ({
  useAuth: () => ({ user: { id: 'user-athlete' } }),
}));

const PLAN: WorkoutPlan = {
  goal_race: null,
  phases: [],
  weeks: [
    {
      week_start: '2026-11-23',
      focus: 'Base',
      current: true,
      days: [{ date: '2026-11-27', sport: 'run', workout: 'Easy run', duration_min: 40, intensity: 'easy', rest: false }],
    },
  ],
  weeks_deferred: 0,
};

function reply(id: string): Message {
  return { id, role: 'assistant', content: 'Done: Friday is an easy run.', created_at: '2026-11-26T09:00:00Z' };
}

const BLOCKS: ReplyBlock[] = [
  { type: 'prose', text: 'Done: Friday is an easy run.' },
  { type: 'workout_plan', plan: PLAN },
];

/** The Plan tab's own read, held by an observer as the page holds it: the count of reads is what a card's re-read adds to. */
function PlanRead({ read }: { read: () => Promise<unknown> }) {
  const plan = useQuery({ queryKey: QUERY_KEYS.ownPlan.read('en'), queryFn: read });
  return <span data-testid="plan-read">{plan.status}</span>;
}

/** The page's plan read lands first, then a thread with `cards` plan cards opens beside it. */
async function renderThread(cards: number) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const read = vi.fn().mockResolvedValue({});
  const onShowCalendar = vi.fn();
  const thread = (count: number) => (
    <QueryClientProvider client={queryClient}>
      <PlanRead read={read} />
      {Array.from({ length: count }, (_, index) => (
        <MessageItem
          key={index}
          conversationId="conv-own-plan"
          message={reply(`msg-${index}`)}
          blocks={BLOCKS}
          planSurface={{ kind: 'own', onShowCalendar }}
        />
      ))}
    </QueryClientProvider>
  );
  const { rerender } = render(thread(0));
  await waitFor(() => expect(screen.getByTestId('plan-read')).toHaveTextContent('success'));
  rerender(thread(cards));
  return { read, onShowCalendar };
}

describe('OwnPlanChangeEntry', () => {
  it('draws a plan card as one line leading to the calendar, never the full card', async () => {
    const user = userEvent.setup();
    const { onShowCalendar } = await renderThread(1);

    const entry = await screen.findByTestId('own-plan-change-entry');
    expect(screen.queryByTestId('plan-change-entry')).toBeNull();
    expect(screen.queryByText('Easy run')).toBeNull();

    await user.click(screen.getByRole('button', { name: 'See it on the calendar' }));
    expect(onShowCalendar).toHaveBeenCalledTimes(1);
    expect(entry).toBeInTheDocument();
  });

  it('reads the own plan again when a card mounts', async () => {
    const { read } = await renderThread(1);

    await screen.findByTestId('own-plan-change-entry');
    await waitFor(() => expect(read).toHaveBeenCalledTimes(2));
  });

  it('reads once for the cards of a thread that mount together', async () => {
    const { read } = await renderThread(3);

    await waitFor(() => expect(screen.getAllByTestId('own-plan-change-entry')).toHaveLength(3));
    await waitFor(() => expect(read).toHaveBeenCalledTimes(2));
    // Nothing more arrives once the joined read has landed.
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(read).toHaveBeenCalledTimes(2);
  });
});

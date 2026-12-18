// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins when the reply-limit card stands: only for a monthly-replies refusal, only while its note shows in its own thread
// ABOUTME: A later send or success (the note clears), another failure, or another thread takes it down

import { describe, it, expect } from 'vitest';
import { act, renderHook } from '@testing-library/react';
import { TurnFailedError } from '@pierre/api-client';
import { MONTHLY_REPLIES_LIMIT_TYPE } from '@pierre/ui-logic';
import { useReplyLimitCard } from '../useReplyLimitCard';

const RESETS_AT = '2027-02-01T00:00:00Z';
const NOTE = 'You have used your replies.';

function refusal(extra: Record<string, unknown> = {}): TurnFailedError {
  return new TurnFailedError(
    'Monthly replies used',
    'QuotaExceeded',
    { limit_type: MONTHLY_REPLIES_LIMIT_TYPE, current: 100, limit: 100, resets_at: RESETS_AT, ...extra },
    429,
  );
}

function render(conversationId: string | null, shownError: string | null) {
  return renderHook(
    ({ id, shown }: { id: string | null; shown: string | null }) => useReplyLimitCard(id, shown),
    { initialProps: { id: conversationId, shown: shownError } },
  );
}

describe('useReplyLimitCard', () => {
  it('shows the own-allowance card while the refusal’s note is the one on screen', () => {
    const { result, rerender } = render('conv-1', null);
    act(() => result.current.report('conv-1', refusal(), NOTE));
    rerender({ id: 'conv-1', shown: NOTE });
    expect(result.current.card).toEqual({ kind: 'own', limit: 100, resetsAt: RESETS_AT });
  });

  it('reads the coach’s pool and a spent extras cap', () => {
    const { result, rerender } = render('room-1', NOTE);
    act(() => result.current.report('room-1', refusal({ coach_pool: true }), NOTE));
    expect(result.current.card?.kind).toBe('pool');

    const capped = refusal({ extra_replies: { state: 'live', cap: 20, used: 20, resets_at: RESETS_AT } });
    act(() => result.current.report('room-1', capped, NOTE));
    rerender({ id: 'room-1', shown: NOTE });
    expect(result.current.card?.kind).toBe('extrasCap');
  });

  it('clears once the note is gone: a new send, a dismiss, a turn that lands', () => {
    const { result, rerender } = render('conv-1', NOTE);
    act(() => result.current.report('conv-1', refusal(), NOTE));
    expect(result.current.card).not.toBeNull();
    rerender({ id: 'conv-1', shown: null });
    expect(result.current.card).toBeNull();
  });

  it('clears when a later failure is worded otherwise', () => {
    const { result, rerender } = render('conv-1', NOTE);
    act(() => result.current.report('conv-1', refusal(), NOTE));
    act(() => result.current.report('conv-1', new TurnFailedError('down', 'ResourceUnavailable', null, 503), 'Down.'));
    rerender({ id: 'conv-1', shown: 'Down.' });
    expect(result.current.card).toBeNull();
    // The old note coming back on its own does not revive the card.
    rerender({ id: 'conv-1', shown: NOTE });
    expect(result.current.card).toBeNull();
  });

  it('belongs to the thread the turn was posted to', () => {
    const { result, rerender } = render('conv-1', NOTE);
    act(() => result.current.report('conv-1', refusal(), NOTE));
    rerender({ id: 'conv-2', shown: NOTE });
    expect(result.current.card).toBeNull();
    rerender({ id: 'conv-1', shown: NOTE });
    expect(result.current.card?.kind).toBe('own');
  });

  it('draws nothing for any other failure', () => {
    const { result } = render('conv-1', NOTE);
    act(() => result.current.report('conv-1', new Error('network'), NOTE));
    expect(result.current.card).toBeNull();
  });
});

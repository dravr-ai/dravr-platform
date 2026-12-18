// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Holds the in-thread reply-limit card for the turn that last failed at the monthly replies
// ABOUTME: Tied to the failure note the thread shows, so the next send, a dismiss or another thread takes it down

import { useCallback, useState } from 'react';
import { replyLimitCard, type ReplyLimitCardModel } from '@pierre/ui-logic';

/** The last failed turn, when it was refused at the monthly replies. */
interface ReplyLimitFailure {
  /** The thread the turn was posted to. */
  conversationId: string;
  /** The sentence the thread shows for that failure. */
  note: string;
  model: ReplyLimitCardModel;
}

export interface ReplyLimitCardHandle {
  /** The card to draw in place of the failure note, or `null` for none. */
  card: ReplyLimitCardModel | null;
  /**
   * Record a failed turn: posted to `conversationId`, shown as `note`. Any
   * failure but one at the monthly replies clears the card.
   */
  report: (conversationId: string, error: unknown, note: string) => void;
}

/**
 * The reply-limit card ("card C" of carnet#1062) for one thread.
 *
 * The card stands in for the failure note while that note is the one on
 * screen: `shownError` is the thread's own line, so a new send (which clears
 * it), a dismiss, a later failure worded otherwise and a turn that succeeds
 * all take the card down with it. It belongs to the thread the turn was
 * posted to, so opening another thread hides it.
 */
export function useReplyLimitCard(
  conversationId: string | null,
  shownError: string | null,
): ReplyLimitCardHandle {
  const [failure, setFailure] = useState<ReplyLimitFailure | null>(null);

  const report = useCallback((postedTo: string, error: unknown, note: string) => {
    const model = replyLimitCard(error);
    setFailure(model === null ? null : { conversationId: postedTo, note, model });
  }, []);

  const card =
    failure !== null && failure.conversationId === conversationId && failure.note === shownError
      ? failure.model
      : null;
  return { card, report };
}

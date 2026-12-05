// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A reply headed with the agent that answered it, not always the thread's own (carnet#1836)
// ABOUTME: An @mention hands one turn to another agent; its row carries the title and the bubble shows it

import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import MessageList from '../MessageList';
import type { Message } from '../types';

const QUESTION: Message = {
  id: 'q',
  role: 'user',
  content: '@Maya how is my base block going?',
  created_at: '2026-11-06T14:00:00Z',
};

function renderThread(replies: Message[]) {
  render(
    <MessageList
      messages={[QUESTION, ...replies]}
      messageMetadata={new Map()}
      messageFeedback={new Map()}
      messageFeedbackComment={new Map()}
      isLoading={false}
      isStreaming={false}
      streamingContent=""
      errorMessage={null}
      oauthNotification={null}
      onDismissError={vi.fn()}
      onDismissOAuthNotification={vi.fn()}
      onCopyMessage={vi.fn()}
      onShareMessage={vi.fn()}
      onThumbsUp={vi.fn()}
      onThumbsDown={vi.fn()}
      onSubmitFeedbackReason={vi.fn()}
      assistantLabel="Coach Sam"
    />,
  );
}

const reply = (id: string, at: string, extra: Partial<Message> = {}): Message => ({
  id,
  role: 'assistant',
  content: `Reply ${id}`,
  created_at: at,
  finish_reason: 'stop',
  ...extra,
});

describe('MessageList answering agent', () => {
  it('heads a reply with the agent its row names, not the thread agent', () => {
    renderThread([reply('r1', '2026-11-06T14:00:05Z', { answered_by: 'agent-maya', answered_by_title: 'Coach Maya' })]);

    expect(screen.getByText('Coach Maya')).toBeInTheDocument();
    expect(screen.queryByText('Coach Sam')).toBeNull();
  });

  it('falls back to the thread agent on a row that does not say', () => {
    renderThread([reply('r1', '2026-11-06T14:00:05Z')]);

    expect(screen.getByText('Coach Sam')).toBeInTheDocument();
  });

  it('gives each of two consecutive replies by different agents its own author line', () => {
    renderThread([
      reply('r1', '2026-11-06T14:00:05Z', { answered_by: 'agent-maya', answered_by_title: 'Coach Maya' }),
      reply('r2', '2026-11-06T14:00:10Z', { answered_by: 'agent-sam', answered_by_title: 'Coach Sam' }),
    ]);

    expect(screen.getByText('Coach Maya')).toBeInTheDocument();
    expect(screen.getByText('Coach Sam')).toBeInTheDocument();
  });
});

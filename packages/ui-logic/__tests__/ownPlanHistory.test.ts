// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the own Plan tab's Historique — each change worded « when · who · what », the athlete as « Toi », the kinds only an own plan records
// ABOUTME: Events are shaped as GET /api/me/plan/history answers them; words go through a translator that names its key

import { describe, expect, it } from 'vitest';
import type { Translate } from '@pierre/chat-utils';
import type { OwnPlanChangeEvent } from '@pierre/shared-types';
import { ownPlanHistoryLine } from '../src/ownPlanHistory';

/** A translator that says which key and values it was asked for, so the words are pinned apart from the catalogue's copy. */
const t: Translate = (key, params) => (params === undefined ? key : `${key}${JSON.stringify(params)}`);

const NOW = new Date('2026-11-26T15:00:00');

function event(overrides: Partial<OwnPlanChangeEvent> = {}): OwnPlanChangeEvent {
  return { kind: 'day_edit', source: 'athlete', dates: ['2026-11-27'], created_at: '2026-11-20T09:30:00Z', ...overrides };
}

const words = { t, language: 'en', agentName: 'Dravr', now: NOW };

describe('ownPlanHistoryLine — one change of the athlete\'s own plan', () => {
  it('words each kind only an own plan records in the own plan\'s words', () => {
    const what = (kind: OwnPlanChangeEvent['kind']) => ownPlanHistoryLine(event({ kind, dates: [] }), words).what;
    expect(what('day_move')).toBe('plan.self.history.dayMove');
    expect(what('proposal_accept')).toBe('plan.self.history.proposalAccept');
    expect(what('agent_save')).toBe('plan.self.history.agentSave');
    expect(what('send')).toBe('plan.self.history.send');
  });

  it('says an unasked change of the agent\'s is a proposal, and the athlete\'s call « C\'est mon choix »', () => {
    expect(ownPlanHistoryLine(event({ kind: 'agent_draft', source: 'agent', dates: [] }), words).what).toBe(
      'plan.self.history.agentProposal',
    );
    expect(ownPlanHistoryLine(event({ kind: 'coach_call', dates: [] }), words).what).toBe('plan.self.check.keep');
    expect(ownPlanHistoryLine(event({ kind: 'day_add', dates: [] }), words).what).toBe('plan.workspace.history.dayAdd');
  });

  it('names the athlete « Toi » and the agent by the name it goes by', () => {
    expect(ownPlanHistoryLine(event({ source: 'athlete' }), words).who).toBe('chat.senderYou');
    expect(ownPlanHistoryLine(event({ source: 'agent' }), { ...words, agentName: 'Coach Léa' }).who).toBe('Coach Léa');
  });

  it('dates an older change and times one of the reader\'s today', () => {
    expect(ownPlanHistoryLine(event(), words).when).toBe('Nov 20');
    const today = ownPlanHistoryLine(event({ created_at: new Date('2026-11-26T08:05:00').toISOString() }), words);
    expect(today.when).toBe('08:05');
  });

  it('names a move\'s two dates, and counts what a long change touched past the first three', () => {
    expect(ownPlanHistoryLine(event({ kind: 'day_move', dates: ['2026-11-27', '2026-11-29'] }), words).what).toBe(
      'plan.self.history.dayMove · Fri, Nov 27 and Sun, Nov 29',
    );
    const send = ownPlanHistoryLine(
      event({ kind: 'send', dates: ['2026-11-30', '2026-12-01', '2026-12-02', '2026-12-03', '2026-12-04'] }),
      words,
    );
    expect(send.what).toBe(
      'plan.self.history.send · Mon, Nov 30, Tue, Dec 1, Wed, Dec 2, and plan.workspace.history.moreDatesN{"count":2}',
    );
  });
});

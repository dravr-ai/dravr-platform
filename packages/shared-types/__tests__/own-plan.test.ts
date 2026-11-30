// ABOUTME: Unit tests for the athlete's own plan wire parsers — the read, the pending send, the send review and report, the history
// ABOUTME: Feeds each parser the bodies routes/chat/own_plan*.rs serialise, then the malformed ones it must refuse rather than half-render

import { describe, it, expect } from 'vitest';
import {
  parseOwnPlanHistory,
  parseOwnPlanResponse,
  parseSendResponse,
  parseSendReviewResponse,
} from '../src/own-plan';
import { parseSubjectPlanHistory } from '../src/coach-plan';

/** The smallest plan card the shared check accepts: a season the athlete started with no race. */
const plan = { goal_race: null, phases: [], weeks: [], weeks_deferred: 0 };

/** A session as the push writes it, steps and all; `repeat` is always on the wire. */
const tempo = {
  external_id: 'dravr:plan:athlete-1:2026-12-02:0',
  kind: 'workout',
  date: '2026-12-02',
  sport: 'run',
  name: 'Tempo 3 × 10',
  duration_seconds: 3600,
  notes: 'Steady, not hard.',
  steps: [{ label: 'Tempo', duration_seconds: 600, target_zone: 'Z3', repeat: 3 }],
};

/** A pending send with one create, and one withdrawal of an entry whose sport has no key. */
const pendingSend = {
  send_available: true,
  reason: null,
  destination: 'intervals_icu',
  entries: [
    {
      date: '2026-12-02',
      kind: 'session',
      change: 'create',
      before: null,
      after: tempo,
      destination: 'intervals_icu',
    },
    {
      date: '2026-11-30',
      kind: 'week_note',
      change: 'withdraw',
      before: {
        external_id: 'dravr:plan:athlete-1:2026-11-30:week',
        kind: 'week_note',
        date: '2026-11-30',
        sport: { other: 'gravel' },
        name: 'Base week',
        notes: '',
        steps: [],
      },
      after: null,
      destination: 'intervals_icu',
    },
  ],
};

/** The own-plan read as the server serialises it: a moved session is one proposal over both dates. */
const ownPlan = {
  today: '2026-11-28',
  live: plan,
  draft: plan,
  proposed_dates: ['2026-11-30', '2026-12-02', '2026-12-05'],
  proposals: [['2026-11-30', '2026-12-02'], ['2026-12-05']],
  pending_send: pendingSend,
};

describe('parseOwnPlanResponse', () => {
  it('reads the live plan, the overlay, the proposals and the pending send as they came', () => {
    const parsed = parseOwnPlanResponse(ownPlan);
    expect(parsed).toEqual(ownPlan);
    expect(parsed?.proposals[0]).toEqual(['2026-11-30', '2026-12-02']);
    expect(parsed?.pending_send.entries[1].before?.sport).toEqual({ other: 'gravel' });
    expect(parsed?.pending_send.entries[1].before).not.toHaveProperty('duration_seconds');
  });

  it('reads whose call a day is: the athlete\'s own, or their coach\'s', () => {
    const day = (date: string, call: Record<string, boolean>) => ({
      date,
      sport: 'run',
      workout: 'Easy 45',
      intensity: 'Z2',
      rest: false,
      position: 0,
      ...call,
    });
    const week = {
      week_start: '2026-11-30',
      focus: 'build',
      current: true,
      days: [day('2026-12-02', { athlete_call: true }), day('2026-12-03', { coach_call: true })],
    };
    const parsed = parseOwnPlanResponse({ ...ownPlan, live: { ...plan, weeks: [week] } });
    const [own, coachs] = parsed?.live?.weeks[0].days ?? [];
    expect(own).toMatchObject({ athlete_call: true });
    expect(own).not.toHaveProperty('coach_call');
    expect(coachs).toMatchObject({ coach_call: true });
    expect(coachs).not.toHaveProperty('athlete_call');
  });

  it('reads an athlete with no plan, and a send blocked until a calendar is chosen', () => {
    const blocked = {
      send_available: false,
      reason: 'choose_calendar',
      destination: null,
      calendars: ['intervals_icu', 'wahoo'],
      entries: [],
    };
    const parsed = parseOwnPlanResponse({
      ...ownPlan,
      live: null,
      draft: null,
      proposed_dates: [],
      proposals: [],
      pending_send: blocked,
    });
    expect(parsed?.live).toBeNull();
    expect(parsed?.pending_send).toEqual(blocked);
  });

  it('keeps calendars absent when the server leaves the empty list out', () => {
    expect(parseOwnPlanResponse(ownPlan)?.pending_send).not.toHaveProperty('calendars');
  });

  it('refuses a body whose dates, proposals or plans break the contract', () => {
    expect(parseOwnPlanResponse({ ...ownPlan, today: '28/11/2026' })).toBeNull();
    expect(parseOwnPlanResponse({ ...ownPlan, proposed_dates: ['tomorrow'] })).toBeNull();
    expect(parseOwnPlanResponse({ ...ownPlan, proposals: [[]] })).toBeNull();
    expect(parseOwnPlanResponse({ ...ownPlan, proposals: ['2026-12-05'] })).toBeNull();
    expect(parseOwnPlanResponse({ ...ownPlan, live: { weeks: [] } })).toBeNull();
    expect(parseOwnPlanResponse({ ...ownPlan, pending_send: undefined })).toBeNull();
    expect(parseOwnPlanResponse(null)).toBeNull();
  });

  it('refuses a pending send that names a reason, change, kind or entry the contract does not', () => {
    const withSend = (send: unknown) => parseOwnPlanResponse({ ...ownPlan, pending_send: send });
    expect(withSend({ ...pendingSend, reason: 'no_calendar' })).toBeNull();
    expect(withSend({ ...pendingSend, destination: 7 })).toBeNull();
    expect(withSend({ ...pendingSend, calendars: [7] })).toBeNull();
    const [create] = pendingSend.entries;
    expect(withSend({ ...pendingSend, entries: [{ ...create, change: 'unchanged' }] })).toBeNull();
    expect(withSend({ ...pendingSend, entries: [{ ...create, kind: 'workout' }] })).toBeNull();
    expect(withSend({ ...pendingSend, entries: [{ ...create, after: { ...tempo, steps: [{ label: 'x' }] } }] })).toBeNull();
    expect(withSend({ ...pendingSend, entries: [{ ...create, after: { ...tempo, kind: 'session' } }] })).toBeNull();
    expect(withSend({ ...pendingSend, entries: [{ ...create, after: { ...tempo, duration_seconds: -60 } }] })).toBeNull();
    expect(withSend({ ...pendingSend, entries: [{ ...create, edited_on_provider: 'yes' }] })).toBeNull();
  });
});

describe('parseSendReviewResponse', () => {
  const reviewed = {
    ...pendingSend,
    entries: [
      { ...pendingSend.entries[0], change: 'update', before: tempo, edited_on_provider: true },
      { ...pendingSend.entries[1], edited_on_provider: false },
    ],
  };

  it('reads each entry with whether the athlete edited it on the provider, and the count without those', () => {
    const body = { pending_send: reviewed, edited_on_provider: ['2026-12-02'], count: 1 };
    const parsed = parseSendReviewResponse(body);
    expect(parsed).toEqual(body);
    expect(parsed?.pending_send.entries.map((entry) => entry.edited_on_provider)).toEqual([true, false]);
  });

  it('refuses a count that is no count, or an edited date that is no date', () => {
    expect(parseSendReviewResponse({ pending_send: reviewed, edited_on_provider: [], count: -1 })).toBeNull();
    expect(parseSendReviewResponse({ pending_send: reviewed, edited_on_provider: [], count: 1.5 })).toBeNull();
    expect(parseSendReviewResponse({ pending_send: reviewed, edited_on_provider: ['soon'], count: 0 })).toBeNull();
    expect(parseSendReviewResponse({ edited_on_provider: [], count: 0 })).toBeNull();
  });
});

describe('parseSendResponse', () => {
  const sent = {
    report: { created: 3, updated: 1, removed: 0 },
    skipped: [{ date: '2026-12-02', reason: 'edited_on_provider' }],
    failed: [{ date: '2026-12-05', reason: 'provider_unreachable' }],
    pending_send: { send_available: true, reason: null, destination: 'intervals_icu', entries: [] },
  };

  it('reads what the send did, what it left alone and failed, and what is pending after it', () => {
    expect(parseSendResponse(sent)).toEqual(sent);
  });

  it('refuses a skip or failure reason the contract does not name, and a count that is no count', () => {
    expect(parseSendResponse({ ...sent, skipped: [{ date: '2026-12-02', reason: 'busy' }] })).toBeNull();
    expect(parseSendResponse({ ...sent, failed: [{ date: '2026-12-05', reason: 'timeout' }] })).toBeNull();
    expect(parseSendResponse({ ...sent, failed: [{ date: 'Friday', reason: 'internal' }] })).toBeNull();
    expect(parseSendResponse({ ...sent, report: { created: 3, updated: 1 } })).toBeNull();
    expect(parseSendResponse({ ...sent, pending_send: null })).toBeNull();
  });
});

describe('parseOwnPlanHistory', () => {
  const history = {
    events: [
      { kind: 'send', source: 'athlete', dates: ['2026-12-02'], created_at: '2026-11-28T14:05:00.482913Z' },
      { kind: 'day_move', source: 'athlete', dates: ['2026-11-30', '2026-12-02'], created_at: '2026-11-28T13:00:00Z' },
      { kind: 'agent_draft', source: 'agent', dates: ['2026-12-05'], created_at: '2026-11-28T12:00:00Z' },
      { kind: 'date_revert', source: 'athlete', dates: ['2026-12-06'], created_at: '2026-11-28T11:00:00Z' },
    ],
  };

  it('reads the kinds only an own plan records beside the coach history\'s, by the athlete or their agent', () => {
    expect(parseOwnPlanHistory(history)).toEqual(history);
  });

  it('refuses a source or kind the own history never carries', () => {
    const [send] = history.events;
    expect(parseOwnPlanHistory({ events: [{ ...send, source: 'coach' }] })).toBeNull();
    expect(parseOwnPlanHistory({ events: [{ ...send, kind: 'day_moved' }] })).toBeNull();
    expect(parseOwnPlanHistory({ events: [{ ...send, created_at: 'now' }] })).toBeNull();
  });

  it('leaves the coach history refusing the kinds only an own plan records', () => {
    const [, move] = history.events;
    expect(parseSubjectPlanHistory({ events: [{ ...move, source: 'coach' }] })).toBeNull();
  });
});

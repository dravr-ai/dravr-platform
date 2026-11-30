// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for « Envoyer » on the own Plan tab — the status, N as unique dates, « Remplacer » in the review, the rows, the refusals
// ABOUTME: Pending sends and refusals are shaped as routes/chat/own_plan_send.rs answers them; words go through a translator that names its key

import { describe, expect, it } from 'vitest';
import type { Translate } from '@pierre/chat-utils';
import type { PendingSend, PendingSendEntry, PlannedCalendarEntry, SendReviewResponse } from '@pierre/shared-types';
import {
  destinationName,
  ownSendState,
  pendingSendCount,
  replaceEdited,
  reviewRows,
  reviewSendCount,
  sendRefusal,
  sendStatusWords,
  sentChanges,
  toggleReplace,
} from '../src/ownPlanSend';

/** A translator that says which key and values it was asked for, so the words are pinned apart from the catalogue's copy. */
const t: Translate = (key, params) => (params === undefined ? key : `${key}${JSON.stringify(params)}`);

function planned(date: string, name: string): PlannedCalendarEntry {
  return { external_id: `dravr:${date}:${name}`, kind: 'workout', date, sport: 'run', name, notes: '', steps: [] };
}

function entry(date: string, overrides: Partial<PendingSendEntry> = {}): PendingSendEntry {
  return {
    date,
    kind: 'session',
    change: 'create',
    before: null,
    after: planned(date, 'Tempo'),
    destination: 'intervals_icu',
    ...overrides,
  };
}

function pending(entries: PendingSendEntry[], overrides: Partial<PendingSend> = {}): PendingSend {
  return { send_available: true, reason: null, destination: 'intervals_icu', entries, ...overrides };
}

/** A refusal shaped as the shared axios instance rejects it. */
function refusal(status: number, details?: Record<string, unknown>) {
  return Object.assign(new Error(`Request failed with status code ${status}`), {
    response: { status, data: { error: 'refused', ...(details ? { details } : {}) } },
  });
}

describe('pendingSendCount and ownSendState — the header', () => {
  it('counts the dates the send changes: two sessions on a date and a week note beside them are one', () => {
    const entries = [
      entry('2026-11-30'),
      entry('2026-11-30', { after: planned('2026-11-30', 'Swim') }),
      entry('2026-11-30', { kind: 'week_note', change: 'update' }),
      entry('2026-12-02', { change: 'withdraw', before: planned('2026-12-02', 'Long'), after: null }),
    ];
    expect(pendingSendCount(pending(entries))).toBe(2);
    expect(ownSendState(pending(entries))).toEqual({ kind: 'waiting', destination: 'Intervals.icu', count: 2 });
  });

  it('is up to date with nothing pending, and blocked for each reason the server gives', () => {
    expect(ownSendState(pending([]))).toEqual({ kind: 'upToDate', destination: 'Intervals.icu' });
    expect(ownSendState(pending([], { send_available: false, reason: 'no_provider', destination: null }))).toEqual({
      kind: 'noProvider',
    });
    expect(
      ownSendState(
        pending([], { send_available: false, reason: 'choose_calendar', destination: null, calendars: ['intervals_icu', 'garmin'] }),
      ),
    ).toEqual({ kind: 'chooseCalendar', calendars: ['intervals_icu', 'garmin'] });
    expect(ownSendState(pending([entry('2026-11-30')], { send_available: false, reason: 'coach_managed' }))).toEqual({
      kind: 'coachManaged',
    });
  });

  it('words the status beside the dot, and leaves a blocked state its own line', () => {
    expect(sendStatusWords({ kind: 'waiting', destination: 'Intervals.icu', count: 1 }, t, 'en')).toEqual({
      word: 'plan.self.send.waitingOne{"destination":"Intervals.icu","count":1}',
      label: 'plan.self.send.waitingOne{"destination":"Intervals.icu","count":1}',
    });
    expect(sendStatusWords({ kind: 'waiting', destination: 'Intervals.icu', count: 3 }, t, 'fr')?.word).toBe(
      'plan.self.send.waitingN{"destination":"Intervals.icu","count":3}',
    );
    expect(sendStatusWords({ kind: 'upToDate', destination: 'Intervals.icu' }, t, 'en')).toEqual({
      word: 'plan.self.send.upToDate',
      label: 'plan.self.send.upToDateLong{"destination":"Intervals.icu"}',
    });
    expect(sendStatusWords({ kind: 'noProvider' }, t, 'en')).toBeNull();
  });

  it('names a calendar backend by its brand, a sciotte backend by the service it reaches', () => {
    expect(destinationName('intervals_icu')).toBe('Intervals.icu');
    expect(destinationName('sciotte_garmin')).toBe('Garmin');
    expect(destinationName('somecal')).toBe('Somecal');
  });
});

describe('the send review — N, « Remplacer », the rows', () => {
  const review: SendReviewResponse = {
    pending_send: pending([
      entry('2026-12-02', { change: 'update', edited_on_provider: true }),
      entry('2026-11-30', { edited_on_provider: false }),
      entry('2026-11-30', { after: planned('2026-11-30', 'Swim'), edited_on_provider: false }),
      entry('2026-12-04', { change: 'withdraw', after: null, edited_on_provider: true }),
    ]),
    edited_on_provider: ['2026-12-02', '2026-12-04'],
    count: 1,
  };

  it('counts unique dates, an edited one only once it is replaced', () => {
    expect(reviewSendCount(review, new Set())).toBe(review.count);
    expect(reviewSendCount(review, new Set(['2026-12-02']))).toBe(2);
    expect(reviewSendCount(review, new Set(['2026-12-02', '2026-12-04']))).toBe(3);
  });

  it('toggles a date in and out of the replace set without touching the one it was given', () => {
    const none = new Set<string>();
    const one = toggleReplace(none, '2026-12-02');
    expect([...one]).toEqual(['2026-12-02']);
    expect(none.size).toBe(0);
    expect([...toggleReplace(one, '2026-12-02')]).toEqual([]);
  });

  it('names only the edited dates the athlete chose to replace, in the review\'s order', () => {
    expect(replaceEdited(review, new Set(['2026-12-04', '2026-11-30', '2026-12-02']))).toEqual(['2026-12-02', '2026-12-04']);
    expect(replaceEdited(review, new Set())).toEqual([]);
  });

  it('lists one row per date, ascending, each with its entries and whether it was edited on the provider', () => {
    const rows = reviewRows(review);
    expect(rows.map((row) => [row.date, row.entries.length, row.editedOnProvider])).toEqual([
      ['2026-11-30', 2, false],
      ['2026-12-02', 1, true],
      ['2026-12-04', 1, true],
    ]);
    expect(rows[0].entries.map((one) => one.after?.name)).toEqual(['Tempo', 'Swim']);
  });

  it('counts the changes the calendar received from a send', () => {
    expect(sentChanges({ report: { created: 2, updated: 1, removed: 1 } })).toBe(4);
  });
});

describe('sendRefusal — a refused review or send', () => {
  it('reads choose_calendar with the calendars to choose among', () => {
    expect(sendRefusal(refusal(409, { reason: 'choose_calendar', calendars: ['intervals_icu', 'sciotte_garmin'] }))).toEqual({
      kind: 'chooseCalendar',
      calendars: ['intervals_icu', 'sciotte_garmin'],
    });
    expect(sendRefusal(refusal(409, { reason: 'choose_calendar' }))).toEqual({ kind: 'chooseCalendar', calendars: [] });
  });

  it('reads each gate the server names, and any other 403 as the calendar\'s own refusal', () => {
    expect(sendRefusal(refusal(422, { reason: 'no_calendar' }))).toEqual({ kind: 'noCalendar' });
    expect(sendRefusal(refusal(403, { reason: 'coach_managed' }))).toEqual({ kind: 'coachManaged' });
    expect(sendRefusal(refusal(403, { reason: 'tenant_disabled' }))).toEqual({ kind: 'tenantDisabled' });
    expect(sendRefusal(refusal(404, { reason: 'no_plan' }))).toEqual({ kind: 'noPlan' });
    expect(sendRefusal(refusal(403, { reason: 'provider_write_disabled' }))).toEqual({ kind: 'refused' });
    expect(sendRefusal(refusal(403))).toEqual({ kind: 'refused' });
  });

  it('reads a failure that names no gate as one a retry may get past', () => {
    expect(sendRefusal(refusal(502))).toEqual({ kind: 'failed' });
    expect(sendRefusal(new Error('Network Error'))).toEqual({ kind: 'failed' });
    expect(sendRefusal(undefined)).toEqual({ kind: 'failed' });
  });
});

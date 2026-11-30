// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the athlete's own plan domain (carnet#1841) — each route's method, path, body and locale, and the answer it parses or refuses
// ABOUTME: Runs the real domain over a stub axios, so the web Plan tab and any later client share what is pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import { createOwnPlanApi } from '../src/domains/ownPlan';

const EXPECT = { sport: 'run', workout: 'Tempo 3 × 10' };

const BUILD = { family: 'vo2max_short', preset: '30_15', sport: 'run' as const, params: { sets: 3 } };

/** The own plan every write answers with: no plan yet, nothing to send. */
const PLAN = {
  today: '2026-11-28',
  live: null,
  draft: null,
  proposed_dates: ['2026-11-30', '2026-12-02'],
  proposals: [['2026-11-30', '2026-12-02']],
  pending_send: { send_available: false, reason: 'no_provider', destination: null, entries: [] },
};

/** The domain over stub `get`, `post` and `put`, each answering `data`. */
function stubOwnPlan(data: unknown) {
  const get = vi.fn().mockResolvedValue({ data });
  const post = vi.fn().mockResolvedValue({ data });
  const put = vi.fn().mockResolvedValue({ data });
  const api = createOwnPlanApi({ get, post, put } as unknown as AxiosInstance);
  return { get, post, put, api };
}

describe('getOwnPlan', () => {
  it('reads the plan in the locale it was given, and in none it was not', async () => {
    const { get, api } = stubOwnPlan(PLAN);
    const plan = await api.getOwnPlan('fr');
    expect(get).toHaveBeenCalledWith('/api/me/plan', { params: { locale: 'fr' } });
    expect(plan.proposals).toEqual([['2026-11-30', '2026-12-02']]);
    expect(plan.pending_send.reason).toBe('no_provider');

    await api.getOwnPlan();
    expect(get).toHaveBeenLastCalledWith('/api/me/plan', { params: undefined });
  });

  it('refuses an answer that is not the own plan', async () => {
    const { api } = stubOwnPlan({ ...PLAN, proposals: [[]] });
    await expect(api.getOwnPlan()).rejects.toThrow('/api/me/plan answered with a body that does not match its contract');
  });
});

describe('getOwnFamilies', () => {
  it('reads the catalogue « Idées » offers, in the locale it was given', async () => {
    const { get, api } = stubOwnPlan({ families: [] });
    const catalogue = await api.getOwnFamilies('de');
    expect(get).toHaveBeenCalledWith('/api/me/plan/families', { params: { locale: 'de' } });
    expect(catalogue.families).toEqual([]);
  });

  it('refuses an answer that is not the catalogue', async () => {
    const { api } = stubOwnPlan({ families: 'none' });
    await expect(api.getOwnFamilies()).rejects.toThrow('does not match its contract');
  });
});

describe('previewOwnSession', () => {
  const preview = {
    family: 'vo2max_short',
    preset: '30_15',
    sport: 'run',
    duration_min: 42,
    steps: [{ label: 'Work', duration_seconds: 30, target_zone: 'Z5', repeat: 13 }],
    findings: [],
  };

  it('posts the build and its date, and reads the session it makes', async () => {
    const { post, api } = stubOwnPlan(preview);
    const request = { ...BUILD, date: '2026-12-02' };
    const measured = await api.previewOwnSession(request, 'fr');
    expect(post).toHaveBeenCalledWith('/api/me/plan/session-preview', request, { params: { locale: 'fr' } });
    expect(measured.duration_min).toBe(42);
  });

  it('refuses an answer that is not a preview', async () => {
    const { api } = stubOwnPlan({ family: 'vo2max_short' });
    await expect(api.previewOwnSession({ ...BUILD, date: '2026-12-02' })).rejects.toThrow('does not match its contract');
  });
});

describe('getOwnPlanHistory', () => {
  const history = {
    events: [
      { kind: 'proposal_accept', source: 'athlete', dates: ['2026-11-30'], created_at: '2026-11-28T14:05:00Z' },
      { kind: 'agent_save', source: 'agent', dates: ['2026-12-02'], created_at: '2026-11-28T13:00:00Z' },
    ],
  };

  it('reads the newest page with no query, and the page before a change with one', async () => {
    const { get, api } = stubOwnPlan(history);
    const newest = await api.getOwnPlanHistory();
    expect(get).toHaveBeenCalledWith('/api/me/plan/history', { params: undefined });
    expect(newest.events.map((event) => event.kind)).toEqual(['proposal_accept', 'agent_save']);

    await api.getOwnPlanHistory({ before: '2026-11-28T13:00:00Z', limit: 20 });
    expect(get).toHaveBeenLastCalledWith('/api/me/plan/history', {
      params: { before: '2026-11-28T13:00:00Z', limit: 20 },
    });
  });

  it('refuses a history the own plan never writes', async () => {
    const { api } = stubOwnPlan({ events: [{ ...history.events[0], source: 'coach' }] });
    await expect(api.getOwnPlanHistory()).rejects.toThrow('does not match its contract');
  });
});

describe('the day writes', () => {
  it('adds a session after the date\'s entries, posting the build or the hand-written day as given', async () => {
    const { post, api } = stubOwnPlan(PLAN);
    const plan = await api.addOwnSession('2026-11-30', { build: BUILD }, 'fr');
    expect(post).toHaveBeenCalledWith('/api/me/plan/days/2026-11-30/sessions', { build: BUILD }, {
      params: { locale: 'fr' },
    });
    expect(plan.today).toBe('2026-11-28');

    await api.addOwnSession('2026-11-30', { day: { rest: true } });
    expect(post).toHaveBeenLastCalledWith('/api/me/plan/days/2026-11-30/sessions', { day: { rest: true } }, {
      params: undefined,
    });
  });

  it('adds where the athlete added it from beside the session, and nothing when no origin is named', async () => {
    const { post, api } = stubOwnPlan(PLAN);
    await api.addOwnSession('2026-11-30', { build: BUILD }, 'fr', 'idea_dropped');
    expect(post).toHaveBeenCalledWith(
      '/api/me/plan/days/2026-11-30/sessions',
      { build: BUILD, origin: 'idea_dropped' },
      { params: { locale: 'fr' } },
    );

    await api.addOwnSession('2026-11-30', { day: { rest: true } }, undefined, 'day_sheet');
    expect(post).toHaveBeenLastCalledWith(
      '/api/me/plan/days/2026-11-30/sessions',
      { day: { rest: true }, origin: 'day_sheet' },
      { params: undefined },
    );

    await api.addOwnSession('2026-11-30', { build: BUILD }, 'fr');
    expect(post.mock.calls[2][1]).not.toHaveProperty('origin');
  });

  it('puts a family build over the session at its position, with the session the card showed', async () => {
    const { put, api } = stubOwnPlan(PLAN);
    await api.saveOwnDay('2026-11-30', 1, BUILD, EXPECT, 'fr');
    expect(put).toHaveBeenCalledWith('/api/me/plan/days/2026-11-30/1', { build: BUILD, expect: EXPECT }, {
      params: { locale: 'fr' },
    });
  });

  it('puts a hand-written session over the session at its position', async () => {
    const { put, api } = stubOwnPlan(PLAN);
    const day = { rest: false as const, sport: 'run', workout: 'Easy 40', intensity: 'easy', steps: [] };
    await api.saveOwnHandDay('2026-11-30', 0, day, EXPECT);
    expect(put).toHaveBeenCalledWith('/api/me/plan/days/2026-11-30/0/session', { day, expect: EXPECT }, {
      params: undefined,
    });
  });

  it('posts the session the card showed to restore or remove it', async () => {
    const { post, api } = stubOwnPlan(PLAN);
    await api.restoreOwnDay('2026-11-30', 0, EXPECT, 'es');
    expect(post).toHaveBeenCalledWith('/api/me/plan/days/2026-11-30/0/restore', { expect: EXPECT }, {
      params: { locale: 'es' },
    });
    await api.removeOwnDay('2026-11-30', 2, EXPECT);
    expect(post).toHaveBeenLastCalledWith('/api/me/plan/days/2026-11-30/2/remove', { expect: EXPECT }, {
      params: undefined,
    });
  });

  it('puts the athlete\'s call on or off the session at its position, with the session the card showed', async () => {
    const { put, api } = stubOwnPlan(PLAN);
    const plan = await api.setOwnCall('2026-11-30', 1, true, EXPECT, 'fr');
    expect(put).toHaveBeenCalledWith('/api/me/plan/days/2026-11-30/1/call', { on: true, expect: EXPECT }, {
      params: { locale: 'fr' },
    });
    expect(plan.proposed_dates).toEqual(['2026-11-30', '2026-12-02']);

    await api.setOwnCall('2026-11-30', 0, false, EXPECT);
    expect(put).toHaveBeenLastCalledWith('/api/me/plan/days/2026-11-30/0/call', { on: false, expect: EXPECT }, {
      params: undefined,
    });
  });

  it('refuses a call answered with anything but the own plan', async () => {
    const { api } = stubOwnPlan({ ok: true });
    await expect(api.setOwnCall('2026-11-30', 0, true, EXPECT)).rejects.toThrow(
      '/api/me/plan/days/2026-11-30/0/call answered with a body that does not match its contract',
    );
  });

  it('posts the session the card showed and the date it moves to', async () => {
    const { post, api } = stubOwnPlan(PLAN);
    await api.moveOwnSession('2026-11-30', 1, EXPECT, '2026-12-02', 'fr');
    expect(post).toHaveBeenCalledWith(
      '/api/me/plan/days/2026-11-30/1/move',
      { expect: EXPECT, to_date: '2026-12-02' },
      { params: { locale: 'fr' } },
    );
  });

  it('posts where the athlete moved it from beside the move, and nothing when no origin is named', async () => {
    const { post, api } = stubOwnPlan(PLAN);
    await api.moveOwnSession('2026-11-30', 1, EXPECT, '2026-12-02', 'fr', 'drag');
    expect(post).toHaveBeenCalledWith(
      '/api/me/plan/days/2026-11-30/1/move',
      { expect: EXPECT, to_date: '2026-12-02', origin: 'drag' },
      { params: { locale: 'fr' } },
    );
    await api.moveOwnSession('2026-12-02', 0, EXPECT, '2026-11-30', undefined, 'undo');
    expect(post.mock.calls[1][1]).toEqual({ expect: EXPECT, to_date: '2026-11-30', origin: 'undo' });
    await api.moveOwnSession('2026-11-30', 1, EXPECT, '2026-12-02');
    expect(post.mock.calls[2][1]).not.toHaveProperty('origin');
  });

  it('encodes the date as one path segment, so no date reaches another route', async () => {
    const { post, put, api } = stubOwnPlan(PLAN);
    await api.saveOwnDay('2026-11-30/../../training-plan', 0, BUILD, EXPECT);
    expect(put.mock.calls[0][0]).toBe('/api/me/plan/days/2026-11-30%2F..%2F..%2Ftraining-plan/0');
    await api.addOwnSession('2026 11 30', { build: BUILD });
    expect(post.mock.calls[0][0]).toBe('/api/me/plan/days/2026%2011%2030/sessions');
    await api.acceptOwnProposal('2026-11-30?x=1');
    expect(post.mock.calls[1][0]).toBe('/api/me/plan/proposals/dates/2026-11-30%3Fx%3D1/accept');
  });

  it('refuses a write answered with anything but the own plan', async () => {
    const { api } = stubOwnPlan({ ok: true });
    await expect(api.removeOwnDay('2026-11-30', 1, EXPECT)).rejects.toThrow(
      '/api/me/plan/days/2026-11-30/1/remove answered with a body that does not match its contract',
    );
  });
});

describe('the answers to proposals', () => {
  it('posts no body to accept or refuse the proposal on a date, in the locale it was given', async () => {
    const { post, api } = stubOwnPlan(PLAN);
    const accepted = await api.acceptOwnProposal('2026-11-30', 'fr');
    expect(post).toHaveBeenCalledWith('/api/me/plan/proposals/dates/2026-11-30/accept', undefined, {
      params: { locale: 'fr' },
    });
    expect(accepted.proposed_dates).toEqual(['2026-11-30', '2026-12-02']);

    await api.refuseOwnProposal('2026-12-02');
    expect(post).toHaveBeenLastCalledWith('/api/me/plan/proposals/dates/2026-12-02/refuse', undefined, {
      params: undefined,
    });
  });
});

describe('« Envoyer »', () => {
  const pending = { send_available: true, reason: null, destination: 'intervals_icu', entries: [] };

  it('posts nothing to review the send, and reads the count without the entries edited on the provider', async () => {
    const { post, api } = stubOwnPlan({ pending_send: pending, edited_on_provider: ['2026-12-02'], count: 2 });
    const review = await api.reviewOwnSend();
    expect(post).toHaveBeenCalledWith('/api/me/plan/send/review');
    expect(review.count).toBe(2);
    expect(review.edited_on_provider).toEqual(['2026-12-02']);
  });

  it('always posts a body to send, naming the edited dates to replace when given', async () => {
    const sent = {
      report: { created: 2, updated: 0, removed: 1 },
      skipped: [],
      failed: [{ date: '2026-12-05', reason: 'provider_refused' }],
      pending_send: pending,
    };
    const { post, api } = stubOwnPlan(sent);
    const report = await api.sendOwnPlan();
    expect(post).toHaveBeenCalledWith('/api/me/plan/send', {});
    expect(report.report.created).toBe(2);
    expect(report.failed[0].reason).toBe('provider_refused');

    await api.sendOwnPlan({ replace_edited: ['2026-12-02'] });
    expect(post).toHaveBeenLastCalledWith('/api/me/plan/send', { replace_edited: ['2026-12-02'] });
  });

  it('refuses a review or a send answered with anything but its own shape', async () => {
    const { api } = stubOwnPlan(PLAN);
    await expect(api.reviewOwnSend()).rejects.toThrow('/api/me/plan/send/review answered with a body');
    await expect(api.sendOwnPlan()).rejects.toThrow('/api/me/plan/send answered with a body');
  });
});

describe('openOwnPlanThread', () => {
  it('posts nothing and answers the thread and whether this call opened it', async () => {
    const thread = { conversation: { id: 'conv-9', title: 'Plan', plan_thread: true }, opened: true };
    const { post, api } = stubOwnPlan(thread);
    const answered = await api.openOwnPlanThread();
    expect(post).toHaveBeenCalledWith('/api/me/plan/thread');
    expect(answered.conversation.id).toBe('conv-9');
    expect(answered.opened).toBe(true);
  });
});

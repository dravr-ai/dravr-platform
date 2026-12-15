// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests Coach Home's rules — the queue, the team table's order, the season layout and the words of an evidence line
// ABOUTME: Run on a key-echoing translator so a catalogue edit cannot hide a rule that changed

import { afterEach, describe, it, expect } from 'vitest';
import type {
  CoachAttentionReason,
  CoachRosterAthlete,
  CoachRosterResponse,
  CoachSeasonState,
} from '@pierre/shared-types';
import {
  COACH_ACTION_LABEL_KEY,
  COACH_AGENT_ALL_VERIFIED_KEYS,
  COACH_AGENT_COUNT_KEYS,
  COACH_DAY_UNIT_KEYS,
  COACH_EVIDENCE_SOURCE_LABEL_KEY,
  COACH_MORNING_UNIT_KEYS,
  COACH_OPTIONAL_DAYS_KEYS,
  COACH_ORDINAL_TITLE_PARAM,
  COACH_PHASE_LABEL_KEY,
  COACH_PLURAL_LINE_PARAM,
  COACH_SCOPE_KEYS,
  COACH_SEASON_STATE_KEY,
  COACH_UNVERIFIED_KEYS,
} from '@pierre/shared-constants';
import en from '../../i18n/src/locales/en/translation.json';
import fr from '../../i18n/src/locales/fr/translation.json';
import de from '../../i18n/src/locales/de/translation.json';
import es from '../../i18n/src/locales/es/translation.json';
import pt from '../../i18n/src/locales/pt/translation.json';
import {
  agentCell,
  buildQueue,
  buildRosterTable,
  buildSeason,
  civilDayNumber,
  countdownBars,
  daysBetween,
  describeLine,
  describeReasonTitle,
  describeSource,
  queueWhen,
  type QueueEntry,
  formStripIndex,
  lastActivity,
  lineKey,
  mergeRosterPages,
  nextPhase,
  queueCount,
  reasonTitle,
  sourceChips,
  threadState,
} from '../src/coachHome';
import { civilShortDate, sportLabel } from '../src/homeFormat';

const echo = (key: string, options?: Record<string, unknown>) =>
  options === undefined ? key : `${key}${JSON.stringify(options)}`;

function reason(over: Partial<CoachAttentionReason> & { id: string }): CoachAttentionReason {
  return {
    kind: 'nothing_received',
    horizon: 'week',
    rank: 100,
    key: 'coachHome.reason.nothingReceived',
    params: { days: 6 },
    evidence: [],
    action: 'write_to_athlete',
    target: {},
    fingerprint: `fp-${over.id}`,
    dismissed_at: null,
    ...over,
  };
}

function athlete(over: Partial<CoachRosterAthlete> & { user_id: string }): CoachRosterAthlete {
  return {
    name: over.user_id,
    groups: [{ id: 'g1', name: 'Tri' }],
    status: 'shared',
    attention: [],
    ...over,
  };
}

function sharer(
  id: string,
  days: number | null,
  band: 'deep_fatigue' | 'fresh' = 'fresh',
  extra: Partial<CoachRosterAthlete> = {},
): CoachRosterAthlete {
  return athlete({
    user_id: id,
    training: {
      form: { band, as_of: '2026-10-30' },
      ctl: 70,
      days_since_last_activity: days,
      last_session: null,
      last_activity_per_source: {},
      needs_reconnect: [],
      stale: false,
    },
    ...extra,
  });
}

describe('buildQueue', () => {
  it('orders each horizon by the server rank, and an athlete stands once under the lowest rank', () => {
    const queue = buildQueue([
      athlete({ user_id: 'b', attention: [reason({ id: 'x', horizon: 'today', rank: 20 })] }),
      athlete({
        user_id: 'a',
        attention: [reason({ id: 'y', horizon: 'week', rank: 300 }), reason({ id: 'z', horizon: 'today', rank: 10 })],
      }),
      athlete({ user_id: 'c', attention: [reason({ id: 'w', horizon: 'week', rank: 200 })] }),
    ]);
    expect(queue.today.map((e) => e.athlete.user_id)).toEqual(['a', 'b']);
    expect(queue.today[0].reason.id).toBe('z');
    expect(queue.today[0].others.map((r) => r.id)).toEqual(['y']);
    expect(queue.week.map((e) => e.athlete.user_id)).toEqual(['c']);
    expect(queueCount(queue)).toBe(3);
  });

  it('moves an athlete whose reasons are all dismissed to treated, and brings them back when one reopens', () => {
    const done = athlete({
      user_id: 'a',
      attention: [reason({ id: 'x', dismissed_at: '2026-10-30T10:00:00Z' })],
    });
    expect(buildQueue([done]).treated.map((e) => e.athlete.user_id)).toEqual(['a']);
    expect(queueCount(buildQueue([done]))).toBe(0);
    const reopened = {
      ...done,
      attention: [...done.attention, reason({ id: 'y', rank: 5, horizon: 'today' })],
    };
    const queue = buildQueue([reopened]);
    expect(queue.today[0].reason.id).toBe('y');
    expect(queue.treated).toEqual([]);
  });

  it('keeps calm sharers and reasonless non-sharers out of the queue, each in its own list', () => {
    const queue = buildQueue([
      athlete({ user_id: 'kevin' }),
      athlete({ user_id: 'hugo', status: 'no_coach_consent' }),
      athlete({
        user_id: 'maude',
        status: 'no_coach_consent',
        attention: [reason({ id: 'consent_revoked', horizon: 'today', rank: 1, kind: 'consent_revoked' })],
      }),
    ]);
    expect(queue.calm.map((a) => a.user_id)).toEqual(['kevin']);
    expect(queue.notSharing.map((a) => a.user_id)).toEqual(['hugo']);
    expect(queue.today.map((e) => e.athlete.user_id)).toEqual(['maude']);
  });

  it('lists an athlete held for the Terms with the non-sharers, never as a calm sharer', () => {
    const queue = buildQueue([athlete({ user_id: 'kevin' }), athlete({ user_id: 'theo', status: 'terms_pending' })]);
    expect(queue.calm.map((a) => a.user_id)).toEqual(['kevin']);
    expect(queue.notSharing.map((a) => a.user_id)).toEqual(['theo']);
  });
});

describe('buildRosterTable', () => {
  it('sorts sharers by days without activity, the longest first and a missing history first of all', () => {
    const table = buildRosterTable([
      sharer('recent', 0),
      sharer('quiet', 6),
      sharer('unknown', null),
      sharer('yesterday', 1),
    ]);
    expect(table.sharers.map((a) => a.user_id)).toEqual(['unknown', 'quiet', 'yesterday', 'recent']);
  });

  it('never sorts by form: equal silence falls to the name whatever the bands', () => {
    const table = buildRosterTable([
      sharer('zed', 2, 'fresh', { name: 'Zed' }),
      sharer('abe', 2, 'deep_fatigue', { name: 'Abe' }),
    ]);
    expect(table.sharers.map((a) => a.name)).toEqual(['Abe', 'Zed']);
  });

  it('puts non-sharers in a block apart by name, and filters both blocks by search', () => {
    const table = buildRosterTable([
      sharer('a', 1, 'fresh', { name: 'Alice' }),
      athlete({ user_id: 'h', name: 'Hugo', status: 'no_coach_consent' }),
      athlete({ user_id: 'm', name: 'Maude', status: 'no_coach_consent' }),
    ]);
    expect(table.nonSharers.map((a) => a.name)).toEqual(['Hugo', 'Maude']);
    // An athlete held for the Terms carries no training: a non-sharer, by name.
    const held = buildRosterTable([
      sharer('a', 1, 'fresh', { name: 'Alice' }),
      athlete({ user_id: 't', name: 'Theo', status: 'terms_pending' }),
    ]);
    expect(held.sharers.map((a) => a.name)).toEqual(['Alice']);
    expect(held.nonSharers.map((a) => a.name)).toEqual(['Theo']);
    expect(buildRosterTable([sharer('a', 1, 'fresh', { name: 'Alice' }), athlete({ user_id: 'h', name: 'Hugo', status: 'no_coach_consent' })], 'hu')).toEqual({
      sharers: [],
      nonSharers: [expect.objectContaining({ name: 'Hugo' })],
    });
  });
});

describe('cells', () => {
  it('reads last activity as today, yesterday, n days or never', () => {
    expect(lastActivity(0)).toEqual({ kind: 'today' });
    expect(lastActivity(1)).toEqual({ kind: 'yesterday' });
    expect(lastActivity(6)).toEqual({ kind: 'daysAgo', days: 6 });
    expect(lastActivity(null)).toEqual({ kind: 'never' });
  });

  it('lists the sources that delivered and the ones to reconnect', () => {
    const a = sharer('a', 1);
    a.training = {
      ...a.training!,
      last_activity_per_source: { garmin: '2026-10-22', strava: '2026-10-29' },
      needs_reconnect: ['garmin'],
    };
    expect(sourceChips(a)).toEqual([
      { provider: 'garmin', state: 'reconnect', lastDay: '2026-10-22' },
      { provider: 'strava', state: 'ok', lastDay: '2026-10-29' },
    ]);
  });

  it('says the thread state: draft first, then ended, published, create', () => {
    const thread = { draft_updated_at: null, draft_has_conflicts: false, published_at: '2026-10-03T10:00:00Z', draft_phases: [] };
    expect(threadState(sharer('a', 1, 'fresh', { plan_thread: thread }))).toEqual({ kind: 'published', date: '2026-10-03' });
    expect(threadState(sharer('a', 1, 'fresh', { plan_thread: { ...thread, draft_updated_at: '2026-10-29T21:10:00Z' } }))).toEqual({ kind: 'draft' });
    expect(threadState(sharer('a', 1))).toEqual({ kind: 'create' });
  });

  it('counts unmatched figures before anything else in the agent cell', () => {
    const replies = { count: 3, verified: 2, unmatched_figures: 1, capped: false };
    expect(agentCell(sharer('a', 1, 'fresh', { agent_replies: replies }))).toEqual({ kind: 'unverified', count: 1 });
    expect(agentCell(sharer('a', 1, 'fresh', { agent_replies: { ...replies, unmatched_figures: 0, verified: 3 } }))).toEqual({ kind: 'allVerified', count: 3 });
    expect(agentCell(sharer('a', 1, 'fresh', { agent_replies: { ...replies, count: 0 } }))).toEqual({ kind: 'none' });
  });

  it('lights one of six steps, and none for insufficient history', () => {
    expect(formStripIndex('deep_fatigue')).toBe(0);
    expect(formStripIndex('detraining')).toBe(5);
    expect(formStripIndex('insufficient_history')).toBe(-1);
  });
});

describe('the words of a line', () => {
  it('reads the plural of a counted key and the twin of a missing day count', () => {
    expect(lineKey('coachHome.reason.unverifiedFigure', { count: 1 }, 'fr')).toBe('coachHome.reason.unverifiedFigureOne');
    expect(lineKey('coachHome.reason.unverifiedFigure', { count: 2 }, 'fr')).toBe('coachHome.reason.unverifiedFigure');
    expect(lineKey('coachHome.reason.nothingReceivedStale', {}, 'fr')).toBe('coachHome.reason.nothingReceivedStaleNoDays');
    expect(lineKey('coachHome.reason.nothingReceivedStale', { days: 8 }, 'fr')).toBe('coachHome.reason.nothingReceivedStale');
    expect(lineKey('coachHome.reason.planDraftWaiting', {}, 'fr')).toBe('coachHome.reason.planDraftWaiting');
  });

  it('turns counts into phrases, dates into the locale and a provider into its brand', () => {
    const line = describeLine(echo, 'en', 'coachHome.reason.nothingReceivedReconnect', { days: 6, provider: 'garmin' });
    expect(line).toContain('coachHome.reason.nothingReceivedReconnect');
    expect(line).toContain('"provider":"Garmin"');
    expect(line).toContain('coachHome.unit.dayN{\\"count\\":6}');
    expect(describeLine(echo, 'en', 'coachHome.evidence.formMorning', { date: '2026-10-30', form_pct: -34 })).toContain('"form_pct":"-34"');
  });

  it('names an evidence source with its providers and its time', () => {
    const line = describeSource(echo, 'en', { kind: 'training_load', providers: ['garmin'] }, null);
    expect(line).toBe('Garmin · coachHome.source.training_load');
    expect(describeSource(echo, 'en', { kind: 'provider', providers: [] }, null)).toBe('coachHome.source.provider');
  });

});

describe('dates', () => {
  it('counts whole days between two civil days', () => {
    expect(daysBetween('2026-10-30', '2026-12-06')).toBe(37);
    expect(daysBetween('2026-10-30', 'nope')).toBeNull();
    expect(civilDayNumber('1970-01-02')).toBe(1);
  });
});

describe('mergeRosterPages', () => {
  it('reads every page once and keeps the first page scope', () => {
    const page = (offset: number, ids: string[], next: number | null): CoachRosterResponse => ({
      scope: { visible_members: 3, roster_members: 4 },
      groups: [{ id: 'g1', name: 'Tri', athlete_count: 4 }],
      athletes: ids.map((id) => athlete({ user_id: id })),
      next_offset: next,
    });
    const merged = mergeRosterPages([page(0, ['a', 'b'], 2), page(2, ['b', 'c'], null)]);
    expect(merged.athletes.map((a) => a.user_id)).toEqual(['a', 'b', 'c']);
    expect(merged.scope).toEqual({ visible_members: 3, roster_members: 4 });
  });
});

describe('buildSeason', () => {
  const TODAY = '2026-10-30';

  function seasoned(
    id: string,
    state: CoachSeasonState,
    raceDate: string | null,
    phases: { kind: 'base' | 'build' | 'specialty' | 'taper'; start: string; end: string }[] = [],
    extra: Partial<CoachRosterAthlete> = {},
  ): CoachRosterAthlete {
    return sharer(id, 1, 'fresh', {
      name: id,
      season: {
        state,
        race: raceDate === null ? null : { name: 'Race', date: raceDate, a_race: true },
        ends: null,
      },
      plan:
        phases.length === 0
          ? undefined
          : {
              phase: phases[0].kind,
              week: 1,
              weeks_total: 8,
              goal_race: { name: 'Race', date: raceDate ?? phases[0].end, priority: 'A' },
              races: [],
              season_end: null,
              ends: phases[phases.length - 1].end,
              phases: phases.map((p) => ({ ...p, weeks: 4 })),
              pushed_to: [],
            },
      ...extra,
    });
  }

  it('sorts the race-ahead section by race date, then names the others by state', () => {
    const view = buildSeason(
      [
        seasoned('late', 'a_race_ahead', '2027-03-01', [{ kind: 'base', start: '2026-10-01', end: '2027-03-01' }]),
        seasoned('soon', 'a_race_ahead', '2026-11-22', [{ kind: 'specialty', start: '2026-10-01', end: '2026-11-22' }]),
        seasoned('nothing', 'no_plan', null),
        seasoned('draft', 'draft_only', null),
        athlete({ user_id: 'hugo', name: 'Hugo', status: 'no_coach_consent' }),
      ],
      TODAY,
      'season',
    );
    expect(view.ahead.map((r) => r.athlete.name)).toEqual(['soon', 'late']);
    expect(view.without.map((r) => r.athlete.name)).toEqual(['draft', 'nothing']);
    expect(view.hidden.map((a) => a.name)).toEqual(['Hugo']);
    expect(view.ahead[0].daysToRace).toBe(23);
  });

  it('spans whole months on the season scale and twelve weeks from Monday on the short one', () => {
    const athletes = [seasoned('a', 'a_race_ahead', '2027-03-15', [{ kind: 'base', start: '2026-10-05', end: '2027-03-15' }])];
    const season = buildSeason(athletes, TODAY, 'season').axis;
    expect(season.start).toBe('2026-10-01');
    expect(season.months[0]).toEqual({ at: 0, date: '2026-10-01' });
    expect(season.months.at(-1)?.date).toBe('2027-03-01');
    expect(season.todayAt).toBe(29);
    const short = buildSeason(athletes, TODAY, '12w').axis;
    expect(short.start).toBe('2026-10-26');
    expect(short.span).toBe(84);
    expect(short.todayAt).toBe(4);
  });

  it('draws a draft as one dashed band and a run race hollow, and names the day data stopped', () => {
    const draft = seasoned('d', 'draft_only', null, [], {
      plan_thread: {
        draft_updated_at: '2026-10-29T21:10:00Z',
        draft_has_conflicts: false,
        published_at: null,
        draft_phases: [
          { kind: 'base', start: '2026-11-02', end: '2026-11-30', weeks: 4 },
          { kind: 'build', start: '2026-11-30', end: '2026-12-28', weeks: 4 },
        ],
      },
    });
    const ran = seasoned('r', 'nothing_since_last_race', '2026-10-12');
    ran.training = { ...ran.training!, stale: true, last_activity_per_source: { garmin: '2026-10-22' } };
    const view = buildSeason([draft, ran], TODAY, 'season');
    const d = view.without.find((r) => r.athlete.name === 'd')!;
    expect(d.bars).toHaveLength(1);
    expect(d.bars[0].kind).toBe('draft');
    const r = view.without.find((row) => row.athlete.name === 'r')!;
    expect(r.racePast).toBe(true);
    expect(r.noDataSince).toBe('2026-10-22');
  });

  it('lists the phases from today to the race for the phone, and the next phase to come', () => {
    const a = seasoned('a', 'a_race_ahead', '2026-12-06', [
      { kind: 'specialty', start: '2026-10-05', end: '2026-11-23' },
      { kind: 'taper', start: '2026-11-23', end: '2026-12-06' },
    ]);
    expect(countdownBars(a, TODAY)).toEqual([
      { kind: 'specialty', days: 24 },
      { kind: 'taper', days: 13 },
    ]);
    expect(nextPhase(a, TODAY)).toEqual({ kind: 'taper', inDays: 24 });
  });
});

describe('reasonTitle', () => {
  it('reads the title twin of the reason key, with the athlete named', () => {
    expect(reasonTitle(reason({ id: 'r', key: 'coachHome.reason.nothingReceived', params: { days: 6 } }), 'Chloé Martin', 'en')).toEqual({
      key: 'coachHome.reasonTitle.nothingReceived',
      params: { days: 6, name: 'Chloé Martin' },
    });
  });

  it('counts a fatigue streak as an ordinal morning, its suffix picked per language', () => {
    const fatigue = (mornings: number) => reason({ id: 'r', key: 'coachHome.reason.deepFatigueStreak', params: { mornings } });
    expect(reasonTitle(fatigue(4), 'Chloé Martin', 'en')).toEqual({
      key: 'coachHome.reasonTitle.deepFatigueStreak_ordinal_other',
      params: { mornings: 4, count: 4, name: 'Chloé Martin' },
    });
    expect(reasonTitle(fatigue(3), 'A', 'en')?.key).toBe('coachHome.reasonTitle.deepFatigueStreak_ordinal_few');
    expect(reasonTitle(fatigue(22), 'A', 'en')?.key).toBe('coachHome.reasonTitle.deepFatigueStreak_ordinal_two');
    expect(reasonTitle(fatigue(3), 'A', 'fr')?.key).toBe('coachHome.reasonTitle.deepFatigueStreak_ordinal_other');
    // A streak of one has no « 1st morning in a row »: it reads the counted title.
    expect(reasonTitle(fatigue(1), 'A', 'en')?.key).toBe('coachHome.reasonTitle.deepFatigueStreak');
  });

  it('picks the same count and no-days variant the short label reads', () => {
    const title = (key: string, params: Record<string, string | number>) => reasonTitle(reason({ id: 'r', key, params }), 'A', 'fr')?.key;
    expect(title('coachHome.reason.unverifiedFigure', { count: 1 })).toBe('coachHome.reasonTitle.unverifiedFigureOne');
    expect(title('coachHome.reason.unverifiedFigure', { count: 3 })).toBe('coachHome.reasonTitle.unverifiedFigure');
    expect(title('coachHome.reason.nothingReceivedReconnect', { provider: 'garmin' })).toBe('coachHome.reasonTitle.nothingReceivedReconnectNoDays');
    expect(title('coachHome.reason.nothingReceivedReconnect', { provider: 'garmin', days: 6 })).toBe('coachHome.reasonTitle.nothingReceivedReconnect');
    expect(title('coachHome.reason.nothingReceivedStale', {})).toBe('coachHome.reasonTitle.nothingReceivedStaleNoDays');
  });

  it('gives a key outside the reason catalogue no title', () => {
    expect(reasonTitle(reason({ id: 'r', key: 'coachHome.evidence.formMorning' }), 'A', 'en')).toBeNull();
    expect(describeReasonTitle(echo, 'en', reason({ id: 'r', key: 'coachHome.evidence.formMorning' }), 'A')).toBeNull();
  });
});

describe('missed planned sessions', () => {
  const lookup = (catalogue: unknown, key: string): unknown =>
    key.split('.').reduce<unknown>((node, part) => (node !== null && typeof node === 'object' ? (node as Record<string, unknown>)[part] : undefined), catalogue);
  const t = (catalogue: unknown) => (key: string, options?: Record<string, unknown>) =>
    String(lookup(catalogue, key) ?? key).replace(/\{\{(\w+)\}\}/g, (_m, name: string) => String(options?.[name] ?? ''));

  const NOTE = 'Legs <b>heavy</b> & sore, skipped the intervals';
  function missed(count: number): CoachAttentionReason {
    return reason({
      id: 'planned_sessions_missed',
      kind: 'planned_sessions_missed',
      horizon: 'week',
      key: 'coachHome.reason.plannedSessionsMissed',
      params: { count, missed: 3, planned: 5, date: '2026-11-17' },
      evidence: [
        {
          key: 'coachHome.evidence.plannedSessionsUnmatched',
          params: { missed: 3, planned: 5, date: '2026-11-17' },
          source: { kind: 'plan', providers: ['intervals_icu'] },
          at: '2026-11-26T05:00:00Z',
        },
        {
          key: 'coachHome.evidence.plannedSessionUnmatched',
          params: { date: '2026-11-24', sport: 'run' },
          source: { kind: 'provider', providers: ['intervals_icu'] },
          at: '2026-11-26T05:00:00Z',
        },
        {
          key: 'coachHome.evidence.wellnessNote',
          params: { date: '2026-11-25', note: NOTE },
          source: { kind: 'wellness', providers: [] },
          at: '2026-11-26T05:00:00Z',
        },
      ],
    });
  }

  it('reads one planned day missed in the singular, and a run of them in the plural, on the label and the title alike', () => {
    expect(lineKey('coachHome.reason.plannedSessionsMissed', { count: 1 }, 'en')).toBe('coachHome.reason.plannedSessionsMissedOne');
    expect(lineKey('coachHome.reason.plannedSessionsMissed', { count: 2 }, 'en')).toBe('coachHome.reason.plannedSessionsMissed');
    expect(reasonTitle(missed(1), 'A', 'fr')?.key).toBe('coachHome.reasonTitle.plannedSessionsMissedOne');
    expect(reasonTitle(missed(3), 'A', 'fr')).toEqual({
      key: 'coachHome.reasonTitle.plannedSessionsMissed',
      params: { count: 3, missed: 3, planned: 5, date: '2026-11-17', name: 'A' },
    });
  });

  it('writes the label and the title in the catalogue words, naming the athlete', () => {
    expect(describeLine(t(en), 'en', 'coachHome.reason.plannedSessionsMissed', missed(3).params)).toBe(
      'No matching activity on 3 planned days in a row',
    );
    expect(describeLine(t(en), 'en', 'coachHome.reason.plannedSessionsMissed', missed(1).params)).toBe(
      'No matching activity on the last planned day',
    );
    expect(describeReasonTitle(t(en), 'en', missed(3), 'Chloé')).toBe(
      'Chloé has no activity matching the sessions planned on their last 3 planned days.',
    );
    expect(describeReasonTitle(t(en), 'en', missed(1), 'Chloé')).toBe(
      'Chloé has no activity matching the sessions planned on their last planned day.',
    );
  });

  it('prints each evidence line with its counts, its day, the sport by name and the athlete note word for word', () => {
    const lines = missed(3).evidence.map((line) => describeLine(t(en), 'en', line.key, line.params));
    expect(lines).toEqual([
      `3 of the 5 sessions planned since ${civilShortDate('2026-11-17', 'en')} have no matching activity`,
      `Planned on ${civilShortDate('2026-11-24', 'en')}: ${sportLabel(t(en), 'run')}, no matching activity`,
      // The note is the athlete's own text: nothing here rewrites or escapes it, the view prints it as text.
      `Last wellness note (${civilShortDate('2026-11-25', 'en')}): “${NOTE}”`,
    ]);
    expect(sportLabel(t(en), 'run')).not.toBe('run');
  });

  it('names the wellness source of the note and the calendar the plan was read from', () => {
    const [count, , note] = missed(3).evidence;
    expect(describeSource(echo, 'en', note.source, null)).toBe('coachHome.source.wellness');
    expect(describeSource(echo, 'en', count.source, null)).toBe('Intervals.icu · coachHome.source.plan');
    expect(describeSource(t(en), 'en', note.source, null)).toBe('Wellness');
  });
});

describe('an unusual break', () => {
  const lookup = (catalogue: unknown, key: string): unknown =>
    key.split('.').reduce<unknown>((node, part) => (node !== null && typeof node === 'object' ? (node as Record<string, unknown>)[part] : undefined), catalogue);
  const t = (catalogue: unknown) => (key: string, options?: Record<string, unknown>) =>
    String(lookup(catalogue, key) ?? key).replace(/\{\{(\w+)\}\}/g, (_m, name: string) => String(options?.[name] ?? ''));

  /** The reason as the server raises it: the break, the weeks read, and its lines in the server's order. */
  function unusual(daysPerWeek: number | null): CoachAttentionReason {
    const activities = { kind: 'provider' as const, providers: [] };
    return reason({
      id: 'unusual_break',
      kind: 'unusual_break',
      horizon: 'week',
      key: 'coachHome.reason.unusualBreak',
      params: { days: 7, weeks: 8 },
      evidence: [
        { key: 'coachHome.evidence.breakLongestBefore', params: { weeks: 8, days: 3 }, source: activities, at: '2026-11-27T05:00:00Z' },
        // The server leaves the rate out when it rounds to none.
        ...(daysPerWeek === null
          ? []
          : [{ key: 'coachHome.evidence.trainingDaysPerWeek', params: { count: daysPerWeek }, source: activities, at: '2026-11-27T05:00:00Z' }]),
        { key: 'coachHome.evidence.lastTrainingDay', params: { date: '2026-11-20' }, source: activities, at: '2026-11-27T05:00:00Z' },
      ],
    });
  }

  it('reads one training day a week in the singular and any other count in the plural', () => {
    expect(
      lineKey('coachHome.evidence.trainingDaysPerWeek', { count: 1 }, 'en'),
      'a rate of one day a week did not pick the One variant',
    ).toBe('coachHome.evidence.trainingDaysPerWeekOne');
    for (const count of [2, 4, 7]) {
      expect(
        lineKey('coachHome.evidence.trainingDaysPerWeek', { count }, 'en'),
        `a rate of ${count} days a week picked a variant`,
      ).toBe('coachHome.evidence.trainingDaysPerWeek');
    }
    // The other lines it raises name no count to pick a variant on.
    expect(lineKey('coachHome.reason.unusualBreak', { days: 1, weeks: 8 }, 'en')).toBe('coachHome.reason.unusualBreak');
    expect(lineKey('coachHome.evidence.breakLongestBefore', { weeks: 8, days: 1 }, 'en')).toBe(
      'coachHome.evidence.breakLongestBefore',
    );
  });

  it('writes the label with the break as a phrase of days, and the title naming the athlete and the weeks read', () => {
    expect(describeLine(t(en), 'en', 'coachHome.reason.unusualBreak', unusual(4).params)).toBe(
      'No session for 7 days, longer than any earlier break',
    );
    expect(describeLine(t(en), 'en', 'coachHome.reason.unusualBreak', { days: 1, weeks: 8 }), 'one day is not a phrase in the singular').toBe(
      'No session for 1 day, longer than any earlier break',
    );
    expect(reasonTitle(unusual(4), 'A', 'en')).toEqual({
      key: 'coachHome.reasonTitle.unusualBreak',
      params: { days: 7, weeks: 8, name: 'A' },
    });
    expect(describeReasonTitle(t(en), 'en', unusual(4), 'Chloé')).toBe(
      'Chloé has had no session for 7 days, longer than any break they took in the 8 weeks before.',
    );
  });

  it('prints each evidence line in the server order: the longest earlier break, the weekly rate, the last training day', () => {
    const lines = (count: number) => unusual(count).evidence.map((line) => describeLine(t(en), 'en', line.key, line.params));
    expect(lines(4)).toEqual([
      'Longest break in the 8 weeks before: 3 days',
      'Usually trains 4 days a week',
      `Last training day: ${civilShortDate('2026-11-20', 'en')}`,
    ]);
    expect(lines(1)[1], 'one day a week did not read in the singular').toBe(
      'Usually trains one day a week',
    );
  });

  it('writes the same lines in French, with its own phrase of days', () => {
    const lines = unusual(4).evidence.map((line) => describeLine(t(fr), 'fr', line.key, line.params));
    expect(lines[0], 'the French line does not count the longest break in days').toContain('3 jours');
    expect(lines[0]).toContain('8');
    expect(lines[1]).toBe('S’entraîne d’habitude 4 jours par semaine');
    expect(describeLine(t(fr), 'fr', 'coachHome.reason.unusualBreak', unusual(4).params)).toContain('7 jours');
  });

  it('names the activities the lines were read from as the source, with no provider it cannot know', () => {
    const [longest] = unusual(4).evidence;
    expect(describeSource(t(en), 'en', longest.source, null)).toBe(t(en)(COACH_EVIDENCE_SOURCE_LABEL_KEY.provider));
  });
});

describe('a date-only start on an evidence line', () => {
  const zoneBefore = process.env.TZ;
  const DATE_ONLY = '2026-05-28T00:00:00Z';

  afterEach(() => {
    process.env.TZ = zoneBefore;
  });

  it('names the day it means with no clock, west of Greenwich above all', () => {
    process.env.TZ = 'America/Montreal';
    const line = describeSource(echo, 'en', { kind: 'verification', providers: [] }, DATE_ONLY);
    expect(line).toContain('May 28');
    expect(line).not.toContain('20:00');
  });

  it('leaves a queue row with no time, since nobody recorded one', () => {
    process.env.TZ = 'America/Montreal';
    const entry = { reason: { evidence: [{ at: DATE_ONLY }] } } as unknown as QueueEntry;
    expect(queueWhen('en', entry)).toBe('');
  });

  it('keeps a real clock on both', () => {
    process.env.TZ = 'America/Montreal';
    const at = '2026-05-28T12:30:00Z';
    expect(describeSource(echo, 'en', { kind: 'verification', providers: [] }, at)).toContain('08:30');
    expect(queueWhen('en', { reason: { evidence: [{ at }] } } as unknown as QueueEntry)).toBe('08:30');
  });
});

describe('describeSource', () => {
  it('prints the time of a source when it has one', () => {
    const line = describeSource(echo, 'en', { kind: 'verification', providers: [] }, '2026-10-30T08:14:00Z');
    expect(line.startsWith('coachHome.source.verification · ')).toBe(true);
  });
});

describe('the catalogue behind the tables', () => {
  const CATALOGUES = { en, fr, de, es, pt } as const;
  const lookup = (catalogue: unknown, key: string): unknown =>
    key.split('.').reduce<unknown>((node, part) => (node !== null && typeof node === 'object' ? (node as Record<string, unknown>)[part] : undefined), catalogue);

  const tableKeys = [
    ...Object.values(COACH_ACTION_LABEL_KEY),
    ...Object.values(COACH_EVIDENCE_SOURCE_LABEL_KEY),
    ...Object.values(COACH_PHASE_LABEL_KEY),
    ...Object.values(COACH_SEASON_STATE_KEY),
    ...[COACH_SCOPE_KEYS, COACH_DAY_UNIT_KEYS, COACH_MORNING_UNIT_KEYS, COACH_AGENT_COUNT_KEYS, COACH_AGENT_ALL_VERIFIED_KEYS, COACH_UNVERIFIED_KEYS].flatMap(
      (keys) => [keys.one, keys.many],
    ),
    // The singular and the no-days twin of the lines the server names once.
    ...Object.keys(COACH_PLURAL_LINE_PARAM).flatMap((key) => [key, `${key}One`]),
    ...[...COACH_OPTIONAL_DAYS_KEYS].flatMap((key) => [key, `${key}NoDays`]),
  ];

  for (const [locale, catalogue] of Object.entries(CATALOGUES)) {
    it(`${locale} names every key a table, a count or a twin reads`, () => {
      const missing = tableKeys.filter((key) => typeof lookup(catalogue, key) !== 'string');
      expect(missing).toEqual([]);
    });
  }

  for (const [locale, catalogue] of Object.entries(CATALOGUES)) {
    it(`${locale} has a full-sentence title for every reason line and no other`, () => {
      const reasons = Object.keys(lookup(catalogue, 'coachHome.reason') as Record<string, unknown>).sort();
      const all = Object.keys(lookup(catalogue, 'coachHome.reasonTitle') as Record<string, unknown>);
      const titles = all.filter((key) => !key.includes('_ordinal_')).sort();
      expect(reasons.length).toBeGreaterThan(0);
      expect(titles).toEqual(reasons);
      // Every ordinal title is the twin of a reason that counts as one, with all four categories.
      const ordinals = all.filter((key) => key.includes('_ordinal_')).sort();
      const expected = Object.keys(COACH_ORDINAL_TITLE_PARAM)
        .map((key) => key.slice('coachHome.reason.'.length))
        .flatMap((key) => ['few', 'one', 'other', 'two'].map((category) => `${key}_ordinal_${category}`))
        .sort();
      expect(ordinals).toEqual(expected);
    });
  }

  it('writes the title of a reason as a sentence naming the athlete, in French and English', () => {
    const t = (catalogue: unknown) => (key: string, options?: Record<string, unknown>) => {
      const template = String(lookup(catalogue, key) ?? key);
      return template.replace(/\{\{(\w+)\}\}/g, (_m, name: string) => String(options?.[name] ?? ''));
    };
    const fatigue = reason({ id: 'r', key: 'coachHome.reason.deepFatigueStreak', params: { mornings: 3 } });
    expect(describeReasonTitle(t(en), 'en', fatigue, 'Chloé')).toBe('Chloé is in deep fatigue for the 3rd morning in a row.');
    const fourth = reason({ id: 'r', key: 'coachHome.reason.deepFatigueStreak', params: { mornings: 4 } });
    expect(describeReasonTitle(t(en), 'en', fourth, 'Chloé')).toBe('Chloé is in deep fatigue for the 4th morning in a row.');
    expect(describeReasonTitle(t(fr), 'fr', fourth, 'Chloé')).toBe('Chloé est en fatigue profonde pour le 4e matin de suite.');
    const silent = reason({ id: 'r', key: 'coachHome.reason.nothingReceived', params: { days: 6 } });
    expect(describeReasonTitle(t(en), 'en', silent, 'Julien')).toBe('No activity from Julien has come in for 6 days.');
    const figure = reason({ id: 'r', key: 'coachHome.reason.unverifiedFigure', params: { count: 1 } });
    expect(describeReasonTitle(t(en), 'en', figure, 'Félix')).toBe(
      'The agent replied to Félix in the group with a figure none of their data supports.',
    );
    const frTitle = describeReasonTitle(t(fr), 'fr', silent, 'Julien');
    expect(frTitle).toContain('Julien');
    expect(frTitle).toContain('6 jours');
  });

  it('writes a count as a phrase the reason embeds, in French and English', () => {
    const t = (catalogue: unknown) => (key: string, options?: Record<string, unknown>) => {
      const template = String(lookup(catalogue, key) ?? key);
      return template.replace(/\{\{(\w+)\}\}/g, (_m, name: string) => String(options?.[name] ?? ''));
    };
    expect(describeLine(t(fr), 'fr', 'coachHome.reason.nothingReceived', { days: 6 })).toBe('Rien reçu depuis 6 jours');
    expect(describeLine(t(fr), 'fr', 'coachHome.reason.unverifiedFigure', { count: 1 })).toBe('Une réponse de l’agent cite un chiffre non vérifié');
    expect(describeLine(t(en), 'en', 'coachHome.reason.deepFatigueStreak', { mornings: 3 })).toBe('Deep fatigue for 3 mornings in a row');
    expect(describeLine(t(en), 'en', 'coachHome.reason.nothingReceivedReconnect', { provider: 'garmin' })).toBe(
      'Nothing received · reconnect Garmin',
    );
  });
});

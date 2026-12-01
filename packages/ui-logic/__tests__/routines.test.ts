// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests a user's routines — the list parsed where it comes in, each row's words, the limit, the edit a sheet sends, and the hooks (carnet#1793)
// ABOUTME: Words run on a key-echoing translator, so the rules are pinned whatever the catalogue says

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { createElement, type ReactNode } from 'react';
import { act, renderHook, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { RoutineItem, RoutineList, RoutineRemoval, RoutineUpdate } from '@pierre/shared-types';
import en from '../../i18n/src/locales/en/translation.json';
import fr from '../../i18n/src/locales/fr/translation.json';
import de from '../../i18n/src/locales/de/translation.json';
import es from '../../i18n/src/locales/es/translation.json';
import pt from '../../i18n/src/locales/pt/translation.json';
import {
  ROUTINE_BUILT_IN_ABOUT_KEY,
  ROUTINE_BUILT_IN_NAME_KEY,
  ROUTINE_EVENT_KEY,
  ROUTINE_HOURS,
  ROUTINE_KEYS,
  ROUTINE_LAST_RUN_KEY,
  ROUTINE_SPORT_NAME_KEY,
  applyRoutineUpdate,
  collapseInstruction,
  customRoutines,
  draftMinMinutes,
  isBaselineNudge,
  isRoutineItem,
  isRoutineLimitRefusal,
  listIsCoachs,
  parseRoutineList,
  routineAbout,
  routineAboutWords,
  routineActiveCountWords,
  routineConsentNote,
  routineDayName,
  routineDaysWords,
  routineDeleteWords,
  routineDraft,
  routineDraftProblems,
  routineDraftUpdate,
  routineEventWords,
  routineInstructionHintKey,
  routineLastRunWords,
  routineScheduleWords,
  routineTitle,
  routineWhenWords,
  routineZones,
  withDay,
  withRoutine,
  withoutRoutine,
} from '../src/routines';
import { createRoutinesHooks } from '../src/routinesHooks';

const echo = (key: string, options?: Record<string, unknown>) =>
  options === undefined ? key : `${key}${JSON.stringify(options)}`;

const ALL_CONTROLS = { pause: true, resume: true, days: true, hour: true, event: false, instruction: true, push: true, delete: true };
const EVENT_CONTROLS = { ...ALL_CONTROLS, days: false, hour: false, event: true };

function routine(over: Partial<RoutineItem> = {}): RoutineItem {
  return {
    id: 'r-1',
    kind: 'custom',
    title: 'Sunday week review',
    scope: 'me',
    subject: null,
    state: 'active',
    trigger: 'schedule',
    event: null,
    days: ['sun'],
    hour: 18,
    zone: 'America/Toronto',
    instruction: 'Review my week and tell me what stood out.',
    asks: false,
    push: true,
    controls: ALL_CONTROLS,
    last_run: null,
    next_run: null,
    standing_by: false,
    ...over,
  };
}

/** A routine that runs after rides of ninety minutes or more. */
function afterRides(over: Partial<RoutineItem> = {}): RoutineItem {
  return routine({
    id: 'r-fuel',
    title: 'Fuelling check',
    trigger: 'activity',
    event: { sport: 'cycling', min_minutes: 90 },
    days: [],
    hour: null,
    instruction: 'Tell me whether I fuelled enough for this ride.',
    controls: EVENT_CONTROLS,
    ...over,
  });
}

function list(routines: RoutineItem[], max = 3): RoutineList {
  return {
    routines,
    active_custom: routines.filter((r) => r.kind === 'custom' && r.state === 'active').length,
    max_active_custom: max,
    baseline_available: false,
  };
}

describe('parseRoutineList', () => {
  it('reads a list as it is', () => {
    const answer = list([routine()]);
    expect(parseRoutineList(answer)).toEqual(answer);
  });

  it('refuses what is not a list', () => {
    expect(parseRoutineList('<!doctype html><html></html>')).toBeNull();
    expect(parseRoutineList(null)).toBeNull();
    expect(parseRoutineList({ routines: [] })).toBeNull();
    expect(parseRoutineList({ routines: 'none', active_custom: 0, max_active_custom: 3 })).toBeNull();
  });

  it('leaves out a row it cannot draw and keeps the rest', () => {
    const drawn = routine();
    const answer = {
      routines: [
        drawn,
        { ...routine({ id: 'r-2' }), kind: 'after_ride' },
        { ...routine({ id: 'r-3' }), last_run: { ran_at: '2026-11-24T12:00:00Z', outcome: 'exploded' } },
        { ...routine({ id: 'r-4' }), days: ['someday'] },
        { ...routine({ id: 'r-5' }), controls: { pause: true } },
      ],
      active_custom: 1,
      max_active_custom: 3,
    };
    expect(parseRoutineList(answer)?.routines).toEqual([drawn]);
  });

  it('reads a routine that runs after an activity, and leaves out one whose trigger or filter it cannot draw', () => {
    const fuelling = afterRides();
    const answer = {
      routines: [
        fuelling,
        { ...afterRides({ id: 'r-2' }), trigger: 'weather' },
        { ...afterRides({ id: 'r-3' }), event: null },
        { ...afterRides({ id: 'r-4' }), event: { sport: 'golf', min_minutes: null } },
        { ...routine({ id: 'r-5' }), hour: null },
      ],
      active_custom: 1,
      max_active_custom: 3,
    };
    expect(parseRoutineList(answer)?.routines).toEqual([fuelling]);
  });

  it('reads a row from a server that predates activity routines as a scheduled one', () => {
    const { trigger: _trigger, event: _event, controls, ...older } = routine();
    const { event: _control, ...olderControls } = controls;
    const answer = { routines: [{ ...older, controls: olderControls }], active_custom: 1, max_active_custom: 3 };
    expect(parseRoutineList(answer)?.routines).toEqual([routine()]);
  });
});

describe('the name and what it does', () => {
  it('names a user-built routine by its own title, and an untitled one as such', () => {
    expect(routineTitle(echo, routine())).toBe('Sunday week review');
    expect(routineTitle(echo, routine({ title: '  ' }))).toBe(ROUTINE_KEYS.untitled);
    expect(routineTitle(echo, routine({ title: null }))).toBe(ROUTINE_KEYS.untitled);
  });

  it('names a built-in from its kind', () => {
    expect(routineTitle(echo, routine({ kind: 'check_in', title: null }))).toBe(ROUTINE_BUILT_IN_NAME_KEY.check_in);
    expect(routineTitle(echo, routine({ kind: 'morning_brief', title: null }))).toBe(ROUTINE_BUILT_IN_NAME_KEY.morning_brief);
  });

  it('says what a built-in is for, and shows a user-built one its instruction', () => {
    expect(routineAbout(echo, routine({ kind: 'check_in', instruction: null }))).toBe(ROUTINE_BUILT_IN_ABOUT_KEY.check_in);
    expect(routineAbout(echo, routine())).toBe('Review my week and tell me what stood out.');
  });
});

describe('the schedule', () => {
  it('reads every day, weekdays and weekends as such, whatever order the days came in', () => {
    expect(routineDaysWords(echo, 'en', ['sun', 'mon', 'tue', 'wed', 'thu', 'fri', 'sat'])).toBe(ROUTINE_KEYS.everyDay);
    expect(routineDaysWords(echo, 'en', ['fri', 'mon', 'tue', 'wed', 'thu'])).toBe(ROUTINE_KEYS.weekdays);
    expect(routineDaysWords(echo, 'en', ['sun', 'sat'])).toBe(ROUTINE_KEYS.weekends);
  });

  it('lists any other set by short name, in week order, in the reader’s language', () => {
    const expected = (language: string) =>
      (['mon', 'wed', 'fri'] as const).map((day) => routineDayName(day, language, 'short')).join(', ');
    expect(routineDaysWords(echo, 'en', ['fri', 'mon', 'wed'])).toBe(expected('en'));
    expect(routineDaysWords(echo, 'fr', ['fri', 'mon', 'wed'])).toBe(expected('fr'));
    expect(expected('en')).not.toBe(expected('fr'));
  });

  it('names Monday as the first day of the reference week', () => {
    expect(routineDayName('mon', 'en', 'long')).toBe(new Intl.DateTimeFormat('en', { weekday: 'long', timeZone: 'UTC' }).format(new Date(Date.UTC(2024, 0, 1))));
    expect(routineDayName('sun', 'en', 'long')).toBe(new Intl.DateTimeFormat('en', { weekday: 'long', timeZone: 'UTC' }).format(new Date(Date.UTC(2024, 0, 7))));
  });

  it('puts the days and the hour as HH:00 in one line', () => {
    expect(routineScheduleWords(echo, 'en', { days: ['sat', 'sun'], hour: 6 })).toBe(
      `${ROUTINE_KEYS.schedule}${JSON.stringify({ days: ROUTINE_KEYS.weekends, time: '06:00' })}`,
    );
  });

  it('words a routine that runs after an activity by its sport and shortest time, with no day or hour', () => {
    expect(routineEventWords(echo, { sport: null, min_minutes: null })).toBe(ROUTINE_EVENT_KEY.any.plain);
    expect(routineEventWords(echo, { sport: 'running', min_minutes: null })).toBe(ROUTINE_EVENT_KEY.running.plain);
    expect(routineEventWords(echo, { sport: 'cycling', min_minutes: 90 })).toBe(`${ROUTINE_EVENT_KEY.cycling.timed}{"minutes":90}`);
    expect(routineEventWords(echo, { sport: null, min_minutes: 45 })).toBe(`${ROUTINE_EVENT_KEY.any.timed}{"minutes":45}`);
    expect(routineWhenWords(echo, 'en', afterRides())).toBe(`${ROUTINE_EVENT_KEY.cycling.timed}{"minutes":90}`);
    expect(routineWhenWords(echo, 'en', routine({ days: ['sat', 'sun'], hour: 6 }))).toBe(
      routineScheduleWords(echo, 'en', { days: ['sat', 'sun'], hour: 6 }),
    );
  });

  it('offers the hours 05 through 23', () => {
    expect(ROUTINE_HOURS[0]).toBe(5);
    expect(ROUTINE_HOURS[ROUTINE_HOURS.length - 1]).toBe(23);
  });
});

describe('routineLastRunWords', () => {
  // 12:04 UTC is 07:04 in Toronto in November.
  const RAN_AT = '2026-11-24T12:04:00Z';
  const at = (iso: string) => Date.parse(iso);
  const words = (over: Partial<RoutineItem>, now: string) => routineLastRunWords(echo, 'en', routine(over), at(now));
  const when = (key: string, params: Record<string, unknown>) => `${key}${JSON.stringify(params)}`;

  it('says it has not run yet while there is no last run', () => {
    expect(words({}, '2026-11-24T15:00:00Z')).toBe(ROUTINE_KEYS.lastRunNever);
  });

  it('reads the time on the routine’s own zone, not the device’s', () => {
    const today = when(ROUTINE_KEYS.whenToday, { time: '07:04' });
    expect(words({ last_run: { ran_at: RAN_AT, outcome: 'posted' } }, '2026-11-24T15:00:00Z')).toBe(
      when(ROUTINE_LAST_RUN_KEY.posted, { when: today }),
    );
    const tokyo = when(ROUTINE_KEYS.whenToday, { time: '21:04' });
    expect(words({ zone: 'Asia/Tokyo', last_run: { ran_at: RAN_AT, outcome: 'posted' } }, '2026-11-24T14:00:00Z')).toBe(
      when(ROUTINE_LAST_RUN_KEY.posted, { when: tokyo }),
    );
  });

  it('says yesterday once the routine’s zone has passed midnight, and a date after that', () => {
    const run = { ran_at: RAN_AT, outcome: 'posted' as const };
    // 04:30 UTC on the 25th is still the 24th in Toronto.
    expect(words({ last_run: run }, '2026-11-25T04:30:00Z')).toContain(ROUTINE_KEYS.whenToday);
    expect(words({ last_run: run }, '2026-11-25T05:30:00Z')).toContain(ROUTINE_KEYS.whenYesterday);
    const later = words({ last_run: run }, '2026-11-27T15:00:00Z');
    expect(later).toContain(ROUTINE_KEYS.whenDate);
    expect(later).toContain('07:04');
    expect(later).toContain('24');
  });

  it('reads a withheld reply and an empty run as one line, and a held or skipped run each as its own', () => {
    const line = (outcome: 'withheld' | 'empty' | 'held' | 'skipped' | 'posted') =>
      words({ last_run: { ran_at: RAN_AT, outcome } }, '2026-11-24T15:00:00Z').split('{')[0];
    expect(line('withheld')).toBe(line('empty'));
    expect(new Set([line('posted'), line('empty'), line('held'), line('skipped')]).size).toBe(4);
  });

  it('says when a run was held and never why, with its date once the day has passed', () => {
    const held = { ran_at: RAN_AT, outcome: 'held' as const };
    expect(words({ last_run: held }, '2026-11-24T15:00:00Z')).toBe(when(ROUTINE_LAST_RUN_KEY.held, { time: '07:04' }));
    const later = words({ last_run: held }, '2026-11-27T15:00:00Z');
    expect(later.startsWith(`${ROUTINE_LAST_RUN_KEY.held}{"time":"07:04, `)).toBe(true);
    expect(later).toContain('24');
  });

  it('falls back to the device’s zone for a zone the runtime does not know', () => {
    const line = words({ zone: 'Not/AZone', last_run: { ran_at: RAN_AT, outcome: 'posted' } }, '2026-11-24T15:00:00Z');
    expect(line.startsWith(ROUTINE_LAST_RUN_KEY.posted)).toBe(true);
  });

  it('says it has not run yet for a run whose time cannot be read', () => {
    expect(words({ last_run: { ran_at: 'soon', outcome: 'posted' } }, '2026-11-24T15:00:00Z')).toBe(ROUTINE_KEYS.lastRunNever);
  });
});

describe('the limit', () => {
  it('says where the user stands', () => {
    expect(routineActiveCountWords(echo, { active_custom: 2, max_active_custom: 3 })).toBe(
      `${ROUTINE_KEYS.activeCount}${JSON.stringify({ active: 2, max: 3 })}`,
    );
  });

  it('reads a 409 as the limit unless it names another reason', () => {
    expect(isRoutineLimitRefusal({ response: { status: 409, data: { details: { reason: 'routine_limit' } } } })).toBe(true);
    expect(isRoutineLimitRefusal({ response: { status: 409, data: { code: 'routine_limit' } } })).toBe(true);
    expect(isRoutineLimitRefusal({ response: { status: 409, data: {} } })).toBe(true);
    expect(isRoutineLimitRefusal({ response: { status: 409, data: { details: { reason: 'use_check_in_cadence' } } } })).toBe(false);
    expect(isRoutineLimitRefusal({ response: { status: 400, data: {} } })).toBe(false);
    expect(isRoutineLimitRefusal(new Error('offline'))).toBe(false);
  });

  it('counts only active user-built routines when a row changes or goes', () => {
    const brief = routine({ id: 'b', kind: 'morning_brief', title: null });
    const a = routine({ id: 'a' });
    const b = routine({ id: 'b2', state: 'paused' });
    const start = list([brief, a, b]);
    expect(start.active_custom).toBe(1);
    expect(withRoutine(start, applyRoutineUpdate(b, { paused: false })).active_custom).toBe(2);
    expect(withRoutine(start, applyRoutineUpdate(brief, { paused: true })).active_custom).toBe(1);
    const gone = withoutRoutine(start, 'a');
    expect(gone.active_custom).toBe(0);
    expect(gone.routines.map((r) => r.id)).toEqual(['b', 'b2']);
  });

  it('lists each zone once', () => {
    expect(routineZones([routine(), routine({ id: 'r-2' }), routine({ id: 'r-3', zone: 'UTC' })])).toEqual(['America/Toronto', 'UTC']);
  });
});

describe('applyRoutineUpdate', () => {
  it('moves only the fields given', () => {
    const before = routine();
    expect(applyRoutineUpdate(before, {})).toEqual(before);
    expect(applyRoutineUpdate(before, { paused: true }).state).toBe('paused');
    expect(applyRoutineUpdate(routine({ state: 'paused' }), { paused: false }).state).toBe('active');
    expect(applyRoutineUpdate(before, { days: ['mon'], hour: 6, instruction: 'Something else to do.', title: 'New', push: false })).toMatchObject({
      days: ['mon'],
      hour: 6,
      instruction: 'Something else to do.',
      title: 'New',
      push: false,
      state: 'active',
    });
  });
});

describe('the edit a sheet sends', () => {
  it('opens on the routine as it stands, days in week order', () => {
    expect(routineDraft(routine({ days: ['sun', 'mon'] }))).toEqual({
      title: 'Sunday week review',
      days: ['mon', 'sun'],
      hour: 18,
      sport: null,
      minMinutes: '',
      instruction: 'Review my week and tell me what stood out.',
      push: true,
    });
  });

  it('opens a routine that runs after an activity on its sport and shortest time', () => {
    const draft = routineDraft(afterRides());
    expect({ sport: draft.sport, minMinutes: draft.minMinutes, days: draft.days }).toEqual({ sport: 'cycling', minMinutes: '90', days: [] });
  });

  it('sends an activity routine’s filter whole when its sport or shortest time moved, and never days or an hour', () => {
    const r = afterRides();
    const draft = routineDraft(r);
    expect(routineDraftUpdate(r, draft)).toEqual({});
    expect(routineDraftUpdate(r, { ...draft, sport: 'running' })).toEqual({ event: { sport: 'running', min_minutes: 90 } });
    expect(routineDraftUpdate(r, { ...draft, minMinutes: ' 60 ' })).toEqual({ event: { sport: 'cycling', min_minutes: 60 } });
    expect(routineDraftUpdate(r, { ...draft, sport: null, minMinutes: '' })).toEqual({ event: { sport: null, min_minutes: null } });
    expect(routineDraftUpdate(r, { ...draft, days: ['mon'], hour: 7 })).toEqual({});
    // A scheduled routine has no filter to send, whatever its draft holds.
    const scheduled = routine();
    expect(routineDraftUpdate(scheduled, { ...routineDraft(scheduled), sport: 'running', minMinutes: '30' })).toEqual({});
  });

  it('holds back a shortest activity that is not whole minutes from 10 to 600, and lets an empty one through', () => {
    const r = afterRides();
    const draft = routineDraft(r);
    for (const minMinutes of ['9', '601', '90.5', 'ninety', '-30']) {
      expect(routineDraftProblems(r, { ...draft, minMinutes }).minRange).toBe(true);
      expect(routineDraftUpdate(r, { ...draft, minMinutes })).toEqual({});
    }
    for (const minMinutes of ['', '10', '600']) {
      expect(routineDraftProblems(r, { ...draft, minMinutes }).minRange).toBe(false);
    }
    expect(draftMinMinutes('')).toBeNull();
    expect(draftMinMinutes('10')).toBe(10);
    expect(draftMinMinutes('601')).toBeUndefined();
    // An activity routine has no day to pick: none is not a problem for it.
    expect(routineDraftProblems(r, draft).noDay).toBe(false);
  });

  it('switches a day on or off, keeping week order', () => {
    expect(withDay(['mon', 'fri'], 'wed', true)).toEqual(['mon', 'wed', 'fri']);
    expect(withDay(['mon', 'wed', 'fri'], 'mon', false)).toEqual(['wed', 'fri']);
  });

  it('sends nothing when nothing changed', () => {
    const r = routine();
    expect(routineDraftUpdate(r, routineDraft(r))).toEqual({});
  });

  it('sends only what moved', () => {
    const r = routine();
    const draft = routineDraft(r);
    expect(routineDraftUpdate(r, { ...draft, hour: 7 })).toEqual({ hour: 7 });
    expect(routineDraftUpdate(r, { ...draft, days: ['sat', 'sun'] })).toEqual({ days: ['sat', 'sun'] });
    expect(routineDraftUpdate(r, { ...draft, push: false })).toEqual({ push: false });
    expect(routineDraftUpdate(r, { ...draft, title: ' Week in review ' })).toEqual({ title: 'Week in review' });
  });

  it('collapses the instruction’s whitespace as the server counts it', () => {
    const r = routine();
    const draft = routineDraft(r);
    expect(collapseInstruction('  Review   my\n\nweek. ')).toBe('Review my week.');
    expect(routineDraftUpdate(r, { ...draft, instruction: 'Review my week  and tell me\nwhat stood out. ' })).toEqual({});
    expect(routineDraftUpdate(r, { ...draft, instruction: 'Tell me how\nthe long ride went.' })).toEqual({
      instruction: 'Tell me how the long ride went.',
    });
  });

  it('keeps the name a routine has when the field is emptied', () => {
    const r = routine();
    expect(routineDraftUpdate(r, { ...routineDraft(r), title: '  ' })).toEqual({});
  });

  it('never sends a field the routine’s controls do not allow', () => {
    const brief = routine({
      kind: 'morning_brief',
      title: null,
      instruction: null,
      controls: { ...ALL_CONTROLS, days: false, instruction: false, push: false, delete: false },
    });
    const draft = {
      title: 'Mine',
      days: ['mon' as const],
      hour: 6,
      sport: 'running' as const,
      minMinutes: '30',
      instruction: 'Do something else entirely.',
      push: false,
    };
    expect(routineDraftUpdate(brief, draft)).toEqual({ hour: 6 });
  });

  it('holds back a draft with no day or an instruction outside its bounds', () => {
    const r = routine();
    const draft = routineDraft(r);
    expect(routineDraftProblems(r, draft)).toEqual({ noDay: false, minRange: false, instructionLength: false });
    expect(routineDraftProblems(r, { ...draft, days: [] }).noDay).toBe(true);
    expect(routineDraftProblems(r, { ...draft, instruction: 'Too short' }).instructionLength).toBe(true);
    expect(routineDraftProblems(r, { ...draft, instruction: 'x '.repeat(600) }).instructionLength).toBe(true);
    // Whitespace is collapsed before counting: 501 letters padded with spaces is still too long, 500 is not.
    expect(routineDraftProblems(r, { ...draft, instruction: `  ${'a'.repeat(500)}  ` }).instructionLength).toBe(false);
    expect(routineDraftProblems(r, { ...draft, instruction: 'a'.repeat(501) }).instructionLength).toBe(true);
  });

  it('judges only the fields the routine lets its owner change', () => {
    const brief = routine({ kind: 'morning_brief', instruction: null, controls: { ...ALL_CONTROLS, days: false, instruction: false } });
    expect(routineDraftProblems(brief, { ...routineDraft(brief), days: [], minMinutes: 'x' })).toEqual({
      noDay: false,
      minRange: false,
      instructionLength: false,
    });
  });
});

describe('createRoutinesHooks', () => {
  const listFn = vi.fn<() => Promise<RoutineList>>();
  const update = vi.fn<(id: string, update: RoutineUpdate) => Promise<RoutineItem>>();
  const remove = vi.fn<(id: string) => Promise<RoutineRemoval>>();
  const hooks = createRoutinesHooks({ list: listFn, update, remove });

  function setup() {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
    const wrapper = ({ children }: { children: ReactNode }) => createElement(QueryClientProvider, { client }, children);
    return { client, wrapper };
  }

  function useBoth() {
    return { read: hooks.useRoutines(), write: hooks.useUpdateRoutine(), gone: hooks.useRemoveRoutine() };
  }

  beforeEach(() => {
    listFn.mockReset();
    update.mockReset();
    remove.mockReset();
  });

  it('fails the read when the answer is not a list', async () => {
    listFn.mockResolvedValue('<!doctype html>' as unknown as RoutineList);
    const { wrapper } = setup();
    const { result } = renderHook(() => hooks.useRoutines(), { wrapper });
    await waitFor(() => expect(result.current.isError).toBe(true));
    expect(result.current.list).toBeUndefined();
  });

  it('does not read while disabled', async () => {
    const { wrapper } = setup();
    renderHook(() => hooks.useRoutines(false), { wrapper });
    await Promise.resolve();
    expect(listFn).not.toHaveBeenCalled();
  });

  it('shows a pause before the server answers, with the count moved, then re-reads the list', async () => {
    const a = routine({ id: 'a' });
    listFn.mockResolvedValue(list([a]));
    let answer: (value: RoutineItem) => void = () => {};
    update.mockImplementation(() => new Promise<RoutineItem>((resolve) => (answer = resolve)));
    const { wrapper } = setup();
    const { result } = renderHook(useBoth, { wrapper });
    await waitFor(() => expect(result.current.read.list).toBeDefined());

    let done: Promise<RoutineItem> = Promise.resolve(a);
    act(() => {
      done = result.current.write.update('a', { paused: true });
    });
    await waitFor(() => expect(result.current.read.list?.routines[0].state).toBe('paused'));
    expect(result.current.read.list?.active_custom).toBe(0);
    expect(update).toHaveBeenCalledWith('a', { paused: true });

    const paused = routine({ id: 'a', state: 'paused' });
    listFn.mockResolvedValue(list([paused]));
    await act(async () => {
      answer(paused);
      await done;
    });
    await waitFor(() => expect(listFn).toHaveBeenCalledTimes(2));
    expect(result.current.read.list?.routines[0].state).toBe('paused');
  });

  it('rolls a refused resume back and hands the refusal to the caller', async () => {
    const paused = routine({ id: 'p', state: 'paused' });
    listFn.mockResolvedValue(list([paused]));
    const refusal = { response: { status: 409, data: { details: { reason: 'routine_limit' } } } };
    update.mockRejectedValue(refusal);
    const { wrapper } = setup();
    const { result } = renderHook(useBoth, { wrapper });
    await waitFor(() => expect(result.current.read.list).toBeDefined());

    let caught: unknown;
    await act(async () => {
      await result.current.write.update('p', { paused: false }).catch((error: unknown) => (caught = error));
    });
    expect(isRoutineLimitRefusal(caught)).toBe(true);
    await waitFor(() => expect(result.current.read.list?.routines[0].state).toBe('paused'));
  });

  it('takes a removed routine out of the list', async () => {
    listFn.mockResolvedValue(list([routine({ id: 'a' }), routine({ id: 'b' })]));
    remove.mockResolvedValue({ removed: true, routine: null });
    const { wrapper } = setup();
    const { result } = renderHook(useBoth, { wrapper });
    await waitFor(() => expect(result.current.read.list).toBeDefined());
    listFn.mockResolvedValue(list([routine({ id: 'b' })]));
    await act(async () => {
      await result.current.gone.remove('a');
    });
    await waitFor(() => expect(result.current.read.list?.routines.map((r) => r.id)).toEqual(['b']));
    expect(remove).toHaveBeenCalledWith('a');
  });

  it('keeps a built-in the server paused instead of removing', async () => {
    const brief = routine({ id: 'b', kind: 'morning_brief', title: null });
    const pausedBrief = { ...brief, state: 'paused' as const };
    listFn.mockResolvedValue(list([brief]));
    remove.mockResolvedValue({ removed: false, routine: pausedBrief });
    const { wrapper } = setup();
    const { result } = renderHook(useBoth, { wrapper });
    await waitFor(() => expect(result.current.read.list).toBeDefined());
    listFn.mockResolvedValue(list([pausedBrief]));
    await act(async () => {
      await result.current.gone.remove('b');
    });
    await waitFor(() => expect(result.current.read.list?.routines[0].state).toBe('paused'));
    expect(result.current.read.list?.routines).toHaveLength(1);
  });
});

describe('a routine a human coach built about their athletes', () => {
  const alex = { athlete_user_id: 'u-alex', name: 'Alex Tremblay' };

  it('says who it is about: the athlete by name, the roster, or an athlete no longer on it', () => {
    expect(routineAboutWords(echo, routine({ scope: 'athlete', subject: alex }))).toBe(
      `${ROUTINE_KEYS.aboutAthlete}${JSON.stringify({ name: 'Alex Tremblay' })}`,
    );
    expect(routineAboutWords(echo, routine({ scope: 'roster' }))).toBe(ROUTINE_KEYS.aboutRoster);
    expect(routineAboutWords(echo, routine({ scope: 'athlete', subject: null }))).toBe(ROUTINE_KEYS.aboutFormerAthlete);
    expect(routineAboutWords(echo, routine({ scope: 'athlete', subject: { ...alex, name: '  ' } }))).toBe(
      ROUTINE_KEYS.aboutFormerAthlete,
    );
  });

  it('says nothing of a routine about its owner, nor of the brief, whose scope is the roster too', () => {
    expect(routineAboutWords(echo, routine())).toBeNull();
    expect(routineAboutWords(echo, routine({ kind: 'morning_brief', scope: 'roster', title: null }))).toBeNull();
  });

  it('hints that it reads what athletes share, where a routine about its owner reads their own data', () => {
    expect(routineInstructionHintKey(routine())).toBe(ROUTINE_KEYS.instructionHint);
    expect(routineInstructionHintKey(routine({ scope: 'athlete', subject: alex }))).toBe(ROUTINE_KEYS.coachInstructionHint);
    expect(routineInstructionHintKey(routine({ scope: 'roster' }))).toBe(ROUTINE_KEYS.coachInstructionHint);
  });

  it('keeps a row that names its athlete, and reads one from an older server as naming none', () => {
    const about = routine({ id: 'r-alex', scope: 'athlete', subject: alex });
    // The extra field must not cost the row: the phone app and a cached web bundle keep listing.
    expect(isRoutineItem(about)).toBe(true);
    expect(parseRoutineList(list([about]))?.routines).toEqual([about]);
    const { subject: _subject, ...older } = routine({ id: 'r-old', scope: 'athlete' });
    expect(isRoutineItem(older)).toBe(true);
    expect(parseRoutineList(list([older as RoutineItem]))?.routines).toEqual([routine({ id: 'r-old', scope: 'athlete', subject: null })]);
    const garbled = { ...about, subject: { athlete_user_id: 7 } };
    expect(parseRoutineList({ routines: [garbled], active_custom: 1, max_active_custom: 3 })?.routines[0].subject).toBeNull();
  });

  it('knows a coach by their brief', () => {
    expect(listIsCoachs(list([routine()]))).toBe(false);
    expect(listIsCoachs(list([routine({ id: 'r-brief', kind: 'morning_brief', scope: 'roster', title: null })]))).toBe(true);
  });
});

describe('the unusual-break routine', () => {
  const NUDGE_CONTROLS = { pause: true, resume: false, days: false, hour: true, event: false, instruction: false, push: false, delete: true };
  const nudge = (over: Partial<RoutineItem> = {}): RoutineItem =>
    routine({
      id: 'r-nudge',
      kind: 'baseline_nudge',
      title: null,
      instruction: null,
      days: ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'],
      hour: 9,
      controls: NUDGE_CONTROLS,
      ...over,
    });

  it('a baseline nudge is drawn and is not one built with the agent', () => {
    const parsed = parseRoutineList({ ...list([routine(), nudge()]), baseline_available: false });
    expect(parsed?.routines.map((r) => r.kind)).toEqual(['custom', 'baseline_nudge']);
    // The limit counts what the user built with the agent, never this one.
    expect(parsed === null ? [] : customRoutines(parsed).map((r) => r.id)).toEqual(['r-1']);
    expect(parsed?.active_custom).toBe(1);
    expect(isBaselineNudge(nudge())).toBe(true);
    expect(isBaselineNudge(routine())).toBe(false);
    expect(routineTitle(echo, nudge())).toBe(ROUTINE_BUILT_IN_NAME_KEY.baseline_nudge);
    expect(routineAbout(echo, nudge())).toBe(ROUTINE_BUILT_IN_ABOUT_KEY.baseline_nudge);
    expect(routineAboutWords(echo, nudge())).toBeNull();
  });

  it('says it is paused, or on hold while its owner shares with a human coach, and nothing while it reads', () => {
    expect(routineConsentNote(echo, nudge())).toBeNull();
    expect(routineConsentNote(echo, nudge({ standing_by: true }))).toBe(ROUTINE_KEYS.baselineStandingBy);
    expect(routineConsentNote(echo, nudge({ state: 'paused' }))).toBe(ROUTINE_KEYS.baselinePaused);
    // Paused wins: a withdrawn consent is not "on hold".
    expect(routineConsentNote(echo, nudge({ state: 'paused', standing_by: true }))).toBe(ROUTINE_KEYS.baselinePaused);
    // Any other routine says nothing of consent, paused or not.
    expect(routineConsentNote(echo, routine({ state: 'paused' }))).toBeNull();
  });

  it('reads a list from a server that predates it as offering none and standing by never', () => {
    const { standing_by: _standing, ...older } = routine();
    const answer = { routines: [older], active_custom: 1, max_active_custom: 3 };
    const parsed = parseRoutineList(answer);
    expect(parsed?.baseline_available).toBe(false);
    expect(parsed?.routines[0].standing_by).toBe(false);
    expect(parseRoutineList({ ...list([nudge({ standing_by: true })]), baseline_available: true })).toMatchObject({
      baseline_available: true,
      routines: [{ standing_by: true }],
    });
  });

  it('makes one available again once it is deleted, unless it was standing by', () => {
    expect(withoutRoutine(list([routine(), nudge()]), 'r-nudge').baseline_available).toBe(true);
    expect(withoutRoutine(list([nudge({ standing_by: true })]), 'r-nudge').baseline_available).toBe(false);
    // Deleting another routine leaves what the server said.
    expect(withoutRoutine({ ...list([routine(), nudge()]), baseline_available: false }, 'r-1').baseline_available).toBe(false);
  });

  it('words its delete as the end of the reading, and any other as the end of its history', () => {
    expect(routineDeleteWords(echo, nudge())).toBe(ROUTINE_KEYS.baselineDeleteConfirm);
    expect(routineDeleteWords(echo, routine())).toBe(ROUTINE_KEYS.deleteBody);
  });
});

describe('the catalogue behind the Routines section', () => {
  const CATALOGUES = { en, fr, de, es, pt } as const;
  const lookup = (catalogue: unknown, key: string): unknown =>
    key.split('.').reduce<unknown>((node, part) => (node !== null && typeof node === 'object' ? (node as Record<string, unknown>)[part] : undefined), catalogue);

  const keys = [
    ...Object.values(ROUTINE_KEYS),
    ...Object.values(ROUTINE_BUILT_IN_NAME_KEY),
    ...Object.values(ROUTINE_BUILT_IN_ABOUT_KEY),
    ...Object.values(ROUTINE_LAST_RUN_KEY),
    ...Object.values(ROUTINE_SPORT_NAME_KEY),
    ...Object.values(ROUTINE_EVENT_KEY).flatMap((keys) => [keys.plain, keys.timed]),
  ];

  for (const [locale, catalogue] of Object.entries(CATALOGUES)) {
    it(`${locale} names every key the Routines section reads`, () => {
      expect(keys.filter((key) => typeof lookup(catalogue, key) !== 'string')).toEqual([]);
    });
  }

  // The catalogue is the data under test: a held run is rendered with its time and nothing else,
  // because the list is not told which gate held it. A held line that takes any other placeholder
  // (the one that names a reason takes `when`) would be drawn with a raw `{{…}}` in it.
  for (const [locale, catalogue] of Object.entries(CATALOGUES)) {
    it(`${locale} words a held run with its time alone`, () => {
      const line = lookup(catalogue, ROUTINE_LAST_RUN_KEY.held);
      const placeholders = typeof line === 'string' ? [...line.matchAll(/{{\s*(\w+)\s*}}/g)].map((match) => match[1]) : [];
      expect(placeholders).toEqual(['time']);
    });
  }
});

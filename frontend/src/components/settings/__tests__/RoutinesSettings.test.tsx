// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the Routines section — every routine drawn from its controls, pause and resume, the limit's refusal said, the edit sheet's one change, and a built-in never offered a delete (carnet#1793)
// ABOUTME: The check-in keeps its cadence choice here: stored, never read as on for one who never chose, and a refused save said (carnet#831)
// ABOUTME: The reactions choice too: key sessions until chosen, every choice stored, a refused save said and rolled back (carnet#2022)

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type {
  CheckInCadence,
  CheckInPreference,
  ReactionChoice,
  ReactionPreferences,
  RoutineItem,
  RoutineList,
  RoutineRemoval,
  RoutineUpdate,
} from '@pierre/shared-types';
import {
  REACTION_KEYS,
  ROUTINE_BUILT_IN_NAME_KEY,
  ROUTINE_KEYS,
  routineLastRunWords,
  routineWhenWords,
} from '@pierre/ui-logic';
import { ToastProvider } from '../../ui';
import RoutinesSettings from '../RoutinesSettings';

const api = vi.hoisted(() => ({
  getCheckIn: vi.fn<() => Promise<CheckInPreference>>(),
  updateCheckIn: vi.fn<(cadence: CheckInCadence) => Promise<CheckInPreference>>(),
  getReactionPreferences: vi.fn<() => Promise<ReactionPreferences>>(),
  updateReactionPreferences: vi.fn<(reactions: ReactionChoice) => Promise<ReactionPreferences>>(),
  list: vi.fn<() => Promise<RoutineList>>(),
  update: vi.fn<(id: string, update: RoutineUpdate) => Promise<RoutineItem>>(),
  remove: vi.fn<(id: string) => Promise<RoutineRemoval>>(),
}));

vi.mock('../../../services/api', () => ({
  athleteApi: {
    getCheckIn: api.getCheckIn,
    updateCheckIn: api.updateCheckIn,
    getReactionPreferences: api.getReactionPreferences,
    updateReactionPreferences: api.updateReactionPreferences,
  },
  routinesApi: { list: api.list, update: api.update, remove: api.remove },
}));

/** The catalogue's words for a key, whatever they are: the key itself until the strings land. */
const tr = (key: string, params?: Record<string, unknown>) => i18n.t(key, params);

const CUSTOM = { pause: true, resume: true, days: true, hour: true, event: false, instruction: true, push: true, delete: true };
const AFTER_ACTIVITY = { ...CUSTOM, days: false, hour: false, event: true };
const BUILT_IN = { pause: true, resume: true, days: false, hour: true, event: false, instruction: false, push: false, delete: false };
const CHECK_IN = { pause: true, resume: false, days: false, hour: false, event: false, instruction: false, push: false, delete: false };

function routine(over: Partial<RoutineItem> = {}): RoutineItem {
  return {
    id: 'r-week',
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
    controls: CUSTOM,
    last_run: null,
    next_run: null,
    standing_by: false,
    ...over,
  };
}

/** A routine that runs after rides of ninety minutes or more. */
const fuelling = routine({
  id: 'r-fuel',
  title: 'Fuelling check',
  trigger: 'activity',
  event: { sport: 'cycling', min_minutes: 90 },
  days: [],
  hour: null,
  instruction: 'Tell me whether I fuelled enough for this ride.',
  controls: AFTER_ACTIVITY,
});

const checkIn = routine({ id: 'r-check', kind: 'check_in', title: null, instruction: null, days: ['mon', 'wed', 'fri'], hour: 7, controls: CHECK_IN });
const brief = routine({ id: 'r-brief', kind: 'morning_brief', title: null, instruction: null, days: ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'], hour: 7, controls: BUILT_IN });

/** The unusual-break routine, on: a pause, an hour and a delete, and no resume. */
const NUDGE = { pause: true, resume: false, days: false, hour: true, event: false, instruction: false, push: false, delete: true };
const nudge = (over: Partial<RoutineItem> = {}) =>
  routine({
    id: 'r-nudge',
    kind: 'baseline_nudge',
    title: null,
    instruction: null,
    days: ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'],
    hour: 9,
    controls: NUDGE,
    ...over,
  });

function listOf(routines: RoutineItem[], baselineAvailable = false): RoutineList {
  return {
    routines,
    active_custom: routines.filter((r) => r.kind === 'custom' && r.state === 'active').length,
    max_active_custom: 3,
    baseline_available: baselineAvailable,
  };
}

function renderSection() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <ToastProvider>
        <RoutinesSettings />
      </ToastProvider>
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  vi.clearAllMocks();
  api.getCheckIn.mockResolvedValue({ cadence: 'three_per_week' });
  api.getReactionPreferences.mockResolvedValue({ reactions: 'key' });
  api.list.mockResolvedValue(listOf([checkIn, brief, routine()]));
});

describe('RoutinesSettings — the list', () => {
  it('draws the check-in, the brief and a user-built routine, each by its name', async () => {
    renderSection();
    const custom = await screen.findByTestId('routine-r-week');
    expect(within(custom).getByRole('heading', { level: 3 })).toHaveTextContent('Sunday week review');
    expect(within(screen.getByTestId('routine-r-brief')).getByRole('heading', { level: 3 })).toHaveTextContent(
      tr(ROUTINE_BUILT_IN_NAME_KEY.morning_brief),
    );
    expect(within(screen.getByTestId('check-in-settings')).getByRole('heading', { level: 3 })).toHaveTextContent(
      tr(ROUTINE_BUILT_IN_NAME_KEY.check_in),
    );
    // The check-in is drawn once: as its own row, never again as a generic one.
    expect(screen.queryByTestId('routine-r-check')).not.toBeInTheDocument();
  });

  it('shows a user-built routine its instruction, schedule and state', async () => {
    renderSection();
    expect(await screen.findByTestId('routine-about-r-week')).toHaveTextContent('Review my week and tell me what stood out.');
    const when = routineWhenWords(tr, i18n.language, routine());
    expect(when).not.toBeNull();
    expect(screen.getByTestId('routine-schedule-r-week')).toHaveTextContent(when ?? '');
    expect(screen.getByTestId('routine-state-r-week')).toHaveTextContent(tr(ROUTINE_KEYS.stateActive));
    expect(screen.getByTestId('routine-last-run-r-week')).toHaveTextContent(tr(ROUTINE_KEYS.lastRunNever));
  });

  it('says after which activities a routine runs, in place of days and an hour', async () => {
    api.list.mockResolvedValue(listOf([checkIn, routine(), fuelling]));
    renderSection();
    const line = await screen.findByTestId('routine-schedule-r-fuel');
    expect(line).toHaveAttribute('data-trigger', 'activity');
    expect(line).toHaveTextContent(routineWhenWords(tr, i18n.language, fuelling) ?? '');
    expect(screen.getByTestId('routine-schedule-r-week')).toHaveAttribute('data-trigger', 'schedule');
    expect(screen.getByTestId('routine-about-r-fuel')).toHaveTextContent('Tell me whether I fuelled enough for this ride.');
  });

  it('names no zone when nothing in the list runs at an hour', async () => {
    api.list.mockResolvedValue(listOf([fuelling]));
    renderSection();
    await screen.findByTestId('routine-r-fuel');
    expect(screen.queryByTestId('routines-zone')).not.toBeInTheDocument();
  });

  it('words the last run from its outcome, on the routine’s own zone', async () => {
    const empty = routine({ last_run: { ran_at: '2020-03-02T12:00:00Z', outcome: 'empty' } });
    const held = routine({ id: 'r-held', last_run: { ran_at: '2020-03-02T12:00:00Z', outcome: 'held' } });
    api.list.mockResolvedValue(listOf([empty, held]));
    renderSection();
    const line = (await screen.findByTestId('routine-last-run-r-week')).textContent;
    expect(line).toBe(routineLastRunWords(tr, i18n.language, empty, Date.now()));
    expect(screen.getByTestId('routine-last-run-r-held')).toHaveTextContent(routineLastRunWords(tr, i18n.language, held, Date.now()));
    expect(screen.getByTestId('routine-last-run-r-held').textContent).not.toBe(line);
  });

  it('says a routine that asks a question always posts', async () => {
    api.list.mockResolvedValue(listOf([routine({ asks: true })]));
    renderSection();
    expect(await screen.findByTestId('routine-last-run-r-week')).toHaveTextContent(tr(ROUTINE_KEYS.asks));
  });

  it('says where the user stands against the limit once they have a routine of their own', async () => {
    api.list.mockResolvedValue(listOf([checkIn, routine(), routine({ id: 'r-2', state: 'paused' })]));
    renderSection();
    expect(await screen.findByTestId('routines-active-count')).toHaveTextContent(tr(ROUTINE_KEYS.activeCount, { active: 1, max: 3 }));
    expect(screen.queryByTestId('routines-empty')).not.toBeInTheDocument();
  });

  it('tells a user with none of their own how one is made, with a way to the chat and no count', async () => {
    api.list.mockResolvedValue(listOf([checkIn, brief]));
    renderSection();
    const empty = await screen.findByTestId('routines-empty');
    expect(empty).toHaveTextContent(tr(ROUTINE_KEYS.empty));
    expect(within(empty).getByRole('link')).toHaveAttribute('href', '#home');
    expect(screen.queryByTestId('routines-active-count')).not.toBeInTheDocument();
    // Creation happens in chat: the section offers no form.
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
  });

  it('says who a coach’s routine is about, and names no athlete who left the roster', async () => {
    const alex = routine({
      id: 'r-alex',
      scope: 'athlete',
      subject: { athlete_user_id: 'u-alex', name: 'Alex Tremblay' },
      title: 'Alex’s week',
    });
    const roster = routine({ id: 'r-roster', scope: 'roster', title: 'Friday roster' });
    const former = routine({ id: 'r-former', scope: 'athlete', subject: null, title: 'Load check' });
    api.list.mockResolvedValue(listOf([checkIn, { ...brief, scope: 'roster' }, alex, roster, former, routine()]));
    renderSection();
    expect(await screen.findByTestId('routine-who-r-alex')).toHaveTextContent(tr(ROUTINE_KEYS.aboutAthlete, { name: 'Alex Tremblay' }));
    expect(screen.getByTestId('routine-who-r-roster')).toHaveTextContent(tr(ROUTINE_KEYS.aboutRoster));
    expect(screen.getByTestId('routine-who-r-former')).toHaveTextContent(tr(ROUTINE_KEYS.aboutFormerAthlete));
    // A routine about its owner, and the brief, say nothing of who they are about.
    expect(screen.queryByTestId('routine-who-r-week')).not.toBeInTheDocument();
    expect(screen.queryByTestId('routine-who-r-brief')).not.toBeInTheDocument();
  });

  it('tells a coach with none of their own that one can be about their athletes, and an athlete nothing of it', async () => {
    api.list.mockResolvedValue(listOf([checkIn, brief]));
    renderSection();
    expect(await screen.findByTestId('routines-empty-coach')).toHaveTextContent(tr(ROUTINE_KEYS.emptyCoach));
  });

  it('says nothing of athletes to someone who coaches nobody', async () => {
    api.list.mockResolvedValue(listOf([checkIn]));
    renderSection();
    await screen.findByTestId('routines-empty');
    expect(screen.queryByTestId('routines-empty-coach')).not.toBeInTheDocument();
  });

  it('names the zone the hours are read on', async () => {
    renderSection();
    expect(await screen.findByTestId('routines-zone')).toHaveTextContent(tr(ROUTINE_KEYS.zone, { zone: 'America/Toronto' }));
  });

  it('says so when the list could not be read, keeps the check-in choice, and reads again on demand', async () => {
    api.list.mockRejectedValueOnce({ response: { status: 404 } });
    renderSection();
    expect(await screen.findByTestId('routines-error')).toHaveTextContent(tr(ROUTINE_KEYS.loadFailed));
    expect(screen.getByTestId('check-in-settings-select')).toBeInTheDocument();
    await userEvent.click(screen.getByTestId('routines-retry'));
    expect(await screen.findByTestId('routine-r-week')).toBeInTheDocument();
  });
});

describe('RoutinesSettings — pause and resume', () => {
  it('pauses an active routine', async () => {
    api.update.mockResolvedValue(routine({ state: 'paused' }));
    renderSection();
    const toggle = await screen.findByTestId('routine-toggle-r-week');
    expect(toggle).toHaveAttribute('aria-checked', 'true');
    expect(toggle).toHaveAccessibleName(tr(ROUTINE_KEYS.toggle, { title: 'Sunday week review' }));
    api.list.mockResolvedValue(listOf([checkIn, brief, routine({ state: 'paused' })]));
    await userEvent.click(toggle);
    expect(api.update).toHaveBeenCalledWith('r-week', { paused: true });
    await waitFor(() => expect(screen.getByTestId('routine-state-r-week')).toHaveTextContent(tr(ROUTINE_KEYS.statePaused)));
  });

  it('explains the refusal when resuming would pass the limit, and leaves the routine paused', async () => {
    api.list.mockResolvedValue(listOf([routine({ id: 'a' }), routine({ id: 'b' }), routine({ id: 'c' }), routine({ id: 'd', state: 'paused' })]));
    api.update.mockRejectedValue({ response: { status: 409, data: { details: { reason: 'routine_limit' } } } });
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-toggle-d'));
    expect(api.update).toHaveBeenCalledWith('d', { paused: false });
    expect(await screen.findByTestId('routine-limit-d')).toHaveTextContent(tr(ROUTINE_KEYS.limitReached, { max: 3 }));
    await waitFor(() => expect(screen.getByTestId('routine-toggle-d')).toHaveAttribute('aria-checked', 'false'));
  });

  it('says a change could not be saved when it fails for any other reason', async () => {
    api.update.mockRejectedValue(new Error('offline'));
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-toggle-r-week'));
    expect(await screen.findByText(tr(ROUTINE_KEYS.saveFailed))).toBeInTheDocument();
    expect(screen.queryByTestId('routine-limit-r-week')).not.toBeInTheDocument();
  });

  it('disables the switch a routine’s controls do not allow', async () => {
    api.list.mockResolvedValue(listOf([routine({ controls: { ...CUSTOM, pause: false } })]));
    renderSection();
    expect(await screen.findByTestId('routine-toggle-r-week')).toBeDisabled();
  });
});

describe('RoutinesSettings — the unusual-break routine', () => {
  it('the nudge offers pause, an hour and delete, and no resume', async () => {
    api.list.mockResolvedValue(listOf([checkIn, nudge()]));
    api.update.mockResolvedValue(nudge({ state: 'paused', controls: { ...NUDGE, pause: false, hour: false } }));
    api.remove.mockResolvedValue({ removed: true, routine: null });
    renderSection();
    const row = await screen.findByTestId('routine-r-nudge');
    expect(within(row).getByRole('heading', { level: 3 })).toHaveTextContent(tr(ROUTINE_BUILT_IN_NAME_KEY.baseline_nudge));
    expect(screen.queryByTestId('routine-consent-note-r-nudge')).not.toBeInTheDocument();
    // On: its switch pauses it, which withdraws the consent.
    const toggle = screen.getByTestId('routine-toggle-r-nudge');
    expect(toggle).toHaveAttribute('aria-checked', 'true');
    expect(toggle).toBeEnabled();

    // Its sheet draws an hour and a delete, and no day, instruction or push.
    await userEvent.click(screen.getByTestId('routine-edit-r-nudge'));
    const sheet = await screen.findByTestId('routine-editor');
    expect(within(sheet).getByTestId('routine-editor-hour')).toHaveValue('9');
    expect(within(sheet).getByTestId('routine-editor-delete')).toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-day-mon')).not.toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-instruction')).not.toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-push')).not.toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-built-in')).not.toBeInTheDocument();
    await userEvent.click(within(sheet).getByTestId('routine-editor-cancel'));

    // Paused: the note says how to turn it back on, and there is no switch to do it with.
    api.list.mockResolvedValue(listOf([checkIn, nudge({ state: 'paused', controls: { ...NUDGE, pause: false, hour: false } })]));
    await userEvent.click(screen.getByTestId('routine-toggle-r-nudge'));
    expect(api.update).toHaveBeenCalledWith('r-nudge', { paused: true });
    expect(await screen.findByTestId('routine-consent-note-r-nudge')).toHaveTextContent(tr(ROUTINE_KEYS.baselinePaused));
    await waitFor(() => expect(screen.queryByTestId('routine-toggle-r-nudge')).not.toBeInTheDocument());
    expect(api.update).toHaveBeenCalledTimes(1);
  });

  it('says what deleting it ends, and deletes it only once confirmed', async () => {
    api.list.mockResolvedValue(listOf([checkIn, nudge()]));
    api.remove.mockResolvedValue({ removed: true, routine: null });
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-nudge'));
    await userEvent.click(await screen.findByTestId('routine-editor-delete'));
    // The delete says what it ends: the reading of the pattern.
    expect(await screen.findByText(tr(ROUTINE_KEYS.baselineDeleteConfirm))).toBeInTheDocument();
    expect(api.remove).not.toHaveBeenCalled();
    api.list.mockResolvedValue(listOf([checkIn], true));
    await userEvent.click(screen.getByRole('button', { name: tr('common.delete') }));
    expect(api.remove).toHaveBeenCalledWith('r-nudge');
    await waitFor(() => expect(screen.queryByTestId('routine-r-nudge')).not.toBeInTheDocument());
    // Deleted, one can be asked for again.
    expect(await screen.findByTestId('routines-baseline-pointer')).toBeInTheDocument();
  });

  it('says it is on hold while its owner shares their training with a human coach', async () => {
    api.list.mockResolvedValue(listOf([checkIn, nudge({ standing_by: true })]));
    renderSection();
    const note = await screen.findByTestId('routine-consent-note-r-nudge');
    expect(note).toHaveTextContent(tr(ROUTINE_KEYS.baselineStandingBy));
    expect(note).toHaveAttribute('data-standing-by', 'true');
    // It is still theirs to turn off.
    expect(screen.getByTestId('routine-toggle-r-nudge')).toBeEnabled();
  });

  it('points an athlete who could have one to their agent, and nobody else', async () => {
    api.list.mockResolvedValue(listOf([checkIn], true));
    renderSection();
    const pointer = await screen.findByTestId('routines-baseline-pointer');
    expect(pointer).toHaveTextContent(tr(ROUTINE_KEYS.baselinePointer));
    // A pointer, never a consent: nothing in it grants anything.
    expect(within(pointer).queryByRole('button')).not.toBeInTheDocument();
    expect(within(pointer).queryByRole('switch')).not.toBeInTheDocument();
  });

  it('draws no pointer for someone who has one, or who shares with a human coach', async () => {
    api.list.mockResolvedValue(listOf([checkIn, nudge()], false));
    renderSection();
    await screen.findByTestId('routine-r-nudge');
    expect(screen.queryByTestId('routines-baseline-pointer')).not.toBeInTheDocument();
  });
});

describe('RoutinesSettings — the edit sheet', () => {
  it('sends only what moved, in one change', async () => {
    api.update.mockResolvedValue(routine({ hour: 19, days: ['sat', 'sun'] }));
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-week'));
    const sheet = await screen.findByTestId('routine-editor');
    expect(within(sheet).getByTestId('routine-editor-save')).toBeDisabled();
    await userEvent.click(within(sheet).getByTestId('routine-editor-day-sat'));
    await userEvent.selectOptions(within(sheet).getByTestId('routine-editor-hour'), '19');
    await userEvent.click(within(sheet).getByTestId('routine-editor-save'));
    expect(api.update).toHaveBeenCalledWith('r-week', { days: ['sat', 'sun'], hour: 19 });
    await waitFor(() => expect(screen.queryByTestId('routine-editor')).not.toBeInTheDocument());
  });

  it('edits what a user-built routine does, and holds back one that is too short', async () => {
    api.update.mockResolvedValue(routine({ instruction: 'Tell me how the long ride went.' }));
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-week'));
    const field = await screen.findByTestId('routine-editor-instruction');
    await userEvent.clear(field);
    await userEvent.type(field, 'Too short');
    await userEvent.click(screen.getByTestId('routine-editor-save'));
    expect(api.update).not.toHaveBeenCalled();
    expect(screen.getByRole('alert')).toHaveTextContent(tr(ROUTINE_KEYS.instructionLength, { min: 10, max: 500 }));
    await userEvent.clear(field);
    await userEvent.type(field, 'Tell me how the long ride went.');
    await userEvent.click(screen.getByTestId('routine-editor-save'));
    expect(api.update).toHaveBeenCalledWith('r-week', { instruction: 'Tell me how the long ride went.' });
  });

  it('draws a routine that runs after an activity its sport and shortest time, and no day or hour', async () => {
    api.list.mockResolvedValue(listOf([checkIn, fuelling]));
    api.update.mockResolvedValue({ ...fuelling, event: { sport: 'running', min_minutes: 60 } });
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-fuel'));
    const sheet = await screen.findByTestId('routine-editor');
    expect(within(sheet).queryByTestId('routine-editor-hour')).not.toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-day-mon')).not.toBeInTheDocument();
    expect(within(sheet).getByTestId('routine-editor-sport')).toHaveValue('cycling');
    const minutes = within(sheet).getByTestId('routine-editor-min-minutes');
    expect(minutes).toHaveValue('90');
    await userEvent.selectOptions(within(sheet).getByTestId('routine-editor-sport'), 'running');
    await userEvent.clear(minutes);
    await userEvent.type(minutes, '60');
    await userEvent.click(within(sheet).getByTestId('routine-editor-save'));
    expect(api.update).toHaveBeenCalledWith('r-fuel', { event: { sport: 'running', min_minutes: 60 } });
  });

  it('holds back a shortest activity out of range, and sends any sport and any length as nulls', async () => {
    api.list.mockResolvedValue(listOf([checkIn, fuelling]));
    api.update.mockResolvedValue({ ...fuelling, event: { sport: null, min_minutes: null } });
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-fuel'));
    const minutes = await screen.findByTestId('routine-editor-min-minutes');
    await userEvent.clear(minutes);
    await userEvent.type(minutes, '5');
    await userEvent.click(screen.getByTestId('routine-editor-save'));
    expect(api.update).not.toHaveBeenCalled();
    expect(minutes).toHaveAttribute('aria-invalid', 'true');
    await userEvent.clear(minutes);
    await userEvent.selectOptions(screen.getByTestId('routine-editor-sport'), 'any');
    await userEvent.click(screen.getByTestId('routine-editor-save'));
    expect(api.update).toHaveBeenCalledWith('r-fuel', { event: { sport: null, min_minutes: null } });
  });

  it('holds back a routine left with no day', async () => {
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-week'));
    await userEvent.click(await screen.findByTestId('routine-editor-day-sun'));
    await userEvent.click(screen.getByTestId('routine-editor-save'));
    expect(screen.getByTestId('routine-editor-no-day')).toHaveTextContent(tr(ROUTINE_KEYS.noDay));
    expect(api.update).not.toHaveBeenCalled();
  });

  it('keeps the sheet open and says so when the save is refused', async () => {
    api.update.mockRejectedValue({ response: { status: 400 } });
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-week'));
    await userEvent.selectOptions(await screen.findByTestId('routine-editor-hour'), '6');
    await userEvent.click(screen.getByTestId('routine-editor-save'));
    expect(await screen.findByTestId('routine-editor-save-failed')).toHaveTextContent(tr(ROUTINE_KEYS.saveFailed));
    expect(screen.getByTestId('routine-editor')).toBeInTheDocument();
  });

  it('draws for a built-in only the fields its controls allow, and says it cannot be deleted', async () => {
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-brief'));
    const sheet = await screen.findByTestId('routine-editor');
    expect(within(sheet).getByTestId('routine-editor-hour')).toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-day-mon')).not.toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-instruction')).not.toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-name')).not.toBeInTheDocument();
    expect(within(sheet).queryByTestId('routine-editor-delete')).not.toBeInTheDocument();
    expect(within(sheet).getByTestId('routine-editor-built-in')).toHaveTextContent(tr(ROUTINE_KEYS.builtIn));
    expect(within(sheet).getByTestId('routine-editor-brief-more')).toHaveTextContent(tr(ROUTINE_KEYS.briefMore));
  });

  it('shows who a coach’s routine is about as words, never a field, with the hint that it reads what athletes share', async () => {
    const alex = routine({
      id: 'r-alex',
      scope: 'athlete',
      subject: { athlete_user_id: 'u-alex', name: 'Alex Tremblay' },
      title: 'Alex’s week',
    });
    api.list.mockResolvedValue(listOf([checkIn, alex, routine()]));
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-alex'));
    const sheet = await screen.findByTestId('routine-editor');
    const about = within(sheet).getByTestId('routine-editor-about');
    expect(about).toHaveTextContent(tr(ROUTINE_KEYS.aboutAthlete, { name: 'Alex Tremblay' }));
    expect(within(about).queryByRole('textbox')).not.toBeInTheDocument();
    expect(within(about).queryByRole('combobox')).not.toBeInTheDocument();
    const bounds = { min: 10, max: 500 };
    expect(sheet).toHaveTextContent(tr(ROUTINE_KEYS.coachInstructionHint, bounds));
    await userEvent.click(within(sheet).getByTestId('routine-editor-cancel'));

    // A routine about its owner carries no such line, and keeps its own hint.
    await userEvent.click(screen.getByTestId('routine-edit-r-week'));
    const own = await screen.findByTestId('routine-editor');
    expect(within(own).queryByTestId('routine-editor-about')).not.toBeInTheDocument();
    expect(own).toHaveTextContent(tr(ROUTINE_KEYS.instructionHint, bounds));
  });

  it('deletes a user-built routine only once confirmed', async () => {
    api.remove.mockResolvedValue({ removed: true, routine: null });
    renderSection();
    await userEvent.click(await screen.findByTestId('routine-edit-r-week'));
    await userEvent.click(await screen.findByTestId('routine-editor-delete'));
    expect(api.remove).not.toHaveBeenCalled();
    const dialog = await screen.findByRole('heading', { name: tr(ROUTINE_KEYS.deleteTitle, { title: 'Sunday week review' }) });
    expect(dialog).toBeInTheDocument();
    api.list.mockResolvedValue(listOf([checkIn, brief]));
    await userEvent.click(screen.getByRole('button', { name: tr('common.delete') }));
    expect(api.remove).toHaveBeenCalledWith('r-week');
    await waitFor(() => expect(screen.queryByTestId('routine-r-week')).not.toBeInTheDocument());
    expect(screen.queryByTestId('routine-editor')).not.toBeInTheDocument();
  });
});

describe('RoutinesSettings — the check-in choice', () => {
  const select = () => screen.getByRole('combobox', { name: tr('settings.selectCheckIn') });

  it('offers the four cadences and shows the one stored', async () => {
    renderSection();
    await waitFor(() => expect(select()).toBeEnabled());
    expect(select()).toHaveValue('three_per_week');
    expect(within(select()).getAllByRole('option').map((option) => option.getAttribute('value'))).toEqual([
      'daily',
      'three_per_week',
      'weekly',
      'off',
    ]);
    expect(screen.getByTestId('routine-state-check-in')).toHaveTextContent(tr(ROUTINE_KEYS.stateActive));
  });

  it('shows an athlete who never chose as off, with no routine behind the row', async () => {
    api.getCheckIn.mockResolvedValue({ cadence: null });
    api.list.mockResolvedValue(listOf([]));
    renderSection();
    await waitFor(() => expect(select()).toBeEnabled());
    expect(select()).toHaveValue('off');
    expect(screen.getByTestId('routine-state-check-in')).toHaveTextContent(tr(ROUTINE_KEYS.stateOff));
    expect(screen.queryByTestId('routine-last-run-check-in')).not.toBeInTheDocument();
  });

  it('stores a choice and reads the list again', async () => {
    api.getCheckIn.mockResolvedValue({ cadence: 'off' });
    api.updateCheckIn.mockResolvedValue({ cadence: 'daily' });
    renderSection();
    await waitFor(() => expect(select()).toBeEnabled());
    await screen.findByTestId('routine-r-week');
    await userEvent.selectOptions(select(), 'daily');
    expect(api.updateCheckIn).toHaveBeenCalledWith('daily');
    await waitFor(() => expect(select()).toHaveValue('daily'));
    await waitFor(() => expect(api.list).toHaveBeenCalledTimes(2));
  });

  it('says so when a choice could not be saved, and keeps what the server holds', async () => {
    api.getCheckIn.mockResolvedValue({ cadence: 'weekly' });
    api.updateCheckIn.mockRejectedValue(new Error('offline'));
    renderSection();
    await waitFor(() => expect(select()).toBeEnabled());
    await userEvent.selectOptions(select(), 'daily');
    expect(await screen.findByText(tr('settings.checkInSaveFailed'))).toBeInTheDocument();
    await waitFor(() => expect(select()).toHaveValue('weekly'));
  });
});

describe('RoutinesSettings — the reactions choice', () => {
  const select = () => screen.getByRole('combobox', { name: tr(REACTION_KEYS.select) });

  it('sits right after the check-in, with its name and what it does', async () => {
    renderSection();
    const row = screen.getByTestId('reactions-settings');
    expect(within(row).getByRole('heading', { level: 3 })).toHaveTextContent(tr(REACTION_KEYS.name));
    expect(row).toHaveTextContent(tr(REACTION_KEYS.about));
    expect(screen.getByTestId('check-in-settings').nextElementSibling).toBe(row);
    await waitFor(() => expect(select()).toBeEnabled());
  });

  it('offers every activity, key sessions and off, and shows key sessions for an athlete who chose nothing', async () => {
    renderSection();
    await waitFor(() => expect(select()).toBeEnabled());
    expect(select()).toHaveValue('key');
    expect(within(select()).getAllByRole('option').map((option) => option.getAttribute('value'))).toEqual([
      'every',
      'key',
      'off',
    ]);
    expect(within(select()).getAllByRole('option').map((option) => option.textContent)).toEqual([
      tr('settings.reactionsEvery'),
      tr('settings.reactionsKey'),
      tr('settings.reactionsOff'),
    ]);
    expect(screen.getByTestId('routine-state-reactions')).toHaveTextContent(tr(ROUTINE_KEYS.stateActive));
  });

  it('is disabled until the server answers', () => {
    api.getReactionPreferences.mockImplementation(() => new Promise<ReactionPreferences>(() => {}));
    renderSection();
    expect(select()).toBeDisabled();
    expect(screen.queryByTestId('routine-state-reactions')).not.toBeInTheDocument();
  });

  it('stores a choice', async () => {
    api.updateReactionPreferences.mockResolvedValue({ reactions: 'every' });
    renderSection();
    await waitFor(() => expect(select()).toBeEnabled());
    await userEvent.selectOptions(select(), 'every');
    expect(api.updateReactionPreferences).toHaveBeenCalledWith('every');
    await waitFor(() => expect(select()).toHaveValue('every'));
    expect(screen.queryByText(tr(REACTION_KEYS.saveFailed))).not.toBeInTheDocument();
  });

  it('shows a stored off as off', async () => {
    api.getReactionPreferences.mockResolvedValue({ reactions: 'off' });
    renderSection();
    await waitFor(() => expect(select()).toBeEnabled());
    expect(select()).toHaveValue('off');
    expect(screen.getByTestId('routine-state-reactions')).toHaveTextContent(tr(ROUTINE_KEYS.stateOff));
  });

  it('says so when a choice could not be saved, and keeps what the server holds', async () => {
    api.getReactionPreferences.mockResolvedValue({ reactions: 'every' });
    api.updateReactionPreferences.mockRejectedValue(new Error('offline'));
    renderSection();
    await waitFor(() => expect(select()).toBeEnabled());
    await userEvent.selectOptions(select(), 'off');
    expect(await screen.findByText(tr(REACTION_KEYS.saveFailed))).toBeInTheDocument();
    await waitFor(() => expect(select()).toHaveValue('every'));
  });
});

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the session editor on the athlete's own plan — writes through the own plan, an idea or a sport to open an add on, « Jour » to move or pick a date,
// ABOUTME: a past or proposed session read only, and refusals: a moved session closes and re-reads, a rolled-over day re-reads and stays (carnet#1843)

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { PlanDay, SessionPreviewRequest } from '@pierre/shared-types';
import { ownDateChoices, sessionExpect, sportLabel } from '@pierre/ui-logic';
import { ToastProvider } from '../../ui';
import SessionEditorSheet from '../SessionEditorSheet';
import type { OwnEditorOpening } from '../../plan/types';
import { CATALOGUE, fortnight, ownRead, previewFor } from '../../plan/__tests__/panelFixtures';

// The own-plan API the editor writes through on the Plan tab, and the coach's
// chat API beside it, which an own editor must never reach.
const api = vi.hoisted(() => ({
  getOwnFamilies: vi.fn(),
  previewOwnSession: vi.fn(),
  saveOwnHandDay: vi.fn(),
  saveOwnDay: vi.fn(),
  addOwnSession: vi.fn(),
  moveOwnSession: vi.fn(),
  coach: vi.fn(),
}));

vi.mock('../../../services/api', () => ({
  ownPlanApi: {
    getOwnFamilies: (...a: unknown[]) => api.getOwnFamilies(...a),
    previewOwnSession: (...a: unknown[]) => api.previewOwnSession(...a),
    saveOwnHandDay: (...a: unknown[]) => api.saveOwnHandDay(...a),
    saveOwnDay: (...a: unknown[]) => api.saveOwnDay(...a),
    addOwnSession: (...a: unknown[]) => api.addOwnSession(...a),
    moveOwnSession: (...a: unknown[]) => api.moveOwnSession(...a),
  },
  chatApi: new Proxy({}, { get: () => (...a: unknown[]) => api.coach(...a) }),
}));

const { weeks } = fortnight();
const dayOf = (date: string) => weeks.flatMap((week) => week.days).find((day) => day.date === date)!;
/** Friday's long ride, the date's one entry. */
const LONG_RIDE: PlanDay = dayOf('2026-11-27').entries[0];

function refusal(status: number, reason: string) {
  return Object.assign(new Error(`Request failed with status code ${status}`), {
    response: { status, data: { error: 'refused', message: reason, details: { reason } } },
  });
}

function editOn(day: PlanDay, extra: Partial<OwnEditorOpening> = {}): OwnEditorOpening {
  return { mode: 'edit', day, entries: dayOf(day.date).entries, ...extra };
}

function addOn(date: string, extra: Partial<OwnEditorOpening> = {}): OwnEditorOpening {
  const { entries } = dayOf(date);
  return { mode: 'add', day: entries[0] ?? { date, sport: 'ride', workout: '', intensity: '', rest: false, position: 0 }, entries, ...extra };
}

function renderEditor(opening: OwnEditorOpening) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
  const onClose = vi.fn();
  const dates = ownDateChoices(weeks, opening.mode === 'edit' ? opening.day.date : undefined);
  render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <SessionEditorSheet own opening={opening} dates={dates} onClose={onClose} />
      </ToastProvider>
    </QueryClientProvider>,
  );
  const editor = within(screen.getByTestId('session-editor'));
  return { editor, onClose, invalidate };
}

const rereadOwnPlan = (invalidate: ReturnType<typeof vi.spyOn>) =>
  invalidate.mock.calls.some(([filters]) => JSON.stringify((filters as { queryKey: unknown }).queryKey) === JSON.stringify(QUERY_KEYS.ownPlan.reads));

describe('SessionEditorSheet on the own plan', () => {
  beforeEach(() => {
    api.getOwnFamilies.mockResolvedValue(CATALOGUE);
    api.previewOwnSession.mockImplementation((request: SessionPreviewRequest) => Promise.resolve(previewFor(request)));
    api.saveOwnHandDay.mockResolvedValue(ownRead());
    api.addOwnSession.mockResolvedValue(ownRead());
    api.moveOwnSession.mockResolvedValue(ownRead());
  });

  afterEach(() => vi.clearAllMocks());

  it('saves an edit to the athlete own plan, never to a coach draft', async () => {
    const user = userEvent.setup({ delay: null });
    const { editor, onClose } = renderEditor(editOn(LONG_RIDE));

    const title = editor.getByTestId('session-editor-workout');
    await user.clear(title);
    await user.type(title, 'Long ride, hilly');
    await user.click(editor.getByTestId('session-editor-save'));

    await waitFor(() => expect(api.saveOwnHandDay).toHaveBeenCalledTimes(1));
    const [date, position, day, expectArg, locale] = api.saveOwnHandDay.mock.calls[0];
    expect([date, position, locale]).toEqual(['2026-11-27', 0, 'en']);
    expect(day).toEqual(expect.objectContaining({ workout: 'Long ride, hilly', sport: 'ride' }));
    expect(expectArg).toEqual(sessionExpect(LONG_RIDE));
    expect(api.coach).not.toHaveBeenCalled();
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it('opens an idea on its family build, ready to add as it is', async () => {
    const user = userEvent.setup({ delay: null });
    const build = { family: 'endurance', preset: 'steady', sport: 'ride' as const, params: {} };
    const { editor } = renderEditor(addOn('2026-12-01', { build, origin: 'idea_edited' }));

    expect(await editor.findByTestId('session-editor-family')).toHaveValue('endurance');
    // The own plan has no draft to save into: the plain Save.
    expect(editor.getByTestId('session-editor-save')).toHaveTextContent(/^Save$/);
    expect(editor.getByTestId('session-editor-save')).toBeEnabled();
    await user.click(editor.getByTestId('session-editor-save'));

    await waitFor(() => expect(api.addOwnSession).toHaveBeenCalledTimes(1));
    // « Modifier avant d'ajouter » then Save: the add says it was an idea edited first.
    expect(api.addOwnSession).toHaveBeenCalledWith('2026-12-01', { build }, 'en', 'idea_edited');
  });

  it('adds a session the day sheet opened as the day sheet\'s', async () => {
    const user = userEvent.setup({ delay: null });
    const build = { family: 'endurance', preset: 'steady', sport: 'ride' as const, params: {} };
    const { editor } = renderEditor(addOn('2026-12-01', { build, origin: 'day_sheet' }));

    await user.click(await editor.findByTestId('session-editor-save'));
    await waitFor(() => expect(api.addOwnSession).toHaveBeenCalledWith('2026-12-01', { build }, 'en', 'day_sheet'));
  });

  it('opens a blank in the sport the day sheet picked', async () => {
    const { editor } = renderEditor(addOn('2026-11-29', { sport: 'swim' }));

    const chips = within(editor.getByRole('group', { name: 'Sport' }));
    expect(chips.getByRole('button', { name: sportLabel(i18n.t, 'swim') })).toHaveAttribute('aria-pressed', 'true');
  });

  it('adds on the day picked under « Jour », offering no full or proposed date', async () => {
    const user = userEvent.setup({ delay: null });
    const build = { family: 'endurance', preset: 'steady', sport: 'ride' as const, params: {} };
    const { editor } = renderEditor(addOn('2026-12-01', { build }));

    const day = editor.getByTestId('session-editor-date');
    expect(within(day).getByRole('option', { name: /Nov 28/ })).toBeDisabled();
    await user.selectOptions(day, '2026-11-30');
    await user.click(await editor.findByTestId('session-editor-save'));

    // An opening that names no origin adds with none.
    await waitFor(() => expect(api.addOwnSession).toHaveBeenCalledWith('2026-11-30', { build }, 'en', undefined));
    expect(editor.queryByTestId('session-editor-move')).toBeNull();
  });

  it('moves a session with « Jour », as it stands, then closes', async () => {
    const user = userEvent.setup({ delay: null });
    const { editor, onClose } = renderEditor(editOn(LONG_RIDE));

    expect(editor.queryByTestId('session-editor-move')).toBeNull();
    await user.selectOptions(editor.getByTestId('session-editor-date'), '2026-11-29');
    await user.click(editor.getByTestId('session-editor-move'));

    await waitFor(() => expect(api.moveOwnSession).toHaveBeenCalledTimes(1));
    // « Déplacer » is the editor's move.
    expect(api.moveOwnSession).toHaveBeenCalledWith('2026-11-27', 0, sessionExpect(LONG_RIDE), '2026-11-29', 'en', 'sheet');
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it('holds the move until the changes are saved', async () => {
    const user = userEvent.setup({ delay: null });
    const { editor } = renderEditor(editOn(LONG_RIDE));

    await user.type(editor.getByTestId('session-editor-workout'), ' and more');
    await user.selectOptions(editor.getByTestId('session-editor-date'), '2026-11-29');
    expect(editor.getByTestId('session-editor-move')).toBeDisabled();
    expect(api.moveOwnSession).not.toHaveBeenCalled();
  });

  it('opens a past session to read only', () => {
    const past = dayOf('2026-11-23').entries[0];
    const { editor } = renderEditor(editOn(past, { readOnly: true }));

    expect(editor.getByTestId('session-editor-read-only')).toBeDisabled();
    expect(editor.queryByTestId('session-editor-save')).toBeNull();
    expect(editor.queryByTestId('session-editor-remove')).toBeNull();
    expect(editor.queryByTestId('session-editor-date')).toBeNull();
    expect(editor.getByTestId('session-editor-cancel')).toHaveTextContent('Close');
  });

  it('reads a session a proposal holds, until the proposal is answered', () => {
    const proposed = dayOf('2026-11-28').entries[0];
    const { editor } = renderEditor(editOn(proposed));

    expect(editor.getByTestId('session-editor-read-only')).toBeDisabled();
    expect(editor.getByTestId('session-editor-proposal-locked')).toBeInTheDocument();
    expect(editor.queryByTestId('session-editor-save')).toBeNull();
  });

  it('closes and reads the plan again when the session moved under it', async () => {
    const user = userEvent.setup({ delay: null });
    api.saveOwnHandDay.mockRejectedValue(refusal(409, 'session_moved'));
    const { editor, onClose, invalidate } = renderEditor(editOn(LONG_RIDE));

    await user.type(editor.getByTestId('session-editor-workout'), ' x');
    await user.click(editor.getByTestId('session-editor-save'));

    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    expect(rereadOwnPlan(invalidate)).toBe(true);
    expect(api.saveOwnHandDay).toHaveBeenCalledTimes(1);
  });

  it('reads the plan again and stays open when the day rolled over', async () => {
    const user = userEvent.setup({ delay: null });
    api.addOwnSession.mockRejectedValue(refusal(422, 'past_date'));
    const build = { family: 'endurance', preset: 'steady', sport: 'ride' as const, params: {} };
    const { editor, onClose, invalidate } = renderEditor(addOn('2026-12-01', { build }));

    await user.click(await editor.findByTestId('session-editor-save'));

    expect(await editor.findByTestId('session-editor-refusal')).toBeInTheDocument();
    expect(rereadOwnPlan(invalidate)).toBe(true);
    expect(onClose).not.toHaveBeenCalled();
  });

  describe('copy', () => {
    it('says a past day rolled over in the athlete own words', async () => {
      const user = userEvent.setup({ delay: null });
      api.addOwnSession.mockRejectedValue(refusal(422, 'past_date'));
      const build = { family: 'endurance', preset: 'steady', sport: 'ride' as const, params: {} };
      const { editor } = renderEditor(addOn('2026-12-01', { build }));

      await user.click(await editor.findByTestId('session-editor-save'));
      expect(await editor.findByTestId('session-editor-refusal')).toHaveTextContent(
        'That day has passed: pick today or later.',
      );
    });

    it('moves the session back from the toast', async () => {
      const user = userEvent.setup({ delay: null });
      const moved = ownRead();
      moved.live!.weeks[0].days = moved.live!.weeks[0].days.map((day) =>
        day.date === '2026-11-27' ? { ...day, date: '2026-11-29' } : day,
      );
      api.moveOwnSession.mockResolvedValueOnce(moved).mockResolvedValueOnce(ownRead());
      const { editor } = renderEditor(editOn(LONG_RIDE));

      await user.selectOptions(editor.getByTestId('session-editor-date'), '2026-11-29');
      await user.click(editor.getByTestId('session-editor-move'));
      await user.click(await screen.findByRole('button', { name: 'Undo' }));

      await waitFor(() => expect(api.moveOwnSession).toHaveBeenCalledTimes(2));
      expect(api.moveOwnSession).toHaveBeenLastCalledWith('2026-11-29', 0, sessionExpect(LONG_RIDE), '2026-11-27', 'en', 'undo');
    });

    it('moves back the session it moved, not whichever sits last on its new date', async () => {
      const user = userEvent.setup({ delay: null });
      const moved = ownRead();
      moved.live!.weeks[0].days = [
        ...moved.live!.weeks[0].days.map((day) => (day.date === '2026-11-27' ? { ...day, date: '2026-11-29' } : day)),
        { date: '2026-11-29', position: 1, sport: 'run', workout: 'Brick run', intensity: 'easy', rest: false },
      ];
      api.moveOwnSession.mockResolvedValueOnce(moved).mockResolvedValueOnce(ownRead());
      const { editor } = renderEditor(editOn(LONG_RIDE));

      await user.selectOptions(editor.getByTestId('session-editor-date'), '2026-11-29');
      await user.click(editor.getByTestId('session-editor-move'));
      await user.click(await screen.findByRole('button', { name: 'Undo' }));

      await waitFor(() => expect(api.moveOwnSession).toHaveBeenCalledTimes(2));
      expect(api.moveOwnSession).toHaveBeenLastCalledWith('2026-11-29', 0, sessionExpect(LONG_RIDE), '2026-11-27', 'en', 'undo');
    });
  });
});

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The ideas of the family catalogue, grouped by purpose — « Idées » beside the calendar and the day sheet's ideas for one sport
// ABOUTME: Each row lands on its own next free day, or on the day sheet's date; addOpening builds the editor's opening for a blank or an idea (carnet#1843)

import { useId, useMemo } from 'react';
import { useTranslation } from '@pierre/i18n';
import type { AddOrigin, FamilyCatalogueResponse, SessionSport } from '@pierre/shared-types';
import {
  PLAN_SELF_KEYS,
  ideaGroups,
  newSessionDay,
  nextFreeDay,
  ownDateChoices,
  presetOf,
  type AthleteHabits,
  type IdeaRow as Idea,
  type OwnCalendarWeek,
} from '@pierre/ui-logic';
import { IdeaRow } from './IdeaRow';
import type { OwnEditorOpening } from './types';

/**
 * The editor's opening for a session added on `date`: the date's entries
 * from the calendar, a blank after them, the idea's build or the sport the
 * Plan tab picked, and where the add was opened from.
 */
export function addOpening(
  weeks: readonly OwnCalendarWeek[],
  date: string,
  start: Pick<OwnEditorOpening, 'build' | 'sport' | 'origin'>,
): OwnEditorOpening {
  const entries = weeks.flatMap((week) => week.days).find((day) => day.date === date)?.entries ?? [];
  return { mode: 'add', day: entries[0] ?? newSessionDay(date, entries), entries, ...start };
}

interface IdeasListProps {
  catalogue: FamilyCatalogueResponse;
  /** Only this sport's ideas; `null` for every sport. */
  sport: SessionSport | null;
  weeks: readonly OwnCalendarWeek[];
  habits: AthleteHabits;
  /** The day sheet's date: every row adds on it, with no date menu. Absent, each row offers its next free day and « ▾ ». */
  date?: string;
  /** What the list says when the sport has no idea. */
  emptyLine: string;
  onOpenEditor: (opening: OwnEditorOpening) => void;
  /** Called once an idea is on the calendar. */
  onAdded?: () => void;
  /** At `lg`, rows can be dragged onto a date. */
  draggable: boolean;
}

/** The ideas, one group per purpose in the catalogue's order, each group a heading over its rows. */
export function IdeasList({
  catalogue,
  sport,
  weeks,
  habits,
  date,
  emptyLine,
  onOpenEditor,
  onAdded,
  draggable,
}: IdeasListProps) {
  const { t } = useTranslation();
  const hintId = useId();
  const groups = useMemo(() => ideaGroups(catalogue, sport), [catalogue, sport]);
  const open = useMemo(() => ownDateChoices(weeks).filter((choice) => choice.available), [weeks]);
  const today = weeks.flatMap((week) => week.days).find((day) => day.timing === 'today')?.date ?? null;

  if (groups.length === 0) {
    return (
      <p className="py-3 text-sm text-on-surface-variant" data-testid="plan-ideas-empty">
        {emptyLine}
      </p>
    );
  }

  const rowDate = (idea: Idea): string | null => date ?? nextFreeDay(weeks, habits, idea.sport) ?? open[0]?.date ?? null;
  const titleOf = (idea: Idea): string => presetOf(catalogue, idea.build)?.name ?? idea.family.name;
  // A row's « Ajouter » is an Idées row's, or the day sheet's when the list is on its date.
  const rowOrigin: AddOrigin = date === undefined ? 'idea' : 'day_sheet';

  return (
    <div className="space-y-4" aria-describedby={draggable ? hintId : undefined} data-testid="plan-ideas">
      {draggable && (
        <p id={hintId} className="sr-only">
          {t(PLAN_SELF_KEYS.drag.ideaHint)}
        </p>
      )}
      {groups.map((group, index) => {
        const headingId = `${hintId}-group-${index}`;
        return (
          <section key={group.label ?? 'other'} aria-labelledby={headingId}>
            <h3 id={headingId} className="m-0 text-sm font-semibold text-on-surface">
              {group.label ?? t(PLAN_SELF_KEYS.ideas.otherPurpose)}
            </h3>
            <ul className="m-0 mt-1 list-none p-0">
              {group.rows.map((idea) => (
                <IdeaRow
                  key={`${idea.family.slug}-${idea.sport}`}
                  idea={idea}
                  title={titleOf(idea)}
                  date={rowDate(idea)}
                  choices={date === undefined ? open : undefined}
                  previewDate={today}
                  onEditFirst={(on) =>
                    onOpenEditor(addOpening(weeks, on, { build: idea.build, origin: 'idea_edited' }))
                  }
                  origin={rowOrigin}
                  onAdded={onAdded}
                  draggable={draggable}
                />
              ))}
            </ul>
          </section>
        );
      })}
    </div>
  );
}

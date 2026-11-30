// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The send review's dates — what goes to the calendar on each, before → after — and « Remplacer » on a date the athlete changed on the calendar itself
// ABOUTME: A date edited on the calendar is left alone, out of N, until it is replaced; the server's review says which (carnet#1843)

import { ArrowRight } from 'lucide-react';
import { useTranslation, type TFunction } from '@pierre/i18n';
import type { PendingSendEntry, PlannedCalendarEntry } from '@pierre/shared-types';
import { formatDuration } from '@pierre/domain-utils';
import { PLAN_SELF_KEYS, ROW_DATE, formatCivilDate, type ReviewRow } from '@pierre/ui-logic';
import { Switch } from '../ui';
import { PlanStatus } from './PlanStatus';

/** A calendar entry as the review names it: « Sortie longue · 2 h 30 min », a week note by what it is. */
function entryText(entry: PlannedCalendarEntry | null, t: TFunction): string | null {
  if (entry === null) return null;
  const name = entry.kind === 'week_note' ? t(PLAN_SELF_KEYS.review.weekNote) : entry.name;
  if (entry.duration_seconds === undefined) return name;
  return `${name} · ${formatDuration(t, Math.round(entry.duration_seconds / 60) * 60)}`;
}

/** One entry of a date: its change word, then what the calendar holds now and what it will hold. */
function EntryLine({ entry }: { entry: PendingSendEntry }) {
  const { t } = useTranslation();
  const before = entryText(entry.before, t);
  const after = entryText(entry.after, t);
  return (
    <li className="flex min-w-0 flex-col gap-0.5">
      <span className="text-xs font-semibold text-on-surface-variant">
        {t(PLAN_SELF_KEYS.review.change[entry.change])}
      </span>
      <span aria-hidden="true" className="flex min-w-0 flex-wrap items-center gap-x-1.5 text-sm text-on-surface">
        {before !== null && <s className="min-w-0 break-words text-outline">{before}</s>}
        {before !== null && after !== null && (
          <ArrowRight className="h-3.5 w-3.5 shrink-0 text-outline" aria-hidden="true" />
        )}
        {after !== null && <span className="min-w-0 break-words">{after}</span>}
      </span>
      <span className="sr-only">
        {t(PLAN_SELF_KEYS.review.beforeAfter, {
          before: before ?? t(PLAN_SELF_KEYS.review.nothing),
          after: after ?? t(PLAN_SELF_KEYS.review.nothing),
        })}
      </span>
    </li>
  );
}

interface ReviewDateProps {
  row: ReviewRow;
  destination: string;
  replaced: boolean;
  onToggle: (date: string) => void;
}

/** One date of the review: its entries, and on a date edited on the calendar, why it is held and « Remplacer ». */
function ReviewDate({ row, destination, replaced, onToggle }: ReviewDateProps) {
  const { t, language } = useTranslation();
  const date = formatCivilDate(row.date, language, ROW_DATE);
  return (
    <li
      className="flex min-w-0 flex-col gap-2 border-t ghost-border-faint py-3 first:border-t-0"
      data-testid={`plan-review-row-${row.date}`}
    >
      <h3 className="m-0 font-mono text-sm text-on-surface">{date}</h3>
      <ul className="m-0 flex list-none flex-col gap-2 p-0">
        {row.entries.map((entry) => (
          <EntryLine
            key={`${entry.kind}-${entry.after?.external_id ?? entry.before?.external_id ?? entry.change}`}
            entry={entry}
          />
        ))}
      </ul>
      {row.editedOnProvider && (
        <div className="flex min-w-0 items-start justify-between gap-3 rounded-md border ghost-border px-3 py-2">
          <div className="flex min-w-0 flex-col gap-0.5">
            <PlanStatus
              tone="edited"
              word={t(PLAN_SELF_KEYS.review.editedOnProvider, { destination })}
              className="text-xs font-semibold text-on-surface"
              wrap
            />
            <p className="m-0 text-xs text-on-surface-variant">
              {t(PLAN_SELF_KEYS.review.editedHint, { destination })}
            </p>
          </div>
          <span className="flex shrink-0 items-center gap-2 text-xs font-medium text-on-surface">
            <span aria-hidden="true">{t(PLAN_SELF_KEYS.review.replace)}</span>
            <span className="touch-target inline-flex items-center justify-center">
              <Switch
                checked={replaced}
                onChange={() => onToggle(row.date)}
                label={t(PLAN_SELF_KEYS.review.replaceLabel, {
                  destination,
                  date,
                })}
                data-testid={`plan-review-replace-${row.date}`}
              />
            </span>
          </span>
        </div>
      )}
    </li>
  );
}

interface SendReviewRowsProps {
  rows: ReviewRow[];
  /** The calendar's name, as each held date names it. */
  destination: string;
  /** The held dates the athlete chose to overwrite. */
  replace: ReadonlySet<string>;
  onToggle: (date: string) => void;
}

/** The review's dates, ascending, each with what goes to the calendar on it. */
export function SendReviewRows({ rows, destination, replace, onToggle }: SendReviewRowsProps) {
  return (
    <ul className="m-0 flex list-none flex-col p-0" data-testid="plan-review-rows">
      {rows.map((row) => (
        <ReviewDate
          key={row.date}
          row={row}
          destination={destination}
          replaced={replace.has(row.date)}
          onToggle={onToggle}
        />
      ))}
    </ul>
  );
}

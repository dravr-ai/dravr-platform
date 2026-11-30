// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: One idea of « Idées » — a family's format in one sport, its targets on the athlete's anchors, « Ajouter le {date} ▾ » and « Modifier avant d'ajouter »
// ABOUTME: Its preview is asked only once the row is on screen; at lg the row is a drag source onto the calendar (carnet#1843)

import { useEffect, useRef, useState } from 'react';
import { ChevronDown, GripVertical, Plus } from 'lucide-react';
import { useTranslation } from '@pierre/i18n';
import type { AddOrigin } from '@pierre/shared-types';
import {
  PLAN_SELF_KEYS,
  ROW_DATE,
  formatCivilDate,
  ideaTargetLine,
  sportLabel,
  type IdeaRow as Idea,
  type OwnDateChoice,
} from '@pierre/ui-logic';
import { useAddOwnSession, useIdeaPreview } from '../../hooks/useOwnPlan';
import { useSuccessToast } from '../ui';
import { useDragSource } from './planDrag';
import { useWriteRefused } from './useWriteRefused';

/** Whether the element has come on screen once; a browser with no observer counts every row as on screen. */
function useSeen(): [React.RefObject<HTMLLIElement | null>, boolean] {
  const ref = useRef<HTMLLIElement | null>(null);
  const [seen, setSeen] = useState(() => typeof IntersectionObserver === 'undefined');
  useEffect(() => {
    const element = ref.current;
    if (seen || element === null) return;
    const observer = new IntersectionObserver((records) => {
      if (records.some((record) => record.isIntersecting)) setSeen(true);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [seen]);
  return [ref, seen];
}

/** The text-button look of the row's actions: ink, no fill, the 44px floor under `lg`. */
const INK_ACTION =
  'inline-flex items-center gap-1 rounded text-sm font-medium transition-colors focus-ring touch-target disabled:cursor-not-allowed disabled:opacity-50';

interface IdeaRowProps {
  idea: Idea;
  /** The format's name, else the family's: what the row, the toast and a drag name. */
  title: string;
  /** The date « Ajouter » lands on: the day sheet's, or the row's default; `null` when the fortnight has no room. */
  date: string | null;
  /**
   * The open dates « ▾ » offers instead of the default; absent in the day
   * sheet, whose date is fixed — its button then reads « Ajouter ».
   */
  choices?: readonly OwnDateChoice[];
  /** The date the preview is measured for when the row has none. */
  previewDate: string | null;
  onEditFirst: (date: string) => void;
  /** Where « Ajouter » adds from, for the add's telemetry: an Idées row (`idea`) or the day sheet (`day_sheet`). */
  origin: AddOrigin;
  /** Called once the idea is on the calendar. */
  onAdded?: () => void;
  /** At `lg`, the row can be dragged onto a date. */
  draggable: boolean;
}

export function IdeaRow({
  idea,
  title,
  date,
  choices,
  previewDate,
  onEditFirst,
  origin,
  onAdded,
  draggable,
}: IdeaRowProps) {
  const { t, language } = useTranslation();
  const showSuccess = useSuccessToast();
  const refused = useWriteRefused();
  const add = useAddOwnSession(language);
  const [ref, seen] = useSeen();
  const [picked, setPicked] = useState<string | null>(null);
  const target = picked ?? date;
  const measuredOn = target ?? previewDate;
  const preview = useIdeaPreview(measuredOn ?? '', idea.build, language, seen && measuredOn !== null);
  const drag = useDragSource(draggable ? { kind: 'idea', build: idea.build, title } : null);
  const slug = `${idea.family.slug}-${idea.sport}`;
  const named = (day: string) => formatCivilDate(day, language, ROW_DATE);

  const meta = [sportLabel(t, idea.sport), preview.data ? ideaTargetLine(preview.data, t) : null].filter(
    (part): part is string => part !== null,
  );

  const onAdd = async () => {
    if (target === null) return;
    try {
      await add.mutateAsync({ date: target, session: { build: idea.build }, origin });
      showSuccess(t(PLAN_SELF_KEYS.ideas.added, { session: title, date: named(target) }));
      setPicked(null);
      onAdded?.();
    } catch (error) {
      refused(error, t(PLAN_SELF_KEYS.ideas.addFailed), target);
    }
  };

  return (
    <li
      ref={ref}
      draggable={drag.draggable}
      onDragStart={drag.onDragStart}
      onDragEnd={drag.onDragEnd}
      className={`border-t ghost-border-faint py-2 first:border-t-0 ${drag.draggable ? 'cursor-grab active:cursor-grabbing' : ''}`}
      data-testid={`plan-idea-${slug}`}
    >
      <div className="flex items-start gap-1.5">
        {drag.draggable && <GripVertical className="mt-0.5 h-4 w-4 shrink-0 text-outline-variant" aria-hidden="true" />}
        <div className="min-w-0 flex-1">
          <p className="text-sm font-medium text-on-surface">{title}</p>
          <p className="text-xs text-on-surface-variant" data-testid={`plan-idea-meta-${slug}`}>
            {meta.join(' · ')}
          </p>
        </div>
      </div>
      <div className={`mt-0.5 flex flex-wrap items-center gap-x-4 ${drag.draggable ? 'pl-[22px]' : ''}`}>
        {target === null ? (
          <p className="py-1 text-xs text-on-surface-variant" data-testid={`plan-idea-no-day-${slug}`}>
            {t(PLAN_SELF_KEYS.ideas.noFreeDay)}
          </p>
        ) : (
          <span className="inline-flex items-center">
            <button
              type="button"
              onClick={() => void onAdd()}
              disabled={add.isPending}
              aria-busy={add.isPending || undefined}
              className={`${INK_ACTION} text-primary hover:text-primary-hover`}
              data-testid={`plan-idea-add-${slug}`}
            >
              <Plus className="h-4 w-4 shrink-0" aria-hidden="true" />
              {choices ? t(PLAN_SELF_KEYS.ideas.addOn, { date: named(target) }) : t('common.add')}
            </button>
            {choices && choices.length > 0 && (
              <span className="relative inline-flex touch-target items-center justify-center rounded text-primary transition-colors hover:text-primary-hover focus-within:ring-2 focus-within:ring-primary">
                <ChevronDown className="h-4 w-4" aria-hidden="true" />
                {/* A native select laid invisibly over the « ▾ »: the phone's own
                    picker and the keyboard's own list. It is never drawn as a
                    field, so the ui Select's underline has nothing to style. */}
                {/* eslint-disable-next-line no-restricted-syntax */}
                <select
                  aria-label={t(PLAN_SELF_KEYS.ideas.pickDay, { session: title })}
                  value={target}
                  onChange={(event) => setPicked(event.target.value)}
                  className="absolute inset-0 h-full w-full cursor-pointer appearance-none opacity-0"
                  data-testid={`plan-idea-pick-${slug}`}
                >
                  {!choices.some((choice) => choice.date === target) && <option value={target}>{named(target)}</option>}
                  {choices.map((choice) => (
                    <option key={choice.date} value={choice.date}>
                      {choice.today ? t(PLAN_SELF_KEYS.editor.todayOption, { date: named(choice.date) }) : named(choice.date)}
                    </option>
                  ))}
                </select>
              </span>
            )}
          </span>
        )}
        <button
          type="button"
          onClick={() => target !== null && onEditFirst(target)}
          disabled={target === null}
          aria-haspopup="dialog"
          className={`${INK_ACTION} text-on-surface-variant hover:text-on-surface`}
          data-testid={`plan-idea-edit-${slug}`}
        >
          {t(PLAN_SELF_KEYS.ideas.editFirst)}
        </button>
      </div>
    </li>
  );
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: « Une séance pour {date} » — the sheet a date's « + » opens below lg: the usual sport's ideas to add on that date, or a blank session
// ABOUTME: The page mounts it while it is open; adding closes it, « Écrire ma propre séance » hands the editor its opening (carnet#1843)

import { useId, useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import type { SessionSport } from '@pierre/shared-types';
import {
  PLAN_SELF_KEYS,
  ROW_DATE,
  SESSION_EDITOR_KEYS,
  formatCivilDate,
  ideaSports,
  sportLabel,
  usualSport,
} from '@pierre/ui-logic';
import { useIsMobile } from '../../hooks/useBreakpoint';
import { useOwnFamilies } from '../../hooks/useOwnPlan';
import { Button, Chip, EmptyState, Sheet } from '../ui';
import { IdeasList, addOpening } from './IdeasList';
import type { DaySessionSheetProps } from './types';

/**
 * The date's sheet: the sports a family is written for as chips, the one
 * the athlete usually does that weekday picked, that sport's ideas with
 * « Ajouter » on the date, and « Écrire ma propre séance » in that sport.
 */
export default function DaySessionSheet({ date, weeks, habits, onOpenEditor, onClose }: DaySessionSheetProps) {
  const { t, language } = useTranslation();
  const isMobile = useIsMobile();
  const chipsId = useId();
  const families = useOwnFamilies(language, true);
  const catalogue = families.data;
  const sports = catalogue ? ideaSports(catalogue) : [];
  const usual = usualSport(habits, date);
  const [picked, setPicked] = useState<SessionSport | null>(null);
  // The usual sport opens the sheet when a family is written for it; else the first that has one.
  const sport = picked ?? sports.find((own) => own === usual) ?? sports[0] ?? null;

  const writeOwn = () => {
    onOpenEditor(addOpening(weeks, date, { sport: sport ?? usual ?? undefined, origin: 'day_sheet' }));
    onClose();
  };

  let body: React.ReactNode;
  if (families.isError) {
    body = (
      <EmptyState
        action={{ label: t('common.retry'), onClick: () => void families.refetch() }}
        data-testid="plan-day-failed"
      >
        {t(SESSION_EDITOR_KEYS.loadFailed)}
      </EmptyState>
    );
  } else if (catalogue === undefined) {
    body = (
      <p role="status" className="py-3 text-sm text-on-surface-variant" data-testid="plan-day-loading">
        {t(SESSION_EDITOR_KEYS.loading)}
      </p>
    );
  } else {
    body = (
      <>
        {sports.length > 1 && (
          <div role="group" aria-labelledby={chipsId} className="mb-3 flex flex-wrap gap-2">
            <span id={chipsId} className="sr-only">
              {t(PLAN_SELF_KEYS.ideas.filter)}
            </span>
            {sports.map((own) => (
              <Chip
                key={own}
                selected={own === sport}
                onClick={() => setPicked(own)}
                data-testid={`plan-day-sport-${own}`}
              >
                {sportLabel(t, own)}
              </Chip>
            ))}
          </div>
        )}
        <IdeasList
          catalogue={catalogue}
          sport={sport}
          weeks={weeks}
          habits={habits}
          date={date}
          emptyLine={t(PLAN_SELF_KEYS.day.noIdeas)}
          onOpenEditor={onOpenEditor}
          onAdded={onClose}
          draggable={false}
        />
      </>
    );
  }

  return (
    <Sheet
      side={isMobile ? 'bottom' : 'right'}
      width="lg"
      title={t(PLAN_SELF_KEYS.day.title, { date: formatCivilDate(date, language, ROW_DATE) })}
      onClose={onClose}
      data-testid="plan-day-sheet"
    >
      <div className="px-4 pb-6 pt-1">
        {body}
        <Button
          variant="outline"
          className="mt-4 w-full"
          onClick={writeOwn}
          aria-haspopup="dialog"
          data-testid="plan-day-write-own"
        >
          {t(PLAN_SELF_KEYS.ideas.writeOwn)}
        </Button>
      </div>
    </Sheet>
  );
}

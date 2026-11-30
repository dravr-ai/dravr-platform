// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: « Idées » — sessions from the evidence-backed families, written on the athlete's anchors, to add to a day, edit first, or drag at lg
// ABOUTME: With no anchor yet the ideas read in zones and RPE; « Écrire ma propre séance » opens a blank on the next free day (carnet#1843)

import { useState } from 'react';
import { useTranslation, type TFunction } from '@pierre/i18n';
import { PHYSIOLOGY_ANCHOR_LABEL_KEY } from '@pierre/shared-constants';
import type { PhysiologyResponse, SessionSport, SportAnchorName, SportFamily } from '@pierre/shared-types';
import { formatList } from '@pierre/chat-utils';
import {
  PLAN_SELF_KEYS,
  SESSION_EDITOR_KEYS,
  ideaSports,
  nextFreeDay,
  ownDateChoices,
  sportLabel,
  usualSport,
} from '@pierre/ui-logic';
import { useOwnFamilies } from '../../hooks/useOwnPlan';
import { Button, EmptyState, Tabs } from '../ui';
import { IdeasList, addOpening } from './IdeasList';
import type { AthleteHabits, OwnCalendarWeek, OwnEditorOpening } from './types';

/**
 * The anchor the intro names for each sport family, most telling first: the
 * one a family's ideas are written on when the athlete holds several.
 */
const NAMED_ANCHOR: Record<SportFamily, readonly SportAnchorName[]> = {
  ride: ['ftp', 'critical_power', 'map', 'threshold_heart_rate'],
  run: ['threshold_speed', 'critical_speed', 'vvo2max', 'threshold_heart_rate'],
  swim: ['critical_speed', 'threshold_speed', 'threshold_heart_rate'],
};

/** « FTP 248 W, Allure seuil 4:35 /km »: one anchor per family the athlete holds one in; `null` with none. */
function anchorsLine(anchors: PhysiologyResponse | undefined, t: TFunction, language: string): string | null {
  const named = (anchors?.sports ?? []).flatMap((family) => {
    const anchor = NAMED_ANCHOR[family.sport]
      .map((name) => family.anchors.find((held) => held.anchor === name))
      .find((held) => held !== undefined);
    return anchor === undefined
      ? []
      : [t(PLAN_SELF_KEYS.ideas.anchor, { anchor: t(PHYSIOLOGY_ANCHOR_LABEL_KEY[anchor.anchor]), value: anchor.value_text })];
  });
  return named.length === 0 ? null : formatList(named, language);
}

interface IdeasTabProps {
  weeks: readonly OwnCalendarWeek[];
  habits: AthleteHabits;
  anchors: PhysiologyResponse | undefined;
  onOpenEditor: (opening: OwnEditorOpening) => void;
  /** At `lg`, rows can be dragged onto the calendar. */
  draggable: boolean;
}

/** The sport filter's « every sport » tab. */
const ALL = 'all';

export function IdeasTab({ weeks, habits, anchors, onOpenEditor, draggable }: IdeasTabProps) {
  const { t, language } = useTranslation();
  const families = useOwnFamilies(language, true);
  const [sport, setSport] = useState<SessionSport | null>(null);
  const catalogue = families.data;
  const line = anchorsLine(anchors, t, language);

  // « Écrire ma propre séance » opens on the next free day, else the first with room, in the sport usual for it.
  const writeOn = nextFreeDay(weeks, habits) ?? ownDateChoices(weeks).find((choice) => choice.available)?.date ?? null;
  const writeOwn = () => {
    if (writeOn === null) return;
    onOpenEditor(addOpening(weeks, writeOn, { sport: sport ?? usualSport(habits, writeOn) ?? undefined }));
  };

  let body: React.ReactNode;
  if (families.isError) {
    body = (
      <EmptyState
        action={{ label: t('common.retry'), onClick: () => void families.refetch() }}
        data-testid="plan-ideas-failed"
      >
        {t(SESSION_EDITOR_KEYS.loadFailed)}
      </EmptyState>
    );
  } else if (catalogue === undefined) {
    body = (
      <p role="status" className="py-3 text-sm text-on-surface-variant" data-testid="plan-ideas-loading">
        {t(SESSION_EDITOR_KEYS.loading)}
      </p>
    );
  } else {
    const sports = ideaSports(catalogue);
    body = (
      <>
        {sports.length > 1 && (
          <Tabs
            tabs={[
              { id: ALL, label: t('home.volume.allSports') },
              ...sports.map((id) => ({ id, label: sportLabel(t, id) })),
            ]}
            activeTab={sport ?? ALL}
            onChange={(id) => setSport(sports.find((own) => own === id) ?? null)}
            aria-label={t(PLAN_SELF_KEYS.ideas.filter)}
            className="mb-3"
          />
        )}
        <IdeasList
          catalogue={catalogue}
          sport={sport}
          weeks={weeks}
          habits={habits}
          emptyLine={t(PLAN_SELF_KEYS.editor.noFamilies)}
          onOpenEditor={onOpenEditor}
          draggable={draggable}
        />
      </>
    );
  }

  return (
    <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4" data-testid="plan-ideas-tab">
      <p className="m-0 mb-3 text-sm text-on-surface-variant" data-testid="plan-ideas-intro">
        {line === null ? t(PLAN_SELF_KEYS.ideas.noAnchors) : t(PLAN_SELF_KEYS.ideas.intro, { anchors: line })}
      </p>
      {body}
      <Button
        variant="outline"
        className="mt-4 w-full"
        onClick={writeOwn}
        disabled={writeOn === null}
        aria-haspopup="dialog"
        data-testid="plan-ideas-write-own"
      >
        {t(PLAN_SELF_KEYS.ideas.writeOwn)}
      </Button>
    </div>
  );
}

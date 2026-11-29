// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The own editor's « Jour » field — the fortnight's dates from today, a full or proposed one listed but not offered — to move a session or pick an add's date
// ABOUTME: A move keeps the session as it stands, so it waits until the editor's changes are saved; it is also the keyboard path for a drag (carnet#1843)

import { useId, useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import { PLAN_SELF_KEYS, ROW_DATE, formatCivilDate, type OwnDateChoice } from '@pierre/ui-logic';
import { Button, Select } from '../ui';

interface SessionEditorDateProps {
  /** `move`: the session is on the plan and moves on « Déplacer ». `add`: the pick is the date a new session is added on. */
  kind: 'move' | 'add';
  /** The date the session sits on, or the one it is to be added on, `YYYY-MM-DD`. */
  date: string;
  choices: readonly OwnDateChoice[];
  /** The editor holds changes a move would leave behind: « Déplacer » waits for them to be saved. */
  dirty: boolean;
  moving: boolean;
  onMove: (toDate: string) => void;
  onPick: (date: string) => void;
}

/**
 * « Jour »: a select over the dates a session can land on. A full date and
 * one a proposal holds are listed, disabled, so the athlete sees why it
 * cannot take the session. For a session on the plan, picking another date
 * offers « Déplacer au … »; for one being added, the pick is its date.
 */
export function SessionEditorDate({ kind, date, choices, dirty, moving, onMove, onPick }: SessionEditorDateProps) {
  const { t, language } = useTranslation();
  const lineId = useId();
  const [target, setTarget] = useState(date);
  const named = (day: string) => formatCivilDate(day, language, ROW_DATE);

  const listed = choices.some((choice) => choice.date === date)
    ? choices
    : [{ date, today: false, full: false, proposed: false, current: true, available: false }, ...choices];
  const options = listed.map((choice) => {
    let label = named(choice.date);
    if (choice.today) label = t(PLAN_SELF_KEYS.editor.todayOption, { date: label });
    if (choice.full && choice.date !== date) label = t(PLAN_SELF_KEYS.editor.dateFullOption, { date: label });
    else if (choice.proposed && choice.date !== date) label = `${label} · ${t('plan.workspace.proposed')}`;
    return { value: choice.date, label, disabled: choice.date !== date && (choice.full || choice.proposed) };
  });

  const moveTo = kind === 'move' && target !== date ? target : null;
  const line =
    kind !== 'move' ? null : dirty ? t(PLAN_SELF_KEYS.editor.saveBeforeMove) : t(PLAN_SELF_KEYS.editor.moveHint);

  return (
    <div className="space-y-2">
      <Select
        label={t(PLAN_SELF_KEYS.editor.date)}
        value={kind === 'move' ? target : date}
        options={options}
        aria-describedby={line ? lineId : undefined}
        onChange={(event) => {
          if (kind === 'add') onPick(event.target.value);
          else setTarget(event.target.value);
        }}
        className="touch-target"
        data-testid="session-editor-date"
      />
      {line && (
        <p id={lineId} className="text-xs text-on-surface-variant" data-testid="session-editor-move-hint">
          {line}
        </p>
      )}
      {moveTo !== null && (
        <Button
          variant="outline"
          disabled={dirty}
          loading={moving}
          aria-describedby={line ? lineId : undefined}
          onClick={() => onMove(moveTo)}
          data-testid="session-editor-move"
        >
          {t(PLAN_SELF_KEYS.editor.moveTo, { date: named(moveTo) })}
        </Button>
      )}
    </div>
  );
}

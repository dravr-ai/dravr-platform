// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The sheet that edits one routine — its days and hour or the activities it runs after, and for one built with the agent its name, what it does and whether it notifies (carnet#1793)
// ABOUTME: Only the fields the routine's controls allow are drawn; a built-in says it can be paused, never deleted, in place of a delete that would do something else
// ABOUTME: Who a coach's routine is about is shown and never edited: a routine keeps whom it is about (carnet#1886)
// ABOUTME: The unusual-break routine's delete says what it ends: Dravr stops reading its owner's pattern (carnet#1793)

import { useId, useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import type { RoutineItem, RoutineSport } from '@pierre/shared-types';
import {
  ROUTINE_DAYS,
  ROUTINE_EVENT_MINUTES_MAX,
  ROUTINE_EVENT_MINUTES_MIN,
  ROUTINE_HOURS,
  ROUTINE_INSTRUCTION_MAX,
  ROUTINE_INSTRUCTION_MIN,
  ROUTINE_KEYS,
  ROUTINE_SPORTS,
  ROUTINE_SPORT_NAME_KEY,
  ROUTINE_TITLE_MAX,
  briefHourLabel,
  collapseInstruction,
  isBaselineNudge,
  routineAboutWords,
  routineDeleteWords,
  routineDayName,
  routineDraft,
  routineDraftProblems,
  routineDraftUpdate,
  routineInstructionHintKey,
  routineTitle,
  withDay,
  type RoutineDraft,
} from '@pierre/ui-logic';
import { useIsMobile } from '../../hooks/useBreakpoint';
import { useRemoveRoutine, useUpdateRoutine } from '../../hooks/useRoutines';
import { Button, Chip, ConfirmDialog, Input, Select, Switch, Textarea, useErrorToast, useSuccessToast } from '../ui';
import { Sheet } from '../ui/Sheet';

/** The sport picker's value for "any sport": no sport is named so. */
const ANY_SPORT = 'any';

/** The hour picker's choices, 05:00 to 23:00. */
const HOUR_OPTIONS = ROUTINE_HOURS.map((hour) => ({ value: String(hour), label: briefHourLabel(hour) }));

/** A field group's label, at the interface size the fields' own labels use. */
const LABEL = 'm-0 mb-2 block text-sm font-medium text-on-surface-variant';

/**
 * One routine's settings. Unlike the brief's sheet, nothing saves as it is
 * changed: what a routine does is a sentence its owner writes, so the sheet
 * holds a draft and sends the fields that moved in one change.
 */
export default function RoutineEditor({ routine, onClose }: { routine: RoutineItem; onClose: () => void }) {
  const { t, language } = useTranslation();
  const isMobile = useIsMobile();
  const { update, isPending } = useUpdateRoutine();
  const { remove, isPending: isRemoving } = useRemoveRoutine();
  const showError = useErrorToast();
  const showSuccess = useSuccessToast();
  const [draft, setDraft] = useState<RoutineDraft>(() => routineDraft(routine));
  const [checked, setChecked] = useState(false);
  const [failed, setFailed] = useState(false);
  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const daysId = useId();
  const pushId = useId();
  const instructionErrorId = useId();

  const { controls } = routine;
  const title = routineTitle(t, routine);
  const who = routineAboutWords(t, routine);
  const problems = routineDraftProblems(routine, draft);
  const change = routineDraftUpdate(routine, draft);
  // A shortest activity that does not read is an edit too, though it is never sent: Save must stay
  // reachable so the sheet can say what is wrong with it.
  const dirty = Object.keys(change).length > 0 || problems.minRange;
  const length = [...collapseInstruction(draft.instruction)].length;
  const bounds = { min: ROUTINE_INSTRUCTION_MIN, max: ROUTINE_INSTRUCTION_MAX };
  const instructionRefused = checked && problems.instructionLength;
  const minutesBounds = { min: ROUTINE_EVENT_MINUTES_MIN, max: ROUTINE_EVENT_MINUTES_MAX };
  const sportOptions = [
    { value: ANY_SPORT, label: t(ROUTINE_KEYS.anySport) },
    ...ROUTINE_SPORTS.map((sport) => ({ value: sport, label: t(ROUTINE_SPORT_NAME_KEY[sport]) })),
  ];

  const edit = (patch: Partial<RoutineDraft>) => {
    setFailed(false);
    setDraft((current) => ({ ...current, ...patch }));
  };

  const save = () => {
    setChecked(true);
    if (problems.noDay || problems.minRange || problems.instructionLength) return;
    if (!dirty) return onClose();
    setFailed(false);
    update(routine.id, change).then(onClose, () => setFailed(true));
  };

  const confirmDelete = () => {
    remove(routine.id).then(
      () => {
        showSuccess(t(ROUTINE_KEYS.deleted));
        onClose();
      },
      () => {
        setConfirmingDelete(false);
        showError(t(ROUTINE_KEYS.deleteFailed));
      },
    );
  };

  return (
    <Sheet side={isMobile ? 'bottom' : 'right'} title={t(ROUTINE_KEYS.editorTitle)} onClose={onClose} data-testid="routine-editor">
      <form
        className="flex flex-col gap-6 px-4 pb-8 pt-1"
        noValidate
        onSubmit={(event) => {
          event.preventDefault();
          save();
        }}
      >
        {controls.instruction ? (
          <Input
            label={t(ROUTINE_KEYS.nameLabel)}
            value={draft.title}
            maxLength={ROUTINE_TITLE_MAX}
            onChange={(event) => edit({ title: event.target.value })}
            data-testid="routine-editor-name"
          />
        ) : (
          <p className="m-0 text-sm font-medium text-on-surface" data-testid="routine-editor-routine">
            {title}
          </p>
        )}

        {who !== null && (
          <div data-testid="routine-editor-about">
            <p className={LABEL}>{t(ROUTINE_KEYS.aboutLabel)}</p>
            <p className="m-0 break-words text-sm text-on-surface">{who}</p>
          </div>
        )}

        {controls.days && (
          <div role="group" aria-labelledby={daysId}>
            <p id={daysId} className={LABEL}>
              {t(ROUTINE_KEYS.daysLabel)}
            </p>
            {/* Seven equal columns: the week reads as one row at every sheet width, in every language. */}
            <div className="grid grid-cols-7 gap-1">
              {ROUTINE_DAYS.map((day) => {
                const selected = draft.days.includes(day);
                return (
                  <Chip
                    key={day}
                    shape="code"
                    className="min-w-0 px-0"
                    selected={selected}
                    aria-label={routineDayName(day, language, 'long')}
                    data-testid={`routine-editor-day-${day}`}
                    onClick={() => edit({ days: withDay(draft.days, day, !selected) })}
                  >
                    {routineDayName(day, language, 'short')}
                  </Chip>
                );
              })}
            </div>
            {checked && problems.noDay && (
              <p role="alert" className="m-0 mt-2 text-xs text-error" data-testid="routine-editor-no-day">
                {t(ROUTINE_KEYS.noDay)}
              </p>
            )}
          </div>
        )}

        {controls.hour && (
          <Select
            size="sm"
            label={t(ROUTINE_KEYS.hourLabel)}
            helpText={t(ROUTINE_KEYS.zone, { zone: routine.zone })}
            data-testid="routine-editor-hour"
            value={String(draft.hour)}
            onChange={(event) => edit({ hour: Number(event.target.value) })}
            options={HOUR_OPTIONS}
          />
        )}

        {controls.event && (
          <>
            <Select
              size="sm"
              label={t(ROUTINE_KEYS.sportLabel)}
              data-testid="routine-editor-sport"
              value={draft.sport ?? ANY_SPORT}
              onChange={(event) => {
                const sport = ROUTINE_SPORTS.find((known: RoutineSport) => known === event.target.value);
                edit({ sport: sport ?? null });
              }}
              options={sportOptions}
            />
            <Input
              label={t(ROUTINE_KEYS.minLabel)}
              inputMode="numeric"
              value={draft.minMinutes}
              maxLength={4}
              onChange={(event) => edit({ minMinutes: event.target.value })}
              error={checked && problems.minRange ? t(ROUTINE_KEYS.minRange, minutesBounds) : undefined}
              data-testid="routine-editor-min-minutes"
            />
          </>
        )}

        {controls.instruction && (
          <div>
            <Textarea
              label={t(ROUTINE_KEYS.instructionLabel)}
              rows={5}
              value={draft.instruction}
              onChange={(event) => edit({ instruction: event.target.value })}
              aria-invalid={instructionRefused ? true : undefined}
              aria-describedby={instructionRefused ? instructionErrorId : undefined}
              className={instructionRefused ? 'boreal-underline-input--error' : ''}
              helpText={t(routineInstructionHintKey(routine), bounds)}
              data-testid="routine-editor-instruction"
            />
            {instructionRefused && (
              <p id={instructionErrorId} role="alert" className="m-0 mt-1.5 text-xs text-error" data-testid="routine-editor-instruction-error">
                {t(ROUTINE_KEYS.instructionLength, bounds)}
              </p>
            )}
            <p
              className="m-0 mt-1 text-right font-mono text-xs tabular-nums text-outline"
              aria-hidden="true"
              data-testid="routine-editor-count"
            >
              {length}/{ROUTINE_INSTRUCTION_MAX}
            </p>
          </div>
        )}

        {controls.push && (
          <div className="flex min-h-12 items-center justify-between gap-4">
            <span id={pushId} className="text-sm text-on-surface">
              {t(ROUTINE_KEYS.pushLabel)}
            </span>
            <Switch checked={draft.push} onChange={(push) => edit({ push })} aria-labelledby={pushId} data-testid="routine-editor-push" />
          </div>
        )}

        {routine.kind === 'morning_brief' && (
          <p className="m-0 text-sm text-on-surface-variant" data-testid="routine-editor-brief-more">
            {t(ROUTINE_KEYS.briefMore)}
          </p>
        )}

        {failed && (
          <p role="alert" className="m-0 text-sm text-error" data-testid="routine-editor-save-failed">
            {t(ROUTINE_KEYS.saveFailed)}
          </p>
        )}

        <div className="flex items-center gap-2">
          <Button type="submit" size="sm" variant="primary" loading={isPending} disabled={!dirty} data-testid="routine-editor-save">
            {t('common.save')}
          </Button>
          <Button type="button" size="sm" variant="secondary" onClick={onClose} data-testid="routine-editor-cancel">
            {t('common.cancel')}
          </Button>
        </div>

        <div className="border-t ghost-border pt-5">
          {controls.delete ? (
            <Button
              type="button"
              size="sm"
              variant="danger-outline"
              onClick={() => setConfirmingDelete(true)}
              data-testid="routine-editor-delete"
            >
              {t(ROUTINE_KEYS.delete)}
            </Button>
          ) : (
            <p className="m-0 text-sm text-on-surface-variant" data-testid="routine-editor-built-in">
              {t(ROUTINE_KEYS.builtIn)}
            </p>
          )}
        </div>
      </form>

      <ConfirmDialog
        isOpen={confirmingDelete}
        onClose={() => setConfirmingDelete(false)}
        onConfirm={confirmDelete}
        // The unusual-break routine's own sentence asks the question and says what deleting ends.
        title={isBaselineNudge(routine) ? t(ROUTINE_KEYS.delete) : t(ROUTINE_KEYS.deleteTitle, { title })}
        message={routineDeleteWords(t, routine)}
        confirmLabel={t('common.delete')}
        cancelLabel={t('common.cancel')}
        variant="danger"
        isLoading={isRemoving}
      />
    </Sheet>
  );
}

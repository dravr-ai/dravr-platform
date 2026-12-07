// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Routines section of Settings — every routine a user has, built in or built with the agent: when it runs (on a schedule or after an activity), what it does, its last run, pause and edit (carnet#1793)
// ABOUTME: Routines are made in chat, so there is no create form; the check-in keeps its cadence choice here, the one writer of that row
// ABOUTME: Which workouts the agent reacts to when one syncs is chosen here too: every activity, key sessions only (the default) or off (carnet#2022)
// ABOUTME: A routine a human coach built says who it is about (an athlete by name, their roster), never what that athlete shares (carnet#1886)
// ABOUTME: The unusual-break routine is a consent: it is paused and deleted here, never resumed, and an athlete without one is pointed to their agent (carnet#1793)

import { useState } from 'react';
import { clsx } from 'clsx';
import { useTranslation } from '@pierre/i18n';
import {
  DEFAULT_REACTION_CHOICE,
  isCheckInCadence,
  isReactionChoice,
  type RoutineItem,
  type RoutineList,
} from '@pierre/shared-types';
import {
  CHECK_IN_OPTIONS,
  REACTION_KEYS,
  REACTION_OPTIONS,
  ROUTINE_BUILT_IN_ABOUT_KEY,
  ROUTINE_BUILT_IN_NAME_KEY,
  ROUTINE_KEYS,
  customRoutines,
  isBaselineNudge,
  isRoutineLimitRefusal,
  listIsCoachs,
  routineAbout,
  routineAboutWords,
  routineActiveCountWords,
  routineConsentNote,
  routineLastRunWords,
  routineTitle,
  routineWhenWords,
  routineZones,
} from '@pierre/ui-logic';
import { useCheckIn } from '../../hooks/useCheckIn';
import { useReactionPreferences } from '../../hooks/useReactionPreferences';
import { useRoutines, useUpdateRoutine } from '../../hooks/useRoutines';
import { Alert, Button, Section, Select, Switch, useErrorToast } from '../ui';
import RoutineEditor from './RoutineEditor';

/** One row's frame: a hairline above every row but the first, its words left and its controls right from `sm`. */
const ROW = 'flex flex-col gap-3 border-t ghost-border-faint py-4 first:border-t-0 first:pt-0 sm:flex-row sm:items-start sm:justify-between sm:gap-6';

/** A state as DESIGN.md "Status" draws it: an 8px dot beside the word that says it. */
function StateWord({ on, word, testId }: { on: boolean; word: string; testId: string }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-xs text-on-surface-variant" data-testid={testId} data-on={on}>
      <span aria-hidden="true" className={clsx('h-2 w-2 rounded-full', on ? 'bg-success' : 'bg-outline-variant')} />
      {word}
    </span>
  );
}

/**
 * The check-in: its cadence is the one setting that owns when it runs and
 * whether it runs at all, so its row carries that choice in place of a pause
 * and an edit. It is drawn for an athlete who never chose one too, since
 * this is where one is chosen.
 */
function CheckInRow({ routine, now }: { routine: RoutineItem | undefined; now: number }) {
  const { t, language } = useTranslation();
  const checkIn = useCheckIn();
  const preference = checkIn.preference;
  const cadence = preference?.cadence ?? 'off';
  const on = cadence !== 'off';
  const name = t(ROUTINE_BUILT_IN_NAME_KEY.check_in);

  return (
    <li className={ROW} data-testid="check-in-settings" data-kind="check_in">
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5">
          <h3 className="m-0 font-sans text-sm font-medium tracking-normal text-on-surface">{name}</h3>
          {preference !== null && (
            <StateWord on={on} word={t(on ? ROUTINE_KEYS.stateActive : ROUTINE_KEYS.stateOff)} testId="routine-state-check-in" />
          )}
        </div>
        <p className="m-0 mt-1 max-w-prose text-sm text-on-surface-variant">{t(ROUTINE_BUILT_IN_ABOUT_KEY.check_in)}</p>
        {on && routine !== undefined && (
          <p className="m-0 mt-1.5 text-xs text-outline" data-testid="routine-last-run-check-in">
            {routineLastRunWords(t, language, routine, now)}
          </p>
        )}
        {checkIn.saveFailed && (
          <p role="alert" className="m-0 mt-1.5 text-xs text-error">
            {t('settings.checkInSaveFailed')}
          </p>
        )}
      </div>
      <div className="w-full shrink-0 sm:w-80">
        <Select
          size="sm"
          data-testid="check-in-settings-select"
          value={cadence}
          onChange={(event) => {
            if (isCheckInCadence(event.target.value)) checkIn.update(event.target.value);
          }}
          aria-label={t('settings.selectCheckIn')}
          disabled={preference === null || checkIn.isUpdating}
          options={CHECK_IN_OPTIONS.map((option) => ({ value: option.value, label: t(option.labelKey) }))}
        />
      </div>
    </li>
  );
}

/**
 * Which of the athlete's workouts the agent reacts to when one syncs: every
 * activity, key sessions only, or none. The choice is the only control the
 * landing reaction has, so its row carries it in place of a pause and an
 * edit, and it is drawn whether or not a reaction ever ran.
 */
function ReactionsRow() {
  const { t } = useTranslation();
  const reactions = useReactionPreferences();
  const preferences = reactions.preferences;
  const choice = preferences?.reactions ?? DEFAULT_REACTION_CHOICE;
  const on = choice !== 'off';

  return (
    <li className={ROW} data-testid="reactions-settings">
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5">
          <h3 className="m-0 font-sans text-sm font-medium tracking-normal text-on-surface">{t(REACTION_KEYS.name)}</h3>
          {preferences !== null && (
            <StateWord on={on} word={t(on ? ROUTINE_KEYS.stateActive : ROUTINE_KEYS.stateOff)} testId="routine-state-reactions" />
          )}
        </div>
        <p className="m-0 mt-1 max-w-prose text-sm text-on-surface-variant">{t(REACTION_KEYS.about)}</p>
        {reactions.saveFailed && (
          <p role="alert" className="m-0 mt-1.5 text-xs text-error">
            {t(REACTION_KEYS.saveFailed)}
          </p>
        )}
      </div>
      <div className="w-full shrink-0 sm:w-80">
        <Select
          size="sm"
          data-testid="reactions-settings-select"
          value={choice}
          onChange={(event) => {
            if (isReactionChoice(event.target.value)) reactions.update(event.target.value);
          }}
          aria-label={t(REACTION_KEYS.select)}
          disabled={preferences === null || reactions.isUpdating}
          options={REACTION_OPTIONS.map((option) => ({ value: option.value, label: t(option.labelKey) }))}
        />
      </div>
    </li>
  );
}

/**
 * One routine: its name and state, when it runs, what it does and its last
 * run, with the switch that pauses or resumes it and the way into its sheet.
 * What it may do comes from the row's `controls`, never from its kind.
 */
function RoutineRow({
  routine,
  list,
  now,
  onEdit,
}: {
  routine: RoutineItem;
  list: RoutineList;
  now: number;
  onEdit: () => void;
}) {
  const { t, language } = useTranslation();
  const { update } = useUpdateRoutine();
  const showError = useErrorToast();
  const [atLimit, setAtLimit] = useState(false);
  const active = routine.state === 'active';
  const title = routineTitle(t, routine);
  const about = routineAbout(t, routine);
  const who = routineAboutWords(t, routine);
  const when = routineWhenWords(t, language, routine);
  const consentNote = routineConsentNote(t, routine);
  const { controls } = routine;
  // A paused unusual-break routine has no switch: turning it back on is a new consent, given in chat.
  const hasSwitch = active || controls.resume || !isBaselineNudge(routine);
  const canEdit = controls.days || controls.hour || controls.event || controls.instruction || controls.push || controls.delete;

  const toggle = (next: boolean) => {
    setAtLimit(false);
    update(routine.id, { paused: !next }).catch((error: unknown) => {
      if (next && isRoutineLimitRefusal(error)) setAtLimit(true);
      else showError(t(ROUTINE_KEYS.saveFailed));
    });
  };

  return (
    <li className={ROW} data-testid={`routine-${routine.id}`} data-kind={routine.kind} data-state={routine.state}>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5">
          <h3 className="m-0 break-words font-sans text-sm font-medium tracking-normal text-on-surface">{title}</h3>
          <StateWord
            on={active}
            word={t(active ? ROUTINE_KEYS.stateActive : ROUTINE_KEYS.statePaused)}
            testId={`routine-state-${routine.id}`}
          />
        </div>
        {who !== null && (
          <p
            className="m-0 mt-0.5 break-words text-sm text-on-surface-variant"
            data-testid={`routine-who-${routine.id}`}
            data-scope={routine.scope}
          >
            {who}
          </p>
        )}
        {when !== null && (
          <p
            className="m-0 mt-0.5 text-sm text-on-surface-variant"
            data-testid={`routine-schedule-${routine.id}`}
            data-trigger={routine.trigger}
          >
            {when}
          </p>
        )}
        {about !== null && (
          <p
            className={clsx('m-0 mt-1.5 max-w-prose break-words text-sm', routine.kind === 'custom' ? 'text-on-surface' : 'text-on-surface-variant')}
            data-testid={`routine-about-${routine.id}`}
          >
            {about}
          </p>
        )}
        {consentNote !== null && (
          <p
            className="m-0 mt-1.5 max-w-prose text-sm text-on-surface"
            data-testid={`routine-consent-note-${routine.id}`}
            data-standing-by={routine.standing_by}
          >
            {consentNote}
          </p>
        )}
        <p className="m-0 mt-1.5 text-xs text-outline" data-testid={`routine-last-run-${routine.id}`}>
          {routine.asks ? `${routineLastRunWords(t, language, routine, now)} · ${t(ROUTINE_KEYS.asks)}` : routineLastRunWords(t, language, routine, now)}
        </p>
        {atLimit && (
          <Alert tone="warning" role="alert" className="mt-3 text-sm" data-testid={`routine-limit-${routine.id}`}>
            {t(ROUTINE_KEYS.limitReached, { max: list.max_active_custom })}
          </Alert>
        )}
      </div>
      <div className="flex shrink-0 items-center justify-between gap-4 sm:justify-end">
        {canEdit && (
          <Button
            size="sm"
            variant="tertiary"
            aria-label={t(ROUTINE_KEYS.editLabel, { title })}
            aria-haspopup="dialog"
            data-testid={`routine-edit-${routine.id}`}
            onClick={onEdit}
          >
            {t('common.edit')}
          </Button>
        )}
        {hasSwitch && (
          <Switch
            checked={active}
            onChange={toggle}
            label={t(ROUTINE_KEYS.toggle, { title })}
            disabled={active ? !controls.pause : !controls.resume}
            data-testid={`routine-toggle-${routine.id}`}
          />
        )}
      </div>
    </li>
  );
}

/**
 * Every routine the user has. The check-in comes first and is always there,
 * then the choice of which workouts get a reaction; then the brief, for a
 * coach; then the ones built with the agent, with where the user stands
 * against the limit on active ones. A user with none
 * of their own is told how one is made: by asking in chat, and a coach that
 * one can be about their athletes.
 */
export default function RoutinesSettings() {
  const { t } = useTranslation();
  const { list, isLoading, isError, refetch } = useRoutines();
  const [editing, setEditing] = useState<string | null>(null);
  // One clock for the whole list, read when it is drawn: "today" must not differ between two rows.
  const [now] = useState(() => Date.now());

  const routines = list?.routines ?? [];
  const checkIn = routines.find((routine) => routine.kind === 'check_in');
  const rows = routines.filter((routine) => routine.kind !== 'check_in');
  const custom = list === undefined ? [] : customRoutines(list);
  // A zone is what an hour is read on: a list of routines that run after an activity names none.
  const zones = routineZones(routines.filter((routine) => routine.trigger === 'schedule'));
  const edited = routines.find((routine) => routine.id === editing);

  return (
    <Section
      title={t(ROUTINE_KEYS.title)}
      description={t(ROUTINE_KEYS.description)}
      data-testid="routines-settings"
      actions={
        list !== undefined && custom.length > 0 ? (
          <span className="text-xs text-outline" data-testid="routines-active-count">
            {routineActiveCountWords(t, list)}
          </span>
        ) : undefined
      }
    >
      <ul className="m-0 list-none p-0" data-testid="routines-list">
        <CheckInRow routine={checkIn} now={now} />
        <ReactionsRow />
        {list !== undefined &&
          rows.map((routine) => (
            <RoutineRow key={routine.id} routine={routine} list={list} now={now} onEdit={() => setEditing(routine.id)} />
          ))}
      </ul>

      {isLoading && (
        <p className="m-0 border-t ghost-border-faint pt-4 text-sm text-on-surface-variant" data-testid="routines-loading">
          {t(ROUTINE_KEYS.loading)}
        </p>
      )}

      {isError && list === undefined && (
        <p className="m-0 border-t ghost-border-faint pt-4 text-sm text-on-surface" role="alert" data-testid="routines-error">
          {t(ROUTINE_KEYS.loadFailed)}{' '}
          <button
            type="button"
            onClick={refetch}
            className="rounded font-medium text-primary hover:underline focus-ring-visible"
            data-testid="routines-retry"
          >
            {t(ROUTINE_KEYS.retry)}
          </button>
        </p>
      )}

      {list !== undefined && custom.length === 0 && (
        <p className="m-0 max-w-prose border-t ghost-border-faint py-4 text-sm text-on-surface-variant" data-testid="routines-empty">
          {t(ROUTINE_KEYS.empty)}{' '}
          {listIsCoachs(list) && <span data-testid="routines-empty-coach">{t(ROUTINE_KEYS.emptyCoach)} </span>}
          <a href="#home" className="rounded font-medium text-primary hover:underline focus-ring-visible" data-testid="routines-empty-link">
            {t(ROUTINE_KEYS.emptyLink)}
          </a>
        </p>
      )}

      {list?.baseline_available === true && (
        <p className="m-0 max-w-prose border-t ghost-border-faint py-4 text-sm text-on-surface-variant" data-testid="routines-baseline-pointer">
          {t(ROUTINE_KEYS.baselinePointer)}
        </p>
      )}

      {zones.length > 0 && (
        <p className="m-0 border-t ghost-border-faint pt-3 text-xs text-outline" data-testid="routines-zone">
          {t(ROUTINE_KEYS.zone, { zone: zones.join(', ') })}
        </p>
      )}

      {edited !== undefined && <RoutineEditor routine={edited} onClose={() => setEditing(null)} />}
    </Section>
  );
}

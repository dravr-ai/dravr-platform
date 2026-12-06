// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The "Credit Dravr on my workouts" switch in Connections settings — on until the athlete turns it off
// ABOUTME: Writes the server-side preference every writer of a provider workout reads before adding " · Dravr" (carnet#2019)

import { useTranslation } from '@pierre/i18n';
import { DEFAULT_WORKOUT_PREFERENCES } from '@pierre/shared-types';
import { Switch } from '../ui';
import { useWorkoutPreferences } from '../../hooks/useWorkoutPreferences';

/**
 * Whether Dravr credits itself in the names of the workouts it writes to the
 * athlete's provider calendar. Rendered only while the `dravr_workout_credit`
 * flag is on for the account; the caller decides that.
 */
export default function WorkoutCreditSettings() {
  const { t } = useTranslation();
  const workout = useWorkoutPreferences();
  const prefs = workout.preferences;
  const creditDravr = prefs?.credit_dravr ?? DEFAULT_WORKOUT_PREFERENCES.credit_dravr;

  return (
    <div
      className="mt-5 pt-5 border-t ghost-border-faint flex items-start justify-between gap-4"
      data-testid="workout-credit-settings"
    >
      <div className="min-w-0">
        <p className="font-medium text-on-surface">{t('settings.workoutCredit')}</p>
        <p className="text-sm text-on-surface-variant">{t('settings.workoutCreditDescription')}</p>
        {workout.saveFailed && (
          <p role="alert" className="mt-1 text-xs text-error">
            {t('settings.workoutCreditSaveFailed')}
          </p>
        )}
      </div>
      <Switch
        checked={creditDravr}
        onChange={(next) => workout.update({ credit_dravr: next })}
        label={t('settings.workoutCredit')}
        disabled={prefs === null || workout.isUpdating}
        data-testid="workout-credit-switch"
      />
    </div>
  );
}

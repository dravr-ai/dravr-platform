// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The web binding of the athlete's workout-preferences hook — the shared React Query hook over this client's athlete API
// ABOUTME: Whether Dravr credits itself in the names of the workouts it writes, switched in Connections settings (carnet#2019)

import { createWorkoutPreferencesHook } from '@pierre/ui-logic';
import { athleteApi } from '../services/api';

/**
 * The athlete's workout preferences. The API is reached when a read or write
 * runs, so importing it touches no client.
 */
export const useWorkoutPreferences = createWorkoutPreferencesHook({
  getWorkoutPreferences: () => athleteApi.getWorkoutPreferences(),
  updateWorkoutPreferences: (change) => athleteApi.updateWorkoutPreferences(change),
});

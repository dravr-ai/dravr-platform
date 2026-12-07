// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The web binding of the athlete's reaction-preferences hook — the shared React Query hook over this client's athlete API
// ABOUTME: Which of the athlete's workouts the agent reacts to when one syncs, chosen in Routines settings (carnet#2022)

import { createReactionPreferencesHook } from '@pierre/ui-logic';
import { athleteApi } from '../services/api';

/**
 * The athlete's reaction choice. The API is reached when a read or write
 * runs, so importing it touches no client.
 */
export const useReactionPreferences = createReactionPreferencesHook({
  getReactionPreferences: () => athleteApi.getReactionPreferences(),
  updateReactionPreferences: (reactions) => athleteApi.updateReactionPreferences(reactions),
});

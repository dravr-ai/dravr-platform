// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The web binding of a user's routines — the shared ui-logic hooks over this client's routines API (carnet#1793)
// ABOUTME: The list is read once and patched before a change lands; a refused change rolls back and rejects, so the row can say why

import { createRoutinesHooks } from '@pierre/ui-logic';
import { routinesApi } from '../services/api';

/**
 * The routines hooks over the web client's routines API. The definitions
 * live in `@pierre/ui-logic`, one for web and mobile; the API is reached when
 * a hook runs, so importing this touches no client.
 */
export const { useRoutines, useUpdateRoutine, useRemoveRoutine } = createRoutinesHooks({
  list: () => routinesApi.list(),
  update: (routineId, update) => routinesApi.update(routineId, update),
  remove: (routineId) => routinesApi.remove(routineId),
});

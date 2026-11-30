// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The web client's binding of the athlete's own Plan tab hooks — the read, « Idées », the day writes, the proposals, « Envoyer », the history, the thread
// ABOUTME: The hooks live in @pierre/ui-logic, one definition for every client (carnet#1843)

import { createOwnPlanHooks } from '@pierre/ui-logic';
import { ownPlanApi } from '../services/api';

/**
 * The Plan tab's hooks over the web own-plan API. The API is reached when a
 * hook calls it, so importing this touches no client.
 */
export const {
  useOwnPlan,
  useOwnFamilies,
  useOwnSessionPreview,
  useIdeaPreview,
  useOwnPlanHistory,
  useAddOwnSession,
  useSaveOwnDay,
  useSaveOwnHandDay,
  useRestoreOwnDay,
  useSetOwnCall,
  useRemoveOwnSession,
  useMoveOwnSession,
  useAcceptOwnProposal,
  useRefuseOwnProposal,
  useOwnPlanReread,
  useSendReview,
  useSendOwnPlan,
  useOwnPlanThread,
} = createOwnPlanHooks({
  ownPlanApi: {
    getOwnPlan: (locale) => ownPlanApi.getOwnPlan(locale),
    getOwnFamilies: (locale) => ownPlanApi.getOwnFamilies(locale),
    previewOwnSession: (request, locale) => ownPlanApi.previewOwnSession(request, locale),
    getOwnPlanHistory: (query) => ownPlanApi.getOwnPlanHistory(query),
    addOwnSession: (date, session, locale, origin) => ownPlanApi.addOwnSession(date, session, locale, origin),
    saveOwnDay: (date, position, build, expect, locale) => ownPlanApi.saveOwnDay(date, position, build, expect, locale),
    saveOwnHandDay: (date, position, day, expect, locale) =>
      ownPlanApi.saveOwnHandDay(date, position, day, expect, locale),
    restoreOwnDay: (date, position, expect, locale) => ownPlanApi.restoreOwnDay(date, position, expect, locale),
    setOwnCall: (date, position, on, expect, locale) => ownPlanApi.setOwnCall(date, position, on, expect, locale),
    removeOwnDay: (date, position, expect, locale) => ownPlanApi.removeOwnDay(date, position, expect, locale),
    moveOwnSession: (date, position, expect, toDate, locale, origin) =>
      ownPlanApi.moveOwnSession(date, position, expect, toDate, locale, origin),
    acceptOwnProposal: (date, locale) => ownPlanApi.acceptOwnProposal(date, locale),
    refuseOwnProposal: (date, locale) => ownPlanApi.refuseOwnProposal(date, locale),
    reviewOwnSend: () => ownPlanApi.reviewOwnSend(),
    sendOwnPlan: (request) => ownPlanApi.sendOwnPlan(request),
    openOwnPlanThread: () => ownPlanApi.openOwnPlanThread(),
  },
});

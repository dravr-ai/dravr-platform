// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Historique tab of the athlete's own plan — each change worded « when · who · what », the athlete as « Toi », their agent by its name
// ABOUTME: What changed is the server's history; the kinds only an own plan records (a move, an accepted proposal, a save asked for, a send) get their own words (carnet#1843)

import type { OwnPlanChangeEvent, OwnPlanChangeKind } from '@pierre/shared-types';
import { PLAN_SELF_KEYS } from './ownPlanKeys';
import { historyLine, type PlanHistoryLine, type PlanHistoryWords } from './planWorkspace';

/**
 * The words of each kind of change on the athlete's own plan: the coach
 * history's for the kinds both record, the athlete's own call as « C'est mon
 * choix », and the own plan's words for the rest — an agent's change made
 * unasked is a proposal here, not a coach's draft.
 */
const OWN_CHANGE_KIND_KEY: Record<OwnPlanChangeKind, string> = {
  day_edit: 'plan.workspace.history.dayEdit',
  day_add: 'plan.workspace.history.dayAdd',
  day_remove: 'plan.workspace.history.dayRemove',
  day_restore: 'plan.workspace.history.dayRestore',
  date_revert: 'plan.workspace.history.dateRevert',
  coach_call: PLAN_SELF_KEYS.check.keep,
  agent_draft: PLAN_SELF_KEYS.history.agentProposal,
  publish: 'plan.workspace.history.publish',
  discard: 'plan.workspace.history.discard',
  day_move: PLAN_SELF_KEYS.history.dayMove,
  proposal_accept: PLAN_SELF_KEYS.history.proposalAccept,
  agent_save: PLAN_SELF_KEYS.history.agentSave,
  send: PLAN_SELF_KEYS.history.send,
};

/**
 * One change as the athlete's Historique tab lists it: the time for a
 * change of the reader's today, the short date for an older one; « Toi »
 * for the athlete, the agent's name for the agent; what changed, then its
 * first dates — « mer. 25 nov. » — with the rest counted.
 */
export function ownPlanHistoryLine(event: OwnPlanChangeEvent, words: PlanHistoryWords): PlanHistoryLine {
  const who = event.source === 'athlete' ? words.t('chat.senderYou') : words.agentName;
  return historyLine(event, who, words.t(OWN_CHANGE_KIND_KEY[event.kind]), words);
}

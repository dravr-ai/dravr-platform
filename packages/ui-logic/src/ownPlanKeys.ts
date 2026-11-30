// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The catalogue keys of the athlete's own Plan tab (contremaitre `strings/`, `plan.self`), one table both clients read
// ABOUTME: Keys reached through this table escape the literal-`t()` key check, so a unit test pins each in all five locales (carnet#1843)

import type { CountKeys } from '@pierre/chat-utils';
import type { PendingSendChange, SendFailureReason } from '@pierre/shared-types';

/**
 * Every `plan.self.*` key the Plan tab reads, and the one line under
 * `humanCoach` that names the athlete's human coach. Plurals are the
 * `…One` / `…N` pairs `countKey` picks between.
 */
export const PLAN_SELF_KEYS = {
  /** « Mon plan » — the page heading. */
  title: 'plan.self.title',
  noGoal: 'plan.self.noGoal',
  /** « Ajouter une course » — no route sets the goal race, so it hands the ask to the agent. */
  addRace: 'plan.self.addRace',
  /** The composer draft « Ajouter une course » puts in the Dravr tab. */
  addRaceDraft: 'plan.self.addRaceDraft',
  /** The line over a plan the athlete started by adding sessions, with no race yet. */
  planStart: 'plan.self.planStart',
  loadFailed: 'plan.self.loadFailed',
  emptyIntro: 'plan.self.emptyIntro',
  /** No anchors and no history yet: the ideas are written in zones and RPE. */
  firstVisit: 'plan.self.firstVisit',
  /** « Demander à {{agent}} de bâtir un plan ». */
  buildWithDravr: 'plan.self.buildWithDravr',
  /** What that button sends to the agent. */
  buildWithDravrMessage: 'plan.self.buildWithDravrMessage',
  /** The side panel's name, and its sheet's title below `lg`. */
  panel: 'plan.self.panel',
  tabs: {
    ideas: 'plan.self.tabs.ideas',
  },
  send: {
    /** « {{destination}} attend {{count}} changements ». */
    waiting: { one: 'plan.self.send.waitingOne', many: 'plan.self.send.waitingN' } satisfies CountKeys,
    upToDate: 'plan.self.send.upToDate',
    /** The screen-reader form of `upToDate`, naming the calendar. */
    upToDateLong: 'plan.self.send.upToDateLong',
    /** « Envoyer sur {{destination}} ({{count}}) ». */
    button: 'plan.self.send.button',
    /** « Envoyer ({{count}}) » — the phone's send bar. */
    buttonShort: 'plan.self.send.buttonShort',
    choose: 'plan.self.send.choose',
    chooseCalendar: 'plan.self.send.chooseCalendar',
    useCalendar: 'plan.self.send.useCalendar',
    noProvider: 'plan.self.send.noProvider',
    connect: 'plan.self.send.connect',
    tenantDisabled: 'plan.self.send.tenantDisabled',
    refused: 'plan.self.send.refused',
    /** The athlete's calendar is written by their human coach, through the coach's link. */
    coachManaged: 'humanCoach.ownPlan.coachManaged',
  },
  review: {
    title: 'plan.self.review.title',
    intro: 'plan.self.review.intro',
    loading: 'plan.self.review.loading',
    failed: 'plan.self.review.failed',
    empty: 'plan.self.review.empty',
    /** A row entry's change word: « Nouvelle », « Modifiée », « Retirée ». */
    change: {
      create: 'plan.self.review.create',
      update: 'plan.self.review.update',
      withdraw: 'plan.self.review.withdraw',
    } satisfies Record<PendingSendChange, string>,
    beforeAfter: 'plan.self.review.beforeAfter',
    nothing: 'plan.self.review.nothing',
    weekNote: 'plan.self.review.weekNote',
    editedOnProvider: 'plan.self.review.editedOnProvider',
    editedHint: 'plan.self.review.editedHint',
    replace: 'plan.self.review.replace',
    replaceLabel: 'plan.self.review.replaceLabel',
    sending: 'plan.self.review.sending',
    sent: { one: 'plan.self.review.sentOne', many: 'plan.self.review.sentN' } satisfies CountKeys,
    skipped: { one: 'plan.self.review.skippedOne', many: 'plan.self.review.skippedN' } satisfies CountKeys,
    failedDates: { one: 'plan.self.review.failedOne', many: 'plan.self.review.failedN' } satisfies CountKeys,
    /** Why one date did not go, by the send's failure reason. */
    reason: {
      provider_refused: 'plan.self.review.reason.provider_refused',
      provider_unreachable: 'plan.self.review.reason.provider_unreachable',
      internal: 'plan.self.review.reason.internal',
    } satisfies Record<SendFailureReason, string>,
    retryHint: 'plan.self.review.retryHint',
  },
  /** The check inside the send review: sessions resting on convention, « C'est mon choix ». */
  check: {
    title: 'plan.self.check.title',
    convention: 'plan.self.check.convention',
    keep: 'plan.self.check.keep',
    keepHint: 'plan.self.check.keepHint',
    keepFailed: 'plan.self.check.keepFailed',
  },
  status: {
    /** « Faite · {{duration}} ». */
    doneFor: 'plan.self.status.doneFor',
    missed: 'plan.self.status.missed',
    offPlan: 'plan.self.status.offPlan',
    offPlanLabel: 'plan.self.status.offPlanLabel',
  },
  mark: {
    edited: 'plan.self.mark.edited',
    unsent: 'plan.self.mark.unsent',
  },
  undo: 'plan.self.undo',
  undoEdit: 'plan.self.undoEdit',
  undoAdd: 'plan.self.undoAdd',
  undoneEdit: 'plan.self.undoneEdit',
  undoneAdd: 'plan.self.undoneAdd',
  undoFailed: 'plan.self.undoFailed',
  /** « Voir {{session}}, {{date}} » — a past session, opened read-only. */
  viewSession: 'plan.self.viewSession',
  week: {
    planned: 'plan.self.week.planned',
    done: 'plan.self.week.done',
  },
  /** The current week's past dates folded into one row below `lg`. */
  fold: {
    done: { one: 'plan.self.fold.doneOne', many: 'plan.self.fold.doneN' } satisfies CountKeys,
    missed: { one: 'plan.self.fold.missedOne', many: 'plan.self.fold.missedN' } satisfies CountKeys,
    offPlan: { one: 'plan.self.fold.offPlanOne', many: 'plan.self.fold.offPlanN' } satisfies CountKeys,
    show: 'plan.self.fold.show',
    hide: 'plan.self.fold.hide',
  },
  accepted: 'plan.self.accepted',
  refused: 'plan.self.refused',
  acceptFailed: 'plan.self.acceptFailed',
  /** « Va avec le {{date}} » — the other date of a session the agent moves. */
  proposalPair: 'plan.self.proposalPair',
  /** A proposed date's sessions stay read-only until the proposal is answered. */
  proposalLocked: 'plan.self.proposalLocked',
  /** « était {{value}} » — what a proposed session replaces. */
  was: 'plan.self.was',
  pastDate: 'plan.self.pastDate',
  lastSession: 'plan.self.lastSession',
  drag: {
    dropHere: 'plan.self.drag.dropHere',
    over: 'plan.self.drag.over',
    blocked: 'plan.self.drag.blocked',
    hint: 'plan.self.drag.hint',
    ideaHint: 'plan.self.drag.ideaHint',
  },
  moved: 'plan.self.moved',
  moveFailed: 'plan.self.moveFailed',
  editor: {
    saved: 'plan.self.editor.saved',
    savedNoSend: 'plan.self.editor.savedNoSend',
    addedNote: 'plan.self.editor.addedNote',
    editedNote: 'plan.self.editor.editedNote',
    removeBody: 'plan.self.editor.removeBody',
    removed: 'plan.self.editor.removed',
    restored: 'plan.self.editor.restored',
    noFamilies: 'plan.self.editor.noFamilies',
    date: 'plan.self.editor.date',
    moveTo: 'plan.self.editor.moveTo',
    moveHint: 'plan.self.editor.moveHint',
    saveBeforeMove: 'plan.self.editor.saveBeforeMove',
    dateFullOption: 'plan.self.editor.dateFullOption',
    todayOption: 'plan.self.editor.todayOption',
  },
  day: {
    title: 'plan.self.day.title',
    noIdeas: 'plan.self.day.noIdeas',
  },
  ideas: {
    intro: 'plan.self.ideas.intro',
    anchor: 'plan.self.ideas.anchor',
    noAnchors: 'plan.self.ideas.noAnchors',
    /** « repère en attente · un test le fixerait » — an idea whose targets rest on no anchor. */
    anchorPending: 'plan.self.ideas.anchorPending',
    filter: 'plan.self.ideas.filter',
    addOn: 'plan.self.ideas.addOn',
    pickDay: 'plan.self.ideas.pickDay',
    editFirst: 'plan.self.ideas.editFirst',
    writeOwn: 'plan.self.ideas.writeOwn',
    added: 'plan.self.ideas.added',
    addFailed: 'plan.self.ideas.addFailed',
    noFreeDay: 'plan.self.ideas.noFreeDay',
    /** The heading of the families the catalogue names no purpose for. */
    otherPurpose: 'plan.self.ideas.otherPurpose',
  },
  dravr: {
    intro: 'plan.self.dravr.intro',
    openFailed: 'plan.self.dravr.openFailed',
    proposals: 'plan.self.dravr.proposals',
    proposedOn: 'plan.self.dravr.proposedOn',
    planUpdated: 'plan.self.dravr.planUpdated',
  },
  history: {
    intro: 'plan.self.history.intro',
    dayMove: 'plan.self.history.dayMove',
    proposalAccept: 'plan.self.history.proposalAccept',
    agentSave: 'plan.self.history.agentSave',
    agentProposal: 'plan.self.history.agentProposal',
    send: 'plan.self.history.send',
  },
} as const;

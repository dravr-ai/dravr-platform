// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The contracts the athlete's own Plan tab is built on — the page, the side panel, the day sheet, the editor's opening, a drag's payload
// ABOUTME: Every piece of the tab imports its shapes from here and its logic from @pierre/ui-logic, so the slices meet on one definition (carnet#1843)

import type { AddOrigin, OwnPlanResponse, PhysiologyResponse, SessionBuild, SessionExpect } from '@pierre/shared-types';
import type { AthleteHabits, OwnCalendarDay, OwnCalendarWeek, OwnDateChoice } from '@pierre/ui-logic';
import type { SessionEditorOpening } from '../chat/SessionEditorSheet';
import type { PendingComposerAction } from '../chat/types';

export type { AthleteHabits, OwnCalendarDay, OwnCalendarWeek, OwnDateChoice };

/** What the Plan page is handed by the Dashboard. */
export interface PlanPageProps {
  /** Go to another of the app's routes (`home`, `settings/connections`, …), as the Dashboard's hash router takes it. */
  onNavigate: (route: string) => void;
}

/** The side panel's tabs: « Idées », the agent's thread, « Historique ». */
export type PlanPanelTab = 'ideas' | 'dravr' | 'history';

/** What the session editor opens on from the Plan tab: a session, or a blank one after a date's sessions. */
export interface OwnEditorOpening extends SessionEditorOpening {
  /** A family build the editor opens on instead of the session's own — « Modifier avant d'ajouter » on an idea. */
  build?: SessionBuild;
  /** The sport a blank session opens on — the day sheet's chip. */
  sport?: string;
  /**
   * Where an add was opened from, which the add reports for its telemetry:
   * an idea's « Modifier avant d'ajouter » (`idea_edited`), or the day sheet
   * (`day_sheet`). Absent, the add names none.
   */
  origin?: AddOrigin;
  /** A past session, opened to read only (« Voir … »): nothing in the editor writes. */
  readOnly?: boolean;
}

/** What a drag carries across the calendar at `lg`: a session moved to another date, or an idea added on one. */
export type PlanDragPayload =
  | {
      kind: 'session';
      /** The date the session sits on now, `YYYY-MM-DD`. */
      date: string;
      /** Its place among its date's entries, as the move names it. */
      position: number;
      /** The session as the calendar showed it: a move whose position holds another is refused. */
      expect: SessionExpect;
      /** What the live region and the drag image name. */
      title: string;
    }
  | {
      kind: 'idea';
      /** The family build the add writes. */
      build: SessionBuild;
      title: string;
    };

/** The side panel, beside the calendar from `lg` and in a sheet below it. */
export interface PlanPanelProps {
  tab: PlanPanelTab;
  onTab: (tab: PlanPanelTab) => void;
  /** The plan read; `null` while it is read. */
  plan: OwnPlanResponse | null;
  /** The calendar's two weeks, for the date an idea lands on and the date menu. */
  weeks: OwnCalendarWeek[];
  habits: AthleteHabits;
  /** The athlete's anchors, named in the ideas' intro; `undefined` while read. */
  anchors: PhysiologyResponse | undefined;
  /** The name the athlete's agent goes by: the Dravr tab's label. */
  agentName: string;
  onOpenEditor: (opening: OwnEditorOpening) => void;
  /** Bring the calendar into view — on a phone, close the panel's sheet. */
  onShowCalendar: () => void;
  /** A message the Dravr tab's composer drafts or sends on opening (« Demander à Dravr de bâtir un plan »). */
  composerAction: PendingComposerAction | null;
  onComposerActionConsumed: () => void;
}

/** « Une séance pour {date} »: the sheet a date's « + » opens below `lg`. */
export interface DaySessionSheetProps {
  /** The date the session is added on, `YYYY-MM-DD`. */
  date: string;
  /** The calendar's two weeks, the date's entries among them. */
  weeks: OwnCalendarWeek[];
  habits: AthleteHabits;
  onOpenEditor: (opening: OwnEditorOpening) => void;
  onClose: () => void;
}

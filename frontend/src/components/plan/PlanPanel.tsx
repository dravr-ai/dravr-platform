// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Plan tab's side panel — « Idées », the agent's thread, « Historique » — beside the calendar from lg, in a sheet below it
// ABOUTME: PlanPanelOpeners is the row of buttons that opens it below lg; the page holds which tab and whether the sheet is open (carnet#1843)

import { History, Lightbulb, MessageSquare, type LucideIcon } from 'lucide-react';
import { useTranslation, type TFunction } from '@pierre/i18n';
import { PLAN_SELF_KEYS } from '@pierre/ui-logic';
import { useIsMobile } from '../../hooks/useBreakpoint';
import { Sheet, Tabs, type Tab } from '../ui';
import { DravrTab } from './DravrTab';
import { IdeasTab } from './IdeasTab';
import { OwnHistoryTab } from './OwnHistoryTab';
import type { PlanPanelProps, PlanPanelTab } from './types';

/** The id prefix the tabs and the panel body share. */
const PANEL_ID = 'plan-panel';

const TAB_ORDER: readonly PlanPanelTab[] = ['ideas', 'dravr', 'history'];

/** The panel's tabs in the reader's words: « Idées », the agent by its name, « Historique ». */
function tabLabel(t: TFunction, agentName: string, tab: PlanPanelTab): string {
  if (tab === 'ideas') return t(PLAN_SELF_KEYS.tabs.ideas);
  if (tab === 'dravr') return agentName;
  return t('home.personal.history');
}

/** How many proposals wait on the athlete: the agent's tab carries the count. */
function waitingCount(plan: PlanPanelProps['plan']): number | undefined {
  const count = plan?.proposals.length ?? 0;
  return count > 0 ? count : undefined;
}

/** Where the panel sits: beside the calendar (the default), or in a sheet the page mounts while it is open. */
export interface PlanPanelPlacement {
  /** Below `lg`: draw the panel in a sheet (bottom on a phone, right on a tablet) that this closes. */
  sheet?: { onClose: () => void };
}

/**
 * The panel the calendar keeps beside it from `lg` (an aside of 320px, 360
 * from `xl`) and the sheet below it. « Idées » holds the family catalogue's
 * sessions, draggable onto the calendar beside it; the agent's tab holds its
 * proposals and the athlete's plan thread; « Historique » lists the changes.
 */
export default function PlanPanel({
  tab,
  onTab,
  plan,
  weeks,
  habits,
  anchors,
  agentName,
  onOpenEditor,
  onShowCalendar,
  composerAction,
  onComposerActionConsumed,
  sheet,
}: PlanPanelProps & PlanPanelPlacement) {
  const { t } = useTranslation();
  const isMobile = useIsMobile();
  const tabs: (Tab & { id: PlanPanelTab })[] = TAB_ORDER.map((id) => ({
    id,
    label: tabLabel(t, agentName, id),
    badge: id === 'dravr' ? waitingCount(plan) : undefined,
  }));

  let body: React.ReactNode;
  if (tab === 'ideas') {
    body = (
      <IdeasTab weeks={weeks} habits={habits} anchors={anchors} onOpenEditor={onOpenEditor} draggable={sheet === undefined} />
    );
  } else if (tab === 'dravr') {
    body = (
      <DravrTab
        plan={plan}
        weeks={weeks}
        agentName={agentName}
        onShowCalendar={onShowCalendar}
        composerAction={composerAction}
        onComposerActionConsumed={onComposerActionConsumed}
      />
    );
  } else {
    body = <OwnHistoryTab agentName={agentName} />;
  }

  const panel = (
    <div className="flex h-full min-h-0 flex-col" data-testid="plan-panel">
      <Tabs
        tabs={tabs}
        activeTab={tab}
        onChange={(id) => onTab(TAB_ORDER.find((entry) => entry === id) ?? 'ideas')}
        idPrefix={PANEL_ID}
        aria-label={t(PLAN_SELF_KEYS.panel)}
        className="shrink-0 px-4"
      />
      <div
        role="tabpanel"
        id={`${PANEL_ID}-panel-${tab}`}
        aria-labelledby={`${PANEL_ID}-tab-${tab}`}
        className="flex min-h-0 flex-1 flex-col"
        data-testid={`plan-panel-${tab}`}
      >
        {body}
      </div>
    </div>
  );

  if (sheet !== undefined) {
    return (
      <Sheet
        side={isMobile ? 'bottom' : 'right'}
        width="lg"
        title={t(PLAN_SELF_KEYS.panel)}
        onClose={sheet.onClose}
        data-testid="plan-panel-sheet"
      >
        {panel}
      </Sheet>
    );
  }
  return (
    <aside
      aria-label={t(PLAN_SELF_KEYS.panel)}
      className="flex w-[320px] shrink-0 flex-col border-l ghost-border xl:w-[360px]"
      data-testid="plan-panel-aside"
    >
      {panel}
    </aside>
  );
}

const OPENER_ICON: Record<PlanPanelTab, LucideIcon> = { ideas: Lightbulb, dravr: MessageSquare, history: History };

export interface PlanPanelOpenersProps {
  agentName: string;
  /** The plan read, for the count of proposals waiting on the athlete; `null` while it is read. */
  plan?: PlanPanelProps['plan'];
  /** Open the panel's sheet on this tab. */
  onOpen: (tab: PlanPanelTab) => void;
}

/** Below `lg`: one 44px button per panel tab, each opening the panel's sheet on it. */
export function PlanPanelOpeners({ agentName, plan = null, onOpen }: PlanPanelOpenersProps) {
  const { t } = useTranslation();
  const waiting = waitingCount(plan);
  return (
    <nav
      aria-label={t(PLAN_SELF_KEYS.panel)}
      className="flex shrink-0 items-center gap-1 overflow-x-auto border-b ghost-border px-2 py-1"
      data-testid="plan-panel-open"
    >
      {TAB_ORDER.map((id) => {
        const Icon = OPENER_ICON[id];
        return (
          <button
            key={id}
            type="button"
            aria-haspopup="dialog"
            onClick={() => onOpen(id)}
            data-testid={`plan-open-${id}`}
            className="inline-flex min-h-11 shrink-0 items-center gap-1.5 rounded-lg px-2.5 text-sm font-medium text-on-surface-variant transition-colors hover:bg-surface-container-low hover:text-on-surface focus-ring touch-target"
          >
            <Icon className="h-4 w-4" aria-hidden="true" />
            {tabLabel(t, agentName, id)}
            {id === 'dravr' && waiting !== undefined && (
              <span className="font-mono text-xs text-outline">{waiting}</span>
            )}
          </button>
        );
      })}
    </nav>
  );
}

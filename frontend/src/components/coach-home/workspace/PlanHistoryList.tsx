// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A plan's Historique — each change « when · who · what », newest first, a page at a time — for the coach's athlete workspace and the athlete's own Plan tab
// ABOUTME: The caller hands the history read and the words of one change; the list owns the states, « plus anciens » and where focus lands (carnet#1815, #1843)

import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from '@pierre/i18n';
import { PLAN_WORKSPACE_KEYS, type PlanHistoryLine } from '@pierre/ui-logic';
import { Button, EmptyState } from '../../ui';

/** One change as both histories record it. */
interface HistoryEvent {
  kind: string;
  dates: string[];
  created_at: string;
}

/** The history's pages, newest first. */
interface HistoryPages<E> {
  pages: { events: E[] }[];
}

/** The parts of an infinite history read the list draws from. */
export interface PlanHistoryRead<E> {
  data: HistoryPages<E> | undefined;
  isError: boolean;
  hasNextPage: boolean;
  isFetchingNextPage: boolean;
  isFetchNextPageError: boolean;
  refetch: () => Promise<unknown>;
  fetchNextPage: () => Promise<{ isError: boolean; data?: HistoryPages<E> }>;
}

interface PlanHistoryListProps<E extends HistoryEvent> {
  history: PlanHistoryRead<E>;
  /** What the history is read from is still being found — the workspace's plan thread — so it reads as loading. */
  waiting?: boolean;
  /** One change in the reader's words. */
  lineOf: (event: E) => PlanHistoryLine;
  /** The sentence over the list. */
  intro: string;
  /** Which surface's selectors the list carries: `workspace-history…` or `plan-history…`. */
  testIdPrefix: 'workspace' | 'plan';
}

/**
 * What changed in the plan, newest first, each « when · who · what », a page
 * at a time. « Afficher les changements plus anciens » reads the page before
 * the oldest change shown and adds it below; it goes once a page comes back
 * short. The first change it adds takes focus, so a keyboard reader carries
 * on from where the list grew; when nothing older comes back, the oldest
 * change shown takes it.
 */
export function PlanHistoryList<E extends HistoryEvent>({
  history,
  waiting = false,
  lineOf,
  intro,
  testIdPrefix,
}: PlanHistoryListProps<E>) {
  const { t } = useTranslation();
  const events = history.data?.pages.flatMap((page) => page.events);

  // The index of the change that takes focus once the older page is read.
  const listRef = useRef<HTMLOListElement>(null);
  const [focusFrom, setFocusFrom] = useState<number | null>(null);
  const shown = events?.length ?? 0;
  useEffect(() => {
    if (focusFrom === null || shown <= focusFrom) return;
    const change = listRef.current?.children.item(focusFrom);
    if (change instanceof HTMLElement) change.focus();
    setFocusFrom(null);
  }, [focusFrom, shown]);
  const showOlder = () => {
    const from = shown;
    setFocusFrom(from);
    void history.fetchNextPage().then((result) => {
      const held = result.data?.pages.reduce((count, page) => count + page.events.length, 0) ?? 0;
      // A page that could not be read adds nothing to take focus, and the
      // button stays to try again. An empty page takes the button away, so
      // the oldest change shown takes focus in its place.
      if (result.isError) setFocusFrom(null);
      else if (held <= from) setFocusFrom(from - 1);
    });
  };

  let body: ReactNode;
  if (waiting || (events === undefined && !history.isError)) {
    body = (
      <div className="flex flex-1 items-center justify-center py-8" role="status" aria-label={t('common.loading')}>
        <div className="pierre-spinner" />
      </div>
    );
  } else if (events === undefined) {
    body = (
      <EmptyState
        action={{ label: t('common.retry'), onClick: () => void history.refetch() }}
        data-testid={`${testIdPrefix}-history-failed`}
      >
        {t(PLAN_WORKSPACE_KEYS.historyFailed)}
      </EmptyState>
    );
  } else if (events.length === 0) {
    body = <EmptyState data-testid={`${testIdPrefix}-history-empty`}>{t(PLAN_WORKSPACE_KEYS.historyEmpty)}</EmptyState>;
  } else {
    body = (
      <>
        <ol ref={listRef} className="m-0 mt-3 flex list-none flex-col gap-3.5 p-0" data-testid={`${testIdPrefix}-history`}>
          {events.map((event) => {
            const line = lineOf(event);
            return (
              <li
                key={`${event.created_at}-${event.kind}-${event.dates.join(',')}`}
                tabIndex={-1}
                className="grid grid-cols-[56px_minmax(0,1fr)] gap-2.5 rounded focus-ring-visible"
                data-testid={`${testIdPrefix}-history-event`}
              >
                <span className="pt-px font-mono text-xs text-outline">{line.when}</span>
                <span className="flex min-w-0 flex-col">
                  <span className="text-sm font-semibold text-on-surface">{line.who}</span>
                  <span className="text-sm text-on-surface-variant">{line.what}</span>
                </span>
              </li>
            );
          })}
        </ol>
        {history.isFetchNextPageError && (
          <p role="alert" className="m-0 mt-3 text-sm text-error" data-testid={`${testIdPrefix}-history-more-failed`}>
            {t(PLAN_WORKSPACE_KEYS.historyFailed)}
          </p>
        )}
        {history.hasNextPage && (
          <Button
            variant="tertiary"
            size="sm"
            className="mt-3 px-0"
            onClick={showOlder}
            loading={history.isFetchingNextPage}
            data-testid={`${testIdPrefix}-history-more`}
          >
            {t(PLAN_WORKSPACE_KEYS.historyMore)}
          </Button>
        )}
      </>
    );
  }
  return (
    <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4">
      <p className="m-0 text-sm text-on-surface-variant">{intro}</p>
      {body}
    </div>
  );
}

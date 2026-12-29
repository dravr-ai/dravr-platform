// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: What athletes told the team, as an admin reads it: the list, its filters, and one item beside it or in a sheet
// ABOUTME: Read-only: the team answers from Slack, whose card links here; only the rated reply is shown, never the chat around it (carnet#2203)

import { useState } from 'react';
import { keepPreviousData, useInfiniteQuery } from '@tanstack/react-query';
import { clsx } from 'clsx';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { AdminFeedbackCursor, AdminFeedbackItem, AdminFeedbackShow } from '@pierre/shared-types';
import { useSettled } from '@pierre/ui-logic';
import { useAdminScope } from '../hooks/useAdminScope';
import { useIsMobile, useIsWide } from '../hooks/useBreakpoint';
import { adminFeedbackApi } from '../services/api/adminFeedback';
import { describeAdminError } from '../utils/adminLocale';
import { AdminScopeSelect } from './AdminScopeBar';
import { AdminFeedbackDetail } from './AdminFeedbackDetail';
import { adminFeedbackRoute, type AdminFeedbackRef } from './adminFeedbackRoute';
import { athleteLabel, kindLabel, plainText, shortWhen } from './adminFeedbackText';
import { FeedbackKindIcon } from './FeedbackKindIcon';
import { Button, EmptyState, SearchField, SegmentedControl, Sheet, Skeleton } from './ui';

type Show = AdminFeedbackShow | 'all';

const SHOW_OPTIONS: { value: Show; label: string }[] = [
  { value: 'all', label: 'All' },
  { value: 'message', label: 'Messages' },
  { value: 'down', label: 'Thumbs down' },
  { value: 'up', label: 'Thumbs up' },
];

/** How long the search waits for the next keystroke before it reads. */
const SEARCH_PAUSE_MS = 300;

function FeedbackRow({ item, open }: { item: AdminFeedbackItem; open: boolean }) {
  const words = item.words;
  const reply = item.reply ? `“${plainText(item.reply)}”` : null;
  const meta = [item.has_image ? '1 screenshot' : null, item.replied ? 'Replied' : null].filter(Boolean);
  // On the selected row's fill the quiet greys drop below a readable contrast.
  const quiet = open ? 'text-on-primary-container' : 'text-on-surface-variant';
  return (
    <li className="border-b ghost-border">
      <a
        href={`#${adminFeedbackRoute(item)}`}
        aria-current={open ? 'true' : undefined}
        data-testid={`feedback-row-${item.id}`}
        className={clsx(
          'flex gap-3 px-3 py-3 focus-ring-visible',
          open ? 'bg-primary-container text-on-primary-container' : 'text-on-surface hover:bg-surface-container-low',
        )}
      >
        <span className={clsx('pt-px', quiet)}>
          <FeedbackKindIcon rating={item.rating} />
          <span className="sr-only">{kindLabel(item)}</span>
        </span>
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="flex items-baseline justify-between gap-3">
            <span className="truncate text-sm font-semibold">{athleteLabel(item)}</span>
            <time dateTime={item.at} className={clsx('shrink-0 text-xs tabular-nums', quiet)}>
              {shortWhen(item.at)}
            </time>
          </span>
          {words && <span className="line-clamp-2 break-words text-sm">{words}</span>}
          {reply && (
            <span className={clsx('break-words text-sm', quiet, words ? 'truncate' : 'line-clamp-2')}>{reply}</span>
          )}
          {meta.length > 0 && <span className={clsx('text-xs', quiet)}>{meta.join(' · ')}</span>}
        </span>
      </a>
    </li>
  );
}

function LoadingRows() {
  return (
    <div role="status" aria-label="Loading feedback">
      {[0, 1, 2, 3, 4].map((row) => (
        <div key={row} className="flex gap-3 border-b ghost-border px-3 py-3">
          <Skeleton className="h-4 w-4" />
          <div className="flex-1 space-y-2">
            <Skeleton className="h-4 w-1/3" />
            <Skeleton className="h-4 w-5/6" />
          </div>
        </div>
      ))}
    </div>
  );
}

interface AdminFeedbackProps {
  /** The item the route names, or null for the list alone. */
  open: AdminFeedbackRef | null;
  onClose: () => void;
}

/**
 * Each row is a link to its own route, so an item can be opened in a tab,
 * shared, and reached from its Slack card. The item opens beside the list
 * where there is room for both and over it otherwise.
 */
export default function AdminFeedback({ open, onClose }: AdminFeedbackProps) {
  const { requested } = useAdminScope();
  const isWide = useIsWide();
  const isMobile = useIsMobile();
  const [show, setShow] = useState<Show>('all');
  const [search, setSearch] = useState('');
  const athlete = useSettled(search.trim(), SEARCH_PAUSE_MS);

  const query = useInfiniteQuery({
    queryKey: QUERY_KEYS.adminFeedback.pages(requested, show, athlete),
    queryFn: ({ pageParam }) =>
      adminFeedbackApi.list({
        tenantId: requested,
        show: show === 'all' ? undefined : show,
        athlete,
        cursor: pageParam,
      }),
    initialPageParam: undefined as AdminFeedbackCursor | undefined,
    getNextPageParam: (page) => page.next ?? undefined,
    placeholderData: keepPreviousData,
  });
  const items = query.data?.pages.flatMap((page) => page.items) ?? [];
  const filtered = show !== 'all' || athlete !== '';

  const renderList = () => {
    if (query.isPending) return <LoadingRows />;
    if (items.length === 0 && query.isError) {
      return (
        <p role="alert" className="px-3 py-3 text-sm text-error">
          Could not load feedback. {describeAdminError(query.error, '')}{' '}
          <button
            type="button"
            onClick={() => void query.refetch()}
            className="rounded font-medium text-primary hover:text-primary-hover focus-ring"
          >
            Retry
          </button>
        </p>
      );
    }
    if (items.length === 0) {
      return filtered ? (
        <EmptyState
          className="px-3"
          action={{
            label: 'Clear filters',
            onClick: () => {
              setShow('all');
              setSearch('');
            },
          }}
        >
          Nothing matches these filters.
        </EmptyState>
      ) : (
        <EmptyState className="px-3">
          No feedback yet. When an athlete rates a reply or uses Send feedback, it appears here.
        </EmptyState>
      );
    }
    return (
      <>
        <ul data-testid="feedback-list" aria-busy={query.isPlaceholderData}>
          {items.map((item) => (
            <FeedbackRow
              key={`${item.kind}-${item.id}`}
              item={item}
              open={open?.kind === item.kind && open.id === item.id}
            />
          ))}
        </ul>
        {query.hasNextPage && (
          <div className="p-3">
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="max-md:min-h-11"
              onClick={() => void query.fetchNextPage()}
              disabled={query.isFetchingNextPage}
            >
              {query.isFetchingNextPage ? 'Loading…' : 'Load older'}
            </Button>
            {query.isFetchNextPageError && (
              <p role="alert" className="mt-2 text-sm text-error">
                Could not load older feedback.
              </p>
            )}
          </div>
        )}
      </>
    );
  };

  return (
    <div data-testid="admin-feedback">
      <div className="mb-4 flex flex-col gap-3 md:flex-row md:items-center">
        <SegmentedControl
          aria-label="Type of feedback"
          value={show}
          options={SHOW_OPTIONS}
          onChange={setShow}
          stretch={isMobile}
          className={isMobile ? '[&>button]:min-h-11 [&>button]:flex-auto [&>button]:px-1.5' : undefined}
        />
        <SearchField
          aria-label="Find an athlete"
          placeholder="Find an athlete"
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          className="max-md:h-11 md:min-w-0 md:max-w-60 md:flex-1"
        />
        <AdminScopeSelect className="shrink-0 md:ml-auto md:w-48 xl:w-60" />
      </div>
      <div className="border-t ghost-border xl:flex">
        <section aria-label="Feedback list" className="min-w-0 xl:flex-1">
          {renderList()}
        </section>
        {isWide && (
          <section aria-label="Selected feedback" className="min-w-0 flex-[1.5] border-l ghost-border">
            {/* Stays in view, and scrolls on its own, whichever row of a long list opened it. */}
            <div className="sticky top-0 max-h-[calc(100dvh-3.5rem)] overflow-y-auto py-5 pl-7">
              {open ? (
                <AdminFeedbackDetail key={open.id} item={open} />
              ) : (
                <p className="text-sm text-on-surface-variant">Select a piece of feedback to read it in full.</p>
              )}
            </div>
          </section>
        )}
      </div>
      {!isWide && open && (
        <Sheet side={isMobile ? 'bottom' : 'right'} width="lg" title="Feedback" onClose={onClose}>
          <div className="px-4 pb-8 pt-2">
            <AdminFeedbackDetail key={open.id} item={open} />
          </div>
        </Sheet>
      )}
    </div>
  );
}

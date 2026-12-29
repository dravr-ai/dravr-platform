// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: One piece of athlete feedback whole: their words, their screenshot, the reply it is about, and what the team wrote back
// ABOUTME: Drawn in the pane beside the list or in the sheet over it; an old link says the feedback is gone

import type { ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import Markdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { ChevronRight } from 'lucide-react';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { AdminFeedbackDetail as Detail } from '@pierre/shared-types';
import { classifyApiError } from '@pierre/ui-logic';
import { useObjectUrl } from '../hooks/useObjectUrl';
import { adminFeedbackApi } from '../services/api/adminFeedback';
import { describeAdminError } from '../utils/adminLocale';
import type { AdminFeedbackRef } from './adminFeedbackRoute';
import { athleteLabel, fullWhen, kindLabel, sourceLabel } from './adminFeedbackText';
import { FeedbackKindIcon } from './FeedbackKindIcon';
import { MARKDOWN_COMPONENTS } from './chat/markdownComponents';
import { Section, Skeleton, TextSkeleton } from './ui';

const READING = 'max-w-[620px] whitespace-pre-wrap break-words text-base text-on-surface';

function isGone(error: unknown): boolean {
  return classifyApiError(error).kind === 'notFound';
}

function RetryLine({ children, onRetry }: { children: ReactNode; onRetry: () => void }) {
  return (
    <p role="alert" className="text-sm text-error">
      {children}{' '}
      <button
        type="button"
        onClick={onRetry}
        className="rounded font-medium text-primary hover:text-primary-hover focus-ring"
      >
        Retry
      </button>
    </p>
  );
}

function Screenshot({ id }: { id: string }) {
  const image = useQuery({
    queryKey: QUERY_KEYS.adminFeedback.image(id),
    queryFn: () => adminFeedbackApi.getImage(id),
    staleTime: Infinity,
    retry: (count, error) => !isGone(error) && count < 1,
  });
  const url = useObjectUrl(image.data);
  if (image.isError) {
    return isGone(image.error) ? (
      <p className="text-sm text-on-surface-variant">The screenshot is no longer stored.</p>
    ) : (
      <RetryLine onRetry={() => void image.refetch()}>Could not load the screenshot.</RetryLine>
    );
  }
  if (!url) return <Skeleton className="h-72 w-40" />;
  return (
    <a href={url} target="_blank" rel="noopener noreferrer" className="inline-block rounded-lg focus-ring">
      <img
        src={url}
        alt="Screenshot the athlete sent. Opens full size."
        className="max-h-96 max-w-full rounded-lg border ghost-border"
      />
    </a>
  );
}

function technicalDetails(detail: Detail): [string, string][] {
  const rows: [string, string | null][] = [
    ['Screen', detail.screen],
    ['App version', detail.app_version],
    ['Language', detail.locale],
    ['Email', detail.athlete_email],
    ['Feedback', detail.id],
    ['Athlete', detail.user_id],
    ['Tenant', detail.tenant_id],
    ['Conversation', detail.conversation_id],
    ['Message', detail.message_id],
  ];
  return rows.filter((row): row is [string, string] => Boolean(row[1]));
}

export function AdminFeedbackDetail({ item }: { item: AdminFeedbackRef }) {
  const query = useQuery({
    queryKey: QUERY_KEYS.adminFeedback.detail(item.kind, item.id),
    queryFn: () => adminFeedbackApi.get(item.kind, item.id),
    retry: (count, error) => !isGone(error) && count < 1,
  });

  if (query.isPending) {
    return (
      <div role="status" aria-label="Loading feedback" className="max-w-[620px] space-y-4">
        <Skeleton className="h-6 w-48" />
        <TextSkeleton lines={4} />
      </div>
    );
  }
  if (query.isError) {
    return isGone(query.error) ? (
      <p className="text-sm text-on-surface-variant">
        This feedback no longer exists. The athlete took the rating back or deleted their account.
      </p>
    ) : (
      <RetryLine onRetry={() => void query.refetch()}>
        Could not load this feedback. {describeAdminError(query.error, '')}
      </RetryLine>
    );
  }

  const detail = query.data;
  return (
    <article className="space-y-7" data-testid="feedback-detail">
      <header>
        <h2 className="break-words font-display text-xl font-semibold text-on-surface">{athleteLabel(detail)}</h2>
        <p className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-sm text-on-surface-variant">
          <FeedbackKindIcon rating={detail.rating} />
          <span className="font-semibold text-on-surface">{kindLabel(detail)}</span>
          <span>
            <time dateTime={detail.at}>{fullWhen(detail.at)}</time> · {sourceLabel(detail)}
          </span>
        </p>
      </header>
      {detail.words && (
        <Section title="What they said" headingLevel={3}>
          <p className={READING}>{detail.words}</p>
        </Section>
      )}
      {detail.has_image && (
        <Section title="Screenshot" headingLevel={3}>
          <Screenshot id={detail.id} />
        </Section>
      )}
      {detail.reply && (
        <Section
          title={detail.kind === 'rating' ? 'The reply they rated' : 'The reply they wrote about'}
          headingLevel={3}
        >
          <div className="max-w-[620px] rounded-xl bg-surface-container-low px-4 py-3">
            {detail.agent_name && (
              <p className="mb-1 text-xs font-semibold text-on-surface-variant">{detail.agent_name}</p>
            )}
            <div className="prose prose-sm max-w-none break-words text-base text-on-surface dark:prose-invert">
              <Markdown remarkPlugins={[remarkGfm]} components={MARKDOWN_COMPONENTS}>
                {detail.reply}
              </Markdown>
            </div>
          </div>
        </Section>
      )}
      {detail.replies.length > 0 && (
        <Section title="Replies" headingLevel={3}>
          <ul className="space-y-4">
            {detail.replies.map((reply) => (
              <li key={reply.id}>
                <p className="text-xs text-on-surface-variant">
                  <span className="font-semibold text-on-surface">
                    {reply.author === 'team' ? 'Dravr team' : athleteLabel(detail)}
                  </span>{' '}
                  · <time dateTime={reply.at}>{fullWhen(reply.at)}</time>
                </p>
                <p className={`mt-1 ${READING}`}>{reply.body}</p>
              </li>
            ))}
          </ul>
        </Section>
      )}
      <details className="group border-t ghost-border pt-3">
        <summary className="flex min-h-8 cursor-pointer list-none items-center gap-1.5 rounded text-sm font-medium text-on-surface-variant focus-ring max-md:min-h-11 [&::-webkit-details-marker]:hidden">
          <ChevronRight className="h-3.5 w-3.5 transition-transform group-open:rotate-90" aria-hidden="true" />
          Technical details
        </summary>
        <dl className="ml-5 mt-2 grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-xs text-on-surface-variant">
          {technicalDetails(detail).map(([name, value]) => (
            <div key={name} className="contents">
              <dt>{name}</dt>
              <dd className="break-all font-mono text-on-surface">{value}</dd>
            </div>
          ))}
        </dl>
      </details>
    </article>
  );
}

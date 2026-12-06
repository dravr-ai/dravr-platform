// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The What's new page at #whats-new — the latest week in full, earlier weeks as compact rows, more on demand (carnet#2016, canvas G)
// ABOUTME: The week's headline card holds the view's one filled button; an account without the whats_new flag is sent home

import { useEffect, useMemo, useState } from 'react';
import { ChevronDown, ChevronLeft, Mail } from 'lucide-react';
import { useTranslation } from '@pierre/i18n';
import { describeApiError } from '@pierre/ui-logic';
import {
  WHATS_NEW_SURFACE_LABEL_KEY,
  settingsPaneWebRoute,
  whatsNewCtaRoute,
  whatsNewSections,
  whatsNewWeekDays,
  whatsNewWeekNumber,
} from '@pierre/shared-constants';
import type { WhatsNewEntry, WhatsNewPost } from '@pierre/shared-types';
import { Badge, EmptyState, useErrorToast, useSuccessToast } from '../ui';
import {
  useProductUpdatesPreferences,
  useWhatsNewEnabled,
  useWhatsNewPosts,
} from '../../hooks/useWhatsNew';

interface WhatsNewPageProps {
  /** Back to Home, from the header's back button. */
  onBack: () => void;
  /** Dashboard route navigator, `tab[/subview]`: the headline's action and the Settings link. */
  onNavigate: (route: string) => void;
  /** Called once the flags say this account has no What's new: the host leaves the page without a history entry. */
  onUnavailable: () => void;
}

/** A dot's tone: a change is news, a fix is quiet. */
type DotTone = 'news' | 'fix';

const DOT_CLASS: Record<DotTone, string> = {
  news: 'bg-info',
  fix: 'bg-outline-variant',
};

/** The words of an entry's surface tags, `Web · iPhone`; a tag this build does not know is left out. */
function useSurfaceTag(): (entry: WhatsNewEntry) => string {
  const { t } = useTranslation();
  return (entry) =>
    entry.surface
      .filter((surface) => surface in WHATS_NEW_SURFACE_LABEL_KEY)
      .map((surface) => t(WHATS_NEW_SURFACE_LABEL_KEY[surface]))
      .join(' · ');
}

/** « Semaine 49 » and, beside it, the days it spans in the reader's language. */
function WeekHeading({ post }: { post: WhatsNewPost }) {
  const { t, language } = useTranslation();
  const number = whatsNewWeekNumber(post.week);
  const span = useMemo(() => {
    const days = whatsNewWeekDays(post.week);
    if (days === null) return null;
    const format = new Intl.DateTimeFormat(language, { day: 'numeric', month: 'short', timeZone: 'UTC' });
    return format.formatRange(days.monday, days.sunday);
  }, [post.week, language]);
  return (
    <div className="flex items-baseline justify-between gap-4">
      <h2 className="font-display text-xl font-semibold text-on-surface">
        {number === null ? post.week : t('whatsNew.page.week', { week: number })}
      </h2>
      {span !== null && <span className="shrink-0 font-mono text-xs text-outline">{span}</span>}
    </div>
  );
}

/**
 * One change: its dot, its title and words, the surfaces it is on. The tag
 * sits at the row's right from `sm`; on a phone it drops under the words, so
 * the words keep the width.
 */
function EntryRow({ entry, tone, compact }: { entry: WhatsNewEntry; tone: DotTone; compact: boolean }) {
  const surfaceTag = useSurfaceTag();
  return (
    <li
      data-testid="whats-new-entry"
      className={`grid grid-cols-[16px_minmax(0,1fr)] gap-x-2 border-b ghost-border-faint sm:grid-cols-[16px_minmax(0,1fr)_auto] ${compact ? 'py-2.5' : 'py-3'}`}
    >
      <span className={`mt-1.5 h-2 w-2 rounded-full ${DOT_CLASS[tone]}`} aria-hidden="true" />
      <span className="flex min-w-0 flex-col gap-0.5">
        <span className={`text-sm text-on-surface ${compact ? 'font-medium' : 'font-semibold'}`}>{entry.title}</span>
        {!compact && <span className="text-sm text-on-surface-variant">{entry.body}</span>}
      </span>
      <span className="col-start-2 mt-1 font-mono text-xs leading-5 text-outline sm:col-start-3 sm:row-start-1 sm:mt-0">
        {surfaceTag(entry)}
      </span>
    </li>
  );
}

/** A titled group of changes, absent when it has none. */
function EntrySection({
  title,
  entries,
  tone,
  testId,
}: {
  title: string;
  entries: WhatsNewEntry[];
  tone: DotTone;
  testId: string;
}) {
  if (entries.length === 0) return null;
  return (
    <section className="mt-7" data-testid={testId}>
      <h3 className="text-sm font-semibold text-on-surface">{title}</h3>
      <ul className="mt-2 flex flex-col border-t ghost-border-strong">
        {entries.map((entry) => (
          <EntryRow key={entry.id} entry={entry} tone={tone} compact={false} />
        ))}
      </ul>
    </section>
  );
}

/** The week's headline: the one card, with the view's one filled button when its action leads somewhere. */
function HeadlineCard({ entry, onNavigate }: { entry: WhatsNewEntry; onNavigate: (route: string) => void }) {
  const { t } = useTranslation();
  const surfaceTag = useSurfaceTag();
  const route = entry.cta ? whatsNewCtaRoute(entry.cta.screen) : null;
  const tag = surfaceTag(entry);
  return (
    <article
      data-testid="whats-new-headline"
      className="mt-5 flex flex-col gap-4 rounded-xl border ghost-border bg-surface-container-lowest p-6"
    >
      <div className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <Badge variant="accent">{t('whatsNew.badge.new')}</Badge>
          {tag !== '' && <span className="font-mono text-xs text-outline">{tag}</span>}
        </div>
        <h3 className="font-display text-xl font-semibold text-on-surface">{entry.title}</h3>
        <p className="text-base text-on-surface-variant">{entry.body}</p>
      </div>
      {entry.cta && route !== null && (
        <button
          type="button"
          data-testid="whats-new-headline-cta"
          onClick={() => onNavigate(route)}
          className="btn-primary self-start px-4 font-semibold focus-ring"
        >
          {entry.cta.label}
        </button>
      )}
    </article>
  );
}

/** The latest week in full: its heading, its words, the headline card, then its sections. */
function LatestWeek({ post, onNavigate }: { post: WhatsNewPost; onNavigate: (route: string) => void }) {
  const { t } = useTranslation();
  const sections = whatsNewSections(post.entries);
  const words = [post.intro, post.signoff ? `— ${post.signoff}` : ''].filter((part) => part !== '').join(' ');
  return (
    // Below the email line when it is there; at the top of the column when not.
    <section data-testid="whats-new-week" className="mt-7 first:mt-0">
      <WeekHeading post={post} />
      {words !== '' && <p className="mt-2 text-base text-on-surface-variant">{words}</p>}
      {sections.headline !== null && <HeadlineCard entry={sections.headline} onNavigate={onNavigate} />}
      <EntrySection title={t('whatsNew.page.alsoForYou')} entries={sections.forYou} tone="news" testId="whats-new-for-you" />
      <EntrySection
        title={t('humanCoach.whatsNew.section')}
        entries={sections.forCoaches}
        tone="news"
        testId="whats-new-for-coaches"
      />
      <EntrySection title={t('whatsNew.page.fixed')} entries={sections.fixed} tone="fix" testId="whats-new-fixed" />
    </section>
  );
}

/** An earlier week: its heading and one compact row per change, the headline first. */
function EarlierWeek({ post }: { post: WhatsNewPost }) {
  const sections = whatsNewSections(post.entries);
  const rows: { entry: WhatsNewEntry; tone: DotTone }[] = [
    ...(sections.headline ? [{ entry: sections.headline, tone: 'news' as const }] : []),
    ...sections.forYou.map((entry) => ({ entry, tone: 'news' as const })),
    ...sections.forCoaches.map((entry) => ({ entry, tone: 'news' as const })),
    ...sections.fixed.map((entry) => ({ entry, tone: 'fix' as const })),
  ];
  return (
    <section data-testid="whats-new-earlier-week" className="mt-10 border-t ghost-border pt-6">
      <WeekHeading post={post} />
      <ul className="mt-3 flex flex-col">
        {rows.map(({ entry, tone }) => (
          <EntryRow key={entry.id} entry={entry} tone={tone} compact />
        ))}
      </ul>
    </section>
  );
}

/** The quiet email line, first on the page while the choice is `off`. */
function EmailLine({ onNavigate }: { onNavigate: (route: string) => void }) {
  const { t } = useTranslation();
  const { preferences, setFrequency, isSaving } = useProductUpdatesPreferences(true);
  const showSuccess = useSuccessToast();
  const showError = useErrorToast();
  if (preferences === null || !preferences.enabled || preferences.email_frequency !== 'off') return null;

  const subscribe = async () => {
    try {
      await setFrequency('weekly', 'in_app_ask');
      showSuccess(t('whatsNew.ask.confirmed'));
    } catch (err) {
      showError(describeApiError(err, { t, fallbackKey: 'errors.unknown' }));
    }
  };

  return (
    <section
      data-testid="whats-new-email-line"
      aria-label={t('whatsNew.settings.emailTitle')}
      className="flex flex-col gap-1.5 border-b ghost-border pb-4 sm:flex-row sm:items-start sm:gap-3"
    >
      <div className="flex min-w-0 flex-1 items-start gap-2.5 sm:gap-3">
        <Mail className="mt-0.5 h-[18px] w-[18px] shrink-0 text-on-surface-variant" aria-hidden="true" />
        <p className="text-sm text-on-surface">{t('whatsNew.ask.pageLine')}</p>
      </div>
      <div className="flex shrink-0 items-center gap-1 pl-5 sm:-mt-1.5 sm:pl-0">
        <button
          type="button"
          data-testid="whats-new-email-yes"
          disabled={isSaving}
          onClick={() => void subscribe()}
          className="flex h-8 items-center rounded-lg px-2.5 text-sm font-semibold text-primary transition-colors hover:bg-surface-container-low hover:text-primary-hover disabled:opacity-50 focus-ring touch-target"
        >
          {t('whatsNew.ask.yes')}
        </button>
        <button
          type="button"
          data-testid="whats-new-email-settings"
          onClick={() => onNavigate(settingsPaneWebRoute('notifications'))}
          className="flex h-8 items-center rounded-lg px-2.5 text-sm font-medium text-on-surface-variant transition-colors hover:bg-surface-container-low hover:text-on-surface focus-ring touch-target"
        >
          {t('whatsNew.ask.settings')}
        </button>
      </div>
    </section>
  );
}

/** The posts: the latest in full, the rest compact, more on demand; one sentence when there are none. */
function WhatsNewFeed({ onNavigate }: { onNavigate: (route: string) => void }) {
  const { t } = useTranslation();
  const posts = useWhatsNewPosts(true);
  const all = useMemo(() => posts.data?.pages.flatMap((page) => page.posts) ?? [], [posts.data]);

  if (posts.data === undefined) {
    return posts.isError ? (
      <EmptyState
        data-testid="whats-new-failed"
        action={{ label: t('common.retry'), onClick: () => void posts.refetch(), 'data-testid': 'whats-new-retry' }}
      >
        {t('errors.unknown')}
      </EmptyState>
    ) : (
      <div className="flex py-6" role="status" aria-label={t('common.loading')}>
        <div className="pierre-spinner" />
      </div>
    );
  }

  if (all.length === 0) {
    return (
      <EmptyState data-testid="whats-new-empty" className="mt-4">
        {t('whatsNew.page.empty')}
      </EmptyState>
    );
  }

  const [latest, ...earlier] = all;
  return (
    <>
      <LatestWeek post={latest} onNavigate={onNavigate} />
      {earlier.map((post) => (
        <EarlierWeek key={post.id} post={post} />
      ))}
      {posts.hasNextPage && (
        <button
          type="button"
          data-testid="whats-new-load-more"
          disabled={posts.isFetchingNextPage}
          onClick={() => void posts.fetchNextPage()}
          className="mt-4 flex items-center gap-1.5 self-start rounded text-sm font-medium text-primary transition-colors hover:text-primary-hover disabled:opacity-50 focus-ring touch-target"
        >
          {t('whatsNew.page.earlier')}
          <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
        </button>
      )}
    </>
  );
}

/**
 * What changed in Dravr, week by week. A 52px header with the way back, then
 * the 720px reading column: the email line while the athlete gets no email,
 * the latest week in full, the earlier weeks as compact rows.
 */
export default function WhatsNewPage({ onBack, onNavigate, onUnavailable }: WhatsNewPageProps) {
  const { t } = useTranslation();
  const { enabled, settled } = useWhatsNewEnabled();
  const [left, setLeft] = useState(false);

  useEffect(() => {
    if (settled && !enabled && !left) {
      setLeft(true);
      onUnavailable();
    }
  }, [settled, enabled, left, onUnavailable]);

  return (
    <div className="flex h-full min-h-0 flex-col bg-surface" data-testid="whats-new-page">
      <header className="flex h-[52px] shrink-0 items-center gap-2 border-b ghost-border pl-2 pr-3">
        <button
          type="button"
          onClick={onBack}
          aria-label={t('whatsNew.page.back')}
          title={t('whatsNew.page.back')}
          data-testid="whats-new-back"
          className="flex h-9 w-9 items-center justify-center rounded-lg text-on-surface-variant transition-colors hover:bg-surface-container-low hover:text-on-surface focus-ring touch-target"
        >
          <ChevronLeft className="h-[18px] w-[18px]" aria-hidden="true" />
        </button>
        <h1 className="font-display text-xl font-semibold text-on-surface">{t('whatsNew.page.title')}</h1>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 md:px-6">
        <div className="mx-auto flex w-full max-w-[720px] flex-col pb-12 pt-6">
          {enabled ? (
            <>
              <EmailLine onNavigate={onNavigate} />
              <WhatsNewFeed onNavigate={onNavigate} />
            </>
          ) : (
            <div className="flex py-6" role="status" aria-label={t('common.loading')}>
              <div className="pierre-spinner" />
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

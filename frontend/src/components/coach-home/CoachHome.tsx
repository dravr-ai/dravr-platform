// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A coach's Home — "Mes athlètes": À traiter, the team table and the season, behind the switch to their own training when they train too, and one athlete's workspace
// ABOUTME: One roster read feeds the views; every figure states its scope, form is the server's band, and a non-sharer shows status only

import { lazy, Suspense, useMemo, useState } from 'react';
import { clsx } from 'clsx';
import { useTranslation } from '@pierre/i18n';
import { COACH_SCOPE_KEYS, countKey, UNREAD_COUNT_ARIA_KEYS } from '@pierre/shared-constants';
import { athletesInGroup, formatInstant, localToday } from '@pierre/ui-logic';
import { useIsMobile } from '../../hooks/useBreakpoint';
import { useCoachRoster } from '../../hooks/useCoachRoster';
import { useCoachUnread } from '../../hooks/useCoachUnread';
import { CountBadge, EmptyState, SearchField, Select } from '../ui';
import { CoachHomeSwitch } from './CoachHomeSwitch';
import { CoachPendingInvites } from './CoachPendingInvites';
import { CoachQueueView } from './CoachQueueView';
import { CoachRosterTable } from './CoachRosterTable';
import { CoachSeasonView } from './CoachSeasonView';
import { coachHomeRoute, type CoachHomeRoute } from './coachHomeRoute';
import { useCoachDestinations } from './useCoachDestinations';

// The workspace loads when a coach first opens one athlete's plan: it draws
// the calendar, the day editor and two threads that the rest of Home does not.
const AthleteWorkspace = lazy(() => import('./workspace/AthleteWorkspace'));

interface CoachHomeProps {
  route: Exclude<CoachHomeRoute, { view: 'me' }>;
  /** Dashboard route navigator, `tab[/subview]`. */
  onNavigate: (route: string) => void;
  /**
   * The coach trains too (the server's `trains`, carnet#2060): the switch to their own Home
   * leads the header. One who does not train has no other Home, so the header
   * names the page instead (carnet#1529).
   */
  trains?: boolean;
}

const VIEWS = [
  { id: 'queue', labelKey: 'coachHome.views.queue', route: { view: 'queue', athleteId: null } },
  { id: 'team', labelKey: 'coachHome.views.roster', route: { view: 'team' } },
  { id: 'season', labelKey: 'coachHome.views.season', route: { view: 'season' } },
] as const satisfies readonly { id: string; labelKey: string; route: CoachHomeRoute }[];

export default function CoachHome({ route, onNavigate, trains = true }: CoachHomeProps) {
  const { t, language } = useTranslation();
  const isMobile = useIsMobile();
  const { roster, isLoading, isError, readAt, refetch } = useCoachRoster(true);
  const unread = useCoachUnread();
  const destinations = useCoachDestinations(onNavigate);
  const [groupId, setGroupId] = useState<string | null>(null);
  const [search, setSearch] = useState('');
  const today = useMemo(() => localToday(), []);

  const athletes = useMemo(() => athletesInGroup(roster?.athletes ?? [], groupId), [roster, groupId]);

  const scopeLine = useMemo(() => {
    if (roster === undefined) return '';
    const { visible_members: visible, roster_members: total } = roster.scope;
    const line = t(countKey(visible, language, COACH_SCOPE_KEYS), { visible, total });
    if (readAt <= 0) return line;
    const time = formatInstant(new Date(readAt).toISOString(), language, { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
    return `${line} · ${t('coachHome.readAt', { time })}`;
  }, [roster, readAt, language, t]);

  const go = (next: CoachHomeRoute) => onNavigate(coachHomeRoute(next));
  const openAthlete = (athleteId: string | null) => go({ view: 'queue', athleteId });

  // One athlete's workspace is their page and takes the whole of Home, its
  // header included. An athlete the roster does not hold reads as À traiter
  // opened on them, below.
  const workspaceAthlete =
    route.view === 'workspace' ? (roster?.athletes.find((athlete) => athlete.user_id === route.athleteId) ?? null) : null;
  if (workspaceAthlete !== null) {
    return (
      <Suspense
        fallback={
          <div className="flex h-full items-center justify-center" role="status" aria-label={t('common.loading')}>
            <div className="pierre-spinner" />
          </div>
        }
      >
        <AthleteWorkspace athlete={workspaceAthlete} onNavigate={onNavigate} destinations={destinations} />
      </Suspense>
    );
  }

  let body: React.ReactNode;
  if (isLoading) {
    body = (
      <div className="flex flex-1 items-center justify-center" role="status" aria-label={t('coachHome.loading')}>
        <div className="pierre-spinner" />
      </div>
    );
  } else if (isError || roster === undefined) {
    body = (
      <div className="px-6 py-6" data-testid="coach-home-failed">
        <EmptyState action={{ label: t('common.retry'), onClick: refetch }}>{t('coachHome.loadFailed')}</EmptyState>
      </div>
    );
  } else if (roster.athletes.length === 0) {
    // Nobody has joined yet: the athletes the coach invited wait as rows, or
    // the empty state stands when no invite still works.
    body = <CoachPendingInvites groups={roster.groups} onNavigate={onNavigate} />;
  } else if (route.view === 'queue' || route.view === 'workspace') {
    body = (
      <CoachQueueView
        athletes={athletes}
        selectedId={route.athleteId}
        onSelect={openAthlete}
        onSeeAll={() => go({ view: 'team' })}
        today={today}
        destinations={destinations}
      />
    );
  } else if (route.view === 'team') {
    body = (
      <CoachRosterTable
        athletes={athletes}
        groups={roster.groups}
        total={roster.athletes.length}
        groupId={groupId}
        onGroup={setGroupId}
        search={search}
        today={today}
        onOpen={(id) => openAthlete(id)}
        onBack={() => openAthlete(null)}
        destinations={destinations}
      />
    );
  } else {
    body = <CoachSeasonView athletes={athletes} today={today} onOpen={(id) => openAthlete(id)} />;
  }

  return (
    <div className="flex h-full min-h-0 flex-col bg-surface" data-testid="coach-home" data-view={route.view}>
      <header className="flex min-h-[52px] shrink-0 flex-wrap items-center gap-x-3 gap-y-2 border-b ghost-border px-4 py-2">
        {trains ? (
          <CoachHomeSwitch scope="athletes" onChange={() => onNavigate('home/me')} stretch={isMobile} unread={unread} />
        ) : (
          // Not a heading: each view below opens on its own (À traiter, the table).
          <p className="font-display text-lg font-semibold tracking-tight text-on-surface" data-testid="coach-home-title">
            {t('coachHome.switch.athletes')}
            {unread > 0 && (
              <CountBadge count={unread} label={t(countKey(unread, language, UNREAD_COUNT_ARIA_KEYS), { count: unread })} />
            )}
          </p>
        )}
        {scopeLine !== '' && (
          <span className="text-xs text-on-surface-variant" data-testid="coach-scope">
            {scopeLine}
          </span>
        )}
        <nav aria-label={t('coachHome.views.aria')} className="flex items-center gap-1 md:ml-auto" data-testid="coach-views">
          {VIEWS.map((view) => (
            <button
              key={view.id}
              type="button"
              aria-current={route.view === view.id ? 'page' : undefined}
              data-testid={`coach-view-${view.id}`}
              onClick={() => go(view.route)}
              className={clsx(
                'h-8 rounded-lg px-2.5 text-sm focus-ring-visible',
                route.view === view.id
                  ? 'bg-primary-container font-semibold text-on-primary-container'
                  : 'font-medium text-on-surface-variant hover:bg-surface-container-low',
              )}
            >
              {t(view.labelKey)}
            </button>
          ))}
        </nav>
        {roster !== undefined && roster.groups.length > 1 && route.view !== 'team' && (
          <div className="w-44">
            <Select
              size="sm"
              aria-label={t('coachHome.queue.groupFilter')}
              data-testid="coach-group-filter"
              value={groupId ?? ''}
              onChange={(event) => setGroupId(event.target.value === '' ? null : event.target.value)}
              options={[
                { value: '', label: t('coachHome.queue.groupFilter') },
                ...roster.groups.map((group) => ({ value: group.id, label: group.name })),
              ]}
            />
          </div>
        )}
        {route.view === 'team' && (
          <SearchField
            aria-label={t('coachHome.roster.search')}
            placeholder={t('coachHome.roster.search')}
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            className="w-full md:w-[220px]"
            data-testid="coach-roster-search"
          />
        )}
      </header>
      {body}
    </div>
  );
}

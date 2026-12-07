// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Agendas' « Dravr lit » — the Google calendars Dravr reads when it plans: connect, choose, reconnect, disconnect (carnet#2035)
// ABOUTME: Behind the calendar_sources flag; a connect runs in this tab and its return settles here from the OAuth result

import { useEffect, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import { CALENDAR_SOURCE_PROVIDER_PREFIX, QUERY_KEYS } from '@pierre/shared-constants';
import type { CalendarSource, CalendarSourcesResponse } from '@pierre/shared-types';
import { calendarSourcesApi } from '../../services/api';
import { OAUTH_RESULT_FRESH_MS, OAUTH_RESULT_KEY, startOAuthInThisTab } from '../../utils/oauthReturn';
import { Alert, Button, Checkbox, ConfirmDialog, EmptyState, Section } from '../ui';
import CalendarStrip from './CalendarStrip';

/** How a calendar connect this tab started came back, read once from the result its return left. */
function takeCalendarReturn(): 'connected' | 'failed' | null {
  let stored: string | null;
  try {
    stored = localStorage.getItem(OAUTH_RESULT_KEY);
  } catch {
    return null;
  }
  if (!stored) return null;
  try {
    const result = JSON.parse(stored) as {
      provider?: string;
      success?: boolean;
      timestamp?: number;
    };
    if (!result.provider?.startsWith(CALENDAR_SOURCE_PROVIDER_PREFIX)) return null;
    localStorage.removeItem(OAUTH_RESULT_KEY);
    if ((result.timestamp ?? 0) <= Date.now() - OAUTH_RESULT_FRESH_MS) return null;
    return result.success ? 'connected' : 'failed';
  } catch {
    return null;
  }
}

/** One connected Google account: its calendars to count, or why it cannot be read. */
function SourceRow({
  source,
  onToggle,
  onReconnect,
  onDisconnect,
  busy,
}: {
  source: CalendarSource;
  onToggle: (calendarId: string, selected: boolean) => void;
  onReconnect: () => void;
  onDisconnect: () => void;
  busy: boolean;
}) {
  const { t } = useTranslation();
  const needsReconnect = source.status !== 'active';
  return (
    <div className="py-4 border-t ghost-border-faint first:border-t-0" data-testid="calendar-source">
      <div className="flex items-center justify-between gap-3">
        <div className="min-w-0">
          <p className="font-medium text-on-surface truncate">{t('settings.agendasGoogleName')}</p>
          <p className="text-sm text-on-surface-variant truncate">{source.account_hint}</p>
        </div>
        <div className="flex shrink-0 gap-2">
          {needsReconnect && (
            <Button size="sm" variant="primary" onClick={onReconnect} data-testid="calendar-source-reconnect">
              {t('settings.agendasReconnect')}
            </Button>
          )}
          <Button size="sm" variant="secondary" onClick={onDisconnect} data-testid="calendar-source-disconnect">
            {t('settings.agendasDisconnect')}
          </Button>
        </div>
      </div>
      {needsReconnect ? (
        <p className="mt-2 text-sm text-error" data-testid="calendar-source-needs-reauth">
          {t('settings.agendasNeedsReauth')}
        </p>
      ) : (
        <fieldset className="mt-3" disabled={busy}>
          <legend className="text-sm font-medium text-on-surface">{t('settings.agendasCalendarsLegend')}</legend>
          <ul className="mt-1">
            {source.calendars.map((calendar) => (
              <li key={calendar.id}>
                <Checkbox
                  id={`calendar-${source.id}-${calendar.id}`}
                  checked={calendar.selected}
                  onChange={(e) => onToggle(calendar.id, e.target.checked)}
                  label={calendar.name}
                  data-testid="calendar-source-calendar"
                />
              </li>
            ))}
          </ul>
          <p className="mt-1 text-xs text-on-surface-variant">{t('settings.agendasHolidaysNote')}</p>
        </fieldset>
      )}
    </div>
  );
}

/** « Dravr lit »: the calendars Dravr reads, how it reads them, and the Google connect. */
export default function CalendarSourcesSettings() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [returned, setReturned] = useState<'connected' | 'failed' | null>(null);
  const [toDisconnect, setToDisconnect] = useState<CalendarSource | null>(null);
  const [failure, setFailure] = useState<'save' | 'connect' | null>(null);

  const sources = useQuery({
    queryKey: QUERY_KEYS.user.calendarSources(),
    queryFn: () => calendarSourcesApi.list(),
  });
  // The days Dravr reads ahead, for the rules' wording: the server owns the
  // number (`calendar.read_horizon_days`) and the digest carries it. The
  // strip reads the same query, so this asks the server once.
  const horizonDays = useQuery({
    queryKey: QUERY_KEYS.user.calendarDigest(),
    queryFn: () => calendarSourcesApi.digest(),
  }).data?.horizon_days;

  useEffect(() => {
    const outcome = takeCalendarReturn();
    if (outcome === null) return;
    setReturned(outcome);
    void queryClient.invalidateQueries({
      queryKey: QUERY_KEYS.user.calendarSources(),
    });
    void queryClient.invalidateQueries({
      queryKey: QUERY_KEYS.user.calendarDigest(),
    });
  }, [queryClient]);

  const settle = (answer: CalendarSourcesResponse) => {
    queryClient.setQueryData(QUERY_KEYS.user.calendarSources(), answer);
    // What Dravr sees follows which calendars count.
    void queryClient.invalidateQueries({
      queryKey: QUERY_KEYS.user.calendarDigest(),
    });
  };

  const select = useMutation({
    mutationFn: ({ id, calendars }: { id: string; calendars: string[] }) =>
      calendarSourcesApi.setSelection(id, { calendars }),
    onSuccess: (answer) => {
      setFailure(null);
      settle(answer);
    },
    onError: () => setFailure('save'),
  });

  const disconnect = useMutation({
    mutationFn: (id: string) => calendarSourcesApi.disconnect(id),
    onSuccess: (answer) => {
      setToDisconnect(null);
      settle(answer);
    },
    onError: () => {
      setToDisconnect(null);
      setFailure('save');
    },
  });

  const connect = async () => {
    try {
      const { authorize_url: url } = await calendarSourcesApi.connectUrl('google');
      startOAuthInThisTab(url);
    } catch {
      setFailure('connect');
    }
  };

  const toggle = (source: CalendarSource, calendarId: string, selected: boolean) => {
    const calendars = source.calendars
      .filter((calendar) => (calendar.id === calendarId ? selected : calendar.selected))
      .map((calendar) => calendar.id);
    select.mutate({ id: source.id, calendars });
  };

  const list = sources.data?.sources ?? [];

  return (
    <>
      {list.length > 0 && <CalendarStrip />}
      <Section
        title={t('settings.agendasReadTitle')}
        description={t('settings.agendasReadLead')}
        actions={
          list.length > 0 ? (
            <Button size="sm" variant="secondary" onClick={connect} data-testid="calendar-source-add">
              {t('settings.agendasAddGoogle')}
            </Button>
          ) : undefined
        }
      >
        <div data-testid="calendar-sources-settings">
          {returned === 'connected' && (
            <Alert tone="success" role="status" className="mb-3">
              {t('settings.agendasConnected')}
            </Alert>
          )}
          {(returned === 'failed' || failure === 'connect') && (
            <Alert tone="error" role="alert" className="mb-3">
              {t('settings.agendasConnectFailed')}
            </Alert>
          )}
          {failure === 'save' && (
            <Alert tone="error" role="alert" className="mb-3">
              {t('settings.agendasSaveFailed')}
            </Alert>
          )}

          {sources.isError ? (
            <Alert tone="error" role="alert">
              {t('settings.agendasLoadFailed')}
            </Alert>
          ) : list.length === 0 && !sources.isLoading ? (
            <div className="flex flex-col items-start gap-3">
              <EmptyState>{t('settings.agendasEmpty')}</EmptyState>
              <p className="text-xs text-on-surface-variant">{t('settings.agendasUnverifiedNotice')}</p>
              <Button variant="primary" onClick={connect} data-testid="calendar-source-connect">
                {t('settings.agendasConnectGoogle')}
              </Button>
            </div>
          ) : (
            list.map((source) => (
              <SourceRow
                key={source.id}
                source={source}
                busy={select.isPending}
                onToggle={(calendarId, selected) => toggle(source, calendarId, selected)}
                onReconnect={connect}
                onDisconnect={() => setToDisconnect(source)}
              />
            ))
          )}

          <div className="mt-4 pt-4 border-t ghost-border-faint">
            <p className="text-sm font-medium text-on-surface">{t('settings.agendasRulesTitle')}</p>
            <ul className="mt-1 list-disc pl-5 text-sm text-on-surface-variant">
              {horizonDays !== undefined && <li>{t('settings.agendasRuleWhat', { days: horizonDays })}</li>}
              <li>{t('settings.agendasRuleNever')}</li>
              <li>{t('settings.agendasRuleNothingKept')}</li>
              <li>{t('settings.agendasRuleGroups')}</li>
            </ul>
          </div>
        </div>

        <ConfirmDialog
          isOpen={toDisconnect !== null}
          onClose={() => setToDisconnect(null)}
          onConfirm={() => toDisconnect && disconnect.mutate(toDisconnect.id)}
          title={t('settings.agendasDisconnect')}
          message={t('settings.agendasDisconnectConfirm', {
            account: toDisconnect?.account_hint ?? '',
          })}
          confirmLabel={t('settings.agendasDisconnect')}
          variant="danger"
          isLoading={disconnect.isPending}
        />
      </Section>
    </>
  );
}

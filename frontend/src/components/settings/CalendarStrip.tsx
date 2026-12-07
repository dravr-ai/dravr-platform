// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: « Ce que voit Dravr » — the next days of the athlete's calendars as Dravr reads them, drawn from the same digest the agent gets
// ABOUTME: Busy and all-day only; a tapped day lists its titles; a source Dravr could not read is named under the strip (carnet#2035)

import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { CalendarDigestDay, CalendarDigestEntry } from '@pierre/shared-types';
import { calendarSourcesApi } from '../../services/api';
import { Section } from '../ui';

/** The hours a day's box draws: 06:00 to 22:00, where training fits. */
const FIRST_MINUTE = 6 * 60;
const LAST_MINUTE = 22 * 60;
const SPAN = LAST_MINUTE - FIRST_MINUTE;

function clock(minute: number): string {
  const hours = Math.floor(minute / 60);
  return `${String(hours).padStart(2, '0')}:${String(minute % 60).padStart(2, '0')}`;
}

/** A busy stretch as a block inside the day's box, clipped to the hours drawn. */
function segmentStyle(entry: CalendarDigestEntry): { top: string; height: string } | null {
  const from = Math.max(entry.from_minute, FIRST_MINUTE);
  const to = Math.min(entry.to_minute, LAST_MINUTE);
  if (to <= from) return null;
  return {
    top: `${((from - FIRST_MINUTE) / SPAN) * 100}%`,
    height: `${((to - from) / SPAN) * 100}%`,
  };
}

function DayColumn({
  day,
  label,
  selected,
  onSelect,
}: {
  day: CalendarDigestDay;
  label: { short: string; full: string };
  selected: boolean;
  onSelect: () => void;
}) {
  const allDay = day.all_day.length > 0;
  return (
    <button
      type="button"
      onClick={onSelect}
      aria-pressed={selected}
      aria-label={label.full}
      className={`flex min-h-11 flex-col items-stretch gap-1 rounded-md p-1 ${selected ? 'bg-primary-container text-on-primary-container' : 'text-on-surface-variant'}`}
      data-testid="calendar-strip-day"
    >
      <span className={`text-xs text-center ${selected ? 'font-semibold' : ''}`}>{label.short}</span>
      <span className="relative block h-16 w-full overflow-hidden rounded bg-surface-container-lowest border ghost-border-faint">
        {allDay && <span className="absolute inset-0 bg-tertiary-container" />}
        {day.busy.map((entry, i) => {
          const style = segmentStyle(entry);
          return style ? (
            <span
              key={`${i}-${entry.from_minute}-${entry.to_minute}`}
              className="absolute inset-x-0.5 rounded-sm bg-outline-variant"
              style={style}
            />
          ) : null;
        })}
      </span>
    </button>
  );
}

/** What Dravr sees over the next days, from the digest the agent reads too. */
export default function CalendarStrip() {
  const { t, i18n } = useTranslation();
  const [selected, setSelected] = useState(0);
  const digest = useQuery({
    queryKey: QUERY_KEYS.user.calendarDigest(),
    queryFn: () => calendarSourcesApi.digest(),
  });

  if (!digest.data) return null;
  const { days, failed, horizon_days: horizonDays } = digest.data;
  const short = new Intl.DateTimeFormat(i18n.language, {
    weekday: 'narrow',
    day: 'numeric',
    timeZone: 'UTC',
  });
  const full = new Intl.DateTimeFormat(i18n.language, {
    weekday: 'long',
    day: 'numeric',
    month: 'long',
    timeZone: 'UTC',
  });
  const labelOf = (date: string) => {
    const at = new Date(`${date}T12:00:00Z`);
    return { short: short.format(at), full: full.format(at) };
  };
  // One row per week, as many as the horizon the server read spans.
  const weeks = Array.from({ length: Math.ceil(days.length / 7) }, (_, w) => days.slice(w * 7, w * 7 + 7));
  const chosen = days[selected];

  return (
    <Section title={t('settings.agendasSeesTitle')} description={t('settings.agendasSeesLead', { days: horizonDays })}>
      <div data-testid="calendar-strip">
        {weeks.map((week, w) => (
          <div
            key={week[0].date}
            className="mb-2 grid grid-cols-7 gap-1"
            role="group"
            aria-label={labelOf(week[0].date).full}
          >
            {week.map((day, d) => (
              <DayColumn
                key={day.date}
                day={day}
                label={labelOf(day.date)}
                selected={selected === w * 7 + d}
                onSelect={() => setSelected(w * 7 + d)}
              />
            ))}
          </div>
        ))}
        <div className="flex flex-wrap gap-x-4 gap-y-1 text-xs text-on-surface-variant">
          <span className="inline-flex items-center gap-1.5">
            <span aria-hidden="true" className="h-2.5 w-2.5 rounded-sm bg-outline-variant" />
            {t('settings.agendasLegendBusy')}
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span aria-hidden="true" className="h-2.5 w-2.5 rounded-sm bg-tertiary-container" />
            {t('settings.agendasLegendAllDay')}
          </span>
        </div>

        {chosen && (
          <div className="mt-3 pt-3 border-t ghost-border-faint" data-testid="calendar-strip-detail">
            <p className="font-medium text-on-surface">{labelOf(chosen.date).full}</p>
            {chosen.all_day.length === 0 && chosen.busy.length === 0 ? (
              <p className="text-sm text-on-surface-variant">{t('settings.agendasDayEmpty')}</p>
            ) : (
              <ul className="text-sm text-on-surface">
                {chosen.all_day.map((entry, i) => (
                  <li key={`all-${i}`}>
                    {entry.title ?? t('settings.agendasLegendAllDay')}{' '}
                    <span className="text-on-surface-variant">{t('settings.agendasLegendAllDay')}</span>
                  </li>
                ))}
                {chosen.busy.map((entry, i) => (
                  <li key={`${i}-${entry.from_minute}-${entry.to_minute}`}>
                    {entry.title ?? t('settings.agendasLegendBusy')}{' '}
                    <span className="text-on-surface-variant">
                      {clock(entry.from_minute)}–{clock(entry.to_minute)}
                    </span>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}

        {failed.map((source) => (
          <p
            key={`${source.kind}-${source.account_hint}`}
            className="mt-2 text-sm text-on-surface-variant"
            data-testid="calendar-strip-failed"
          >
            {t('settings.agendasSourceFailed', {
              account: source.account_hint,
            })}
          </p>
        ))}
      </div>
    </Section>
  );
}

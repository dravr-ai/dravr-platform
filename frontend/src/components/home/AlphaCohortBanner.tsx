// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Home's alpha banner: a quiet strip above the composer naming the last day an alpha tester's replies stay uncapped (carnet#2026)
// ABOUTME: Shown only while the athlete's alpha membership holds; the day is the one an admin typed, written in the app's language

import { useId } from 'react';
import { Sparkles } from 'lucide-react';
import { useQuery } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { alphaBannerUntil } from '@pierre/shared-types';
import { formatCivilDate } from '@pierre/ui-logic';
import { athleteApi } from '../../services/api';

/** "January 31, 2027": the banner names the year, since the window spans one. */
const BANNER_DATE: Intl.DateTimeFormatOptions = { day: 'numeric', month: 'long', year: 'numeric' };

/** A membership changes only when an admin moves it: read it once an hour. */
const COHORT_STALE_MS = 60 * 60 * 1000;

/**
 * Information, not an offer: one sentence and a line under it, nothing to
 * press (DESIGN.md, the dravr-ux rules). It shows while the alpha membership
 * holds and goes away on its own the day after it ends; an account in no
 * cohort, a staff account and a failed read show nothing.
 */
export function AlphaCohortBanner() {
  const { t, language } = useTranslation();
  const titleId = useId();
  const { data } = useQuery({
    queryKey: QUERY_KEYS.user.ownCohort(),
    queryFn: () => athleteApi.getOwnCohort(),
    staleTime: COHORT_STALE_MS,
    retry: false,
  });

  const until = alphaBannerUntil(data);
  if (until === null) return null;
  const date = formatCivilDate(until, language, BANNER_DATE);
  // An admin can end the founding offer before the access ends (carnet#1062).
  const bodyKey = data?.founding_offer ? 'cohort.banner.body' : 'cohort.banner.bodyWithoutOffer';

  return (
    <div className="bg-surface px-4 md:px-6" data-testid="alpha-cohort-banner">
      <section
        aria-labelledby={titleId}
        className="mx-auto flex max-w-[720px] items-start gap-2.5 border-t ghost-border pt-3 lg:gap-3 lg:py-3.5"
      >
        <Sparkles className="mt-0.5 h-[18px] w-[18px] shrink-0 text-on-surface-variant" aria-hidden="true" />
        <div className="flex min-w-0 flex-col gap-0.5">
          <p id={titleId} className="text-sm font-medium text-on-surface">
            {t('cohort.banner.title')}
          </p>
          <p className="text-xs text-outline">{t(bodyKey, { date })}</p>
        </div>
      </section>
    </div>
  );
}

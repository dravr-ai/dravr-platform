// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The season over a plan's two weeks — one band per phase, as long as its weeks, the current one lit and named
// ABOUTME: Drawn by the coach's athlete workspace and the athlete's own Plan tab, over the same plan card (carnet#1816, #1843)

import { clsx } from 'clsx';
import { useTranslation, type TFunction } from '@pierre/i18n';
import type { WorkoutPlan } from '@pierre/shared-types';
import { PhaseBand } from '../PhaseBand';
import { phaseClass } from '../phaseStyle';

/** A phase as its band and the caption name it: « Préparation · 2 sem ». */
function phaseName(phase: WorkoutPlan['phases'][number], t: TFunction): string {
  return `${t(`plan.card.phase.${phase.kind}`)} · ${t('plan.card.weeksShort', { count: phase.weeks })}`;
}

/**
 * The season: one band per phase, as long as its weeks, the current one lit,
 * and a caption naming the current one, since a short phase's band is too
 * narrow to carry its own name. Nothing for a plan with no phases.
 */
export function SeasonBand({ plan }: { plan: WorkoutPlan }) {
  const { t } = useTranslation();
  if (plan.phases.length === 0) return null;
  const current = plan.phases.find((phase) => phase.current);
  return (
    <div className="flex flex-col gap-1.5" data-testid="workspace-season">
      <div className="flex gap-[3px]" role="img" aria-label={current ? phaseName(current, t) : t('plan.card.season')}>
        {plan.phases.map((phase) => (
          <PhaseBand
            key={`${phase.kind}-${phase.start}`}
            style={{ flex: `${Math.max(1, phase.weeks)} 1 0` }}
            className={clsx(
              'h-[22px] min-w-0 rounded-[5px] text-xs font-medium',
              phase.current
                ? 'bg-primary-container text-on-primary-container ring-1 ring-primary'
                : phaseClass(phase.kind),
            )}
            label={phaseName(phase, t)}
            data-kind={phase.kind}
          />
        ))}
      </div>
      {current && (
        <p aria-hidden="true" className="m-0 text-xs text-on-surface-variant">
          <span className="font-medium text-on-surface">{phaseName(current, t)}</span>
          {' · '}
          {t('plan.card.now')}
        </p>
      )}
    </div>
  );
}

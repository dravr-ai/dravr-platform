// ABOUTME: The one-tap sport choices — the row onboarding's Your team step and Home's goal sheet both ask with
// ABOUTME: Controlled and stateless: the host decides what a tap saves

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useTranslation } from '@pierre/i18n';
import { ONBOARDING_SPORTS, SPORT_LABEL_KEY, type OnboardingSport } from '@pierre/shared-constants';

interface SportChipsProps {
  /** The sport shown as picked; anything outside the list lights no chip. */
  value: string;
  onPick: (sport: OnboardingSport) => void;
  /** Id of the text that asks the question. */
  labelledBy: string;
}

export function SportChips({ value, onPick, labelledBy }: SportChipsProps) {
  const { t } = useTranslation();
  return (
    <div role="group" aria-labelledby={labelledBy} className="mt-3 flex flex-wrap gap-2">
      {ONBOARDING_SPORTS.map((option) => {
        const selected = value === option;
        return (
          <button
            key={option}
            type="button"
            aria-pressed={selected}
            onClick={() => onPick(option)}
            className={`touch-target rounded-full border px-4 py-1.5 text-sm transition-colors focus-ring ${
              selected
                ? 'border-primary bg-primary text-on-primary'
                : 'border-outline-variant bg-surface-container-low text-on-surface hover:border-primary'
            }`}
          >
            {t(SPORT_LABEL_KEY[option])}
          </button>
        );
      })}
    </div>
  );
}

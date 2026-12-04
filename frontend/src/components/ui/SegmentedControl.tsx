// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Two or three pressed-state buttons in one pill — a view or a mode picked, exactly one pressed at a time — and the count badge an option carries
// ABOUTME: Coach Home's "Mes athlètes / Mon entraînement" and the day editor's "This session / From a family" (DESIGN.md "Segmented controls and radio groups")

import { clsx } from 'clsx';
import { badgeLabel } from '@pierre/shared-constants';

export interface SegmentedOption<T extends string> {
  value: T;
  label: string;
  /**
   * A count beside the label (« Mes athlètes 3 »), shown when above zero;
   * `label` is what a screen reader hears in its place.
   */
  badge?: { count: number; label: string };
  'data-testid'?: string;
}

export interface SegmentedControlProps<T extends string> {
  value: T;
  options: readonly SegmentedOption<T>[];
  /** Called with the option pressed, never with the one already pressed. */
  onChange: (value: T) => void;
  /** Names the group, when its options' own words do not say what the choice is about. */
  'aria-label'?: string;
  /** Fill the row, each option an equal share, at least 36px tall: a label too long for its share wraps rather than overflows. */
  stretch?: boolean;
  className?: string;
  'data-testid'?: string;
}

const BUTTON = 'rounded-lg px-3 text-sm transition-colors focus-ring-visible';

/**
 * The pressed option sits on the lowest surface tier, edged in
 * `outline-variant`, over the pill's `surface-container-high`; the others are
 * ink on the pill. `aria-pressed` carries the state, so a reader hears which
 * one holds.
 */
export function SegmentedControl<T extends string>({
  value,
  options,
  onChange,
  'aria-label': ariaLabel,
  stretch = false,
  className,
  'data-testid': testId,
}: SegmentedControlProps<T>) {
  return (
    <div
      role="group"
      aria-label={ariaLabel}
      data-testid={testId}
      className={clsx('flex rounded-[10px] bg-surface-container-high p-0.5', stretch && 'w-full', className)}
    >
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          aria-pressed={value === option.value}
          data-testid={option['data-testid']}
          onClick={() => value !== option.value && onChange(option.value)}
          className={clsx(
            BUTTON,
            stretch ? 'min-h-9 flex-1 py-1 leading-tight' : 'h-7',
            value === option.value
              ? 'bg-surface-container-lowest font-semibold text-on-surface ring-1 ring-outline-variant'
              : 'font-medium text-on-surface-variant hover:text-on-surface',
          )}
        >
          {option.label}
          {option.badge !== undefined && option.badge.count > 0 && <CountBadge {...option.badge} />}
        </button>
      ))}
    </div>
  );
}

/** A count beside a label: the digits shown, the label heard. */
export function CountBadge({ count, label }: { count: number; label: string }) {
  return (
    <span
      data-testid="count-badge"
      className="ml-1.5 inline-flex h-[18px] min-w-[18px] items-center justify-center rounded-full bg-primary px-1 align-middle text-xs font-semibold text-on-primary"
    >
      <span aria-hidden="true">{badgeLabel(count)}</span>
      <span className="sr-only">{label}</span>
    </span>
  );
}

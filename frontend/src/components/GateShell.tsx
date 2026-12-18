// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The full-screen card the sign-in gates share: the legal acceptance, the plan step, the payment's confirmation
// ABOUTME: Logo, title and intro centred on a lowest-surface card; the gate's own content and an optional card below

import type { ReactNode } from 'react';
import { DravrLogo } from './DravrLogo';

interface GateShellProps {
  /** The page's own test id. */
  testId: string;
  title: ReactNode;
  intro?: ReactNode;
  /** The intro paragraph's test id, for a gate whose specs read it. */
  introTestId?: string;
  /** Widens the card for a gate that lays out choices side by side. */
  wide?: boolean;
  children?: ReactNode;
  /** A second card under the first, for what the gate offers besides its question. */
  below?: ReactNode;
}

/** One sign-in gate's page. */
export function GateShell({ testId, title, intro, introTestId, wide = false, children, below }: GateShellProps) {
  return (
    <div
      className="min-h-dvh flex items-center justify-center py-12 px-4 sm:px-6 lg:px-8 bg-surface pad-safe-top"
      data-testid={testId}
    >
      <div className={`${wide ? 'max-w-4xl' : 'max-w-md'} w-full`}>
        <div className="rounded-xl border ghost-border overflow-hidden relative bg-surface-container-lowest">
          <div className="px-8 py-10 space-y-6">
            <div className="flex flex-col items-center text-center">
              <DravrLogo size={64} />
              <h1 className="mt-4 text-xl font-bold text-on-surface tracking-tight">{title}</h1>
              {intro != null && (
                <p className="mt-2 text-sm text-on-surface-variant" data-testid={introTestId}>
                  {intro}
                </p>
              )}
            </div>
            {children}
          </div>
        </div>
        {below}
      </div>
    </div>
  );
}

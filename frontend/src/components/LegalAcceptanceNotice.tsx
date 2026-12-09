// ABOUTME: The dismissible notice of updated Terms and Privacy during a bump's notice period: asked, not refused (carnet#1081)
// ABOUTME: Names the day they take effect, records the acceptance like the accept screen, and stays dismissed for the browser session

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useState } from 'react';
import type { LegalStatus } from '@pierre/shared-types';
import { useTranslation } from '@pierre/i18n';
import { formatCivilDate } from '@pierre/ui-logic';
import { useLegalAcceptance } from '../hooks/useLegalAcceptance';
import { dismissLegalNotice, legalNoticeDismissed } from '../utils/legalAcceptance';
import LegalAcceptanceBox from './LegalAcceptanceBox';
import { Alert, Button } from './ui';

/**
 * The notice an account sees while new Terms and Privacy versions are owed
 * but its earlier acceptance is still in force (`legal.outstanding` and not
 * `legal.blocking`). The app stays usable around it; past
 * `required.effective_at` the server refuses the session and the full-screen
 * accept screen takes over.
 */
export default function LegalAcceptanceNotice({ status }: { status: LegalStatus }) {
  const { t, language } = useTranslation();
  const [dismissed, setDismissed] = useState(() => legalNoticeDismissed(status.required));
  const { checked, setChecked, saving, failed, accept } = useLegalAcceptance(status);

  if (dismissed) return null;

  const dismiss = () => {
    dismissLegalNotice(status.required);
    setDismissed(true);
  };
  const date = formatCivilDate(status.required.effective_at, language, { dateStyle: 'long' });

  return (
    <div
      data-testid="legal-notice"
      className="border-b ghost-border bg-surface-container-low/80 px-4 py-3 md:ml-[var(--shell-aside-width,0px)]"
    >
      <div className="mx-auto flex max-w-3xl items-start gap-3">
        <div className="min-w-0 flex-1 space-y-3">
          <p className="text-sm font-medium text-on-surface" data-testid="legal-notice-text">
            {t('legal.acceptBy', { date })}
          </p>
          <LegalAcceptanceBox
            id="legalNoticeAcceptance"
            requirement={status.required}
            checked={checked}
            onChange={setChecked}
          />
          {failed && (
            <Alert tone="error" role="alert" aria-live="polite" className="border px-3 py-2">
              {t('legal.acceptFailed')}
            </Alert>
          )}
          <Button size="sm" variant="gradient" onClick={() => void accept()} loading={saving} disabled={!checked}>
            {t('legal.acceptButton')}
          </Button>
        </div>
        <button
          type="button"
          onClick={dismiss}
          aria-label={t('app.dismiss')}
          data-testid="legal-notice-dismiss"
          className="inline-flex h-11 w-11 flex-shrink-0 items-center justify-center rounded-lg text-on-surface-variant transition-colors hover:text-on-surface focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary"
        >
          <svg className="h-4 w-4" aria-hidden="true" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" />
          </svg>
        </button>
      </div>
    </div>
  );
}

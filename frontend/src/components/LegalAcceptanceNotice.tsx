// ABOUTME: The dismissible notice of Terms and Privacy an account owes but is not refused for: a bump's notice, or an existing account (carnet#1081)
// ABOUTME: Names the day they take effect when there is one, records the acceptance like the accept screen, and stays dismissed for the browser session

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
 * The notice an account sees while it owes the Terms and Privacy but is not
 * refused for them (`legal.outstanding` and not `legal.blocking`). The app
 * stays usable around it. During a bump's notice it names
 * `required.effective_at`, past which the server refuses the session and the
 * full-screen accept screen takes over. An account that existed before the
 * gate (`legal.ask_only`) is never refused, so it is asked with no day.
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
  const effectiveAt = status.ask_only ? null : status.required.effective_at;
  const text =
    effectiveAt === null
      ? t('legal.askIntro')
      : t('legal.acceptBy', { date: formatCivilDate(effectiveAt, language, { dateStyle: 'long' }) });

  return (
    <div
      data-testid="legal-notice"
      className="border-b ghost-border bg-surface-container-low/80 px-4 py-3 md:ml-[var(--shell-aside-width,0px)]"
    >
      <div className="mx-auto flex max-w-3xl items-start gap-3">
        <div className="min-w-0 flex-1 space-y-3">
          <p className="text-sm font-medium text-on-surface" data-testid="legal-notice-text">
            {text}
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

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Home's one question about What's new by email, a quiet strip above the composer (carnet#2016, canvas E and I)
// ABOUTME: Two text buttons, never a filled one: « Oui, écris-moi » turns the weekly email on, « Pas maintenant » stops the asking

import { useId } from 'react';
import { Mail } from 'lucide-react';
import { useTranslation } from '@pierre/i18n';
import { describeApiError } from '@pierre/ui-logic';
import { useErrorToast, useSuccessToast } from '../ui';
import { useProductUpdatesPreferences, useWhatsNewEnabled } from '../../hooks/useWhatsNew';

const TEXT_BUTTON =
  'flex h-8 shrink-0 items-center rounded-lg px-2.5 text-sm transition-colors hover:bg-surface-container-low disabled:opacity-50 focus-ring touch-target';

/**
 * An offer the athlete may not want is quiet and dismissible (DESIGN.md, the
 * dravr-ux rules): a sentence, a line under it, and two words to answer with.
 * Either answer is stored on the server, so the strip never comes back, on
 * this browser or another. Below `lg` the answers drop under the sentence and
 * take the 44px floor.
 */
export function WhatsNewAsk() {
  const { t } = useTranslation();
  const titleId = useId();
  const { enabled } = useWhatsNewEnabled();
  const { preferences, setFrequency, dismissAsk, isSaving } = useProductUpdatesPreferences(enabled);
  const showSuccess = useSuccessToast();
  const showError = useErrorToast();

  if (!enabled || preferences === null || !preferences.enabled || !preferences.ask_pending) {
    return null;
  }

  const answer = async (write: () => Promise<unknown>, confirmation: string | null) => {
    try {
      await write();
      if (confirmation !== null) showSuccess(confirmation);
    } catch (err) {
      showError(describeApiError(err, { t, fallbackKey: 'errors.unknown' }));
    }
  };

  return (
    <div className="bg-surface px-4 md:px-6" data-testid="whats-new-ask">
      <section
        aria-labelledby={titleId}
        className="mx-auto flex max-w-[720px] flex-col gap-1.5 border-t ghost-border pt-3 lg:flex-row lg:items-start lg:gap-3 lg:py-3.5"
      >
        <div className="flex min-w-0 flex-1 items-start gap-2.5 lg:gap-3">
          <Mail className="mt-0.5 h-[18px] w-[18px] shrink-0 text-on-surface-variant" aria-hidden="true" />
          <div className="flex min-w-0 flex-col gap-0.5">
            <p id={titleId} className="text-sm font-medium text-on-surface">
              {t('whatsNew.ask.question')}
            </p>
            <p className="text-xs text-outline">{t('whatsNew.ask.helper')}</p>
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1 pl-5 lg:pl-0">
          <button
            type="button"
            data-testid="whats-new-ask-yes"
            disabled={isSaving}
            onClick={() => void answer(() => setFrequency('weekly', 'in_app_ask'), t('whatsNew.ask.confirmed'))}
            className={`${TEXT_BUTTON} font-semibold text-primary hover:text-primary-hover`}
          >
            {t('whatsNew.ask.yes')}
          </button>
          <button
            type="button"
            data-testid="whats-new-ask-not-now"
            disabled={isSaving}
            onClick={() => void answer(dismissAsk, null)}
            className={`${TEXT_BUTTON} font-medium text-on-surface-variant hover:text-on-surface`}
          >
            {t('whatsNew.ask.notNow')}
          </button>
        </div>
      </section>
    </div>
  );
}

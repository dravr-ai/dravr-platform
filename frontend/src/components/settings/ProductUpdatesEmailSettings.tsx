// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: « Nouveautés par courriel » in the notifications pane — every week, major launches only, or no (carnet#2015, canvas H)
// ABOUTME: Saved with source `settings`; the footer says what the choice does not cover and links the policy's section

import { useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import { describeApiError } from '@pierre/ui-logic';
import { PRODUCT_UPDATES_FREQUENCY_CHOICES, productUpdatesPolicyUrl } from '@pierre/shared-constants';
import type { ProductUpdatesEmailFrequency } from '@pierre/shared-types';
import { Radio, Section, useErrorToast } from '../ui';
import { useProductUpdatesPreferences, useWhatsNewEnabled } from '../../hooks/useWhatsNew';

/**
 * The email choice, a radio group read as rows
 * (DESIGN.md "Segmented controls and radio groups"):
 * each option's name with what it means under it. The picked row moves at
 * once and the write follows; a refused write puts the stored choice back and
 * says why. Absent for an account without What's new.
 */
export default function ProductUpdatesEmailSettings() {
  const { t, language } = useTranslation();
  const { enabled } = useWhatsNewEnabled();
  const { preferences, isError, setFrequency, isSaving } = useProductUpdatesPreferences(enabled);
  const showError = useErrorToast();
  const [picked, setPicked] = useState<ProductUpdatesEmailFrequency | null>(null);

  if (!enabled) return null;
  if (preferences === null) {
    return isError ? (
      <p className="text-sm text-error" data-testid="product-updates-settings-error">
        {t('errors.unknown')}
      </p>
    ) : null;
  }
  if (!preferences.enabled) return null;

  const current = picked ?? preferences.email_frequency;
  const choose = async (frequency: ProductUpdatesEmailFrequency) => {
    if (frequency === current) return;
    setPicked(frequency);
    try {
      await setFrequency(frequency, 'settings');
    } catch (err) {
      showError(describeApiError(err, { t, fallbackKey: 'errors.unknown' }));
    } finally {
      setPicked(null);
    }
  };

  return (
    <Section
      title={t('whatsNew.settings.emailTitle')}
      description={t('whatsNew.settings.emailDescription', { email: preferences.email })}
      data-testid="product-updates-settings"
    >
      <fieldset className="flex flex-col">
        <legend className="sr-only">{t('whatsNew.settings.emailTitle')}</legend>
        {PRODUCT_UPDATES_FREQUENCY_CHOICES.map((choice) => (
          <div key={choice.value} className="border-b ghost-border-faint py-3 last:border-b-0">
            <Radio
              name="product-updates-frequency"
              value={choice.value}
              checked={current === choice.value}
              disabled={isSaving}
              onChange={() => void choose(choice.value)}
              label={t(choice.labelKey)}
              labelClassName="font-medium text-on-surface"
              description={t(choice.hintKey)}
              data-testid={`product-updates-frequency-${choice.value}`}
            />
          </div>
        ))}
      </fieldset>
      <p className="mt-3 text-xs text-outline">
        {t('whatsNew.settings.footer')}{' '}
        <a
          href={productUpdatesPolicyUrl(language)}
          target="_blank"
          rel="noopener noreferrer"
          data-testid="product-updates-privacy-link"
          className="rounded font-medium text-primary underline-offset-2 hover:text-primary-hover hover:underline focus-ring"
        >
          {t('whatsNew.settings.privacyLink')}
        </a>
      </p>
    </Section>
  );
}

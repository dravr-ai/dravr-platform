// ABOUTME: The required Terms and Privacy box with the 16+ confirmation, linking the server's own pages (carnet#1081)
// ABOUTME: Shared by the register form, the invitation form and the accept screen, so all three ask the same thing the same way
// ABOUTME: Also the error with a retry the two sign-up forms show in its place when the versions could not be read

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import type { LegalRequirement } from '@pierre/shared-types';
import { Trans, useTranslation } from '@pierre/i18n';
import { Alert, Button, Checkbox } from './ui';

const LINK =
  'text-primary hover:text-primary-fixed-dim font-medium underline underline-offset-2';

/**
 * One box, required: the person agrees to the Terms and the Privacy Policy and
 * confirms the minimum age in one act. The versions and links are the
 * server's (`requirement`), never a client copy, so the box always names the
 * text the server will record.
 *
 * Kept apart from the analytics and What's new opt-ins: those are free
 * choices, this one is the condition of using Dravr.
 */
export default function LegalAcceptanceBox({
  requirement,
  checked,
  onChange,
  id = 'legalAcceptance',
}: {
  requirement: LegalRequirement;
  checked: boolean;
  onChange: (checked: boolean) => void;
  id?: string;
}) {
  return (
    <Checkbox
      id={id}
      name="legalAcceptance"
      data-testid="legal-acceptance-box"
      required
      checked={checked}
      onChange={(e) => onChange(e.target.checked)}
      label={
        <Trans
          i18nKey="legal.acceptLabel"
          components={{
            terms: (
              <a href={requirement.terms_url} target="_blank" rel="noopener noreferrer" className={LINK} />
            ),
            privacy: (
              <a href={requirement.privacy_url} target="_blank" rel="noopener noreferrer" className={LINK} />
            ),
          }}
        />
      }
    />
  );
}


/**
 * What a sign-up form shows where the box would be when the server's versions
 * could not be read: no account can be created without accepting them, so the
 * form stays blocked until a retry brings them (carnet#1081).
 */
export function LegalLoadFailed({ onRetry, retrying }: { onRetry: () => void; retrying: boolean }) {
  const { t } = useTranslation();
  return (
    <Alert
      tone="error"
      role="alert"
      aria-live="polite"
      className="border px-4 py-3 space-y-3"
      data-testid="legal-load-failed"
    >
      <p>{t('legal.loadFailed')}</p>
      <Button type="button" variant="secondary" size="sm" loading={retrying} onClick={onRetry}>
        {t('common.retry')}
      </Button>
    </Alert>
  );
}

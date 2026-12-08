// ABOUTME: Full-screen accept screen for a signed-in account that owes the Terms and Privacy acceptance with the 16+ confirmation
// ABOUTME: Shown ahead of every other screen (Pending and admin included) while the session's legal.outstanding is true (carnet#1081)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useState } from 'react';
import type { LegalStatus } from '@pierre/shared-types';
import { useTranslation } from '@pierre/i18n';
import { useAuth } from '../hooks/useAuth';
import { authApi, userApi } from '../services/api';
import { isLegalAcceptanceRefusal, legalAcceptanceOf } from '../utils/legalAcceptance';
import LegalAcceptanceBox from './LegalAcceptanceBox';
import { DravrLogo } from './DravrLogo';
import { Alert, Button } from './ui';

const REQUIRED_HINT_ID = 'legal-accept-required';

/**
 * The accept screen. `status` is the session's `legal`: an account that never
 * accepted reads the first-time intro, one that accepted older versions the
 * "changed" intro. Agreeing records the acceptance and puts the status the
 * server answers into the session, which lifts the screen. Sign out is the
 * way out for a person who does not agree.
 */
export default function LegalAcceptanceGate({ status }: { status: LegalStatus }) {
  const { t, language } = useTranslation();
  const { updateUser, logout } = useAuth();
  const [checked, setChecked] = useState(false);
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);

  const handleAccept = async () => {
    if (!checked || saving) return;
    setSaving(true);
    setFailed(false);
    try {
      const legal = await userApi.acceptLegal(legalAcceptanceOf(status.required, language), 'web');
      updateUser({ legal });
    } catch (err) {
      setFailed(true);
      // The versions moved while the screen was open: re-read the session so
      // the box names the current ones, and ask again.
      if (isLegalAcceptanceRefusal(err)) {
        setChecked(false);
        authApi
          .getSession()
          .then(({ user }) => {
            if (user.legal) updateUser({ legal: user.legal });
          })
          .catch(() => {});
      }
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="min-h-dvh flex items-center justify-center py-12 px-4 sm:px-6 lg:px-8 bg-surface pad-safe-top"
      data-testid="legal-acceptance-gate"
    >
      <div className="max-w-md w-full">
        <div className="rounded-xl border ghost-border overflow-hidden relative bg-surface-container-lowest">
          <div className="px-8 py-10 space-y-6">
            <div className="flex flex-col items-center text-center">
              <DravrLogo size={64} />
              <h1 className="mt-4 text-xl font-bold text-on-surface tracking-tight">
                {t('legal.gateTitle')}
              </h1>
              <p className="mt-2 text-sm text-on-surface-variant" data-testid="legal-gate-intro">
                {status.accepted ? t('legal.gateUpdatedIntro') : t('legal.gateIntro')}
              </p>
            </div>

            {failed && (
              <Alert tone="error" role="alert" aria-live="polite" className="border px-4 py-3">
                {t('legal.acceptFailed')}
              </Alert>
            )}

            <LegalAcceptanceBox requirement={status.required} checked={checked} onChange={setChecked} />

            <div className="space-y-3">
              {!checked && (
                <p id={REQUIRED_HINT_ID} className="text-xs text-on-surface-variant">
                  {t('legal.acceptRequired')}
                </p>
              )}
              <Button
                size="lg"
                variant="gradient"
                onClick={handleAccept}
                loading={saving}
                disabled={!checked}
                aria-describedby={checked ? undefined : REQUIRED_HINT_ID}
                className="w-full"
              >
                {t('legal.acceptButton')}
              </Button>
              <Button size="lg" variant="secondary" onClick={logout} className="w-full">
                {t('auth.signOutButton')}
              </Button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

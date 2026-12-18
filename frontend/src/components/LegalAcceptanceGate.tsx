// ABOUTME: Full-screen accept screen for a signed-in account that owes the Terms and Privacy acceptance with the 16+ confirmation
// ABOUTME: Shown ahead of every other screen (Pending and admin included) while legal.blocking; offers export and deletion too (carnet#1081)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import type { LegalStatus } from '@pierre/shared-types';
import { useTranslation } from '@pierre/i18n';
import { useAuth } from '../hooks/useAuth';
import { useLegalAcceptance } from '../hooks/useLegalAcceptance';
import AccountDeletionSection from './AccountDeletionSection';
import DataExportSection from './DataExportSection';
import LegalAcceptanceBox from './LegalAcceptanceBox';
import { GateShell } from './GateShell';
import { Alert, Button } from './ui';

const REQUIRED_HINT_ID = 'legal-accept-required';

/**
 * The accept screen. `status` is the session's `legal`: an account that never
 * accepted reads the first-time intro, one that accepted older versions the
 * "changed" intro. Agreeing records the acceptance and puts the status the
 * server answers into the session, which lifts the screen. A person who does
 * not agree can sign out, download their data or delete their account: the
 * privacy pane's own export and deletion, both open to an owing account. A
 * Pending account is refused both for its state, so it is offered sign-out
 * alone.
 */
export default function LegalAcceptanceGate({ status }: { status: LegalStatus }) {
  const { t } = useTranslation();
  const { logout, user } = useAuth();
  const { checked, setChecked, saving, failed, accept } = useLegalAcceptance(status);

  return (
    <GateShell
      testId="legal-acceptance-gate"
      title={t('legal.gateTitle')}
      intro={status.accepted ? t('legal.gateUpdatedIntro') : t('legal.gateIntro')}
      introTestId="legal-gate-intro"
      below={
        user?.user_status !== 'pending' && (
          <div
            className="mt-6 rounded-xl border ghost-border bg-surface-container-lowest px-8 py-6 space-y-6"
            data-testid="legal-gate-way-out"
          >
            <DataExportSection />
            <AccountDeletionSection />
          </div>
        )
      }
    >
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
          onClick={() => void accept()}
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
    </GateShell>
  );
}

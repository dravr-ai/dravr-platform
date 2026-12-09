// ABOUTME: Records the Terms and Privacy acceptance a ticked box gives, for the accept screen and the notice alike (carnet#1081)
// ABOUTME: Puts the status the server answers into the session; versions that moved meanwhile re-read the session and ask again

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useState } from 'react';
import type { LegalStatus } from '@pierre/shared-types';
import { useTranslation } from '@pierre/i18n';
import { useAuth } from './useAuth';
import { authApi, userApi } from '../services/api';
import { isLegalAcceptanceRefusal, legalAcceptanceOf } from '../utils/legalAcceptance';

/** The box, its write, and whether that write failed. */
export interface LegalAcceptance {
  checked: boolean;
  setChecked: (checked: boolean) => void;
  saving: boolean;
  failed: boolean;
  accept: () => Promise<void>;
}

/**
 * Accept `status.required` once the box is ticked. Agreeing records the
 * acceptance from the web and puts the status the server answers into the
 * session, which lifts the screen or the notice.
 */
export function useLegalAcceptance(status: LegalStatus): LegalAcceptance {
  const { language } = useTranslation();
  const { updateUser } = useAuth();
  const [checked, setChecked] = useState(false);
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);

  const accept = async () => {
    if (!checked || saving) return;
    setSaving(true);
    setFailed(false);
    try {
      const legal = await userApi.acceptLegal(legalAcceptanceOf(status.required, language), 'web');
      updateUser({ legal });
    } catch (err) {
      setFailed(true);
      // The versions moved while the box was open: re-read the session so
      // the box names the current ones, and ask again. A failed read leaves
      // the error said and the box as it was.
      if (isLegalAcceptanceRefusal(err)) {
        setChecked(false);
        authApi
          .getSession()
          .then(({ user }) => {
            if (user.legal) updateUser({ legal: user.legal });
          })
          .catch(() => undefined);
      }
    } finally {
      setSaving(false);
    }
  };

  return { checked, setChecked, saving, failed, accept };
}

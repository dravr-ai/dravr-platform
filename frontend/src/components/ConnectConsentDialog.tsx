// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The consents a connect offers without requiring them (Garmin's AI use and workout transfer, a relay's Garmin AI use), asked before it starts
// ABOUTME: Every box starts unticked and Continue is never held: the connect goes through with none, carrying the ticked keys

import { useEffect, useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import { GARMIN_CONSENT_KEYS, type ConnectConsent, type ConnectConsentCopy } from '@pierre/shared-constants';
import type { ConsentAudience } from '../utils/pendingConnectConsents';
import ConnectConsentFields from './ConnectConsentFields';
import { Button, Modal, ModalActions } from './ui';

interface ConnectConsentDialogProps {
  open: boolean;
  /** The boxes the connect offers, as the card serves them (`connectConsentBoxes`). */
  consents: readonly ConnectConsent[];
  /** The title, intro and coach note around the boxes (`connectConsentCopy`). */
  copy: ConnectConsentCopy;
  /** The service being connected, as the copy's `{{provider}}` names it. */
  providerName: string;
  /** Who is connecting: a coach also reads the copy's coach note, when it has one. */
  audience?: ConsentAudience;
  onCancel: () => void;
  /**
   * The athlete continued, with the keys of the boxes they ticked — none is
   * an answer too. Called inside the Continue click, so a connect started
   * from it stays within the browser's user gesture.
   */
  onContinue: (keys: string[]) => void;
}

/**
 * Asks the consents a connect offers (carnet#1157, carnet#1390, carnet#1953):
 * the copy's title as the dialog's, then `ConnectConsentFields`, one unticked
 * box per consent with its hint and, when it has one, the policy it links to.
 */
export default function ConnectConsentDialog({
  open,
  consents,
  copy,
  providerName,
  audience,
  onCancel,
  onContinue,
}: ConnectConsentDialogProps) {
  const { t } = useTranslation();
  const [ticked, setTicked] = useState<ReadonlySet<string>>(new Set());

  // Each opening asks afresh: nothing ticked on a previous connect carries over.
  useEffect(() => {
    if (open) setTicked(new Set());
  }, [open]);

  const toggle = (key: string, checked: boolean) =>
    setTicked((current) => {
      const next = new Set(current);
      if (checked) next.add(key);
      else next.delete(key);
      return next;
    });

  return (
    <Modal isOpen={open} onClose={onCancel} title={t(copy.titleKey, { provider: providerName })} size="md">
      <ConnectConsentFields
        consents={consents}
        copy={copy}
        providerName={providerName}
        audience={audience}
        ticked={ticked}
        onToggle={toggle}
      />
      <ModalActions className="mt-6">
        <Button variant="secondary" onClick={onCancel}>
          {t('common.cancel')}
        </Button>
        <Button
          variant="primary"
          onClick={() => onContinue(consents.filter((c) => ticked.has(c.key)).map((c) => c.key))}
          data-testid="connect-consent-continue"
        >
          {t(GARMIN_CONSENT_KEYS.continue)}
        </Button>
      </ModalActions>
    </Modal>
  );
}

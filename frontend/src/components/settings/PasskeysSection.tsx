// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Security's Passkeys group — each passkey with its hold, an emailed link to add one or replace them all, cancel or remove one
// ABOUTME: A passkey on hold is cancelled; one past it is removed with a proof by a passkey on this device (carnet#1849)

import { useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import { apiErrorStatus, describeApiError } from '@pierre/ui-logic';
import { formatDate, formatDateTime } from '@pierre/chat-utils';
import type { PasskeyLinkPurpose, PasskeySummary } from '@pierre/shared-types';
import { Alert, Button, ConfirmDialog, EmptyState, Section, useErrorToast } from '../ui';
import {
  PASSKEYS_UNAVAILABLE,
  usePasskeyActions,
  usePasskeys,
  type PasskeyRemovalOutcome,
} from '../../hooks/usePasskeys';
import { useAuth } from '../../hooks/useAuth';
import { passkeysSupported } from '../../utils/webauthn';

/** The id of the line that says why Remove is off. */
const UNSUPPORTED_LINE_ID = 'passkeys-unsupported';

/** Whether the passkey is still on its hold: it confirms nothing yet, and removing it cancels it. */
function onHold(passkey: PasskeySummary): boolean {
  return Date.parse(passkey.approves_after) > Date.now();
}

/** A passkey awaiting its confirmation: cancelled while on hold, removed with a proof after. */
type PendingChange = { passkey: PasskeySummary; action: 'cancel' | 'remove' };

/** The athlete's passkeys. Renders nothing on a server without them. */
export default function PasskeysSection() {
  const { t, language } = useTranslation();
  const { data: passkeys, isLoading, error } = usePasskeys();
  const { impersonation } = useAuth();
  const { pending, requestLink, cancel, remove } = usePasskeyActions({ supportSession: impersonation.isImpersonating });
  const showErrorToast = useErrorToast();
  const [change, setChange] = useState<PendingChange | null>(null);
  const [confirmReplace, setConfirmReplace] = useState(false);
  const [linkSent, setLinkSent] = useState(false);
  const supported = passkeysSupported();

  // Nothing until the list answers, and nothing at all from a server
  // without passkeys: a heading over a refusal would offer what is not there.
  if (isLoading || (error && apiErrorStatus(error) === PASSKEYS_UNAVAILABLE)) {
    return null;
  }

  const askForLink = async (purpose: PasskeyLinkPurpose) => {
    setLinkSent(false);
    const outcome = await requestLink(purpose);
    setConfirmReplace(false);
    if (outcome.kind === 'sent') {
      setLinkSent(true);
    } else if (outcome.kind === 'rateLimited') {
      showErrorToast(t('passkeys.settings.linkFailed'), t('passkeys.settings.rateLimited'));
    } else {
      showErrorToast(t('passkeys.settings.linkFailed'), describeApiError(outcome.error, { t, fallbackKey: 'errors.unknown' }));
    }
  };

  const report = (outcome: PasskeyRemovalOutcome) => {
    switch (outcome.kind) {
      case 'removed':
      case 'gone':
        return;
      case 'needsActivePasskey':
        showErrorToast(t('passkeys.settings.removeFailed'), t('passkeys.settings.needsActivePasskey'));
        return;
      case 'notConfirmed':
        showErrorToast(t('passkeys.settings.removeFailed'), t('passkeys.settings.notConfirmed'));
        return;
      case 'unsupported':
        showErrorToast(t('passkeys.settings.removeFailed'), t('passkeys.settings.unsupported'));
        return;
      case 'failed':
        showErrorToast(t('passkeys.settings.removeFailed'), describeApiError(outcome.error, { t, fallbackKey: 'errors.unknown' }));
    }
  };

  const confirmChange = async () => {
    if (!change) return;
    const outcome = change.action === 'cancel' ? await cancel(change.passkey.id) : await remove(change.passkey.id);
    setChange(null);
    report(outcome);
  };

  const anyActive = (passkeys ?? []).some((passkey) => !onHold(passkey));

  return (
    <Section
      title={t('passkeys.settings.title')}
      description={t('passkeys.settings.hint')}
      headingLevel={3}
      data-testid="passkeys"
      actions={
        !error && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => void askForLink('enrol')}
            disabled={pending}
            data-testid="passkey-add"
          >
            {t('passkeys.settings.add')}
          </Button>
        )
      }
    >
      {linkSent && (
        <Alert tone="success" role="status" className="mb-3" data-testid="passkey-link-sent">
          {t('passkeys.settings.linkSent')}
        </Alert>
      )}
      {error ? (
        <Alert tone="error" className="border">
          {describeApiError(error, { t, fallbackKey: 'passkeys.settings.loadFailed' })}
        </Alert>
      ) : passkeys && passkeys.length > 0 ? (
        <>
          {!supported && anyActive && (
            <p id={UNSUPPORTED_LINE_ID} className="text-sm text-on-surface-variant mb-2" data-testid="passkeys-unsupported">
              {t('passkeys.settings.unsupported')}
            </p>
          )}
          <div>
            {passkeys.map((passkey) => {
              const held = onHold(passkey);
              return (
                <div
                  key={passkey.id}
                  className="flex items-start justify-between gap-3 border-t ghost-border-faint py-3 first:border-t-0"
                  data-testid={`passkey-${passkey.id}`}
                  data-held={held ? 'true' : 'false'}
                >
                  <div className="min-w-0">
                    <p className="font-medium text-on-surface break-all">{passkey.name}</p>
                    <p className="text-xs text-outline mt-1">
                      {t('passkeys.settings.addedOn', { date: formatDate(passkey.created_at, language) })}
                    </p>
                    <p className="text-xs text-outline">
                      {passkey.last_used_at
                        ? t('passkeys.settings.lastUsedOn', { date: formatDate(passkey.last_used_at, language) })
                        : t('passkeys.settings.neverUsed')}
                    </p>
                    {held && (
                      <p className="text-xs text-on-surface-variant" data-testid={`passkey-hold-${passkey.id}`}>
                        {t('passkeys.settings.onHoldUntil', { date: formatDateTime(passkey.approves_after, language) })}
                      </p>
                    )}
                  </div>
                  {held ? (
                    <Button
                      variant="danger-outline"
                      size="sm"
                      onClick={() => setChange({ passkey, action: 'cancel' })}
                      disabled={pending}
                      aria-label={t('passkeys.settings.cancelLabel', { name: passkey.name })}
                      className="flex-shrink-0"
                      data-testid={`passkey-cancel-${passkey.id}`}
                    >
                      {t('passkeys.settings.cancel')}
                    </Button>
                  ) : (
                    <Button
                      variant="danger-outline"
                      size="sm"
                      onClick={() => setChange({ passkey, action: 'remove' })}
                      disabled={pending || !supported}
                      aria-label={t('passkeys.settings.removeLabel', { name: passkey.name })}
                      aria-describedby={supported ? undefined : UNSUPPORTED_LINE_ID}
                      className="flex-shrink-0"
                      data-testid={`passkey-remove-${passkey.id}`}
                    >
                      {t('passkeys.settings.remove')}
                    </Button>
                  )}
                </div>
              );
            })}
          </div>
          <Button
            variant="tertiary"
            size="sm"
            className="mt-2"
            onClick={() => setConfirmReplace(true)}
            disabled={pending}
            data-testid="passkey-replace"
          >
            {t('passkeys.settings.replace')}
          </Button>
        </>
      ) : (
        <EmptyState>{t('passkeys.settings.empty')}</EmptyState>
      )}
      <ConfirmDialog
        isOpen={change !== null}
        onClose={() => setChange(null)}
        onConfirm={() => void confirmChange()}
        title={t(change?.action === 'remove' ? 'passkeys.settings.removeQ' : 'passkeys.settings.cancelQ')}
        message={t(change?.action === 'remove' ? 'passkeys.settings.removeConfirm' : 'passkeys.settings.cancelConfirm', {
          name: change?.passkey.name ?? '',
        })}
        confirmLabel={t(change?.action === 'remove' ? 'passkeys.settings.remove' : 'passkeys.settings.cancel')}
        cancelLabel={change?.action === 'cancel' ? t('passkeys.settings.keep') : undefined}
        variant="danger"
        isLoading={pending}
      />
      <ConfirmDialog
        isOpen={confirmReplace}
        onClose={() => setConfirmReplace(false)}
        onConfirm={() => void askForLink('recover')}
        title={t('passkeys.settings.replaceQ')}
        message={t('passkeys.settings.replaceConfirm')}
        confirmLabel={t('passkeys.settings.replaceAction')}
        variant="warning"
        isLoading={pending}
      />
    </Section>
  );
}

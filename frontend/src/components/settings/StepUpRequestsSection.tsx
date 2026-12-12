// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Connected apps' "Waiting for your approval" — what outside apps were refused, each reviewed in the server's own wording
// ABOUTME: Approved with a passkey bound to that wording, or declined; the app's next call then succeeds with the token it holds (carnet#1833)

import { useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import { agentStreamLabelKey, describeApiError } from '@pierre/ui-logic';
import { formatDateTime } from '@pierre/chat-utils';
import type { PasskeySummary, PendingStepUp, StepUpApprovalChallenge } from '@pierre/shared-types';
import { Button, Checkbox, Modal, ModalActions, Section, useErrorToast, useSuccessToast } from '../ui';
import { useStepUpActions, useStepUps, type StepUpOutcome } from '../../hooks/useStepUpActions';
import { usePasskeys } from '../../hooks/usePasskeys';
import { passkeysSupported } from '../../utils/webauthn';

/** The id of the line that says why Allow is off. */
const UNSUPPORTED_LINE_ID = 'step-up-unsupported';

/** An ask under review: the ask, the server's wording and ceremony, and the read streams left ticked. */
interface OpenReview {
  ask: PendingStepUp;
  challenge: StepUpApprovalChallenge;
  ticked: string[];
}

/** Why no passkey can approve yet, from the athlete's passkeys: none at all, or all on hold until `until`. */
type PasskeyBlock = { kind: 'none' } | { kind: 'held'; until: string } | null;

function passkeyBlock(passkeys: PasskeySummary[] | undefined): PasskeyBlock {
  if (passkeys === undefined) return null;
  if (passkeys.length === 0) return { kind: 'none' };
  const now = Date.now();
  if (passkeys.some((passkey) => Date.parse(passkey.approves_after) <= now)) return null;
  const until = passkeys.reduce((first, passkey) =>
    Date.parse(passkey.approves_after) < Date.parse(first.approves_after) ? passkey : first,
  ).approves_after;
  return { kind: 'held', until };
}

/** The name an ask's app goes by. */
function appName(ask: PendingStepUp): string {
  return ask.client_name || ask.client_id;
}

/**
 * The outside apps' refused asks. Renders nothing while there is none, on a
 * server without passkeys, and when the list cannot be read: the asks lapse
 * within minutes, and a heading over a refusal would offer nothing.
 */
export default function StepUpRequestsSection() {
  const { t, language } = useTranslation();
  const { data: asks, isLoading, error } = useStepUps();
  const { data: passkeys } = usePasskeys();
  const { pending, review, approve, decline } = useStepUpActions();
  const showErrorToast = useErrorToast();
  const showSuccessToast = useSuccessToast();
  const [open, setOpen] = useState<OpenReview | null>(null);
  const supported = passkeysSupported();

  // An open review stays up whatever a background reread answers: its answer
  // reports itself, and the dialog belongs to the ask it was opened on.
  if (!open && (isLoading || error || !asks || asks.length === 0)) {
    return null;
  }

  const block = passkeyBlock(passkeys);
  const passkeyLine = (): string =>
    block?.kind === 'held'
      ? t('stepUps.held', { time: formatDateTime(block.until, language) })
      : t('stepUps.noPasskey');

  /** A stream's label on the consent screen, or its owl name when the catalogue has none. */
  const streamLabel = (stream: string): string => {
    const key = agentStreamLabelKey(stream);
    const label = t(key);
    return label === key ? stream : label;
  };

  const report = (outcome: StepUpOutcome, ask: PendingStepUp) => {
    switch (outcome.kind) {
      case 'approved':
        showSuccessToast(t('stepUps.approved', { name: appName(ask) }));
        return;
      case 'declined':
        showSuccessToast(t('stepUps.declined'));
        return;
      case 'gone':
        showErrorToast(t('stepUps.gone'));
        return;
      case 'changed':
        showErrorToast(t('stepUps.changed'));
        return;
      case 'needsActivePasskey':
        showErrorToast(passkeyLine());
        return;
      case 'notConfirmed':
        showErrorToast(t('stepUps.notConfirmed'));
        return;
      case 'unsupported':
        showErrorToast(t('stepUps.unsupported'));
        return;
      case 'accountBlocked':
        showErrorToast(t('stepUps.accountBlocked'));
        return;
      case 'failed':
        showErrorToast(t('stepUps.failed'), describeApiError(outcome.error, { t, fallbackKey: 'stepUps.failed' }));
    }
  };

  const startReview = async (ask: PendingStepUp) => {
    const opened = await review(ask);
    if (opened.kind === 'ready') {
      setOpen({ ask, challenge: opened.challenge, ticked: opened.challenge.streams });
    } else {
      report(opened, ask);
    }
  };

  // Each answer closes the review: a ceremony is single-use, so another try
  // opens a fresh one over the wording the server serves then.
  const allow = async () => {
    if (!open) return;
    const outcome = await approve(open.ask, open.challenge, open.ticked);
    setOpen(null);
    report(outcome, open.ask);
  };

  const deny = async () => {
    if (!open) return;
    const outcome = await decline(open.ask);
    setOpen(null);
    report(outcome, open.ask);
  };

  const toggle = (stream: string, ticked: boolean) =>
    setOpen((current) =>
      current && {
        ...current,
        ticked: ticked
          ? current.challenge.streams.filter((s) => s === stream || current.ticked.includes(s))
          : current.ticked.filter((s) => s !== stream),
      },
    );

  const isRead = open?.ask.kind === 'one_off_read';

  return (
    <Section title={t('stepUps.title')} description={t('stepUps.hint')} data-testid="step-ups">
      {block && (
        <p className="text-sm text-on-surface-variant mb-2" data-testid="step-ups-passkey">
          {passkeyLine()}
        </p>
      )}
      <ul>
        {(asks ?? []).map((ask) => {
          const nameId = `step-up-name-${ask.id}`;
          return (
            <li
              key={ask.id}
              className="flex items-start justify-between gap-3 border-t ghost-border-faint py-3 first:border-t-0"
              data-testid={`step-up-${ask.id}`}
              data-kind={ask.kind}
            >
              <div className="min-w-0">
                <p id={nameId} className="font-medium text-on-surface break-all">
                  {appName(ask)}
                </p>
                {ask.client_host && <p className="text-sm text-on-surface-variant break-all">{ask.client_host}</p>}
                <p className="text-sm text-on-surface-variant break-words">
                  {t(ask.kind === 'one_off_read' ? 'stepUps.readKind' : 'stepUps.writeKind')}
                </p>
                <p className="text-xs text-outline mt-1 break-words">{t('stepUps.askedWith', { tool: ask.tool_name })}</p>
                <p className="text-xs text-outline">
                  {t('stepUps.expires', { time: formatDateTime(ask.expires_at, language) })}
                </p>
              </div>
              <Button
                variant="outline"
                size="sm"
                className="flex-shrink-0"
                disabled={pending}
                aria-describedby={nameId}
                onClick={() => void startReview(ask)}
                data-testid={`step-up-review-${ask.id}`}
              >
                {t('stepUps.review')}
              </Button>
            </li>
          );
        })}
      </ul>
      <Modal
        isOpen={open !== null}
        onClose={() => !pending && setOpen(null)}
        title={open ? appName(open.ask) : undefined}
        size="md"
        footer={
          open && (
            <ModalActions>
              <Button variant="secondary" disabled={pending} onClick={() => void deny()} data-testid="step-up-deny">
                {open.challenge.deny_label}
              </Button>
              <Button
                variant="primary"
                disabled={pending || !supported || (isRead && open.ticked.length === 0)}
                aria-describedby={supported ? undefined : UNSUPPORTED_LINE_ID}
                onClick={() => void allow()}
                data-testid="step-up-allow"
              >
                {open.challenge.allow_label}
              </Button>
            </ModalActions>
          )
        }
      >
        {open && (
          <div className="space-y-3" data-testid="step-up-review">
            {/* The server's sentences, as text: they are what the passkey signs. */}
            {open.challenge.lines.map((line, index) => (
              <p key={index} className="text-sm text-on-surface break-words" data-testid="step-up-line">
                {line}
              </p>
            ))}
            {isRead && (
              <div className="space-y-2" data-testid="step-up-streams">
                {open.challenge.streams.map((stream) => (
                  <Checkbox
                    key={stream}
                    label={streamLabel(stream)}
                    checked={open.ticked.includes(stream)}
                    disabled={pending}
                    onChange={(event) => toggle(stream, event.target.checked)}
                    data-testid={`step-up-stream-${stream}`}
                  />
                ))}
              </div>
            )}
            {!supported && (
              <p id={UNSUPPORTED_LINE_ID} className="text-sm text-on-surface-variant" data-testid="step-up-unsupported">
                {t('stepUps.unsupported')}
              </p>
            )}
            {pending && (
              <p role="status" className="text-sm text-on-surface-variant" data-testid="step-up-working">
                {t('stepUps.working')}
              </p>
            )}
          </div>
        )}
      </Modal>
    </Section>
  );
}

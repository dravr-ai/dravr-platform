// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Why an admin console action failed, in one sentence: what its passkey confirmation lacks, or the server's refusal
// ABOUTME: An admin with no passkey is sent to Settings to add one, and told it works 24 hours later

import { formatDateTime } from '@pierre/chat-utils';
import { settingsPaneWebRoute } from '@pierre/shared-constants';
import { StepUpRefusedError } from '../services/api/adminStepUp';
import { ADMIN_LOCALE, describeAdminError } from '../utils/adminLocale';

interface AdminActionErrorProps {
  error: unknown;
  /** What is said when the server gave no sentence of its own. */
  fallback: string;
}

/** The text alone: the caller's alert gives it its tone. */
export default function AdminActionError({ error, fallback }: AdminActionErrorProps) {
  if (!(error instanceof StepUpRefusedError)) {
    return <>{describeAdminError(error, fallback)}</>;
  }
  switch (error.kind) {
    case 'noPasskey':
      return (
        <>
          This takes a passkey, and your account has none.{' '}
          <a href={`#${settingsPaneWebRoute('account')}`} className="font-medium underline">
            Add one in Settings
          </a>
          . It works 24 hours later.
        </>
      );
    case 'onHold':
      return (
        <>
          A new passkey works 24 hours after you add it.{' '}
          {error.approvesAfter
            ? `Yours can confirm this from ${formatDateTime(error.approvesAfter, ADMIN_LOCALE)}.`
            : 'Try again once yours does.'}
        </>
      );
    case 'notConfirmed':
      return <>Your passkey did not confirm this, so nothing changed. Try again.</>;
    case 'unsupported':
      return <>This takes a passkey, and this browser cannot use one. Try another browser.</>;
  }
}

// ABOUTME: The sign-up forms' What's new opt-in: its own unticked box and a line on what it costs (carnet#2015)
// ABOUTME: Shared by the register form and the invitation form, under the analytics opt-in, so both ask the same way

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useTranslation } from '@pierre/i18n';
import { Checkbox } from './ui';

/**
 * The What's new opt-in on a form that creates an account.
 *
 * CASL wants express consent: a box of its own, starting unticked, bundled
 * with nothing, and a form that submits the same whether it is ticked or not.
 * The form sends the answer either way, which tells the server the question
 * was asked, so the app does not ask it again.
 */
export default function ProductUpdatesOptIn({
  checked,
  onChange,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <Checkbox
      id="productUpdatesEmail"
      name="productUpdatesEmail"
      data-testid="product-updates-opt-in"
      checked={checked}
      onChange={(e) => onChange(e.target.checked)}
      label={t('whatsNew.signup.optIn')}
      description={t('whatsNew.signup.optInHint')}
    />
  );
}

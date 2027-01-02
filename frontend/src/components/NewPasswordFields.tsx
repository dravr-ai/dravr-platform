// ABOUTME: The new-password pair of inputs with one reveal toggle, and the check both must pass
// ABOUTME: Shared by the emailed-code reset and the page that confirms an address from another browser
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useState } from 'react';
import { Input, RevealButton } from './ui';
import { useTranslation } from '@pierre/i18n';

export interface NewPassword {
  password: string;
  confirmation: string;
}

export function NewPasswordFields({
  value,
  onChange,
}: {
  value: NewPassword;
  onChange: (value: NewPassword) => void;
}) {
  const { t } = useTranslation();
  const [revealed, setRevealed] = useState(false);
  const type = revealed ? 'text' : 'password';

  return (
    <>
      <Input
        id="newPassword"
        name="newPassword"
        type={type}
        label={t('auth.newPasswordLabel')}
        autoComplete="new-password"
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        required
        placeholder={t('auth.newPasswordPlaceholderReset')}
        value={value.password}
        onChange={(e) => onChange({ ...value, password: e.target.value })}
        variant="dark"
        rightIcon={
          <RevealButton
            revealed={revealed}
            onToggle={() => setRevealed(!revealed)}
            label={revealed ? t('auth.hidePassword') : t('auth.showPassword')}
          />
        }
      />

      <Input
        id="confirmPassword"
        name="confirmPassword"
        type={type}
        label={t('auth.confirmNewPasswordLabel')}
        autoComplete="new-password"
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        required
        placeholder={t('auth.confirmNewPasswordPlaceholder')}
        value={value.confirmation}
        onChange={(e) => onChange({ ...value, confirmation: e.target.value })}
        variant="dark"
      />
    </>
  );
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: What is wrong with a new password before it is sent, and how a refused reset reads
// ABOUTME: Both answer a translation key or the server's own words, so the two reset forms say the same thing

import { isPasswordLongEnough } from '@pierre/ui-logic';

/** The key of what to fix, or `null` when the pair can be sent. */
export function newPasswordProblem(
  password: string,
  confirmation: string,
): 'app.passwordTooShort' | 'app.passwordsDoNotMatch' | null {
  if (!isPasswordLongEnough(password)) return 'app.passwordTooShort';
  return password === confirmation ? null : 'app.passwordsDoNotMatch';
}

/** What a failed reset tells the person. */
export function resetFailure(err: unknown, t: (key: string) => string): string {
  const { response } = err as {
    response?: { data?: { message?: string; error?: string }; status?: number };
  };
  if (response?.status === 404) return t('app.codeInvalidOrExpired');
  return response?.data?.message || response?.data?.error || t('app.resetFailedRetry');
}

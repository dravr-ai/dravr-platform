// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The step a failed provider sign-in offers before the OAuth: run the Dravr sign-in extension, or add it from this browser's store
// ABOUTME: Rendered by the sign-in window's failure, above the card's OAuth and the retry (JF 2026-12-03, carnet#1617)

import { useTranslation } from '@pierre/i18n';
import { SIGNIN_EXTENSION_BROWSER_NAMES, type SigninExtensionBrowser } from '@pierre/shared-constants';
import { Button } from './ui';

interface SigninExtensionStepProps {
  /** `run`: the extension is installed; `install`: this browser can add it from `storeUrl`. */
  step: 'run' | 'install';
  providerLabel: string;
  /** The browser the extension is added to, named on the install button. */
  browser: SigninExtensionBrowser | null;
  /** The extension's page in this browser's store, for `install`. */
  storeUrl?: string;
  /** Say which boxes to tick on the provider's page: its sessions die within hours without them. */
  rememberHint?: boolean;
  /** Run the sign-in on the provider's own page, through the extension. */
  onRun: () => void;
  /** The athlete says they added it: ask the extension again. */
  onInstalled: () => void;
}

export default function SigninExtensionStep({ step, providerLabel, browser, storeUrl, rememberHint = false, onRun, onInstalled }: SigninExtensionStepProps) {
  const { t } = useTranslation();
  // A server-rendered key: its positional `{0}` is filled here.
  const hint = rememberHint && (
    <p className="text-sm text-on-surface/70 max-w-sm mb-1" data-testid="sciotte-extension-remember">
      {t('hosted.common.rememberSignInHint').split('{0}').join(providerLabel)}
    </p>
  );

  // Both steps name the extension and what it does: an installed one is
  // still a Dravr extension the athlete may not recognise under a bare
  // "sign in on the provider's page" button.
  if (step === 'run') {
    return (
      <div className="flex flex-col items-center gap-1" data-testid="sciotte-extension-step">
        <p className="text-sm text-on-surface/70 max-w-sm mb-1">
          {t('app.signInExtensionStepBody', { provider: providerLabel })}
        </p>
        {hint}
        <Button variant="primary" onClick={onRun} data-testid="sciotte-extension-signin">
          {t('app.signInOnProviderPage', { provider: providerLabel })}
        </Button>
        <p className="text-xs text-on-surface/50 max-w-sm">
          {t('app.signInOnProviderPageHint', { provider: providerLabel })}
        </p>
      </div>
    );
  }

  // `install` is offered only to a browser with a store (signInExtensionStep):
  // without one there is no browser to name and nothing to ask.
  if (browser === null) return null;

  // The store page opens in a new tab, from the athlete's click: this window
  // stays as it is, and finds the extension once they come back to it.
  return (
    <div className="flex flex-col items-center gap-2" data-testid="sciotte-extension-step">
      <p className="text-sm text-on-surface/70 max-w-sm">
        {t('app.signInExtensionStepBody', { provider: providerLabel })}
      </p>
      {hint}
      <a
        href={storeUrl}
        target="_blank"
        rel="noopener noreferrer"
        className="btn-base btn-primary"
        data-testid="sciotte-extension-install"
      >
        {t('app.installSigninExtensionFor', { browser: SIGNIN_EXTENSION_BROWSER_NAMES[browser] })}
      </a>
      <Button variant="secondary" onClick={onInstalled} data-testid="sciotte-extension-installed">
        {t('app.signinExtensionInstalled')}
      </Button>
    </div>
  );
}

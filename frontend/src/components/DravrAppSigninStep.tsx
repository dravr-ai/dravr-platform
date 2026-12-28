// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The step a failed provider sign-in offers on an iPhone or iPad: open the Dravr app, which signs in on the provider's own page
// ABOUTME: A second choice, for the athlete who has the app: the window first says how to use the extension on a computer (carnet#2065, carnet#2192)

import { useTranslation } from '@pierre/i18n';

interface DravrAppSigninStepProps {
  /** The app's sign-in for this provider (`dravrAppConnectLink`). */
  link: string;
  providerLabel: string;
}

export default function DravrAppSigninStep({ link, providerLabel }: DravrAppSigninStepProps) {
  const { t } = useTranslation();

  // A plain link: the system hands `dravr://` to the app from the athlete's
  // tap. The wording says "if the app is on this iPhone", since a page cannot
  // tell whether it is installed.
  return (
    <div className="flex flex-col items-center gap-2" data-testid="sciotte-app-step">
      <p className="text-sm text-on-surface/70 max-w-sm">
        {t('app.signInAppStepBody', { provider: providerLabel })}
      </p>
      <a href={link} className="btn-base btn-secondary" data-testid="sciotte-app-open">
        {t('app.openInDravrApp')}
      </a>
    </div>
  );
}

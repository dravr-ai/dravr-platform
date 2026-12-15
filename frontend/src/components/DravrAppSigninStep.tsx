// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The step a failed provider sign-in offers on an iPhone or iPad: open the Dravr app, which signs in on the provider's own page
// ABOUTME: Phones never get the sign-in extension, so the app is their way in from the athlete's own device (carnet#2065)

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
      <a href={link} className="btn-base btn-primary" data-testid="sciotte-app-open">
        {t('app.openInDravrApp')}
      </a>
    </div>
  );
}

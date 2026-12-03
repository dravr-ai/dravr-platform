// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The boxes one connect offers without requiring them: intro, each box with its hint, a policy link, a coach's note
// ABOUTME: Shared by the consent dialog and the sign-in modal, which shows them after its required notice, marked Optional

import { useId } from 'react';
import { useTranslation } from '@pierre/i18n';
import type { ConnectConsent, ConnectConsentCopy } from '@pierre/shared-constants';
import type { ConsentAudience } from '../utils/pendingConnectConsents';
import { Checkbox } from './ui';

export interface ConnectConsentFieldsProps {
  /** The boxes the connect offers, as the card serves them (`connectConsentBoxes`). */
  consents: readonly ConnectConsent[];
  /** The title, intro and coach note around the boxes (`connectConsentCopy`). */
  copy: ConnectConsentCopy;
  /** The service being connected, as the copy's `{{provider}}` names it. */
  providerName: string;
  /** Who is connecting: a coach also reads `copy.coachNoteKey`, when the copy has one. */
  audience?: ConsentAudience;
  ticked: ReadonlySet<string>;
  onToggle: (key: string, checked: boolean) => void;
  /**
   * Heads the boxes with `copy.titleKey`, for a host whose own title names
   * something else (the sign-in modal). The consent dialog leaves it off: its
   * modal title is the copy's title.
   */
  showTitle?: boolean;
  /**
   * Marks the boxes Optional, for a host where they sit beside a required
   * notice (the sign-in modal), so the two never read as the same kind of ask.
   */
  markOptional?: boolean;
}

/**
 * One connect's offered consents (carnet#1157, carnet#1390, carnet#1953). Each
 * box's accessible name is its label alone; its hint, which says what leaving
 * it unticked means, describes the box (`aria-describedby`) while staying in
 * the label's tap target, so the whole block toggles the box on a phone. When
 * titled or marked Optional, the boxes are one group named by both, so a
 * screen reader announces the Optional marker on entering them.
 */
export default function ConnectConsentFields({
  consents,
  copy,
  providerName,
  audience = 'athlete',
  ticked,
  onToggle,
  showTitle = false,
  markOptional = false,
}: ConnectConsentFieldsProps) {
  const { t } = useTranslation();
  const baseId = useId();
  const titleId = `${baseId}-title`;
  const optionalId = `${baseId}-optional`;
  const vars = { provider: providerName };
  const coachNoteKey = audience === 'coach' ? copy.coachNoteKey : undefined;
  const groupName = [showTitle ? titleId : null, markOptional ? optionalId : null].filter(Boolean).join(' ');

  return (
    <div
      role={groupName ? 'group' : undefined}
      aria-labelledby={groupName || undefined}
      data-testid="connect-consent-fields"
    >
      {(showTitle || markOptional) && (
        <div className="flex items-baseline justify-between gap-3 mb-1">
          {showTitle && (
            <h3 id={titleId} className="text-sm font-medium text-on-surface">
              {t(copy.titleKey, vars)}
            </h3>
          )}
          {markOptional && (
            <span id={optionalId} className="text-xs text-outline" data-testid="connect-consent-optional">
              {t('providers.connectConsent.optional')}
            </span>
          )}
        </div>
      )}
      <p className="text-sm text-on-surface-variant leading-relaxed text-pretty mb-4">{t(copy.introKey, vars)}</p>
      {coachNoteKey && (
        <p
          className="text-sm text-on-surface-variant leading-relaxed text-pretty mb-4"
          data-testid="connect-consent-coach-note"
        >
          {t(coachNoteKey, vars)}
        </p>
      )}
      <ul className="space-y-4" data-testid="connect-consent-list">
        {consents.map((consent) => {
          const hintId = `${baseId}-hint-${consent.key}`;
          return (
            <li key={consent.key}>
              <Checkbox
                data-testid={`connect-consent-${consent.key}`}
                label={t(consent.labelKey, vars)}
                description={t(consent.hintKey, vars)}
                descriptionId={hintId}
                descriptionClassName="text-sm text-on-surface-variant leading-relaxed text-pretty mt-1"
                checked={ticked.has(consent.key)}
                onChange={(e) => onToggle(consent.key, e.target.checked)}
              />
              {/* Indented to the label's edge: the 16px box plus the 12px gap beside it. */}
              {consent.linkUrl && (
                <a
                  href={consent.linkUrl}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="ml-7 mt-1 inline-block text-sm font-medium text-primary underline underline-offset-2 hover:text-primary-hover"
                  data-testid={`connect-consent-link-${consent.key}`}
                >
                  {consent.linkKey ? t(consent.linkKey) : consent.linkUrl}
                </a>
              )}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

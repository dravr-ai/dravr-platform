// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The consent switches under a reply whose reads were withheld because a consent to AI use is not given
// ABOUTME: Privacy & Data's own switch, in the thread: the same hooks record it, so turning it off here withdraws it (carnet#1968)

import { useId, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import type { AiConsentOffer } from '@pierre/shared-types';
import {
  AI_CONSENT_KEYS,
  aiConsentRelayNames,
  providerCardName,
  QUERY_KEYS,
  type NamedProviderCard,
} from '@pierre/shared-constants';
import { formatList } from '@pierre/chat-utils';
import { useTranslation } from '@pierre/i18n';
import { oauthApi } from '../../services/api';
import { useAiConsent, useAiConsentState } from '../../hooks/useAiConsent';
import { Switch, useErrorToast } from '../ui';

interface AiConsentCardProps {
  /** One offer per consent the turn's reads were withheld for. */
  consents: AiConsentOffer[];
}

/**
 * The switches for the consents to AI use a turn's reads were withheld for,
 * in a quiet frame under the reply. Each one is the Privacy & Data switch for
 * that consent: it reads and records the same answer, and nothing else
 * happens once it is given — no re-read, no navigation.
 */
export default function AiConsentCard({ consents }: AiConsentCardProps) {
  const { t } = useTranslation();
  const titleId = useId();
  // The provider cards name a provider and its relays as Privacy & Data does;
  // the thread has usually read them already, so this is the cached answer.
  const { data } = useQuery({
    queryKey: QUERY_KEYS.providers.status(),
    queryFn: () => oauthApi.getProvidersStatus(),
  });
  const cards = data?.providers ?? [];

  return (
    <div
      role="group"
      aria-labelledby={titleId}
      className="mt-3 rounded-lg border ghost-border px-4 py-3"
      data-testid="ai-consent-card"
    >
      <p id={titleId} className="text-sm font-medium text-on-surface-variant">
        {t(AI_CONSENT_KEYS.title)}
      </p>
      {/* The consent's own wording, as Privacy & Data shows it above its switches. */}
      <p className="mt-1 text-sm text-on-surface-variant leading-relaxed text-pretty max-w-prose">
        {t(AI_CONSENT_KEYS.blurb)}
      </p>
      <ul className="mt-2 space-y-3">
        {consents.map((offer) => (
          <AiConsentRow key={offer.provider} offer={offer} cards={cards} />
        ))}
      </ul>
    </div>
  );
}

/** One consent's switch, laid out as its Privacy & Data row is. */
function AiConsentRow({ offer, cards }: { offer: AiConsentOffer; cards: readonly NamedProviderCard[] }) {
  const { t, language } = useTranslation();
  const showError = useErrorToast();
  const state = useAiConsentState(offer.provider);
  const consent = useAiConsent();
  // Whether this switch is what gave the consent, so the row says so once.
  const [givenHere, setGivenHere] = useState(false);
  const name = providerCardName(offer.provider, cards);
  const label = t(AI_CONSENT_KEYS.label, { provider: name });
  const relays = aiConsentRelayNames(offer.relayed_through, cards);
  const allowed = state.data === true;

  const change = (allow: boolean) => {
    setGivenHere(false);
    consent.mutate(
      { provider: offer.provider, allow },
      {
        onSuccess: () => setGivenHere(allow),
        onError: () => showError(t(AI_CONSENT_KEYS.failed)),
      },
    );
  };

  return (
    <li>
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0 max-w-prose">
          <span className="text-sm text-on-surface">{label}</span>
          {relays.length > 0 && (
            <p
              className="text-xs text-on-surface-variant leading-relaxed text-pretty mt-1"
              data-testid={`ai-consent-relayed-${offer.provider}`}
            >
              {t(AI_CONSENT_KEYS.relayedThrough, { provider: name, relays: formatList(relays, language) })}
            </p>
          )}
        </div>
        <Switch
          checked={allowed}
          onChange={change}
          label={label}
          disabled={consent.isPending || state.data === undefined}
          data-testid={`ai-consent-switch-${offer.provider}`}
        />
      </div>
      {givenHere && allowed && (
        <p role="status" className="mt-1 text-xs text-on-surface-variant leading-relaxed text-pretty">
          {t(AI_CONSENT_KEYS.allowed, { provider: name })}
        </p>
      )}
    </li>
  );
}

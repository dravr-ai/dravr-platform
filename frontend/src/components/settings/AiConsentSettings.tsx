// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The privacy settings' consent switches: AI use per connected or relayed provider, both sensitive tiers, and workouts sent to a provider
// ABOUTME: Withdrawing is one tap and stops at once; the data stays visible and the connection stays live (carnet#726, carnet#1390)

import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import {
  AI_CONSENT_KEYS,
  SENSITIVE_CONSENT_KEYS,
  SENSITIVE_T2_CONSENT,
  SENSITIVE_T3_CONSENT,
  TRANSFER_CONSENT_KEYS,
  aiConsentCards,
  providerName,
  QUERY_KEYS,
  transferConsentCards,
} from '@pierre/shared-constants';
import { formatList } from '@pierre/chat-utils';
import { useTranslation } from '@pierre/i18n';
import { oauthApi, type ProviderStatus } from '../../services/api';
import { useAuth } from '../../hooks/useAuth';
import { useAiConsent, useAiConsentState } from '../../hooks/useAiConsent';
import { useTransferConsent } from '../../hooks/useTransferConsent';
import { Switch } from '../ui';

/** The fields of a provider card the relay caption reads. */
type NamedCard = Pick<ProviderStatus, 'provider' | 'display_name'>;

/**
 * The names of the services `relayedBy` lists, as their own cards name them,
 * each once: the `sciotte` sign-in and the `strava` authorization both read
 * Strava. A relay is a connected backend, so its card is in `cards`; the
 * brand table names one the list does not carry.
 */
function relayNames(relayedBy: readonly string[], cards: readonly NamedCard[]): string[] {
  const names = relayedBy.map(
    (relay) => cards.find((card) => card.provider === relay)?.display_name ?? providerName(relay),
  );
  return [...new Set(names)];
}

/**
 * One switch per provider whose consent to AI use the athlete can give or
 * withdraw, shown while one is connected or relayed through a connected
 * service (a Garmin watch synced through Intervals.icu, Strava or
 * TrainingPeaks, carnet#1953), and the Sensitive health records switch,
 * shown to every account: those records stay off limits to the AI agent and
 * the human coach until the athlete allows them here. Below
 * them, one switch per connected provider Dravr may send planned workouts to
 * (Garmin's calendar), shown while one is connected. A switch shown for a
 * provider that is not connected says which connected services pass its
 * recordings on, since nothing else on the page explains why it is there.
 */
export default function AiConsentSettings() {
  const { t, language } = useTranslation();
  const { isAuthenticated } = useAuth();
  const [message, setMessage] = useState<{ type: 'success' | 'error'; text: string } | null>(null);
  const { data } = useQuery({
    queryKey: QUERY_KEYS.providers.status(),
    queryFn: () => oauthApi.getProvidersStatus(),
    enabled: isAuthenticated,
  });
  const consent = useAiConsent();
  const sensitive = useAiConsentState(SENSITIVE_T2_CONSENT, isAuthenticated);
  const intimate = useAiConsentState(SENSITIVE_T3_CONSENT, isAuthenticated);
  const transfer = useTransferConsent();
  const providers = data?.providers ?? [];
  const cards = aiConsentCards(providers);
  const transferCards = transferConsentCards(providers);

  const toggle = (provider: string, allow: boolean, success: string) => {
    setMessage(null);
    consent.mutate(
      { provider, allow },
      {
        onSuccess: () => setMessage({ type: 'success', text: success }),
        onError: () => setMessage({ type: 'error', text: t(AI_CONSENT_KEYS.failed) }),
      },
    );
  };

  const toggleTransfer = (provider: string, allow: boolean, success: string) => {
    setMessage(null);
    transfer.mutate(
      { provider, allow },
      {
        onSuccess: () => setMessage({ type: 'success', text: success }),
        onError: () => setMessage({ type: 'error', text: t(TRANSFER_CONSENT_KEYS.failed) }),
      },
    );
  };

  const classes = [
    { key: SENSITIVE_T2_CONSENT, label: t(SENSITIVE_CONSENT_KEYS.t2Label), state: sensitive.data },
    {
      key: SENSITIVE_T3_CONSENT,
      label: t(SENSITIVE_CONSENT_KEYS.t3Label),
      hint: t(SENSITIVE_CONSENT_KEYS.t3Hint),
      state: intimate.data,
    },
  ];
  return (
    <div className="border-b ghost-border-faint pb-5 space-y-5" data-testid="ai-consent-settings">
      {cards.length > 0 && (
        <div>
          <h3 className="text-sm font-medium text-on-surface mb-2">{t(AI_CONSENT_KEYS.title)}</h3>
          <p className="text-sm text-on-surface-variant leading-relaxed text-pretty max-w-prose mb-4">
            {t(AI_CONSENT_KEYS.blurb)}
          </p>
          <ul className="space-y-3">
            {cards.map((card) => {
              const allowed = card.ai_consent === true;
              const label = t(AI_CONSENT_KEYS.label, { provider: card.display_name });
              const relays = card.connected ? [] : relayNames(card.relayed_by ?? [], providers);
              return (
                <li key={card.provider} className="flex items-center justify-between gap-4">
                  <div className="min-w-0 max-w-prose">
                    <span className="text-sm text-on-surface">{label}</span>
                    {relays.length > 0 && (
                      <p
                        className="text-xs text-on-surface-variant leading-relaxed text-pretty mt-1"
                        data-testid={`ai-consent-relayed-${card.provider}`}
                      >
                        {t(AI_CONSENT_KEYS.relayedThrough, {
                          provider: card.display_name,
                          relays: formatList(relays, language),
                        })}
                      </p>
                    )}
                  </div>
                  <Switch
                    checked={allowed}
                    onChange={(next) =>
                      toggle(
                        card.provider,
                        next,
                        t(next ? AI_CONSENT_KEYS.allowed : AI_CONSENT_KEYS.withdrawn, {
                          provider: card.display_name,
                        }),
                      )
                    }
                    label={label}
                    disabled={consent.isPending}
                    data-testid={`ai-consent-switch-${card.provider}`}
                  />
                </li>
              );
            })}
          </ul>
        </div>
      )}
      <div data-testid="ai-consent-sensitive">
        <h3 className="text-sm font-medium text-on-surface mb-2">{t(SENSITIVE_CONSENT_KEYS.title)}</h3>
        <p className="text-sm text-on-surface-variant leading-relaxed text-pretty max-w-prose mb-4">
          {t(SENSITIVE_CONSENT_KEYS.blurb)}
        </p>
        <ul className="space-y-3">
          {classes.map(({ key, label, hint, state }) => (
            <li key={key} className="flex items-center justify-between gap-4">
              <div className="min-w-0 max-w-prose">
                <span className="text-sm text-on-surface">{label}</span>
                {hint && (
                  <p
                    className="text-xs text-on-surface-variant leading-relaxed text-pretty mt-1"
                    data-testid={`ai-consent-hint-${key}`}
                  >
                    {hint}
                  </p>
                )}
              </div>
              <Switch
                checked={state === true}
                onChange={(next) =>
                  toggle(key, next, t(next ? SENSITIVE_CONSENT_KEYS.allowed : SENSITIVE_CONSENT_KEYS.withdrawn))
                }
                label={label}
                disabled={consent.isPending || state === undefined}
                data-testid={`ai-consent-switch-${key}`}
              />
            </li>
          ))}
        </ul>
      </div>
      {transferCards.length > 0 && (
        <div data-testid="transfer-consent-settings">
          <h3 className="text-sm font-medium text-on-surface mb-2">{t(TRANSFER_CONSENT_KEYS.title)}</h3>
          <p className="text-sm text-on-surface-variant leading-relaxed text-pretty max-w-prose mb-4">
            {t(TRANSFER_CONSENT_KEYS.blurb)}
          </p>
          <ul className="space-y-3">
            {transferCards.map((card) => {
              const label = t(TRANSFER_CONSENT_KEYS.label, { provider: card.display_name });
              return (
                <li key={card.provider} className="flex items-center justify-between gap-4">
                  <span className="text-sm text-on-surface min-w-0 max-w-prose">{label}</span>
                  <Switch
                    checked={card.transfer_consent === true}
                    onChange={(next) =>
                      toggleTransfer(
                        card.provider,
                        next,
                        t(next ? TRANSFER_CONSENT_KEYS.allowed : TRANSFER_CONSENT_KEYS.withdrawn, {
                          provider: card.display_name,
                        }),
                      )
                    }
                    label={label}
                    disabled={transfer.isPending}
                    data-testid={`transfer-consent-switch-${card.provider}`}
                  />
                </li>
              );
            })}
          </ul>
        </div>
      )}
      {message && (
        <p
          role="status"
          className={`mt-3 text-sm ${message.type === 'success' ? 'text-on-surface-variant' : 'text-error'}`}
        >
          {message.text}
        </p>
      )}
    </div>
  );
}

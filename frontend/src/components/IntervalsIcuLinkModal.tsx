// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Link modal for the Intervals.icu provider — the authorization when offered, and the athlete id + API key form, which says when a key replaces the authorization
// ABOUTME: The key form is the coach's path (only a key reads coached athletes); the server validates the pair live before storing

import { useEffect, useState } from 'react';
import { providersApi } from '../services/api';
import { useTranslation } from '@pierre/i18n';
import { describeApiError, importTombstoneRefusal, type ImportTombstoneRefusal } from '@pierre/ui-logic';
import { useOnlineStatus } from '../hooks/useOnlineStatus';
import { Alert, BADGE_TONE, Button, Input, Modal, RevealButton } from './ui';
import ProviderTombstoneNotice from './ProviderTombstoneNotice';
import { coachPlatformName } from '@pierre/shared-constants';
import { offeredConsents } from '../utils/oauthReturn';

interface IntervalsIcuLinkModalProps {
  isOpen: boolean;
  onClose: () => void;
  onConnected: () => void;
  /**
   * Starts the Intervals.icu authorization. Given while the server offers it
   * (`intervalsConnectPath` answers `'choose'`): the modal then leads with
   * the authorization and keeps the API-key form, the coach's path, one tap
   * away. Absent, the modal is the key form alone — no client to authorize
   * under, or a key-linked card reconnecting.
   */
  onAuthorize?: () => void;
  /**
   * The card is linked by the athlete's authorization, which a key linked
   * here replaces and the server revokes at Intervals.icu: the key form says
   * so before it is submitted (`intervalsKeyReplacesAuthorization`).
   */
  replacesAuthorization: boolean;
  /**
   * The offered consents the athlete ticked before the modal opened
   * (`ConnectConsentDialog`): Garmin's AI use, for the Garmin watch's
   * workouts Intervals.icu relays (carnet#1953). A key linked here carries
   * them; the authorization carries them through `onAuthorize`.
   */
  consents?: readonly string[];
}

/** No offered consent ticked. */
const NO_CONSENTS: readonly string[] = [];

/** How long the linked confirmation stays before the parent takes over and refetches. */
const LINKED_HOLD_MS = 1200;

/** What the modal shows: the choice of the two paths, or the key form. */
type LinkView = 'choose' | 'key';

/**
 * The account a key linked, as the server named it: its name, else its id.
 * `null` when it named neither, and the confirmation names no account.
 */
type LinkedAccount = { name: string | null };

export default function IntervalsIcuLinkModal({
  isOpen,
  onClose,
  onConnected,
  onAuthorize,
  replacesAuthorization,
  consents = NO_CONSENTS,
}: IntervalsIcuLinkModalProps) {
  const { t } = useTranslation();
  const online = useOnlineStatus();
  const [athleteId, setAthleteId] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [showKey, setShowKey] = useState(false);
  const [isLoading, setIsLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [linked, setLinked] = useState<LinkedAccount | null>(null);
  // The account belonged to a deleted Dravr account: the refusal names its
  // tombstone, which the athlete may clear to link it again.
  const [tombstone, setTombstone] = useState<ImportTombstoneRefusal | null>(null);
  const offersAuthorize = onAuthorize !== undefined;
  const [view, setView] = useState<LinkView>(offersAuthorize ? 'choose' : 'key');

  // Reset transient state whenever the modal reopens.
  useEffect(() => {
    if (isOpen) {
      setAthleteId('');
      setApiKey('');
      setShowKey(false);
      setIsLoading(false);
      setError(null);
      setLinked(null);
      setTombstone(null);
      setView(offersAuthorize ? 'choose' : 'key');
    }
  }, [isOpen, offersAuthorize]);

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    void link();
  };

  // Link the pair in the form; a refusal naming a tombstone shows the
  // start-fresh notice instead of an error, and its action links again.
  const link = async () => {
    setIsLoading(true);
    setError(null);
    try {
      const result = await providersApi.linkIntervalsIcu({
        athlete_id: athleteId.trim(),
        api_key: apiKey.trim(),
        ...offeredConsents(consents),
      });
      setLinked({ name: result.athlete?.name || result.athlete?.id || null });
      // Brief confirmation, then hand control back to the parent (which refetches).
      setTimeout(onConnected, LINKED_HOLD_MS);
    } catch (err) {
      const refusal = importTombstoneRefusal(err);
      if (refusal) {
        setTombstone(refusal);
      } else {
        setError(describeApiError(err, { online, t, fallbackKey: 'shell.intervalsLinkFailed' }));
      }
      setIsLoading(false);
    }
  };

  return (
    // A stray tap beside the dialog never drops a half-typed key: it closes
    // from its close button and Escape only, as it always has.
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      title={t('shell.intervalsConnectTitle')}
      size="md"
      closeOnOverlayClick={false}
    >
      {linked ? (
        <div className="flex flex-col items-center gap-3 py-4 text-center">
          <div
            aria-hidden="true"
            className={`${BADGE_TONE.success.tone} flex h-12 w-12 items-center justify-center rounded-full`}
          >
            <svg className="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M5 13l4 4L19 7" />
            </svg>
          </div>
          {/* The athlete's name can be anything Intervals.icu holds: long, or
              one unbroken word, so it wraps rather than widening the dialog. */}
          <p role="status" className="max-w-full break-words font-medium text-on-surface" data-testid="intervals-linked">
            {linked.name
              ? t('shell.intervalsConnectedAs', { name: linked.name })
              : t('shell.intervalsConnected')}
          </p>
        </div>
      ) : tombstone ? (
        <ProviderTombstoneNotice
          refusal={tombstone}
          providerName={coachPlatformName('intervals_icu')}
          onCleared={() => {
            setTombstone(null);
            void link();
          }}
        />
      ) : view === 'choose' && onAuthorize ? (
        <div className="space-y-4" data-testid="intervals-authorize-choice">
          <p className="text-sm leading-relaxed text-on-surface-variant">{t('shell.intervalsAuthorizeHint')}</p>
          <Button
            variant="primary"
            size="lg"
            className="w-full"
            onClick={onAuthorize}
            disabled={!online}
            data-testid="intervals-authorize"
          >
            {t('shell.intervalsAuthorizeAction')}
          </Button>
          <Button
            variant="tertiary"
            className="w-full"
            onClick={() => setView('key')}
            data-testid="intervals-use-api-key"
          >
            {t('shell.intervalsCoachKeyAction')}
          </Button>
        </div>
      ) : (
        <form onSubmit={handleSubmit} className="space-y-4">
          {offersAuthorize && (
            <Button
              variant="tertiary"
              size="sm"
              onClick={() => setView('choose')}
              data-testid="intervals-back-to-authorize"
            >
              {t('common.back')}
            </Button>
          )}
          {replacesAuthorization && (
            <Alert
              tone="warning"
              role="note"
              className="text-sm leading-snug"
              data-testid="intervals-key-replaces-authorization"
            >
              {t('shell.intervalsKeyReplacesAuthorization')}
            </Alert>
          )}
          <div className="space-y-2">
            <p className="text-sm font-medium text-on-surface">{t('shell.intervalsApiKeyHint')}</p>
            <p className="text-sm leading-relaxed text-on-surface-variant">{t('shell.intervalsCredentialsHelp')}</p>
            <p className="text-sm leading-relaxed text-on-surface-variant">{t('shell.intervalsCoachKeyHelp')}</p>
          </div>

          <Input
            id="intervals-athlete-id"
            label={t('shell.intervalsAthleteId')}
            type="text"
            placeholder="i123456"
            value={athleteId}
            onChange={(e) => setAthleteId(e.target.value)}
            required
            autoFocus
            autoComplete="off"
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            name="athlete_id"
          />

          <Input
            id="intervals-api-key"
            label={t('shell.intervalsApiKeyLabel')}
            type={showKey ? 'text' : 'password'}
            placeholder={t('shell.intervalsApiKeyPlaceholder')}
            value={apiKey}
            onChange={(e) => setApiKey(e.target.value)}
            required
            autoComplete="off"
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            name="api_key"
            rightIcon={
              <RevealButton
                revealed={showKey}
                onToggle={() => setShowKey(!showKey)}
                label={showKey ? t('shell.intervalsHideApiKey') : t('shell.intervalsShowApiKey')}
              />
            }
          />

          {error && (
            <Alert tone="error" role="alert" className="text-sm">
              {error}
            </Alert>
          )}

          <Button
            type="submit"
            variant="primary"
            size="lg"
            className="w-full"
            disabled={isLoading || !athleteId.trim() || !apiKey.trim()}
          >
            {isLoading ? t('shell.intervalsVerifying') : t('shell.intervalsConnectAction')}
          </Button>
        </form>
      )}
    </Modal>
  );
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The dialogs a provider connect opens, for every card surface: the account sign-in, the offered boxes, the notice, an own app, Intervals.icu
// ABOUTME: Renders the steps `useProviderConnect` holds and calls its actions back; the surface only places it

import { lazy, Suspense } from 'react';
import { cardForSlug, signInStartsWithExtension } from '@pierre/shared-constants';
import IntervalsIcuLinkModal from '../IntervalsIcuLinkModal';
import OAuthAppSetupModal from '../OAuthAppSetupModal';
import { ProviderNoticeDialog } from '../ProviderNotice';
import type { ConnectDialogs } from './useProviderConnect';

// The provider's own account sign-in, and the boxes asked before a connect
// that leaves for an authorization: neither is on screen at first paint, so
// both load outside the entry bundle — the sign-in once a surface with cards
// mounts, the boxes on the first connect that asks them there.
const SciotteLoginModal = lazy(() => import('../SciotteLoginModal'));
const ConnectConsentDialog = lazy(() => import('../ConnectConsentDialog'));

export default function ProviderConnectDialogs({ cards, steps, actions }: ConnectDialogs) {
  const { signIn, consents, notice, ownApp, keyForm } = steps;
  const fallback = signIn?.fallback ?? null;

  return (
    <>
      {/* Mounted while closed: closing it is what cancels a sign-in the
          server still holds, and aborts the request in flight. */}
      <Suspense fallback={null}>
        <SciotteLoginModal
          isOpen={signIn !== null}
          onClose={actions.closeSignIn}
          onConnected={actions.signInLanded}
          target={signIn?.target ?? 'strava'}
          consentRequired={signIn?.consentRequired ?? false}
          historyMode={signIn?.historyMode ?? false}
          onFallBackToOAuth={fallback ? (ticked) => actions.fallBackToOAuth(fallback, ticked) : undefined}
          offer={signIn?.offer}
          extensionFirst={signIn ? signInStartsWithExtension(cardForSlug(signIn.target, cards)) : true}
        />
      </Suspense>

      {consents && (
        <Suspense fallback={null}>
          <ConnectConsentDialog
            open
            {...consents.offer}
            onCancel={actions.cancelConsents}
            onContinue={actions.continueConsents}
          />
        </Suspense>
      )}

      <ProviderNoticeDialog
        provider={notice?.card.provider ?? null}
        onCancel={actions.cancelNotice}
        onAccept={actions.acceptNotice}
      />

      {ownApp && (
        <OAuthAppSetupModal
          isOpen
          onClose={actions.closeOwnApp}
          onSaved={actions.ownAppSaved}
          provider={ownApp.card.provider}
          displayName={ownApp.card.display_name}
          devPortalUrl={ownApp.devPortalUrl}
          callbackUrl={ownApp.card.oauth_callback_url}
        />
      )}

      {/* Intervals.icu: the authorization when offered, and the API-key form */}
      <IntervalsIcuLinkModal
        isOpen={keyForm !== null}
        onClose={actions.closeKeyForm}
        onAuthorize={keyForm?.offersAuthorize ? actions.authorizeIntervals : undefined}
        replacesAuthorization={keyForm?.replacesAuthorization ?? false}
        consents={keyForm?.consents}
        onConnected={actions.keyLinked}
      />
    </>
  );
}

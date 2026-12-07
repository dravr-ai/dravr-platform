// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Hears a provider connection finishing and says so in the open thread
// ABOUTME: Reads the result a connect left on its return (or a message, or a storage write from another tab) and reopens the thread the flow started from

import { useEffect, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import type { ProvidersStatusResponse } from '@pierre/shared-types';
import { CALENDAR_SOURCE_PROVIDER_PREFIX, QUERY_KEYS, providerName } from '@pierre/shared-constants';
import type { OAuthNotification } from './types';
import { OAUTH_RESULT_FRESH_MS, OAUTH_RESULT_KEY } from '../../utils/oauthReturn';

/** What the open thread shows once a provider connection completes, and how it is dismissed. */
export interface OAuthCompletion {
  notification: OAuthNotification | null;
  dismiss: () => void;
}

/**
 * Listen for a completed provider OAuth flow.
 *
 * A connect returns to the tab it started from and leaves a
 * `pierre_oauth_result` entry (`settleOAuthReturn`), read when the thread
 * mounts; a connect finished in another tab of the app reaches this one as a
 * storage event, or on focus. Whichever arrives first wins; the conversation
 * the flow started from (`pierre_oauth_conversation`) is reopened.
 */
export function useOAuthCompletion(onSelectConversation: (id: string | null) => void): OAuthCompletion {
  const queryClient = useQueryClient();
  const [notification, setNotification] = useState<OAuthNotification | null>(null);

  useEffect(() => {
    let isProcessingOAuth = false;

    const extractOAuthData = () => {
      const stored = localStorage.getItem(OAUTH_RESULT_KEY);
      if (!stored) return null;

      try {
        const result = JSON.parse(stored);
        // A calendar connect settles in Settings → Agendas, which reads it there (carnet#2035).
        if (typeof result.provider === 'string' && result.provider.startsWith(CALENDAR_SOURCE_PROVIDER_PREFIX)) {
          return null;
        }
        localStorage.removeItem(OAUTH_RESULT_KEY);
        const fiveMinutesAgo = Date.now() - OAUTH_RESULT_FRESH_MS;

        if (result.type === 'oauth_completed' && result.success && result.timestamp > fiveMinutesAgo) {
          const savedConversation = sessionStorage.getItem('pierre_oauth_conversation');
          if (savedConversation) sessionStorage.removeItem('pierre_oauth_conversation');
          return { result, savedConversation };
        } else if (result.timestamp <= fiveMinutesAgo) {
          sessionStorage.removeItem('pierre_oauth_conversation');
        }
      } catch {
        // An unreadable result describes nothing: drop it.
        localStorage.removeItem(OAUTH_RESULT_KEY);
      }
      return null;
    };

    const processOAuthData = (data: { result: { provider: string }; savedConversation: string | null }) => {
      if (isProcessingOAuth) return;
      isProcessingOAuth = true;

      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.oauth.status() });
      // The provider cards and the reconnect banner read this one: a reconnect
      // finished in the tab the chat opened clears the banner here.
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.providers.status() });
      queryClient.invalidateQueries({ queryKey: QUERY_KEYS.user.profile() });

      // The brand the provider's card shows, from the status the thread already
      // holds (as OAuthCallback reads it); the brand table's name for the id until it answers.
      const { provider } = data.result;
      const providerDisplay =
        queryClient
          .getQueryData<ProvidersStatusResponse>(QUERY_KEYS.providers.status())
          ?.providers?.find((p) => p.provider === provider)?.display_name ??
        providerName(provider);
      setNotification({ provider: providerDisplay, timestamp: Date.now() });

      if (data.savedConversation) {
        onSelectConversation(data.savedConversation);
      }

      setTimeout(() => {
        isProcessingOAuth = false;
      }, 500);
    };

    const checkAndProcessOAuthResult = () => {
      const data = extractOAuthData();
      if (data) {
        processOAuthData(data);
      }
    };

    const handleOAuthMessage = (event: MessageEvent) => {
      // Validate origin to prevent cross-origin message injection
      if (event.origin !== window.location.origin) return;
      if (event.data?.type === 'oauth_completed') {
        const { provider, success } = event.data;
        if (success && !isProcessingOAuth) {
          const savedConversation = sessionStorage.getItem('pierre_oauth_conversation');
          if (savedConversation) sessionStorage.removeItem('pierre_oauth_conversation');
          processOAuthData({ result: { provider }, savedConversation });
        }
      }
    };

    const handleStorageChange = (event: StorageEvent) => {
      if (event.key === OAUTH_RESULT_KEY && event.newValue) {
        const data = extractOAuthData();
        if (data) {
          processOAuthData(data);
        }
      }
    };

    const handleVisibilityChange = () => {
      if (document.visibilityState === 'visible') {
        checkAndProcessOAuthResult();
      }
    };

    const handleFocus = () => {
      checkAndProcessOAuthResult();
    };

    window.addEventListener('message', handleOAuthMessage);
    window.addEventListener('storage', handleStorageChange);
    document.addEventListener('visibilitychange', handleVisibilityChange);
    window.addEventListener('focus', handleFocus);
    checkAndProcessOAuthResult();

    return () => {
      window.removeEventListener('message', handleOAuthMessage);
      window.removeEventListener('storage', handleStorageChange);
      document.removeEventListener('visibilitychange', handleVisibilityChange);
      window.removeEventListener('focus', handleFocus);
    };
  }, [queryClient, onSelectConversation]);

  return { notification, dismiss: () => setNotification(null) };
}

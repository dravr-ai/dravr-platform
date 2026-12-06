// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: What's new on the web: whether the flag is on, the email choice and its writes, and the posts page by page (carnet#2016)
// ABOUTME: Every write answers the stored choice, which replaces the cached one, so Home, the page and Settings agree at once

import { useCallback } from 'react';
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { QUERY_KEYS, WHATS_NEW_PAGE_SIZE } from '@pierre/shared-constants';
import { useTranslation } from '@pierre/i18n';
import type {
  ProductUpdatesEmailFrequency,
  ProductUpdatesPreferences,
  ProductUpdatesSource,
} from '@pierre/shared-types';
import { whatsNewApi } from '../services/api';
import { FEATURE_KEYS, useFeatureFlags } from './useFeatureFlags';

/** The client this build is: every write says so. */
const SURFACE = 'web' as const;

/**
 * Whether What's new is on for this account. `settled` is false while the
 * flags are still being read, so a page can tell "off" from "not known yet"
 * and never turn an athlete away on a guess.
 */
export function useWhatsNewEnabled(): { enabled: boolean; settled: boolean } {
  const { flags, isLoading } = useFeatureFlags();
  return { enabled: flags[FEATURE_KEYS.whatsNew] === true, settled: !isLoading };
}

/** What a surface reads of the email choice, and the two ways it changes. */
export interface ProductUpdatesPreferencesState {
  /** The stored choice, or null until it has been read. */
  preferences: ProductUpdatesPreferences | null;
  isError: boolean;
  /** Set the email choice from `source`; resolves with the stored choice. */
  setFrequency: (
    frequency: ProductUpdatesEmailFrequency,
    source: ProductUpdatesSource,
  ) => Promise<ProductUpdatesPreferences>;
  /** « Pas maintenant »: Home stops asking. */
  dismissAsk: () => Promise<ProductUpdatesPreferences>;
  /** A write is on its way. */
  isSaving: boolean;
}

/**
 * The email choice and whether Home still asks, read only while `active` —
 * the flag is on — so an account without What's new never calls its routes.
 */
export function useProductUpdatesPreferences(active: boolean): ProductUpdatesPreferencesState {
  const queryClient = useQueryClient();
  const query = useQuery({
    queryKey: QUERY_KEYS.whatsNew.preferences(),
    queryFn: () => whatsNewApi.getPreferences(),
    enabled: active,
  });
  const store = useCallback(
    (answer: ProductUpdatesPreferences) => {
      queryClient.setQueryData(QUERY_KEYS.whatsNew.preferences(), answer);
    },
    [queryClient],
  );
  const update = useMutation({
    mutationFn: ({ frequency, source }: { frequency: ProductUpdatesEmailFrequency; source: ProductUpdatesSource }) =>
      whatsNewApi.updatePreferences({ email_frequency: frequency, source, surface: SURFACE }),
    onSuccess: store,
  });
  const dismiss = useMutation({
    mutationFn: () => whatsNewApi.dismissAsk({ surface: SURFACE }),
    onSuccess: store,
  });
  const { mutateAsync: updateAsync } = update;
  const { mutateAsync: dismissAsync } = dismiss;
  return {
    preferences: query.data ?? null,
    isError: query.isError,
    setFrequency: useCallback(
      (frequency: ProductUpdatesEmailFrequency, source: ProductUpdatesSource) => updateAsync({ frequency, source }),
      [updateAsync],
    ),
    dismissAsk: useCallback(() => dismissAsync(), [dismissAsync]),
    isSaving: update.isPending || dismiss.isPending,
  };
}

/**
 * The published posts, newest first, a page at a time, in the reader's
 * language: a language switch reads them again. Read only while `active`.
 */
export function useWhatsNewPosts(active: boolean) {
  const { language } = useTranslation();
  return useInfiniteQuery({
    queryKey: QUERY_KEYS.whatsNew.posts(language),
    queryFn: ({ pageParam }) =>
      whatsNewApi.listPosts({
        ...(pageParam === null ? {} : { cursor: pageParam }),
        limit: WHATS_NEW_PAGE_SIZE,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor,
    enabled: active,
  });
}

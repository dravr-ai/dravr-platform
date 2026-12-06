// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: What's new domain API — the email choice, Home's one question, and the published posts (carnet#2015, #2016)
// ABOUTME: Every write answers the same shape the read does, so a client replaces its cached choice with the answer

import type { AxiosInstance } from 'axios';
import type {
  DismissProductUpdatesAskRequest,
  ListWhatsNewPostsParams,
  ProductUpdatesPreferences,
  UpdateProductUpdatesRequest,
  WhatsNewPostsPage,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';

export type {
  DismissProductUpdatesAskRequest,
  ListWhatsNewPostsParams,
  ProductUpdatesPreferences,
  UpdateProductUpdatesRequest,
  WhatsNewPostsPage,
};

/**
 * Creates the What's new API bound to an axios instance.
 */
export function createWhatsNewApi(axios: AxiosInstance) {
  return {
    /**
     * Whether What's new is on for the caller, their email choice, and
     * whether Home still asks. Answers `enabled: false` rather than 404 when
     * the feature is off for them.
     */
    async getPreferences(): Promise<ProductUpdatesPreferences> {
      const response = await axios.get<ProductUpdatesPreferences>(ENDPOINTS.WHATS_NEW.PREFERENCES);
      return response.data;
    },

    /**
     * Change the email choice. The server records the consent event with the
     * source and surface; an `in_app_ask` source also answers Home's question.
     */
    async updatePreferences(body: UpdateProductUpdatesRequest): Promise<ProductUpdatesPreferences> {
      const response = await axios.put<ProductUpdatesPreferences>(ENDPOINTS.WHATS_NEW.PREFERENCES, body);
      return response.data;
    },

    /** « Pas maintenant »: Home stops asking, and the choice stays `off`. */
    async dismissAsk(body: DismissProductUpdatesAskRequest): Promise<ProductUpdatesPreferences> {
      const response = await axios.post<ProductUpdatesPreferences>(ENDPOINTS.WHATS_NEW.DISMISS_ASK, body);
      return response.data;
    },

    /** One page of the published posts, newest first, in the caller's language. */
    async listPosts(query: ListWhatsNewPostsParams = {}): Promise<WhatsNewPostsPage> {
      const params = {
        ...(query.cursor === undefined ? {} : { cursor: query.cursor }),
        ...(query.limit === undefined ? {} : { limit: query.limit }),
      };
      const response = await axios.get<WhatsNewPostsPage>(ENDPOINTS.WHATS_NEW.POSTS, {
        params: Object.keys(params).length > 0 ? params : undefined,
      });
      return response.data;
    },
  };
}

export type WhatsNewApi = ReturnType<typeof createWhatsNewApi>;

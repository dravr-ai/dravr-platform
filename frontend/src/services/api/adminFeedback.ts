// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The admin Feedback screen's reads: the paged list, one item whole, and the screenshot a message carries
// ABOUTME: Imported directly by its lazy screen, never through the barrel, so it stays out of the entry bundle (carnet#2203)

import type {
  AdminFeedbackCursor,
  AdminFeedbackDetail,
  AdminFeedbackKind,
  AdminFeedbackPage,
  AdminFeedbackShow,
} from '@pierre/shared-types';
import { axios } from './client';

/** What one page of the list asks for. */
export interface AdminFeedbackQuery {
  tenantId: string;
  show?: AdminFeedbackShow;
  /** Only athletes whose name or email contains this. */
  athlete?: string;
  cursor?: AdminFeedbackCursor;
}

export const adminFeedbackApi = {
  /** One page of what athletes told the team, newest first. */
  async list({ tenantId, show, athlete, cursor }: AdminFeedbackQuery): Promise<AdminFeedbackPage> {
    const response = await axios.get<AdminFeedbackPage>('/api/admin/feedback', {
      params: { tenant_id: tenantId, show, athlete: athlete || undefined, ...cursor },
    });
    return response.data;
  },

  /**
   * One item whole. No tenant is named: a link from Slack opens whichever
   * tenant the list was last narrowed to, and the server decides the rest.
   */
  async get(kind: AdminFeedbackKind, id: string): Promise<AdminFeedbackDetail> {
    const response = await axios.get<AdminFeedbackDetail>(`/api/admin/feedback/${kind}/${encodeURIComponent(id)}`);
    return response.data;
  },

  /** The screenshot a written message carries. */
  async getImage(id: string): Promise<Blob> {
    const response = await axios.get<Blob>(`/api/admin/feedback/message/${encodeURIComponent(id)}/image`, {
      responseType: 'blob',
    });
    return response.data;
  },
};

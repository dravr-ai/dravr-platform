// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The admin Feedback screen's hash routes — `user-feedback`, or `user-feedback/<kind>/<id>` with one item open
// ABOUTME: The Slack card's Open in admin button links the second; a malformed hash opens the list alone

import type { AdminFeedbackKind } from '@pierre/shared-types';

/** The tab the screen lives on. `feedback` is the athlete's own thread. */
export const ADMIN_FEEDBACK_TAB = 'user-feedback';

/** The one item a route opens. */
export interface AdminFeedbackRef {
  kind: AdminFeedbackKind;
  id: string;
}

/** The route that opens one item. */
export function adminFeedbackRoute({ kind, id }: AdminFeedbackRef): string {
  return `${ADMIN_FEEDBACK_TAB}/${kind}/${id}`;
}

/** The item a subview names, or `null` for the list alone. Ids are uuids, so nothing in one is escaped. */
export function parseAdminFeedback(sub: string): AdminFeedbackRef | null {
  const [kind, id, ...rest] = sub.split('/');
  if ((kind !== 'message' && kind !== 'rating') || !/^[0-9a-f-]{36}$/i.test(id ?? '') || rest.length > 0) {
    return null;
  }
  return { kind, id };
}

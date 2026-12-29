// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: What athletes told the team, as the admin Feedback screen reads it: the list rows, one item whole, and the page cursor
// ABOUTME: Mirrors GET /api/admin/feedback and /api/admin/feedback/{kind}/{id} (carnet#2203)

import type { FeedbackAuthor } from './feedback.js';

/** Which kind of feedback a row is: a written message, or a thumb (or channel reaction) on an agent reply. */
export type AdminFeedbackKind = 'message' | 'rating';

/** What the list keeps; left out, it keeps everything. */
export type AdminFeedbackShow = 'message' | 'up' | 'down';

/** One piece of feedback. The list cuts `words` and `reply` short; one item carries them whole. */
export interface AdminFeedbackItem {
  kind: AdminFeedbackKind;
  id: string;
  tenant_id: string;
  user_id: string;
  athlete_name: string | null;
  /** Null once the account is gone. */
  athlete_email: string | null;
  /** Null for a written message. */
  rating: 'up' | 'down' | null;
  /** What the athlete wrote; null for a bare thumb or a screenshot alone. */
  words: string | null;
  /** The agent reply they rated or wrote about. */
  reply: string | null;
  /** Where that reply was stored from: a messaging channel, `web` or `mobile` for the app, null where the row names none. */
  channel: string | null;
  has_image: boolean;
  /** Whether the team has written back since. */
  replied: boolean;
  at: string;
}

/** Where the next older page resumes. */
export interface AdminFeedbackCursor {
  before: string;
  before_id: string;
}

/** `GET /api/admin/feedback`, newest first. */
export interface AdminFeedbackPage {
  scope: { kind: 'all_tenants' } | { kind: 'tenant'; tenant_id: string };
  items: AdminFeedbackItem[];
  /** Null on the last page. */
  next: AdminFeedbackCursor | null;
}

/** One message that followed the feedback in the athlete's thread. */
export interface AdminFeedbackReply {
  id: string;
  author: FeedbackAuthor;
  body: string;
  at: string;
}

/** `GET /api/admin/feedback/{kind}/{id}`. */
export interface AdminFeedbackDetail extends AdminFeedbackItem {
  /** The agent behind the reply. */
  agent_name: string | null;
  conversation_id: string | null;
  message_id: string | null;
  /** The web route a message was written from. */
  screen: string | null;
  app_version: string | null;
  locale: string | null;
  /** Oldest first. */
  replies: AdminFeedbackReply[];
}

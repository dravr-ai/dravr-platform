// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: How the admin Feedback screen names things: the athlete, the kind of feedback, where it came from and when
// ABOUTME: English only, like the rest of the admin console; a kind is always its icon and its words, never colour alone

import { dayLabelFor, formatDateTime, formatMessageTime, resolveChannelOrigin } from '@pierre/chat-utils';
import type { AdminFeedbackItem } from '@pierre/shared-types';
import { ADMIN_LOCALE } from '../utils/adminLocale';

/** The athlete's name, else their email; an account deleted since has neither. */
export function athleteLabel(item: Pick<AdminFeedbackItem, 'athlete_name' | 'athlete_email'>): string {
  return item.athlete_name ?? item.athlete_email ?? 'Deleted account';
}

export function kindLabel({ rating }: Pick<AdminFeedbackItem, 'rating'>): string {
  if (rating === null) return 'Message';
  return rating === 'up' ? 'Thumbs up' : 'Thumbs down';
}

/** Where it was given: a message is always written in the app, a rating where the reply was read. */
export function sourceLabel({ kind, channel }: Pick<AdminFeedbackItem, 'kind' | 'channel'>): string {
  if (kind === 'message') return 'App';
  return resolveChannelOrigin({ channel_type: channel })?.label ?? 'App';
}

/** A row's time: the hour today, then the day. */
export function shortWhen(iso: string): string {
  const day = dayLabelFor(iso, ADMIN_LOCALE);
  if (day.kind === 'today') return formatMessageTime(iso, ADMIN_LOCALE);
  if (day.kind === 'yesterday') return 'Yesterday';
  const date = new Date(iso);
  return new Intl.DateTimeFormat(ADMIN_LOCALE, {
    day: 'numeric',
    month: 'short',
    ...(date.getFullYear() === new Date().getFullYear() ? {} : { year: 'numeric' }),
  }).format(date);
}

/** An item's own time, always with the hour. */
export function fullWhen(iso: string): string {
  const day = dayLabelFor(iso, ADMIN_LOCALE);
  if (day.kind === 'date') return formatDateTime(iso, ADMIN_LOCALE);
  return `${day.kind === 'today' ? 'Today' : 'Yesterday'} at ${formatMessageTime(iso, ADMIN_LOCALE)}`;
}

/** A reply's words without the markdown marks a two-line quote cannot draw. */
export function plainText(markdown: string): string {
  return markdown
    .replace(/\*\*|__|`+/g, '')
    .replace(/^\s*(?:#{1,6}|>|[-*+])\s+/gm, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1');
}

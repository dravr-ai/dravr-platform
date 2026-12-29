// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: What the admin Feedback screen reads, mocked: thumbs, written messages, one with a screenshot, long text and none
// ABOUTME: The list answers the screen's filters the way the server does, so a filtered view is really filtered

import type { Page } from '@playwright/test';
import type { AdminFeedbackDetail, AdminFeedbackItem } from '@pierre/shared-types';

export const RATING_ID = '0b8f3a52-6f0e-4d0e-9d53-1f2f7a1c0001';
export const LONG_ID = '0b8f3a52-6f0e-4d0e-9d53-1f2f7a1c0002';
export const MESSAGE_ID = '0b8f3a52-6f0e-4d0e-9d53-1f2f7a1c0003';
const DOWN_ID = '0b8f3a52-6f0e-4d0e-9d53-1f2f7a1c0004';
const GONE_ACCOUNT_ID = '0b8f3a52-6f0e-4d0e-9d53-1f2f7a1c0005';

const HOUR_MS = 3_600_000;
const ago = (hours: number) => new Date(Date.now() - hours * HOUR_MS).toISOString();

const REPLY = [
  'Solid ride. You held **182 W** for an hour, 4 % above last week at the same heart rate.',
  '',
  '### This week',
  '- **Tuesday**: 45 min easy',
  '- **Thursday**: 4 × 8 min at threshold, 3 min easy between',
  '',
  'Keep Sunday long and flat.',
].join('\n');

const LONG_WORDS =
  'The plan put two hard sessions back to back again, and when I asked to move one it moved the long ride instead. ' +
  'I have work travel on Thursday, which I had written in my notes. See ' +
  'https://example.com/a/very/long/address/that/has/no/place/to/break/because/it/is/one/single/word/from/end/to/end ' +
  'for the week as I would like it.\n\nThe rest is great.';

const base = {
  tenant_id: 'tenant-a',
  user_id: 'user-1',
  athlete_email: 'camille@example.com',
  words: null,
  reply: null,
  channel: null,
  has_image: false,
  replied: false,
  agent_name: null,
  conversation_id: 'conversation-1',
  message_id: 'message-1',
  screen: null,
  app_version: null,
  locale: 'fr',
  replies: [],
};

export const DETAILS: AdminFeedbackDetail[] = [
  { ...base, kind: 'rating', id: RATING_ID, athlete_name: 'Camille Roy', rating: 'up', reply: REPLY, agent_name: 'Cycling agent', at: ago(0) },
  {
    ...base,
    kind: 'message',
    id: LONG_ID,
    athlete_name: 'Maximilienne-Alexandrine de La Rochefoucauld-Montbel',
    rating: null,
    words: LONG_WORDS,
    reply: REPLY,
    agent_name: 'Cycling agent',
    replied: true,
    at: ago(26),
    replies: [
      { id: 'r1', author: 'team', body: 'Thank you. The move now takes the session you name.', at: ago(20) },
      { id: 'r2', author: 'athlete', body: 'It works, thanks!', at: ago(18) },
    ],
  },
  {
    ...base,
    kind: 'message',
    id: MESSAGE_ID,
    athlete_name: null,
    athlete_email: 'marc@example.com',
    rating: null,
    words: 'The map is blank on my last run.',
    has_image: true,
    screen: '/activity',
    app_version: '2.14.0',
    conversation_id: null,
    message_id: null,
    at: ago(75),
  },
  {
    ...base,
    kind: 'rating',
    id: DOWN_ID,
    athlete_name: 'Marc Lavoie',
    rating: 'down',
    words: 'Too long',
    reply: REPLY,
    agent_name: 'Running agent',
    channel: 'telegram',
    at: ago(100),
  },
  { ...base, kind: 'rating', id: GONE_ACCOUNT_ID, athlete_name: null, athlete_email: null, rating: 'up', at: ago(24 * 400) },
];

function excerpt(detail: AdminFeedbackDetail): AdminFeedbackItem {
  const { kind, id, tenant_id, user_id, athlete_name, athlete_email, rating, words, reply, channel, has_image, replied, at } = detail;
  return { kind, id, tenant_id, user_id, athlete_name, athlete_email, rating, words, reply, channel, has_image, replied, at };
}

const SCREENSHOT =
  '<svg xmlns="http://www.w3.org/2000/svg" width="390" height="844"><rect width="390" height="844" fill="#e8ece9"/>' +
  '<rect x="24" y="96" width="342" height="260" rx="16" fill="#c9d3cd"/></svg>';

/** Answers the list, each item and the screenshot; an id nobody gave feedback under is a 404. */
export async function mockAdminFeedback(page: Page, details: AdminFeedbackDetail[] = DETAILS) {
  await page.route('**/api/admin/feedback**', (route) => {
    const query = new URL(route.request().url()).searchParams;
    const show = query.get('show');
    const athlete = (query.get('athlete') ?? '').toLowerCase();
    const items = details
      .filter((d) => !show || (show === 'message' ? d.kind === 'message' : d.rating === show))
      .filter((d) => `${d.athlete_name ?? ''} ${d.athlete_email ?? ''}`.toLowerCase().includes(athlete))
      .map(excerpt);
    return route.fulfill({ json: { scope: { kind: 'all_tenants' }, items, next: null } });
  });
  await page.route('**/api/admin/feedback/*/*', (route) => {
    const id = new URL(route.request().url()).pathname.split('/').pop();
    const detail = details.find((d) => d.id === id);
    return detail
      ? route.fulfill({ json: detail })
      : route.fulfill({ status: 404, json: { code: 'ResourceNotFound', message: 'Feedback not found' } });
  });
  await page.route('**/api/admin/feedback/message/*/image', (route) =>
    route.fulfill({ contentType: 'image/svg+xml', body: SCREENSHOT }),
  );
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins how a What's new post is read: its week, its sections, where its action leads, the policy link (carnet#2016)
// ABOUTME: And that the notice's screen opens the page once the server's catalogue carries it, and the category waits on its flag

import { afterEach, describe, expect, it, vi } from 'vitest';
import type { WhatsNewEntry } from '@pierre/shared-types';
import {
  NOTIFICATION_CATEGORIES,
  isNotificationCategoryOffered,
  productUpdatesPolicyUrl,
  surfaceById,
  whatsNewCtaRoute,
  whatsNewSections,
  whatsNewWeekDays,
  whatsNewWeekNumber,
} from '../src';

function entry(id: string, fields: Partial<WhatsNewEntry> = {}): WhatsNewEntry {
  return {
    id,
    audience: ['athlete'],
    surface: ['web'],
    weight: 'normal',
    title: id,
    body: `${id} body`,
    ...fields,
  };
}

describe('a post\'s week', () => {
  it('reads the week number out of the ISO week', () => {
    expect(whatsNewWeekNumber('2026-W49')).toBe(49);
    expect(whatsNewWeekNumber('2026-W01')).toBe(1);
  });

  it('reads nothing out of a value that is not an ISO week', () => {
    expect(whatsNewWeekNumber('2026-49')).toBeNull();
    expect(whatsNewWeekNumber('2026-W00')).toBeNull();
    expect(whatsNewWeekNumber('2026-W54')).toBeNull();
    expect(whatsNewWeekDays('soon')).toBeNull();
  });

  it('spans Monday to Sunday of the ISO week', () => {
    // 2026 starts on a Thursday, so week 1 opens on Monday 2025-12-29.
    const week49 = whatsNewWeekDays('2026-W49');
    expect(week49?.monday.toISOString().slice(0, 10)).toBe('2026-11-30');
    expect(week49?.sunday.toISOString().slice(0, 10)).toBe('2026-12-06');
    expect(whatsNewWeekDays('2026-W01')?.monday.toISOString().slice(0, 10)).toBe('2025-12-29');
    // 2021 starts on a Friday: its week 1 opens on Monday January 4th.
    expect(whatsNewWeekDays('2021-W01')?.monday.toISOString().slice(0, 10)).toBe('2021-01-04');
  });
});

describe('a week\'s sections', () => {
  it('leads with the headline, then the athlete\'s changes, the coach\'s, and the fixes, each in post order', () => {
    const sections = whatsNewSections([
      entry('fix-1', { weight: 'fix' }),
      entry('normal-1'),
      entry('coach-1', { audience: ['coach'] }),
      entry('lead', { weight: 'headline' }),
      entry('both', { audience: ['athlete', 'coach'] }),
      entry('fix-coach', { weight: 'fix', audience: ['coach'] }),
    ]);
    expect(sections.headline?.id).toBe('lead');
    // An entry for athletes and coaches both reads as an athlete's.
    expect(sections.forYou.map((e) => e.id)).toEqual(['normal-1', 'both']);
    expect(sections.forCoaches.map((e) => e.id)).toEqual(['coach-1']);
    // A fix is a fix whoever it is for.
    expect(sections.fixed.map((e) => e.id)).toEqual(['fix-1', 'fix-coach']);
  });

  it('keeps one headline: a second reads as a change', () => {
    const sections = whatsNewSections([
      entry('first', { weight: 'headline' }),
      entry('second', { weight: 'headline' }),
    ]);
    expect(sections.headline?.id).toBe('first');
    expect(sections.forYou.map((e) => e.id)).toEqual(['second']);
  });

  it('has no headline and empty sections for a post with nothing in it', () => {
    expect(whatsNewSections([])).toEqual({ headline: null, forYou: [], forCoaches: [], fixed: [] });
  });
});

describe('where an entry\'s action leads', () => {
  it('opens a notification screen where its notice would', () => {
    expect(whatsNewCtaRoute('connections')).toBe('settings/connections');
    expect(whatsNewCtaRoute('activity')).toBe('home');
  });

  it('opens a destination of the registry', () => {
    expect(whatsNewCtaRoute('plan')).toBe('plan');
    expect(whatsNewCtaRoute('discover')).toBe('discover');
    expect(whatsNewCtaRoute('notifications')).toBe('settings/notifications');
  });

  it('leads nowhere for a screen this build does not know, or the chat without a thread', () => {
    expect(whatsNewCtaRoute('nowhere')).toBeNull();
    expect(whatsNewCtaRoute('coach')).toBeNull();
  });
});

describe('the page in the registry', () => {
  it('is a surface of its own at #whats-new, off the rail', () => {
    expect(surfaceById('whats-new')).toMatchObject({ web: 'whats-new', webNav: null, blocks: [] });
  });
});

describe('a What\'s new notice (carnet#2016)', () => {
  afterEach(() => {
    vi.doUnmock('../src/surface-capabilities.generated');
    vi.resetModules();
  });

  it('opens the page once the server\'s catalogue names the screen', async () => {
    // The server adds `whats_new` to its screen vocabulary and regenerates the
    // catalogue; until then this stands in for that row, pointing at the
    // registry's `whats-new` destination.
    vi.resetModules();
    vi.doMock('../src/surface-capabilities.generated', async (importOriginal) => {
      const actual = await importOriginal<typeof import('../src/surface-capabilities.generated')>();
      return {
        ...actual,
        NOTIFICATION_SCREEN_SURFACES: { ...actual.NOTIFICATION_SCREEN_SURFACES, whats_new: 'whats-new' },
      };
    });
    const routing = await import('../src/notification-routing');
    const notice = { screen: 'whats_new', params: { week: '49' } };
    expect(routing.resolveNotificationDestination(notice)).toEqual({ route: 'whats-new' });
    expect(routing.webNotificationRoute(notice)).toBe('whats-new');
  });
});

describe('the What\'s new category', () => {
  it('is a live category', () => {
    expect(NOTIFICATION_CATEGORIES).toContain('product_updates');
  });

  it('is offered only to an account with the whats_new flag', () => {
    expect(isNotificationCategoryOffered('product_updates', { whats_new: true })).toBe(true);
    expect(isNotificationCategoryOffered('product_updates', { whats_new: false })).toBe(false);
    expect(isNotificationCategoryOffered('product_updates', {})).toBe(false);
  });

  it('leaves every other category, and one this build has not heard of, offered', () => {
    for (const category of NOTIFICATION_CATEGORIES.filter((c) => c !== 'product_updates')) {
      expect(isNotificationCategoryOffered(category, {})).toBe(true);
    }
    expect(isNotificationCategoryOffered('future', {})).toBe(true);
  });
});

describe('the policy link under the email choice', () => {
  it('opens the product updates section of the policy in the reader\'s language', () => {
    expect(productUpdatesPolicyUrl('en')).toBe('https://dravr.ai/privacy#product-updates');
    expect(productUpdatesPolicyUrl('fr')).toBe('https://dravr.ai/fr/privacy#product-updates');
    expect(productUpdatesPolicyUrl('fr-CA')).toBe('https://dravr.ai/fr/privacy#product-updates');
    // The site publishes the policy in English and French only.
    expect(productUpdatesPolicyUrl('de')).toBe('https://dravr.ai/privacy#product-updates');
    expect(productUpdatesPolicyUrl(undefined)).toBe('https://dravr.ai/privacy#product-updates');
  });
});

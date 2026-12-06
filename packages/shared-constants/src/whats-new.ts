// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: How a What's new post is read on screen: its week, its sections, its surface tags, where its action leads (carnet#2016)
// ABOUTME: Pure functions over the wire post, so every client splits a week the same way

import type {
  ProductUpdatesEmailFrequency,
  WhatsNewEntry,
  WhatsNewSurface,
} from '@pierre/shared-types';
import { webNotificationRoute } from './notification-routing';
import { destinationRoute } from './surfaces';

/** Corpus key of each surface tag an entry carries. */
export const WHATS_NEW_SURFACE_LABEL_KEY: Record<WhatsNewSurface, string> = {
  web: 'whatsNew.surface.web',
  iphone: 'whatsNew.surface.iphone',
  chat: 'whatsNew.surface.chat',
  everywhere: 'whatsNew.surface.everywhere',
};

/** The Settings choices, in the order the radio group lists them, with their words. */
export const PRODUCT_UPDATES_FREQUENCY_CHOICES: readonly {
  value: ProductUpdatesEmailFrequency;
  labelKey: string;
  hintKey: string;
}[] = [
  { value: 'weekly', labelKey: 'whatsNew.settings.weekly', hintKey: 'whatsNew.settings.weeklyHint' },
  { value: 'launches', labelKey: 'whatsNew.settings.launches', hintKey: 'whatsNew.settings.launchesHint' },
  { value: 'off', labelKey: 'whatsNew.settings.off', hintKey: 'whatsNew.settings.offHint' },
];

/** How many posts one page of the page asks for. */
export const WHATS_NEW_PAGE_SIZE = 10;

/** `2026-W49` → its year and week, or null for anything else. */
function parseIsoWeek(week: string): { year: number; week: number } | null {
  const match = /^(\d{4})-W(\d{2})$/.exec(week);
  if (match === null) return null;
  const parsed = { year: Number(match[1]), week: Number(match[2]) };
  return parsed.week >= 1 && parsed.week <= 53 ? parsed : null;
}

/** The week number a post's `week` names, for « Semaine 49 »; null when it is not an ISO week. */
export function whatsNewWeekNumber(week: string): number | null {
  return parseIsoWeek(week)?.week ?? null;
}

/**
 * The Monday and Sunday of a post's ISO week, at UTC midnight; null when
 * `week` is not one. ISO week 1 is the week holding the year's first
 * Thursday, so its Monday is found from January 4th, always in it.
 */
export function whatsNewWeekDays(week: string): { monday: Date; sunday: Date } | null {
  const parsed = parseIsoWeek(week);
  if (parsed === null) return null;
  const january4 = new Date(Date.UTC(parsed.year, 0, 4));
  const isoDay = january4.getUTCDay() === 0 ? 7 : january4.getUTCDay();
  const monday = new Date(january4);
  monday.setUTCDate(january4.getUTCDate() - (isoDay - 1) + (parsed.week - 1) * 7);
  const sunday = new Date(monday);
  sunday.setUTCDate(monday.getUTCDate() + 6);
  return { monday, sunday };
}

/** A week's entries in the order the page draws them. */
export interface WhatsNewSections {
  /** The one change the week leads with, drawn as a card. */
  headline: WhatsNewEntry | null;
  /** Everything else an athlete reads: « Aussi pour toi ». */
  forYou: WhatsNewEntry[];
  /** What only a coach reads: « Pour les entraîneurs ». */
  forCoaches: WhatsNewEntry[];
  /** The fixes: « Corrigé ». */
  fixed: WhatsNewEntry[];
}

/** An entry only a coach reads: for coaches and not for athletes. */
function coachOnly(entry: WhatsNewEntry): boolean {
  return entry.audience.includes('coach') && !entry.audience.includes('athlete');
}

/**
 * Split a week's entries into the page's sections, each in the post's order.
 *
 * The server sends a coach-only entry only to a reader who coaches, so its
 * section appears for them alone. An entry for athletes and coaches both
 * reads as an athlete's. A fix is a fix whoever it is for. Should a post
 * carry a second headline, the first leads and the rest read as changes.
 */
export function whatsNewSections(entries: readonly WhatsNewEntry[]): WhatsNewSections {
  const sections: WhatsNewSections = { headline: null, forYou: [], forCoaches: [], fixed: [] };
  for (const entry of entries) {
    if (entry.weight === 'fix') {
      sections.fixed.push(entry);
    } else if (entry.weight === 'headline' && sections.headline === null) {
      sections.headline = entry;
    } else if (coachOnly(entry)) {
      sections.forCoaches.push(entry);
    } else {
      sections.forYou.push(entry);
    }
  }
  return sections;
}

/**
 * The web route an entry's action opens, or null when the screen is one this
 * build does not know.
 *
 * The screen is read first as a notification screen, so the action and a
 * notice land in the same place; then as a destination id of the registry
 * (`plan`, `discover`, a settings pane), the vocabulary the server validates
 * a post's actions against (`WHATS_NEW_CTA_DESTINATIONS` in pierre-core). A
 * screen neither knows draws no button rather than one that leads nowhere.
 */
export function whatsNewCtaRoute(screen: string): string | null {
  return webNotificationRoute({ screen }) ?? destinationRoute(screen);
}

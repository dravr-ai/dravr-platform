// ABOUTME: Notification constants and utilities for the web app
// ABOUTME: Category metadata (scheme-aware hues, labels, blurbs, icon names), time formatting, preference choices and merging

import type { ColorScheme } from './design-system';
import { countKey } from '@pierre/chat-utils';
import { COLLAPSED_SIMILAR_KEYS, PER_DAY_KEYS } from './count-keys';
import type {
  NotificationCategory,
  NotificationPreferenceItem,
  UpdateNotificationPreferenceRequest,
} from '@pierre/shared-types';

/** A client's `t`. This module has no locale of its own. */
type Translate = (key: string, params?: Record<string, string | number>) => string;

/** Category display metadata shared across all frontends */
export interface NotificationCategoryMeta {
  /** Corpus key for the category name; the client resolves it. */
  labelKey: string;
  /** Lucide icon name (the web app uses lucide) */
  iconName: string;
}

/** One hex per category, for one scheme. */
export type NotificationCategoryColors = Record<NotificationCategory, string>;

/**
 * Canonical category metadata for notification rendering.
 *
 * Notification categories (training/recovery/coach/achievement/system/
 * product_updates) are their own taxonomy, not the four fitness pillars
 * (activity/nutrition/recovery/mobility) — `training` and `recovery` share a
 * name with a pillar but not a source: coach, achievement, system and
 * product_updates have no pillar equivalent at all. These
 * are this taxonomy's own swatches — not pulled from `PILLAR_COLORS`, and not
 * meant to be — but they follow its scheme-paired shape, for the reason that
 * shape exists.
 */
// `labelKey` rather than `label`: this metadata is shared with mobile and
// rendered on an athlete screen, so the words come from the corpus. They
// shipped as English strings here, which is why no scan of the frontend
// components ever saw them.
export const NOTIFICATION_CATEGORY_META: Record<NotificationCategory, NotificationCategoryMeta> = {
  training: { labelKey: 'notifPrefs.catTraining', iconName: 'dumbbell' },
  recovery: { labelKey: 'notifPrefs.catRecovery', iconName: 'heart' },
  coach: { labelKey: 'notifPrefs.catCoach', iconName: 'message-circle' },
  achievement: { labelKey: 'notifPrefs.catAchievement', iconName: 'trophy' },
  system: { labelKey: 'notifPrefs.catSystem', iconName: 'settings' },
  // What's new: a notice when a post is published (carnet#2016).
  product_updates: { labelKey: 'notifPrefs.catProductUpdates', iconName: 'sparkles' },
} as const;

/**
 * The category hues, per scheme.
 *
 * These began as one flat hex per category, described as "chosen to read on
 * the app's `surface` in either scheme". That held while the only consumer was
 * the web panel's 8px dot. Mobile then painted the category *word* in the same
 * hex, and on the dark canvas (`#11130f`) the near-black forest greens landed
 * at 1.13:1 (coach) — the label was the canvas. Every value
 * here now clears 4.5:1 against its own scheme's surface; `recovery` and
 * `system` moved on the light side too, where they sat at 4.34 and 4.25.
 *
 * Paired like `PILLARS` and read the same way: index by the athlete's scheme
 * rather than reaching for one half, because a consumer that takes one and
 * hard-codes the other is how a palette drifts.
 */
export const NOTIFICATION_CATEGORY_COLORS: Record<ColorScheme, NotificationCategoryColors> = {
  light: {
    training: '#3c6658',    // deep sage
    recovery: '#4e6c74',    // muted slate
    coach: '#00241a',       // near-black forest green
    achievement: '#896429', // warm bronze
    system: '#5f6762',      // neutral grey
    product_updates: '#255f4d', // sage forest, Dravr's own voice (6.88:1 on surface)
  },
  dark: {
    training: '#7fae9b',    // deep sage, lifted for dark surfaces
    recovery: '#8fb3bc',    // muted slate, lifted
    coach: '#5cc9a3',       // forest green, lifted
    achievement: '#d4a95e', // warm bronze, lifted
    system: '#a6aea8',      // neutral grey, lifted
    product_updates: '#a3d0be', // sage forest, lifted (10.96:1 on surface)
  },
} as const;

/** All notification categories in display order */
export const NOTIFICATION_CATEGORIES: readonly NotificationCategory[] = [
  'training',
  'recovery',
  'coach',
  'achievement',
  'system',
  'product_updates',
] as const;

/**
 * The feature flag a category waits on, by the flag's storage string.
 *
 * What's new ships dark behind `whats_new` (carnet#2016): until an account has
 * the flag, nothing is sent under `product_updates`, so a switch for it would
 * govern notices that never come.
 */
const NOTIFICATION_CATEGORY_FLAG: Partial<Record<NotificationCategory, string>> = {
  product_updates: 'whats_new',
};

/**
 * Whether a surface offers this category to an account with these effective
 * flags: always, unless the category waits on a flag the account does not
 * have. A category this build has not heard of is offered, as the merge
 * below appends it.
 */
export function isNotificationCategoryOffered(
  category: string,
  flags: Readonly<Record<string, boolean | undefined>>,
): boolean {
  const flag = NOTIFICATION_CATEGORY_FLAG[category as NotificationCategory];
  return flag === undefined || flags[flag] === true;
}

/**
 * Categories no surface offers any more, which stored rows can still name.
 *
 * AI Insights and Reminders were deleted on carnet#1436 and migration 20261106140000
 * deleted their stored preferences, but a phone on an older build still names both
 * and the server still accepts them, so such a row can be written again. Unlike a
 * category this build has not heard of, one of these must never reappear as a
 * settings row.
 */
const RETIRED_NOTIFICATION_CATEGORIES: readonly string[] = ['ai', 'reminders'];

/**
 * The category a notification row is displayed under.
 *
 * The metadata and colour maps hold only live categories, while the feed returns
 * whatever a stored row says: a row raised under a retired category, or under
 * one newer than this build. Those read as `system` so the row still renders
 * instead of taking the whole list down on a missing map entry.
 */
export function displayNotificationCategory(category: string): NotificationCategory {
  return NOTIFICATION_CATEGORIES.find((known) => known === category) ?? 'system';
}

/**
 * What a category means before the athlete has ever touched it.
 *
 * The dispatcher decides this, not the screen: `check_suppression` looks the
 * category up among the stored rows and, finding none, delivers the
 * notification. Absent therefore means enabled, with no quiet hours, no zone
 * and no per-day cap of the athlete's own.
 */
export function defaultNotificationPreference(
  category: NotificationCategory,
): NotificationPreferenceItem {
  return {
    category,
    enabled: true,
    sub_preferences: null,
    quiet_hours_start: null,
    quiet_hours_end: null,
    timezone: null,
    max_per_day: null,
  };
}

/**
 * Every category's current setting, defaults filled in.
 *
 * `GET /api/notifications/preferences` returns OVERRIDES: the table holds a row
 * only once something has been changed, so an account that has never opened the
 * screen gets `{"preferences": []}`. Both surfaces looked each known category
 * up in that response and kept only what came back, which for that account is
 * nothing — no rows, no quiet hours, no daily cap, on a screen whose entire
 * content is that list.
 *
 * One function, because every surface asks the same question and a second copy is
 * a second answer. Anything the server returns that this build does not know is
 * appended rather than dropped, so a category added server-side still reaches
 * the athlete. A retired category is the exception: it is dropped, and the rest
 * of the list is untouched.
 */
export function mergeNotificationPreferences(
  stored: readonly NotificationPreferenceItem[],
): NotificationPreferenceItem[] {
  const byCategory = new Map<string, NotificationPreferenceItem>(
    stored.map((p) => [p.category, p]),
  );
  const known = NOTIFICATION_CATEGORIES.map(
    (category) => byCategory.get(category) ?? defaultNotificationPreference(category),
  );
  const extra = stored.filter(
    (p) =>
      !NOTIFICATION_CATEGORIES.includes(p.category) &&
      !RETIRED_NOTIFICATION_CATEGORIES.includes(p.category),
  );
  return [...known, ...extra];
}

/**
 * Format a timestamp as a relative time string, in the athlete's language.
 *
 * It built `Just now` and `5m ago` by hand,
 * which both notification centres rendered verbatim under French chrome, and
 * the first fix reached for `Intl.RelativeTimeFormat` — which the former React
 * Native app's JavaScript engine did not ship, so its notification list crashed with
 * "Cannot read property 'prototype' of undefined" (carnet#227). The catalogue
 * carries the wording instead: it exists on every runtime, and the four
 * phrasings are short enough that no locale needs a plural rule.
 */
export function formatNotificationTime(dateStr: string, t: Translate): string {
  const elapsedMs = Date.now() - new Date(dateStr).getTime();
  const minutes = Math.floor(elapsedMs / 60_000);
  const hours = Math.floor(elapsedMs / 3_600_000);
  const days = Math.floor(elapsedMs / 86_400_000);

  // Beyond a week a date reads better than "8 days ago", which is the call the
  // hand-rolled version made too.
  if (days >= 7) return new Date(dateStr).toLocaleDateString();
  if (minutes < 1) return t('notifications.justNow');
  if (hours < 1) return t('notifications.minutesAgo', { count: minutes });
  if (days < 1) return t('notifications.hoursAgo', { count: hours });
  return t('notifications.daysAgo', { count: days });
}

/**
 * Format a collapsed notification count for display, in the athlete's language.
 *
 * Returns null when the notification is not collapsed (count <= 1). The
 * catalogue carries the words, one and many, so the notification centre
 * reads it in the athlete's language; [`countKey`] picks between them, a rule
 * kept from the former React Native app, whose engine had no plural rules.
 */
export function formatCollapsedCount(
  count: number | undefined,
  t: Translate,
  language: string | undefined,
): string | null {
  if (!count || count <= 1) return null;
  const similar = count - 1;
  return t(countKey(similar, language, COLLAPSED_SIMILAR_KEYS), { count: similar });
}

/**
 * The daily-cap choices a preference surface offers, in menu order.
 *
 * `null` means no cap. The server validates `max_per_day` against `0..=1000`,
 * so every value here is inside that range and a cap of 0 is deliberately
 * absent — muting a category is what the enabled switch is for.
 */
export const NOTIFICATION_MAX_PER_DAY_CHOICES: readonly (number | null)[] = [
  null,
  1,
  3,
  5,
  10,
  20,
] as const;

/**
 * What each category actually sends, in the athlete's words, as catalogue keys.
 *
 * The category metadata carries the label, the colour and the icon — the three
 * things a notification row needs. A preferences surface needs one more thing:
 * what muting the category costs you. Both surfaces describe the same switch,
 * so they read the one map: a difference here would be a difference in what
 * the athlete believes muting costs them.
 */
export const NOTIFICATION_CATEGORY_BLURB_KEYS: Record<NotificationCategory, string> = {
  training: 'notifPrefs.blurbTraining',
  recovery: 'notifPrefs.blurbRecovery',
  coach: 'notifPrefs.blurbCoach',
  achievement: 'notifPrefs.blurbAchievement',
  system: 'notifPrefs.blurbSystem',
  product_updates: 'notifPrefs.blurbProductUpdates',
};

/**
 * Quiet-hours boundaries on the hour, with `''` first for "Off".
 *
 * The wire format is `HH:MM`; the server compares against it directly, so the
 * values are generated in that format rather than parsed back from a label.
 */
export const NOTIFICATION_QUIET_HOUR_VALUES: readonly string[] = [
  '',
  ...Array.from({ length: 24 }, (_, hour) => `${String(hour).padStart(2, '0')}:00`),
];

/**
 * The device's IANA zone, stored with quiet hours on a category that has never
 * had one. `UTC` when the runtime cannot name its zone.
 */
export function localTimezone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  } catch {
    return 'UTC';
  }
}

/**
 * Label for one daily-cap choice.
 *
 * Takes the caller's `t` and `language` rather than holding a translator: this
 * module has no locale, and the caller re-renders the label when the athlete
 * changes language. [`countKey`] picks the form, so the cap reads like every
 * other count in the athlete's language.
 */
export function notificationCapLabel(choice: number | null, t: Translate, language: string | undefined): string {
  if (choice === null) return t('frag.noLimit');
  return t(countKey(choice, language, PER_DAY_KEYS), { count: choice });
}

/**
 * Build the request that changes one field of a category preference.
 *
 * `PUT /api/notifications/preferences` is an upsert over the whole row: any
 * field the request omits is written as NULL, so sending `{category, enabled}`
 * alone silently erases that category's quiet hours and daily cap. Every field
 * of the current item is therefore restated and only `patch` differs.
 *
 * Both preference surfaces build their request here so neither can rediscover
 * that the hard way.
 */
export function notificationPreferenceUpdate(
  current: NotificationPreferenceItem,
  patch: Partial<Omit<UpdateNotificationPreferenceRequest, 'category'>>,
): UpdateNotificationPreferenceRequest {
  const request: UpdateNotificationPreferenceRequest = {
    category: current.category,
    enabled: current.enabled,
  };
  if (current.sub_preferences !== null) request.sub_preferences = current.sub_preferences;
  if (current.quiet_hours_start !== null) request.quiet_hours_start = current.quiet_hours_start;
  if (current.quiet_hours_end !== null) request.quiet_hours_end = current.quiet_hours_end;
  if (current.timezone !== null) request.timezone = current.timezone;
  if (current.max_per_day !== null) request.max_per_day = current.max_per_day;

  for (const [key, value] of Object.entries(patch)) {
    if (value === undefined) {
      // An explicit undefined clears the field: the upsert writes NULL for
      // whatever the request leaves out, which is exactly "no quiet hours".
      delete request[key as keyof UpdateNotificationPreferenceRequest];
    } else {
      Object.assign(request, { [key]: value });
    }
  }
  return request;
}

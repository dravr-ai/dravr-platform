// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The wire types of What's new — the email choice behind `/api/me/product-updates` and the posts `/api/whats-new` serves (carnet#2015, #2016)
// ABOUTME: A post arrives in the reader's language with its coach-only entries already filtered by the server

/**
 * How often an account wants What's new by email: every week, only the major
 * launches, or never. `off` is where every account starts; the app shows the
 * posts whatever this says.
 */
export type ProductUpdatesEmailFrequency = 'off' | 'launches' | 'weekly';

/**
 * Where a client changed the choice: the Settings radio group, or the one
 * question Home asks. The server records it with the consent event.
 */
export type ProductUpdatesSource = 'settings' | 'in_app_ask';

/** The client a choice was made on. */
export type ProductUpdatesSurface = 'web' | 'ios';

/** `GET /api/me/product-updates`, and the answer to every write on it. */
export interface ProductUpdatesPreferences {
  /** Whether What's new is on for this account; every other field is moot while it is off. */
  enabled: boolean;
  email_frequency: ProductUpdatesEmailFrequency;
  /**
   * Whether Home still asks: on, never asked, and the choice still `off`.
   * Answering the question, either way, clears it for good.
   */
  ask_pending: boolean;
  /** The address the emails go to, which the Settings description names. */
  email: string;
}

/** `PUT /api/me/product-updates`. */
export interface UpdateProductUpdatesRequest {
  email_frequency: ProductUpdatesEmailFrequency;
  source: ProductUpdatesSource;
  surface: ProductUpdatesSurface;
}

/** `POST /api/me/product-updates/ask/dismiss`: « Pas maintenant ». */
export interface DismissProductUpdatesAskRequest {
  surface: ProductUpdatesSurface;
}

/** A weekly post, or a launch published on its own. */
export type WhatsNewPostKind = 'weekly' | 'launch';

/** Who an entry is for. Coach-only entries reach only readers who coach. */
export type WhatsNewAudience = 'athlete' | 'coach';

/** Where the change can be seen. */
export type WhatsNewSurface = 'web' | 'iphone' | 'chat' | 'everywhere';

/**
 * How much an entry weighs: the one headline of the week, an ordinary
 * change, or a fix.
 */
export type WhatsNewWeight = 'headline' | 'normal' | 'fix';

/** The one action an entry may carry, opening a screen of the app. */
export interface WhatsNewCta {
  label: string;
  /** A screen the web router knows: a notification screen or a destination id. */
  screen: string;
}

/** One change in a post. */
export interface WhatsNewEntry {
  id: string;
  audience: WhatsNewAudience[];
  surface: WhatsNewSurface[];
  weight: WhatsNewWeight;
  title: string;
  body: string;
  cta?: WhatsNewCta | null;
}

/** One published post, in the reader's language (falling back to English). */
export interface WhatsNewPost {
  id: string;
  slug: string;
  kind: WhatsNewPostKind;
  /** ISO week, `2026-W49`. */
  week: string;
  published_at: string;
  /** The language the words below are in. */
  locale: string;
  intro: string;
  signoff: string;
  entries: WhatsNewEntry[];
}

/** `GET /api/whats-new`: newest first, one page. */
export interface WhatsNewPostsPage {
  posts: WhatsNewPost[];
  /** Where the next page starts; `null` once there is none. */
  next_cursor: string | null;
}

/** The query `GET /api/whats-new` takes. */
export interface ListWhatsNewPostsParams {
  cursor?: string;
  limit?: number;
}

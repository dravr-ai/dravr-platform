// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Whose composer the thread on screen has — an athlete's or its coach's — its placeholder, and when it is too unread to say
// ABOUTME: Until it is known the composer shows no placeholder, so a coach's room never flashes the athlete's "Message Dravr…"

import { OUTSIDE_APP_THREAD_READ_ONLY_KEY } from './conversation';
import { GROUP_ROOM_KEYS, PLAN_THREAD_KEYS } from './plan-draft';
import type { Translate } from './text';

/** What a chat screen has read of the thread it shows. */
export interface ComposerVoiceInputs {
  /** The conversation the route names, when the client routes by id; absent for a thread not yet started. */
  routedId?: string;
  /** The id a client routes to for a thread not yet started. */
  newThreadId?: string;
  /** The conversation the screen has opened, once it has resolved the route. */
  openedId: string | null;
  /** The opened thread's group, when it is a group's room. */
  groupId: string | null;
  /** The group's read is still out. */
  groupLoading: boolean;
}

/**
 * Whether the composer's voice is not yet known. A coach's room and plan
 * thread speak to the coach, every other thread in the app's own words, and
 * which one this is depends on the conversation opened and, for a room, on
 * its group's coach. Until both are read the composer would print the
 * athlete's placeholder and then swap it, so it prints none.
 */
export function composerVoicePending({
  routedId,
  newThreadId,
  openedId,
  groupId,
  groupLoading,
}: ComposerVoiceInputs): boolean {
  const routedToThread = routedId !== undefined && routedId !== '' && routedId !== newThreadId;
  if (routedToThread && openedId !== routedId) return true;
  return groupId !== null && groupLoading;
}

/** Whose composer it is, as a chat screen has read it. */
export interface ComposerVoice {
  /** The athlete a coach's plan thread is about; `null` in every other thread. */
  planSubjectName: string | null;
  /** The group's name when the viewer is its human coach in its room; `null` for every other reader. */
  coachRoomName: string | null;
  /**
   * The group's name in its room for any reader — a member and the owner
   * waiting on their coach seat as much as the coach; `null` outside a room.
   * A client that leaves it out keeps the app's own words for them.
   */
  roomName?: string | null;
  /** The composer's voice is not yet known (`composerVoicePending`). */
  pending: boolean;
  /**
   * The thread belongs to an outside app (`isOutsideAppThread`): read-only
   * here, so the composer says where to reply instead of inviting a message.
   */
  outsideApp?: boolean;
}

/**
 * The composer's placeholder: an outside app's thread says it is read here
 * and answered from that app, a coach's plan thread names the athlete the
 * agent is asked about, a group's room names the group that reads what is
 * written there, for its coach and every member alike. `''` while the voice
 * is not yet known, so nothing is printed and then swapped; `null` in an
 * athlete's own thread, which keeps the app's own words.
 */
export function coachComposerPlaceholder(t: Translate, voice: ComposerVoice): string | null {
  if (voice.outsideApp === true) return t(OUTSIDE_APP_THREAD_READ_ONLY_KEY);
  if (voice.planSubjectName !== null) return t(PLAN_THREAD_KEYS.composerPlaceholder, { name: voice.planSubjectName });
  const room = voice.coachRoomName ?? voice.roomName ?? null;
  if (room !== null) return t(GROUP_ROOM_KEYS.composerPlaceholder, { group: room });
  return voice.pending ? '' : null;
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The send path's side of the idle contract, driven through a real registered IdleWatch and fake timers
// ABOUTME: The turn signal aborts after the idle window, and a busy hold defers it

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { IDLE_STOP_AFTER_MS, IdleWatch } from '../src/query-policy';
import {
  holdIdleWhileBusy,
  idleAbort,
  idleSignal,
  registerIdleWatch,
  resetIdleAbort,
  trackAbsence,
} from '../src/idle-signal';

describe('idle signal with a registered watch', () => {
  let watch: IdleWatch;

  beforeEach(() => {
    vi.useFakeTimers();
    resetIdleAbort();
    // Bound exactly as the web app binds it at its root.
    watch = new IdleWatch({ onIdle: idleAbort, onSuspend: () => {}, onActive: resetIdleAbort });
    registerIdleWatch(watch);
  });

  afterEach(() => {
    registerIdleWatch(null);
    watch.stop();
    resetIdleAbort();
    vi.useRealTimers();
  });

  it('aborts the open turn once the idle window passes, and a return starts an unaborted stretch', () => {
    const inFlight = idleSignal();

    vi.advanceTimersByTime(IDLE_STOP_AFTER_MS - 1);
    expect(inFlight.aborted).toBe(false);
    vi.advanceTimersByTime(1);
    expect(inFlight.aborted).toBe(true);
    // Still the same stretch: a turn sent now would be born aborted.
    expect(idleSignal()).toBe(inFlight);

    watch.noteInteraction();
    const fresh = idleSignal();
    expect(fresh).not.toBe(inFlight);
    expect(fresh.aborted).toBe(false);
    expect(inFlight.aborted).toBe(true);
  });

  it('holds a visible client active for a slow turn, and aborts a window after the release', () => {
    const inFlight = idleSignal();
    const release = holdIdleWhileBusy();

    vi.advanceTimersByTime(IDLE_STOP_AFTER_MS * 3);
    expect(inFlight.aborted).toBe(false);

    release();
    vi.advanceTimersByTime(IDLE_STOP_AFTER_MS - 1);
    expect(inFlight.aborted).toBe(false);
    vi.advanceTimersByTime(1);
    expect(inFlight.aborted).toBe(true);
  });

  it('answers trackAbsence with whether the athlete left while the turn ran', () => {
    const asked = trackAbsence();
    expect(asked()).toBe(false);

    watch.suspend();
    watch.resume();
    expect(asked()).toBe(true);
    // A turn sent after the return starts with the athlete present.
    expect(trackAbsence()()).toBe(false);
  });
});

describe('idle signal with no watch registered', () => {
  beforeEach(() => {
    registerIdleWatch(null);
    resetIdleAbort();
  });

  it('holds nothing and reports nobody away', () => {
    const release = holdIdleWhileBusy();
    release();
    expect(trackAbsence()()).toBe(false);
  });

  it('aborts only the stretch it was asked to, and resets to a live signal', () => {
    const first = idleSignal();
    idleAbort();
    expect(first.aborted).toBe(true);
    resetIdleAbort();
    const second = idleSignal();
    expect(second).not.toBe(first);
    expect(second.aborted).toBe(false);
    // Resetting a live stretch keeps it: turns already open are not orphaned.
    resetIdleAbort();
    expect(idleSignal()).toBe(second);
  });
});

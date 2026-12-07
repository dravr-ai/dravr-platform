// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Lets a surface say a reload now would end something the server holds for this page
// ABOUTME: A provider sign-in parked on a phone prompt dies with the page; a waiting build is taken once it is released

const holds = new Set<symbol>();
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of listeners) listener();
}

/**
 * Hold reloads back until the returned release is called. Held while a
 * provider sign-in is running or parked: its browser on the server belongs to
 * this page's attempt, and a reload would leave the athlete answering a phone
 * prompt for a sign-in nobody is waiting on. Held on the failure a sign-in
 * ended on too: a reload would close the window offering another way in.
 */
export function holdReload(): () => void {
  const hold = Symbol('reload-hold');
  holds.add(hold);
  changed();
  return () => {
    if (holds.delete(hold)) changed();
  };
}

/** Whether some surface on the page holds reloads back right now. */
export function reloadHeld(): boolean {
  return holds.size > 0;
}

/** Be told when the page starts or stops holding reloads back. */
export function subscribeReloadHold(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

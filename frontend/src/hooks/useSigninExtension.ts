// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Whether this browser has the Dravr sign-in extension, asked as a sign-in window opens and again when the athlete comes back to the page
// ABOUTME: The athlete who adds it from its store returns to this tab; the extension injects its bridge there, and the next ping finds it (carnet#1617)

import { useCallback, useEffect, useRef, useState } from 'react';
import { detectSigninExtension } from '../utils/signinExtension';

interface SigninExtension {
  /** The extension answered a ping during this opening. */
  installed: boolean;
  /** Ping it now: answers whether it is installed, and records it when it is. */
  recheck: () => Promise<boolean>;
}

/**
 * The sign-in extension's presence for a window open while `open`. Each
 * opening asks afresh, and closing it stops every ping in flight. While
 * `watch` holds (the window offers the extension's store page), the page asks
 * again each time the athlete comes back to it — the window regains focus or
 * the tab becomes visible — since they add it in another tab.
 */
export function useSigninExtension(open: boolean, watch: boolean): SigninExtension {
  const [installed, setInstalled] = useState(false);
  // One controller per opening: closing the window aborts every ping it made.
  const opening = useRef<AbortController | null>(null);

  useEffect(() => {
    if (!open) return undefined;
    const controller = new AbortController();
    opening.current = controller;
    void detectSigninExtension(controller.signal).then((version) => {
      if (!controller.signal.aborted) setInstalled(version !== null);
    });
    return () => {
      controller.abort();
      opening.current = null;
      setInstalled(false);
    };
  }, [open]);

  const recheck = useCallback(async () => {
    const signal = opening.current?.signal;
    if (!signal || signal.aborted) return false;
    const version = await detectSigninExtension(signal);
    if (signal.aborted || version === null) return false;
    setInstalled(true);
    return true;
  }, []);

  useEffect(() => {
    if (!open || !watch) return undefined;
    let asking = false;
    const ask = () => {
      if (asking || document.visibilityState === 'hidden') return;
      asking = true;
      void recheck().finally(() => {
        asking = false;
      });
    };
    window.addEventListener('focus', ask);
    document.addEventListener('visibilitychange', ask);
    return () => {
      window.removeEventListener('focus', ask);
      document.removeEventListener('visibilitychange', ask);
    };
  }, [open, watch, recheck]);

  return { installed, recheck };
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The keys the composer's command and mention palettes answer to
// ABOUTME: Spelled as a DOM KeyboardEvent.key reports them

/**
 * Arrows move the highlight, Enter and Tab take the highlighted row, Escape
 * dismisses the palette for the current draft — one contract for both
 * palettes, so an athlete with a keyboard finds the same behaviour in each.
 */
export const PALETTE_KEYS = {
  down: 'ArrowDown',
  up: 'ArrowUp',
  enter: 'Enter',
  tab: 'Tab',
  escape: 'Escape',
} as const;

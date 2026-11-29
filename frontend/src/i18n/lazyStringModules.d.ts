// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Types the catalogue imports that carry a lazy string group's query, one declaration per group
// ABOUTME: scripts/lazy-string-groups.ts answers them with that group's subtrees of the catalogue

/** The `plan` group's subtrees of a locale catalogue, nested as in the catalogue. */
declare module '*?lazy-strings=plan' {
  const strings: Record<string, unknown>;
  export default strings;
}

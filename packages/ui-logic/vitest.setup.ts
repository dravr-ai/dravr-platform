// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unmounts every hook a ui-logic test rendered once the test ends
// ABOUTME: Testing Library only does it by itself when vitest's globals are on, and they are off here

import { afterEach } from 'vitest';
import { cleanup } from '@testing-library/react';

// A hook left mounted keeps rendering after its file's jsdom is gone, which
// fails the run with "window is not defined" while every test passes.
afterEach(() => {
  cleanup();
});

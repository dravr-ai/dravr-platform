// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The web client's binding of the shared feature-flag hook to its feature flags API
// ABOUTME: Gates surfaces like the MCP tokens and API keys settings tabs, the Billing header and What's new

import { createFeatureFlagsHook } from '@pierre/ui-logic';
import { featureFlagsApi } from '../services/api';

export { FEATURE_KEYS } from '@pierre/api-client';

/**
 * The API is reached when the read runs, like the Home hooks, so importing
 * this touches no client: a surface that only asks whether a flag is on can
 * sit inside any component without its tests stubbing the flags API.
 */
export const useFeatureFlags = createFeatureFlagsHook({
  getMyFeatures: () => featureFlagsApi.getMyFeatures(),
});

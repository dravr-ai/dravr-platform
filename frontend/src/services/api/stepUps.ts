// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The web's step-ups API — the asks outside apps were refused, their consent wording, the passkey approval and the decline
// ABOUTME: Built here, not in createPierreApi or the barrel: only the lazy settings chunk reaches it, so it stays out of the entry

import { createStepUpsApi } from '@pierre/api-client';
import { axios } from './client';

// Reachable only through this module, which only the lazily loaded settings
// screen imports, as `./agentProposals` is.
export const stepUpsApi = createStepUpsApi(axios);

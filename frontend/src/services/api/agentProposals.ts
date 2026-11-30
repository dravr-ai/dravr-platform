// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The web's agent proposals API — what outside apps proposed for the athlete, and their confirm or reject
// ABOUTME: Built here, not in createPierreApi or the barrel: only the lazy settings chunk reaches it, so it stays out of the entry

import { createAgentProposalsApi } from '@pierre/api-client';
import { axios } from './client';

// Reachable only through this module, which only the lazily loaded settings
// screen imports, as `./healthRecords` is.
export const agentProposalsApi = createAgentProposalsApi(axios);

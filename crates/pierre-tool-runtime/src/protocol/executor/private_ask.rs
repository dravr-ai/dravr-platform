// ABOUTME: The dispatch chokepoint's half of answer_privately: the turn's offer an executor is bound to (carnet#2048)
// ABOUTME: Bound by the chat turn on every executor it builds, so they share one call; scoped around each tool body

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use super::UniversalExecutor;
use crate::implementations::answer_privately::PrivateAskOffer;

impl UniversalExecutor {
    /// Bind the turn's offer of `answer_privately` (carnet#2048).
    ///
    /// The same value the turn's listing reads, so a call is taken exactly
    /// where the tool was listed, and cloned onto each executor of the turn
    /// so the turn asks privately once, whichever takes the call. `None`
    /// refuses every call. Never inherited by a nested dispatch.
    #[must_use]
    pub fn with_private_ask(mut self, offer: Option<PrivateAskOffer>) -> Self {
        self.private_ask = offer;
        self
    }
}

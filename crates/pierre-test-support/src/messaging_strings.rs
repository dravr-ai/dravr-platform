// ABOUTME: The one messaging-strings registry a test binary's hand-built contexts and routers share, decoded once
// ABOUTME: Read-only by contract: a test that updates or seeds entries builds its own registry instead
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The messaging-strings registry for a context a test builds by hand.
//!
//! The server builds one registry and every route and context it mounts shares
//! it. A test that has a `ServerContext` uses that context's registry. A test
//! that assembles a context from a bare database (an admin API context, an
//! `OAuth2` route context) has no such registry, so it takes this one.
//!
//! Building a registry decodes the embedded catalogue in every locale and
//! hashes every entry, a synchronous stretch on the test's thread. A test that
//! built a fresh one per router starved its own connection-pool waits past
//! their timeout on a loaded CI runner (carnet#1871). This one is built once
//! per test binary.
//!
//! Every test in the binary shares it, so nothing may write to it:
//! a test that calls `update` or `apply_bundle` builds its own
//! `MessagingStringsRegistry::new()`.

use std::sync::{Arc, LazyLock};

use pierre_contremaitre::MessagingStringsRegistry;

/// The registry, decoded on first use.
static SHARED: LazyLock<Arc<MessagingStringsRegistry>> =
    LazyLock::new(|| Arc::new(MessagingStringsRegistry::new()));

/// The test binary's shared, read-only messaging-strings registry: the
/// embedded catalogue every hand-built context reads its copy from.
#[must_use]
pub fn shared_messaging_strings() -> Arc<MessagingStringsRegistry> {
    Arc::clone(&SHARED)
}

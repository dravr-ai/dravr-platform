// ABOUTME: Background worker deleting expired passkey ceremonies and enrolment links, hourly, on the shared spawn_periodic loop
// ABOUTME: Reads already refuse an expired row; this reclaims them, once across instances per the worker ledger

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Expired passkey rows (carnet#1849)
//!
//! A ceremony lives five minutes and an enrolment link an hour; finishing
//! one, or redeeming the other, already refuses an expired row. This sweep
//! deletes them so neither table keeps what no request can use.

use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use pierre_auth::passkeys::PasskeyService;
use pierre_database::repositories::WorkerRunRepository;
use tokio::task::AbortHandle;
use tracing::info;

use crate::periodic::spawn_periodic;

/// Ledger name of the worker.
const WORKER_NAME: &str = "passkey sweep";

/// One pass an hour.
const PERIOD: Duration = Duration::from_hours(1);

/// Start the hourly sweep of expired passkey ceremonies and links.
///
/// Returns the worker's abort handle; callers discard it, as a restart
/// re-arms the worker from the ledger.
pub fn start_passkey_sweep(
    passkeys: Arc<PasskeyService>,
    ledger: Arc<dyn WorkerRunRepository>,
) -> AbortHandle {
    spawn_periodic(WORKER_NAME, PERIOD, ledger, move || {
        let passkeys = Arc::clone(&passkeys);
        async move {
            let swept = passkeys.sweep_expired(Timestamp::now()).await?;
            if swept.ceremonies > 0 || swept.enrolment_links > 0 {
                info!(
                    worker = WORKER_NAME,
                    ceremonies = swept.ceremonies,
                    enrolment_links = swept.enrolment_links,
                    "deleted expired passkey rows"
                );
            }
            Ok(())
        }
    })
}

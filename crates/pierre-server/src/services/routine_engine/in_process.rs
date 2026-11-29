// ABOUTME: The in-process waker's loop: runs each queued wake at its time, in this process
// ABOUTME: Used wherever turns run in-process (locally): no queue, the process is the waker

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashSet;
use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use tokio::sync::mpsc;
use tokio::time;
use tracing::{debug, error, warn};

use super::RoutineEngine;
use crate::services::routine_waker::Wake;

/// Run every wake the in-process waker hands over, each at its time, in
/// this process. Used wherever turns run in-process (locally): no queue, the
/// process is the waker.
pub fn run_in_process_wakes(engine: Arc<RoutineEngine>, mut wakes: mpsc::UnboundedReceiver<Wake>) {
    tokio::spawn(async move {
        let mut pending: HashSet<String> = HashSet::new();
        let (done_tx, mut done_rx) = mpsc::unbounded_channel::<String>();
        loop {
            tokio::select! {
                Some(task) = done_rx.recv() => {
                    pending.remove(&task);
                }
                wake = wakes.recv() => {
                    let Some(wake) = wake else { break };
                    let task = wake.task_id();
                    if !pending.insert(task.clone()) {
                        continue;
                    }
                    let engine = Arc::clone(&engine);
                    let done = done_tx.clone();
                    tokio::spawn(async move {
                        // Joined, so a panicking firing is logged and its task
                        // leaves `pending`: the same wake can be queued again.
                        let fired = tokio::spawn(async move {
                            if let Some(at) = wake.fire_at() {
                                let wait = (at - Timestamp::now()).to_std().unwrap_or_default();
                                time::sleep(wait).await;
                            }
                            engine.handle(wake, Timestamp::now()).await
                        });
                        match fired.await {
                            Ok(Ok(_)) => {}
                            Ok(Err(e)) => {
                                warn!(error = %e, task = %task, "Routines: an in-process wake failed");
                            }
                            Err(e) => {
                                error!(error = %e, task = %task, "Routines: an in-process wake panicked");
                            }
                        }
                        if done.send(task).is_err() {
                            debug!("Routines: the in-process loop stopped before a wake finished");
                        }
                    });
                }
            }
        }
    });
}

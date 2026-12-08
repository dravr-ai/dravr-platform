// ABOUTME: Where this process runs: on_cloud_run() reads the variables Cloud Run sets on a service revision or a job execution
// ABOUTME: One predicate the log format and the checkpoint signer's local-key refusal both read, so the two never disagree
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Where this process runs
//!
//! Cloud Run sets `K_SERVICE` on every service revision and `CLOUD_RUN_JOB`
//! on every job execution. Either one marks a managed deployment: the log
//! format defaults to Google Cloud's there, and the `record_log` checkpoint
//! signer refuses a local key there.

use std::env;

/// The variable Cloud Run sets on every service revision.
const CLOUD_RUN_SERVICE_ENV: &str = "K_SERVICE";

/// The variable Cloud Run sets on every job execution.
const CLOUD_RUN_JOB_ENV: &str = "CLOUD_RUN_JOB";

/// Whether this process runs on Cloud Run, as a service revision or as a
/// job execution.
#[must_use]
pub fn on_cloud_run() -> bool {
    marks_cloud_run(
        env::var_os(CLOUD_RUN_SERVICE_ENV).is_some(),
        env::var_os(CLOUD_RUN_JOB_ENV).is_some(),
    )
}

/// Whether a process whose environment sets the service variable
/// (`service_set`) and the job variable (`job_set`) runs on Cloud Run.
const fn marks_cloud_run(service_set: bool, job_set: bool) -> bool {
    service_set || job_set
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_or_a_job_is_cloud_run_and_neither_is_not() {
        assert!(
            marks_cloud_run(true, false),
            "bug: a Cloud Run service revision is not read as Cloud Run"
        );
        assert!(
            marks_cloud_run(false, true),
            "bug: a Cloud Run job execution is not read as Cloud Run"
        );
        assert!(
            !marks_cloud_run(false, false),
            "bug: a process with neither variable is read as Cloud Run"
        );
    }
}

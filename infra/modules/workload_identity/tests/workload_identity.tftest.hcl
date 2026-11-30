# ABOUTME: Offline tests for the GitHub Workload Identity condition and bindings of an environment
# ABOUTME: Uses mock_provider, so no GCP credentials; the apply run is mocked
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai

# Realistic names, so the provider's own format checks accept the mocked
# references during the apply run below.
mock_provider "google" {
  mock_resource "google_iam_workload_identity_pool" {
    defaults = {
      name = "projects/123456789012/locations/global/workloadIdentityPools/github-pool"
    }
  }
}

variables {
  project_id                            = "test-project"
  github_org                            = "dravr-ai"
  github_repo                           = "dravr-platform"
  deployer_service_account_name         = "projects/test-project/serviceAccounts/deployer@test-project.iam.gserviceaccount.com"
  terraform_runner_service_account_name = "projects/test-project/serviceAccounts/terraform-runner@test-project.iam.gserviceaccount.com"
}

# The defaults (the prod root's case): the platform alone, no ops binding.
run "platform_only_by_default" {
  command = plan

  assert {
    condition     = google_iam_workload_identity_pool_provider.github.attribute_condition == "assertion.repository_owner == 'dravr-ai' && (assertion.repository == 'dravr-ai/dravr-platform')"
    error_message = "with no extra repository the condition must admit dravr-ai/dravr-platform alone"
  }

  assert {
    condition     = length(google_service_account_iam_member.deployer_wif_ops) + length(google_service_account_iam_member.terraform_runner_wif_ops) == 0
    error_message = "with no ops repository no ops binding may exist"
  }
}

# The dev root's case: dravr-chantier is admitted, gets the deployer
# repository-wide and the runner from its main only; the platform's bindings
# stay as they were.
run "an_ops_repository_is_admitted_and_bound" {
  command = apply

  variables {
    ops_repositories = ["dravr-chantier"]
  }

  assert {
    condition     = google_iam_workload_identity_pool_provider.github.attribute_condition == "assertion.repository_owner == 'dravr-ai' && (assertion.repository == 'dravr-ai/dravr-platform' || assertion.repository == 'dravr-ai/dravr-chantier')"
    error_message = "the condition must admit dravr-platform and dravr-chantier under dravr-ai"
  }

  assert {
    condition     = endswith(google_service_account_iam_member.deployer_wif_ops["dravr-chantier"].member, "/attribute.repository/dravr-ai/dravr-chantier")
    error_message = "the chantier deployer binding must name the repository"
  }

  assert {
    condition     = endswith(google_service_account_iam_member.terraform_runner_wif_ops["dravr-chantier"].member, "/attribute.repository_ref/dravr-ai/dravr-chantier/refs/heads/main")
    error_message = "the chantier runner binding must name its main only"
  }

  assert {
    condition     = endswith(google_service_account_iam_member.terraform_runner_workload_identity_binding.member, "/attribute.repository_ref/dravr-ai/dravr-platform/refs/heads/main")
    error_message = "the platform runner binding must stay on platform main"
  }

  assert {
    condition     = endswith(google_service_account_iam_member.workload_identity_binding.member, "/attribute.repository/dravr-ai/dravr-platform")
    error_message = "the platform deployer binding must stay repository-wide on the platform"
  }
}

# A repository both admitted-only and ops is listed once in the condition.
run "a_repository_in_both_lists_is_admitted_once" {
  command = plan

  variables {
    additional_repositories = ["dravr-chantier"]
    ops_repositories        = ["dravr-chantier"]
  }

  assert {
    condition     = google_iam_workload_identity_pool_provider.github.attribute_condition == "assertion.repository_owner == 'dravr-ai' && (assertion.repository == 'dravr-ai/dravr-platform' || assertion.repository == 'dravr-ai/dravr-chantier')"
    error_message = "a repository in both lists must appear once in the condition"
  }
}

run "an_org_qualified_name_is_refused" {
  command = plan

  variables {
    ops_repositories = ["dravr-ai/dravr-chantier"]
  }

  expect_failures = [var.ops_repositories]
}

run "github_repo_as_an_ops_repository_is_refused" {
  command = plan

  variables {
    ops_repositories = ["dravr-platform"]
  }

  expect_failures = [var.ops_repositories]
}

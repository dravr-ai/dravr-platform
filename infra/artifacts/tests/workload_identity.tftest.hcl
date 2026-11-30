# ABOUTME: Offline plan-mode tests for the GitHub Workload Identity provider and bindings
# ABOUTME: Uses mock_provider so it runs with no GCP credentials (pre-push + local)

# Realistic names, so the provider's own format checks accept the mocked
# references during the apply run below.
mock_provider "google" {
  mock_resource "google_service_account" {
    defaults = {
      name = "projects/dravr-artifacts/serviceAccounts/terraform-runner@dravr-artifacts.iam.gserviceaccount.com"
    }
  }

  mock_resource "google_iam_workload_identity_pool" {
    defaults = {
      name = "projects/553738197842/locations/global/workloadIdentityPools/github-pool"
    }
  }
}

variables {
  project_id = "dravr-artifacts"
}

# With no ops repository, the condition admits only the platform, now with the
# owner clause, and no ops binding exists.
run "platform_only_without_ops_repositories" {
  command = plan

  variables {
    ops_repositories = []
  }

  assert {
    condition     = google_iam_workload_identity_pool_provider.github.attribute_condition == "assertion.repository_owner == 'dravr-ai' && (assertion.repository == 'dravr-ai/dravr-platform')"
    error_message = "without ops repositories the condition must admit dravr-ai/dravr-platform alone"
  }

  assert {
    condition     = length(google_service_account_iam_member.terraform_runner_wif_ops) + length(google_service_account_iam_member.terraform_planner_wif_ops) + length(google_service_account_iam_member.image_publisher_wif_ops) == 0
    error_message = "without ops repositories no ops binding may exist"
  }
}

# terraform.tfvars admits dravr-chantier and binds it: the runner from its main
# only, the planner and publisher repository-wide. The members embed the pool's
# name, known only after apply; the mock provider applies offline.
run "chantier_is_admitted_and_bound" {
  command = apply

  assert {
    condition     = google_iam_workload_identity_pool_provider.github.attribute_condition == "assertion.repository_owner == 'dravr-ai' && (assertion.repository == 'dravr-ai/dravr-platform' || assertion.repository == 'dravr-ai/dravr-chantier')"
    error_message = "the condition must admit dravr-platform and dravr-chantier under dravr-ai"
  }

  assert {
    condition     = endswith(google_service_account_iam_member.terraform_runner_wif_ops["dravr-chantier"].member, "/attribute.repository_ref/dravr-ai/dravr-chantier/refs/heads/main")
    error_message = "the chantier runner binding must name its main only"
  }

  assert {
    condition     = endswith(google_service_account_iam_member.terraform_planner_wif_ops["dravr-chantier"].member, "/attribute.repository/dravr-ai/dravr-chantier")
    error_message = "the chantier planner binding must name the repository"
  }

  assert {
    condition     = endswith(google_service_account_iam_member.image_publisher_wif_ops["dravr-chantier"].member, "/attribute.repository/dravr-ai/dravr-chantier")
    error_message = "the chantier publisher binding must name the repository"
  }

  assert {
    condition     = endswith(google_service_account_iam_member.terraform_runner_wif_repository_main.member, "/attribute.repository_ref/dravr-ai/dravr-platform/refs/heads/main")
    error_message = "the platform runner binding must stay on platform main"
  }
}

run "an_org_qualified_name_is_refused" {
  command = plan

  variables {
    ops_repositories = ["dravr-ai/dravr-chantier"]
  }

  expect_failures = [var.ops_repositories]
}

run "the_platform_repository_is_refused_as_an_ops_repository" {
  command = plan

  variables {
    ops_repositories = ["dravr-platform"]
  }

  expect_failures = [var.ops_repositories]
}

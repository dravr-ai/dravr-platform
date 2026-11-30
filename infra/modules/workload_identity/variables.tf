# ABOUTME: Variables for the workload_identity module
# ABOUTME: Configures GitHub organization, repo, and service account binding

variable "project_id" {
  description = "GCP project ID"
  type        = string
}

variable "github_org" {
  description = "GitHub organization or username"
  type        = string
}

variable "github_repo" {
  description = "GitHub repository name"
  type        = string
}

variable "additional_repositories" {
  description = "Extra GitHub repository names under github_org whose Actions this pool's provider admits. Admission grants no service account: a repository here also needs its own IAM binding to impersonate one."
  type        = list(string)
  default     = []
}

# A repository listed here is admitted by the provider's attribute_condition
# AND bound to the deployer (repository-wide, as github_repo is) and to the
# terraform runner (its main only): it runs this project's terraform and its
# deploys. additional_repositories, above, admits without binding.
variable "ops_repositories" {
  description = "Repositories under github_org that run this project's terraform and deploys, beside github_repo"
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for r in var.ops_repositories : can(regex("^[A-Za-z0-9_.-]+$", r))])
    error_message = "ops_repositories holds bare repository names (no org, no slash)."
  }

  validation {
    condition     = !contains(var.ops_repositories, var.github_repo)
    error_message = "github_repo already has its deployer and runner bindings; listing it again would put one member under two resources."
  }
}

variable "deployer_service_account_name" {
  description = "Full resource name of the deployer service account"
  type        = string
}

variable "terraform_runner_service_account_name" {
  description = "Full resource name of the terraform runner service account (bound to the WIF pool for plan/apply)"
  type        = string
}

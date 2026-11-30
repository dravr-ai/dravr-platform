# ABOUTME: Variables for the centralized dravr-artifacts Terraform configuration
# ABOUTME: Controls registry naming, GitHub integration, and cross-environment reader access

variable "project_id" {
  description = "GCP project ID for the centralized dravr-artifacts project"
  type        = string

  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{4,28}[a-z0-9]$", var.project_id))
    error_message = "Project ID must be 6-30 lowercase letters, digits, or hyphens."
  }
}

variable "region" {
  description = "GCP region for the Artifact Registry"
  type        = string
  default     = "northamerica-northeast1"
}

variable "registry_name" {
  description = "Name of the Artifact Registry Docker repository"
  type        = string
  default     = "dravr-images"
}

variable "github_org" {
  description = "GitHub organization that owns the repository"
  type        = string
  default     = "dravr-ai"
}

variable "github_repo" {
  description = "GitHub repository name"
  type        = string
  default     = "dravr-platform"
}

# A repository listed here is admitted by the provider's attribute_condition
# AND bound to the terraform runner (its main only), the terraform planner and
# the image publisher: it runs this project's terraform and its deploys. One
# list for both, so a repository is never admitted without a purpose or bound
# without being admitted (carnet#1908).
variable "ops_repositories" {
  description = "Repositories under github_org that run this project's terraform and deploys, beside github_repo"
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for r in var.ops_repositories : can(regex("^[A-Za-z0-9_.-]+$", r))])
    error_message = "ops_repositories holds bare repository names (no org, no slash)."
  }

  # github_repo already has its own bindings; listing it again would put the
  # same member under two resources, and removing either one later would revoke
  # the grant the other still declares.
  validation {
    condition     = !contains(var.ops_repositories, var.github_repo)
    error_message = "ops_repositories must not list github_repo, which is bound on its own."
  }
}

variable "env_app_sa_emails" {
  description = "Emails of Cloud Run app service accounts across all environments that need read access to the registry"
  type        = list(string)
  default     = []
}

variable "labels" {
  description = "Common labels to apply to all resources"
  type        = map(string)
  default = {
    app        = "dravr"
    managed_by = "terraform"
  }
}

# -----------------------------------------------------------------------------
# Image retention / cleanup policy
# -----------------------------------------------------------------------------

variable "cleanup_policy_dry_run" {
  description = "When true, cleanup policies are evaluated and logged but no images are deleted. Set false to enforce."
  type        = bool
  default     = true
}

variable "recent_versions_keep_count" {
  description = "Number of most-recent versions to protect from deletion per package. Versions, not builds: each image push writes three (index, linux/amd64 manifest, attestation)."
  type        = number
  default     = 20

  validation {
    condition     = var.recent_versions_keep_count >= 1
    error_message = "recent_versions_keep_count must be at least 1."
  }
}

# Hours, not days. The live repository runs windows finer than a day (6h/1h), and
# a day-granular variable cannot express them — `days * 86400` only ever emits
# multiples of 86400. That mismatch is why the running policy was set outside
# Terraform and drifted out of this configuration entirely.
variable "stale_tag_retention_hours" {
  description = "Age in hours after which tagged images are deleted, unless protected by a keep policy (recent window or referenced tags)."
  type        = number
  default     = 720 # 30d — permissive default; terraform.tfvars tightens it

  validation {
    condition     = var.stale_tag_retention_hours >= 1
    error_message = "stale_tag_retention_hours must be at least 1."
  }
}

variable "untagged_retention_hours" {
  description = "Age in hours after which untagged (orphaned) images are deleted."
  type        = number
  default     = 72 # 3d — permissive default; terraform.tfvars tightens it

  validation {
    condition     = var.untagged_retention_hours >= 1
    error_message = "untagged_retention_hours must be at least 1."
  }
}

variable "release_tag_prefixes" {
  description = "Tag prefixes for images kept indefinitely (deploy / rollback anchors: semver releases, plus the moving deployed-<env> and deployed-<env>-previous tags each dev deploy applies to the digest it ships and to the one it replaces, plus latest and buildcache which the delete rules would otherwise reap)."
  type        = list(string)
  # `latest` and `buildcache` are here because the live repository has them and
  # dropping them is not free: the server buildcache holds the runtime layers
  # (apt, node, the Copilot and Claude CLIs), so reaping its manifest rebuilds
  # them on the next CI run — minutes of apt and npm, the large layers pushed
  # anew, and a Trivy layer-cache miss that re-downloads them as egress.
  default = ["v", "deployed-", "latest", "buildcache"]
}

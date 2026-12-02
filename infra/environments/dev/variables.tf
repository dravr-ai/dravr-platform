# ABOUTME: Defines all configurable variables for Dravr MCP Server infrastructure
# ABOUTME: Includes project settings, database config, and GitHub integration

# -----------------------------------------------------------------------------
# Project Configuration
# -----------------------------------------------------------------------------

variable "project_id" {
  description = "GCP project ID where resources will be created"
  type        = string

  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{4,28}[a-z0-9]$", var.project_id))
    error_message = "Project ID must be 6-30 lowercase letters, digits, or hyphens."
  }
}

variable "region" {
  description = "GCP region for resource deployment"
  type        = string
  default     = "northamerica-northeast1"
}

variable "environment" {
  description = "Environment name (e.g., production, development)"
  type        = string
  default     = "development"

  validation {
    condition     = contains(["development", "production"], var.environment)
    error_message = "Environment must be development or production."
  }
}

# -----------------------------------------------------------------------------
# Service Configuration
# -----------------------------------------------------------------------------

variable "service_name" {
  description = "Name of the Cloud Run service"
  type        = string
  default     = "dravr-mcp-server"
}

# -----------------------------------------------------------------------------
# Database Configuration
# -----------------------------------------------------------------------------

variable "enable_database" {
  description = "Enable Cloud SQL PostgreSQL database (provisions instance and private networking)"
  type        = bool
  default     = false
}

variable "database_tier" {
  description = "Cloud SQL machine tier (e.g., db-f1-micro, db-custom-1-3840)"
  type        = string
  default     = "db-f1-micro"
}

variable "database_version" {
  description = "PostgreSQL version for Cloud SQL"
  type        = string
  default     = "POSTGRES_15"
}

variable "database_name" {
  description = "Name of the PostgreSQL database"
  type        = string
  default     = "dravr"
}

variable "database_user" {
  description = "Name of the PostgreSQL user"
  type        = string
  default     = "dravr"
}

variable "database_deletion_protection" {
  description = "Enable deletion protection for the database instance"
  type        = bool
  default     = true
}

variable "database_backup_enabled" {
  description = "Enable automated backups for the database"
  type        = bool
  default     = true
}

variable "database_backup_start_time" {
  description = "Start time for database backups (HH:MM format, UTC)"
  type        = string
  default     = "03:00"
}

variable "database_enable_public_ip" {
  description = "Enable public IP on Cloud SQL for local debugging via Auth Proxy (dev only)"
  type        = bool
  default     = false
}

variable "database_authorized_networks" {
  description = "Authorized networks for Cloud SQL public IP access (CIDR ranges)"
  type = list(object({
    name  = string
    value = string
  }))
  default = []
}

# -----------------------------------------------------------------------------
# Cache Configuration
# -----------------------------------------------------------------------------

variable "enable_cache" {
  description = "Enable Memorystore Redis cache (minimum 1GB BASIC tier ~$35/month)"
  type        = bool
  default     = false
}

variable "enable_bigquery_usage" {
  description = "Provision the BigQuery usage-analytics dataset + federated Cloud SQL rollup for pricing analysis (requires enable_database). Read by Looker Studio; never queries the live backend."
  type        = bool
  default     = false
}

variable "bigquery_usage_dataset_id" {
  description = "BigQuery dataset ID for usage/pricing rollups."
  type        = string
  default     = "dravr_usage"
}

variable "redis_tier" {
  description = "Redis tier: BASIC (no replication) or STANDARD_HA (with replica)"
  type        = string
  default     = "BASIC"
}

variable "redis_memory_size_gb" {
  description = "Redis memory size in GB (minimum 1)"
  type        = number
  default     = 1
}

variable "redis_version" {
  description = "Redis version for Memorystore (e.g., REDIS_7_0, REDIS_7_2)"
  type        = string
  default     = "REDIS_7_0"

  validation {
    condition     = can(regex("^REDIS_[0-9]+_[0-9]+$", var.redis_version))
    error_message = "Redis version must match REDIS_X_Y (e.g., REDIS_7_0)."
  }
}

# -----------------------------------------------------------------------------
# Networking Configuration
# -----------------------------------------------------------------------------

variable "vpc_name" {
  description = "Name of the VPC network"
  type        = string
  default     = "dravr-vpc"
}

variable "subnet_cidr" {
  description = "CIDR range for the VPC subnet"
  type        = string
  default     = "10.0.0.0/24"
}

variable "vpc_connector_cidr" {
  description = "CIDR range for the serverless VPC connector"
  type        = string
  default     = "10.8.0.0/28"
}

# -----------------------------------------------------------------------------
# GitHub Integration
# -----------------------------------------------------------------------------

variable "github_org" {
  description = "GitHub organization or username"
  type        = string
  default     = "dravr-ai"
}

variable "github_repo" {
  description = "GitHub repository name"
  type        = string
  default     = "dravr-platform"
}

# -----------------------------------------------------------------------------
# Artifact Registry (centralized in dravr-artifacts project)
# -----------------------------------------------------------------------------

variable "artifacts_project_id" {
  description = "GCP project ID of the centralized dravr-artifacts project (used for cross-project image pull IAM)"
  type        = string

  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{4,28}[a-z0-9]$", var.artifacts_project_id))
    error_message = "Artifacts project ID must be 6-30 lowercase letters, digits, or hyphens."
  }
}

# -----------------------------------------------------------------------------
# Backend Cloud Run Configuration
# -----------------------------------------------------------------------------

variable "backend_image" {
  description = "Container image for the backend API (e.g., region-docker.pkg.dev/project/repo/server:latest)"
  type        = string
}

variable "backend_base_url" {
  description = "Deprecated — use frontend_base_url instead (backend is behind nginx proxy)"
  type        = string
  default     = ""
}

variable "frontend_base_url" {
  description = "Public URL of the frontend (nginx proxies API traffic to backend; used for OAuth callbacks)"
  type        = string
  default     = ""
}

variable "mcp_resource_url" {
  description = "URL MCP clients are given for /mcp, the origin plus the endpoint path (e.g. https://mcp.dravr.ai/mcp; the bare origin stays an accepted alias), set as MCP_RESOURCE_URL: the RFC 9728 resource the protected-resource metadata publishes to a client that dialed it and to one no host names. frontend_base_url keeps serving /mcp as an alias, so its existing clients keep working. Empty = frontend_base_url only."
  type        = string
  default     = ""
}

variable "frontend_previous_origins" {
  description = "Origins the frontend was served from before the current frontend_base_url, still accepted for the dual-origin window: joined into MCP_ALLOWED_ORIGINS and set as ALLOWED_MOBILE_REDIRECT_ORIGINS, which also lets the web app sign in from them (first-party /auth/callback, carnet#1145); first-party-sign-in-smoke.sh probes sign-in on each after every deploy and apply. Empty it once every client and provider callback is on frontend_base_url, except for a run.app URL Cloud Run still serves the frontend on: the web app signs in from it while it serves, and plan refuses to drop it (terraform_data.frontend_origins_accepted in main.tf)."
  type        = list(string)
  default     = []
}

variable "backend_cpu" {
  description = "CPU allocation for backend instances. The pod runs no Chrome since carnet#978 (provider reads run on the dedicated session-read service); it holds the chat turns and, when the LLM chain falls through to Copilot, the Copilot runtime (ADR-019). See terraform.tfvars for why the value stands."
  type        = string
  default     = "2"
}

variable "backend_memory" {
  description = "Memory allocation for backend instances: Pierre's working set, the Copilot runtime when the LLM chain falls through to it, and at most two concurrent .fit decodes (~260Mi each at their field cap). No Chrome runs in this pod since carnet#978."
  type        = string
  default     = "2Gi"
}

variable "backend_min_instances" {
  description = "Minimum backend instances (0 for scale-to-zero)"
  type        = number
  default     = 0
}

variable "backend_max_instances" {
  description = "Maximum backend instances. Bounded by the database connection budget (max_instances × POSTGRES_MAX_CONNECTIONS); see terraform.tfvars, which sets it."
  type        = number
  default     = 15
}

variable "backend_max_instance_request_concurrency" {
  description = "Maximum concurrent requests per backend container. terraform.tfvars sets Cloud Run's default 80: chat turns are serialized by the ACP mutex, not by this, and read admission lives on the session-read service."
  type        = number
  default     = 4
}

variable "backend_sciotte_login_timeout_secs" {
  description = "Overall session-read credential-login budget in seconds. Used as DRAVR_SCIOTTE_LOGIN_TIMEOUT env var (crate default is 120). Sized for the slowest interactive path: number-match 2FA where the user must tap a number on their phone."
  type        = number
  default     = 240
}

variable "backend_sciotte_password_step_timeout_secs" {
  description = "Seconds the session-read service waits for the login result after submitting the password. Used as DRAVR_SCIOTTE_PASSWORD_STEP_TIMEOUT env var (crate default is 30 — too short for a number-match 2FA challenge that surfaces during this poll)."
  type        = number
  default     = 240
}

variable "backend_sciotte_phone_tap_timeout_secs" {
  description = "Seconds the session-read service waits for a phone tap / number-match approval during 2FA. Used as DRAVR_SCIOTTE_PHONE_TAP_TIMEOUT env var (crate default is 60 — too short for a real human tapping a phone)."
  type        = number
  default     = 240
}

variable "sciotte_max_concurrent_reads" {
  description = "Concurrent HTTP reads the session-read service runs at once. Used as DRAVR_SCIOTTE_MAX_CONCURRENT_READS env var, which the service requires from 1.0.0 (no crate default). Each read is a plain HTTP request over the session's cookie jar, measured at ~16 MB, against 2.8 GB for a headless Chrome; DRAVR_SCIOTTE_MAX_CONCURRENT still bounds the Chrome logins."
  type        = number
  default     = 16
}

variable "enable_sciotte_service" {
  description = "Deploy the dedicated session-read Cloud Run service (ADR-021). Deploying it does NOT route traffic — backend_sciotte_remote flips the API's client toggle separately."
  type        = bool
  default     = false
}

variable "sciotte_image" {
  description = "Container image for the dedicated session-read service (built from the session-read satellite's Dockerfile with the vision feature)"
  type        = string
  default     = "northamerica-northeast1-docker.pkg.dev/dravr-artifacts/dravr-images/sciotte:latest"
}

variable "enable_photograveur_service" {
  description = "Deploy the photograveur chart-press Cloud Run service. Deploying it does NOT route traffic — backend_photograveur_url flips the API's client separately."
  type        = bool
  default     = false
}

variable "photograveur_image" {
  description = "Container image for the photograveur chart-press service (built from dravr-photograveur's Dockerfile)"
  type        = string
  default     = "northamerica-northeast1-docker.pkg.dev/dravr-artifacts/dravr-images/photograveur:latest"
}

variable "backend_photograveur" {
  description = "Point the API at the photograveur service (sets PHOTOGRAVEUR_URL). Off = the capability is simply absent: charts still render in the app, messaging replies carry the prose without images. Requires enable_photograveur_service."
  type        = bool
  default     = false

  validation {
    condition     = !var.backend_photograveur || var.enable_photograveur_service
    error_message = "backend_photograveur requires enable_photograveur_service = true (the URL references the photograveur module)."
  }
}

variable "backend_sciotte_remote" {
  description = "Point the API's session-read client at the dedicated session-read service (sets DRAVR_SCIOTTE_REMOTE_URL to the service URL). Off = the session-read providers are disabled: the API pod has no in-process session reader. Requires enable_sciotte_service."
  type        = bool
  default     = false

  validation {
    condition     = !var.backend_sciotte_remote || var.enable_sciotte_service
    error_message = "backend_sciotte_remote requires enable_sciotte_service = true (the URL references the session-read module)."
  }
}

variable "enable_sciotte_login_service" {
  description = "Deploy the session-read sign-in Cloud Run service (sciotte_login.tf, carnet#1504): same image as the read service, min 0, max 1. Deploying it does NOT route sign-ins — backend_sciotte_login_split does. Requires enable_sciotte_service."
  type        = bool
  default     = false

  validation {
    condition     = !var.enable_sciotte_login_service || var.enable_sciotte_service
    error_message = "enable_sciotte_login_service requires enable_sciotte_service = true (it shares the read service's container settings and scripts bucket)."
  }
}

variable "backend_sciotte_login_split" {
  description = "Send session-read sign-ins to the sign-in service (sets the API's DRAVR_SCIOTTE_LOGIN_URL and the login canary's service URL). Off = sign-ins run on the read service. Requires enable_sciotte_login_service and backend_sciotte_remote."
  type        = bool
  default     = false

  validation {
    condition     = !var.backend_sciotte_login_split || (var.enable_sciotte_login_service && var.backend_sciotte_remote)
    error_message = "backend_sciotte_login_split requires enable_sciotte_login_service = true and backend_sciotte_remote = true."
  }
}

variable "sciotte_read_services" {
  description = "How many session-read services run (module.sciotte), each one instance; the platform sends every call naming a session to the service its id picks (carnet#1504). Every one scales to zero. Change it at a quiet hour: about one session in N+1 moves to the new service, and while two API revisions disagree a session can be read on two instances at once."
  type        = number
  default     = 1

  validation {
    condition     = var.sciotte_read_services >= 1
    error_message = "sciotte_read_services must be at least 1: the first read service always runs."
  }

  validation {
    condition     = var.sciotte_read_services == 1 || var.backend_sciotte_login_split
    error_message = "sciotte_read_services above 1 requires backend_sciotte_login_split = true, so sign-ins have a service of their own before reads spread over several."
  }
}

# -----------------------------------------------------------------------------
# Frontend Cloud Run Configuration
# -----------------------------------------------------------------------------

variable "enable_frontend" {
  description = "Enable the admin frontend Cloud Run service"
  type        = bool
  default     = false
}

variable "frontend_image" {
  description = "Container image for the admin frontend (required when enable_frontend is true)"
  type        = string
  default     = null
}

variable "frontend_min_instances" {
  description = "Minimum frontend instances (0 for scale-to-zero)"
  type        = number
  default     = 0
}

variable "frontend_max_instances" {
  description = "Maximum frontend instances"
  type        = number
  default     = 5
}

variable "public_domains" {
  description = "First-party hostnames served by a global external load balancer in front of the frontend Cloud Run service (e.g. app.dravr.ai, mcp.dravr.ai). Each serves the app, so each is a first-party sign-in origin: every one besides frontend_base_url's host goes into ALLOWED_MOBILE_REDIRECT_ORIGINS and is probed by first-party-sign-in-smoke.sh (carnet#1152). Empty = no load balancer, the run.app hostname only. Requires enable_frontend."
  type        = list(string)
  default     = []

  validation {
    condition     = length(var.public_domains) == 0 || var.enable_frontend
    error_message = "public_domains requires enable_frontend = true (the load balancer fronts the frontend Cloud Run service)."
  }
}

variable "armor_enabled" {
  description = "Attach the Cloud Armor security policy to the load balancer's backend service. Requires public_domains. The frontend's run.app URLs do not cross the load balancer, so it does not cover them."
  type        = bool
  default     = false

  validation {
    condition     = !var.armor_enabled || length(var.public_domains) > 0
    error_message = "armor_enabled requires public_domains: the policy attaches to the load balancer they create."
  }
}

variable "marketplace_egress_cidrs" {
  description = "Published egress ranges of marketplace hosts, allowed past Cloud Armor's per-address limits. Set in the private var-file; an empty list allows none."
  type        = list(string)
}

variable "armor_waf_preview" {
  description = "Keep Cloud Armor's SQL injection and XSS rules in preview. See public_mcp_monitoring.tf for how to promote them."
  type        = bool
  default     = true
}

variable "armor_rate_rules_preview" {
  description = "Keep Cloud Armor's throttles and ban in preview. See public_mcp_monitoring.tf for how to promote them."
  type        = bool
  default     = true
}

# -----------------------------------------------------------------------------
# Labels
# -----------------------------------------------------------------------------

variable "labels" {
  description = "Common labels to apply to all resources"
  type        = map(string)
  default = {
    app        = "dravr"
    managed_by = "terraform"
  }
}

# -----------------------------------------------------------------------------
# Firebase Identity Platform
# -----------------------------------------------------------------------------

variable "firebase_project_id" {
  description = "Firebase project ID (linked GCP project with Firebase enabled). Set in the private var-file."
  type        = string
}

# -----------------------------------------------------------------------------
# Slack Ops Notifications
# -----------------------------------------------------------------------------

# The one channel that must stay a "#name": monitoring.tf feeds this same
# variable to a google_monitoring_notification_channel, whose `channel_name`
# label GCP requires to be a literal Slack channel name. A channel ID here
# would be emitted behind a "#" and break Cloud Run job-failure alerting. It is
# therefore rename-fragile by construction: rename the channel and the value
# in the private var-file must be updated in the same change.
variable "slack_error_channel" {
  description = "Slack channel NAME for ERROR-level log alerts — must stay a #name for GCP Monitoring (empty to disable). Set in the private var-file."
  type        = string
}

variable "notify_batch_window_secs" {
  description = "Seconds to batch error notifications before sending a digest. Set in the private var-file."
  type        = number
}

variable "notify_max_messages_per_min" {
  description = "Maximum error notification messages per minute across all channels. Set in the private var-file."
  type        = number
}

variable "notify_dedup_window_secs" {
  description = "Seconds to suppress duplicate error notifications for the same error. Set in the private var-file."
  type        = number
}

variable "notify_email_from" {
  description = "Sender address for error alert emails via Resend, as 'Display Name <address>'. Set in the private var-file."
  type        = string
}

variable "notify_email_to" {
  description = "Comma-separated recipient email addresses for error alerts. Set in the private var-file."
  type        = string
}

variable "resend_from_email" {
  description = "Sender address of the transactional email the API sends through Resend (RESEND_FROM_EMAIL). Set in the private var-file."
  type        = string
}

variable "admin_email" {
  description = "Login address of the bootstrap admin account: the seed job creates it and the API resolves the messaging tenant from it at startup (ADMIN_EMAIL). Set in the private var-file."
  type        = string
}

# -----------------------------------------------------------------------------
# LLM provider chain
# -----------------------------------------------------------------------------

variable "llm_chain" {
  description = "The API's ordered LLM provider chain (PIERRE_LLM_CHAIN): comma-separated `provider=model` entries, the first serving every turn and each next one taking over when the one before it faults. Set in the private var-file."
  type        = string

  validation {
    condition = alltrue([
      for entry in split(",", var.llm_chain) :
      can(regex("^[a-z_]+(#[0-9]+)?=[^=,[:space:]]+$", entry))
    ])
    error_message = "Every llm_chain entry must be provider=model (or provider#N=model), comma-separated with no spaces: every deployed tier names its model."
  }

  # The server skips an entry whose provider it does not know with a boot
  # warning only, so a misspelled name would drop that tier in silence. The
  # names are the ones the server prints for its providers; the llm_test
  # suite reads this list and holds it to the server's own parser.
  validation {
    condition = alltrue([
      for entry in split(",", var.llm_chain) :
      contains([
        "groq",
        "gemini",
        "local",
        "openrouter",
        "cohere",
        "anthropic",
        "claude_code",
        "cursor_agent",
        "opencode",
        "copilot",
        "copilot_headless",
        "copilot_sdk",
        "warp_cli",
        "gemini_cli",
        "codex_cli",
        "goose_cli",
        "cline_cli",
        "continue_cli",
        "kiro_cli",
        "kilo_cli",
        "router",
        "openai_api",
      ], trimspace(split("#", split("=", entry)[0])[0]))
    ])
    error_message = "Every llm_chain entry must name a provider the server knows, spelled as the server prints it (anthropic, claude_code, copilot_sdk, gemini, ...): see the list in this validation."
  }
}

# -----------------------------------------------------------------------------
# Provider and messaging accounts
# -----------------------------------------------------------------------------

variable "strava_oauth_seat_cap" {
  description = "Seats the environment's Strava application fills before the pool takes over (STRAVA_OAUTH_SEAT_CAP). Set in the private var-file."
  type        = number
}

variable "meta_whatsapp_phone_number_id" {
  description = "Phone number ID of the WhatsApp Business number the API sends from (META_WHATSAPP_PHONE_NUMBER_ID). Never a Meta test number: those deliver only to the recipients on their allow-list. Set in the private var-file."
  type        = string
}

variable "meta_messenger_page_id" {
  description = "ID of the Facebook Page athletes message on Messenger (META_MESSENGER_PAGE_ID); every Messenger link opens m.me/<this id>. Set in the private var-file."
  type        = string
}

variable "backend_sciotte_iam" {
  description = "Enforce Cloud Run IAM on the session-read service (allow_unauthenticated=false + run.invoker for the app SA). Flip to true only after both the session-read service and the API are deployed with identity-token auth — before that, Cloud Run would reject an API that is still sending the old shared bearer."
  type        = bool
  default     = false
}

variable "archive_fetch_hosts" {
  description = <<-EOT
    Where an athlete's export link may be fetched from (carnet#1218): each
    entry a host matched exactly, without wildcards, optionally followed by a
    path prefix the URL's path must lie under, compared on whole
    percent-decoded segments (carnet#1247). Every redirect hop is held to the
    same list before it is sent. Empty refuses every link.

    The Strava export spike (carnet#1215) recorded the chain a real export link
    follows: the link in Strava's email is a click tracker on email.strava.com,
    which answers 302 to a presigned S3 URL, path-style, on s3.amazonaws.com
    (https://s3.amazonaws.com/strava.portability/athlete/<id>/export/live/...,
    valid 7 days). email.strava.com is listed as a host; s3.amazonaws.com only
    under Strava's strava.portability bucket, so a link or a redirect into any
    other bucket is refused without a byte being read.

    The Garmin export spike (carnet#1231) recorded the link Garmin Connect
    emails: a presigned S3 URL, path-style, straight into Garmin's GDPR bucket
    (https://s3.amazonaws.com/it-gdpr-bucket/<uuid>_1.zip, valid 3 days), with
    no redirect host in front of it. s3.amazonaws.com is listed a second time,
    under that bucket only (carnet#1337).
  EOT
  type        = list(string)
  default = [
    "email.strava.com",
    "s3.amazonaws.com/strava.portability/",
    "s3.amazonaws.com/it-gdpr-bucket/",
  ]
}


# -----------------------------------------------------------------------------
# Cloud Trace
# -----------------------------------------------------------------------------

variable "cloud_trace_enabled" {
  description = "Export a sample of the backend API's traces to Cloud Trace through an OpenTelemetry Collector sidecar. Turns on the Telemetry and Cloud Trace APIs, grants the app service account roles/telemetry.tracesWriter and adds the sidecar. Off: none of it exists and the OTLP pipeline in the binary stays dormant."
  type        = bool
  default     = false
}

variable "cloud_trace_sample_ratio" {
  description = "Share of new traces kept when cloud_trace_enabled (parentbased_traceidratio: a request carrying a sampled traceparent is always kept). Cloud Trace bills per span ingested."
  type        = number
  default     = 0.1
}

# -----------------------------------------------------------------------------
# Self-hosted Overpass (overpass.tf, carnet#1940)
# -----------------------------------------------------------------------------
variable "enable_overpass_service" {
  description = "Deploy the self-hosted Overpass Cloud Run service route discovery asks first. Deploying it does NOT route traffic: backend_overpass points the API at it."
  type        = bool
  default     = false
}

variable "overpass_image" {
  description = "Container image for the self-hosted Overpass service (docker/images/overpass, rebuilt weekly by publish-overpass-image.yml)"
  type        = string
  default     = "northamerica-northeast1-docker.pkg.dev/dravr-artifacts/dravr-images/overpass:latest"
}

variable "overpass_cpu" {
  description = "vCPUs of the Overpass instance"
  type        = string
  default     = "1"
}

variable "overpass_memory" {
  description = "Memory of the Overpass instance; it must hold the dispatcher's query space (overpass_space_bytes) plus nginx, fcgiwrap and the page cache"
  type        = string
  default     = "2Gi"
}

variable "overpass_space_bytes" {
  description = "Memory the Overpass dispatcher lets its running queries reserve together (its --space), in bytes"
  type        = string
  default     = "1073741824"
}

variable "backend_overpass" {
  description = "Point the API's route discovery at the self-hosted Overpass service first (sets OVERPASS_SELF_HOSTED_URL and _AUDIENCE). Off = the public instances alone. Requires enable_overpass_service."
  type        = bool
  default     = false

  validation {
    condition     = !var.backend_overpass || var.enable_overpass_service
    error_message = "backend_overpass requires enable_overpass_service = true (the URL references the overpass module)."
  }
}

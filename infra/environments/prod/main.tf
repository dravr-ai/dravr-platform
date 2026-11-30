# ABOUTME: Orchestrates all Terraform modules for Dravr MCP Server infrastructure
# ABOUTME: Manages dependencies between modules with explicit depends_on

# -----------------------------------------------------------------------------
# Project APIs (must be first)
# -----------------------------------------------------------------------------

module "project" {
  source = "../../modules/project"

  project_id         = var.project_id
  enable_cloud_trace = var.cloud_trace_enabled
}

# -----------------------------------------------------------------------------
# Networking (depends on APIs)
# -----------------------------------------------------------------------------

module "networking" {
  source = "../../modules/networking"

  project_id         = var.project_id
  region             = var.region
  vpc_name           = var.vpc_name
  subnet_cidr        = var.subnet_cidr
  vpc_connector_cidr = var.vpc_connector_cidr
  enable_database    = var.enable_database

  depends_on = [module.project]
}

# -----------------------------------------------------------------------------
# Secrets (depends on APIs)
# -----------------------------------------------------------------------------

module "secrets" {
  source = "../../modules/secrets"

  project_id   = var.project_id
  service_name = var.service_name
  labels       = var.labels

  depends_on = [module.project]
}

# -----------------------------------------------------------------------------
# Database (depends on networking and secrets)
# -----------------------------------------------------------------------------

module "database" {
  count  = var.enable_database ? 1 : 0
  source = "../../modules/database"

  project_id                = var.project_id
  region                    = var.region
  service_name              = var.service_name
  environment               = var.environment
  vpc_self_link             = module.networking.vpc_self_link
  private_vpc_connection_id = module.networking.private_vpc_connection_id
  database_version          = var.database_version
  database_tier             = var.database_tier
  database_name             = var.database_name
  database_user             = var.database_user
  database_password         = module.secrets.db_password
  deletion_protection       = var.database_deletion_protection
  backup_enabled            = var.database_backup_enabled
  backup_start_time         = var.database_backup_start_time
  labels                    = var.labels

  depends_on = [module.networking, module.secrets]
}

# -----------------------------------------------------------------------------
# Cache (optional, depends on networking)
# -----------------------------------------------------------------------------

module "cache" {
  count  = var.enable_cache ? 1 : 0
  source = "../../modules/cache"

  project_id           = var.project_id
  region               = var.region
  service_name         = var.service_name
  vpc_id               = module.networking.vpc_id
  redis_tier           = var.redis_tier
  redis_memory_size_gb = var.redis_memory_size_gb
  redis_version        = var.redis_version
  labels               = var.labels

  depends_on = [module.project, module.networking]
}

# -----------------------------------------------------------------------------
# Service Accounts (depends on APIs)
# -----------------------------------------------------------------------------

module "service_accounts" {
  source = "../../modules/service_accounts"

  project_id           = var.project_id
  service_name         = var.service_name
  artifacts_project_id = var.artifacts_project_id
  enable_cloud_trace   = var.cloud_trace_enabled
  tf_state_bucket      = "dravr-terraform-state"

  depends_on = [module.project]
}

# -----------------------------------------------------------------------------
# Workload Identity (depends on service accounts)
# -----------------------------------------------------------------------------

module "workload_identity" {
  source = "../../modules/workload_identity"

  project_id                            = var.project_id
  github_org                            = var.github_org
  github_repo                           = var.github_repo
  deployer_service_account_name         = module.service_accounts.deployer_service_account_name
  terraform_runner_service_account_name = module.service_accounts.terraform_runner_service_account_name
  # dravr-chantier runs this project's terraform and the platform's deploys
  # (carnet#1908).
  ops_repositories = ["dravr-chantier"]

  depends_on = [module.service_accounts]
}

# -----------------------------------------------------------------------------
# Backend API (always deployed)
# -----------------------------------------------------------------------------

module "backend" {
  source = "../../modules/cloud_run"

  project_id            = var.project_id
  region                = var.region
  service_name          = "${var.service_name}-api"
  container_image       = var.backend_image
  service_account_email = module.service_accounts.app_service_account_email

  container_port    = 8081
  cpu               = var.backend_cpu
  memory            = var.backend_memory
  cpu_idle          = true
  startup_cpu_boost = true
  min_instances     = var.backend_min_instances
  max_instances     = var.backend_max_instances

  ingress                  = "INGRESS_TRAFFIC_ALL"
  allow_unauthenticated    = true
  vpc_connector_id         = module.networking.vpc_connector_id
  cloudsql_connection_name = var.enable_database ? module.database[0].connection_name : null

  env_vars = merge(
    {
      RUST_LOG    = "info"
      MCP_PORT    = "8080"
      HTTP_PORT   = "8081"
      ENVIRONMENT = var.environment

      # DNS-rebinding protection for POST /mcp, and deliberately not a CORS
      # wildcard: the MCP endpoint has no browser caller of its own, and
      # native/CLI MCP clients send no Origin at all, so they are unaffected.
      # This rejects a browser origin other than our own with 403 before
      # authentication. The engine treats an empty list as permit-any, which
      # is why frontend_base_url has no default.
      MCP_ALLOWED_ORIGINS = var.frontend_base_url
    },
    # Cloud SQL components — entrypoint.sh assembles these into DATABASE_URL
    var.enable_database ? {
      DATABASE_HOST = "/cloudsql/${module.database[0].connection_name}"
      DATABASE_NAME = module.database[0].database_name
      DATABASE_USER = module.database[0].database_user
    } : {},
    # No SQLite fallback here, deliberately, and unlike dev. The binary treats
    # DATABASE_URL as required (validate_required_environment) and refuses to
    # start without one — which is the behaviour production wants. Supplying
    # "sqlite:./data/users.db" would let a production revision boot on a file
    # inside the container that dies with the instance, turning a loud boot
    # failure into silent data loss. enable_database is false in
    # terraform.tfvars until the PostgreSQL migration lands, so this is the
    # live branch: prod must not come up at all until Cloud SQL is enabled.
    var.enable_cache ? {
      REDIS_URL = module.cache[0].redis_url
    } : {},
    {
      # Contremaitre prompt hot-reload from GitHub
      CONTREMAITRE_REPO   = "dravr-ai/dravr-contremaitre"
      CONTREMAITRE_BRANCH = "main"
    },
  )

  secret_env_vars = {
    DB_PASSWORD          = module.secrets.secret_ids["db_password"]
    ENCRYPTION_KEY       = module.secrets.secret_ids["encryption_key"]
    STRAVA_CLIENT_SECRET = module.secrets.secret_ids["strava_client_secret"]
    GARMIN_CLIENT_ID     = module.secrets.secret_ids["garmin_client_id"]
    GARMIN_CLIENT_SECRET = module.secrets.secret_ids["garmin_client_secret"]
    GARMIN_WEBHOOK_TOKEN = module.secrets.secret_ids["garmin_webhook_token"]
    OPENWEATHER_API_KEY  = module.secrets.secret_ids["openweather_api_key"]
    POSTHOG_API_KEY      = module.secrets.secret_ids["posthog_api_key"]

    # Contremaitre prompt hot-reload credentials
    CONTREMAITRE_GITHUB_PAT     = module.secrets.secret_ids["contremaitre_github_pat"]
    CONTREMAITRE_WEBHOOK_SECRET = module.secrets.secret_ids["contremaitre_webhook_secret"]
  }

  health_check_path           = "/health"
  startup_probe_initial_delay = 10

  # Cloud Trace (off until cloud_trace_enabled): an OpenTelemetry Collector
  # sidecar forwards a sample of the API's traces. Runbook: dravr-vault
  # Development/Runbooks/Enable Cloud Trace.md.
  otel_collector = {
    enabled            = var.cloud_trace_enabled
    trace_sample_ratio = var.cloud_trace_sample_ratio
  }

  labels = merge(var.labels, { component = "backend" })

  depends_on = [module.networking, module.secrets, module.service_accounts]
}

# -----------------------------------------------------------------------------
# Admin Frontend (optional)
# -----------------------------------------------------------------------------

module "frontend" {
  count  = var.enable_frontend ? 1 : 0
  source = "../../modules/cloud_run"

  project_id            = var.project_id
  region                = var.region
  service_name          = "${var.service_name}-frontend"
  container_image       = var.frontend_image
  service_account_email = module.service_accounts.app_service_account_email

  container_port    = 8080
  cpu               = "1"
  memory            = "256Mi"
  cpu_idle          = true
  startup_cpu_boost = false
  min_instances     = var.frontend_min_instances
  max_instances     = var.frontend_max_instances

  ingress               = "INGRESS_TRAFFIC_ALL"
  allow_unauthenticated = true
  vpc_connector_id      = module.networking.vpc_connector_id
  vpc_egress            = "ALL_TRAFFIC"

  env_vars = {
    # Backend URL for nginx reverse proxy (injected via envsubst at container start).
    # nginx.conf renders `set $backend_upstream ${BACKEND_URL};` unconditionally,
    # so an unset value is a syntax error and the container never serves.
    BACKEND_URL = module.backend.service_url
    # Firebase project ID for self-hosted auth handler (nginx proxies /__/ to firebaseapp.com)
    FIREBASE_PROJECT_ID = var.firebase_project_id
  }

  health_check_path           = "/health"
  startup_probe_initial_delay = 3

  labels = merge(var.labels, { component = "frontend" })

  depends_on = [module.networking, module.service_accounts, module.backend]
}

# -----------------------------------------------------------------------------
# Storage (optional, depends on APIs)
# -----------------------------------------------------------------------------

module "storage" {
  source = "../../modules/storage"

  project_id                    = var.project_id
  region                        = var.region
  service_name                  = var.service_name
  create_app_bucket             = false
  create_terraform_state_bucket = false
  labels                        = var.labels

  depends_on = [module.project]
}

# ABOUTME: The self-hosted Overpass Cloud Run service route discovery asks before the public instances
# ABOUTME: IAM-only (custom audience, the API's SA invokes), min 0 and request-billed CPU, so it costs ~nothing idle
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai

# -----------------------------------------------------------------------------
# Self-hosted Overpass for route discovery (carnet#1940)
# -----------------------------------------------------------------------------
# The stock Overpass API with a Canada trail-only database baked into its image
# (docker/images/overpass). Route discovery asks it before the public
# instances, which stay as fallbacks inside the same 8 s walk
# (dravr-arpenteur's OwnOverpass), so the volunteer mirrors stop seeing most
# athlete search areas and stop answering 502 under load for us.
#
# Idle-cost: none. min_instances = 0 and cpu_idle = true (request-billed CPU):
# the instance exists only while a route search keeps it busy, and nothing
# probes or schedules traffic to it, so it scales to zero ~15 min after the
# last search. A cold start is billed for its own seconds only: a whole
# measurement session on 2026-12-01 billed 11.5 instance seconds, about
# US$0.00003 a search (carnet#1940). The runbook "Self-hosted Overpass on
# Cloud Run" in the vault holds the check against the bill.
#
# The image is rebuilt weekly from the latest extract and rolled out by
# .github/workflows/publish-overpass-image.yml; Terraform creates the service
# from :latest and then ignores image changes (modules/cloud_run).
module "overpass" {
  count  = var.enable_overpass_service ? 1 : 0
  source = "../../modules/cloud_run"

  project_id            = var.project_id
  region                = var.region
  service_name          = "${var.service_name}-overpass"
  container_image       = var.overpass_image
  service_account_email = module.service_accounts.app_service_account_email

  container_port    = 8080
  cpu               = var.overpass_cpu
  memory            = var.overpass_memory
  cpu_idle          = true
  startup_cpu_boost = true
  min_instances     = 0
  # One instance caps what a burst can cost; a search it cannot take in time
  # goes to the public instances behind it.
  max_instances = 1

  # The dispatcher shares the instance's memory among the queries it runs
  # (OVERPASS_SPACE_BYTES); more concurrent requests than it admits would only
  # queue inside the container.
  max_instance_request_concurrency = 4

  # Route discovery gives up on a walk at 8 s; nothing should hold a request
  # much longer than a query's own [timeout:4].
  request_timeout = "30s"

  # Overpass serves no /health. /api/status answers through the dispatcher, so
  # the probe passes only when queries can be served.
  health_check_path               = "/api/status"
  startup_probe_initial_delay     = 1
  startup_probe_period            = 1
  startup_probe_failure_threshold = 60

  # INGRESS_TRAFFIC_ALL for the photograveur reason: the API egresses
  # private-ranges-only, so its call to *.run.app leaves by the public path and
  # an internal-only ingress drops it. IAM gates who may enter: Cloud Run
  # checks a Google-signed identity token for the custom audience and
  # roles/run.invoker before a request reaches the container, and only the
  # API's service account holds that role. Stock Overpass verifies nothing
  # itself, which is why allow_unauthenticated must stay false.
  ingress               = "INGRESS_TRAFFIC_ALL"
  allow_unauthenticated = false
  invoker_members       = ["serviceAccount:${module.service_accounts.app_service_account_email}"]
  custom_audiences      = [local.overpass_audience]

  env_vars = {
    OVERPASS_SPACE_BYTES = var.overpass_space_bytes
  }

  labels = merge(var.labels, { component = "overpass" })
}

locals {
  # The audience identity tokens for the Overpass instance carry: the service
  # accepts it and the API mints against it. Environment-scoped so a dev token
  # cannot be replayed against prod.
  overpass_audience = "dravr-overpass-${var.environment}"
}

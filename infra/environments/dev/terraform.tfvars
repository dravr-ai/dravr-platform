# Required
project_id = "dravr-dev" # TODO: replace with actual GCP project ID
# Baseline image for fresh resource creation — CI/CD deploys by digest and lifecycle.ignore_changes prevents drift
backend_image        = "northamerica-northeast1-docker.pkg.dev/dravr-artifacts/dravr-images/server:latest"
frontend_image       = "northamerica-northeast1-docker.pkg.dev/dravr-artifacts/dravr-images/frontend:latest"
artifacts_project_id = "dravr-artifacts"

environment  = "development"
region       = "northamerica-northeast1"
service_name = "dravr-mcp-server"

enable_database = true
enable_cache    = true
enable_frontend = true

# Frontend public URL (nginx proxies API traffic to backend; used for OAuth
# callbacks and as the OAuth issuer). Moved from the run.app hostname on
# 2026-09-21 once app.dravr.ai served with an ACTIVE certificate; every
# provider portal registers https://app.dravr.ai/api/oauth/callback/<provider>.
frontend_base_url = "https://app.dravr.ai"

# The run.app origin stays accepted for the dual-origin window: mobile builds
# in the field still point EXPO_PUBLIC_API_URL at it (built before c3e8d95f3;
# the value now comes from the EAS production environment, not eas.json) and
# it keeps serving beside the load balancer. Empty this list — Phase 5 of
# the plan in dravr-vault, Work Log 2026-09-21 — once a mobile release on
# app.dravr.ai has shipped, two weeks or one release, whichever is later. The
# window is ledgered as frontend-dual-origin-window in feature-phases.yaml, so
# the weekly phase review raises it when the date passes. Emptying it does not
# stop Cloud Run serving the app on this URL, so web sign-in there would be
# refused again (carnet#1152): plan fails on the precondition of
# terraform_data.frontend_origins_accepted (main.tf) until the URL is accepted
# some other way or the run.app URLs are disabled.
frontend_previous_origins = ["https://dravr-mcp-server-frontend-ojda26xiwa-nn.a.run.app"]

# First-party hostnames on a global external load balancer in front of the
# frontend service. app.dravr.ai is the address provider OAuth applications
# register their callback against; mcp.dravr.ai is the MCP server's published
# address for the AI chats. Both hostnames share one load balancer, one IP pair
# and one bundle of forwarding rules, so the second costs nothing. Each one
# serves the app, so each is accepted as a first-party sign-in origin and
# probed after every deploy and apply (main.tf frontend_extra_origins,
# scripts/ci/first-party-sign-in-smoke.sh, carnet#1152).
public_domains = ["app.dravr.ai", "mcp.dravr.ai"]

# Cloud Armor on that load balancer. Every rule that can refuse a request is in
# preview until armor_waf_preview / armor_rate_rules_preview are set false here
# (procedure in public_mcp_monitoring.tf). The ranges allowed past the
# per-address limits, marketplace_egress_cidrs, are the marketplace hosts'
# published outbound lists and are set in the private var-file.
#
# Off: with every refusing rule in preview the policy refuses nothing and costs
# its fixed fees (one policy, seven rules, about CA$17 a month, checked
# 2026-11-16). Set true to bring it back; the rules return in preview.
armor_enabled = false

# The MCP resource identifier (MCP_RESOURCE_URL): the URL a user enters in the
# client, with the MCP endpoint's path, because claude.ai requires the RFC 9728
# `resource` to equal it. Apply this only once an image that accepts a path is
# deployed; an older image refuses it at startup. The bare origin
# (https://mcp.dravr.ai) stays an alias, so tokens issued before the path was
# published keep working. A client that dials app.dravr.ai/mcp is told
# app.dravr.ai, since BASE_URL stays an alias of the same resource server, and
# tokens bound to any of them are served (carnet#639).
mcp_resource_url = "https://mcp.dravr.ai/mcp"

# 2 vCPU. Two SEPARATE reasons historically pinned this: (a) the contremaitre
# boot-sync ran on the bind path and saturated a single core, so 1 vCPU missed
# Cloud Run's ~55s startup probe (rev 00465) — FIXED (the sync runs off the bind
# path via init_contremaitre_registries -> the poll's first immediate tick); and
# (b) the in-pod browser sign-in was CPU-hungry — GONE: the pod
# runs no Chrome since carnet#978 (provider reads run on the session-read service, sized on
# its own below), and the image ships none (db083300b). Neither reason holds
# now; what remains on this CPU is the chat turns and any LLM runtime the chain
# runs in-pod. Whether that fits 1 vCPU is unmeasured, so the
# value stands until a turn-latency check on 1 vCPU says otherwise. Billing is
# request-based (cpu_idle = true, ADR-037 — see main.tf).
backend_cpu    = "2"
backend_memory = "2Gi"
# Scale to zero when idle. A warm floor (min=1) combined with cpu_idle=false
# bills 2 vCPU continuously (~$140/mo — a large share of the monthly budget for
# one instance), and it would reverse the single surviving saving from the
# 2026-06-03 cost cut (2676ccfc7). Not worth it for the contremaitre push
# webhook's cold start: the webhook retries, and prompts sync on startup anyway.
#
# Scaling to zero no longer costs the athlete their answer. It used to: a
# messaging turn was dispatched AFTER its webhook returned 200, so Cloud Run
# read the instance as idle from the athlete's first second and could take it
# mid-turn with no deploy involved (observed 2026-08-26). min=1 was proposed as
# the prevention and DECLINED on the cost above (shipped e47ac94ef, reverted
# 18c031edd before any apply).
#
# Two of the three options that comment left open have since shipped, which is
# why min stays 0. Every turn is recorded before it runs; on this environment
# the runner is Cloud Tasks (turn_queue.tf, PIERRE_TURN_* below), so the turn
# executes INSIDE a request Cloud Run waits for and an idle scaledown does not
# pick it; and a turn interrupted anyway is resumed on the next instance
# through the same status placeholder rather than apologised for.
backend_min_instances = 0
# Capped at 3 by the DB connection budget (see the concurrency block below):
# max_instances × POSTGRES_MAX_CONNECTIONS must stay ≤ 18 on db-f1-micro. That
# budget is for ONE revision. A deploy briefly runs two, which is handled by
# gating the roll, releasing idle connections and queueing boots, not by a
# bigger tier (carnet#1129, see the pool block in main.tf). With
# concurrency=80 a single pod absorbs a whole user's ~13-request dashboard load
# (one user = one pod), so 3 pods is ample at dev scale — it caps concurrent
# coaching turns (serialized per pod) at 3 (was 15, which combined
# with concurrency=1 fed the connection-slot herd).
backend_max_instances = 3

# Request concurrency is 80 (Cloud Run's default), NOT 1. The old "one turn per
# pod or it OOMs" premise was stale: a coaching turn does NOT hold two fresh
# heavyweight children. An in-pod LLM runtime is a single long-lived process
# shared across all turns (built once, kept warm), and its transport mutex
# already serializes LLM turns onto it — so concurrent chat turns per pod are
# capped by that mutex, NOT by this setting. No headless Chrome runs in this pod:
# provider reads and their admission control live in the dedicated session-read
# service (ADR-021 Phase 4).
# concurrency=1 was pure harm: it forced one pod per request, so a single user's
# ~13-request parallel dashboard load cold-started ~13 pods (a herd) that then
# exhausted the Postgres connection slots (rev 00679, 2026-07-10 incident).
#
# Key point: request concurrency and the DB connection budget are DECOUPLED. A pod
# accepts up to 80 concurrent HTTP requests but funnels them through a small sqlx
# pool (POSTGRES_MAX_CONNECTIONS=6) — each request holds a connection only for its
# ~1ms query, then releases. So per-pod DB use is bounded by the POOL, not by
# concurrency, and one pod serves a whole user's dashboard (one user = one pod).
# INVARIANT: the budget is max_instances × POSTGRES_MAX_CONNECTIONS (NOT ×
# concurrency) ≤ 18 (22 usable − ~4 for migrations / sql-client + drift jobs).
# Here 3 × 6 = 18. POSTGRES_MIN_CONNECTIONS=0 (main.tf) so idle/booting pods hold
# zero slots. Raising max_instances or the pool requires a bigger DB tier first;
# raising concurrency is free (pool-bounded).
backend_max_instance_request_concurrency = 80

# database_tier                = "db-f1-micro"
# database_deletion_protection = false
# database_backup_enabled      = false

# Firebase Identity Platform (Google Sign-In)
# OAuth credentials stored in GCP Secret Manager (google-oauth-client-id, google-oauth-client-secret).
# firebase_project_id is set in the private var-file.

# Inputs with no default and no value here are account ids, addresses, account
# names and limits: the billing account and budget, the alert senders and
# recipients, the admin login address, the LLM provider chain, the messaging
# account identifiers and the marketplace egress ranges. Their values live in
# the private var-file, loaded after this one on every plan and apply
# (infra/private-inputs.sh). terraform.tfvars.example lists each with a
# placeholder.

labels = {
  app         = "dravr"
  managed_by  = "terraform"
  environment = "development"
}

# ADR-021: deploy the dedicated session-read service (min=0, cpu_idle=true —
# ~$0 idle). Deploy-only: backend_sciotte_remote stays default-false, so the
# API keeps its in-process path until the service is validated on dev.
enable_sciotte_service = true

# ADR-021 traffic flip: dev API routes provider sign-ins and session reads to the dedicated
# service. Rollback = set false + apply (in-process path stays compiled in
# until Phase 4).
backend_sciotte_remote = true

# registre#36 close-out: Cloud Run IAM on the session-read service (allow_unauthenticated
# = false + run.invoker for the app SA), so a reachable URL stops meaning an
# open one and any future route that forgets an app-level gate is still
# rejected before the container. Flipped 2026-08-21, after both the session-read service
# (identity-token verifier, rev 00013) and the API (IdTokenSource caller,
# rev 00822) were serving the token auth this depends on.
backend_sciotte_iam = true

# carnet#1504: the session-read sign-in service (sciotte_login.tf), min 0, max 1,
# same image and settings as the read service. Creating it routes nothing;
# backend_sciotte_login_split below sends sign-ins to it.
enable_sciotte_login_service = true

# carnet#1504 step 2: every sign-in step (login, code steps, cancel, takeover,
# the export after it) goes to the sign-in service: sets the API's
# DRAVR_SCIOTTE_LOGIN_URL and points the login canary at it.
backend_sciotte_login_split = true

# carnet#1504 step 3: reads spread over two one-instance read services; every
# call naming a session goes to the one its id picks. The second scales to
# zero (decided 2026-11-16).
sciotte_read_services = 2

# Coach visuals: deploy the photograveur chart-press service (min=0,
# cpu_idle=true — ~$0 idle).
enable_photograveur_service = true

# Traffic flip: the API now holds the press URL, so messaging channels that
# render media can be offered charts. Nothing is offered yet — a coach only
# gets visuals once its contremaitre kind grants `visuals:`, which is the
# gate that actually turns this on for an athlete. Rollback = set false +
# apply; the app keeps rendering charts either way, since that geometry is
# resolved in-process and never touches this service.
backend_photograveur = true

# The moving tag, matching the session-read service, because bump-photograveur.yml now owns when it
# moves: the image is built and :latest advanced only after main has merged the
# matching pin, and the deploy asserts the serving digest is the one it built and
# scanned. Terraform sets this at creation and then ignores it (the cloud_run module
# ignores image changes), so a fixed tag here would only describe the first revision
# ever created while claiming to govern the service.
photograveur_image = "northamerica-northeast1-docker.pkg.dev/dravr-artifacts/dravr-images/photograveur:latest"

# Self-hosted Overpass for route discovery (carnet#1940): min=0, cpu_idle=true,
# no probe or scheduler traffic, so ~$0 idle. backend_overpass makes the API ask
# it before the public instances; rollback = set backend_overpass false + apply.
enable_overpass_service = true
backend_overpass        = true
overpass_image          = "northamerica-northeast1-docker.pkg.dev/dravr-artifacts/dravr-images/overpass:latest"

# Cloud Trace: off (no spend yet, few users). Flip to true + apply to add the
# OpenTelemetry Collector sidecar, the Telemetry/Cloud Trace APIs and the
# app SA's roles/telemetry.tracesWriter. Runbook: dravr-vault
# Development/Runbooks/Enable Cloud Trace.md.
cloud_trace_enabled      = false
cloud_trace_sample_ratio = 0.1

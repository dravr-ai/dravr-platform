#!/usr/bin/env bash
# ABOUTME: Serialises dev Cloud Run rollouts: waits until no dev service is mid-rollout, or until one service settles
# ABOUTME: Holds the dev Cloud Run services every deploy waits on, plus the labelled session-read ones; fails closed on every unknown
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Why (carnet#696): dev's services share one small Cloud SQL instance. When two
# workflows roll revisions at once, every new revision cold-starts its pools at
# the same moment and the database runs out of connection slots. Each per-workflow
# GitHub concurrency group serialises its own runs only — a shared group would
# cancel the pending runs of the others — so serialisation happens here, against
# Cloud Run itself: every job that rolls a dev revision first waits until no dev
# service is mid-rollout, deploys, then waits until its own service has settled.
#
# The database gate (carnet#1129): waiting on Cloud Run alone cannot see a single
# rollout's own overlap. On 2026-10-21 one API roll cold-started 3 instances while
# the old revision's 3 still held 18 backends; the new ones got the 4 slots left,
# timed out on boot, and Postgres refused connections for 6 minutes. With
# --db-headroom <n>, quiesce also waits until the dev Cloud SQL instance has at
# least <n> free connection slots, read from Cloud Monitoring's
# postgresql/num_backends (one series per database, the latest point of each
# summed; cloudsqladmin is Google's own and uses the reserved superuser slots).
# The jitter re-check below re-reads the database too. A latest point older than
# DB_STALE_SECONDS, or no series at all, is unknown: it keeps waiting, it never
# passes. Rolls that do not touch the database leave the flag off, so an
# emergency frontend redeploy never waits on it.
#
# Discovered services (carnet#1504): the session-read service runs as several
# services on one image, all labelled component=sciotte — the read service
# <prefix>-sciotte, extra read services <prefix>-sciotte-read-<n> and the sign-in
# service <prefix>-sciotte-login. Terraform decides how many exist, so a fixed list here
# would go stale on the next apply and a deploy would roll beside a service it
# never saw. Quiesce mode therefore also lists the services carrying
# DISCOVERY_LABEL in the region, keeps those named <prefix>-<suffix>, and waits
# on them beside DEV_SERVICE_SUFFIXES; service mode looks there for a suffix the
# fixed list does not name. A failed list call exits 1 like a failed describe;
# an empty answer is a region with no labelled service, which waits on the
# fixed list alone. List mode prints every labelled service's suffix, one per
# line, and waits on nothing: the satellite deploy lane moves exactly the
# services this script waits on because it reads them here.
#
# Usage:
#   wait-cloud-run-service-ready.sh quiesce --region <region> --prefix <prefix> [--db-headroom <n>] [--timeout-seconds <n>]
#   wait-cloud-run-service-ready.sh service --region <region> --prefix <prefix> --service <suffix> [--timeout-seconds <n>]
#   wait-cloud-run-service-ready.sh headroom --region <region> --prefix <prefix> --db-headroom <n> --fresh-after <epoch> [--timeout-seconds <n>]
#   wait-cloud-run-service-ready.sh list --region <region> --prefix <prefix>
#
# headroom waits for the database gate alone, on points whose whole 60 s window
# opens at or after --fresh-after (epoch seconds). Each point is the maximum over
# its window, so one opening earlier could show the moment before a traffic
# step's new pods connected and pass the gate wrongly. The API canary's stepped ramp
# (cloud-run-canary.sh) runs it between traffic steps, while its own rollout is
# in flight, so it cannot wait on Cloud Run quiescing.
#
#   --region   the dev Cloud Run region (vars.GCP_DEV_CLOUD_RUN_REGION). Required,
#              never defaulted: a defaulted region describes services that do not
#              exist there, or worse, other ones that do.
#   --prefix   the dev service-name prefix (vars.GCP_DEV_SERVICE_NAME).
#   --service  one suffix from DEV_SERVICE_SUFFIXES below, or of a service carrying
#              DISCOVERY_LABEL under --prefix (service mode only).
#   --db-headroom  free Cloud SQL connection slots to wait for (quiesce and
#              headroom modes). Needs curl, a gcloud project and
#              roles/monitoring.viewer.
#   --fresh-after  epoch seconds; headroom mode ignores a reading whose window opens earlier.
#
# A service is SETTLED when Cloud Run has observed its latest spec
# (observedGeneration == generation), its Ready condition is True, the latest
# created revision is the latest ready one, and that revision takes 100% of the
# traffic. It is ROLLING while any of the first three does not hold or the
# latest revision holds part of the traffic (the API's one-pod canary,
# scripts/ci/cloud-run-canary.sh, carnet#1269), and SPLIT when traffic is
# anywhere else. Either canary case older than CANARY_MAX_AGE_SECONDS — a
# share left on the latest revision, or a latest revision that is itself Ready
# but was deployed without traffic and never promoted — is SPLIT, not ROLLING. Two states have nothing starting, so quiesce
# lets the next deploy through with a warning while service mode does not:
#   - FAILED (Ready=False): the rollout stopped. Blocking on it would let one bad
#     revision block the very deploy that fixes it. Service mode fails at once,
#     because that rollout was ours.
#   - SPLIT: traffic pinned to an older revision (a diagnostic
#     `update-traffic --to-revisions`, or a `no_traffic` deploy whose traffic
#     move never ran, or a canary that sent its share back). Only the API's
#     deploy moves traffic, through its canary right after its `no_traffic`
#     deploy (carnet#1269); no other service's deploy clears a pin, and
#     dravr-chantier's terraform apply-dev, which does, waits here too: blocking would wedge
#     every deploy for good. Between the API's deploy and the canary's first
#     move the API reads as ROLLING (its no_traffic revision is younger than
#     CANARY_MAX_AGE_SECONDS), so a quiesce waits for the canary rather than
#     passing through. Service mode keeps waiting and
#     times out naming the remedy, because a deploy that lands without traffic
#     shipped nothing.
#
# Waiters held behind one rollout would otherwise all see it settle on the same
# poll and roll together, the very cold-start pile-up this exists to stop. So a
# quiesce waiter that had to wait sleeps a random 0..JITTER seconds
# (WAIT_CLOUD_RUN_JITTER_SECONDS, default 60) and re-checks before passing; a
# waiter that finds dev quiet on its first poll passes at once. Jitter spreads
# the herd, it does not lock it: two waiters drawing within a few seconds of
# each other can still both pass before either revision is visible. Only a
# cross-workflow lock (a GCS object taken with ifGenerationMatch around deploy
# and settle) would close that window, and none exists yet.
#
# Every gcloud failure (including a service that does not exist, and a failed
# discovery list), an empty or non-JSON answer, a Monitoring call that fails or
# answers an HTTP error, a missing tool and an invalid argument exits 1
# immediately.
# Only a timeout is reached by waiting, and it exits 1 too.

set -euo pipefail

# The fixed dev Cloud Run services; the labelled session-read services are discovered
# beside them (see the header). Every deploy workflow reaches both through this
# script, and the test harness pins which jobs must call it.
DEV_SERVICE_SUFFIXES=(api frontend photograveur sciotte overpass)
# The label every session-read service carries (dravr-chantier infra/environments/dev), read and
# sign-in alike. deploy-satellite-cloud-run.yml's `also_label` deploys the same
# set, so the two must name the same label: a service it deploys that this
# script cannot find fails that deploy's settle wait instead of going unwatched.
DISCOVERY_LABEL_KEY="component"
DISCOVERY_LABEL_VALUE="sciotte"

# The dev Cloud SQL instance, named from the same prefix as the services
# (dravr-chantier infra/modules/database). The API connects to it (with its seed and SQL
# client jobs); the other services do not, but their rollouts are serialised
# beside the API's all the same. It is a db-f1-micro:
# max_connections 25, of which 3 are reserved for superusers, so 22 slots serve
# the app.
DEV_CLOUD_SQL_SUFFIX="postgres"
DEV_CLOUD_SQL_SLOT_LIMIT=22
# Google's own maintenance database, served from the reserved slots.
DEV_CLOUD_SQL_ADMIN_DB="cloudsqladmin"
# The longest the one-pod canary (scripts/ci/cloud-run-canary.sh) can still be
# moving the API's traffic, counted from its revision's creation: the deploy,
# then its 300 s wait for the revision's Ready, its 300 s wait for one pod's
# key read and its two ramp steps of up to 660 s each (1920 s), with room to
# spare. A canary share, or a no_traffic revision never
# promoted, older than this is a leftover (a canary that failed, never ran, or
# whose runner died before sending its share back), not a rollout: blocking on
# it would wedge every deploy, so it reads as SPLIT.
CANARY_MAX_AGE_SECONDS=2700
# Monitoring points lag 1-3 minutes; older than this, the count is unknown.
DB_STALE_SECONDS=300

POLL_SECONDS="${WAIT_CLOUD_RUN_POLL_SECONDS:-10}"
JITTER_SECONDS="${WAIT_CLOUD_RUN_JITTER_SECONDS:-60}"

# Annotation and message go to stderr, so a failure is never swallowed by a
# caller capturing stdout.
die() {
  echo "::error::$1" >&2
  exit 1
}

usage() {
  die "usage: $0 quiesce|service|headroom|list --region <region> --prefix <prefix> [--service <suffix>] [--db-headroom <n>] [--fresh-after <epoch>] [--timeout-seconds <n>] — $1"
}

# ---------------------------------------------------------------------------
# Arguments
# ---------------------------------------------------------------------------
[ $# -ge 1 ] || usage "no mode given"
MODE="$1"; shift
case "${MODE}" in
  quiesce|service|headroom|list) ;;
  *) usage "unknown mode '${MODE}' (must be quiesce, service, headroom or list)" ;;
esac

REGION=""
PREFIX=""
SERVICE_SUFFIX=""
TIMEOUT_SECONDS=""
DB_HEADROOM=""
FRESH_AFTER=""
while [ $# -gt 0 ]; do
  [ $# -ge 2 ] || usage "option '$1' has no value"
  case "$1" in
    --region) REGION="$2" ;;
    --prefix) PREFIX="$2" ;;
    --service) SERVICE_SUFFIX="$2" ;;
    --timeout-seconds) TIMEOUT_SECONDS="$2" ;;
    --db-headroom) DB_HEADROOM="$2" ;;
    --fresh-after) FRESH_AFTER="$2" ;;
    *) usage "unknown option '$1'" ;;
  esac
  shift 2
done

[ -n "${REGION}" ] || usage "--region is empty (is vars.GCP_DEV_CLOUD_RUN_REGION set?)"
[[ "${REGION}" =~ ^[a-z]+-[a-z]+[0-9]+$ ]] || usage "--region '${REGION}' is not a Cloud Run region name"
[ -n "${PREFIX}" ] || usage "--prefix is empty (is vars.GCP_DEV_SERVICE_NAME set?)"
[[ "${PREFIX}" =~ ^[a-z][a-z0-9-]*$ ]] || usage "--prefix '${PREFIX}' is not a Cloud Run service-name prefix"
TIMEOUT_SECONDS="${TIMEOUT_SECONDS:-600}"
[[ "${TIMEOUT_SECONDS}" =~ ^[1-9][0-9]*$ ]] || usage "--timeout-seconds '${TIMEOUT_SECONDS}' is not a positive integer"
[[ "${POLL_SECONDS}" =~ ^[1-9][0-9]*$ ]] || usage "WAIT_CLOUD_RUN_POLL_SECONDS '${POLL_SECONDS}' is not a positive integer"
[[ "${JITTER_SECONDS}" =~ ^[0-9]+$ ]] || usage "WAIT_CLOUD_RUN_JITTER_SECONDS '${JITTER_SECONDS}' is not a non-negative integer"
[ "${#DEV_SERVICE_SUFFIXES[@]}" -gt 0 ] || die "DEV_SERVICE_SUFFIXES is empty — there is nothing to wait on, which is never right"

if [ -n "${DB_HEADROOM}" ]; then
  [[ "${DB_HEADROOM}" =~ ^[1-9][0-9]*$ ]] || usage "--db-headroom '${DB_HEADROOM}' is not a positive integer"
  [ "${DB_HEADROOM}" -le "${DEV_CLOUD_SQL_SLOT_LIMIT}" ] \
    || usage "--db-headroom ${DB_HEADROOM} exceeds the ${DEV_CLOUD_SQL_SLOT_LIMIT} slots dev Cloud SQL has, so it could never pass"
fi

if [ "${MODE}" = "headroom" ]; then
  [ -n "${DB_HEADROOM}" ] || usage "headroom mode needs --db-headroom"
  [[ "${FRESH_AFTER}" =~ ^[1-9][0-9]*$ ]] || usage "headroom mode needs --fresh-after <epoch seconds>, got '${FRESH_AFTER}'"
  [ -z "${SERVICE_SUFFIX}" ] || usage "headroom mode reads the database only; --service is not accepted"
  SERVICES=()
elif [ -n "${FRESH_AFTER}" ]; then
  usage "--fresh-after belongs to headroom mode"
elif [ "${MODE}" = "list" ]; then
  { [ -z "${SERVICE_SUFFIX}" ] && [ -z "${DB_HEADROOM}" ]; } \
    || usage "list mode prints the labelled services; --service and --db-headroom are not accepted"
  SERVICES=()
elif [ "${MODE}" = "service" ]; then
  [ -n "${SERVICE_SUFFIX}" ] || usage "service mode needs --service"
  [ -z "${DB_HEADROOM}" ] || usage "--db-headroom gates the next roll, so it belongs to quiesce mode"
  [[ "${SERVICE_SUFFIX}" =~ ^[a-z0-9][a-z0-9-]*$ ]] || usage "--service '${SERVICE_SUFFIX}' is not a Cloud Run service-name suffix"
  # Membership is checked below, once discovery has run: a suffix outside the
  # fixed list may name a labelled service.
  SERVICES=()
else
  [ -z "${SERVICE_SUFFIX}" ] || usage "quiesce mode waits on every dev service; --service is not accepted"
  SERVICES=()
fi

for tool in gcloud jq date sleep mktemp tr head; do
  command -v "${tool}" >/dev/null 2>&1 || die "${tool} is not on PATH — cannot read Cloud Run state"
done

WORK=$(mktemp -d)
trap 'rm -rf "${WORK}"' EXIT

# ---------------------------------------------------------------------------
# Suffixes of the services carrying DISCOVERY_LABEL under PREFIX, minus the ones
# the fixed list already names, set in DISCOVERED (de-duplicated, in the order
# gcloud lists them). Only stdout is read: gcloud prints "Listed 0 items." on
# stderr, which is not a service name.
# ---------------------------------------------------------------------------
DISCOVERED=()
discover_services() {
  # LIST_ALL=yes keeps the suffixes the fixed list also names: list mode
  # prints every labelled service, the deploy lane's one source for them.
  local out="${WORK}/discovered.txt" err="${WORK}/discovered.err" name suffix s seen fixed
  local filter="metadata.labels.${DISCOVERY_LABEL_KEY}=${DISCOVERY_LABEL_VALUE}"
  gcloud run services list --region="${REGION}" --filter="${filter}" --format='value(metadata.name)' >"${out}" 2>"${err}" \
    || die "gcloud run services list --region=${REGION} --filter=${filter} failed: $(tr '\n' ' ' <"${err}")"
  while IFS= read -r name || [ -n "${name}" ]; do
    [ -n "${name}" ] || continue
    [[ "${name}" =~ ^[a-z][a-z0-9-]*$ ]] \
      || die "gcloud run services list --region=${REGION} --filter=${filter} answered '${name}', which is not a service name"
    # Another prefix's service in the same region (another environment) is
    # not dev's to wait on.
    [ "${name#"${PREFIX}"-}" != "${name}" ] || continue
    suffix="${name#"${PREFIX}"-}"
    [ -n "${suffix}" ] || continue
    seen=""
    fixed=()
    [ "${LIST_ALL:-}" = "yes" ] || fixed=("${DEV_SERVICE_SUFFIXES[@]}")
    for s in ${fixed[@]+"${fixed[@]}"} ${DISCOVERED[@]+"${DISCOVERED[@]}"}; do
      [ "${s}" = "${suffix}" ] && seen="yes"
    done
    [ -n "${seen}" ] || DISCOVERED+=("${suffix}")
  done <"${out}"
}

if [ "${MODE}" = "list" ]; then
  LIST_ALL=yes discover_services
  for s in ${DISCOVERED[@]+"${DISCOVERED[@]}"}; do
    printf '%s\n' "${s}"
  done
  exit 0
elif [ "${MODE}" = "quiesce" ]; then
  discover_services
  for s in "${DEV_SERVICE_SUFFIXES[@]}" ${DISCOVERED[@]+"${DISCOVERED[@]}"}; do
    SERVICES+=("${PREFIX}-${s}")
  done
elif [ "${MODE}" = "service" ]; then
  known=""
  for s in "${DEV_SERVICE_SUFFIXES[@]}"; do
    [ "${s}" = "${SERVICE_SUFFIX}" ] && known="yes"
  done
  # Discovery runs only for a suffix the fixed list lacks, so an API or
  # frontend settle never depends on a list call it does not need.
  if [ -z "${known}" ]; then
    discover_services
    for s in ${DISCOVERED[@]+"${DISCOVERED[@]}"}; do
      [ "${s}" = "${SERVICE_SUFFIX}" ] && known="yes"
    done
  fi
  [ -n "${known}" ] || die "--service '${SERVICE_SUFFIX}' is not a dev Cloud Run service (${DEV_SERVICE_SUFFIXES[*]}, or one labelled ${DISCOVERY_LABEL_KEY}=${DISCOVERY_LABEL_VALUE} under ${PREFIX}-); add it to DEV_SERVICE_SUFFIXES in $0 so every deploy waits on it"
  SERVICES=("${PREFIX}-${SERVICE_SUFFIX}")
fi

# Only the database gate talks to Cloud Monitoring: without --db-headroom no
# project, token or curl is needed. The token is read once; it outlives the
# longest timeout any caller passes.
if [ -n "${DB_HEADROOM}" ]; then
  command -v curl >/dev/null 2>&1 || die "curl is not on PATH — cannot read Cloud SQL connections"
  PROJECT=$(gcloud config get-value project 2>"${WORK}/project.err") \
    || die "gcloud config get-value project failed: $(tr '\n' ' ' <"${WORK}/project.err")"
  [ -n "${PROJECT}" ] && [ "${PROJECT}" != "(unset)" ] \
    || die "no gcloud project is set (google-github-actions/auth sets CLOUDSDK_CORE_PROJECT) — cannot read Cloud SQL connections"
  DB_INSTANCE="${PREFIX}-${DEV_CLOUD_SQL_SUFFIX}"
  gcloud auth print-access-token >"${WORK}/token" 2>"${WORK}/token.err" \
    || die "gcloud auth print-access-token failed: $(tr '\n' ' ' <"${WORK}/token.err")"
  [ -s "${WORK}/token" ] || die "gcloud auth print-access-token returned nothing"
  printf 'Authorization: Bearer %s\n' "$(<"${WORK}/token")" >"${WORK}/auth-header"
fi

# ---------------------------------------------------------------------------
# Revision <name>'s age in seconds and its own Ready status, set in
# REVISION_AGE and REVISION_READY.
# ---------------------------------------------------------------------------
revision_info() {
  local rev="$1" json="${WORK}/${1}.rev.json" err="${WORK}/${1}.rev.err" created
  gcloud run revisions describe "${rev}" --region="${REGION}" --format=json >"${json}" 2>"${err}" \
    || die "gcloud run revisions describe ${rev} --region=${REGION} failed: $(tr '\n' ' ' <"${err}")"
  [ -s "${json}" ] || die "gcloud run revisions describe ${rev} --region=${REGION} returned nothing"
  created=$(jq -r '.metadata.creationTimestamp // ""' "${json}" 2>/dev/null) \
    || die "gcloud run revisions describe ${rev} did not return a revision: $(head -c 300 "${json}" | tr '\n' ' ')"
  REVISION_AGE=$(jq -rn --arg t "${created}" '$t | sub("\\.[0-9]+"; "") | fromdateiso8601 | (now - .) | floor' 2>/dev/null) \
    || die "revision ${rev} has no readable creation time: '${created}'"
  [[ "${REVISION_AGE}" =~ ^-?[0-9]+$ ]] || die "revision ${rev} has no readable creation time: '${created}'"
  REVISION_READY=$(jq -r '[(.status.conditions // [])[] | select(.type == "Ready")][0].status // "Unknown"' "${json}")
}

# ---------------------------------------------------------------------------
# One service's state, set in SERVICE_STATE rather than printed, so a die here
# exits the script itself and not just a command substitution: "settled <rev>",
# "rolling <why>", "split <traffic>" or "failed <message>".
# ---------------------------------------------------------------------------
service_state() {
  local svc="$1"
  local json="${WORK}/${svc}.json" err="${WORK}/${svc}.err"

  if ! gcloud run services describe "${svc}" --region="${REGION}" --format=json >"${json}" 2>"${err}"; then
    die "gcloud run services describe ${svc} --region=${REGION} failed: $(tr '\n' ' ' <"${err}")"
  fi
  [ -s "${json}" ] || die "gcloud run services describe ${svc} --region=${REGION} returned nothing"
  jq -e 'type == "object" and (.status | type == "object")' "${json}" >/dev/null 2>&1 \
    || die "gcloud run services describe ${svc} --region=${REGION} did not return a service object: $(head -c 300 "${json}" | tr '\n' ' ')"

  local fields
  fields=$(jq -r '
    def ready: [(.status.conditions // [])[] | select(.type == "Ready")][0];
    [ (.metadata.generation // "" | tostring),
      (.status.observedGeneration // "" | tostring),
      (.status.latestCreatedRevisionName // ""),
      (.status.latestReadyRevisionName // ""),
      (ready.status // "Unknown"),
      (ready.message // "" | gsub("[\u001f\n]"; " ")),
      ([(.status.traffic // [])[] | select((.percent // 0) > 0)
        | "\(.revisionName // "?")=\(.percent)"] | join(","))
    ] | join("\u001f")' "${json}") || die "could not parse the state of ${svc}"

  local generation observed created ready condition message traffic
  IFS=$'\x1f' read -r generation observed created ready condition message traffic <<<"${fields}"

  if [ -z "${generation}" ] || [ "${generation}" != "${observed}" ]; then
    SERVICE_STATE="rolling generation ${generation:-?} not yet observed (observed ${observed:-none})"
  elif [ "${condition}" = "False" ]; then
    SERVICE_STATE="failed ${created:-?}: ${message:-no message}"
  elif [ "${condition}" != "True" ]; then
    SERVICE_STATE="rolling Ready=${condition}"
  elif [ -z "${created}" ]; then
    SERVICE_STATE="rolling no revision created yet"
  elif [ "${created}" != "${ready}" ]; then
    # A revision deployed with no_traffic is Ready ("Retired", no pod) while
    # the service keeps naming the revision serving traffic as its latest
    # ready one until traffic moves (2026-10-30 15:33). Its canary moves that
    # traffic right after the deploy; older than any canary lasts, it was
    # left behind (a canary that failed or never ran) and nothing in flight
    # will clear it: waiting on it wedged every dev deploy for an hour
    # (carnet#1269), so it reads as SPLIT.
    revision_info "${created}"
    if [ "${REVISION_READY}" = "False" ]; then
      # The revision itself failed: nothing in flight will clear it, so it
      # reads as FAILED and the next roll goes through.
      SERVICE_STATE="failed ${created}: the revision is not Ready, and ${ready:-none} keeps the traffic"
    elif [ "${REVISION_READY}" != "True" ] || [ "${REVISION_AGE}" -le "${CANARY_MAX_AGE_SECONDS}" ]; then
      SERVICE_STATE="rolling ${created} created (Ready=${REVISION_READY}), ${ready:-none} ready"
    else
      SERVICE_STATE="split traffic ${traffic:-none}: ${created} was deployed without traffic ${REVISION_AGE}s ago and never promoted (canary it by hand: scripts/ci/cloud-run-canary.sh --service ${svc} --region ${REGION})"
    fi
  elif [ "${traffic}" != "${ready}=100" ] && [[ ",${traffic}," == *",${ready}="* ]]; then
    # The latest revision holds part of the traffic: the one-pod canary
    # (scripts/ci/cloud-run-canary.sh) is moving it, so a rollout is in
    # flight, unless the revision is older than any canary lasts.
    revision_info "${ready}"
    if [ "${REVISION_AGE}" -le "${CANARY_MAX_AGE_SECONDS}" ]; then
      SERVICE_STATE="rolling canary: traffic ${traffic}"
    else
      SERVICE_STATE="split traffic ${traffic}: a canary share left on ${ready}, created ${REVISION_AGE}s ago (send it back: gcloud run services update-traffic ${svc} --region ${REGION} --to-revisions ${ready}=0)"
    fi
  elif [ "${traffic}" != "${ready}=100" ]; then
    SERVICE_STATE="split traffic ${traffic:-none}, expected ${ready}=100 (repoint it: gcloud run services update-traffic ${svc} --region ${REGION} --to-latest)"
  else
    SERVICE_STATE="settled ${ready}"
  fi
}

# ---------------------------------------------------------------------------
# Free connection slots on the dev Cloud SQL instance, set in DB_STATE: "free
# <line>" when at least DB_HEADROOM are, "short <line>" when fewer are, and
# "unknown <why>" when the latest reading cannot be trusted. ALIGN_MAX per
# minute summed over databases can only overcount, which errs toward waiting.
# ---------------------------------------------------------------------------
db_state() {
  local body="${WORK}/backends.json" err="${WORK}/backends.err" now code fields
  now=$(date +%s)
  if ! code=$(curl -sS --max-time 30 -G -o "${body}" -w '%{http_code}' -H @"${WORK}/auth-header" \
      "https://monitoring.googleapis.com/v3/projects/${PROJECT}/timeSeries" \
      --data-urlencode "filter=metric.type=\"cloudsql.googleapis.com/database/postgresql/num_backends\" AND resource.labels.database_id=\"${PROJECT}:${DB_INSTANCE}\"" \
      --data-urlencode "interval.startTime=$(jq -rn --argjson now "${now}" '$now - 600 | todate')" \
      --data-urlencode "interval.endTime=$(jq -rn --argjson now "${now}" '$now | todate')" \
      --data-urlencode "aggregation.alignmentPeriod=60s" \
      --data-urlencode "aggregation.perSeriesAligner=ALIGN_MAX" 2>"${err}"); then
    die "the Cloud Monitoring num_backends query for ${PROJECT}:${DB_INSTANCE} failed: $(tr '\n' ' ' <"${err}")"
  fi
  if [ "${code}" = "403" ]; then
    die "Cloud Monitoring refused the num_backends query for ${PROJECT} (HTTP 403): the deployer service account needs roles/monitoring.viewer (dravr-chantier infra/modules/service_accounts) — $(head -c 300 "${body}" | tr '\n' ' ')"
  fi
  [[ "${code}" =~ ^2[0-9][0-9]$ ]] \
    || die "Cloud Monitoring answered HTTP ${code} to the num_backends query for ${PROJECT}:${DB_INSTANCE}: $(head -c 300 "${body}" | tr '\n' ' ')"
  jq -e 'type == "object"' "${body}" >/dev/null 2>&1 \
    || die "Cloud Monitoring did not return a JSON object for the num_backends query: $(head -c 300 "${body}" | tr '\n' ' ')"

  fields=$(jq -r --argjson now "${now}" --argjson stale "${DB_STALE_SECONDS}" --argjson fresh "${FRESH_AFTER:-0}" --arg admin "${DEV_CLOUD_SQL_ADMIN_DB}" '
    def at: .interval.endTime | sub("\\.[0-9]+"; "") | fromdateiso8601;
    [ (.timeSeries // [])[]
      | select(.metric.labels.database != $admin)
      | { db: (.metric.labels.database // "?"),
          last: ((.points // []) | max_by(at)) } ] as $series
    | if ($series | length) == 0 then "none"
      elif any($series[]; .last == null) then "nopoints"
      else
        ($series | map(select($now - (.last | at) > $stale) | "\(.db) \($now - (.last | at))s old") | join(", ")) as $old
        | ($series | map(select((.last | at) - 60 < $fresh) | "\(.db) at \(.last.interval.endTime)") | join(", ")) as $early
        | if $old != "" then "stale\u001f\($old)"
          elif $early != "" then "early\u001f\($early)"
          else "count\u001f\($series | map(.last.value | (.int64Value // .doubleValue) | tonumber) | add | floor)\u001f\($series | map("\(.db)=\(.last.value | (.int64Value // .doubleValue))") | join(","))"
          end
      end' "${body}") || die "could not parse the num_backends series for ${PROJECT}:${DB_INSTANCE}: $(head -c 300 "${body}" | tr '\n' ' ')"

  local kind detail by_db free
  IFS=$'\x1f' read -r kind detail by_db <<<"${fields}"
  case "${kind}" in
    none) DB_STATE="unknown no num_backends series for ${PROJECT}:${DB_INSTANCE} in the last 10 minutes" ;;
    nopoints) DB_STATE="unknown a num_backends series for ${PROJECT}:${DB_INSTANCE} has no points" ;;
    stale) DB_STATE="unknown latest num_backends point older than ${DB_STALE_SECONDS}s (${detail})" ;;
    early) DB_STATE="unknown no num_backends point yet from after $(jq -rn --argjson t "${FRESH_AFTER}" '$t | todate') (${detail})" ;;
    count)
      [[ "${detail}" =~ ^[0-9]+$ ]] || die "num_backends for ${PROJECT}:${DB_INSTANCE} is not a count: ${detail}"
      free=$(( DEV_CLOUD_SQL_SLOT_LIMIT - detail ))
      if [ "${free}" -ge "${DB_HEADROOM}" ]; then
        DB_STATE="free ${detail} of ${DEV_CLOUD_SQL_SLOT_LIMIT} slots in use (${by_db}), ${free} free, need ${DB_HEADROOM}"
      else
        DB_STATE="short ${detail} of ${DEV_CLOUD_SQL_SLOT_LIMIT} slots in use (${by_db}), ${free} free, need ${DB_HEADROOM}"
      fi
      ;;
    *) die "could not parse the num_backends series for ${PROJECT}:${DB_INSTANCE}: ${fields}" ;;
  esac
}

# ---------------------------------------------------------------------------
# Poll until done or the deadline
# ---------------------------------------------------------------------------
if [ "${MODE}" = "quiesce" ]; then
  echo "Waiting until no dev Cloud Run service is mid-rollout: ${SERVICES[*]} in ${REGION} (up to ${TIMEOUT_SECONDS}s)"
  if [ -n "${DB_HEADROOM}" ]; then
    echo "…and until ${PROJECT}:${DB_INSTANCE} has ${DB_HEADROOM} of its ${DEV_CLOUD_SQL_SLOT_LIMIT} connection slots free"
  fi
elif [ "${MODE}" = "headroom" ]; then
  echo "Waiting until ${PROJECT}:${DB_INSTANCE} has ${DB_HEADROOM} of its ${DEV_CLOUD_SQL_SLOT_LIMIT} connection slots free, read after $(jq -rn --argjson t "${FRESH_AFTER}" '$t | todate') (up to ${TIMEOUT_SECONDS}s)"
else
  echo "Waiting for ${SERVICES[0]} in ${REGION} to settle (up to ${TIMEOUT_SECONDS}s)"
fi

DEADLINE=$(( $(date +%s) + TIMEOUT_SECONDS ))
# waited: a poll found something in progress. confirmed: a quiescent poll was
# followed by the jitter sleep, so the next quiescent poll may pass.
waited=""
confirmed=""
while :; do
  done_all="yes"
  summary=""
  warnings=()
  for svc in ${SERVICES[@]+"${SERVICES[@]}"}; do
    service_state "${svc}"
    state="${SERVICE_STATE}"
    summary="${summary} ${svc}: ${state};"
    case "${state}" in
      settled*) ;;
      failed*)
        if [ "${MODE}" = "service" ]; then
          die "${svc} did not become ready — ${state#failed }"
        fi
        warnings+=("${svc} has a failed rollout and nothing in progress (${state#failed }); not blocking on it")
        ;;
      split*)
        if [ "${MODE}" = "service" ]; then
          done_all=""
        else
          warnings+=("${svc} has traffic pinned off its latest revision and nothing in progress (${state#split }); not blocking on it")
        fi
        ;;
      *) done_all="" ;;
    esac
  done
  # The database is read only once Cloud Run is quiet: a rollout in flight
  # already holds the next roll back.
  if [ -n "${done_all}" ] && [ -n "${DB_HEADROOM}" ]; then
    db_state
    summary="${summary} db: ${DB_STATE#* };"
    case "${DB_STATE}" in
      free*) ;;
      *) done_all="" ;;
    esac
  fi
  echo "[$(date -u +%H:%M:%S)]${summary}"

  if [ -n "${done_all}" ] && [ "${MODE}" = "quiesce" ] && [ -n "${waited}" ] && [ -z "${confirmed}" ]; then
    confirmed="yes"
    now=$(date +%s)
    remaining=$(( DEADLINE > now ? DEADLINE - now : 0 ))
    jitter=$(( JITTER_SECONDS > 0 ? RANDOM % (JITTER_SECONDS + 1) : 0 ))
    jitter=$(( jitter < remaining ? jitter : remaining ))
    echo "Quiescent after waiting; re-checking in ${jitter}s so waiters released together do not roll together"
    sleep "${jitter}"
    continue
  fi

  if [ -n "${done_all}" ]; then
    for w in ${warnings[@]+"${warnings[@]}"}; do
      echo "::warning::${w}"
    done
    if [ "${MODE}" = "quiesce" ]; then
      echo "Quiescent: no dev Cloud Run service is mid-rollout"
      [ -z "${DB_HEADROOM}" ] || echo "Database headroom: ${DB_STATE#free }"
    elif [ "${MODE}" = "headroom" ]; then
      echo "Database headroom: ${DB_STATE#free }"
    else
      echo "Settled: ${SERVICES[0]} serves its latest revision with 100% of traffic"
    fi
    exit 0
  fi

  waited="yes"
  confirmed=""
  now=$(date +%s)
  if [ "${now}" -ge "${DEADLINE}" ]; then
    if [ "${MODE}" = "quiesce" ] && [ -n "${DB_HEADROOM}" ]; then
      die "dev Cloud Run did not reach quiescence with ${DB_HEADROOM} free Cloud SQL slots within ${TIMEOUT_SECONDS}s —${summary}"
    elif [ "${MODE}" = "quiesce" ]; then
      die "dev Cloud Run did not reach quiescence within ${TIMEOUT_SECONDS}s —${summary}"
    elif [ "${MODE}" = "headroom" ]; then
      die "${PROJECT}:${DB_INSTANCE} did not have ${DB_HEADROOM} free Cloud SQL slots within ${TIMEOUT_SECONDS}s —${summary}"
    fi
    die "${SERVICES[0]} did not settle within ${TIMEOUT_SECONDS}s —${summary}"
  fi
  remaining=$(( DEADLINE - now ))
  sleep $(( remaining < POLL_SECONDS ? remaining : POLL_SECONDS ))
done

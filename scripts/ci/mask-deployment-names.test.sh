#!/usr/bin/env bash
# ABOUTME: Tests the mask-deployment-names action's script against a stub gcloud, and that every deployer sign-in is followed by it
# ABOUTME: Proves each name is masked once, a failed lookup never fails the job, and a masked job's outputs are the reviewed ones
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Usage: scripts/ci/mask-deployment-names.test.sh — bash, python3 (PyYAML); no network.

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MASK="$ROOT/.github/actions/mask-deployment-names/mask.py"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
PASSED=0
FAILED=0

mkdir -p "$TMP/bin"
cat > "$TMP/bin/gcloud" <<'SH'
#!/usr/bin/env bash
dir="$(dirname "$0")/.."
echo "$*" >> "$dir/calls"
echo "gcloud: permission denied on stub-app-api" >&2
cat "$dir/services.json"
exit "$(cat "$dir/exit")"
SH
chmod +x "$TMP/bin/gcloud"
cat > "$TMP/services.json" <<'JSON'
[
  {"metadata": {"name": "stub-app-api", "annotations": {"run.googleapis.com/urls":
     "[\"https://stub-app-api-123456789012.us-central1.run.app\",\"https://stub-app-api-abcdef12gh-uc.a.run.app\"]"}},
   "status": {"url": "https://stub-app-api-abcdef12gh-uc.a.run.app"}},
  {"metadata": {"name": "stub-app-frontend"}, "status": {"url": "https://stub-app-frontend-abcdef12gh-uc.a.run.app"}},
  {"metadata": {"name": "proxy"}, "status": {}},
  {"metadata": {"name": "stub-press", "annotations": {"run.googleapis.com/urls": "[\"https://press.example.com\"]"}}, "status": {}}
]
JSON
echo 0 > "$TMP/exit"

run_mask() { # <provider>
    : > "$TMP/calls"
    OUT="$(PATH="$TMP/bin:$PATH" WIF_PROVIDER="$1" REGION=us-central1 python3 -I "$MASK" 2>&1)"
    STATUS=$?
}
check() { # <name> <condition exit status>
    if [ "$2" -eq 0 ]; then
        echo "✅ $1"
        PASSED=$((PASSED + 1))
    else
        echo "❌ $1"
        printf '%s\n' "${OUT:-}" | sed 's/^/     /'
        FAILED=$((FAILED + 1))
    fi
}

PROVIDER="projects/123456789012/locations/global/workloadIdentityPools/p/providers/g"
run_mask "$PROVIDER"
WANT="$(printf '::add-mask::%s\n' 123456789012 abcdef12gh-uc stub-app stub-app-api stub-app-api-123456789012.us-central1.run.app \
    stub-app-api-abcdef12gh-uc.a.run.app stub-app-frontend stub-app-frontend-abcdef12gh-uc.a.run.app stub-press | LC_ALL=C sort)"
same=1
if [ "$STATUS $(grep '^::add-mask::' <<<"$OUT" | LC_ALL=C sort)" = "0 $WANT" ]; then same=0; fi
check "the number, every generated host, its shared label, every name and the shared prefix, once each" "$same"
same=1
if [ "$(grep -v '^::add-mask::' <<<"$OUT")" = "Masked 9 deployment names for the rest of this job." ]; then same=0; fi
check "nothing else is printed but a count" "$same"
grep -qx 'run services list --region=us-central1 --format=json' "$TMP/calls"
check "the services of the region given are listed" $?

echo 1 > "$TMP/exit"
run_mask "$PROVIDER"
[ "$STATUS" -eq 0 ] && grep -qx '::add-mask::123456789012' <<<"$OUT" && grep -q '^::warning::.*CalledProcessError' <<<"$OUT" && ! grep -q 'stub-app' <<<"$OUT"
check "a refused lookup warns without naming a service, masks the number and passes" $?
echo 0 > "$TMP/exit"

for broken in 'not json' '{"metadata": 1}' '[{"status": {}}]' '[{"metadata": {"name": "stub-app-api", "annotations": {"run.googleapis.com/urls": "["}}}]'; do
    cp "$TMP/services.json" "$TMP/services.saved"
    echo "$broken" > "$TMP/services.json"
    run_mask "$PROVIDER"
    [ "$STATUS" -eq 0 ] && grep -q '^::warning::' <<<"$OUT"
    check "an answer that is not a service list warns and passes: $broken" $?
    mv "$TMP/services.saved" "$TMP/services.json"
done

run_mask ""
[ "$STATUS" -eq 0 ] && grep -q '^::warning::The Workload Identity provider names no project number' <<<"$OUT" && grep -qx '::add-mask::stub-press' <<<"$OUT"
check "a provider with no number warns and the names are still masked" $?

# Every workflow: the step after a deployer sign-in (setup-gcloud may stand
# between) is the mask, under the same condition. And no job that masks
# publishes an output nobody reviewed: the runner drops an output that
# contains a masked value, and the job that reads it gets an empty string.
cat > "$TMP/scan.py" <<'PY'
import copy
import glob
import os
import re
import sys

import yaml

ACTION = "$/.github/actions/mask-deployment-names"
REVIEWED_OUTPUTS = {
    ("publish-images.yml", "resolve-sha"): {"sha", "short_sha", "gcp_configured", "rollback", "frontend_changed"},
    ("publish-overpass-image.yml", "service"): {"exists"},
}


def uses(step, name):
    return (step.get("uses") or "").startswith(name)


def problems(name, workflow):
    found, masked = [], 0
    for job_id, job in workflow["jobs"].items():
        steps = job.get("steps") or []
        where = f"{name}:{job_id}"
        already = False
        for index, step in enumerate(steps):
            provider = str((step.get("with") or {}).get("workload_identity_provider", ""))
            if not uses(step, "google-github-actions/auth") or not re.search(r"GCP_(DEV|PROD)_", provider):
                continue
            if already:
                continue
            previous, following = step, index + 1
            if following < len(steps) and uses(steps[following], "google-github-actions/setup-gcloud"):
                previous, following = steps[following], following + 1
            mask = steps[following] if following < len(steps) else {}
            if not uses(mask, ACTION):
                found.append(f"{where}: no mask-deployment-names step right after the sign-in")
                continue
            already, masked = True, masked + 1
            if mask.get("if") != previous.get("if"):
                found.append(f"{where}: the mask step runs under another condition than the sign-in")
            if mask["with"].get("workload-identity-provider") != provider:
                found.append(f"{where}: the mask step is given another provider")
            # In the same environment and region the deploy uses.
            if not re.fullmatch(r"\$\{\{ vars\.GCP_(DEV|PROD)_CLOUD_RUN_REGION \}\}", mask["with"].get("region", "")):
                found.append(f"{where}: the mask step's region is not the repository variable")
        if already:
            new = set(job.get("outputs") or {}) - REVIEWED_OUTPUTS.get((name, job_id), set())
            if new:
                found.append(f"{where}: output {sorted(new)} of a job that masks: the runner drops it when it contains a "
                             "masked name. Check it cannot, then add it to REVIEWED_OUTPUTS")
    return found, masked


total, failures, sample = 0, [], None
for path in sorted(glob.glob(os.path.join(sys.argv[1], ".github/workflows/*.yml"))):
    with open(path, encoding="utf-8") as handle:
        workflow = yaml.safe_load(handle)
    found, masked = problems(os.path.basename(path), workflow)
    failures += found
    total += masked
    if os.path.basename(path) == "publish-overpass-image.yml":
        sample = workflow
if total < 20:
    failures.append(f"only {total} sign-ins found masked; the scan no longer reads the workflows")

# The scan must reject what it exists for.
steps_of = lambda workflow: workflow["jobs"]["service"]["steps"]
at = next(i for i, step in enumerate(steps_of(sample)) if uses(step, ACTION))
broken = {"no mask": lambda w: steps_of(w).pop(at),
          "mask later": lambda w: steps_of(w).append(steps_of(w).pop(at)),
          "another condition": lambda w: steps_of(w)[at].update({"if": "false"}),
          "new output": lambda w: w["jobs"]["service"]["outputs"].update({"url": "x"})}
for label, damage in broken.items():
    damaged = copy.deepcopy(sample)
    damage(damaged)
    if not problems("publish-overpass-image.yml", damaged)[0]:
        failures.append(f"a copy with '{label}' passes the scan")
print("\n".join(failures) or f"{total} deployer sign-ins, each masked; {len(broken)} broken copies rejected")
sys.exit(bool(failures))
PY
OUT="$(python3 -I "$TMP/scan.py" "$ROOT" 2>&1)"
check "workflows: ${OUT}" $?

echo
echo "mask-deployment-names: ${PASSED} passed, ${FAILED} failed"
[ "$FAILED" -eq 0 ]

#!/usr/bin/env bash
# ABOUTME: Fetches dev's private var-file from dravr-savoir and dev's main.tf from dravr-chantier main into one directory
# ABOUTME: Exit 0 = both files read and non-empty, 1 = either read failed, 2 = misuse; the body of .github/actions/dev-config
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Dev's Terraform lives in the private dravr-ai/dravr-chantier (infra/), and its
# private inputs (llm_chain among them) in the private dravr-ai/dravr-savoir
# under platform/infra/dev.private.tfvars. The lanes that run as dev runs
# (injection-eval.yml, live-incident-eval.yml) read both through this script.
# Fails closed: an empty token, a failed read or an empty file is a refusal, so
# a lane never runs on a chain or an overlay source it did not read.
#
# Usage:
#   SAVOIR_TOKEN=… CHANTIER_TOKEN=… fetch-dev-config.sh <out-dir>
#
#   out-dir  created fresh at mode 700; receives dev.private.tfvars and main.tf
#            at mode 600. It belongs outside the workspace (the runner's temp).
#
# Neither file's content is printed. The paths are written to $GITHUB_OUTPUT
# as private-tfvars and main-tf when that variable is set.
set -euo pipefail

out="${1:-}"
if [ -z "${out}" ]; then
  echo "usage: SAVOIR_TOKEN=… CHANTIER_TOKEN=… $0 <out-dir>" >&2
  exit 2
fi

rm -rf "${out}"
mkdir -m 700 "${out}"

if [ -z "${SAVOIR_TOKEN:-}" ]; then
  echo "::error::no token to read dravr-savoir (secrets.DRAVR_CARNET_TOKEN is empty): dev's private inputs cannot be read"
  exit 1
fi
clone="${out}.savoir"
rm -rf "${clone}"
# gh's clone prints no commit subject, so nothing of the private history reaches this log.
if ! GH_TOKEN="${SAVOIR_TOKEN}" gh repo clone dravr-ai/dravr-savoir "${clone}" -- --quiet --depth 1; then
  rm -rf "${clone}"
  echo "::error::could not clone dravr-ai/dravr-savoir with secrets.DRAVR_CARNET_TOKEN: dev's private inputs cannot be read"
  exit 1
fi
if [ ! -s "${clone}/platform/infra/dev.private.tfvars" ]; then
  rm -rf "${clone}"
  echo "::error::dravr-savoir has no platform/infra/dev.private.tfvars, or it is empty"
  exit 1
fi
install -m 600 "${clone}/platform/infra/dev.private.tfvars" "${out}/dev.private.tfvars"
rm -rf "${clone}"

if [ -z "${CHANTIER_TOKEN:-}" ]; then
  echo "::error::no token to read dravr-chantier (secrets.DRAVR_PRIVATE_DEPS_TOKEN is empty): dev's infra/environments/dev/main.tf cannot be read"
  exit 1
fi
# Written at 600 from the start: umask 077 for the redirect alone.
if ! (umask 077 && GH_TOKEN="${CHANTIER_TOKEN}" gh api -H 'Accept: application/vnd.github.raw' \
    'repos/dravr-ai/dravr-chantier/contents/infra/environments/dev/main.tf?ref=main' \
    >"${out}/main.tf"); then
  echo "::error::could not read dravr-ai/dravr-chantier infra/environments/dev/main.tf at main with secrets.DRAVR_PRIVATE_DEPS_TOKEN"
  exit 1
fi
if [ ! -s "${out}/main.tf" ]; then
  echo "::error::dravr-ai/dravr-chantier infra/environments/dev/main.tf at main read as empty"
  exit 1
fi

if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "private-tfvars=${out}/dev.private.tfvars" >>"${GITHUB_OUTPUT}"
  echo "main-tf=${out}/main.tf" >>"${GITHUB_OUTPUT}"
fi
echo "read dev's config: dev.private.tfvars from dravr-savoir, main.tf from dravr-chantier main"

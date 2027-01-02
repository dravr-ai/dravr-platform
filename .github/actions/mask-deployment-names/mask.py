#!/usr/bin/env python3
# ABOUTME: Prints an ::add-mask:: command for each name that identifies a deployment: project number, generated hosts, service names
# ABOUTME: The body of .github/actions/mask-deployment-names; a failed lookup warns and exits 0, since masking must never stop a deploy
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# The Actions logs of this repository are public. Cloud Run prints a service's
# name and generated URL in most of its answers, and the two deploy actions
# print them too, so the job asks the runner to mask them once, right after it
# signs in, instead of every later step having to be quiet.
#
# What is masked, for the rest of the job that runs this:
#   - the project number, read out of the Workload Identity provider's name;
#   - every host Cloud Run generated for a service of the region, and the label
#     of it that is the same for every service of the project;
#   - every service's name, and the prefix the api and frontend share.
#
# What is not, because the runner drops a JOB OUTPUT that contains a masked
# value: the project id, the region and the image registry, which the build
# jobs hand to the deploy jobs. A job that runs this must not publish a service
# name in its outputs (mask-deployment-names.test.sh checks that none does).
#
# A mask does not reach back: the lines printed before this step, the sign-in
# among them, name only the project id.
#
# Environment: WIF_PROVIDER (projects/<number>/locations/…), REGION. gcloud is
# already signed in. Nothing but the mask commands and the summary is printed.

import json
import os
import re
import subprocess
import sys
from urllib.parse import urlsplit

# A shorter name, or one with no hyphen, is an ordinary word of the log.
MIN_NAME_LENGTH = 8
# <service>-<label>-<region code>.a.run.app
GENERATED_HOST = re.compile(r"^(?P<service>.+)-(?P<label>[a-z0-9]+-[a-z]{2})\.a\.run\.app$")


def project_number(provider):
    """The number in `projects/<number>/locations/…`, or None."""
    match = re.match(r"^projects/(\d+)/", provider)
    return match.group(1) if match else None


def list_services(region):
    """Every Cloud Run service of the region, as gcloud describes it."""
    listed = subprocess.run(
        ["gcloud", "run", "services", "list", f"--region={region}", "--format=json"],
        check=True,
        capture_output=True,
        text=True,
        timeout=120,
    )
    return json.loads(listed.stdout)


def service_values(services):
    """The names and generated hosts of `services`."""
    values, names = set(), set()
    for service in services:
        metadata = service["metadata"]
        names.add(metadata["name"])
        urls = json.loads(metadata.get("annotations", {}).get("run.googleapis.com/urls", "[]"))
        urls.append(service.get("status", {}).get("url") or "")
        for host in filter(None, (urlsplit(url).hostname for url in urls)):
            if not host.endswith(".run.app"):
                continue
            values.add(host)
            generated = GENERATED_HOST.match(host)
            if generated:
                values.add(generated["label"])
    for name in names:
        base = name.removesuffix("-api")
        if base != name and f"{base}-frontend" in names:
            values.add(base)
        values.add(name)
    return {value for value in values if len(value) >= MIN_NAME_LENGTH and "-" in value}


def main():
    masked = set()
    number = project_number(os.environ.get("WIF_PROVIDER", ""))
    if number:
        masked.add(number)
        # Before the lookup, whose failure must not leave the number readable.
        print(f"::add-mask::{number}", flush=True)
    else:
        print("::warning::The Workload Identity provider names no project number; it is not masked.")
    try:
        values = service_values(list_services(os.environ.get("REGION", "")))
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, AttributeError) as error:
        # The error's text can carry what it failed to mask: its kind is enough.
        print(f"::warning::Cloud Run's services could not be listed ({type(error).__name__}); their names are not masked.")
        return
    for value in sorted(values - masked, key=lambda value: (-len(value), value)):
        print(f"::add-mask::{value}")
    print(f"Masked {len(values | masked)} deployment names for the rest of this job.")


if __name__ == "__main__":
    sys.exit(main())

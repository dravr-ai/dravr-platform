#!/usr/bin/env python3
# ABOUTME: Serves one pre-minted Google identity token on the metadata-server identity path, for a CI lane
# ABOUTME: Lets dravr-tronc's IdTokenSource run off Cloud Run through its GCE_METADATA_HOST seam
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# A deployed server mints the identity token it presents to our own Overpass
# instance from the Cloud Run metadata server (dravr-tronc iam::IdTokenSource).
# A GitHub runner has none. The live-apis lane authenticates with its workload
# identity (google-github-actions/auth, token_format: id_token), then points
# GCE_METADATA_HOST at this shim, so the code under test runs unchanged: same
# IdTokenSource, same request, same bearer header.
#
# The token comes from the ID_TOKEN environment variable, never from argv or a
# file, and is never printed. Only the identity path answers; anything else is
# 404. Binds loopback only.
#
# Usage: ID_TOKEN=... id-token-metadata-shim.py <port>

import os
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlsplit

IDENTITY_PATH = "/computeMetadata/v1/instance/service-accounts/default/identity"


def main() -> None:
    token = os.environ.get("ID_TOKEN", "")
    if token.count(".") != 2:
        sys.exit("ID_TOKEN is not set to a three-segment JWT")

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:  # noqa: N802 - http.server's name
            ok = (
                urlsplit(self.path).path == IDENTITY_PATH
                and self.headers.get("Metadata-Flavor") == "Google"
            )
            body = token.encode() if ok else b"not found"
            self.send_response(200 if ok else 404)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args: object) -> None:
            pass

    HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()


if __name__ == "__main__":
    main()

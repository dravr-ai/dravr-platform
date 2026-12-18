#!/usr/bin/env python3
# ABOUTME: A stand-in for the Resend API that keeps every email the server sends, one JSON file each
# ABOUTME: The billing run (signup-to-invoice.sh) points RESEND_API_ORIGIN here to follow verification links
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Usage: mail-sink.py PORT DIR [BIND]
#   Answers every POST with Resend's {"object","id"} and writes its JSON body
#   to DIR/<n>.json. Listens on BIND (default 0.0.0.0) so a container can
#   reach it through host.docker.internal; nothing it receives leaves the
#   machine.

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Lock

PORT = int(sys.argv[1])
OUT = Path(sys.argv[2])
BIND = sys.argv[3] if len(sys.argv) > 3 else "0.0.0.0"
OUT.mkdir(parents=True, exist_ok=True)
LOCK = Lock()
COUNT = [0]


class Sink(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        with LOCK:
            COUNT[0] += 1
            n = COUNT[0]
        try:
            record = json.loads(body or b"{}")
        except json.JSONDecodeError:
            record = {"raw": body.decode("utf-8", "replace")}
        record["_path"] = self.path
        (OUT / f"{n:04d}.json").write_text(json.dumps(record))
        answer = json.dumps({"object": "email", "id": f"sink-{n}"}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(answer)))
        self.end_headers()
        self.wfile.write(answer)

    def log_message(self, *_):
        pass


ThreadingHTTPServer((BIND, PORT), Sink).serve_forever()

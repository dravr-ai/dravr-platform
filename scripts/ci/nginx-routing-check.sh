#!/usr/bin/env bash
# ABOUTME: Verifies the frontend nginx routes backend paths to the backend, not the SPA
# ABOUTME: Runs the real nginx config against a stub upstream; catches proxy-alternation drift
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# Why this exists
# ---------------
# Nothing else in CI traverses nginx. The SDK and MCP-compliance suites hit the
# backend directly on localhost, and Playwright hits the vite dev server with
# API routes mocked — so `docker/images/frontend/nginx.conf` was built by CI but
# never exercised. `/mcp` was missing from its proxy alternation for months:
# `POST /mcp` returned nginx's 405 and `GET /mcp/tools` returned index.html with
# a healthy-looking 200, while the SPA told users to point Claude Desktop and
# ChatGPT at exactly that URL.
#
# A status-code check would NOT have caught it — the SPA fallback answers 200.
# This asserts the response came from the upstream, which is the only signal
# that distinguishes "proxied" from "served the app shell".
#
# Two more properties of the config are checked here, because nothing else runs
# nginx:
#   - nginx starts before its upstream exists. A static `proxy_pass
#     ${BACKEND_URL}` anywhere resolves the backend host while nginx loads, and
#     the variable proxy_pass of the backend block then matches that upstream
#     by name and dials its AAAA addresses first instead of asking the ipv6=off
#     resolver (1,057 "connect() to [2600:...]:443 failed (101: Network
#     unreachable)" lines on dev in the week to 2026-09-26). With the upstream
#     absent, that config fails at load, so starting the stub second catches it.
#   - an upstream failure never writes a client-supplied address to the logs.
#     nginx's error log names $remote_addr ("client: ...") on every upstream
#     error, so any directive that rewrites $remote_addr from a header (realip)
#     would put athletes' addresses in WARN/ERROR lines.
#   - every access-log line is JSON whose severity Cloud Run can store: INFO
#     for a clean proxy, ERROR for a response nginx could not get from the
#     backend, WARNING for one served only after nginx abandoned a first
#     upstream address. The IPv6 failures above served no 5xx and were stored
#     with no severity, so nothing alerted for a week; the WARNING line is the
#     signal that was missing. A query string never reaches the log.
#   - the edge defences: a scanner path is a 404 and
#     no real path is; a listed client gets 403; a client over a limit gets 429
#     with Retry-After. Who the client is comes from X-Forwarded-For, so each
#     is also asked with a forged one: no client may pass for another, neither
#     to escape its own limit nor to spend or block someone else's.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
NGINX_CONF="$REPO_ROOT/docker/images/frontend/nginx.conf"
HEADERS_CONF="$REPO_ROOT/docker/images/frontend/security-headers.conf"
BLOCKED_CONF="$REPO_ROOT/docker/images/frontend/blocked-clients.conf"
LB_CONF="$REPO_ROOT/docker/images/frontend/load-balancer-addresses.conf"
# Google's mirror of Docker Hub: Docker Hub and Amazon's public registry refuse
# the runners' shared addresses at times.
IMAGE="mirror.gcr.io/library/nginx:alpine@sha256:25a0ee122bb000ec1286aa01f6dd34c8e01fb1a2c730e723398c513093cdc2c8"
NET="nginx-routing-check-net"
STUB="nginx-routing-check-stub"
DEAD_STUB="nginx-routing-check-dead-stub"
PROXY="nginx-routing-check-proxy"
PORT="${NGINX_ROUTING_CHECK_PORT:-8097}"
WORK="$(mktemp -d)"
# A backend path the stub drops, and the client address a request to it names
# in every forwarding header (RFC 5737 documentation range).
UPSTREAM_FAILS_PATH="/api/routing-check-upstream-fails"
CLIENT_SUPPLIED_ADDRESS="198.51.100.77"

# Paths that MUST reach the backend. Adding a backend route to nginx.conf
# without adding it here leaves it uncovered; adding it here without wiring
# nginx fails this check.
BACKEND_PATHS=(
    "POST /mcp"                                       # MCP JSON-RPC (the regression)
    "GET /api/user/export"                            # the athlete's data export (its own location)
    "GET /mcp/tools"                                  # MCP tool discovery
    "GET /.well-known/oauth-protected-resource"       # MCP client OAuth discovery
    "GET /.well-known/oauth-protected-resource/mcp"   # RFC 9728 path-suffixed form (claude.ai)
    "GET /.well-known/oauth-authorization-server"
    "GET /.well-known/oauth-protected-resource/a2a"   # the document an A2A 401 names
    "GET /.well-known/agent-card.json"                # A2A
    "POST /a2a/jsonrpc"                               # A2A JSON-RPC binding (SSE, its own location)
    "POST /a2a/message:send"                          # A2A HTTP+JSON binding
    "POST /a2a/message:stream"                        # SSE, its own location
    "GET /a2a/tasks/t1"
    "GET /a2a/tasks/t1:subscribe"                     # SSE, its own location
    "POST /oauth2/register"                           # RFC 7591 dynamic client registration
    "POST /oauth2/token"                              # OAuth token endpoint (oauth2 family)
    "GET /oauth2/authorize"
    "GET /oauth2/login"                               # hosted sign-in page the web app opens (carnet#787)
    "POST /oauth2/login"
    "GET /api/health"
    "POST /oauth/token"
    "GET /admin/x"
    "GET /a2a/x"
    "GET /providers/x"
    "GET /providers/signin?token=t"                   # hosted credential sign-in a reconnect link opens (carnet#1207)
    "GET /providers/signin/success"
    "GET /providers/sciotte/login?token=t"            # the same page at the path links sent before carnet#1207 carry
    "GET /r/abc"
    "GET /ws"                                         # WebSocket proxy block
    "POST /webhooks/garmin/t/activities"              # Garmin push block (larger body cap)
)

# Paths that MUST be served by the SPA. Guards against an over-broad
# alternation swallowing app routes (e.g. a bare `mcp` matching /mcpanything).
SPA_PATHS=(
    "GET /"
    "GET /dashboard"
    "GET /dashboard/status"                           # the backend mounts nothing under /dashboard
    "GET /tenants"                                    # nor at the bare /tenants
    "GET /mcpanything"
    "GET /index.html"
    "GET /auth/callback"                              # first-party sign-in return leg (carnet#787)
    "GET /auth/callback?code=c&state=s"
    "GET /login"
    "GET /signup?code=SIGNUPCODE12"
    "GET /register?code=SIGNUPCODE12"
    "GET /forgot-password"
    "GET /groups/join/ABCD2345"
    "GET /docs"                                       # not a route, and not a scanner path either
    "GET /agents"
    "GET /queue"                                      # only /q and /q/... are refused
    "GET /vendors"
)

# Scanner paths MUST be nginx's own 404: neither the SPA shell with a 200 nor a
# request that wakes the API.
SCANNER_PATHS=(
    "GET /.env"
    "GET /%2eenv"
    "GET /.git/config"
    "GET /static/.git/HEAD"
    "GET /.aws/credentials"
    "GET /actuator"
    "GET /actuator/env"
    "GET /ACTUATOR/heapdump"
    "GET /atmosphere"
    "GET /atmosphere/admin/agents"
    "POST /atmosphere.AgentService/Run"
    "POST /grpc.health.v1.Health/Check"
    "GET /q/health/ready"
    "GET /v1/models"
    "GET /v3/api-docs"
    "GET /swagger-ui.html/x"
    "GET /swagger-ui/index.html"
    "GET /openapi.json"
    "GET /asset-manifest.json"
    "GET /sitemap.xml"
    "GET /config.js"
    "GET /index.js.map"
    "GET /phpmyadmin/"
    "GET /wp-login.php"
    "GET /backup.sql"
    "GET /computeMetadata/v1/project/project-id"
    "GET /internal/admin/agents"
)

cleanup() {
    docker rm -f "$STUB" "$DEAD_STUB" "$PROXY" >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$WORK" || true
}
trap cleanup EXIT

echo "==== nginx routing check ===="

# Substitute the template vars the Docker entrypoint would normally fill, and
# swap the public resolver for Docker's embedded DNS so container names resolve.
sed -e 's|${BACKEND_URL}|http://'"$STUB"':80|g' \
    -e 's|${FIREBASE_PROJECT_ID}|routing-check|g' \
    -e 's|resolver 169.254.169.254 8.8.8.8 ipv6=off valid=300s;|resolver 127.0.0.11 ipv6=off valid=10s;|g' \
    "$NGINX_CONF" > "$WORK/nginx.conf"

mkdir -p "$WORK/www"
echo '<!doctype html><html>SPA-INDEX</html>' > "$WORK/www/index.html"
mkdir -p "$WORK/www/assets"
echo 'export const ASSET_SERVED = 1;' > "$WORK/www/assets/present-Ab12Cd34.js"
# The stub answers every path, except one it drops without a response (444),
# which makes nginx log an upstream error for the log check at the end. It
# takes a body of any size, so a body cap the check meets is the proxy's. The
# body names the host the request was forwarded for and its Authorization, so
# the discovery cache check can tell whose answer a cached response is.
printf 'server {\n listen 80;\n client_max_body_size 0;\n location = %s { return 444; }\n location ~ ^/webhooks/garmin/[^/]+/upstream-fails$ { return 444; }\n location = /api/routing-check-backend-429 { add_header Retry-After 77 always; return 429 "BACKEND-429"; }\n location / { add_header Content-Type text/plain; return 200 "BACKEND-REACHED $request_method $uri host=$http_x_forwarded_host auth=$http_authorization\\n"; }\n}\n' \
    "$UPSTREAM_FAILS_PATH" > "$WORK/stub.conf"
# A second address for the stub's name that drops every request, joined at the
# end so nginx has a first address to abandon (the access-log retry check).
printf 'server {\n listen 80;\n location / { return 444; }\n}\n' > "$WORK/dead-stub.conf"
QUERY_SECRET="routing-check-code-5f1e"
# Garmin's push URL carries the webhook secret as a path segment.
PATH_SECRET="routing-check-garmin-token-9c2a"

docker network create "$NET" >/dev/null 2>&1 || true

# nginx first, while the stub's name resolves to nothing (see the header).
docker run -d --name "$PROXY" --network "$NET" -p "$PORT:8080" \
    -v "$WORK/nginx.conf:/etc/nginx/nginx.conf:ro" \
    -v "$HEADERS_CONF:/etc/nginx/security-headers.conf:ro" \
    -v "$BLOCKED_CONF:/etc/nginx/blocked-clients.conf:ro" \
    -v "$LB_CONF:/etc/nginx/load-balancer-addresses.conf:ro" \
    -v "$WORK/www:/usr/share/nginx/html:ro" "$IMAGE" >/dev/null

ready=0
for _ in $(seq 1 30); do
    if curl -s -o /dev/null "http://localhost:$PORT/" --max-time 2; then
        ready=1
        break
    fi
    # nginx exits at once on a config it cannot load; stop waiting then.
    [ "$(docker inspect -f '{{.State.Running}}' "$PROXY" 2>/dev/null || true)" = "true" ] || break
    sleep 1
done
if [ "$ready" -ne 1 ]; then
    echo "❌ nginx did not start before its upstream existed. A location that"
    echo "   resolves BACKEND_URL while nginx loads (a static proxy_pass) fails"
    echo "   here, and in production makes every backend request dial the AAAA"
    echo "   addresses resolved at startup. Use the variable form:"
    echo "     set \$backend_upstream \${BACKEND_URL}; proxy_pass \$backend_upstream\$request_uri;"
    docker logs "$PROXY" 2>&1 | tail -20 || true
    exit 1
fi

docker run -d --name "$STUB" --network "$NET" --network-alias "$STUB" \
    -v "$WORK/stub.conf:/etc/nginx/conf.d/default.conf:ro" "$IMAGE" >/dev/null

stub_ready=0
for _ in $(seq 1 30); do
    body="$(curl -s "http://localhost:$PORT/api/health" --max-time 2 || true)"
    if [[ "$body" == BACKEND-REACHED* ]]; then
        stub_ready=1
        break
    fi
    sleep 1
done
if [ "$stub_ready" -ne 1 ]; then
    echo "❌ the stub upstream never answered through nginx"
    docker logs "$PROXY" 2>&1 | tail -20 || true
    exit 1
fi

failures=0

check() {
    local spec="$1" expect="$2"
    local method="${spec%% *}" path="${spec#* }" body
    body="$(curl -s -X "$method" "http://localhost:$PORT$path" --max-time 10 | head -1)"

    case "$expect" in
        backend)
            if [[ "$body" == BACKEND-REACHED* ]]; then
                printf '  ok   %-6s %-45s -> backend\n' "$method" "$path"
            else
                printf '  FAIL %-6s %-45s -> SPA/nginx (expected backend)\n' "$method" "$path"
                failures=$((failures + 1))
            fi
            ;;
        spa)
            if [[ "$body" == BACKEND-REACHED* ]]; then
                printf '  FAIL %-6s %-45s -> backend (expected SPA)\n' "$method" "$path"
                failures=$((failures + 1))
            elif [[ "$body" == *SPA-INDEX* ]]; then
                printf '  ok   %-6s %-45s -> SPA\n' "$method" "$path"
            else
                # nginx's own answer, such as the 404 of a scanner rule.
                printf '  FAIL %-6s %-45s -> nginx (expected SPA)\n' "$method" "$path"
                failures=$((failures + 1))
            fi
            ;;
    esac
}

echo "-- must reach the backend --"
for spec in "${BACKEND_PATHS[@]}"; do check "$spec" backend; done
echo "-- must be served by the SPA --"
for spec in "${SPA_PATHS[@]}"; do check "$spec" spa; done

pass() { printf '  ok   %s\n' "$1"; }
fail() {
    printf '  FAIL %s\n' "$1"
    failures=$((failures + 1))
}
expect_status() { # <label> <actual> <expected>
    if [ "$2" = "$3" ]; then pass "$1 -> $3"; else fail "$1 -> $2 (expected $3)"; fi
}

echo "-- scanner paths are nginx's 404 --"
for spec in "${SCANNER_PATHS[@]}"; do
    status="$(curl -s -X "${spec%% *}" -o "$WORK/scanner.body" -w '%{http_code}' "http://localhost:$PORT${spec#* }" --max-time 10 || true)"
    if grep -qE 'SPA-INDEX|BACKEND-REACHED' "$WORK/scanner.body"; then status="$status with a page"; fi
    expect_status "$spec" "$status" 404
done

# What the scanner rules must never catch, read from the source and not from a
# list someone keeps: each file the web app ships, and each path it names in a
# *_PATH constant. The build's own files (sw.js, manifest.webmanifest) are named
# here, since no build has run. An SPA route added later is covered by this.
echo "-- the web app's own files and paths are not scanner paths --"
public_files="$(cd "$REPO_ROOT/frontend/public" && find . -type f ! -name '.*' | sed 's|^\.||')"
app_paths="$(grep -rhoE "_PATH = '/[^']*'" "$REPO_ROOT/frontend/src" "$REPO_ROOT/packages" \
    --include='*.ts' --include='*.tsx' --exclude-dir=node_modules | sed "s/.*'\(.*\)'/\1/")"
own_paths="$(printf '%s\n' "$public_files" "$app_paths" /sw.js /workbox-2fbc6a65.js /manifest.webmanifest /favicon.ico | sort -u)"
own_caught=0
while IFS= read -r path; do
    status="$(curl -s -o /dev/null -w '%{http_code}' "http://localhost:$PORT$path" --max-time 10 || true)"
    [ "$status" = "200" ] || { fail "GET $path -> $status (expected 200)"; own_caught=1; }
done <<<"$own_paths"
# The success marker: a moved directory would leave nothing to ask for.
if [ "$(grep -c . <<<"$public_files")" -lt 10 ] || [ "$(grep -c . <<<"$app_paths")" -lt 5 ]; then
    fail "found too few public files or path constants; the check did not run"
elif [ "$own_caught" -eq 0 ]; then
    pass "all $(grep -c . <<<"$own_paths") are served"
fi

# A backend prefix the scanner map does not exempt would lose any route whose
# path has a dot. /mcp/ has its own 404 above, /health is the edge's.
echo "-- every proxied prefix is exempt from the scanner rules --"
while IFS= read -r prefix; do
    probe_body="$(curl -s "http://localhost:$PORT/$prefix/x/.probe.json" --max-time 10 | head -1 || true)"
    if [[ "$probe_body" == BACKEND-REACHED* ]]; then pass "/$prefix/"; else fail "/$prefix/ is judged by \$scanner_path in nginx.conf"; fi
done < <(awk '!/^#/ && /# proxied/ && $1 != "mcp" {print $1}' "$REPO_ROOT/scripts/ci/backend-route-prefixes.txt")

# Who the client is. Through the load balancer X-Forwarded-For ends in
# "client, load balancer"; straight to Cloud Run it ends in "client". Everything
# to the left is what the client sent. Each check uses addresses of its own
# (RFC 5737 and RFC 3849 documentation ranges), so no limit spent in one
# reaches another.
LB4="$(awk '$2 == "1;" && $1 !~ /:/ {print $1; exit}' "$LB_CONF")"
LB6="$(awk '$2 == "1;" && $1 ~ /:/ {print $1; exit}' "$LB_CONF")"
BLOCKED_CLIENTS="$(sed 's/#.*//' "$BLOCKED_CONF" | awk 'NF {print $1}')"
as_client() { # <x-forwarded-for> <method> <path> [curl args...]
    local xff="$1" method="$2" path="$3"
    shift 3
    curl -s -o /dev/null -w '%{http_code}' -X "$method" -H "X-Forwarded-For: $xff" "$@" \
        "http://localhost:$PORT$path" --max-time 10 || true
}
spend() { # <x-forwarded-for> <method> <path> <count>: the statuses, each with its count
    local _
    for _ in $(seq 1 "$4"); do
        as_client "$1" "$2" "$3"
        echo
    done | sort | uniq -c | awk '{printf "%s%sx%s", sep, $1, $2; sep=" "}'
}

echo "-- blocked clients --"
if [ -z "$LB4" ] || [ -z "$LB6" ]; then
    fail "no IPv4 or no IPv6 load balancer address in $LB_CONF"
fi
if [ -z "$BLOCKED_CLIENTS" ]; then
    pass "the list is empty; nothing to ask"
else
    while IFS= read -r blocked; do
        address="${blocked%%/*}"
        expect_status "$blocked through the load balancer" "$(as_client "$address, $LB4" GET /)" 403
        expect_status "$blocked straight to Cloud Run" "$(as_client "$address" GET /api/x)" 403
    done <<<"$BLOCKED_CLIENTS"
    blocked="$(head -1 <<<"$BLOCKED_CLIENTS")"
    blocked="${blocked%%/*}"
    expect_status "a blocked client over IPv6's load balancer address" "$(as_client "$blocked, $LB6" GET /)" 403
    expect_status "a blocked client forging an address to its left" "$(as_client "192.0.2.1, $blocked, $LB4" GET /)" 403
    expect_status "a blocked client forging a load balancer hop" "$(as_client "192.0.2.1, $LB4, $blocked, $LB4" GET /)" 403
    expect_status "the same straight to Cloud Run" "$(as_client "192.0.2.1, $LB4, $blocked" GET /)" 403
    expect_status "a blocked client sending a second header" \
        "$(as_client "192.0.2.1" GET / -H "X-Forwarded-For: $blocked, $LB4")" 403
    expect_status "a visitor naming a blocked address through the load balancer" "$(as_client "$blocked, 192.0.2.2, $LB4" GET /)" 200
    expect_status "a visitor naming one, and the load balancer, straight to Cloud Run" "$(as_client "$blocked, $LB4, 192.0.2.2" GET /)" 200
    expect_status "a blocked address in X-Real-IP" "$(as_client "192.0.2.2, $LB4" GET / -H "X-Real-IP: $blocked")" 200
fi
expect_status "an ordinary visitor" "$(as_client "192.0.2.3, $LB4" GET /)" 200
expect_status "an unreadable X-Forwarded-For" "$(as_client "unknown, ," GET /)" 200

burst() { # <x-forwarded-for> <path> <count>: how many were served, how many refused
    curl -s -Z --parallel-max 50 -H "X-Forwarded-For: $1" -o /dev/null -w '%{http_code}\n' \
        "http://localhost:$PORT$2?n=[1-$3]" --max-time 60 | sort | uniq -c | awk '{printf "%s%sx%s", sep, $1, $2; sep=" "}' || true
}

# nginx dates a client's first request from the machine's boot, for every limit
# but the last one it applies. Until a machine has been up for as long as a limit
# takes to earn one request back (30 s, the device login's), that client is
# admitted one request fewer. A CI runner can be younger than that.
uptime_s="$(docker exec "$PROXY" cut -d. -f1 /proc/uptime)"
if [ "$uptime_s" -lt 31 ]; then sleep $((31 - uptime_s)); fi

echo "-- request limits --"
device_login="$(for _ in 1 2; do
    for step in "POST authorization" "GET" "GET" "GET" "POST review" "POST approval/options" "POST approve-web"; do
        page="${step#* }"
        [ "$page" = "$step" ] && page=""
        as_client "198.51.100.10, $LB4" "${step%% *}" "/admin/device${page:+/$page}"
        echo
    done
done | sort | uniq -c | awk '{printf "%sx%s", $1, $2}')"
expect_status "two device logins in a row, seven requests each" "$device_login" 14x200
expect_status "and one request more" "$(as_client "198.51.100.10, $LB4" POST /admin/device/review)" 200
expect_status "the next at once is refused" "$(as_client "198.51.100.10, $LB4" POST /admin/device/approve-web)" 429
expect_status "with another forged address in front" "$(as_client "192.0.2.77, 198.51.100.10, $LB4" POST /admin/device/authorization)" 429
expect_status "and straight to Cloud Run, the same client" "$(as_client "198.51.100.10" GET /admin/device)" 429
expect_status "another client is not" "$(as_client "198.51.100.11, $LB4" POST /admin/device/approve-web)" 200
expect_status "nor one it names as its own forged hop" "$(as_client "198.51.100.10, 198.51.100.12, $LB4" POST /admin/device/approve-web)" 200
expect_status "the token poll has its own allowance" "$(spend "198.51.100.10, $LB4" POST /admin/device/token 11)" 11x200
expect_status "the refused client still reads other pages" "$(as_client "198.51.100.10, $LB4" GET /api/x)" 200
expect_status "any page under it is in the same limit" "$(as_client "198.51.100.10, $LB4" POST /admin/device/approval/options)" 429
expect_status "a path in another spelling is the same path" "$(as_client "198.51.100.10, $LB4" POST /admin//device/%61pprove-web)" 429
for path in /oauth2/register /api/auth/register /api/auth/firebase /api/auth/forgot-password; do
    expect_status "$path takes 11 at once from one client" "$(spend "198.51.100.20, $LB4" POST "$path" 12)" "11x200 1x429"
done
expect_status "a connector host pushes for forty athletes at once" "$(spend "198.51.100.22, $LB4" POST /oauth2/par 40)" 40x200
expect_status "a CORS preflight is not in the strict limits" "$(as_client "198.51.100.20, $LB4" OPTIONS /oauth2/register)" 200
# In parallel: one request is earned back every 3 s, which 22 in a row can outlast.
expect_status "/oauth2/authorize takes 21 at once from one client" "$(burst "198.51.100.21, $LB4" /oauth2/authorize 22)" "21x200 1x429"
expect_status "the web app's sign-in page and token endpoint are not in it" \
    "$(as_client "198.51.100.21, $LB4" POST /oauth2/login) $(as_client "198.51.100.21, $LB4" POST /oauth2/token)" "200 200"
# One host holds a whole IPv6 /64.
expect_status "an IPv6 client's first eleven" "$(spend "2001:db8:1:2::1, $LB6" POST /oauth2/register 11)" 11x200
expect_status "another address of its /64 shares them" "$(as_client "2001:db8:1:2:aaaa::9, $LB6" POST /oauth2/register)" 429
expect_status "and straight to Cloud Run too" "$(as_client "2001:db8:1:2:bbbb::9" POST /oauth2/register)" 429
expect_status "the load balancer's IPv6 address sent by a client is not its own" \
    "$(as_client "2001:db8:1:2::1, $LB6, 198.51.100.23" POST /oauth2/register)" 200
expect_status "the next /64 does not" "$(as_client "2001:db8:1:3::1, $LB6" POST /oauth2/register)" 200
expect_status "a compressed /64" "$(spend "2001:db8::1, $LB6" POST /oauth2/register 12)" "11x200 1x429"
expect_status "the same /64 with its zeros written out" "$(as_client "2001:db8:0:0:1::, $LB6" POST /oauth2/register)" 429
expect_status "a /64 whose fourth group is zero" "$(spend "2001:db8:5::1, $LB6" POST /oauth2/register 12)" "11x200 1x429"
expect_status "the same /64 with that zero written out" "$(as_client "2001:db8:5:0:a:b:c:d, $LB6" POST /oauth2/register)" 429
expect_status "a /64 with zeros in the middle" "$(spend "2001:0:0:5::7, $LB6" POST /oauth2/register 12)" "11x200 1x429"
expect_status "the same /64 with those zeros compressed" "$(as_client "2001::5:7:7:7:7, $LB6" POST /oauth2/register)" 429
expect_status "a wider neighbour of it" "$(as_client "2001:db9::1, $LB6" POST /oauth2/register)" 200

# The refusal itself: Retry-After, a JSON body, the security headers.
curl -s -X POST -D "$WORK/429.headers" -o "$WORK/429.body" -H "X-Forwarded-For: 198.51.100.10, $LB4" \
    "http://localhost:$PORT/admin/device/approve-web?state=$QUERY_SECRET" --max-time 10 || true
if grep -qi '^retry-after: 30' "$WORK/429.headers" && grep -qi '^content-type: application/json' "$WORK/429.headers" \
    && grep -qi '^x-content-type-options: nosniff' "$WORK/429.headers" \
    && grep -qi '^access-control-allow-origin: \*' "$WORK/429.headers" \
    && grep -qi '^access-control-expose-headers: retry-after' "$WORK/429.headers" \
    && [ "$(jq -r .error "$WORK/429.body" 2>/dev/null)" = "too_many_requests" ]; then
    pass "the 429 carries Retry-After, a JSON error, the CORS and the security headers"
else
    fail "the 429 lacks Retry-After: 30, its JSON error, the CORS or the security headers"
fi
# pierre-cli keeps polling on `slow_down` and ends the login on any other code.
burst "198.51.100.13, $LB4" /admin/device/token 30 >/dev/null
poll_error="$(curl -s -X POST -H "X-Forwarded-For: 198.51.100.13, $LB4" "http://localhost:$PORT/admin/device/token" --max-time 10 | jq -r .error 2>/dev/null || true)"
expect_status "a device poll over its limit is told to slow down" "$poll_error" slow_down
backend_429="$(curl -s -D - -H "X-Forwarded-For: 198.51.100.30, $LB4" "http://localhost:$PORT/api/routing-check-backend-429" --max-time 10 | tr -d '\r' || true)"
if grep -qi '^retry-after: 77' <<<"$backend_429" && grep -q 'BACKEND-429' <<<"$backend_429"; then
    pass "the backend's own 429 passes through as it is"
else
    fail "the backend's own 429 was replaced by the edge's"
fi

# Page loads: 230 requests at once four times over is a household opening the
# app together, and must all be served. A flood from one client is cut off, and
# another client does not notice.
expect_status "four page loads at once from one client" "$(burst "198.51.100.40, $LB4" /assets/present-Ab12Cd34.js 920)" 920x200
flood="$(burst "198.51.100.41, $LB4" /assets/present-Ab12Cd34.js 4000)"
if [[ "$flood" == *x429* && "$flood" == *x200* ]]; then pass "a flood of 4000 is cut off -> $flood"; else fail "a flood of 4000 -> $flood (expected some 429)"; fi
expect_status "another client during it" "$(as_client "198.51.100.42, $LB4" GET /)" 200
expect_status "a provider's 900 pushes at once" "$(burst "198.51.100.43, $LB4" /webhooks/garmin/t/activities 900)" 900x200

# MCP requests with no credential: on mcp.dravr.ai/mcp nginx answers any
# request without a `Bearer` or `DPoP` token with the backend's 401 and
# challenge, so the API is never woken. Anything shaped like either (valid
# or not, any case of the scheme), a CORS preflight, another host and another
# /mcp path still reach the backend.
echo "-- MCP requests with no credential --"
MCPBEAT_UA='mcpbeat/0.1 (+https://mcpbeat.com/bot/; liveness check)'
probe_401() { # <label> <method> <curl args...>
    local label="$1" method="$2" status
    shift 2
    status="$(curl -s -X "$method" "$@" -D "$WORK/probe.headers" -o "$WORK/probe.body" \
        -w '%{http_code}' -H 'Host: mcp.dravr.ai' "http://localhost:$PORT/mcp" --max-time 10 || true)"
    # The location declares its own add_header, so the security headers ride
    # only on its include of security-headers.conf.
    if [ "$status" = "401" ] \
        && grep -qF '"code":-32001' "$WORK/probe.body" \
        && ! grep -qF 'BACKEND-REACHED' "$WORK/probe.body" \
        && grep -qiF 'www-authenticate: Bearer resource_metadata="https://mcp.dravr.ai/.well-known/oauth-protected-resource/mcp", scope="fitness:read fitness:write profile:read profile:write"' "$WORK/probe.headers" \
        && grep -qi '^content-type: application/json' "$WORK/probe.headers" \
        && grep -qi '^x-content-type-options: nosniff' "$WORK/probe.headers"; then
        printf '  ok   %-6s %-45s -> nginx 401 (%s)\n' "$method" /mcp "$label"
    else
        printf '  FAIL %-6s %-45s -> %s (expected nginx 401 with the challenge and security headers, %s)\n' "$method" /mcp "$status" "$label"
        failures=$((failures + 1))
    fi
}
probe_backend() { # <label> <method> <path> <curl args...>
    local label="$1" method="$2" path="$3" body
    shift 3
    body="$(curl -s -X "$method" "$@" "http://localhost:$PORT$path" --max-time 10 | head -1)"
    if [[ "$body" == BACKEND-REACHED* ]]; then
        printf '  ok   %-6s %-45s -> backend (%s)\n' "$method" "$path" "$label"
    else
        printf '  FAIL %-6s %-45s -> nginx (expected backend, %s)\n' "$method" "$path" "$label"
        failures=$((failures + 1))
    fi
}
probe_401 "a prober, no header" POST -A "$MCPBEAT_UA"
probe_401 "a node client, no header" POST -A 'node'
probe_401 "GET, no header" GET -A 'node'
probe_401 "an empty bearer" POST -H 'Authorization: Bearer '
probe_401 "another scheme" POST -H 'Authorization: Basic dXNlcjpwYXNz'
probe_401 "a key with no scheme" POST -H 'Authorization: pk_live_abc'
probe_401 "a DPoP scheme with no token" POST -H 'Authorization: DPoP '
probe_401 "a scheme with no space" POST -H 'Authorization: Bearerx'
probe_backend "a bearer" POST /mcp -H 'Host: mcp.dravr.ai' -A "$MCPBEAT_UA" -H 'Authorization: Bearer x'
probe_backend "a lowercase bearer" POST /mcp -H 'Host: mcp.dravr.ai' -H 'Authorization: bearer x'
probe_backend "a bearer after several spaces" POST /mcp -H 'Host: mcp.dravr.ai' -H 'Authorization: Bearer   x'
probe_backend "a key-bound token" POST /mcp -H 'Host: mcp.dravr.ai' -H 'Authorization: DPoP x'
probe_backend "a lowercase dpop" POST /mcp -H 'Host: mcp.dravr.ai' -H 'Authorization: dpop x'
probe_backend "a CORS preflight" OPTIONS /mcp -H 'Host: mcp.dravr.ai' -H 'Origin: https://example.com' -H 'Access-Control-Request-Method: POST'
probe_backend "another host, no header" POST /mcp -H 'Host: app.dravr.ai'
probe_backend "another /mcp path, no header" GET /mcp/tools -H 'Host: mcp.dravr.ai'
# The answer's location is internal: a client naming it gets nginx's 404.
internal_status="$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: mcp.dravr.ai' \
    "http://localhost:$PORT/__mcp_unauthenticated_401" --max-time 10 || true)"
if [ "$internal_status" = "404" ]; then
    printf '  ok   %-6s %-45s -> 404 (internal)\n' GET /__mcp_unauthenticated_401
else
    printf '  FAIL %-6s %-45s -> %s (expected 404, the location is internal)\n' GET /__mcp_unauthenticated_401 "$internal_status"
    failures=$((failures + 1))
fi

# Paths under /mcp/ the backend does not serve get nginx's 404 and never reach
# it; /mcp/tools still does (checked above). The backend's own routes under
# /mcp/ must stay exactly /mcp/tools, or this rule would hide a new one.
echo "-- unknown paths under /mcp/ --"
for spec in "GET /mcp/owners.json" "POST /mcp/messages" "GET /mcp/.well-known/glama.json"; do
    method="${spec%% *}" path="${spec#* }"
    status="$(curl -s -X "$method" -o "$WORK/sub.body" -w '%{http_code}' -H 'Host: mcp.dravr.ai' \
        -H 'Authorization: Bearer x' "http://localhost:$PORT$path" --max-time 10 || true)"
    if [ "$status" = "404" ] && ! grep -qF 'BACKEND-REACHED' "$WORK/sub.body"; then
        printf '  ok   %-6s %-45s -> nginx 404\n' "$method" "$path"
    else
        printf '  FAIL %-6s %-45s -> %s (expected nginx 404)\n' "$method" "$path" "$status"
        failures=$((failures + 1))
    fi
done
# The scanner's exit status is checked apart from the filter, so a scan that
# fails, or finds no /mcp/ route at all, is a FAIL rather than a pass or a
# silent exit under pipefail.
if ! backend_routes="$(python3 "$REPO_ROOT/scripts/ci/backend-routes.py" routes "$REPO_ROOT")"; then
    echo "  FAIL backend-routes.py could not list the backend's routes"
    failures=$((failures + 1))
else
    mcp_subroutes="$(cut -f1 <<<"$backend_routes" | { grep '^/mcp/' || true; } | sort -u | tr '\n' ' ')"
    if [ "$mcp_subroutes" = "/mcp/tools " ]; then
        echo "  ok   the backend serves only /mcp/tools under /mcp/"
    else
        echo "  FAIL the backend serves '${mcp_subroutes}' under /mcp/; nginx 404s every path there but /mcp/tools (\$mcp_unknown_subpath in nginx.conf)"
        failures=$((failures + 1))
    fi
fi

# A dot segment in the path as sent is refused: nginx would pick the location
# by the resolved path and forward the other one. An encoded slash or dot that
# makes no such segment (a client id that is a URL) still reaches the backend.
echo "-- dot segments --"
for path in '/internal/turns/..%2f..%2fapi%2fx/run' '/internal/turns/%2e%2e/%2E%2E/api/x/run' \
    '/api/x/..%2F..%2F.well-known%2fprobe' '/api/x/%2e/y' '/assets/../api/dots' '/api/x/..'; do
    status="$(curl -s --path-as-is -o "$WORK/dots.body" -w '%{http_code}' "http://localhost:$PORT$path" --max-time 10 || true)"
    if [ "$status" = "400" ] && ! grep -qF 'BACKEND-REACHED' "$WORK/dots.body"; then
        printf '  ok   %-6s %-45s -> nginx 400\n' GET "$path"
    else
        printf '  FAIL %-6s %-45s -> %s (expected nginx 400)\n' GET "$path" "$status"
        failures=$((failures + 1))
    fi
done
for path in '/api/x/https%3A%2F%2Fclient.example%2Fmeta.json' '/api/x/a%2eb' '/api/x/..y' '/api/x?next=/../y'; do
    probe_backend "no dot segment" GET "$path" --path-as-is
done

# Discovery documents. The stub's body names the forwarded host and the
# Authorization it received, so a response nginx served from another request's
# entry shows here: the cache is per host, a request with Authorization is
# answered by the backend and never stored, and the second identical request
# is a cache HIT (asserted from the access log below, as is jwks.json never
# being cached).
echo "-- discovery cache --"
discovery_get() { # <host> <path> [curl args...]
    local host="$1" path="$2"
    shift 2
    curl -s -H "Host: $host" "$@" "http://localhost:$PORT$path" --max-time 10 | head -1 || true
}
expect_body() { # <label> <body> <substring>
    if [[ "$2" == BACKEND-REACHED*"$3"* ]]; then
        echo "  ok   $1"
    else
        echo "  FAIL $1 (got: ${2:0:120})"
        failures=$((failures + 1))
    fi
}
PRM=/.well-known/oauth-protected-resource/mcp
# Twice on one host: a MISS, then the HIT the access log is checked for.
discovery_get mcp.dravr.ai "$PRM" >/dev/null
discovery_get mcp.dravr.ai "$PRM" >/dev/null
expect_body "each host has its own discovery cache entry" "$(discovery_get app.dravr.ai "$PRM")" "host=app.dravr.ai "
# An entry with no Authorization exists first, so a request with one that
# reads it, or whose answer replaces it, shows in the body.
CARD=/.well-known/agent-card.json
DISCOVERY_BEARER="Bearer routing-check-discovery"
discovery_get mcp.dravr.ai "$CARD" >/dev/null
expect_body "a request with Authorization bypasses the cached entry" \
    "$(discovery_get mcp.dravr.ai "$CARD" -H "Authorization: $DISCOVERY_BEARER")" "auth=$DISCOVERY_BEARER"
card_after="$(discovery_get mcp.dravr.ai "$CARD")"
if [[ "$card_after" == BACKEND-REACHED* && "$card_after" != *"$DISCOVERY_BEARER"* ]]; then
    echo "  ok   the answer to a request with Authorization is never stored"
else
    echo "  FAIL a request with no Authorization was served the answer to one with it (got: ${card_after:0:120})"
    failures=$((failures + 1))
fi
# The same for a request with a Cookie, on a path of its own, whose answer the
# next request with none must not be a cache HIT of (asserted from the log).
COOKIE_DOC=/.well-known/oauth-protected-resource/a2a
discovery_get cookie.dravr.ai "$COOKIE_DOC" -H 'Cookie: session=routing-check' >/dev/null
discovery_get cookie.dravr.ai "$COOKIE_DOC" -H 'Cookie: session=routing-check' >/dev/null
for uncached_path in /.well-known/jwks.json /.well-known/did.json /.well-known/dravr-checkpoint; do
    discovery_get mcp.dravr.ai "$uncached_path" >/dev/null
    discovery_get mcp.dravr.ai "$uncached_path" >/dev/null
done

# Hashed assets: a chunk the image holds is served as JavaScript, and one it
# lacks is a 404 — never the SPA shell, which a module import of a chunk from
# the previous release would otherwise receive as text/html with a 200.
echo "-- hashed assets --"
asset_present="$(curl -s -o /dev/null -w '%{http_code} %{content_type}' "http://localhost:$PORT/assets/present-Ab12Cd34.js" --max-time 10 || true)"
if [[ "$asset_present" == "200 application/javascript"* ]]; then
    printf '  ok   %-6s %-45s -> 200 javascript\n' GET /assets/present-Ab12Cd34.js
else
    printf '  FAIL %-6s %-45s -> %s (expected 200 application/javascript)\n' GET /assets/present-Ab12Cd34.js "$asset_present"
    failures=$((failures + 1))
fi
asset_missing_status="$(curl -s -o "$WORK/asset-missing.body" -w '%{http_code}' "http://localhost:$PORT/assets/missing-Zz99Yy88.js" --max-time 10 || true)"
if [ "$asset_missing_status" = "404" ] && ! grep -qF 'SPA-INDEX' "$WORK/asset-missing.body"; then
    printf '  ok   %-6s %-45s -> 404\n' GET /assets/missing-Zz99Yy88.js
else
    printf '  FAIL %-6s %-45s -> %s (expected 404, not the SPA shell)\n' GET /assets/missing-Zz99Yy88.js "$asset_missing_status"
    failures=$((failures + 1))
fi

# The SPA frames /__/auth/iframe to read a Google sign-in result back, so the
# Firebase proxy must allow same-origin framing. The upstream does not resolve
# here; `always` headers ride on the error response all the same.
echo "-- Firebase auth pages are frameable by this origin --"
curl -s -D "$WORK/firebase-iframe.headers" -o /dev/null "http://localhost:$PORT/__/auth/iframe" --max-time 15 || true
if grep -qi '^x-frame-options: SAMEORIGIN' "$WORK/firebase-iframe.headers" \
    && grep -qi "^content-security-policy: frame-ancestors 'self'" "$WORK/firebase-iframe.headers" \
    && ! grep -qi "frame-ancestors 'none'" "$WORK/firebase-iframe.headers"; then
    printf '  ok   %-6s %-45s -> framing SAMEORIGIN\n' GET /__/auth/iframe
else
    printf '  FAIL %-6s %-45s -> framing headers wrong (expected SAMEORIGIN and frame-ancestors '"'"'self'"'"' only)\n' GET /__/auth/iframe
    failures=$((failures + 1))
fi

# A landing whose address carries a secret until the app cleans it must not
# hand that address to its first requests as their Referer: the SPA shell and
# its assets are served under Referrer-Policy strict-origin (carnet#1873).
echo "-- secret-bearing landings send only the origin as Referer --"
for path in '/signup?code=SIGNUPCODE12' '/register?code=SIGNUPCODE12' '/groups/join/ABCD2345' \
    '/auth/callback?code=c&state=s' '/assets/present-Ab12Cd34.js'; do
    policy="$(curl -s -D - -o /dev/null "http://localhost:$PORT$path" --max-time 10 \
        | tr -d '\r' | grep -i '^referrer-policy:' | sed 's/^[^:]*: *//' || true)"
    if [ "$policy" = "strict-origin" ]; then
        printf '  ok   %-6s %-45s -> Referrer-Policy strict-origin\n' GET "$path"
    else
        printf '  FAIL %-6s %-45s -> Referrer-Policy %s (expected strict-origin only)\n' GET "$path" "${policy:-absent}"
        failures=$((failures + 1))
    fi
done

# A Garmin activityDetails push is far past nginx's 1 MB default body cap; the
# Garmin block raises it, so a 4 MB push must still reach the backend.
echo "-- large Garmin push --"
head -c 4194304 /dev/zero | tr '\0' 'x' > "$WORK/large-push.json"
large_body="$(curl -s -X POST --data-binary "@$WORK/large-push.json" \
    "http://localhost:$PORT/webhooks/garmin/t/activityDetails" --max-time 20 | head -1)"
if [[ "$large_body" == BACKEND-REACHED* ]]; then
    printf '  ok   %-6s %-45s -> backend (4 MB body)\n' POST /webhooks/garmin/t/activityDetails
else
    printf '  FAIL %-6s %-45s -> refused (expected backend with a 4 MB body)\n' POST /webhooks/garmin/t/activityDetails
    failures=$((failures + 1))
fi

# ---------------------------------------------------------------------------
# Route-surface snapshot.
#
# The path checks above only cover paths someone remembered to list. This
# catches the case that actually keeps happening: a new backend route family
# lands, nobody adds it to nginx, and it silently serves index.html with a 200.
# Any change to the extracted prefix set fails here and forces a decision.
# ---------------------------------------------------------------------------

echo ""
echo "-- backend route-surface snapshot --"

SNAPSHOT="$REPO_ROOT/scripts/ci/backend-route-prefixes.txt"
if diff -u <(awk '!/^#/ && NF {print $1}' "$SNAPSHOT") \
           <(python3 "$REPO_ROOT/scripts/ci/backend-routes.py" prefixes "$REPO_ROOT") \
           > /tmp/route-surface.diff 2>&1; then
    echo "  ok   route surface unchanged"
else
    echo "  FAIL the backend's top-level path prefixes changed:"
    sed 's/^/    /' /tmp/route-surface.diff | head -20
    echo ""
    echo "  A '+' line is a NEW backend prefix. Decide whether nginx must proxy it"
    echo "  (docker/images/frontend/nginx.conf) — an unproxied prefix returns the"
    echo "  SPA shell with a 200, which looks healthy and is not. Then refresh:"
    echo "    python3 scripts/ci/backend-routes.py prefixes . > scripts/ci/backend-route-prefixes.txt"
    failures=$((failures + 1))
fi

# ---------------------------------------------------------------------------
# Upstream errors name nginx's TCP peer, never a client-supplied address.
# ---------------------------------------------------------------------------

echo ""
echo "-- upstream error log --"

curl -s -o /dev/null "http://localhost:$PORT$UPSTREAM_FAILS_PATH" --max-time 10 \
    -H "X-Forwarded-For: $CLIENT_SUPPLIED_ADDRESS" \
    -H "X-Real-IP: $CLIENT_SUPPLIED_ADDRESS" \
    -H "Forwarded: for=$CLIENT_SUPPLIED_ADDRESS" || true

if ! proxy_logs="$(docker logs "$PROXY" 2>&1)"; then
    echo "  FAIL could not read the nginx container's logs"
    failures=$((failures + 1))
elif ! upstream_error="$(grep -F "$UPSTREAM_FAILS_PATH" <<<"$proxy_logs" | grep -F '[error]' | grep -F 'client: ')"; then
    # The success marker: without the error line the leak check below proves
    # nothing, so its absence fails rather than passes.
    echo "  FAIL nginx logged no upstream error for $UPSTREAM_FAILS_PATH; the check did not run"
    printf '%s\n' "$proxy_logs" | tail -10 | sed 's/^/    /'
    failures=$((failures + 1))
elif grep -qF -- "$CLIENT_SUPPLIED_ADDRESS" <<<"$proxy_logs"; then
    echo "  FAIL a client-supplied address reached nginx's logs:"
    grep -F -- "$CLIENT_SUPPLIED_ADDRESS" <<<"$proxy_logs" | head -5 | sed 's/^/    /'
    echo "  Something rewrites \$remote_addr from a request header (realip?). The"
    echo "  error log's client field is that address, at WARN/ERROR, which is PII."
    failures=$((failures + 1))
else
    echo "  ok   upstream error logged without the client-supplied address"
    echo "       ${upstream_error:0:160}"
fi

# A refusal must not reach the error log: its line carries the raw request
# (query included) and dravr-frontend-nginx-faults alerts on every [error].
if grep -qE 'limiting requests|access forbidden' <<<"$proxy_logs"; then
    fail "nginx's error log names refused requests (limit_req_log_level, or a deny)"
elif grep -qE '"path":"/admin/device/approve-web","status":429' <<<"$proxy_logs"; then
    pass "a refusal is in the access log only"
else
    fail "no 429 in the access log; the check did not run"
fi
if grep -qE '198\.51\.100\.|2001:db8:|192\.0\.2\.' <<<"$proxy_logs"; then
    fail "a client address reached nginx's logs"
else
    pass "no client address is logged"
fi

# ---------------------------------------------------------------------------
# The access log is JSON with a severity Cloud Run stores.
# ---------------------------------------------------------------------------

echo ""
echo "-- access log severity --"

curl -s -o /dev/null "http://localhost:$PORT/oauth2/authorize?code=$QUERY_SECRET&state=$QUERY_SECRET" --max-time 10 || true
curl -s -o /dev/null -X POST -d '{}' "http://localhost:$PORT/webhooks/garmin/$PATH_SECRET/sleeps" --max-time 10 || true
# A Garmin push the upstream drops: nginx's error log would write its raw
# request line, token and all, were the Garmin location not to silence it.
curl -s -o /dev/null -X POST -d '{}' "http://localhost:$PORT/webhooks/garmin/$PATH_SECRET/upstream-fails" --max-time 10 || true

# Join a dead address under the stub's name, then ask until nginx has dialled
# it first and moved on. Docker's DNS rotates the two records and the resolver
# re-asks every 10s, so the dead one leads within a few requests.
docker run -d --name "$DEAD_STUB" --network "$NET" --network-alias "$STUB" \
    -v "$WORK/dead-stub.conf:/etc/nginx/conf.d/default.conf:ro" "$IMAGE" >/dev/null
retry_served=1
for _ in $(seq 1 40); do
    body="$(curl -s "http://localhost:$PORT/api/health?retry" --max-time 5 || true)"
    [[ "$body" == BACKEND-REACHED* ]] || retry_served=0
    proxy_log="$(docker logs "$PROXY" 2>/dev/null || true)"
    health_lines="$(grep -F '"path":"/api/health"' <<< "$proxy_log" || true)"
    if grep -qF '"severity":"WARNING"' <<< "$health_lines"; then
        break
    fi
    sleep 0.5
done

if ! access_logs="$(docker logs "$PROXY" 2>/dev/null)"; then
    echo "  FAIL could not read the nginx container's access log"
    failures=$((failures + 1))
else
    access_json="$(grep '^{' <<<"$access_logs" || true)"
    if [ -z "$access_json" ]; then
        echo "  FAIL no JSON access-log line on stdout; Cloud Run stores plain text with no severity"
        printf '%s\n' "$access_logs" | tail -5 | sed 's/^/    /'
        failures=$((failures + 1))
    elif ! bad="$(jq -c 'select((.severity|type) != "string" or (.status|type) != "number")' <<<"$access_json" 2>&1)" || [ -n "$bad" ]; then
        echo "  FAIL an access-log line is not JSON with a severity and a numeric status:"
        printf '%s\n' "$bad" | head -3 | sed 's/^/    /'
        failures=$((failures + 1))
    else
        expect_line() { # <label> <jq selector>
            if jq -e "select($2)" <<<"$access_json" >/dev/null 2>&1 && [ -n "$(jq -c "select($2)" <<<"$access_json")" ]; then
                echo "  ok   $1"
            else
                echo "  FAIL $1"
                failures=$((failures + 1))
            fi
        }
        expect_line "a proxied 200 is INFO" '.path == "/api/health" and .status == 200 and .severity == "INFO"'
        # An empty upstream is the proof that a request with no credential
        # never dialled the API.
        expect_line "a repeated discovery fetch is a cache HIT with no upstream" '.path == "/.well-known/oauth-protected-resource/mcp" and .cache == "HIT" and (.upstream == "" or .upstream == "-")'
        # Both requests with a Cookie reached the backend; neither was a HIT.
        if [ "$(jq -c 'select(.path == "/.well-known/oauth-protected-resource/a2a" and .cache == "HIT")' <<<"$access_json" | wc -l | tr -d ' ')" = "0" ] \
            && [ "$(jq -c 'select(.path == "/.well-known/oauth-protected-resource/a2a" and .cache == "BYPASS")' <<<"$access_json" | wc -l | tr -d ' ')" = "2" ]; then
            echo "  ok   a request with a Cookie bypasses the discovery cache and is never stored"
        else
            echo "  FAIL a request with a Cookie went through the discovery cache"
            failures=$((failures + 1))
        fi
        # Every line of a key or transparency document reached the backend
        # with no cache status: each has its own uncached location (the
        # signing keys, the checkpoint key's did:web, the newest checkpoint),
        # so the repeated fetch above would be a HIT were it cached, and fewer
        # than two lines would mean the check saw nothing.
        for uncached_path in /.well-known/jwks.json /.well-known/did.json /.well-known/dravr-checkpoint; do
            path_lines="$(jq -c --arg p "$uncached_path" 'select(.path == $p)' <<<"$access_json")"
            path_direct="$(jq -c 'select((.cache == "" or .cache == "-") and .upstream != "" and .upstream != "-")' <<<"$path_lines" | wc -l | tr -d ' ')"
            path_total="$(printf '%s' "$path_lines" | grep -c '^{' || true)"
            if [ "$path_total" -ge 2 ] && [ "$path_direct" = "$path_total" ]; then
                echo "  ok   $uncached_path always reaches the backend, uncached ($path_direct requests)"
            else
                echo "  FAIL $uncached_path went through the discovery cache ($path_direct of $path_total requests reached the backend uncached)"
                failures=$((failures + 1))
            fi
        done
        expect_line "an MCP request nginx answers is logged as a 401 with no upstream" '.path == "/__mcp_unauthenticated_401" and .status == 401 and (.upstream == "" or .upstream == "-")'
        expect_line "an upstream failure is ERROR" ".path == \"$UPSTREAM_FAILS_PATH\" and .status == 502 and .severity == \"ERROR\""
        expect_line "a 200 served after abandoning an address is WARNING" '.path == "/api/health" and .status == 200 and .severity == "WARNING" and (.upstream | contains(", "))'
        if [ "$retry_served" -ne 1 ]; then
            echo "  FAIL a request failed while one upstream address was dead; nginx did not retry the next"
            failures=$((failures + 1))
        fi
        if grep -qF -- "$QUERY_SECRET" <<<"$access_logs"; then
            echo "  FAIL a query string reached the access log (OAuth codes travel there)"
            failures=$((failures + 1))
        else
            echo "  ok   the query string stays out of the log"
        fi
        # stdout and stderr: the access log is the first, the error log the
        # second.
        if ! all_logs="$(docker logs "$PROXY" 2>&1)"; then
            echo "  FAIL could not read the nginx container's error log"
            failures=$((failures + 1))
        elif grep -qF -- "$PATH_SECRET" <<<"$all_logs"; then
            echo "  FAIL the Garmin push token reached nginx's logs (access or error log):"
            grep -F -- "$PATH_SECRET" <<<"$all_logs" | head -3 | sed 's/^/    /'
            failures=$((failures + 1))
        else
            echo "  ok   the Garmin push token stays out of the access and error logs"
        fi
        expect_line "a Garmin push is logged with its token redacted" '.path == "/webhooks/garmin/[redacted]/sleeps"'
        # The success marker for the error-log check above: the dropped push
        # did reach the upstream and fail, so an error line was due.
        expect_line "a Garmin push the upstream drops is a 502 with its token redacted" '.path == "/webhooks/garmin/[redacted]/upstream-fails" and .status == 502'
    fi
fi

if [ "$failures" -gt 0 ]; then
    echo ""
    echo "❌ $failures routing failure(s)."
    echo "   A backend path served by the SPA usually means it is missing from the"
    echo "   proxy alternation in docker/images/frontend/nginx.conf. Note that the"
    echo "   alternation group requires a trailing slash, so a bare path like /mcp"
    echo "   needs its own alternative. Keep the vite dev proxy and the PWA"
    echo "   navigateFallbackDenylist in frontend/vite.config.ts in sync."
    exit 1
fi

echo ""
echo "✅ nginx routing check passed (${#BACKEND_PATHS[@]} backend, ${#SPA_PATHS[@]} SPA)"

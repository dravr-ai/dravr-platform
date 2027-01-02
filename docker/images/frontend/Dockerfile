# ABOUTME: Multi-stage build for Pierre admin frontend served by nginx
# ABOUTME: Builds the Vite SPA with bun, or takes CI's prebuilt dist; serves it via Alpine's nginx

# Where the SPA comes from: `builder` runs bun in the stage below (local builds),
# `prebuilt` takes a frontend/dist built on the CI runner by
# .github/actions/frontend-dist and passed as the `prebuilt-dist` build context.
# CI uses prebuilt: building in Docker restores the bun base image and the
# node_modules layer from the registry cache on every build (86-258 MB of billed
# Artifact Registry egress), and BuildKit skips a stage nothing references.
ARG DIST_SOURCE=builder

# ---------------------------------------------------------------------------
# Build stage: install dependencies and build the Vite SPA
# ---------------------------------------------------------------------------
FROM oven/bun:1.3 AS builder

WORKDIR /app

COPY package.json bun.lock ./
# package.json names patched dependencies; bun install refuses to run without them.
COPY patches/ patches/

COPY packages/ packages/
COPY frontend/package.json frontend/package.json

RUN bun install --frozen-lockfile --filter frontend

COPY frontend/ frontend/

# Firebase configuration (public keys, baked at build time)
# VITE_API_BASE_URL is intentionally omitted — frontend uses same-origin (nginx proxy)
ARG VITE_FIREBASE_API_KEY
ARG VITE_FIREBASE_AUTH_DOMAIN
ARG VITE_FIREBASE_PROJECT_ID
ARG VITE_FIREBASE_STORAGE_BUCKET
ARG VITE_FIREBASE_MESSAGING_SENDER_ID
ARG VITE_FIREBASE_APP_ID
ENV VITE_FIREBASE_API_KEY=${VITE_FIREBASE_API_KEY}
ENV VITE_FIREBASE_AUTH_DOMAIN=${VITE_FIREBASE_AUTH_DOMAIN}
ENV VITE_FIREBASE_PROJECT_ID=${VITE_FIREBASE_PROJECT_ID}
ENV VITE_FIREBASE_STORAGE_BUCKET=${VITE_FIREBASE_STORAGE_BUCKET}
ENV VITE_FIREBASE_MESSAGING_SENDER_ID=${VITE_FIREBASE_MESSAGING_SENDER_ID}
ENV VITE_FIREBASE_APP_ID=${VITE_FIREBASE_APP_ID}

RUN cd frontend && bun run build

# The same dist, built outside Docker (DIST_SOURCE=prebuilt). The `prebuilt-dist`
# context is the frontend/dist directory itself.
FROM scratch AS prebuilt
COPY --from=prebuilt-dist . /app/frontend/dist/

FROM ${DIST_SOURCE} AS dist

# ---------------------------------------------------------------------------
# Runtime stage: serve static files with nginx
# ---------------------------------------------------------------------------
# Use the plain Alpine base + Alpine's own nginx package, NOT the official
# nginx:alpine image. The official image installs nginx from nginx.org's apk repo,
# which still ships 1.28.3-r1 (CVE-2026-9256, ngx_http_rewrite_module RCE/DoS);
# `apk upgrade` cannot move it because alpine main is a different repo source.
# Alpine 3.23 main ships the patched nginx (>= 1.28.3-r2), so installing from
# there fixes the CVE at the source instead of allowlisting it.
#
# Google's mirror of Docker Hub: Docker Hub and Amazon's public registry refuse
# the runners' shared addresses at times, and a refused base image is a failed
# deploy (carnet#2199).
FROM mirror.gcr.io/library/alpine:3.23

# Cache-bust token for the apk layer below. buildx reuses the `apk upgrade` layer
# verbatim across builds even after Alpine ships a security update, leaving patched
# base packages (e.g. openssl libssl3/libcrypto3) stale. Bump this date whenever
# Trivy flags a fixed Alpine CVE to force a fresh `apk upgrade` that pulls the
# patched version (e.g. CVE-2026-45447 in libssl3/libcrypto3).
# openssl 3.5.8-r0 closes CVE-2026-14456, unbounded memory growth in the QUIC
# server reachable as a denial of service. Trivy reports it against both
# libcrypto3 and libssl3 from the one source package. Gated the dev deploy on
# 2026-08-26, on the surface-convergence merge, which touched no Docker file:
# alpine 3.23.5 shipped the fix and the buildx cache was still serving 3.5.7-r0.
# pcre2 10.49-r0 closes CVE-2026-103111, an out-of-bounds write through a
# crafted regular expression. Gated the 2026-10-01 dev deploys of b0d760586
# and c480933f7, which touched no frontend Docker file, with 10.48-r0 installed.
# ca-certificates 20261020-r0 distrusts the compromised eMudhra intermediates
# (announced 2026-10-19); the 10-01 layer predates it.
# nginx 1.28.3-r8 closes nine HIGH/CRITICAL CVEs reported against 1.28.3-r7
# (CVE-2026-121810, CVE-2026-123007 among them). Gated the 2026-11-19 dev deploy
# of c49e540cc, which touched no frontend Docker file.
# libxml2 2.13.9-r2 closes seven HIGH CVEs reported against 2.13.9-r1
# (CVE-2026-11979, CVE-2026-86138, CVE-2026-86139, CVE-2026-86140,
# CVE-2026-86142, CVE-2026-86143, CVE-2026-86144), code execution and buffer
# overflows among them. Gated the 2026-11-28 dev deploy of b376f1f7e, which
# touched no frontend Docker file.
# openssl 3.5.10-r0 closes CVE-2026-107494 and CVE-2026-124709, two QUIC
# denials of service (unbounded frame queueing, a stream-handling memory leak)
# that Trivy reports against libcrypto3 and libssl3 3.5.9-r1. Gated the
# 2026-12-02 dev deploys of 207825e83 and 2c614e217, which touched no frontend
# Docker file.
# busybox 1.37.0-r32 closes CVE-2026-38754, a HIGH heap overflow in
# ifsbreakup() that Trivy reports against busybox, busybox-binsh and ssl_client
# 1.37.0-r31. Gated the 2026-12-17 dev deploy of 786c1acc1, which touched no
# frontend Docker file.
ARG APK_SECURITY_EPOCH=2026-12-17

# nginx (patched, fixes CVE-2026-9256) + gettext for envsubst (the official nginx
# image bundled envsubst; plain alpine does not). apk upgrade patches the rest of
# the base (zlib/libpng/etc.) to current 3.23 versions.
RUN echo "apk security epoch: ${APK_SECURITY_EPOCH}" && \
    apk upgrade --no-cache && \
    apk add --no-cache nginx gettext && \
    rm -rf /var/cache/apk/* && \
    # Stream nginx logs to the container stdout/stderr (Cloud Run captures them) —
    # mirrors what the official nginx image did via symlinks.
    mkdir -p /var/log/nginx && \
    ln -sf /dev/stdout /var/log/nginx/access.log && \
    ln -sf /dev/stderr /var/log/nginx/error.log

# Copy built assets from the dist stage. --link on every COPY below keeps
# each layer independent of the apk layer above, so a CI build whose cache holds
# that layer pushes it by reference instead of downloading it from the registry.
# Only metadata may follow: a RUN or WORKDIR here would mount the apk layer and
# pull it back out of the cache.
COPY --link --from=dist /app/frontend/dist /usr/share/nginx/html

# Copy nginx config template (envsubst injects BACKEND_URL at startup)
COPY --link docker/images/frontend/nginx.conf /etc/nginx/nginx.conf.template

# Shared security-header snippet `include`d per-location by the config above.
# No env vars, so it is copied verbatim (not run through envsubst).
COPY --link docker/images/frontend/security-headers.conf /etc/nginx/security-headers.conf

# The address lists nginx.conf includes: the clients it refuses, and the load
# balancer's own addresses it reads past to find a client. Copied verbatim too.
COPY --link docker/images/frontend/blocked-clients.conf docker/images/frontend/load-balancer-addresses.conf /etc/nginx/

EXPOSE 8080

# Substitute BACKEND_URL and FIREBASE_PROJECT_ID into nginx config at runtime, then start nginx
CMD ["/bin/sh", "-c", "envsubst '${BACKEND_URL} ${FIREBASE_PROJECT_ID}' < /etc/nginx/nginx.conf.template > /etc/nginx/nginx.conf && nginx -g 'daemon off;'"]

# ABOUTME: Self-hosted Overpass API image for route discovery: osm-3s with a Canada trail-only database baked in
# ABOUTME: Stages build osm-3s, import the filtered extract, and run dispatcher + fcgiwrap + nginx on $PORT
#
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Self-hosted Overpass API for route discovery (carnet#1940).
#
# The stock Overpass server (drolbr's osm-3s release) answering the same
# /api/interpreter POST the public instances answer, so dravr-arpenteur's
# queries and parser need no change. Its database is baked into the image and
# holds only what arpenteur's discovery queries read (overpass-filter.txt):
# Canada, from the openstreetmap.fr extract (Geofabrik as fallback), rebuilt
# weekly by .github/workflows/publish-overpass-image.yml.
#
# Stages:
#   build   compiles osm-3s
#   data    imports the filtered extract (trails.osm.pbf) into the DB
#   runtime dispatcher + fcgiwrap + nginx on $PORT
#
# The build context must hold trails.osm.pbf and build-report.txt, written by
# publish-overpass-image.yml's download and filter steps.

ARG DEBIAN_IMAGE=debian:trixie-slim

FROM --platform=linux/amd64 ${DEBIAN_IMAGE} AS build
ARG OSM3S_VERSION=0.7.62.11
# The release tarball's digest, checked before it is built: a version bump
# changes both lines together.
ARG OSM3S_SHA256=ff9ab837034c25a1956ff638e9af66a7f36f6cbaffc97d71429d1aa8b0a929ba
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl g++ make expat libexpat1-dev zlib1g-dev liblz4-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
RUN curl -fsSL "https://dev.overpass-api.de/releases/osm-3s_v${OSM3S_VERSION}.tar.gz" -o osm3s.tar.gz \
    && echo "${OSM3S_SHA256}  osm3s.tar.gz" | sha256sum --check --strict - \
    && tar xzf osm3s.tar.gz --strip-components=1 \
    && ./configure --prefix=/opt/osm3s --enable-lz4 CXXFLAGS="-O2" \
    && make -j"$(nproc)" install \
    && rm -rf /src

FROM --platform=linux/amd64 ${DEBIAN_IMAGE} AS data
# trails.osm.pbf is the extract already filtered to what arpenteur queries
# (overpass-filter.txt); publish-overpass-image.yml downloads and filters it on
# the runner, where each step is timed, and puts it in this build context. Its
# content is this stage's cache key: the same data replays the cached database.
RUN apt-get update && apt-get install -y --no-install-recommends \
        osmium-tool expat zlib1g liblz4-1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /opt/osm3s /opt/osm3s
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
COPY trails.osm.pbf build-report.txt /work/
WORKDIR /work
RUN mkdir -p /db \
    && start=$(date +%s) \
    && osmium cat trails.osm.pbf -f osm -o - \
       | /opt/osm3s/bin/update_database --db-dir=/db/ \
            --compression-method=lz4 --map-compression-method=lz4 \
    && echo "import_seconds=$(( $(date +%s) - start ))" | tee -a build-report.txt \
    && echo "db_bytes=$(du -sb /db | cut -f1)" | tee -a build-report.txt \
    && mv build-report.txt /db/build-report.txt \
    && rm -f trails.osm.pbf

FROM --platform=linux/amd64 ${DEBIAN_IMAGE} AS runtime
# Bumping the epoch busts the layer cache so apt-get upgrade reads today's
# Debian security archive; the trivy gate refuses an image carrying a fixed HIGH.
# 2026-12-12: glibc +deb13u6 (CVE-2026-136270) and openssl 3.5.10-1~deb13u1
# (CVE-2026-107494, CVE-2026-124709), all HIGH; the server image took openssl
# on 2026-12-04 and glibc on 2026-12-09.
# 2026-12-16: shadow 1:4.17.5-0+deb13u1 (CVE-2026-150246, HIGH; passwd,
# login.defs), with the server image.
ARG APT_SECURITY_EPOCH=2026-12-16
RUN echo "apt epoch ${APT_SECURITY_EPOCH}" \
    && apt-get update && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends \
        expat zlib1g liblz4-1 nginx fcgiwrap \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 overpass \
    && useradd --system --uid 10001 --gid overpass --home-dir /db --shell /usr/sbin/nologin overpass
COPY --from=build /opt/osm3s /opt/osm3s
COPY --from=data --chown=overpass:overpass /db /db
COPY nginx.conf /etc/overpass/nginx.conf
COPY --chmod=0755 entrypoint.sh /usr/local/bin/overpass-entrypoint
USER overpass
ENV PORT=8080
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/overpass-entrypoint"]

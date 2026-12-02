#!/usr/bin/env bash
# ABOUTME: Entrypoint of the self-hosted Overpass image: starts the dispatcher, fcgiwrap and nginx
# ABOUTME: Exits as soon as any of the three exits, so Cloud Run replaces a half-dead instance
#
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Starts the Overpass dispatcher, fcgiwrap and nginx, and exits as soon as any
# of the three exits, so Cloud Run replaces the instance instead of serving
# from a half-dead one.
set -euo pipefail

DB_DIR=/db/
PORT="${PORT:-8080}"

# A previous run in the same filesystem can leave the dispatcher's socket.
rm -f "${DB_DIR}"osm3s_* /dev/shm/osm3s_* 2>/dev/null || true

# --space bounds the memory every running query may reserve together; it has to
# leave room for nginx and the page cache inside the instance's memory limit.
/opt/osm3s/bin/dispatcher --osm-base --db-dir="${DB_DIR}" \
    --space="${OVERPASS_SPACE_BYTES:-1073741824}" --time=1000 \
    --allow-duplicate-queries=yes &

for _ in $(seq 1 100); do
    [ -S "${DB_DIR}osm3s_osm_base" ] && break
    sleep 0.05
done

fcgiwrap -c "${FCGI_CHILDREN:-4}" -s unix:/tmp/fcgiwrap.sock &

sed "s/PORT_PLACEHOLDER/${PORT}/" /etc/overpass/nginx.conf > /tmp/nginx.conf
nginx -e stderr -c /tmp/nginx.conf -g 'daemon off;' &

wait -n || true
echo "overpass: a process exited, stopping the instance" >&2
exit 1

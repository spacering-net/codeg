#!/bin/sh
# Puts the demo computer back to its seeded state (conversations, the sample
# project, devices added with the token). Run on the node: ./reset.sh
set -eu
cd "$(dirname "$0")"
IMAGE=ghcr.io/spacering-net/codeg:0.59.0
# A broken archive must not cost the current state: check it before wiping.
gzip -t snapshot/data.tgz
tar -tzf snapshot/data.tgz >/dev/null
docker compose stop codeg
docker run --rm -v codeg-demo_data:/data -v "$PWD/snapshot:/snapshot:ro" \
  --entrypoint sh "$IMAGE" -c 'rm -rf /data/* /data/.[!.]* 2>/dev/null; tar -xzf /snapshot/data.tgz -C /data'
# A fresh container too: nothing written outside /data survives a reset.
docker compose up -d --force-recreate codeg
docker network connect codeg-demo codeg-relay-caddy-1 2>/dev/null || true
echo "reset done"

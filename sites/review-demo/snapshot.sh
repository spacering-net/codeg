#!/bin/sh
# Saves the demo computer's data as the state ./reset.sh goes back to.
set -eu
cd "$(dirname "$0")"
mkdir -p snapshot
docker compose stop codeg
docker run --rm -v codeg-demo_data:/data:ro -v "$PWD/snapshot:/snapshot" \
  --entrypoint sh ghcr.io/spacering-net/codeg:0.60.0 -c 'tar -czf /snapshot/data.tgz -C /data .'
docker compose start codeg
ls -la snapshot

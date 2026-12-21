#!/bin/sh
# Recreates the demo computer from scratch: an empty data volume with the
# sample project (as a git repository), then starts codeg-server. The agent,
# the disabled built-in agents and the sample conversations are set up over
# the API afterwards (scripts/setup.py), then ./snapshot.sh saves the result
# for ./reset.sh. Run on the node.
set -eu
cd "$(dirname "$0")"
IMAGE=ghcr.io/spacering-net/codeg:0.57.0
docker compose rm -sf codeg
docker volume rm codeg-demo_data 2>/dev/null || true
docker volume create codeg-demo_data >/dev/null
docker run --rm -v codeg-demo_data:/data -v "$PWD/seed:/seed:ro" --entrypoint sh "$IMAGE" -c '
  mkdir -p /data/projects /data/home
  cp -r /seed/todo-app /data/projects/
  cd /data/projects/todo-app
  git init -q -b main
  git -c user.name=Demo -c user.email=demo@codeg.app add -A
  git -c user.name=Demo -c user.email=demo@codeg.app commit -qm "Start the todo app"
'
docker compose up -d codeg
docker network connect codeg-demo codeg-relay-caddy-1 2>/dev/null || true
echo "init done"

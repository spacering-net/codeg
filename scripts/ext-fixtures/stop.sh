#!/usr/bin/env bash
# Stops what start.sh started (README.md): each service's whole process group
# (TERM, then KILL after 10 s), then any process still running from the
# server's data or home directory (extension and MCP processes that left
# the group).
#
#   scripts/ext-fixtures/stop.sh
#
# Environment: E2E_ROOT (default /Users/xggz/work/ext-e2e).
set -uo pipefail

E2E_ROOT="${E2E_ROOT:-/Users/xggz/work/ext-e2e}"
RUN="$E2E_ROOT/run"

say() { printf '%s\n' "$*" >&2; }

alive() { kill -0 "$1" 2>/dev/null; }

# codeg-server first: it ends its agents and extensions itself when it can.
for name in codeg-server srn fixtures-http fake-npm fake-github; do
  pidfile="$RUN/$name.pid"
  [ -f "$pidfile" ] || continue
  pid="$(cat "$pidfile" 2>/dev/null || true)"
  rm -f "$pidfile"
  case "$pid" in
    ''|*[!0-9]*) continue ;;
  esac
  if ! alive "$pid"; then
    say "$name (pid $pid) was not running"
    continue
  fi
  # start.sh made each service the leader of its own session and group
  kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null
  i=0
  while alive "$pid" && [ "$i" -lt 20 ]; do
    sleep 0.5
    i=$((i + 1))
  done
  if alive "$pid"; then
    say "$name (pid $pid) did not stop: KILL"
    kill -KILL -- "-$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null
  else
    say "stopped $name (pid $pid)"
  fi
done

# Whatever still runs from the server's data or home directory (an
# extension's process, its MCP server, an agent started in a test folder);
# not, say, a `tail -f` of a log.
left="$(pgrep -f -- "$E2E_ROOT/(data|home)/" 2>/dev/null | grep -v "^$$\$" || true)"
if [ -n "$left" ]; then
  say "ending processes still running from $E2E_ROOT:"
  for pid in $left; do
    say "  $pid $(ps -p "$pid" -o command= 2>/dev/null | cut -c1-160)"
    kill -TERM "$pid" 2>/dev/null || true
  done
  sleep 2
  for pid in $left; do
    alive "$pid" && kill -KILL "$pid" 2>/dev/null || true
  done
fi
exit 0

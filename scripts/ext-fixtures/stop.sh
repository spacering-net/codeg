#!/usr/bin/env bash
# Stops what start.sh started (README.md): each service's whole process group
# (TERM, then KILL after 10 s). A group is signalled only while its leader
# is still the process start.sh started (same start time).
#
#   scripts/ext-fixtures/stop.sh [--sweep]
#
# Afterwards it lists processes whose command line still mentions the
# server's data or home directory (an extension's process or MCP server that
# left the group, an agent started in a test folder); --sweep also ends them.
# Check the list first: an editor with a file of those directories open shows
# up there too.
#
# Environment: E2E_ROOT (default /Users/xggz/work/ext-e2e).
set -uo pipefail

E2E_ROOT="${E2E_ROOT:-/Users/xggz/work/ext-e2e}"
case "$E2E_ROOT" in
  /*) ;;
  *) E2E_ROOT="$PWD/$E2E_ROOT" ;;
esac
# the physical path, as start.sh recorded it
if [ -d "$E2E_ROOT" ]; then E2E_ROOT="$(cd -P "$E2E_ROOT" && pwd -P)"; fi
RUN="$E2E_ROOT/run"
SWEEP=0
case "${1:-}" in
  '') ;;
  --sweep) SWEEP=1 ;;
  *) echo "usage: stop.sh [--sweep]" >&2; exit 2 ;;
esac

say() { printf '%s\n' "$*" >&2; }
group_alive() { kill -0 -- "-$1" 2>/dev/null; }

# codeg-server first: it ends its agents and extensions itself when it can.
for name in codeg-server srn fixtures-http fake-npm fake-github; do
  pidfile="$RUN/$name.pid"
  startfile="$RUN/$name.start"
  [ -f "$pidfile" ] || continue
  pid="$(cat "$pidfile" 2>/dev/null || true)"
  recorded="$(cat "$startfile" 2>/dev/null || true)"
  rm -f "$pidfile" "$startfile"
  case "$pid" in
    ''|*[!0-9]*) continue ;;
  esac
  current="$(ps -p "$pid" -o lstart= 2>/dev/null || true)"
  if [ -z "$current" ]; then
    # Without its leader a group cannot be told from another one that took
    # the same id later: leave it (its members show up below).
    say "$name (pid $pid) was not running"
    continue
  fi
  if [ -z "$recorded" ] || [ "$current" != "$recorded" ]; then
    say "$name: pid $pid is now another process (started $current): left alone"
    continue
  fi
  # start.sh made each service the leader of its own session and group
  kill -TERM -- "-$pid" 2>/dev/null
  i=0
  while group_alive "$pid" && [ "$i" -lt 20 ]; do
    sleep 0.5
    i=$((i + 1))
  done
  if group_alive "$pid"; then
    if [ "$(ps -p "$pid" -o lstart= 2>/dev/null || true)" = "$recorded" ]; then
      say "$name (process group $pid) did not stop: KILL"
      kill -KILL -- "-$pid" 2>/dev/null
    else
      say "$name: its leader $pid is gone but the group still runs: left alone (see the list below)"
    fi
  else
    say "stopped $name (process group $pid)"
  fi
done

# pgrep (it leaves out itself and, on macOS, its callers) with the root
# escaped into a literal regular expression
# (bytes, LC_ALL=C: a path the locale cannot decode must not turn into an
# empty pattern; with no pattern there is no sweep)
ROOT_RE="$(printf '%s' "$E2E_ROOT" | LC_ALL=C sed 's/[][\\.*^$+?(){}|]/\\&/g')" || ROOT_RE=""
left=""
case "$ROOT_RE" in
  /?*) left="$(LC_ALL=C pgrep -f -- "$ROOT_RE/(data|home)/" 2>/dev/null | grep -v "^$$\$" || true)" ;;
  *) say "cannot make a pattern of $E2E_ROOT: no leftover check" ;;
esac
if [ -n "$left" ]; then
  if [ "$SWEEP" -eq 1 ]; then
    say "ending processes still mentioning $E2E_ROOT/data or /home:"
  else
    say "still running with $E2E_ROOT/data or /home in their command line (stop.sh --sweep ends them):"
  fi
  for pid in $left; do
    say "  $pid $(ps -p "$pid" -o command= 2>/dev/null | cut -c1-160)"
    [ "$SWEEP" -eq 1 ] && kill -TERM "$pid" 2>/dev/null
  done
  if [ "$SWEEP" -eq 1 ]; then
    sleep 2
    for pid in $left; do
      if kill -0 "$pid" 2>/dev/null; then kill -KILL "$pid" 2>/dev/null; fi
    done
  fi
fi
exit 0

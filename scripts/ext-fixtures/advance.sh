#!/usr/bin/env bash
# Makes the fake services "publish" the next version of every example
# (README.md, "Updates"): the fake GitHub moves fixtures/cp-<n> to
# fixtures/cp-<n>-next, the fake npm registry publishes its versions under
# `latest`, the index lists them. `--reset` takes it back.
#
#   scripts/ext-fixtures/advance.sh [--reset]
#
# Environment: FX_PORT_BASE (default 47310), as start.sh.
set -euo pipefail

PORT_BASE="${FX_PORT_BASE:-47310}"
ACTION=advance
case "${1:-}" in
  '') ;;
  --reset) ACTION=reset ;;
  *) echo "usage: advance.sh [--reset]" >&2; exit 2 ;;
esac

status=0
for port in $((PORT_BASE + 1)) $((PORT_BASE + 3)) $((PORT_BASE + 4)); do
  url="http://127.0.0.1:$port/_fx/$ACTION"
  if out="$(curl --noproxy '*' -sS -X POST -w '\n%{http_code}' "$url")"; then
    code="${out##*$'\n'}"
    body="${out%$'\n'*}"
    printf '%s → %s %s\n' "$url" "$code" "$body" >&2
    case "$code" in 2*) ;; *) status=1 ;; esac
  else
    printf '%s → no answer (start.sh running?)\n' "$url" >&2
    status=1
  fi
done
exit "$status"

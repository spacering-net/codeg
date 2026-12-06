#!/usr/bin/env bash
#
# The workspace's dependency direction (the workspace section of `CLAUDE.md`): the
# crates split out of codeg (`crates/`, `apps/`) sit below it, so none of them
# may reach the app's package `codeg`, the desktop runtime (`tauri*`, `wry`),
# the web server (`axum*`) or the database layer (`sea-orm*`) — except
# `codeg-db-schema`, which is the entities and migrations and so needs
# sea-orm, and `codeg-history`, whose Hermes and OpenCode parsers read those
# agents' own SQLite stores through it (never codeg's database). A dependency on any of them would put that whole graph back into
# the small programs (`codeg-mcp`, `codeg-cli`, `codeg-computer-helper`).
#
# Checks the normal and build dependencies (not dev-dependencies) of every
# target platform, so a macOS- or Windows-only edge is caught on Linux too.
# Only resolves the graph: nothing is compiled.
#
# Run from anywhere; CI runs it in the Linux `crates` cell.

set -euo pipefail

cd "$(dirname "$0")/.."

# `cargo tree --prefix none` prints one `name vX.Y.Z (...)` per line.
forbidden='^(codeg v|tauri|wry v|axum|sea-orm)'
forbidden_with_sea_orm='^(codeg v|tauri|wry v|axum)'

status=0

check() {
  local pkg="$1"
  local pattern="$2"
  local tree hits
  tree="$(cargo tree --locked -p "$pkg" -e normal,build --target all --prefix none)"
  hits="$(grep -E "$pattern" <<<"$tree" | sort -u || true)"
  if [ -n "$hits" ]; then
    echo "::error::${pkg} depends on crates it must not reach (see the workspace section of CLAUDE.md):"
    echo "$hits"
    status=1
  else
    echo "${pkg}: ok"
  fi
}

for pkg in codeg-base codeg-protocol codeg-cli codeg-mcp codeg-computer-helper; do
  check "$pkg" "$forbidden"
done
for pkg in codeg-db-schema codeg-history; do
  check "$pkg" "$forbidden_with_sea_orm"
done

exit "$status"

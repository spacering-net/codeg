#!/usr/bin/env bash
#
# The workspace's dependency direction (the workspace section of `CLAUDE.md`).
#
# The crates split out below the app's middle layer (`crates/codeg-base`,
# `codeg-protocol`, `codeg-db-schema`, `codeg-history`), the extension
# contract beside them (`crates/codeg-extension`, which every layer above and
# `codeg-cli` use) and the programs (`apps/`) may not reach the app's package
# `codeg`, the middle-layer crates (`codeg-core` … `codeg-personal-agent`),
# the desktop runtime (`tauri*`, `wry`), the web server (`axum*`) or the
# database layer (`sea-orm*`) — except `codeg-db-schema`, which is the
# entities and migrations and so needs sea-orm, and `codeg-history`, whose
# Hermes and OpenCode parsers read those agents' own SQLite stores through it
# (never codeg's database). A dependency on any of them would put that whole
# graph back into the small programs (`codeg-mcp`, `codeg-cli`,
# `codeg-computer-helper`).
#
# The middle layer, bottom to top: codeg-core → codeg-acp → {codeg-work,
# codeg-harness} → codeg-personal-agent → codeg. Cargo refuses cycles; this
# also keeps the two crates of one level apart (work and harness do not see
# each other, personal-agent does not see harness). They may use axum and
# sea-orm, and tauri only as the optional dependency of their
# `tauri-runtime` feature: the server build (`codeg-server`, without that
# feature) must not contain tauri at all.
#
# The relay (`apps/codeg-relay`) and its protocol crate
# (`crates/codeg-relay-proto`) are released on their own and are meant to be
# movable to a repository of their own: they reach no other codeg crate. The
# protocol crate is pure (codecs, Noise, signatures), linked into the app as
# well as the relay, and stays free of any runtime: no tokio, no axum, no
# database, no tauri. The relay is a web server (axum, tokio) but has no
# database and no tauri.
#
# The push gateway (`apps/codeg-push`) is released on its own like the relay
# and reaches no other workspace package at all: it only seals tokens and
# forwards ciphertext to APNs and FCM. No database, no tauri.
#
# The Device side of the relay protocol (`crates/codeg-relay-client`) is
# linked into the mobile app (iOS, Android): it builds on the protocol crate
# (and may use `codeg-base`) and reaches no other codeg crate, no web
# server, no database and no tauri.
#
# Checks the normal and build dependencies (not dev-dependencies) of every
# target platform, so a macOS- or Windows-only edge is caught on Linux too.
# Only resolves the graph: nothing is compiled.
#
# Run from anywhere; CI runs it in the Linux `crates` cell.

set -euo pipefail

cd "$(dirname "$0")/.."

# `cargo tree --prefix none` prints one `name vX.Y.Z (...)` per line.
mid='codeg(-core|-acp|-work|-harness|-personal-agent)? v'
forbidden="^($mid|tauri|wry v|axum|sea-orm)"
forbidden_with_sea_orm="^($mid|tauri|wry v|axum)"
# Every codeg crate other than the relay's own two.
other_codeg='codeg(-(base|protocol|db-schema|history|macros|extension|core|acp|work|harness|personal-agent|mcp|cli|computer-helper|push))? v'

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

for pkg in codeg-base codeg-protocol codeg-extension codeg-macros codeg-cli codeg-mcp codeg-computer-helper; do
  check "$pkg" "$forbidden"
done
for pkg in codeg-db-schema codeg-history; do
  check "$pkg" "$forbidden_with_sea_orm"
done

# The relay and its protocol crate.
check codeg-relay-proto "^($other_codeg|tauri|wry v|axum|sea-orm|tokio)"
check codeg-relay "^($other_codeg|tauri|wry v|sea-orm)"
check codeg-relay-client "^(codeg(-(protocol|db-schema|history|macros|extension|core|acp|work|harness|personal-agent|mcp|cli|computer-helper|relay|push))? v|tauri|wry v|axum|sea-orm)"

# The push gateway: no codeg package but itself (its own line starts the
# tree), no tauri, no database.
push_tree="$(cargo tree --locked -p codeg-push -e normal,build --target all --prefix none)"
push_hits="$(grep -E '^(codeg|tauri|wry v|sea-orm)' <<<"$push_tree" | grep -v '^codeg-push v' | sort -u || true)"
if [ -n "$push_hits" ]; then
  echo "::error::codeg-push depends on crates it must not reach (see the workspace section of CLAUDE.md):"
  echo "$push_hits"
  status=1
else
  echo "codeg-push: ok"
fi

# The mobile app (`apps/codeg-mobile`, a Tauri app of its own) and its core
# (`crates/codeg-mobile-core`, the loopback proxy, free of Tauri so the
# crates cell tests it) reach no codeg crate but the relay's device side
# (`codeg-relay-client`, `codeg-relay-proto`): the app shows each computer's
# own page and never links the computer's code (nor the relay server's).
mobile_other_codeg='codeg(-(base|protocol|db-schema|history|macros|extension|core|acp|work|harness|personal-agent|mcp|cli|computer-helper|relay|push))? v'
check codeg-mobile-core "^($mobile_other_codeg|tauri|wry v|axum|sea-orm)"
check codeg-mobile "^($mobile_other_codeg|axum|sea-orm)"

# The middle layer: no edge upward or sideways. Each pattern is what the
# crate must not reach (its own line in `cargo tree` starts the tree, so the
# crate itself is never in its pattern).
check codeg-core '^codeg(-acp|-work|-harness|-personal-agent)? v'
check codeg-acp '^codeg(-work|-harness|-personal-agent)? v'
check codeg-work '^codeg(-harness|-personal-agent)? v'
check codeg-harness '^codeg(-work|-personal-agent)? v'
check codeg-personal-agent '^codeg(-harness)? v'

# The server build: no tauri anywhere in it.
server_tree="$(cargo tree --locked -p codeg --no-default-features --features server-bin -e normal,build --target all --prefix none)"
tauri_hits="$(grep -E '^(tauri|wry v)' <<<"$server_tree" | sort -u || true)"
if [ -n "$tauri_hits" ]; then
  echo "::error::the server build (codeg --no-default-features --features server-bin) contains the desktop runtime:"
  echo "$tauri_hits"
  status=1
else
  echo "codeg (server build): ok"
fi

exit "$status"

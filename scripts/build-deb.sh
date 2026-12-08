#!/usr/bin/env bash
# Build an installable codeg .deb on this machine.
#
# Written for the two distros that ship webkit2gtk 4.1 — Debian 13 (trixie) and
# Ubuntu 24.04 — because that is exactly what the bundle's dependency list says,
# and a .deb built elsewhere declares the wrong library names. On Ubuntu 22.04
# the packages below do not exist; install Debian 13 or 24.04 instead.
#
#   ./scripts/build-deb.sh            # -> src-tauri/target/release/bundle/deb/*.deb
#   sudo apt install ./src-tauri/target/release/bundle/deb/codeg_*.deb
#
# Needs ~15 GB free and a few hours of CPU on a laptop: the codeg crate is the
# expensive part, and this is what the CI workflow runs too (see
# .github/workflows/build-deb.yml), just on your own machine.

set -euo pipefail

cd "$(dirname "$0")/.."

say() { printf '\n==> %s\n' "$*"; }

# --- check the distro -------------------------------------------------------
. /etc/os-release
case "${ID:-}:${VERSION_ID:-}" in
  debian:13*|ubuntu:24.04*) ;;
  *)
    echo "unsupported: ${PRETTY_NAME:-unknown}. This needs webkit2gtk 4.1 (Debian 13 / Ubuntu 24.04)." >&2
    exit 1
    ;;
esac
say "building on ${PRETTY_NAME} for $(dpkg --print-architecture)"

# --- system packages --------------------------------------------------------
# Non-interactive: apt otherwise blocks on a needrestart prompt with no output,
# which on CI looked like a hung build.
say "installing build dependencies (asks for sudo)"
sudo -E env DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=a apt-get update -o Acquire::Retries=5
sudo -E env DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=a apt-get install -y \
  -o Dpkg::Options::=--force-confdef \
  -o Dpkg::Options::=--force-confold \
  build-essential curl git file \
  libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev libssl-dev patchelf

# --- toolchains -------------------------------------------------------------
if ! command -v cargo >/dev/null 2>&1; then
  say "installing Rust (rustup)"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
# shellcheck disable=SC1091
. "$HOME/.cargo/env"

if ! command -v node >/dev/null 2>&1; then
  say "installing Node 24 (NodeSource)"
  curl -fsSL https://deb.nodesource.com/setup_24.x | sudo -E bash -
  sudo -E apt-get install -y nodejs
fi

# package.json pins pnpm, so let corepack pick the same version CI uses.
if ! command -v pnpm >/dev/null 2>&1; then
  say "enabling pnpm via corepack"
  sudo corepack enable
fi

say "node $(node -v), pnpm $(pnpm -v), $(cargo --version)"

# --- build ------------------------------------------------------------------
say "installing JS dependencies"
pnpm install --frozen-lockfile

say "building the .deb (this is the long part)"
# createUpdaterArtifacts is off: a deb carries no updater archive, and signing
# one would demand the release signing key.
pnpm tauri build --bundles deb --config '{"bundle":{"createUpdaterArtifacts":false}}'

deb=$(ls -t src-tauri/target/release/bundle/deb/*.deb | head -1)
say "done: $deb"
dpkg-deb -f "$deb" Package Version Architecture Depends
printf '\ninstall it with:\n  sudo apt install %s\n' "$PWD/$deb"

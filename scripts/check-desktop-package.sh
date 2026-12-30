#!/usr/bin/env bash
# Installs a desktop package the way a user does, starts Codeg, and waits until
# it can be used: codeg-cli reaches it, which takes its database and its server,
# its window is on the screen, and it keeps running. Exits 0 when all of that
# holds.
#
#   CI=true scripts/check-desktop-package.sh PACKAGE OUT
#
# PACKAGE is a .deb, .rpm, .AppImage or .dmg. OUT is a folder for what the
# program printed and, after a failure, its logs, the processes and a picture
# of the screen. check-desktop-package.ps1 does the same for the Windows
# installer.
#
# The package stays installed, with what the check itself needs, so this is
# for machines that are thrown away. On Linux it needs root or sudo.
set -euo pipefail

die() {
  echo "FATAL: $*" >&2
  exit 1
}

[ $# -eq 2 ] || die "usage: CI=true $0 PACKAGE OUT"
[ -n "${CI:-}" ] || die "this installs Codeg on this machine; it is for CI"
[ -f "$1" ] || die "$1 not found"
PACKAGE="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
mkdir -p "$2"
OUT="$(cd "$2" && pwd)"
WORK="$(mktemp -d)"
MAC_APP="/Applications/codeg.app"
APP=""    # the process that is Codeg
SCREEN="" # the virtual screen's process

root() {
  if [ "$(id -u)" -eq 0 ]; then "$@"; else sudo "$@"; fi
}

apt_install() {
  root env DEBIAN_FRONTEND=noninteractive apt-get install -y "$@"
}

# Tries a command for so many seconds.
within() {
  local end=$((SECONDS + $1))
  shift
  until "$@"; do
    [ "$SECONDS" -lt "$end" ] || return 1
    sleep 1
  done
}

# ── Install ─────────────────────────────────────────────────────────────────
# Each sets CLI, and on Linux START, the command that starts Codeg.

# What the package itself asked for has to be enough, so this comes before the
# check installs anything of its own.
finds_its_libraries() {
  if ldd /usr/bin/codeg | grep 'not found'; then
    die "the package doesn't ask for every library Codeg links"
  fi
}

install_deb() {
  root apt-get update
  apt_install "$PACKAGE"
  finds_its_libraries
  apt_install xvfb x11-utils dbus procps libegl1 libgles2 libgl1-mesa-dri
  CLI=/usr/bin/codeg-cli
  START=(/usr/bin/codeg)
}

install_rpm() {
  # The package isn't signed.
  root dnf install -y --setopt=localpkg_gpgcheck=0 "$PACKAGE"
  finds_its_libraries
  root dnf install -y xorg-x11-server-Xvfb xwininfo dbus-daemon procps-ng util-linux \
    mesa-dri-drivers mesa-libEGL
  CLI=/usr/bin/codeg-cli
  START=(/usr/bin/codeg)
}

install_appimage() {
  root apt-get update
  # An AppImage leaves the graphics libraries to the system.
  apt_install xvfb x11-utils dbus procps libegl1 libgl1 libgles2 libgbm1 libgl1-mesa-dri
  cp "$PACKAGE" "$WORK/codeg.AppImage"
  chmod +x "$WORK/codeg.AppImage"
  (cd "$WORK" && ./codeg.AppImage --appimage-extract usr/bin/codeg-cli > /dev/null)
  CLI="$WORK/squashfs-root/usr/bin/codeg-cli"
  # Unpacked rather than mounted: not every machine has FUSE.
  START=("$WORK/codeg.AppImage" --appimage-extract-and-run)
}

install_dmg() {
  [ ! -e "$MAC_APP" ] || die "$MAC_APP is there already"
  mkdir "$WORK/volume"
  hdiutil attach -nobrowse -readonly -mountpoint "$WORK/volume" "$PACKAGE" > /dev/null
  ditto "$WORK/volume/codeg.app" "$MAC_APP"
  # What macOS asks before it opens an app that was downloaded.
  local verdict
  verdict="$(spctl --assess --type execute -vv "$MAC_APP" 2>&1)" || die "macOS refuses the app: $verdict"
  case "$verdict" in
    *"source=Notarized Developer ID"*) ;;
    *) die "the app isn't notarized: $verdict" ;;
  esac
  CLI="$MAC_APP/Contents/MacOS/codeg-cli"
}

# ── Start ───────────────────────────────────────────────────────────────────

start_linux() {
  export HOME="$WORK/home"
  mkdir "$HOME"
  unset XDG_DATA_HOME XDG_CONFIG_HOME XDG_CACHE_HOME
  LOGS="$HOME/.local/share/app.codeg/logs"
  # Only root may make the folder of the screens' sockets.
  root mkdir -p -m 1777 /tmp/.X11-unix
  Xvfb -displayfd 1 -screen 0 1400x1000x24 > "$WORK/display" 2> "$OUT/screen.log" &
  SCREEN=$!
  within 30 test -s "$WORK/display" || die "the virtual screen did not start"
  DISPLAY=":$(cat "$WORK/display")"
  export DISPLAY
  # A process group of its own, to end it with all it started.
  setsid dbus-run-session -- "${START[@]}" > "$OUT/app.log" 2>&1 &
  APP=$!
}

find_mac_app() {
  APP="$(pgrep -nx codeg)"
}

start_mac() {
  LOGS="$HOME/Library/Application Support/app.codeg/logs"
  # Whether the process $1 has a window on the screen; layer 0 is that of
  # ordinary windows.
  cat > "$WORK/window.swift" << 'SWIFT'
import CoreGraphics
import Foundation

let app = Int(CommandLine.arguments[1])!
let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
let shown = windows.contains {
  $0[kCGWindowOwnerPID as String] as? Int == app && $0[kCGWindowLayer as String] as? Int == 0
}
exit(shown ? 0 : 1)
SWIFT
  swiftc -o "$WORK/window" "$WORK/window.swift"
  open "$MAC_APP"
  within 60 find_mac_app || die "macOS did not start the app"
}

# ── Check ───────────────────────────────────────────────────────────────────

running() {
  kill -0 "$APP" 2> /dev/null
}

answers() {
  "$CLI" --runtime desktop status > "$OUT/status.txt" 2>&1
}

window_shown() {
  if [ "$(uname -s)" = Darwin ]; then
    "$WORK/window" "$APP"
    return
  fi
  local id
  for id in $(xwininfo -root -tree | awk '$2 == "\"Codeg\":" { print $1 }'); do
    if xwininfo -id "$id" | grep 'Map State: IsViewable' > /dev/null; then
      return 0
    fi
  done
  return 1
}

# Waits so many seconds for a command to succeed, as long as Codeg runs.
expect() {
  local end=$((SECONDS + $1)) what="$2"
  shift 2
  until "$@"; do
    running || die "Codeg ended before this: $what"
    [ "$SECONDS" -lt "$end" ] || die "this didn't happen: $what"
    sleep 2
  done
  echo "ok: $what"
}

# ── End ─────────────────────────────────────────────────────────────────────

look() {
  local file
  for file in app.log status.txt; do
    [ -s "$OUT/$file" ] || continue
    echo "── $file"
    tail -n 60 "$OUT/$file"
  done
  ps -ef > "$OUT/processes.txt"
  [ ! -d "${LOGS:-}" ] || cp -R "$LOGS" "$OUT/logs"
  if [ "$(uname -s)" = Darwin ]; then
    screencapture -x "$OUT/screen.png"
    cp -R "$HOME/Library/Logs/DiagnosticReports" "$OUT/crashes"
  elif [ -n "$SCREEN" ]; then
    case "$PACKAGE" in
      *.rpm) root dnf install -y ImageMagick > /dev/null ;;
      *) apt_install imagemagick > /dev/null ;;
    esac
    import -window root "$OUT/screen.png"
  fi
  # Written by root in a container, read by the runner's own user.
  chmod -R a+rX "$OUT"
}

finish() {
  local code=$?
  trap - EXIT
  # The rest is done as far as it can be; the exit code is known.
  set +e
  [ "$code" -eq 0 ] || look
  if [ "$(uname -s)" = Darwin ]; then
    [ -z "$APP" ] || kill "$APP"
    hdiutil detach -force "$WORK/volume" > /dev/null 2>&1
  else
    if [ -n "$APP" ]; then
      kill -TERM -- "-$APP"
      sleep 3
      kill -KILL -- "-$APP" 2> /dev/null
    fi
    [ -z "$SCREEN" ] || kill "$SCREEN"
  fi
  rm -rf "$WORK"
  exit "$code"
}
trap finish EXIT

case "$PACKAGE" in
  *.deb) install_deb ;;
  *.rpm) install_rpm ;;
  *.AppImage) install_appimage ;;
  *.dmg) install_dmg ;;
  *) die "$PACKAGE is no package this can install" ;;
esac

if [ "$(uname -s)" = Darwin ]; then start_mac; else start_linux; fi

expect 180 "codeg-cli reaches Codeg" answers
expect 60 "its window is on the screen" window_shown
sleep 20
expect 10 "it still answers after 20 seconds" answers
running || die "Codeg ended by itself"
echo "$(basename "$PACKAGE") installs and starts"

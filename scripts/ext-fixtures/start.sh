#!/usr/bin/env bash
# Starts the end-to-end environment of Codeg's extensions (plan §11.5 FX):
# the fake GitHub, the fake npm registry, the local index and archives, the
# local SRN, then a DEBUG build of codeg-server pointed at all of them with the
# debug-only address overrides (plan §11.4.1, deltas D25/D29). Everything it
# writes is under $E2E_ROOT (default /Users/xggz/work/ext-e2e). See README.md.
#
#   scripts/ext-fixtures/start.sh [--cp N] [--fresh] [--enable] [--fixtures-only]
#                                 [--no-srn] [--server-bin PATH]
#
#   --cp N           the checkpoint whose test branch fixtures/cp-N is served
#                    (default: the highest fixtures/cp-* in the examples repo)
#   --fresh          wipe the server's data, its home (when it is $E2E_ROOT/home)
#                    and the SRN state first, and seed the SRN again
#   --enable         once the server is up, turn on "Experimental: Extensions"
#                    and command-line access, and subscribe the local index
#   --fixtures-only  start the fixture services only, not codeg-server
#   --no-srn         do not start the local SRN (Codeg still gets a loopback
#                    SRN origin, so nothing goes to spacering.net)
#   --server-bin P   the codeg-server binary (default: target/debug of this
#                    checkout; must be a debug build, D29)
#
# Environment (all optional): CODEG (this checkout), EXAMPLES, SRN, SDK,
# E2E_ROOT, E2E_HOME (the server's HOME; default $E2E_ROOT/home), FX_TOKEN
# (the server's access token), FX_PORT_BASE (default 47310: GitHub API +1,
# codeload +2, npm +3, index +4, SRN +5, codeg-server +6), RUST_LOG.
#
# Stop everything with stop.sh; make the fakes publish the next version with
# advance.sh.
set -euo pipefail

say() { printf '%s\n' "$*" >&2; }
die() { say "start.sh: $*"; exit 1; }
usage() { sed -n '2,29p' "$0" | sed 's/^# \{0,1\}//'; }

# an absolute spelling of a path given relative to the caller's directory
abspath() {
  case "$1" in
    /*) printf '%s\n' "$1" ;;
    *) printf '%s\n' "$PWD/$1" ;;
  esac
}
# the physical path of an existing directory (symlinks and `..` resolved)
physdir() { (cd -P "$1" 2>/dev/null && pwd -P); }

HERE="$(cd "$(dirname "$0")" && pwd)"
CP=""
FRESH=0
ENABLE=0
FIXTURES_ONLY=0
WITH_SRN=1
SERVER_BIN=""

while [ $# -gt 0 ]; do
  case "$1" in
    --cp) CP="${2:?--cp needs a value}"; shift ;;
    --fresh) FRESH=1 ;;
    --enable) ENABLE=1 ;;
    --fixtures-only) FIXTURES_ONLY=1 ;;
    --no-srn) WITH_SRN=0 ;;
    --server-bin) SERVER_BIN="${2:?--server-bin needs a value}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

CODEG="$(abspath "${CODEG:-$HERE/../..}")"
EXAMPLES="$(abspath "${EXAMPLES:-/Users/xggz/work/codeg-extensions}")"
SRN="$(abspath "${SRN:-/Users/xggz/work/ext-srn}")"
SDK="$(abspath "${SDK:-/Users/xggz/work/codeg-extension-sdk}")"
E2E_ROOT="$(abspath "${E2E_ROOT:-/Users/xggz/work/ext-e2e}")"
PORT_BASE="${FX_PORT_BASE:-47310}"
FX_TOKEN="${FX_TOKEN:-fx-e2e-token}"

case "$PORT_BASE" in
  ''|*[!0-9]*) die "FX_PORT_BASE must be a number: $PORT_BASE" ;;
esac
GITHUB_API_PORT=$((PORT_BASE + 1))
GITHUB_CODELOAD_PORT=$((PORT_BASE + 2))
NPM_PORT=$((PORT_BASE + 3))
FIXTURES_PORT=$((PORT_BASE + 4))
SRN_PORT=$((PORT_BASE + 5))
CODEG_PORT_E2E=$((PORT_BASE + 6))

# --- checks ------------------------------------------------------------------

command -v git >/dev/null || die "git is not on PATH"
command -v node >/dev/null || die "node is not on PATH"
command -v curl >/dev/null || die "curl is not on PATH"
command -v perl >/dev/null || die "perl is not on PATH (used to start services in their own session)"
NODE_BIN="$(command -v node)"
# zlib.crc32 (22.2), node:sqlite without a flag (22.13) and TypeScript type
# stripping without a flag (22.18, 23.6): the local SRN runs .ts directly
node -e '
const [major, minor] = process.versions.node.split(".").map(Number);
const ok = major > 23 || (major === 23 && minor >= 6) || (major === 22 && minor >= 18);
process.exit(ok ? 0 : 1);
' || die "node $(node --version) is too old: 22.18+, 23.6+ or 24 (zlib.crc32, node:sqlite, type stripping)"
[ -d "$EXAMPLES/.git" ] || [ -f "$EXAMPLES/.git" ] || die "no examples repository at $EXAMPLES (set EXAMPLES)"

if [ -z "$CP" ]; then
  CP="$(git -C "$EXAMPLES" for-each-ref --format='%(refname:short)' 'refs/heads/fixtures/' \
    | sed -n 's#^fixtures/cp-\([0-9][0-9.]*\)$#\1#p' | sort -t. -k1,1n -k2,2n | tail -n 1)"
  [ -n "$CP" ] || die "the examples repository has no fixtures/cp-<n> branch (run the checkpoint preparation first)"
fi
case "$CP" in
  [0-9]*) ;;
  *) die "--cp must be a checkpoint number: $CP" ;;
esac
case "$CP" in
  *[!0-9.]*|*..*) die "--cp must be a checkpoint number: $CP" ;;
esac
FIXTURE_BRANCH="fixtures/cp-$CP"
FIXTURE_COMMIT="$(git -C "$EXAMPLES" rev-parse --verify --quiet "refs/heads/$FIXTURE_BRANCH^{commit}")" \
  || die "the examples repository has no branch $FIXTURE_BRANCH"

if [ "$FIXTURES_ONLY" -eq 0 ]; then
  SERVER_BIN="$(abspath "${SERVER_BIN:-$CODEG/src-tauri/target/debug/codeg-server}")"
  [ -x "$SERVER_BIN" ] || die "no codeg-server at $SERVER_BIN: build it first (README.md, \"Before\")"
  case "$SERVER_BIN" in
    */debug/*) ;;
    *) say "warning: $SERVER_BIN is not under a debug/ directory; a release build ignores the address overrides (D29)" ;;
  esac
  CLI_BESIDE="$(dirname "$SERVER_BIN")/codeg-cli"
  if [ ! -s "$CLI_BESIDE" ]; then
    say "warning: no codeg-cli (or an empty one) beside $SERVER_BIN: MCP servers of extensions need it (README.md)"
  fi
fi

if [ "$WITH_SRN" -eq 1 ]; then
  [ -d "$SRN/node_modules" ] \
    || die "$SRN has no node_modules: pnpm install there first, or pass --no-srn"
  [ -f "$SRN/scripts/ext-fixtures/seed.mjs" ] \
    || die "$SRN/scripts/ext-fixtures is missing: use the SRN branch with the fixtures, or pass --no-srn"
fi

# --- the end-to-end root -------------------------------------------------------

mkdir -p "$E2E_ROOT"
E2E_ROOT="$(physdir "$E2E_ROOT")" || die "cannot enter $E2E_ROOT"
REAL_HOME="$(physdir "$HOME" || printf '%s' "$HOME")"
case "$E2E_ROOT" in
  /) die "E2E_ROOT cannot be /" ;;
esac
case "$REAL_HOME/" in
  "$E2E_ROOT"/*) die "E2E_ROOT ($E2E_ROOT) is your home or holds it: give it a directory of its own" ;;
esac

RUN="$E2E_ROOT/run"
LOGS="$E2E_ROOT/logs"
DATA="$E2E_ROOT/data"
SRN_STATE="$E2E_ROOT/srn"
DIRS="$E2E_ROOT/dirs"
TMP_DIR="$E2E_ROOT/tmp"
OWN_HOME="$E2E_ROOT/home"
for managed in "$RUN" "$LOGS" "$DATA" "$SRN_STATE" "$DIRS" "$TMP_DIR" "$OWN_HOME"; do
  if [ -L "$managed" ]; then
    die "$managed is a symlink: the scripts only write and wipe real directories under $E2E_ROOT"
  fi
done

if [ -n "${E2E_HOME:-}" ]; then
  E2E_HOME="$(abspath "$E2E_HOME")"
  mkdir -p "$E2E_HOME"
  E2E_HOME="$(physdir "$E2E_HOME")" || die "cannot enter E2E_HOME"
  [ "$E2E_HOME" != "$REAL_HOME" ] || die "E2E_HOME must not be your real home: agents and Codeg would write into it"
else
  E2E_HOME="$OWN_HOME"
fi

for pidfile in "$RUN"/*.pid; do
  [ -e "$pidfile" ] || continue
  pid="$(cat "$pidfile" 2>/dev/null || true)"
  if [ -n "$pid" ] && kill -0 -- "-$pid" 2>/dev/null; then
    die "$(basename "$pidfile" .pid) of an earlier run may still be running (process group $pid): run stop.sh first"
  fi
  rm -f "$pidfile" "${pidfile%.pid}.start"
done

# Every port must be free: a listener left by another run (another E2E_ROOT)
# would otherwise answer the readiness checks for a service that failed to bind.
port_free() {
  local rc=0
  curl --noproxy '*' -s -o /dev/null --connect-timeout 1 --max-time 2 "http://127.0.0.1:$1/" || rc=$?
  [ "$rc" -eq 7 ]
}
PORTS="$GITHUB_API_PORT $GITHUB_CODELOAD_PORT $NPM_PORT $FIXTURES_PORT $SRN_PORT"
[ "$FIXTURES_ONLY" -eq 1 ] || PORTS="$PORTS $CODEG_PORT_E2E"
for port in $PORTS; do
  port_free "$port" || die "port $port is in use (another run? stop it with stop.sh and its E2E_ROOT, or set FX_PORT_BASE)"
done

if [ "$FRESH" -eq 1 ]; then
  say "wiping $DATA, $SRN_STATE"
  rm -rf "$DATA" "$SRN_STATE"
  if [ "$E2E_HOME" = "$OWN_HOME" ]; then
    say "wiping $OWN_HOME"
    rm -rf "$OWN_HOME"
  else
    say "keeping $E2E_HOME (not this run's own home)"
  fi
fi
mkdir -p "$RUN" "$LOGS" "$DATA" "$E2E_HOME" "$SRN_STATE" "$DIRS" "$TMP_DIR"

# --- test refs in the examples repository (tags, the next commit) -----------

if [ -f "$EXAMPLES/scripts/fixture-refs.mjs" ]; then
  node "$EXAMPLES/scripts/fixture-refs.mjs" --repo "$EXAMPLES" --cp "$CP" >/dev/null \
    || say "warning: fixture-refs.mjs failed: tags and the next version are unavailable"
else
  say "warning: $EXAMPLES/scripts/fixture-refs.mjs is missing: no test tags, advance.sh unavailable"
fi

# --- local directories (local-directory installs and dev links) --------------

DIRS_CP="$DIRS/cp-$CP"
rm -rf "$DIRS_CP"
mkdir -p "$DIRS_CP"
for dir in $(git -C "$EXAMPLES" ls-tree -d --name-only "$FIXTURE_BRANCH"); do
  if git -C "$EXAMPLES" cat-file -e "$FIXTURE_BRANCH:$dir/dist/codeg-extension.json" 2>/dev/null; then
    mkdir -p "$DIRS_CP/$dir"
    git -C "$EXAMPLES" archive --format=tar "$FIXTURE_BRANCH:$dir/dist" | tar -x -C "$DIRS_CP/$dir"
  fi
done

# --- services ----------------------------------------------------------------

# start_service NAME DIR CMD...: runs CMD in DIR in a session of its own (so
# stop.sh can end its whole process group), output to $LOGS/NAME.log. The pid
# and its start time (to tell it from a reused pid) go to $RUN.
start_service() {
  local name="$1" dir="$2" pid
  shift 2
  (
    cd "$dir"
    nohup perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV or die "exec: $!"' -- "$@" >>"$LOGS/$name.log" 2>&1 </dev/null &
    echo $! >"$RUN/$name.pid"
  )
  pid="$(cat "$RUN/$name.pid")"
  ps -p "$pid" -o lstart= >"$RUN/$name.start" 2>/dev/null || true
  say "started $name (pid $pid), log $LOGS/$name.log"
}

# wait_for NAME URL [CURL ARGS...]: until URL answers 2xx while NAME runs, 30 s at most.
wait_for() {
  local name="$1" url="$2" i=0 pid
  shift 2
  pid="$(cat "$RUN/$name.pid" 2>/dev/null || true)"
  while [ "$i" -lt 60 ]; do
    if [ -z "$pid" ] || ! kill -0 "$pid" 2>/dev/null; then
      die "$name exited; see $LOGS/$name.log (stop.sh stops what did start)"
    fi
    if curl --noproxy '*' -sf -o /dev/null "$@" "$url"; then
      return 0
    fi
    sleep 0.5
    i=$((i + 1))
  done
  die "$name did not answer $url within 30 s; see $LOGS/$name.log (stop.sh stops what did start)"
}

LOOP="127.0.0.1"
GITHUB_API="http://$LOOP:$GITHUB_API_PORT"
GITHUB_CODELOAD="http://$LOOP:$GITHUB_CODELOAD_PORT"
NPM_REGISTRY="http://$LOOP:$NPM_PORT"
FIXTURES="http://$LOOP:$FIXTURES_PORT"
# Also without a local SRN: a loopback origin nothing answers keeps Codeg off
# spacering.net (a debug build reads CODEG_SRN_ORIGIN; unset it means production).
SRN_ORIGIN="http://$LOOP:$SRN_PORT"
CODEG_URL_E2E="http://$LOOP:$CODEG_PORT_E2E"

start_service fake-github "$HERE" "$NODE_BIN" "$HERE/fake-github.mjs" --repo "$EXAMPLES" --cp "$CP" \
  --api-port "$GITHUB_API_PORT" --codeload-port "$GITHUB_CODELOAD_PORT"
start_service fake-npm "$HERE" "$NODE_BIN" "$HERE/fake-npm.mjs" --repo "$EXAMPLES" --cp "$CP" --port "$NPM_PORT"
start_service fixtures-http "$HERE" "$NODE_BIN" "$HERE/fixtures-http.mjs" --repo "$EXAMPLES" --cp "$CP" --port "$FIXTURES_PORT"
wait_for fake-github "$GITHUB_API/_fx/state"
wait_for fake-npm "$NPM_REGISTRY/_fx/state"
wait_for fixtures-http "$FIXTURES/_fx/state"

if [ "$WITH_SRN" -eq 1 ]; then
  # Seeded once and kept: seeding again gives the items new ids, which Codeg
  # (whose data is kept too) would take for withdrawn items. --fresh resets both.
  SEEDED_COMMIT=""
  if [ -f "$SRN_STATE/seed.json" ]; then
    SEEDED_COMMIT="$(node -e 'try { process.stdout.write(String(JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).commit ?? "")) } catch {}' "$SRN_STATE/seed.json")"
  fi
  if [ -f "$SRN_STATE/harness.sqlite" ] && [ -n "$SEEDED_COMMIT" ]; then
    [ "$SEEDED_COMMIT" = "$FIXTURE_COMMIT" ] \
      || die "the SRN state was seeded from commit $SEEDED_COMMIT, but $FIXTURE_BRANCH of $EXAMPLES is $FIXTURE_COMMIT: start with --fresh to reset Codeg and the SRN together (stop.sh stops what did start)"
    say "reusing the SRN seeded from $FIXTURE_BRANCH ($FIXTURE_COMMIT; --fresh seeds it again)"
  else
    (cd "$SRN" && "$NODE_BIN" --import ./tests/harness/register.mjs scripts/ext-fixtures/seed.mjs \
      --examples-repo "$EXAMPLES" --ref "$FIXTURE_BRANCH" --state "$SRN_STATE") >>"$LOGS/srn-seed.log" 2>&1 \
      || die "seeding the local SRN failed; see $LOGS/srn-seed.log (stop.sh stops what did start)"
  fi
  start_service srn "$SRN" "$NODE_BIN" --import ./tests/harness/register.mjs scripts/ext-fixtures/serve.mjs \
    --state "$SRN_STATE" --port "$SRN_PORT"
  wait_for srn "$SRN_ORIGIN/api/harness/v1/config"
fi

# --- the environment for CLI use ---------------------------------------------

SDK_PACK="$SDK/.pack/codeg-extension-cp$CP.tgz"
export_line() { printf 'export %s=%q\n' "$1" "$2"; }
{
  echo "# written by scripts/ext-fixtures/start.sh: source it in a shell to talk to this run."
  echo "# codeg-cli finds this run's local listener through CODEG_DATA_DIR (its discovery"
  echo "# file). Every other CODEG_* is cleared first: CODEG_URL would send it to the web API"
  echo "# (no extension routes), and inside a Codeg session CODEG_CLI_ENDPOINT_FILE (and"
  echo "# CODEG_CLI_CALLER …) would connect it to that Codeg instead of this run."
  echo 'for __fx_var in $(env | sed -n '"'"'s/^\(CODEG_[A-Za-z0-9_]*\)=.*/\1/p'"'"'); do unset "$__fx_var"; done'
  echo 'unset __fx_var'
  export_line CODEG_DATA_DIR "$DATA"
  export_line FX_CODEG_URL "$CODEG_URL_E2E"
  export_line FX_CODEG_TOKEN "$FX_TOKEN"
  export_line FX_CP "$CP"
  export_line FX_EXAMPLES "$EXAMPLES"
  export_line FX_DIRS "$DIRS_CP"
  export_line FX_GITHUB_API "$GITHUB_API"
  export_line FX_GITHUB_CODELOAD "$GITHUB_CODELOAD"
  export_line FX_NPM_REGISTRY "$NPM_REGISTRY"
  export_line FX_FIXTURES "$FIXTURES"
  export_line FX_INDEX_URL "$FIXTURES/index.json"
  export_line FX_NEGATIVE_INDEX_URL "$FIXTURES/index-negative.json"
  export_line FX_SRN_ORIGIN "$SRN_ORIGIN"
  if [ -f "$SDK_PACK" ]; then export_line CODEG_EXT_SDK_SPEC "file:$SDK_PACK"; fi
  export_line NO_PROXY '127.0.0.1,localhost,::1'
  export_line no_proxy '127.0.0.1,localhost,::1'
} >"$RUN/env.sh"

if [ "$FIXTURES_ONLY" -eq 1 ]; then
  say "fixtures up (no codeg-server); environment in $RUN/env.sh"
  exit 0
fi

# --- codeg-server ----------------------------------------------------------------

# A clean environment (codeg-server has no --help and starts on any argument:
# every variable it reads is given here, nothing is inherited).
SERVER_PATH="$(dirname "$NODE_BIN"):/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
STATIC_DIR=""
if [ -f "$CODEG/out/index.html" ]; then
  STATIC_DIR="$CODEG/out"
else
  say "warning: $CODEG/out has no build of the web interface (pnpm build): the server answers the API only"
fi
SERVER_ENV=(
  "HOME=$E2E_HOME"
  "USER=${USER:-fx}"
  "LOGNAME=${USER:-fx}"
  "SHELL=/bin/bash"
  "PATH=$SERVER_PATH"
  "LANG=en_US.UTF-8"
  "TMPDIR=$TMP_DIR/"
  "NO_PROXY=127.0.0.1,localhost,::1"
  "no_proxy=127.0.0.1,localhost,::1"
  "CODEG_DATA_DIR=$DATA"
  "CODEG_HOST=$LOOP"
  "CODEG_PORT=$CODEG_PORT_E2E"
  "CODEG_TOKEN=$FX_TOKEN"
  "CODEG_SRN_ORIGIN=$SRN_ORIGIN"
  "CODEG_EXT_GITHUB_API_BASE=$GITHUB_API"
  "CODEG_EXT_GITHUB_CODELOAD_BASE=$GITHUB_CODELOAD"
  "CODEG_EXT_NPM_REGISTRY=$NPM_REGISTRY"
  "RUST_LOG=${RUST_LOG:-info,codeg_lib::extensions=debug}"
)
if [ -n "$STATIC_DIR" ]; then SERVER_ENV+=("CODEG_STATIC_DIR=$STATIC_DIR"); fi
if [ -f "$SDK_PACK" ]; then SERVER_ENV+=("CODEG_EXT_SDK_SPEC=file:$SDK_PACK"); fi

start_service codeg-server "$E2E_HOME" env -i "${SERVER_ENV[@]}" "$SERVER_BIN"

api() {
  curl --noproxy '*' -sf -X POST -H "Authorization: Bearer $FX_TOKEN" -H 'Content-Type: application/json' \
    --data "$2" "$CODEG_URL_E2E/api/$1"
}
wait_for codeg-server "$CODEG_URL_E2E/api/get_experimental_settings" -X POST \
  -H "Authorization: Bearer $FX_TOKEN" -H 'Content-Type: application/json' --data '{}'

if [ "$ENABLE" -eq 1 ]; then
  api set_experimental_feature '{"feature":"extensions","enabled":true}' >/dev/null \
    || die "turning on Experimental: Extensions failed; see $LOGS/codeg-server.log"
  api cli_access_set_enabled '{"enabled":true}' >/dev/null \
    || say "warning: turning on command-line access failed: codeg-cli extension commands will be refused"
  subscribed=0
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if api extensions_index_add "{\"url\":\"$FIXTURES/index.json\"}" >/dev/null; then
      subscribed=1
      break
    fi
    sleep 0.5
  done
  [ "$subscribed" -eq 1 ] || say "warning: subscribing $FIXTURES/index.json failed (already subscribed?); see $LOGS/codeg-server.log"
  say "Experimental: Extensions and command-line access on; index $FIXTURES/index.json subscribed"
fi

cat >&2 <<EOF

codeg-server  $CODEG_URL_E2E   (token: $FX_TOKEN; data $DATA; HOME $E2E_HOME)
fake GitHub   API $GITHUB_API, codeload $GITHUB_CODELOAD   (branch $FIXTURE_BRANCH)
fake npm      $NPM_REGISTRY
index         $FIXTURES/index.json   (negative: $FIXTURES/index-negative.json)
local dirs    $DIRS_CP/<example>
EOF
if [ "$WITH_SRN" -eq 1 ]; then
  say "local SRN     $SRN_ORIGIN   (seed: $SRN_STATE/seed.json)"
else
  say "local SRN     none (--no-srn); Codeg's SRN origin is $SRN_ORIGIN, where nothing answers"
fi
say "logs in $LOGS; environment for the CLI in $RUN/env.sh; stop with $HERE/stop.sh"

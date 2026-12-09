#!/usr/bin/env bash
# checkpoint.sh quick|full [--cp N] [--only STEP,…] [--from STEP] [--dry-run] [--force] [-v]
#
# Compile and test the integration worktree at checkpoint N (plan §11.7 step 3).
# Run by the user, or by the integrator when the user says so. Steps:
#
#   quick: check-desktop check-server clippy-desktop clippy-server boundaries
#          tracing tsc lint sdk-typecheck examples-typecheck srn-typecheck
#          fixtures (node --test of the end-to-end fixture services; skipped
#          when scripts/ext-fixtures/test is not in the worktree)
#   full:  quick + test-desktop test-server test-server-integration test-crates
#          vitest sdk-test examples-test srn-test schema-check
#   only with --only: schema (export the four schemas, regenerate types.gen.ts)
#
# Each step writes $CP_LOGS/CP-N/<step>.log; cargo steps also write the
# structured diagnostics to <step>.json (the .log gets their rendered text).
# A failing step does not stop the run; a failed check-desktop skips the
# desktop clippy and tests, a failed check-server the server ones. The table
# at the end (also summary.tsv) says pass / fail / skip and how long; the exit
# status is 1 if a step of this run failed. Then run route-errors.py N.
#
# One run at a time: a lock on $CP_LOGS/.lock (flock through python; it is
# released when this script and everything it started have exited).
# `-j` comes from EXT_CP_JOBS; CARGO_TARGET_DIR is left alone (the worktree's
# src-tauri/target). Cargo runs without --locked: the first run after a new
# crate updates Cargo.lock (commit it). src-tauri/target/debug/incremental is
# deleted at the end.
#
# Environment: EXT_CP_JOBS (cargo -j), EXT_CP_NODE_HEAP (MB, Node heap for
# tsc), EXT_CP_DEBUGINFO (sets CARGO_PROFILE_DEV_DEBUG, e.g. line-tables-only:
# less memory, but a full rebuild if the target was built without it),
# EXT_CP_INSTALL=0 (do not run `pnpm install --frozen-lockfile` before the JS
# steps), EXT_CP_CODEG_CLI (the codeg-cli for the examples' validate test;
# inherited CODEG_* variables are cleared), EXT_CP_SCHEMA_CARGO_ARGS / EXT_CP_SCHEMA_ARGS (extra cargo arguments
# for export_schema / arguments after its `--`), and the paths of common.sh.

HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=common.sh
. "$HERE/common.sh"

# What a Codeg app exports into its terminals (CODEG_CLI, CODEG_DATA_DIR, …)
# is not this run's: tests would pick up the installed codeg-cli or the real
# data directory. Every inherited CODEG_* goes; EXT_CP_CODEG_CLI names the
# codeg-cli the examples' test validates with (skipped without one).
for name in $(env | sed -n 's/^\(CODEG_[A-Za-z0-9_]*\)=.*/\1/p'); do
  unset "$name"
done
if [ -n "${EXT_CP_CODEG_CLI:-}" ]; then
  export CODEG_CLI="$EXT_CP_CODEG_CLI"
fi

# ── the command table (CLAUDE.md, plan §11.7) ───────────────────────────────
APP_PKGS="-p codeg -p codeg-core -p codeg-acp -p codeg-work -p codeg-harness -p codeg-personal-agent"
EXT_PKG="-p codeg-extension"
CRATES_EXCLUDE="--exclude codeg --exclude codeg-core --exclude codeg-acp --exclude codeg-work --exclude codeg-harness --exclude codeg-personal-agent"
# quick: both modes over every package and target, test-utils on (plan §11.7)
DESKTOP_FEATURES="codeg/test-utils,codeg-history/test-utils,codeg-extension/test-utils"
SERVER_FEATURES="codeg/server-bin,codeg/test-utils,codeg-extension/test-utils"
# full: CLAUDE.md's test commands plus -p codeg-extension
TEST_DESKTOP_FEATURES="codeg/test-utils,codeg-extension/test-utils"
TEST_SERVER_FEATURES="codeg/server-bin"
TEST_CRATES_FEATURES="codeg-history/test-utils"
SCHEMA_DIR="src-tauri/crates/codeg-extension/schema"
TYPES_GEN="src/lib/extensions/types.gen.ts"
GEN_TYPES="scripts/ext/gen-extension-types.mjs"

QUICK_STEPS="check-desktop check-server clippy-desktop clippy-server boundaries tracing tsc lint sdk-typecheck examples-typecheck srn-typecheck fixtures"
FULL_STEPS="$QUICK_STEPS test-desktop test-server test-server-integration test-crates vitest sdk-test examples-test srn-test schema-check"
ALL_STEPS="$FULL_STEPS schema"

# Which npm script a repo's step runs: the first one its package.json has.
TYPECHECK_SCRIPTS="${EXT_CP_TYPECHECK_SCRIPTS:-typecheck check}"
TEST_SCRIPTS="${EXT_CP_TEST_SCRIPTS:-test ci}"

usage() {
  cat <<EOF
用法：checkpoint.sh quick|full [--cp N] [--only 步骤,…] [--from 步骤] [--dry-run] [--force] [-v]
      checkpoint.sh --only schema [--cp N]
      checkpoint.sh --list

  --cp N       检查点编号（默认：codeg HEAD 上的 cp/<n> 标签）
  --only a,b   只跑这几步（可以不写 quick|full）
  --from a     从这一步跑到 quick/full 的最后
  --dry-run    只打印每一步的命令（-n）
  --force      HEAD 不是检查点记录的提交也照跑
  -v           把日志同时打到终端

quick：$QUICK_STEPS
full： quick + ${FULL_STEPS#"$QUICK_STEPS" }
只能用 --only：schema
EOF
}

step_kind() {
  case "$1" in
    check-* | clippy-*) echo cargo ;;
    test-desktop | test-server | test-server-integration | test-crates) echo cargo-test ;;
    sdk-typecheck | examples-typecheck | srn-typecheck) echo js-typecheck ;;
    # fixtures: a Node test run, routed by route-errors.py like the other JS tests
    sdk-test | examples-test | srn-test | fixtures) echo js-test ;;
    tsc) echo tsc ;;
    lint) echo eslint ;;
    *) echo "$1" ;; # vitest boundaries tracing schema schema-check
  esac
}

step_repo() {
  case "$1" in
    sdk-*) echo sdk ;;
    examples-*) echo examples ;;
    srn-*) echo srn ;;
    *) echo codeg ;;
  esac
}

repo_dir() {
  case "$1" in
    sdk) echo "$SDK" ;;
    examples) echo "$EXAMPLES" ;;
    srn) echo "$SRN" ;;
    *) echo "$CODEG" ;;
  esac
}

# The check a step needs: when it failed in this run, the step is skipped.
step_dep() {
  case "$1" in
    clippy-desktop | test-desktop | test-crates) echo check-desktop ;;
    clippy-server | test-server | test-server-integration) echo check-server ;;
  esac
}

# cargo_cmd STEP: sets CMD to the step's cargo command line.
cargo_cmd() {
  local j=""
  [ -n "${EXT_CP_JOBS:-}" ] && j="-j $EXT_CP_JOBS"
  # $j, $APP_PKGS, $EXT_PKG and $CRATES_EXCLUDE are split into words on purpose.
  case "$1" in
    check-desktop) CMD=(cargo check --message-format=json $j --workspace --all-targets --features "$DESKTOP_FEATURES") ;;
    check-server) CMD=(cargo check --message-format=json $j $APP_PKGS $EXT_PKG --no-default-features --features "$SERVER_FEATURES" --all-targets) ;;
    clippy-desktop) CMD=(cargo clippy --message-format=json $j --workspace --all-targets --features "$DESKTOP_FEATURES" -- -D warnings) ;;
    clippy-server) CMD=(cargo clippy --message-format=json $j $APP_PKGS $EXT_PKG --no-default-features --features "$SERVER_FEATURES" --all-targets -- -D warnings) ;;
    test-desktop) CMD=(cargo test --message-format=json $j $APP_PKGS $EXT_PKG --features "$TEST_DESKTOP_FEATURES" --no-fail-fast) ;;
    test-server) CMD=(cargo test --message-format=json $j $APP_PKGS $EXT_PKG --no-default-features --features "$TEST_SERVER_FEATURES" --lib --bins --no-fail-fast) ;;
    test-server-integration) CMD=(cargo test --message-format=json $j $APP_PKGS $EXT_PKG --no-default-features --features "$SERVER_FEATURES" --tests --no-fail-fast) ;;
    test-crates) CMD=(cargo test --message-format=json $j --workspace $CRATES_EXCLUDE --features "$TEST_CRATES_FEATURES" --no-fail-fast) ;;
    schema)
      # shellcheck disable=SC2206
      CMD=(cargo run --message-format=json $j -p codeg-extension ${EXT_CP_SCHEMA_CARGO_ARGS:-} --example export_schema)
      # shellcheck disable=SC2206
      [ -n "${EXT_CP_SCHEMA_ARGS:-}" ] && CMD+=(-- $EXT_CP_SCHEMA_ARGS)
      ;;
  esac
}

# ── options ────────────────────────────────────────────────────────────────
MODE=""
CP=""
ONLY=""
FROM=""
FORCE=0
VERBOSE=0
while [ $# -gt 0 ]; do
  case "$1" in
    quick | full) MODE="$1" ;;
    --cp) CP="$2"; shift ;;
    --cp=*) CP="${1#--cp=}" ;;
    --only) ONLY="$ONLY,$2"; shift ;;
    --only=*) ONLY="$ONLY,${1#--only=}" ;;
    --from) FROM="$2"; shift ;;
    --from=*) FROM="${1#--from=}" ;;
    -n | --dry-run) DRY_RUN=1 ;;
    --force) FORCE=1 ;;
    -v | --verbose) VERBOSE=1 ;;
    --list) say "$ALL_STEPS" | tr ' ' '\n'; exit 0 ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; die "不认识的参数：$1" ;;
  esac
  shift
done

STEPS=""
if [ -n "$ONLY" ]; then
  wanted=" $(printf '%s' "$ONLY" | tr ',' ' ') "
  for s in $wanted; do
    in_list "$s" "$ALL_STEPS" || die "没有这一步：${s}（checkpoint.sh --list 看全部）"
  done
  for s in $ALL_STEPS; do
    in_list "$s" "$wanted" && STEPS="$STEPS $s"
  done
else
  case "$MODE" in
    quick) list="$QUICK_STEPS" ;;
    full) list="$FULL_STEPS" ;;
    *) usage >&2; die "要写 quick、full 或 --only" ;;
  esac
  if [ -n "$FROM" ]; then
    in_list "$FROM" "$list" || die "$MODE 里没有这一步：$FROM"
    started=0
    for s in $list; do
      [ "$s" = "$FROM" ] && started=1
      [ "$started" = 1 ] && STEPS="$STEPS $s"
    done
  else
    STEPS=" $list"
  fi
fi
STEPS="${STEPS# }"

if [ -z "$CP" ]; then
  CP="$(py cp-at-head --repo-dir "$CODEG")" || die "codeg 的 HEAD 上没有 cp/<n> 标签：用 --cp N 指定检查点"
fi
check_cp_id "$CP"
LOG_DIR="$CP_LOGS/CP-$CP"
TARGET_DIR="${CARGO_TARGET_DIR:-$CODEG/src-tauri/target}"
ECHO=""
[ "$VERBOSE" = 1 ] && ECHO="--echo"
[ -n "${EXT_CP_DEBUGINFO:-}" ] && export CARGO_PROFILE_DEV_DEBUG="$EXT_CP_DEBUGINFO"
: "${RUST_BACKTRACE:=short}"
: "${INSTA_UPDATE:=no}"
export RUST_BACKTRACE INSTA_UPDATE

# The checkpoint tests the recorded commit (except `schema`, which runs
# before there is a record).
HEAD_COMMIT="$(git -C "$CODEG" rev-parse HEAD 2>/dev/null)" || die "$CODEG 不是 git 仓库"
if [ "$STEPS" != "schema" ]; then
  if REC_COMMIT="$(py record-field "$CP" repos.codeg.commit)"; then
    if [ "$REC_COMMIT" != "$HEAD_COMMIT" ]; then
      if [ "$FORCE" = 1 ]; then
        warn "codeg HEAD $HEAD_COMMIT 不是 CP-$CP 记录的 ${REC_COMMIT}（--force，照跑）"
      else
        die "codeg HEAD $HEAD_COMMIT 不是 CP-$CP 记录的 ${REC_COMMIT}：checkout 记录的提交，或加 --force"
      fi
    fi
  else
    warn "没有 CP-$CP 的检查点记录（$COORD/checkpoints/CP-$CP.json），不核对提交"
  fi
fi

# ── step runners ───────────────────────────────────────────────────────────
STEP_NOTE=""
FAILED_STEPS=""
JS_READY=""
RAN_CARGO=0
FRONTEND_DIST_DONE=0
CMD=()

# logline TEXT: one line into the current step's log (printed under --dry-run).
logline() {
  if [ "$DRY_RUN" = 1 ]; then
    say "  # $1"
  else
    printf '##[cp] %s\n' "$1" >>"$LOG_DIR/$STEP.log"
  fi
}

log_header() { # LOG COMMAND-TEXT
  {
    printf '##[cp] CP-%s %s\n' "$CP" "$STEP"
    printf '##[cp] $ %s\n' "$2"
    printf '##[cp] started %s\n' "$(date '+%Y-%m-%d %H:%M:%S')"
  } >"$1"
}

ensure_frontend_dist() {
  # Tauri's build script wants frontendDist (../out) to exist; CI writes the
  # same placeholder. A real static export there is left alone.
  [ "$FRONTEND_DIST_DONE" = 1 ] && return 0
  FRONTEND_DIST_DONE=1
  if [ ! -e "$CODEG/out" ]; then
    if [ "$DRY_RUN" = 1 ]; then
      say "+ mkdir -p $(shq "$CODEG/out") && 写占位 out/index.html（Tauri 的 frontendDist）"
    else
      mkdir -p "$CODEG/out" &&
        printf '<!doctype html><html><body></body></html>\n' >"$CODEG/out/index.html" &&
        warn "写了占位的 $CODEG/out/index.html（Tauri 的 frontendDist，和 CI 一样）"
    fi
  fi
}

warn_other_cargo() {
  local pids
  pids="$(pgrep -x cargo 2>/dev/null | tr '\n' ' ')$(pgrep -x rustc 2>/dev/null | tr '\n' ' ')"
  [ -n "${pids// /}" ] && warn "已经有别的 cargo/rustc 在跑（pid ${pids% }），内存可能不够"
  return 0
}

pipe_desc() { # STEP
  printf '2>&1 | cp_tool.py cargo-filter → %s/%s.{json,log}' "CP-$CP" "$1"
}

run_cargo() { # STEP: CMD is set; output goes through cargo-filter
  local step="$1" log="$LOG_DIR/$1.log" json="$LOG_DIR/$1.json" stats="$LOG_DIR/.$1.stats" e w f
  if [ "$DRY_RUN" = 1 ]; then
    say "+ (cd $(shq "$CODEG/src-tauri") && $(quote_cmd "${CMD[@]}")) $(pipe_desc "$step")"
    return 0
  fi
  RAN_CARGO=1
  warn_other_cargo
  log_header "$log" "(cd src-tauri && $(quote_cmd "${CMD[@]}"))"
  rm -f "$stats"
  (cd "$CODEG/src-tauri" && "${CMD[@]}") 2>&1 |
    py cargo-filter --json "$json" --log "$log" --stats "$stats" $ECHO
  CODES=("${PIPESTATUS[@]}")
  local rc="${CODES[0]}"
  if [ "${CODES[1]}" != 0 ]; then
    printf '##[cp] cargo-filter 退出码 %s\n' "${CODES[1]}" >>"$log"
    rc=1
  fi
  if [ -f "$stats" ]; then
    IFS="$(printf '\t')" read -r e w f <"$stats"
    STEP_NOTE="错误 ${e:-?}，警告 ${w:-?}"
    [ "${f:-0}" != 0 ] && STEP_NOTE="${STEP_NOTE}，失败的测试 $f"
    rm -f "$stats"
  fi
  return "$rc"
}

run_logged() { # STEP DIR CMD...: plain command, output into the step's log
  local step="$1" dir="$2" log="$LOG_DIR/$1.log"
  shift 2
  if [ "$DRY_RUN" = 1 ]; then
    say "+ (cd $(shq "$dir") && $(quote_cmd "$@")) >> CP-$CP/$step.log 2>&1"
    return 0
  fi
  printf '##[cp] $ (cd %s && %s)\n' "$dir" "$(quote_cmd "$@")" >>"$log"
  if [ "$VERBOSE" = 1 ]; then
    (cd "$dir" && "$@") 2>&1 | tee -a "$log"
    return "${PIPESTATUS[0]}"
  fi
  (cd "$dir" && "$@") >>"$log" 2>&1
}

ensure_js_deps() { # REPO DIR
  local repo="$1" dir="$2"
  in_list "$repo" "$JS_READY" && return 0
  if [ "${EXT_CP_INSTALL:-1}" = 0 ]; then
    JS_READY="$JS_READY $repo"
    return 0
  fi
  if [ ! -f "$dir/pnpm-lock.yaml" ]; then
    logline "$dir 没有 pnpm-lock.yaml：先跑 cp-prepare.sh $CP --with-sdk（会装依赖、提交 lockfile）"
    return 1
  fi
  run_logged "$STEP" "$dir" pnpm install --frozen-lockfile || return 1
  JS_READY="$JS_READY $repo"
}

verify_repo_commit() { # REPO DIR
  local want head
  want="$(py record-field "$CP" "repos.$1.commit")" || return 0
  head="$(git -C "$2" rev-parse HEAD 2>/dev/null)"
  [ "$want" = "$head" ] && return 0
  logline "$1 不在检查点记录的提交上：HEAD ${head}，记录 $want"
  if [ "$FORCE" = 1 ]; then
    return 0
  fi
  STEP_NOTE="$1 的 HEAD 不是记录的提交（--force 照跑）"
  return 1
}

verify_sdk_pack() {
  local pack="$SDK/.pack/codeg-extension-cp$CP.tgz" want got
  want="$(py record-field "$CP" repos.sdk.pack.sha256)" || return 0
  if [ "$DRY_RUN" = 1 ]; then
    say "+ 核对 $(shq "$pack") 的 sha256 = $want"
    return 0
  fi
  if [ ! -f "$pack" ]; then
    logline "没有 $pack"
    STEP_NOTE="没有 SDK 包 $pack"
    return 1
  fi
  got="$(py sha256 "$pack")"
  if [ "$got" != "$want" ]; then
    logline "SDK 包 sha256 不对：${got}，记录 $want"
    STEP_NOTE="SDK 包的 sha256 和记录的不一样"
    return 1
  fi
  logline "SDK 包 $pack 的 sha256 和记录一致"
}

run_js() { # STEP REPO CANDIDATES
  local step="$1" repo="$2" cands="$3" dir script
  dir="$(repo_dir "$repo")"
  if [ ! -d "$dir" ]; then
    STEP_NOTE="仓库不存在：$dir"
    return 3
  fi
  if [ ! -f "$dir/package.json" ]; then
    STEP_NOTE="$repo 没有 package.json"
    return 3
  fi
  # shellcheck disable=SC2086
  if ! script="$(py pkg-script "$dir/package.json" $cands)"; then
    STEP_NOTE="package.json 里没有 $(printf '%s' "$cands" | sed 's/ / \/ /g') 脚本"
    return 3
  fi
  STEP_NOTE="pnpm run $script"
  if [ "$DRY_RUN" != 1 ]; then
    log_header "$LOG_DIR/$step.log" "(cd $dir && pnpm run $script)"
  fi
  if [ "$repo" != codeg ] && [ "$DRY_RUN" != 1 ]; then
    verify_repo_commit "$repo" "$dir" || return 1
  fi
  if [ "$repo" = examples ]; then
    verify_sdk_pack || return 1
  fi
  ensure_js_deps "$repo" "$dir" || { STEP_NOTE="依赖没装上（见日志）"; return 1; }
  run_logged "$step" "$dir" pnpm run "$script"
}

run_frontend() { # STEP KIND
  local step="$1" kind="$2" rc
  if [ "$DRY_RUN" != 1 ]; then
    log_header "$LOG_DIR/$step.log" "$kind"
  fi
  ensure_js_deps codeg "$CODEG" || { STEP_NOTE="依赖没装上（见日志）"; return 1; }
  case "$kind" in
    tsc)
      if [ -n "${EXT_CP_NODE_HEAP:-}" ]; then
        run_logged "$step" "$CODEG" env NODE_OPTIONS="--max-old-space-size=$EXT_CP_NODE_HEAP" \
          node_modules/.bin/tsc --noEmit --pretty false -p tsconfig.json
      else
        run_logged "$step" "$CODEG" node_modules/.bin/tsc --noEmit --pretty false -p tsconfig.json
      fi
      ;;
    eslint) run_logged "$step" "$CODEG" pnpm lint . ;;
    vitest)
      [ "$DRY_RUN" = 1 ] || rm -f "$LOG_DIR/vitest.json"
      run_logged "$step" "$CODEG" pnpm test --reporter=default --reporter=json \
        "--outputFile=$LOG_DIR/vitest.json"
      rc=$?
      [ "$DRY_RUN" = 1 ] || [ -f "$LOG_DIR/vitest.json" ] || STEP_NOTE="没有生成 vitest.json"
      return "$rc"
      ;;
  esac
}

run_boundaries() {
  local step="boundaries"
  [ "$DRY_RUN" = 1 ] || log_header "$LOG_DIR/$step.log" "cargo update --workspace; bash scripts/check-crate-boundaries.sh"
  # The script runs `cargo tree --locked`: bring Cargo.lock up to date first
  # (only workspace members; nothing else moves).
  run_logged "$step" "$CODEG/src-tauri" cargo update --workspace || {
    STEP_NOTE="cargo update --workspace 失败"
    return 1
  }
  run_logged "$step" "$CODEG/src-tauri" bash scripts/check-crate-boundaries.sh
}

run_tracing() {
  [ "$DRY_RUN" = 1 ] || log_header "$LOG_DIR/tracing.log" "python3 scripts/check_tracing_targets.py"
  run_logged tracing "$CODEG/src-tauri" "$PYTHON" scripts/check_tracing_targets.py
}

# The end-to-end fixture services' own tests (scripts/ext-fixtures, stream FX):
# Node only, a throwaway git repository, random loopback ports.
FIXTURES_TEST="scripts/ext-fixtures/test/fixtures.test.mjs"
run_fixtures() {
  local step="fixtures"
  if [ ! -f "$CODEG/$FIXTURES_TEST" ]; then
    STEP_NOTE="没有 $FIXTURES_TEST"
    return 3
  fi
  # TAP: route-errors.py reads the failing test's name and file from it
  [ "$DRY_RUN" = 1 ] || log_header "$LOG_DIR/$step.log" "node --test --test-reporter=tap $FIXTURES_TEST"
  run_logged "$step" "$CODEG" node --test --test-reporter=tap "$FIXTURES_TEST"
}

run_schema_check() {
  local step="schema-check" rc=0 ran=0 part head
  [ "$DRY_RUN" = 1 ] || log_header "$LOG_DIR/$step.log" "schema consistency"
  head="$HEAD_COMMIT"
  # 1. The SDK's synced schema files are byte-equal to codeg's at HEAD.
  if [ "$DRY_RUN" = 1 ]; then
    say "+ cp_tool.py schema-check --ref $head"
    part=0
  else
    py schema-check --ref "$head" >>"$LOG_DIR/$step.log" 2>&1
    part=$?
  fi
  [ "$part" = 1 ] && rc=1
  [ "$part" != 3 ] && ran=1
  # 2. The SDK's generated types match (its own --check).
  if [ -f "$SDK/package.json" ] && py pkg-script "$SDK/package.json" sync-schema >/dev/null; then
    ran=1
    if ensure_js_deps sdk "$SDK"; then
      run_logged "$step" "$SDK" pnpm run sync-schema --repo "$CODEG" --ref "$head" --check || rc=1
    else
      rc=1
    fi
  fi
  # 3. types.gen.ts matches the schema, if the generator has a --check mode.
  if [ -f "$CODEG/$GEN_TYPES" ] && grep -q -- '--check' "$CODEG/$GEN_TYPES"; then
    ran=1
    run_logged "$step" "$CODEG" node "$GEN_TYPES" --check || rc=1
  else
    logline "$GEN_TYPES 不存在或没有 --check，跳过 types.gen.ts 的比对"
  fi
  if [ "$ran" = 0 ]; then
    STEP_NOTE="没有可比对的（SDK 没有 schema/，也没有生成脚本）"
    return 3
  fi
  return "$rc"
}

run_schema() {
  local rc
  cargo_cmd schema
  run_cargo schema
  rc=$?
  if [ "$rc" = 0 ] && [ -f "$CODEG/$GEN_TYPES" ]; then
    if ensure_js_deps codeg "$CODEG"; then
      run_logged schema "$CODEG" node "$GEN_TYPES" || rc=1
    else
      STEP_NOTE="依赖没装上，$GEN_TYPES 没跑（见日志）"
      rc=1
    fi
  fi
  if [ "$DRY_RUN" = 1 ]; then
    say "+ git -C $(shq "$CODEG") status --short -- $SCHEMA_DIR $TYPES_GEN"
  else
    {
      printf '##[cp] 生成的文件（提交它们，再准备检查点）：\n'
      git -C "$CODEG" status --short -- "$SCHEMA_DIR" "$TYPES_GEN"
    } >>"$LOG_DIR/schema.log" 2>&1
    git -C "$CODEG" status --short -- "$SCHEMA_DIR" "$TYPES_GEN"
  fi
  return "$rc"
}

record_result() { # STEP STATUS SECONDS NOTE
  [ "$DRY_RUN" = 1 ] && return 0
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$(step_kind "$1")" "$(step_repo "$1")" \
    "$(printf '%s' "$4" | tr '\t\n' '  ')" >>"$RUN_FILE"
}

run_step() {
  local step="$1" kind dep start secs rc status mark
  STEP="$step"
  STEP_NOTE=""
  kind="$(step_kind "$step")"
  dep="$(step_dep "$step")"
  if [ "$DRY_RUN" = 1 ]; then
    say ""
    say "[$step]${dep:+（$dep 失败时跳过）}"
  elif [ -n "$dep" ] && in_list "$dep" "$FAILED_STEPS"; then
    log_header "$LOG_DIR/$step.log" "(skipped)"
    printf '##[cp] 跳过：%s 失败\n' "$dep" >>"$LOG_DIR/$step.log"
    record_result "$step" skip 0 "$dep 失败，跳过"
    say "– $step  跳过（$dep 失败）"
    return 0
  else
    say "▶ $step  $(date '+%H:%M:%S')  日志 $LOG_DIR/$step.log"
  fi
  start="$(now_secs)"
  case "$kind" in
    cargo | cargo-test)
      ensure_frontend_dist
      cargo_cmd "$step"
      run_cargo "$step"
      ;;
    js-typecheck) run_js "$step" "$(step_repo "$step")" "$TYPECHECK_SCRIPTS" ;;
    js-test)
      if [ "$step" = fixtures ]; then
        run_fixtures
      else
        run_js "$step" "$(step_repo "$step")" "$TEST_SCRIPTS"
      fi
      ;;
    tsc | eslint | vitest) run_frontend "$step" "$kind" ;;
    boundaries) run_boundaries ;;
    tracing) run_tracing ;;
    schema-check) run_schema_check ;;
    schema)
      ensure_frontend_dist
      run_schema
      ;;
  esac
  rc=$?
  [ "$DRY_RUN" = 1 ] && {
    [ -n "$STEP_NOTE" ] && [ "$rc" = 3 ] && say "  （跳过：${STEP_NOTE}）"
    return 0
  }
  secs=$(($(now_secs) - start))
  case "$rc" in
    0) status=pass mark="✓" ;;
    3) status=skip mark="–" ;;
    *) status=fail mark="✗" ;;
  esac
  [ "$status" = fail ] && FAILED_STEPS="$FAILED_STEPS $step"
  [ "$status" = skip ] && [ ! -f "$LOG_DIR/$step.log" ] && log_header "$LOG_DIR/$step.log" "(skipped)"
  printf '##[cp] %s %s（退出码 %s，%s 秒）%s\n' "$status" "$step" "$rc" "$secs" "${STEP_NOTE:+ $STEP_NOTE}" >>"$LOG_DIR/$step.log"
  record_result "$step" "$status" "$secs" "$STEP_NOTE"
  say "$mark $step  $(fmt_secs "$secs")${STEP_NOTE:+  $STEP_NOTE}"
}

# ── run ────────────────────────────────────────────────────────────────────
if [ "$DRY_RUN" = 1 ]; then
  say "CP-$CP ${MODE:-only}（--dry-run：只打印命令）  步骤：$STEPS"
  say "日志目录：$LOG_DIR/    锁：$CP_LOGS/.lock"
  for step in $STEPS; do
    run_step "$step"
  done
  say ""
  say "[结束时]"
  case " $STEPS " in
    *" check-"* | *" clippy-"* | *" test-"* | *" schema "*) say "+ rm -rf $(shq "$TARGET_DIR/debug/incremental")" ;;
  esac
  say "+ cp_tool.py summary → $LOG_DIR/summary.tsv"
  exit 0
fi

mkdir -p "$CP_LOGS" "$LOG_DIR" || die "建不了 $LOG_DIR"
exec 9>>"$CP_LOGS/.lock" || die "打不开锁文件 $CP_LOGS/.lock"
if ! "$PYTHON" -c 'import fcntl, sys
try:
    fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)
except OSError:
    sys.exit(1)'; then
  die "另一个检查点正在跑（$(cat "$CP_LOGS/.lock.owner" 2>/dev/null || echo 不知道是谁)）。上次中断留下的 cargo/rustc 也会占着锁：pgrep -fl 'cargo|rustc'"
fi
printf 'pid %s，CP-%s %s，开始于 %s\n' "$$" "$CP" "${MODE:-only}" "$(date '+%Y-%m-%d %H:%M:%S')" >"$CP_LOGS/.lock.owner"

RUN_FILE="$LOG_DIR/.run-$$.tsv"
: >"$RUN_FILE"
FINISHED=0
EXIT_CODE=0
finish() {
  [ "$FINISHED" = 1 ] && return
  FINISHED=1
  if [ "$RAN_CARGO" = 1 ] && [ -d "$TARGET_DIR/debug/incremental" ]; then
    rm -rf "$TARGET_DIR/debug/incremental"
  fi
  say ""
  py summary --dir "$LOG_DIR" --run "$RUN_FILE" --order "$ALL_STEPS" \
    --title "CP-$CP ${MODE:-only} · $(date '+%Y-%m-%d %H:%M')（汇总也在 $LOG_DIR/summary.tsv）"
  EXIT_CODE=$?
  rm -f "$RUN_FILE"
  local dirty
  dirty="$(git_dirty "$CODEG")"
  if [ -n "$dirty" ]; then
    warn "codeg 工作树里有改动（比如新包让 Cargo.lock 变了）：提交后再准备下一个检查点"
    printf '%s\n' "$dirty" >&2
  fi
  say ""
  say "下一步：python3 $(shq "$EXT_SCRIPTS/route-errors.py") $CP"
}
trap 'finish; exit 130' INT TERM
trap 'finish' EXIT

say "CP-$CP ${MODE:-only}：$STEPS"
for step in $STEPS; do
  run_step "$step"
done
finish
exit "$EXIT_CODE"

#!/usr/bin/env bash
# cp-prepare.sh <n> [--step STEP[,STEP…]] [--with-deps] [--with-sdk] [options]
#
# Static preparation of checkpoint <n> (plan §11.7 step 2). Nothing is
# compiled. Steps, in order (the default runs the ones marked *):
#
#   ownership *  each merged stream changed only files ownership.tsv gives it
#   format    *  rustfmt --check / prettier --check on the changed files (report only)
#   markers   *  NOT_IMPLEMENTED(<code>), #[ignore = "<code>: pending"], it.todo per stream
#   i18n      *  merge-i18n.py; commits the locale files when they changed
#   deps         (--with-deps) cargo update --workspace + pnpm install; commits the lockfiles
#   sdk          (--with-sdk) SDK: sync the schema from this codeg commit, commit,
#                pnpm pack → .pack/codeg-extension-cp<n>.tgz (never overwritten), sha256
#   examples     (--with-sdk) examples: depend on that pack (sha256 checked), install,
#                commit package.json + lockfile; build; commit the build to fixtures/cp-<n>,
#                with index.json's #fixtures/cp-<k> refs pointed at cp-<n> (that commit only)
#   record    *  checkpoints/CP-<n>.md and .json in the coord repo (exact commits, pack
#                sha256, coord commit, merged streams, remaining markers)
#   tag       *  local tag cp/<n> on every recorded commit (examples: cp/<n>/src, cp/<n>/fixture)
#
# A failing step does not stop the others, but record and tag are skipped
# when i18n, deps, sdk or examples failed (the record must name the final
# commits), and tag when record failed. Exit status 1 if any step failed or
# found a problem.
#
# --dry-run changes nothing: it prints the commands that change things
# (commits, pnpm, writes, tags) and runs only read-only queries (git, the
# ownership and marker counts, merge-i18n --check) to fill them in.

HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=common.sh
. "$HERE/common.sh"

ALL_PREP_STEPS="ownership format markers i18n deps sdk examples record tag"
DEFAULT_STEPS="ownership format markers i18n record tag"
SDK_SYNC_PATHS="${EXT_SDK_SYNC_PATHS:-schema src/generated pnpm-lock.yaml}"
SDK_PACK_DIR=".pack"

usage() {
  cat <<'EOF'
用法：cp-prepare.sh <n> [--step 步骤[,步骤…]] [--with-deps] [--with-sdk] [选项]

步骤（按顺序）：ownership format markers i18n deps sdk examples record tag
  默认：ownership format markers i18n record tag
  --with-deps   加上 deps（cargo update --workspace、pnpm install，提交 lockfile）
  --with-sdk    加上 sdk、examples（会跑 pnpm）
  --step a,b    只跑这几步（可重复）

开发流（ownership、format、record 用；不给就按上一个 cp/<n> 之后合进来的 ext/* 分支算）：
  --streams X1,H,K0b-L=ext/K0bL,P2@<基点>   代号[=分支][@合并前的基点]（可重复）
  --files-from 清单 --stream 代号            第 0 波共用工作树：直接给文件清单（可重复，成对）
  --repo codeg|sdk|examples|srn|docs        清单里的文件在哪个仓库（默认 codeg）

其他：
  --since REF          format 从 REF 之后的改动算
  --wave W             第几波（默认 CP0 是 0，<w>.<k> 是 w，其余 1）
  --fixture-tag T      examples：测试分支上另打的标签（可重复）
  --allow-dirty        record：仓库有未提交的改动也照写
  -n, --dry-run        只打印要执行的命令
EOF
}

[ $# -gt 0 ] || { usage >&2; exit 2; }
case "$1" in -h | --help) usage; exit 0 ;; esac
CP="$1"
shift
check_cp_id "$CP"

STEPS_ARG=""
WITH_SDK=0
WITH_DEPS=0
ALLOW_DIRTY=0
STREAM_ARGS=()
WAVE_ARGS=()
SINCE_ARGS=()
FIXTURE_TAGS=()
while [ $# -gt 0 ]; do
  case "$1" in
    --step) STEPS_ARG="$STEPS_ARG,$2"; shift ;;
    --step=*) STEPS_ARG="$STEPS_ARG,${1#--step=}" ;;
    --with-sdk) WITH_SDK=1 ;;
    --with-deps) WITH_DEPS=1 ;;
    --streams | --files-from | --stream | --repo) STREAM_ARGS+=("$1" "$2"); shift ;;
    --streams=* | --files-from=* | --stream=* | --repo=*) STREAM_ARGS+=("$1") ;;
    --since) SINCE_ARGS=(--since "$2"); shift ;;
    --wave) WAVE_ARGS=(--wave "$2"); shift ;;
    --fixture-tag) FIXTURE_TAGS+=("$2"); shift ;;
    --allow-dirty) ALLOW_DIRTY=1 ;;
    -n | --dry-run) DRY_RUN=1 ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; die "不认识的参数：$1" ;;
  esac
  shift
done

if [ -n "$STEPS_ARG" ]; then
  wanted=" $(printf '%s' "$STEPS_ARG" | tr ',' ' ') "
  for s in $wanted; do
    in_list "$s" "$ALL_PREP_STEPS" || die "没有这一步：${s}（${ALL_PREP_STEPS}）"
  done
else
  wanted=" $DEFAULT_STEPS "
  [ "$WITH_DEPS" = 1 ] && wanted="$wanted deps "
  [ "$WITH_SDK" = 1 ] && wanted="$wanted sdk examples "
fi
STEPS=""
for s in $ALL_PREP_STEPS; do
  in_list "$s" "$wanted" && STEPS="$STEPS $s"
done
STEPS="${STEPS# }"

PREP="$CP_LOGS/CP-$CP/prepare"
DRY_ARGS=()
[ "$DRY_RUN" = 1 ] && DRY_ARGS=(--dry-run)
PACK="$SDK/$SDK_PACK_DIR/codeg-extension-cp$CP.tgz"
COMMIT_MSG_I18N="chore(extensions): merge i18n fragments for CP-$CP"
COMMIT_MSG_DEPS="chore(extensions): update lockfiles for CP-$CP"
STEP_NOTE=""

on_integration_branch() {
  local b
  b="$(git_branch "$CODEG")"
  if [ "$b" != "$EXT_BRANCH" ]; then
    STEP_NOTE="codeg 当前分支是 ${b:-（分离的 HEAD）}，不是 $EXT_BRANCH"
    say "✗ $STEP_NOTE"
    return 1
  fi
}

# commit_paths REPO MESSAGE PATH…: commit those paths if they changed.
commit_paths() {
  local repo="$1" msg="$2" p
  shift 2
  if [ "$DRY_RUN" = 1 ]; then
    say "+ （有变化时）git -C $(shq "$repo") commit -m $(shq "$msg") -- $(quote_cmd "$@")"
    return 0
  fi
  # Only paths that exist or are tracked (git add fails on a pathspec that
  # matches nothing, e.g. a lockfile pnpm did not write).
  local keep=()
  for p in "$@"; do
    if [ -e "$repo/$p" ] || git -C "$repo" ls-files --error-unmatch -- "$p" >/dev/null 2>&1; then
      keep+=("$p")
    fi
  done
  [ ${#keep[@]} -gt 0 ] || { say "  没有变化，不提交"; return 0; }
  set -- "${keep[@]}"
  if [ -z "$(git -C "$repo" status --porcelain -- "$@")" ]; then
    say "  没有变化，不提交"
    return 0
  fi
  git -C "$repo" add -A -- "$@" && git -C "$repo" commit -q -m "$msg" -- "$@" || return 1
  say "  提交 $(git -C "$repo" rev-parse --short=12 HEAD)：$msg"
}

has_script() { [ -f "$1/package.json" ] && py pkg-script "$1/package.json" "$2" >/dev/null; }

# ── steps ──────────────────────────────────────────────────────────────────
step_ownership() {
  py ownership --cp "$CP" "${WAVE_ARGS[@]}" "${STREAM_ARGS[@]}" "${DRY_ARGS[@]}"
}

step_format() {
  py format --cp "$CP" "${WAVE_ARGS[@]}" "${STREAM_ARGS[@]}" "${SINCE_ARGS[@]}" "${DRY_ARGS[@]}"
}

step_markers() {
  py markers --cp "$CP" "${WAVE_ARGS[@]}" "${DRY_ARGS[@]}"
}

step_i18n() {
  local rc
  on_integration_branch || return 1
  if [ -n "$(git_dirty "$CODEG" src/i18n/messages)" ]; then
    STEP_NOTE="src/i18n/messages 有未提交的改动，先处理"
    say "✗ $STEP_NOTE"
    return 1
  fi
  if [ "$DRY_RUN" = 1 ]; then
    "$PYTHON" "$EXT_SCRIPTS/merge-i18n.py" --root "$CODEG" --check
    rc=$?
    [ "$rc" = 1 ] && return 1
    say "+ $(quote_cmd "$PYTHON" "$EXT_SCRIPTS/merge-i18n.py" --root "$CODEG")"
  else
    "$PYTHON" "$EXT_SCRIPTS/merge-i18n.py" --root "$CODEG" || return 1
  fi
  commit_paths "$CODEG" "$COMMIT_MSG_I18N" src/i18n/messages
}

step_deps() {
  on_integration_branch || return 1
  if [ -n "$(git_dirty "$CODEG" src-tauri/Cargo.lock pnpm-lock.yaml)" ]; then
    STEP_NOTE="Cargo.lock 或 pnpm-lock.yaml 有未提交的改动，先处理"
    say "✗ $STEP_NOTE"
    return 1
  fi
  run_in "$CODEG/src-tauri" cargo update --workspace || return 1
  run_in "$CODEG" pnpm install || return 1
  commit_paths "$CODEG" "$COMMIT_MSG_DEPS" src-tauri/Cargo.lock pnpm-lock.yaml
}

step_sdk() {
  local ref b tmp sha p paths
  if ! is_git_repo "$SDK"; then
    STEP_NOTE="没有 SDK 仓库 $SDK"
    say "✗ $STEP_NOTE"
    return 1
  fi
  b="$(git_branch "$SDK")"
  [ "$b" = "$SDK_BRANCH" ] || { STEP_NOTE="SDK 当前分支是 ${b:-？}，不是 $SDK_BRANCH"; say "✗ $STEP_NOTE"; return 1; }
  [ -z "$(git_dirty "$SDK")" ] || { STEP_NOTE="SDK 有未提交的改动"; say "✗ $STEP_NOTE"; git_dirty "$SDK"; return 1; }
  if [ -e "$PACK" ]; then
    STEP_NOTE="已经有 ${PACK}：检查点的包不覆盖（确定没人用过再删掉重打）"
    say "✗ $STEP_NOTE"
    return 1
  fi
  has_script "$SDK" sync-schema || { STEP_NOTE="SDK 的 package.json 没有 sync-schema 脚本"; say "✗ $STEP_NOTE"; return 1; }
  ref="$(git -C "$CODEG" rev-parse HEAD)" || return 1
  say "按 codeg $ref 同步 schema"
  if [ -f "$SDK/pnpm-lock.yaml" ]; then
    run_in "$SDK" pnpm install --frozen-lockfile || return 1
  else
    run_in "$SDK" pnpm install || return 1
  fi
  # No `--` before the script's arguments: pnpm passes everything after the
  # script name on, and some pnpm versions would pass a literal `--` too.
  run_in "$SDK" pnpm run sync-schema --repo "$CODEG" --ref "$ref" || return 1
  paths=()
  for p in $SDK_SYNC_PATHS; do
    if [ -e "$SDK/$p" ] || git -C "$SDK" ls-files --error-unmatch -- "$p" >/dev/null 2>&1; then
      paths+=("$p")
    fi
  done
  if [ ${#paths[@]} -gt 0 ]; then
    commit_paths "$SDK" "chore(schema): sync from codeg ${ref:0:12} for CP-$CP" "${paths[@]}" || return 1
  fi
  if [ "$DRY_RUN" != 1 ] && [ -n "$(git_dirty "$SDK")" ]; then
    warn "同步之后 SDK 还有别的文件变了（没提交）："
    git_dirty "$SDK" >&2
  fi
  if has_script "$SDK" build; then
    run_in "$SDK" pnpm run build || return 1
  fi
  tmp="$SDK/$SDK_PACK_DIR/.tmp-cp$CP"
  run rm -rf "$tmp"
  run mkdir -p "$tmp"
  run_in "$SDK" pnpm pack --pack-destination "$tmp" || return 1
  if [ "$DRY_RUN" = 1 ]; then
    say "+ mv $(shq "$tmp")/*.tgz $(shq "$PACK")"
    say "+ sha256 → $(shq "$PREP/sdk-pack.sha256")"
    return 0
  fi
  set -- "$tmp"/*.tgz
  if [ $# -ne 1 ] || [ ! -f "$1" ]; then
    STEP_NOTE="pnpm pack 没有产出唯一一个 .tgz（${tmp}）"
    say "✗ $STEP_NOTE"
    return 1
  fi
  mv "$1" "$PACK" && rm -rf "$tmp" || return 1
  sha="$(py sha256 "$PACK")" || return 1
  mkdir -p "$PREP" && printf '%s  %s\n' "$sha" "$PACK" >"$PREP/sdk-pack.sha256"
  if [ -n "$(git -C "$SDK" status --porcelain -- "$SDK_PACK_DIR")" ]; then
    warn "$SDK_PACK_DIR/ 没在 SDK 的 .gitignore 里（包不进提交，建议加上）"
  fi
  STEP_NOTE="sha256 $sha"
  say "  SDK 包 $PACK"
  say "  sha256 $sha"
}

step_examples() {
  local b want got changed dists d gitdir idx tree commit fb t existing newidx idxmsg blob line
  if ! is_git_repo "$EXAMPLES"; then
    STEP_NOTE="没有示例仓库 $EXAMPLES"
    say "✗ $STEP_NOTE"
    return 1
  fi
  b="$(git_branch "$EXAMPLES")"
  [ "$b" = "$EXAMPLES_BRANCH" ] || { STEP_NOTE="示例仓库当前分支是 ${b:-？}，不是 $EXAMPLES_BRANCH"; say "✗ $STEP_NOTE"; return 1; }
  [ -z "$(git_dirty "$EXAMPLES")" ] || { STEP_NOTE="示例仓库有未提交的改动"; say "✗ $STEP_NOTE"; git_dirty "$EXAMPLES"; return 1; }
  fb="fixtures/cp-$CP"
  if git -C "$EXAMPLES" rev-parse -q --verify "refs/heads/$fb" >/dev/null; then
    STEP_NOTE="已经有测试分支 ${fb}：确认不要了再删（git -C $EXAMPLES branch -D ${fb}）"
    say "✗ $STEP_NOTE"
    return 1
  fi
  if [ "$DRY_RUN" = 1 ]; then
    say "+ 核对 $(shq "$PACK") 的 sha256 和 $(shq "$PREP/sdk-pack.sha256") 一致"
  else
    [ -f "$PACK" ] || { STEP_NOTE="没有 ${PACK}：先跑 --step sdk"; say "✗ $STEP_NOTE"; return 1; }
    [ -f "$PREP/sdk-pack.sha256" ] || { STEP_NOTE="没有 $PREP/sdk-pack.sha256：先跑 --step sdk"; say "✗ $STEP_NOTE"; return 1; }
    want="$(cut -d' ' -f1 <"$PREP/sdk-pack.sha256")"
    got="$(py sha256 "$PACK")" || return 1
    if [ "$want" != "$got" ]; then
      STEP_NOTE="SDK 包的 sha256 是 ${got}，打包时记下的是 $want"
      say "✗ $STEP_NOTE"
      return 1
    fi
    say "  SDK 包 sha256 核对一致：$got"
  fi
  # Which package.json files point at the SDK (rewritten to the pack).
  changed="$(py set-sdk-dep --examples "$EXAMPLES" --pack "$PACK" "${DRY_ARGS[@]}")" || return 1
  if [ -n "$changed" ]; then
    say "  @spacering-net/codeg-extension 改成 file:…/codeg-extension-cp$CP.tgz：$(printf '%s' "$changed" | tr '\n' ' ')"
  fi
  run_in "$EXAMPLES" pnpm install || return 1
  # shellcheck disable=SC2086
  commit_paths "$EXAMPLES" "chore: use @spacering-net/codeg-extension from the CP-$CP pack" package.json $(printf '%s' "$changed" | grep -v '^package.json$') pnpm-lock.yaml || return 1
  if has_script "$EXAMPLES" build; then
    run_in "$EXAMPLES" pnpm run build || return 1
  fi
  if [ "$DRY_RUN" = 1 ]; then
    say "+ 把 */dist 强制加进临时索引，commit-tree 到 refs/heads/${fb}（父提交是 $EXAMPLES_BRANCH 的 HEAD），不动工作区"
    # Read-only: lists the sources it would point at this checkpoint.
    idxmsg="$(py fixture-index --examples "$EXAMPLES" --cp "$CP" --out /dev/null --dry-run)" || return 1
    if [ -n "$idxmsg" ]; then
      say "+ 测试分支的提交里 index.json 改指 #fixtures/cp-$CP（$EXAMPLES_BRANCH 不改）："
      while IFS= read -r line; do say "    $line"; done <<<"$idxmsg"
    else
      say "  index.json 不用改（没有或已经指向 #fixtures/cp-$CP）"
    fi
    for t in "${FIXTURE_TAGS[@]}"; do
      say "+ git -C $(shq "$EXAMPLES") tag $(shq "$t") <测试分支的提交>"
    done
    return 0
  fi
  dists=()
  for d in "$EXAMPLES"/*/dist; do
    [ -d "$d" ] && dists+=("${d#"$EXAMPLES"/}")
  done
  if [ ${#dists[@]} -eq 0 ]; then
    STEP_NOTE="构建之后没有任何 */dist，测试分支没建"
    say "✗ $STEP_NOTE"
    return 1
  fi
  gitdir="$(git -C "$EXAMPLES" rev-parse --absolute-git-dir)" || return 1
  # index.json on the fixture branch names that branch: its #fixtures/cp-<k>
  # refs are rewritten to cp-<n> in the fixture commit only (the source
  # branch keeps its copy).
  newidx="$gitdir/cp-fixture-index-json-$CP"
  rm -f "$newidx"
  if ! idxmsg="$(py fixture-index --examples "$EXAMPLES" --cp "$CP" --out "$newidx")"; then
    rm -f "$newidx"
    STEP_NOTE="index.json 没改写成，测试分支没建"
    say "✗ $STEP_NOTE"
    return 1
  fi
  blob=""
  if [ -f "$newidx" ]; then
    blob="$(git -C "$EXAMPLES" hash-object -w --no-filters -- "$newidx")"
    local hrc=$?
    rm -f "$newidx"
    [ "$hrc" = 0 ] && [ -n "$blob" ] || { STEP_NOTE="改写后的 index.json 没写进对象库"; say "✗ $STEP_NOTE"; return 1; }
  fi
  idx="$gitdir/cp-fixture-index-$CP"
  rm -f "$idx"
  GIT_INDEX_FILE="$idx" git -C "$EXAMPLES" read-tree HEAD &&
    GIT_INDEX_FILE="$idx" git -C "$EXAMPLES" add -f -- "${dists[@]}" &&
    { [ -z "$blob" ] || GIT_INDEX_FILE="$idx" git -C "$EXAMPLES" update-index --add --cacheinfo "100644,$blob,index.json"; } &&
    tree="$(GIT_INDEX_FILE="$idx" git -C "$EXAMPLES" write-tree)" &&
    commit="$(git -C "$EXAMPLES" commit-tree "$tree" -p HEAD -m "test: build fixtures for CP-$CP")" &&
    git -C "$EXAMPLES" update-ref "refs/heads/$fb" "$commit" ""
  local rc=$?
  rm -f "$idx"
  [ "$rc" = 0 ] || { STEP_NOTE="测试分支 $fb 没建成"; return 1; }
  say "  测试分支 $fb → ${commit:0:12}（${dists[*]}）"
  if [ -n "$idxmsg" ]; then
    say "  测试分支里 index.json 改指 #fixtures/cp-$CP："
    while IFS= read -r line; do say "    $line"; done <<<"$idxmsg"
  fi
  for t in "${FIXTURE_TAGS[@]}"; do
    existing="$(git -C "$EXAMPLES" rev-parse -q --verify "refs/tags/$t^{commit}")"
    if [ -n "$existing" ] && [ "$existing" != "$commit" ]; then
      say "✗ 标签 $t 已存在，指向 ${existing:0:12}"
      rc=1
    elif [ -z "$existing" ]; then
      git -C "$EXAMPLES" tag "$t" "$commit" || rc=1
    fi
  done
  STEP_NOTE="$fb ${commit:0:12}"
  return "$rc"
}

step_record() {
  local extra=()
  [ "$ALLOW_DIRTY" = 1 ] && extra=(--allow-dirty)
  py record --cp "$CP" "${WAVE_ARGS[@]}" "${STREAM_ARGS[@]}" "${extra[@]}" "${DRY_ARGS[@]}"
}

step_tag() {
  if [ "$DRY_RUN" = 1 ] && [ ! -f "$COORD/checkpoints/CP-$CP.json" ]; then
    say "+ （记录写好之后）按 CP-$CP.json 打标签：codeg、SDK、SRN、文档、协调仓库 cp/${CP}，示例 cp/$CP/src、cp/$CP/fixture"
    return 0
  fi
  py tag --cp "$CP" "${DRY_ARGS[@]}"
}

# ── run ────────────────────────────────────────────────────────────────────
if [ "$DRY_RUN" = 1 ]; then
  say "CP-$CP 准备（--dry-run：只打印会改东西的命令）  步骤：$STEPS"
else
  mkdir -p "$PREP" || die "建不了 $PREP"
  say "CP-$CP 准备  步骤：$STEPS"
fi
RUN_FILE="$PREP/.run-$$.tsv"
[ "$DRY_RUN" = 1 ] || : >"$RUN_FILE"
FAILED=""
for step in $STEPS; do
  say ""
  say "━━ $step"
  STEP_NOTE=""
  case "$step" in
    record) blockers="i18n deps sdk examples" ;;
    tag) blockers="record" ;;
    *) blockers="" ;;
  esac
  blocked=""
  for b in $blockers; do
    in_list "$b" "$FAILED" && blocked="$blocked $b"
  done
  start="$(now_secs)"
  if [ -n "$blocked" ]; then
    say "– 跳过：${blocked# } 失败"
    status=skip
    STEP_NOTE="${blocked# } 失败，跳过"
    FAILED="$FAILED $step"
  else
    "step_$step"
    rc=$?
    case "$rc" in
      0) status=pass ;;
      3) status=skip ;;
      *) status=fail; FAILED="$FAILED $step" ;;
    esac
  fi
  if [ "$DRY_RUN" != 1 ]; then
    printf '%s\t%s\t%s\tprepare\tcodeg\t%s\n' "$step" "$status" "$(($(now_secs) - start))" \
      "$(printf '%s' "$STEP_NOTE" | tr '\t\n' '  ')" >>"$RUN_FILE"
  fi
done

say ""
if [ "$DRY_RUN" = 1 ]; then
  say "（--dry-run，什么都没改）"
  exit 0
fi
py summary --dir "$PREP" --run "$RUN_FILE" --order "$ALL_PREP_STEPS" \
  --title "CP-$CP 准备 · $(date '+%Y-%m-%d %H:%M')（$PREP/summary.tsv）"
rc=$?
rm -f "$RUN_FILE"
if in_list record "$STEPS" && ! in_list record "$FAILED"; then
  say ""
  say "记录：$COORD/checkpoints/CP-$CP.md（协调仓库由整合者提交）"
  say "下一步：在 $CODEG 跑 scripts/ext/checkpoint.sh quick --cp ${CP}（或 full）"
fi
exit "$rc"

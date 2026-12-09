#!/usr/bin/env bash
# Shared settings and helpers for scripts/ext/*.sh. Sourced, not run.
#
# Every path can be overridden by an environment variable of the same name
# (e.g. `CP_LOGS=/Users/xggz/work/x scripts/ext/checkpoint.sh quick -n`).
# Keep the defaults in step with common.py. Written for bash 3.2 (macOS):
# no associative arrays, no mapfile, no `${x,,}`, no `set -u` (an empty
# "${arr[@]}" is an error under it in 3.2).

: "${CODEG:=/Users/xggz/work/ext-integration}"
: "${COORD:=/Users/xggz/work/ext-coord}"
: "${SDK:=/Users/xggz/work/codeg-extension-sdk}"
: "${EXAMPLES:=/Users/xggz/work/codeg-extensions}"
: "${SRN:=/Users/xggz/work/ext-srn}"
: "${DOCS:=/Users/xggz/work/ext-docs}"        # not created yet; skipped while missing
: "${CP_LOGS:=/Users/xggz/work/ext-cp}"

# The integration branch and the commit it started from; the branches the
# SDK and examples checkpoints are taken from.
: "${EXT_BRANCH:=feat/extensions}"
: "${EXT_BASE:=beef119a6}"
: "${SDK_BRANCH:=main}"
: "${EXAMPLES_BRANCH:=main}"
export CODEG COORD SDK EXAMPLES SRN DOCS CP_LOGS EXT_BRANCH EXT_BASE SDK_BRANCH EXAMPLES_BRANCH

EXT_SCRIPTS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHON="${PYTHON:-python3}"
export PYTHONDONTWRITEBYTECODE=1
DRY_RUN="${DRY_RUN:-0}"

say()  { printf '%s\n' "$*"; }
warn() { printf '提示：%s\n' "$*" >&2; }
die()  { printf '错误：%s\n' "$*" >&2; exit 2; }

# shq ARG: ARG quoted so a shell reads it back unchanged (plain words stay bare).
shq() {
  case "$1" in
    '' | *[!-[:alnum:]_./:=,+@%^]*)
      printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")" ;;
    *) printf '%s' "$1" ;;
  esac
}

# quote_cmd ARG...: the command line, quoted for display.
quote_cmd() {
  local out="" a
  for a in "$@"; do
    out="$out $(shq "$a")"
  done
  printf '%s' "${out# }"
}

# run CMD...: run it, or under --dry-run print it.
run() {
  if [ "$DRY_RUN" = 1 ]; then
    say "+ $(quote_cmd "$@")"
    return 0
  fi
  "$@"
}

# run_in DIR CMD...: run it in DIR, or under --dry-run print it.
run_in() {
  local dir="$1"
  shift
  if [ "$DRY_RUN" = 1 ]; then
    say "+ (cd $(shq "$dir") && $(quote_cmd "$@"))"
    return 0
  fi
  (cd "$dir" && "$@")
}

# py ARGS...: the Python helper (always runs: it does not write under --dry-run
# when given --dry-run itself).
py() {
  "$PYTHON" "$EXT_SCRIPTS/cp_tool.py" "$@"
}

is_git_repo() { [ -d "$1" ] && git -C "$1" rev-parse --git-dir >/dev/null 2>&1; }
git_branch() { git -C "$1" symbolic-ref --quiet --short HEAD 2>/dev/null; }
# Tracked files with uncommitted changes (optionally limited to paths).
git_dirty() {
  local repo="$1"
  shift
  git -C "$repo" status --porcelain --untracked-files=no -- "$@"
}

check_cp_id() {
  case "$1" in
    '' | *[!0-9.]* | .* | *. | *..*) die "检查点编号要像 3 或 2.0：'$1'" ;;
  esac
}

now_secs() { date +%s; }

# fmt_secs N: N seconds as m:ss (h:mm:ss from an hour).
fmt_secs() {
  local s="$1"
  if [ "$s" -ge 3600 ]; then
    printf '%d:%02d:%02d' $((s / 3600)) $((s % 3600 / 60)) $((s % 60))
  else
    printf '%d:%02d' $((s / 60)) $((s % 60))
  fi
}

# in_list WORD LIST: is WORD one of the space-separated LIST?
in_list() {
  case " $2 " in
    *" $1 "*) return 0 ;;
  esac
  return 1
}

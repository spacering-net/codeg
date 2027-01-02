#!/usr/bin/env python3
"""The logic behind cp-prepare.sh and checkpoint.sh (run `cp_tool.py -h`).

Subcommands used by cp-prepare.sh:
  ownership     check that each stream changed only its own files
  format        rustfmt --check / prettier --check on the changed files
  markers       count NOT_IMPLEMENTED / #[ignore = "<code>: pending"] / it.todo per stream
  record        write checkpoints/CP-<n>.json and CP-<n>.md in the coord repo
  tag           tag the recorded commits cp/<n> (examples: cp/<n>/src, cp/<n>/fixture)
  set-sdk-dep   point the examples' @spacering-net/codeg-extension at the checkpoint's SDK pack
  fixture-index the examples' index.json with its #fixtures/cp-<k> refs at this checkpoint
  sha256        sha256 of a file
Used by checkpoint.sh:
  cargo-filter  split `cargo … --message-format=json 2>&1` into <step>.json and <step>.log
  summary       merge one run's step results into summary.tsv and print the table
  pkg-script    the first of the given npm scripts that a package.json defines
  record-field  one field of a checkpoint record
  cp-at-head    the checkpoint whose cp/<n> tag points at a repo's HEAD
  schema-check  compare the SDK's synced schema files with codeg's
For people:
  owner         who owns these paths at checkpoint <n> (debugging ownership.tsv)

--dry-run never writes files, commits, tags or runs rustfmt/prettier; it does
run read-only git queries, so the printed commands carry real commits.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import glob
import hashlib
import json
import os
import re
import subprocess
import sys
from collections import defaultdict
from dataclasses import dataclass, field
from typing import Optional

sys.dont_write_bytecode = True  # no __pycache__ left in the worktree
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import common  # noqa: E402
from common import (  # noqa: E402
    INT,
    Ownership,
    Position,
    ToolError,
    format_table,
    git,
    is_ancestor,
    is_git_repo,
    md_table,
    rev_parse,
)

SDK_PACKAGE = "@spacering-net/codeg-extension"
FRONTEND_EXTS = (".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".css", ".json")
DEFAULT_RUSTFMT_SKIP = "acp/connection/ manager.rs commands/acp/ delegation/listener.rs"
TESTDATA_PREFIX = "scripts/ext/testdata/"
SCHEMA_DIR = "src-tauri/crates/codeg-extension/schema"

STATUS_WORDS = {"pass": "通过", "fail": "失败", "skip": "跳过"}


def say(msg: str = "") -> None:
    print(msg, flush=True)


def quote(arg: str) -> str:
    if arg and re.fullmatch(r"[A-Za-z0-9_./:=,+@%^-]+", arg):
        return arg
    return "'" + arg.replace("'", "'\\''") + "'"


def show_cmd(cmd: list, cwd: Optional[str] = None) -> str:
    text = " ".join(quote(a) for a in cmd)
    return f"(cd {quote(cwd)} && {text})" if cwd else text


def position(args) -> Position:
    cp = common.check_cp_id(args.cp)
    wave = args.wave if args.wave is not None else common.default_wave(cp)
    return Position(cp, wave)


def prepare_dir(args) -> str:
    return args.out_dir or os.path.join(common.logs_dir(args.cp), "prepare")


def load_ownership(args) -> Ownership:
    path = getattr(args, "ownership", None) or os.path.join(common.COORD, "ownership.tsv")
    if not os.path.isfile(path):
        raise ToolError(f"找不到 {path}")
    return Ownership.load(path)


# ── streams ────────────────────────────────────────────────────────────────


@dataclass
class Stream:
    code: str
    repo: str = "codeg"
    branch: Optional[str] = None
    base_ref: Optional[str] = None
    files_from: Optional[str] = None
    tip: Optional[str] = None
    base: Optional[str] = None
    base_how: str = ""
    files: list = field(default_factory=list)
    error: Optional[str] = None

    def label(self) -> str:
        if self.files_from:
            return f"{self.code}  文件清单 {self.files_from}"
        base = f"{self.base[:12]}（{self.base_how}）" if self.base else "?"
        return f"{self.code}  分支 {self.branch}  基点 {base}"

    def to_json(self) -> dict:
        if self.files_from:
            return {"code": self.code, "repo": self.repo, "files_from": self.files_from,
                    "files": len(self.files)}
        return {"code": self.code, "repo": self.repo, "branch": self.branch, "base": self.base,
                "base_how": self.base_how, "tip": self.tip, "files": len(self.files)}


def add_stream_args(ap: argparse.ArgumentParser) -> None:
    ap.add_argument("--streams", action="append", default=[],
                    help="合进来的开发流：X1,H,K0b-L=ext/K0bL,P2@<基点>（可重复）")
    ap.add_argument("--files-from", action="append", default=[],
                    help="直接给文件清单（每行一个，相对仓库根），和 --stream 成对")
    ap.add_argument("--stream", action="append", default=[], help="--files-from 清单属于哪个开发流")
    ap.add_argument("--repo", default="codeg", choices=common.REPO_NAMES,
                    help="--files-from 清单里的文件在哪个仓库（默认 codeg）")


def parse_streams(args) -> list:
    out = []
    for csv in args.streams:
        for item in csv.split(","):
            item = item.strip()
            if not item:
                continue
            base = None
            if "@" in item:
                item, base = item.split("@", 1)
            branch = None
            if "=" in item:
                item, branch = item.split("=", 1)
            out.append(Stream(code=item.strip(), branch=(branch or "").strip() or None,
                              base_ref=(base or "").strip() or None))
    if len(args.files_from) != len(args.stream):
        raise ToolError("--files-from 和 --stream 要成对出现（第 i 个清单属于第 i 个开发流）")
    for path, code in zip(args.files_from, args.stream):
        out.append(Stream(code=code, repo=args.repo, files_from=path))
    return out


def branch_for_code(code: str) -> str:
    for cand in (f"ext/{code}", f"ext/{code.replace('-', '')}"):
        if rev_parse(common.CODEG, f"refs/heads/{cand}"):
            return cand
    return f"ext/{code}"


def code_for_branch(branch: str, known: set) -> str:
    suffix = branch[len("ext/"):] if branch.startswith("ext/") else branch
    if suffix in known:
        return suffix
    for code in sorted(known):
        if code.replace("-", "") == suffix:
            return code
    return suffix


def auto_base(tip: str, cp: str) -> tuple:
    """(base, how) for a stream branch; base None when it cannot be found.

    Not merged yet: the integration branch (the three-dot diff then starts at
    their merge base). Merged: the first parent of the merge commit on the
    integration branch's first-parent line that brought `tip` in (merge with
    `git merge --no-ff`; a fast-forward leaves nothing to tell the stream's
    commits from the integration branch's). A branch with nothing past the
    start of the integration branch or the last checkpoint has no changes.
    """
    integ = rev_parse(common.CODEG, common.EXT_BRANCH)
    if integ is None:
        raise ToolError(f"没有集成分支 {common.EXT_BRANCH}")
    for ref in (previous_cp_tag(cp), common.EXT_BASE):
        commit = rev_parse(common.CODEG, ref) if ref else None
        if commit and is_ancestor(common.CODEG, tip, commit):
            return tip, f"分支上没有 {ref} 之后的提交"
    if not is_ancestor(common.CODEG, tip, integ):
        return integ, f"未合并，从和 {common.EXT_BRANCH} 的分叉点算"
    commit = integ
    for _ in range(100000):
        parents = git(common.CODEG, "rev-list", "--parents", "-n", "1", commit).split()
        if len(parents) < 2:
            break
        first = parents[1]
        if is_ancestor(common.CODEG, tip, first):
            commit = first
            continue
        if len(parents) >= 3:
            return first, f"合并提交 {commit[:12]} 的第一父提交"
        return None, "快进合并，找不到合并前的基点：用 <代号>@<基点> 指定"
    return None, "找不到合并它的提交：用 <代号>@<基点> 指定"


def previous_cp_tag(cp: str) -> Optional[str]:
    if not is_git_repo(common.CODEG):
        return None
    ids = []
    for tag in git(common.CODEG, "tag", "--list", "cp/*").split():
        rest = tag[3:]
        if common.CP_ID_RE.fullmatch(rest) and common.cp_key(rest) < common.cp_key(cp):
            ids.append(rest)
    if not ids:
        return None
    return "cp/" + max(ids, key=common.cp_key)


def detect_streams(cp: str, known: set) -> tuple:
    """ext/* branches merged into the integration branch since the last checkpoint."""
    prev = previous_cp_tag(cp) or common.EXT_BASE
    prev_commit = rev_parse(common.CODEG, prev)
    integ = rev_parse(common.CODEG, common.EXT_BRANCH)
    if integ is None:
        raise ToolError(f"没有集成分支 {common.EXT_BRANCH}")
    refs = git(common.CODEG, "for-each-ref", "--format=%(refname:short)", "refs/heads/ext/").split()
    found, shared = [], []
    for branch in refs:
        tip = rev_parse(common.CODEG, f"refs/heads/{branch}")
        if tip is None or not is_ancestor(common.CODEG, tip, integ):
            continue
        if prev_commit and is_ancestor(common.CODEG, tip, prev_commit):
            continue
        if branch in common.SHARED_BRANCHES:
            shared.append(branch)
            continue
        found.append(Stream(code=code_for_branch(branch, known), branch=branch))
    return found, shared, prev


def read_file_list(path: str) -> list:
    files = []
    with open(path, encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if line and not line.startswith("#"):
                files.append(common.normalize_path(line))
    return files


def resolve_stream(s: Stream, cp: str, with_files: bool = True) -> None:
    if s.files_from:
        try:
            s.files = read_file_list(s.files_from)
        except OSError as e:
            s.error = f"读不了文件清单 {s.files_from}：{e}"
        return
    s.branch = s.branch or branch_for_code(s.code)
    s.tip = rev_parse(common.CODEG, f"refs/heads/{s.branch}") or rev_parse(common.CODEG, s.branch)
    if s.tip is None:
        s.error = f"没有分支 {s.branch}"
        return
    if s.base_ref:
        s.base = rev_parse(common.CODEG, s.base_ref)
        s.base_how = f"指定的 {s.base_ref}"
        if s.base is None:
            s.error = f"基点 {s.base_ref} 不是一个提交"
            return
    else:
        s.base, s.base_how = auto_base(s.tip, cp)
        if s.base is None:
            s.error = s.base_how
            return
    if with_files:
        out = git(common.CODEG, "diff", "--name-only", "--no-renames", f"{s.base}...{s.tip}")
        s.files = [line for line in out.splitlines() if line.strip()]


def streams_for(args, own: Ownership, with_files: bool = True) -> tuple:
    """(streams, notes): the explicit ones, else the ones merged since the last checkpoint."""
    notes = []
    streams = parse_streams(args)
    if not streams and is_git_repo(common.CODEG):
        streams, shared, prev = detect_streams(args.cp, own.codes())
        notes.append(f"没给 --streams：按 {prev} 之后合进 {common.EXT_BRANCH} 的 ext/* 分支算")
        for b in shared:
            notes.append(f"{b} 是共用工作树的分支，按开发流用 --files-from <清单> --stream <代号> 检查")
    for s in streams:
        resolve_stream(s, args.cp, with_files)
    return streams, notes


# ── ownership ──────────────────────────────────────────────────────────────


def cmd_ownership(args) -> int:
    pos = position(args)
    own = load_ownership(args)
    streams, notes = streams_for(args, own)
    say(f"越界检查 · {pos.describe()} · {own.source}")
    for n in notes:
        say(f"  注：{n}")
    if not streams:
        say("  没有要检查的开发流")
        return 0
    rows, problems, broken = [], 0, 0
    for s in streams:
        say("")
        say(f"{s.label()}  {len(s.files)} 个文件")
        if s.error:
            say(f"  ✗ 没法检查：{s.error}")
            broken += 1
            continue
        bad = 0
        for f in s.files:
            m = own.match(s.repo, f, pos)
            if m is None:
                say(f"  ✗ {f} → ownership.tsv 里没有任何一行匹配")
                rows.append((s.code, s.repo, f, "", "没有匹配的行"))
                bad += 1
            elif m.code == s.code or s.code in m.also:
                if m.also:
                    say(f"  · {f}：{m.code} 名下，{m.shared_note()}")
            else:
                say(f"  ✗ {f} → 归 {m.code}（{m.describe()}）")
                rows.append((s.code, s.repo, f, m.code, m.describe()))
                bad += 1
        if not bad:
            say("  ✓ 全部在名下")
        problems += bad
    say("")
    total = f"合计：{problems} 处越界" if problems else "合计：没有越界"
    if broken:
        total += f"；{broken} 个开发流没法检查"
    say(total)
    if not args.dry_run:
        out = prepare_dir(args)
        os.makedirs(out, exist_ok=True)
        with open(os.path.join(out, "ownership.tsv"), "w", encoding="utf-8") as f:
            f.write("# stream\trepo\tfile\towner\trule\n")
            for row in rows:
                f.write("\t".join(row) + "\n")
    return 1 if problems or broken else 0


# ── format ─────────────────────────────────────────────────────────────────


def changed_files(args, streams: list) -> tuple:
    """Files of the codeg repo this checkpoint changed (still present)."""
    codeg_streams = [s for s in streams if s.repo == "codeg"]
    if args.since:
        base, how = args.since, f"{args.since} 之后"
    elif codeg_streams:
        files = sorted({f for s in codeg_streams for f in s.files})
        files = [f for f in files if os.path.isfile(os.path.join(common.CODEG, f))]
        return files, "这次合并的开发流改动的文件"
    else:
        base = previous_cp_tag(args.cp) or common.EXT_BASE
        how = f"{base} 之后"
    out = git(common.CODEG, "diff", "--name-only", "--no-renames", "--diff-filter=d", base, "HEAD")
    return [line for line in out.splitlines() if line.strip()], how


def rustfmt_skip_list() -> list:
    return (os.environ.get("EXT_RUSTFMT_SKIP") or DEFAULT_RUSTFMT_SKIP).split()


def skipped(path: str, skip: list) -> bool:
    """An entry is a file, or with a trailing slash a directory."""
    return any(
        "/" + s in "/" + path if s.endswith("/") else path == s or path.endswith("/" + s)
        for s in skip
    )


DIFF_IN = re.compile(r"^Diff in (.+?)(?::(\d+):| at line (\d+):)\s*$")


def run_rustfmt(files: list) -> tuple:
    """{file: [problem]}, raw output; only files in `files` are reported."""
    wanted = set(files)
    problems: dict = defaultdict(list)
    chunks = []
    for f in files:
        cmd = ["rustfmt", "--check", "--edition", "2021", f]
        proc = subprocess.run(cmd, cwd=common.CODEG, capture_output=True, text=True)
        out = (proc.stdout or "") + (proc.stderr or "")
        chunks.append(f"$ {show_cmd(cmd)}\n{out}")
        hit = False
        for line in out.splitlines():
            m = DIFF_IN.match(line)
            if not m:
                continue
            rel = common.rel_to(m.group(1), common.CODEG) or m.group(1)
            if rel in wanted:
                lineno = m.group(2) or m.group(3)
                if f"diff at line {lineno}" not in problems[rel]:
                    problems[rel].append(f"diff at line {lineno}")
            hit = True
        if proc.returncode != 0 and not hit:
            problems[f].append("error: " + (out.strip().splitlines() or ["rustfmt failed"])[0])
    return dict(problems), "\n".join(chunks)


def run_prettier(files: list) -> tuple:
    prettier = os.path.join(common.CODEG, "node_modules", ".bin", "prettier")
    problems: dict = defaultdict(list)
    chunks = []
    if not os.path.exists(prettier):
        return {f: ["error: 没有 node_modules/.bin/prettier"] for f in files}, ""
    for i in range(0, len(files), 100):
        batch = files[i:i + 100]
        cmd = [prettier, "--check", *batch]
        proc = subprocess.run(cmd, cwd=common.CODEG, capture_output=True, text=True)
        out = (proc.stdout or "") + (proc.stderr or "")
        chunks.append(f"$ {show_cmd(cmd)}\n{out}")
        for line in out.splitlines():
            m = re.match(r"^\[warn\] (.+)$", line)
            if m and not m.group(1).startswith("Code style issues"):
                problems[m.group(1).strip()].append("not formatted")
                continue
            m = re.match(r"^\[error\] ([^\s:][^:]*): (.+)$", line)
            if m and m.group(1) in batch:
                problems[m.group(1)].append("error: " + m.group(2))
    return dict(problems), "\n".join(chunks)


def cmd_format(args) -> int:
    own = load_ownership(args)
    streams, notes = streams_for(args, own)
    files, how = changed_files(args, streams)
    files = [f for f in files if not f.startswith(TESTDATA_PREFIX)]
    skip = rustfmt_skip_list()
    rs = [f for f in files if f.endswith(".rs") and not skipped(f, skip)]
    rs_skipped = [f for f in files if f.endswith(".rs") and skipped(f, skip)]
    fe = [f for f in files if f.endswith(FRONTEND_EXTS) and not f.startswith("src-tauri/")]
    say(f"格式检查：{how}，{len(rs)} 个 .rs、{len(fe)} 个前端文件（只报告，不改）")
    for n in notes:
        say(f"  注：{n}")
    if rs_skipped:
        say(f"  跳过 rustfmt（大文件名单 {' '.join(skip)}）：{', '.join(rs_skipped)}")
    if args.dry_run:
        for f in rs:
            say("+ " + show_cmd(["rustfmt", "--check", "--edition", "2021", f], common.CODEG))
        for i in range(0, len(fe), 100):
            say("+ " + show_cmd(["node_modules/.bin/prettier", "--check", *fe[i:i + 100]], common.CODEG))
        return 0
    rs_problems, rs_out = run_rustfmt(rs) if rs else ({}, "")
    fe_problems, fe_out = run_prettier(fe) if fe else ({}, "")
    out_dir = prepare_dir(args)
    os.makedirs(out_dir, exist_ok=True)
    with open(os.path.join(out_dir, "format.txt"), "w", encoding="utf-8") as f:
        f.write(rs_out + "\n" + fe_out)
    with open(os.path.join(out_dir, "format.tsv"), "w", encoding="utf-8") as f:
        f.write("# tool\trepo\tfile\tproblem\n")
        for tool, probs in (("rustfmt", rs_problems), ("prettier", fe_problems)):
            for path in sorted(probs):
                f.write(f"{tool}\tcodeg\t{path}\t{'; '.join(probs[path])}\n")
    for tool, probs in (("rustfmt", rs_problems), ("prettier", fe_problems)):
        for path in sorted(probs):
            say(f"  ✗ {tool}: {path}  {'; '.join(probs[path])}")
    total = len(rs_problems) + len(fe_problems)
    say(f"合计：{total} 个文件格式不对（详情 {os.path.join(out_dir, 'format.txt')}）" if total
        else "合计：格式都对")
    return 1 if total else 0


# ── markers ────────────────────────────────────────────────────────────────

NI_RE = re.compile(r"NOT_IMPLEMENTED\(\s*([A-Za-z0-9_-]+)\s*\)")
IGNORE_RE = re.compile(r"#\[\s*ignore\s*=\s*\"\s*([A-Za-z0-9_-]+)\s*:\s*pending")
TODO_RE = re.compile(r"\b(?:it|test)\.todo\s*\(")
GREP_RE = r'NOT_IMPLEMENTED\(|ignore *= *"[^"]*pending|(it|test)\.todo *\('


def compute_markers(pos: Position, own: Ownership) -> tuple:
    """({code: [not_implemented, ignore, todo]}, [(code, kind, repo, file, line)])."""
    todo_pos = Position(pos.cp, max(pos.wave, 1))
    counts: dict = defaultdict(lambda: [0, 0, 0])
    details = []
    for repo, path in common.repo_paths().items():
        if repo == "coord" or not is_git_repo(path):
            continue
        excludes = [":(exclude)*.md"]
        if repo == "codeg":
            excludes.append(":(exclude)scripts/ext")
        proc = subprocess.run(
            ["git", "-C", path, "grep", "-I", "-n", "--no-color", "-E", GREP_RE, "--", ".", *excludes],
            capture_output=True, text=True,
        )
        if proc.returncode not in (0, 1):
            raise ToolError(f"git grep 在 {path} 失败：{proc.stderr.strip()}")
        for line in proc.stdout.splitlines():
            parts = line.split(":", 2)
            if len(parts) < 3:
                continue
            file, lineno, content = parts
            for m in NI_RE.finditer(content):
                counts[m.group(1)][0] += 1
                details.append((m.group(1), "NOT_IMPLEMENTED", repo, file, lineno))
            for m in IGNORE_RE.finditer(content):
                counts[m.group(1)][1] += 1
                details.append((m.group(1), "ignore", repo, file, lineno))
            for _ in TODO_RE.finditer(content):
                code = own.owner(repo, file, todo_pos).code
                counts[code][2] += 1
                details.append((code, "it.todo", repo, file, lineno))
    return dict(counts), details


def marker_rows(counts: dict) -> list:
    rows = [(code, c[0], c[1], c[2], sum(c)) for code, c in counts.items()]
    rows.sort(key=lambda r: (-r[4], r[0]))
    return rows


def cmd_markers(args) -> int:
    pos = position(args)
    own = load_ownership(args)
    counts, details = compute_markers(pos, own)
    rows = marker_rows(counts)
    say(f"余量 · {pos.describe()}（it.todo 按第 {max(pos.wave, 1)} 波的归属算到开发流）")
    if rows:
        total = [sum(r[i] for r in rows) for i in (1, 2, 3, 4)]
        say(format_table(["开发流", "NOT_IMPLEMENTED", "ignore", "it.todo", "合计"],
                         [list(r) for r in rows] + [["合计", *total]]))
    else:
        say("没有余量")
    if not args.dry_run:
        out = prepare_dir(args)
        os.makedirs(out, exist_ok=True)
        with open(os.path.join(out, "markers.tsv"), "w", encoding="utf-8") as f:
            f.write("# stream\tnot_implemented\tignore\ttodo\ttotal\n")
            for r in rows:
                f.write("\t".join(str(x) for x in r) + "\n")
        with open(os.path.join(out, "markers-detail.tsv"), "w", encoding="utf-8") as f:
            f.write("# stream\tkind\trepo\tfile\tline\n")
            for d in sorted(details):
                f.write("\t".join(str(x) for x in d) + "\n")
    return 0


# ── sha256 / package.json ──────────────────────────────────────────────────


def sha256_of(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def cmd_sha256(args) -> int:
    say(sha256_of(args.file))
    return 0


def cmd_pkg_script(args) -> int:
    try:
        with open(args.package_json, encoding="utf-8") as f:
            scripts = (json.load(f) or {}).get("scripts") or {}
    except (OSError, ValueError):
        return 1
    for name in args.names:
        if name in scripts:
            say(name)
            return 0
    return 1


def cmd_set_sdk_dep(args) -> int:
    pack = os.path.abspath(args.pack)
    root = os.path.abspath(args.examples)
    root_pj = os.path.join(root, "package.json")
    targets = [root_pj] + sorted(p for p in glob.glob(os.path.join(root, "*", "package.json"))
                                 if os.path.basename(os.path.dirname(p)) != "node_modules")
    root_has, changed = False, []
    for pj in targets:
        if not os.path.isfile(pj):
            continue
        with open(pj, encoding="utf-8", newline="") as f:
            text = f.read()
        try:
            data = json.loads(text)
        except ValueError as e:
            raise ToolError(f"{pj} 不是合法的 JSON：{e}") from e
        new = text
        for section in ("dependencies", "devDependencies"):
            deps = data.get(section)
            if not isinstance(deps, dict) or SDK_PACKAGE not in deps:
                continue
            if pj == root_pj:
                root_has = True
            spec = "file:" + os.path.relpath(pack, os.path.dirname(pj))
            if deps[SDK_PACKAGE] != spec:
                new = common.replace_value(new, [section, SDK_PACKAGE], json.dumps(spec))
        if new != text:
            changed.append(os.path.relpath(pj, root))
            if not args.dry_run:
                common.write_atomic(pj, new)
    if not root_has:
        raise ToolError(f"{root_pj} 的 dependencies/devDependencies 里没有 {SDK_PACKAGE}")
    for c in changed:
        say(c)
    return 0


# A GitHub source's ref naming a checkpoint's fixture branch, as the whole
# tail of the JSON string ("…/jira/dist#fixtures/cp-1"; not "…/cp-1-next").
FIXTURE_REF = re.compile(r'#fixtures/cp-[0-9][0-9.]*(?=")')


def fixture_index_text(text: str, cp: str) -> tuple:
    """`index.json` text with every `#fixtures/cp-<k>` ref pointed at `cp`
    (only those bytes change), and the sources that changed as
    `(id, version, before, after)`."""
    if not re.fullmatch(r"[0-9]+(\.[0-9]+)*", cp):
        raise ToolError(f"检查点编号要像 3 或 2.0：{cp!r}")
    new = FIXTURE_REF.sub(f"#fixtures/cp-{cp}", text)
    try:
        before, after = json.loads(text), json.loads(new)
    except ValueError as e:
        raise ToolError(f"index.json 不是合法的 JSON：{e}") from e
    changed = []
    old_entries = before.get("extensions") if isinstance(before, dict) else None
    new_entries = after.get("extensions") if isinstance(after, dict) else None
    for old_entry, new_entry in zip(old_entries or [], new_entries or []):
        if not isinstance(old_entry, dict) or not isinstance(new_entry, dict):
            continue
        for old_v, new_v in zip(old_entry.get("versions") or [], new_entry.get("versions") or []):
            if not isinstance(old_v, dict) or not isinstance(new_v, dict):
                continue
            a = (old_v.get("source") or {}).get("github")
            b = (new_v.get("source") or {}).get("github")
            if a != b:
                changed.append((old_entry.get("id"), old_v.get("version"), a, b))
    return new, changed


def cmd_fixture_index(args) -> int:
    path = os.path.join(os.path.abspath(args.examples), "index.json")
    if not os.path.isfile(path):
        return 0
    with open(path, encoding="utf-8", newline="") as f:
        text = f.read()
    new, changed = fixture_index_text(text, args.cp)
    for entry_id, version, a, b in changed:
        say(f"{entry_id} {version}：{a} → {b}")
    if new != text and not args.dry_run:
        common.write_atomic(os.path.abspath(args.out), new)
    return 0


# ── record ─────────────────────────────────────────────────────────────────


def repo_state(path: str, branch_ref: Optional[str] = None) -> Optional[dict]:
    if not is_git_repo(path):
        return None
    ref = branch_ref or "HEAD"
    return {
        "path": path,
        "branch": branch_ref or common.current_branch(path),
        "commit": rev_parse(path, ref),
        "dirty": common.dirty_tracked(path),
    }


def read_tsv_rows(path: str) -> list:
    if not os.path.isfile(path):
        return []
    with open(path, encoding="utf-8") as f:
        return [line.rstrip("\n").split("\t") for line in f if line.strip() and not line.startswith("#")]


def build_record(args) -> tuple:
    pos = position(args)
    own = load_ownership(args)
    problems, warnings = [], []
    prep = prepare_dir(args)
    rec = {
        "version": 1,
        "cp": pos.cp,
        "wave": pos.wave,
        "created_at": _dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        "repos": {},
        "streams": [],
        "markers": [],
        "prepare": {},
    }

    def check_dirty(name: str, state: Optional[dict]) -> None:
        if state and state["dirty"]:
            msg = f"{name}（{state['path']}）有未提交的改动：{', '.join(state['dirty'][:8])}"
            (warnings if args.allow_dirty else problems).append(msg)

    codeg = repo_state(common.CODEG)
    if codeg is None or codeg["commit"] is None:
        raise ToolError(f"{common.CODEG} 不是 git 仓库")
    if codeg["branch"] != common.EXT_BRANCH:
        warnings.append(f"codeg 当前分支是 {codeg['branch']}，不是 {common.EXT_BRANCH}")
    check_dirty("codeg", codeg)
    rec["repos"]["codeg"] = codeg

    sdk = repo_state(common.SDK)
    if sdk:
        check_dirty("SDK", sdk)
        pack = os.path.join(common.SDK, ".pack", f"codeg-extension-cp{pos.cp}.tgz")
        sdk["pack"] = None
        if os.path.isfile(pack):
            digest = sha256_of(pack)
            sdk["pack"] = {"file": pack, "sha256": digest}
            noted = os.path.join(prep, "sdk-pack.sha256")
            if os.path.isfile(noted):
                with open(noted, encoding="utf-8") as f:
                    want = (f.read().split() or [""])[0]
                if want and want != digest:
                    problems.append(f"SDK 包 {pack} 的 sha256 {digest} 和打包时记下的 {want} 不一样")
        else:
            warnings.append(f"没有这次的 SDK 包 {pack}（没跑 --with-sdk？）")
        source = common.git_show(common.SDK, "HEAD", "schema/SOURCE.json") if sdk["commit"] else None
        sdk["schema_source"] = None
        if source:
            try:
                sdk["schema_source"] = json.loads(source)
            except ValueError:
                warnings.append("SDK 的 schema/SOURCE.json 不是合法的 JSON")
    rec["repos"]["sdk"] = sdk

    examples = repo_state(common.EXAMPLES, common.EXAMPLES_BRANCH)
    if examples:
        head_branch = common.current_branch(common.EXAMPLES)
        if head_branch == common.EXAMPLES_BRANCH:
            check_dirty("示例", examples)
        fixture = rev_parse(common.EXAMPLES, f"refs/heads/fixtures/cp-{pos.cp}")
        examples["fixture_branch"] = f"fixtures/cp-{pos.cp}" if fixture else None
        examples["fixture_commit"] = fixture
        if fixture is None:
            warnings.append(f"示例仓库没有测试分支 fixtures/cp-{pos.cp}（没跑 --with-sdk？）")
    rec["repos"]["examples"] = examples

    srn = repo_state(common.SRN)
    check_dirty("SRN", srn)
    rec["repos"]["srn"] = srn
    docs = repo_state(common.DOCS)
    check_dirty("文档", docs)
    rec["repos"]["docs"] = docs

    coord = repo_state(common.COORD)
    if coord:
        # Untracked counts too: the recorded commit must hold the tables in use.
        status = git(common.COORD, "status", "--porcelain", "--", "ownership.tsv", "tests.tsv")
        tables = [line[3:] for line in status.splitlines() if line.strip()]
        if tables:
            msg = f"协调仓库的 {', '.join(tables)} 有未提交的改动：记录的提交和这次用的表对不上，先提交"
            (warnings if args.allow_dirty else problems).append(msg)
        coord["dirty"] = tables
    rec["repos"]["coord"] = coord

    streams, notes = streams_for(args, own, with_files=True)
    warnings.extend(notes)
    for s in streams:
        if s.error:
            warnings.append(f"{s.code}：{s.error}")
        rec["streams"].append(s.to_json())

    counts, _ = compute_markers(pos, own)
    rec["markers"] = [
        {"code": r[0], "not_implemented": r[1], "ignore": r[2], "todo": r[3], "total": r[4]}
        for r in marker_rows(counts)
    ]
    rec["prepare"] = {
        "dir": prep,
        "ownership_violations": len(read_tsv_rows(os.path.join(prep, "ownership.tsv"))),
        "format_problems": len(read_tsv_rows(os.path.join(prep, "format.tsv"))),
        "has_ownership": os.path.isfile(os.path.join(prep, "ownership.tsv")),
        "has_format": os.path.isfile(os.path.join(prep, "format.tsv")),
    }
    return rec, problems, warnings


def tags_for(rec: dict) -> list:
    """[(repo key, path, tag, commit)] for the tag step."""
    cp = rec["cp"]
    out = []
    repos = rec.get("repos") or {}
    for key in ("codeg", "sdk", "srn", "docs", "coord"):
        st = repos.get(key)
        if st and st.get("commit"):
            out.append((key, st["path"], f"cp/{cp}", st["commit"]))
    ex = repos.get("examples")
    if ex and ex.get("commit"):
        out.append(("examples", ex["path"], f"cp/{cp}/src", ex["commit"]))
        if ex.get("fixture_commit"):
            out.append(("examples", ex["path"], f"cp/{cp}/fixture", ex["fixture_commit"]))
    return out


def render_record_md(rec: dict) -> str:
    cp = rec["cp"]
    repos = rec["repos"]
    lines = [f"# CP-{cp} 检查点记录", ""]
    lines.append(
        f"生成于 {rec['created_at']}（`scripts/ext/cp-prepare.sh {cp} --step record`），第 {rec['wave']} 波。"
        f"同一份数据的机器可读版：`CP-{cp}.json`（`route-errors.py`、`--step tag`、`checkpoint.sh` 读它）。"
    )
    lines += ["", "## 提交", ""]
    rows = []
    labels = [("codeg", "codeg（集成分支）"), ("sdk", "SDK"), ("examples", "示例（源码）"),
              ("srn", "SRN"), ("docs", "文档"), ("coord", "协调仓库（ownership.tsv、tests.tsv）")]
    for key, label in labels:
        st = repos.get(key)
        if not st:
            rows.append([label, "（不存在，跳过）", "", "", ""])
            continue
        commit = st.get("commit") or ""
        tag = f"cp/{cp}/src" if key == "examples" else f"cp/{cp}"
        rows.append([label, f"`{st['path']}`", st.get("branch") or "", f"`{commit}`",
                     f"`{tag}`" if commit else ""])
        if key == "examples" and st.get("fixture_commit"):
            fc = st["fixture_commit"]
            rows.append(["示例（测试分支）", f"`{st['path']}`", st.get("fixture_branch") or "",
                         f"`{fc}`", f"`cp/{cp}/fixture`"])
    lines.append(md_table(["仓库", "路径", "分支", "提交", "标签"], rows))

    sdk = repos.get("sdk")
    lines += ["", "## SDK 包", ""]
    if sdk and sdk.get("pack"):
        lines.append(f"- `{sdk['pack']['file']}`")
        lines.append(f"- sha256 `{sdk['pack']['sha256']}`（示例装包前、重跑检查点时都按它核对）")
    else:
        lines.append("- 这次没有打 SDK 包")
    if sdk and sdk.get("schema_source"):
        src = sdk["schema_source"]
        same = src.get("commit") == (repos.get("codeg") or {}).get("commit")
        lines.append(f"- schema 来源（`schema/SOURCE.json`）：ref `{src.get('ref')}`，提交 `{src.get('commit')}`"
                     + ("（就是这次的 codeg 提交）" if same else "（不是这次的 codeg 提交）"))

    lines += ["", "## 合进来的开发流", ""]
    if rec["streams"]:
        srows = []
        for s in rec["streams"]:
            if s.get("files_from"):
                srows.append([s["code"], f"文件清单 `{s['files_from']}`", "", "", s["files"]])
            else:
                srows.append([s["code"], f"`{s.get('branch')}`", f"`{(s.get('base') or '')[:12]}`",
                              f"`{(s.get('tip') or '')[:12]}`", s["files"]])
        lines.append(md_table(["开发流", "分支", "基点", "末端", "文件数"], srows))
    else:
        lines.append("（没有）")

    lines += ["", "## 余量", ""]
    if rec["markers"]:
        mrows = [[m["code"], m["not_implemented"], m["ignore"], m["todo"], m["total"]] for m in rec["markers"]]
        total = [sum(r[i] for r in mrows) for i in (1, 2, 3, 4)]
        mrows.append(["合计", *total])
        lines.append(md_table(["开发流", "NOT_IMPLEMENTED", "ignore", "it.todo", "合计"], mrows))
        lines.append("")
        lines.append(f"it.todo 按第 {max(rec['wave'], 1)} 波的归属算到开发流。")
    else:
        lines.append("没有余量。")

    prep = rec.get("prepare") or {}
    lines += ["", "## 静态预检", ""]
    own_txt = f"{prep.get('ownership_violations', 0)} 处" if prep.get("has_ownership") else "没跑"
    fmt_txt = f"{prep.get('format_problems', 0)} 个文件" if prep.get("has_format") else "没跑"
    lines.append(f"- 越界：{own_txt}（`{prep.get('dir')}/ownership.tsv`）")
    lines.append(f"- 格式：{fmt_txt}（`{prep.get('dir')}/format.txt`）")

    lines += ["", "## 要跑的命令", "", "```bash",
              f"cd {(repos.get('codeg') or {}).get('path', common.CODEG)}",
              f"scripts/ext/checkpoint.sh quick --cp {cp}    # 或 full",
              f"python3 scripts/ext/route-errors.py {cp}", "```", ""]
    return "\n".join(lines)


def cmd_record(args) -> int:
    rec, problems, warnings = build_record(args)
    for w in warnings:
        say(f"提示：{w}")
    if problems:
        say("记录没写，先解决：")
        for p in problems:
            say(f"  ✗ {p}")
        return 1
    md = render_record_md(rec)
    out_dir = os.path.join(common.COORD, "checkpoints")
    json_path = os.path.join(out_dir, f"CP-{rec['cp']}.json")
    md_path = os.path.join(out_dir, f"CP-{rec['cp']}.md")
    if args.dry_run:
        say(f"+ 写 {json_path}、{md_path}，内容：")
        say(md)
        return 0
    os.makedirs(out_dir, exist_ok=True)
    if os.path.exists(json_path):
        say(f"提示：覆盖已有的 {json_path}")
    common.write_atomic(json_path, json.dumps(rec, ensure_ascii=False, indent=2) + "\n")
    common.write_atomic(md_path, md)
    say(f"写好了 {md_path}（和 {os.path.basename(json_path)}）。协调仓库由整合者提交。")
    return 0


# ── tag ────────────────────────────────────────────────────────────────────


def cmd_tag(args) -> int:
    cp = common.check_cp_id(args.cp)
    rec = common.load_record(cp, args.record)
    if rec is None:
        raise ToolError(f"没有检查点记录 {args.record or common.record_path(cp)}：先跑 --step record")
    bad = 0
    for key, path, tag, commit in tags_for(rec):
        if not is_git_repo(path):
            say(f"  ✗ {key}：{path} 不是 git 仓库")
            bad += 1
            continue
        existing = rev_parse(path, f"refs/tags/{tag}")
        if existing == commit:
            say(f"  · {key} {tag} 已经指向 {commit[:12]}")
            continue
        if existing:
            say(f"  ✗ {key} {tag} 已存在，指向 {existing[:12]}，不是记录的 {commit[:12]}")
            bad += 1
            continue
        cmd = ["git", "-C", path, "tag", tag, commit]
        if args.dry_run:
            say("+ " + show_cmd(cmd))
            continue
        proc = subprocess.run(cmd, capture_output=True, text=True)
        if proc.returncode != 0:
            say(f"  ✗ {key} {tag}：{proc.stderr.strip()}")
            bad += 1
        else:
            say(f"  ✓ {key} {tag} → {commit[:12]}")
    return 1 if bad else 0


# ── cargo-filter ───────────────────────────────────────────────────────────

SUMMARY_MSG = re.compile(r"^(aborting due to|\d+ warnings? emitted|.* generated \d+ warnings?)")


def cmd_cargo_filter(args) -> int:
    errors = warnings = failed_tests = 0
    test_failed = re.compile(r"^test .+ \.\.\. FAILED$")
    with open(args.json, "w", encoding="utf-8", buffering=1) as jout, \
            open(args.log, "a", encoding="utf-8", buffering=1) as lout:
        for raw in sys.stdin.buffer:
            line = raw.decode("utf-8", "replace").rstrip("\r\n")
            try:
                if line.startswith("{"):
                    obj = json.loads(line)
                    if isinstance(obj, dict) and "reason" in obj:
                        jout.write(line + "\n")
                        reason = obj.get("reason")
                        if reason == "compiler-message":
                            msg = obj.get("message") or {}
                            level = msg.get("level")
                            if not SUMMARY_MSG.match(msg.get("message") or ""):
                                if level == "error":
                                    errors += 1
                                elif level == "warning":
                                    warnings += 1
                            rendered = msg.get("rendered")
                            if rendered:
                                text = rendered if rendered.endswith("\n") else rendered + "\n"
                                lout.write(text)
                                if args.echo:
                                    sys.stdout.write(text)
                                    sys.stdout.flush()
                        elif reason == "build-finished":
                            lout.write(f"##[cp] build-finished success={json.dumps(obj.get('success'))}\n")
                        continue
            except ValueError:
                pass
            except Exception as e:  # never stop draining cargo's output
                lout.write(f"##[cp] cargo-filter: {e!r}\n")
            if test_failed.match(line):
                failed_tests += 1
            lout.write(line + "\n")
            if args.echo:
                print(line, flush=True)
    if args.stats:
        with open(args.stats, "w", encoding="utf-8") as f:
            f.write(f"{errors}\t{warnings}\t{failed_tests}\n")
    return 0


# ── summary ────────────────────────────────────────────────────────────────


def fmt_secs(value: str) -> str:
    try:
        s = int(float(value))
    except ValueError:
        return value or "-"
    return f"{s // 3600}:{s % 3600 // 60:02d}:{s % 60:02d}" if s >= 3600 else f"{s // 60}:{s % 60:02d}"


def cmd_summary(args) -> int:
    path = args.file or os.path.join(args.dir, "summary.tsv")
    header = ["step", "status", "seconds", "kind", "repo", "finished", "note"]
    rows = {}
    for cols in read_tsv_rows(path):
        cols += [""] * (len(header) - len(cols))
        rows[cols[0]] = cols[: len(header)]
    run_rows = []
    now = _dt.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    for cols in read_tsv_rows(args.run):
        cols += [""] * (6 - len(cols))
        step, status, secs, kind, repo, note = cols[:6]
        rows[step] = [step, status, secs, kind, repo, now, note]
        run_rows.append(step)
    order = (args.order or "").split()
    rank = {s: i for i, s in enumerate(order)}
    ordered = sorted(rows.values(), key=lambda r: (rank.get(r[0], len(rank)), r[0]))
    if not args.no_write:
        os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write("# " + "\t".join(header) + "\n")
            for r in ordered:
                f.write("\t".join(r) + "\n")
    table = []
    for r in ordered:
        earlier = "" if r[0] in run_rows else "（上次）"
        table.append([r[0], STATUS_WORDS.get(r[1], r[1]) + earlier, fmt_secs(r[2]), r[6]])
    if args.title:
        say(args.title)
    say(format_table(["步骤", "结果", "用时", "说明"], table))
    failed = [s for s in run_rows if rows[s][1] == "fail"]
    return 1 if failed else 0


# ── small queries ──────────────────────────────────────────────────────────


def cmd_record_field(args) -> int:
    rec = common.load_record(common.check_cp_id(args.cp), args.record)
    if rec is None:
        return 1
    value = rec
    for part in args.path.split("."):
        if not isinstance(value, dict) or part not in value:
            return 1
        value = value[part]
    if value is None:
        return 1
    say(value if isinstance(value, str) else json.dumps(value, ensure_ascii=False))
    return 0


def cmd_cp_at_head(args) -> int:
    repo = args.repo_dir or common.CODEG
    if not is_git_repo(repo):
        return 1
    tags = git(repo, "tag", "--points-at", "HEAD", "--list", "cp/*").split()
    ids = [t[3:] for t in tags if common.CP_ID_RE.fullmatch(t[3:])]
    if not ids:
        return 1
    say(max(ids, key=common.cp_key))
    return 0


def cmd_schema_check(args) -> int:
    """0 consistent · 1 differs · 3 nothing to compare (reported as skipped)."""
    ref = args.ref or "HEAD"
    commit = rev_parse(common.CODEG, ref)
    if commit is None:
        say(f"codeg 里没有 {ref}")
        return 1
    listing = git(common.CODEG, "ls-tree", "--name-only", f"{commit}:{SCHEMA_DIR}", check=False)
    codeg_files = sorted(n for n in listing.split() if n)
    if not codeg_files:
        say(f"codeg {commit[:12]} 里还没有 {SCHEMA_DIR}/（先跑 checkpoint.sh --only schema 并提交）")
        return 1
    sdk_schema = os.path.join(common.SDK, "schema")
    if not os.path.isdir(sdk_schema):
        say(f"SDK 里没有 schema/ 目录（{common.SDK}），跳过 SDK 的比对")
        return 3
    bad = 0
    compared = 0
    for name in sorted(os.listdir(sdk_schema)):
        if name == "SOURCE.json" or name.startswith("."):
            continue
        path = os.path.join(sdk_schema, name)
        if not os.path.isfile(path):
            continue
        theirs = common.git_show(common.CODEG, commit, f"{SCHEMA_DIR}/{name}")
        if theirs is None:
            say(f"  ✗ SDK 的 schema/{name} 在 codeg {commit[:12]} 的 {SCHEMA_DIR}/ 里没有")
            bad += 1
            continue
        with open(path, encoding="utf-8", newline="") as f:
            mine = f.read()
        compared += 1
        if mine != theirs:
            say(f"  ✗ schema/{name} 和 codeg {commit[:12]} 的不一样")
            bad += 1
    for name in codeg_files:
        if name.endswith(".schema.json") and not os.path.isfile(os.path.join(sdk_schema, name)):
            say(f"  ✗ codeg 的 {name} 没有同步到 SDK")
            bad += 1
    source_path = os.path.join(sdk_schema, "SOURCE.json")
    if os.path.isfile(source_path):
        try:
            with open(source_path, encoding="utf-8") as f:
                source = json.load(f)
            src_commit = str(source.get("commit") or "")
            if src_commit and not commit.startswith(src_commit) and not src_commit.startswith(commit):
                say(f"  · SOURCE.json 记的是 codeg {src_commit[:12]}，不是这次的 {commit[:12]}（内容一致就不算错）")
        except (OSError, ValueError):
            say("  ✗ SDK 的 schema/SOURCE.json 读不了")
            bad += 1
    say(f"schema 比对：{compared} 个文件，{bad} 处不一致" if bad else f"schema 比对：{compared} 个文件一致")
    return 1 if bad else 0


def cmd_owner(args) -> int:
    pos = position(args)
    own = load_ownership(args)
    for path in args.paths:
        m = own.owner(args.repo, path, pos)
        extra = f"；{m.shared_note()}" if m.also else ""
        say(f"{path}\t{m.code}\t{m.describe()}{extra}")
    return 0


# ── main ───────────────────────────────────────────────────────────────────


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    def with_cp(p: argparse.ArgumentParser) -> argparse.ArgumentParser:
        p.add_argument("--cp", required=True, help="检查点编号")
        p.add_argument("--wave", type=int, help="第几波（默认：CP0 是 0，<w>.<k> 是 w，其余是 1）")
        p.add_argument("--ownership", help="ownership.tsv（默认 $COORD/ownership.tsv）")
        p.add_argument("--out-dir", help="预检结果目录（默认 $CP_LOGS/CP-<n>/prepare）")
        p.add_argument("--dry-run", action="store_true")
        return p

    p = with_cp(sub.add_parser("ownership", help="越界检查"))
    add_stream_args(p)
    p.set_defaults(func=cmd_ownership)

    p = with_cp(sub.add_parser("format", help="rustfmt / prettier --check"))
    add_stream_args(p)
    p.add_argument("--since", help="改动从哪个提交算（默认：给了开发流就用它们的改动，否则上一个 cp/<n> 标签）")
    p.set_defaults(func=cmd_format)

    p = with_cp(sub.add_parser("markers", help="余量统计"))
    p.set_defaults(func=cmd_markers)

    p = with_cp(sub.add_parser("record", help="写检查点记录"))
    add_stream_args(p)
    p.add_argument("--allow-dirty", action="store_true", help="仓库有未提交的改动也照写（只提示）")
    p.set_defaults(func=cmd_record)

    p = sub.add_parser("tag", help="按记录打 cp/<n> 标签")
    p.add_argument("--cp", required=True)
    p.add_argument("--record", help="记录文件（默认 $COORD/checkpoints/CP-<n>.json）")
    p.add_argument("--dry-run", action="store_true")
    p.set_defaults(func=cmd_tag)

    p = sub.add_parser("set-sdk-dep", help="示例的 @spacering-net/codeg-extension 改成这次的包")
    p.add_argument("--examples", default=common.EXAMPLES)
    p.add_argument("--pack", required=True)
    p.add_argument("--dry-run", action="store_true")
    p.set_defaults(func=cmd_set_sdk_dep)

    p = sub.add_parser("fixture-index", help="示例 index.json 的 #fixtures/cp-<k> 改成这次的号")
    p.add_argument("--examples", default=common.EXAMPLES)
    p.add_argument("--cp", required=True)
    p.add_argument("--out", required=True, help="改写后的 index.json 写到这里（没有变化时不写）")
    p.add_argument("--dry-run", action="store_true")
    p.set_defaults(func=cmd_fixture_index)

    p = sub.add_parser("sha256")
    p.add_argument("file")
    p.set_defaults(func=cmd_sha256)

    p = sub.add_parser("pkg-script")
    p.add_argument("package_json")
    p.add_argument("names", nargs="+")
    p.set_defaults(func=cmd_pkg_script)

    p = sub.add_parser("cargo-filter")
    p.add_argument("--json", required=True)
    p.add_argument("--log", required=True)
    p.add_argument("--stats")
    p.add_argument("--echo", action="store_true")
    p.set_defaults(func=cmd_cargo_filter)

    p = sub.add_parser("summary")
    p.add_argument("--dir", required=True)
    p.add_argument("--run", required=True, help="这次跑的结果：step⇥status⇥seconds⇥kind⇥repo⇥note")
    p.add_argument("--file", help="汇总文件（默认 <dir>/summary.tsv）")
    p.add_argument("--order", help="步骤的排列顺序（空格分隔）")
    p.add_argument("--title")
    p.add_argument("--no-write", action="store_true")
    p.set_defaults(func=cmd_summary)

    p = sub.add_parser("record-field")
    p.add_argument("cp")
    p.add_argument("path")
    p.add_argument("--record")
    p.set_defaults(func=cmd_record_field)

    p = sub.add_parser("cp-at-head")
    p.add_argument("--repo-dir")
    p.set_defaults(func=cmd_cp_at_head)

    p = sub.add_parser("schema-check")
    p.add_argument("--ref", help="codeg 的提交（默认 HEAD）")
    p.set_defaults(func=cmd_schema_check)

    p = with_cp(sub.add_parser("owner", help="这些路径归谁"))
    p.add_argument("--repo", default="codeg", choices=common.REPO_NAMES)
    p.add_argument("paths", nargs="+")
    p.set_defaults(func=cmd_owner)

    args = ap.parse_args(argv)
    try:
        return args.func(args)
    except ToolError as e:
        print(f"错误：{e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())

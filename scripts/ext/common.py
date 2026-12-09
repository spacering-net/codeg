"""Shared settings and helpers for the checkpoint scripts in scripts/ext/.

Imported by merge-i18n.py, route-errors.py and cp_tool.py (the helper the shell
scripts call). The repository paths are the same variables as in common.sh;
each can be overridden by an environment variable of the same name.

Standard library only (python3 >= 3.9; the integrator's machine has 3.13).
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
from dataclasses import dataclass, field
from typing import Iterable, Optional


def _env(name: str, default: str) -> str:
    # An empty variable means "use the default", the same as `: "${X:=…}"`.
    return os.environ.get(name) or default


CODEG = _env("CODEG", "/Users/xggz/work/ext-integration")
COORD = _env("COORD", "/Users/xggz/work/ext-coord")
SDK = _env("SDK", "/Users/xggz/work/codeg-extension-sdk")
EXAMPLES = _env("EXAMPLES", "/Users/xggz/work/codeg-extensions")
SRN = _env("SRN", "/Users/xggz/work/ext-srn")
DOCS = _env("DOCS", "/Users/xggz/work/ext-docs")  # not created yet; skipped while missing
CP_LOGS = _env("CP_LOGS", "/Users/xggz/work/ext-cp")

# The integration branch and the commit it was started from.
EXT_BRANCH = _env("EXT_BRANCH", "feat/extensions")
EXT_BASE = _env("EXT_BASE", "beef119a6")
SDK_BRANCH = _env("SDK_BRANCH", "main")
EXAMPLES_BRANCH = _env("EXAMPLES_BRANCH", "main")
# Branches under ext/ that are not one stream's branch (the shared wave-0
# worktree): their files are checked with --files-from per stream instead.
SHARED_BRANCHES = _env("EXT_SHARED_BRANCHES", "ext/w0").split()

INT = "INT"  # the integrator
REPO_NAMES = ("codeg", "sdk", "examples", "srn", "docs", "coord")
CP_ID_RE = re.compile(r"\d+(?:\.\d+)*")


def repo_paths() -> dict:
    return {
        "codeg": CODEG,
        "sdk": SDK,
        "examples": EXAMPLES,
        "srn": SRN,
        "docs": DOCS,
        "coord": COORD,
    }


class ToolError(RuntimeError):
    """A failure the scripts report as a plain message (no traceback)."""


# ── git ────────────────────────────────────────────────────────────────────


def git(repo: str, *args: str, check: bool = True, env: Optional[dict] = None) -> str:
    proc = subprocess.run(
        ["git", "-C", repo, *args],
        capture_output=True,
        text=True,
        env=env,
    )
    if check and proc.returncode != 0:
        raise ToolError(
            f"git -C {repo} {' '.join(args)} 失败：{proc.stderr.strip() or proc.returncode}"
        )
    return proc.stdout


def is_git_repo(path: str) -> bool:
    if not os.path.isdir(path):
        return False
    proc = subprocess.run(
        ["git", "-C", path, "rev-parse", "--git-dir"], capture_output=True, text=True
    )
    return proc.returncode == 0


def rev_parse(repo: str, ref: str) -> Optional[str]:
    """Full commit sha of `ref`, or None if it does not name a commit."""
    proc = subprocess.run(
        ["git", "-C", repo, "rev-parse", "-q", "--verify", f"{ref}^{{commit}}"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        return None
    return proc.stdout.strip() or None


def is_ancestor(repo: str, ancestor: str, descendant: str) -> bool:
    proc = subprocess.run(
        ["git", "-C", repo, "merge-base", "--is-ancestor", ancestor, descendant],
        capture_output=True,
        text=True,
    )
    if proc.returncode in (0, 1):
        return proc.returncode == 0
    raise ToolError(f"git merge-base --is-ancestor {ancestor} {descendant}：{proc.stderr.strip()}")


def current_branch(repo: str) -> Optional[str]:
    proc = subprocess.run(
        ["git", "-C", repo, "symbolic-ref", "--quiet", "--short", "HEAD"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        return None
    return proc.stdout.strip() or None


def dirty_tracked(repo: str, *paths: str) -> list:
    """Tracked files with uncommitted changes (optionally limited to `paths`)."""
    args = ["status", "--porcelain", "--untracked-files=no"]
    if paths:
        args += ["--", *paths]
    return [line[3:] for line in git(repo, *args).splitlines() if line.strip()]


def git_show(repo: str, commit: str, path: str) -> Optional[str]:
    proc = subprocess.run(
        ["git", "-C", repo, "show", f"{commit}:{path}"], capture_output=True, text=True
    )
    if proc.returncode != 0:
        return None
    return proc.stdout


# ── checkpoint ids and waves ───────────────────────────────────────────────


def check_cp_id(cp: str) -> str:
    if not CP_ID_RE.fullmatch(cp or ""):
        raise ToolError(f"检查点编号要像 3 或 2.0：{cp!r}")
    return cp


def cp_key(cp: str) -> tuple:
    return tuple(int(x) for x in cp.split("."))


def default_wave(cp: str) -> int:
    """The wave a checkpoint belongs to, unless --wave / EXT_CP_WAVE say otherwise.

    CP0 closes wave 0; a dotted id `<w>.<k>` (CP2.0) is wave w; any other id is
    wave 1. Wave-2 checkpoints with plain numbers need --wave 2.
    """
    env = os.environ.get("EXT_CP_WAVE")
    if env:
        return int(env)
    parts = cp_key(cp)
    if len(parts) >= 2:
        return parts[0]
    return 0 if parts[0] == 0 else 1


@dataclass(frozen=True)
class Position:
    """Where in the plan a checkpoint is: its id and its wave."""

    cp: str
    wave: int

    def key(self) -> tuple:
        return cp_key(self.cp)

    def describe(self) -> str:
        return f"CP-{self.cp}（第 {self.wave} 波）"


_TOKEN = r"(?:W\d+|CP\d+(?:\.\d+)*)"
_VALIDITY_RE = re.compile(rf"(?P<start>{_TOKEN})?(?P<dash>-)?(?P<end>{_TOKEN})?")


def parse_validity(text: str) -> tuple:
    """`W0` → only wave 0; `W1-` → from wave 1 on; `W1-W1`; `CP3-`; `` → always."""
    text = text.strip()
    if not text:
        return (None, None)
    m = _VALIDITY_RE.fullmatch(text)
    if not m or (m.group("start") is None and m.group("end") is None):
        raise ToolError(f"看不懂的起止：{text!r}（写法：W0、W1-、W1-W1、CP3-，或空）")
    start, end = m.group("start"), m.group("end")
    if m.group("dash") is None:
        end = start
    return (start, end)


def _compare(pos: Position, token: str) -> int:
    if token.startswith("W"):
        a, b = pos.wave, int(token[1:])
    else:
        a, b = pos.key(), cp_key(token[2:])
    return (a > b) - (a < b)


def validity_holds(validity: tuple, pos: Position) -> bool:
    start, end = validity
    if start is not None and _compare(pos, start) < 0:
        return False
    if end is not None and _compare(pos, end) > 0:
        return False
    return True


# ── ownership.tsv ──────────────────────────────────────────────────────────


def glob_to_regex(pattern: str) -> "re.Pattern[str]":
    """`*` one path segment (no `/`), `**` any depth, `?` one character."""
    out = []
    i, n = 0, len(pattern)
    while i < n:
        c = pattern[i]
        if c == "*":
            if i + 1 < n and pattern[i + 1] == "*":
                j = i + 2
                if j < n and pattern[j] == "/":
                    out.append("(?:.*/)?")  # `**/` also matches no directory at all
                    i = j + 1
                else:
                    out.append(".*")
                    i = j
                continue
            out.append("[^/]*")
        elif c == "?":
            out.append("[^/]")
        else:
            out.append(re.escape(c))
        i += 1
    return re.compile("^" + "".join(out) + "$")


def literal_prefix_len(pattern: str) -> int:
    for i, c in enumerate(pattern):
        if c in "*?[":
            return i
    return len(pattern)


def normalize_path(path: str) -> str:
    path = path.replace("\\", "/")
    while path.startswith("./"):
        path = path[2:]
    return os.path.normpath(path).replace("\\", "/") if path else path


_CODE_TOKEN = re.compile(r"[A-Za-z][A-Za-z0-9]*(?:-[A-Za-z0-9]+)*")
_CO_OWNER = re.compile(r"归\s*([A-Za-z][A-Za-z0-9]*(?:-[A-Za-z0-9]+)*)")


@dataclass
class Rule:
    repo: str
    pattern: str
    code: str
    validity: tuple
    validity_text: str
    note: str
    lineno: int
    source: str
    regex: "re.Pattern[str]" = field(repr=False)
    prefix_len: int = 0
    exact: bool = False

    def where(self) -> str:
        v = f" {self.validity_text}" if self.validity_text else ""
        return f"{os.path.basename(self.source)}:{self.lineno} `{self.pattern}` → {self.code}{v}"


@dataclass
class OwnerMatch:
    code: str
    rule: Optional[Rule]
    also: list  # streams that share the file ("共有文件，另见 …")

    def describe(self) -> str:
        if self.rule is None:
            return "ownership.tsv 里没有匹配的行，归整合者"
        return self.rule.where()

    def shared_note(self) -> str:
        if not self.also:
            return ""
        return "共有文件，另见 " + "、".join(self.also)


class Ownership:
    """ownership.tsv: `repo ⇥ path-or-glob ⇥ stream ⇥ validity [⇥ note]`.

    A file matching several rows: rows not valid at the checkpoint are dropped,
    then the most specific row wins (longest prefix without wildcards; an exact
    path beats a glob of the same prefix; then file order). Other streams on
    rows that tie with the winner, and streams the winner's note names after
    「归」 (e.g. `共有：Steer 归 K0b-P`), share the file: the file goes to the
    winner, and the report says 「共有文件，另见 …」.
    """

    def __init__(self, rules: list, source: str):
        self.rules = rules
        self.source = source
        self._codes = {r.code for r in rules}

    @classmethod
    def parse(cls, text: str, source: str = "ownership.tsv") -> "Ownership":
        rules = []
        problems = []
        for lineno, raw in enumerate(text.splitlines(), 1):
            if not raw.strip() or raw.lstrip().startswith("#"):
                continue
            cols = [c.strip() for c in raw.split("\t")]
            if len(cols) < 3:
                problems.append(f"{source}:{lineno}: 至少要三列（仓库、路径、开发流）")
                continue
            repo, pattern, code = cols[0], normalize_path(cols[1]), cols[2]
            validity_text = cols[3] if len(cols) > 3 else ""
            note = "\t".join(cols[4:]).strip() if len(cols) > 4 else ""
            if repo not in REPO_NAMES:
                problems.append(f"{source}:{lineno}: 不认识的仓库 {repo!r}")
                continue
            try:
                validity = parse_validity(validity_text)
            except ToolError as e:
                problems.append(f"{source}:{lineno}: {e}")
                continue
            prefix = literal_prefix_len(pattern)
            rules.append(
                Rule(
                    repo=repo,
                    pattern=pattern,
                    code=code,
                    validity=validity,
                    validity_text=validity_text,
                    note=note,
                    lineno=lineno,
                    source=source,
                    regex=glob_to_regex(pattern),
                    prefix_len=prefix,
                    exact=prefix == len(pattern),
                )
            )
        if problems:
            raise ToolError("ownership.tsv 有问题：\n  " + "\n  ".join(problems))
        return cls(rules, source)

    @classmethod
    def load(cls, path: str) -> "Ownership":
        with open(path, encoding="utf-8") as f:
            return cls.parse(f.read(), path)

    def codes(self) -> set:
        return set(self._codes)

    def co_owners(self, note: str) -> list:
        out = []
        for m in _CO_OWNER.finditer(note or ""):
            code = m.group(1)
            if code in self._codes and code not in out:
                out.append(code)
        return out

    def match(self, repo: str, path: str, pos: Position) -> Optional[OwnerMatch]:
        path = normalize_path(path)
        cands = [
            r
            for r in self.rules
            if r.repo == repo and validity_holds(r.validity, pos) and r.regex.match(path)
        ]
        if not cands:
            return None
        cands.sort(key=lambda r: (-r.prefix_len, not r.exact, r.lineno))
        best = cands[0]
        also = []
        for r in cands[1:]:
            if r.prefix_len == best.prefix_len and r.exact == best.exact and r.code != best.code:
                if r.code not in also:
                    also.append(r.code)
        for code in self.co_owners(best.note):
            if code != best.code and code not in also:
                also.append(code)
        return OwnerMatch(best.code, best, also)

    def owner(self, repo: str, path: str, pos: Position) -> OwnerMatch:
        m = self.match(repo, path, pos)
        return m if m is not None else OwnerMatch(INT, None, [])


def codes_in(text: str, known: Iterable) -> list:
    known = set(known)
    out = []
    for tok in _CODE_TOKEN.findall(text or ""):
        if tok in known and tok not in out:
            out.append(tok)
    return out


# ── tests.tsv ──────────────────────────────────────────────────────────────


@dataclass
class TestRow:
    repo: str
    target: str
    name: str
    code: str
    lineno: int

    def where(self) -> str:
        return f"tests.tsv:{self.lineno} `{self.target} {self.name}` → {self.code}"


class TestsIndex:
    """tests.tsv: `repo ⇥ target ⇥ test name ⇥ stream`.

    Target: the Rust package (`codeg-acp`), `vitest` for the app's frontend,
    `sdk` for the SDK. A Rust test is named by its function: a failing
    `acp::ext_permission::tests::settles_once` matches the row
    `settles_once` (equal, or ends with `::settles_once`).
    """

    def __init__(self, rows: list):
        self.rows = rows

    @classmethod
    def parse(cls, text: str, source: str = "tests.tsv") -> "TestsIndex":
        rows = []
        for lineno, raw in enumerate(text.splitlines(), 1):
            if not raw.strip() or raw.lstrip().startswith("#"):
                continue
            cols = [c.strip() for c in raw.split("\t")]
            if len(cols) < 4:
                raise ToolError(f"{source}:{lineno}: 要四列（仓库、测试目标、测试名、开发流）")
            rows.append(TestRow(cols[0], cols[1], cols[2], cols[3], lineno))
        return cls(rows)

    @classmethod
    def load(cls, path: str) -> "TestsIndex":
        with open(path, encoding="utf-8") as f:
            return cls.parse(f.read(), path)

    @staticmethod
    def _rust_hit(test_path: str, name: str) -> bool:
        return test_path == name or test_path.endswith("::" + name)

    def find_rust(self, package: Optional[str], test_path: str) -> Optional[TestRow]:
        def best(cands):
            if not cands:
                return None
            cands.sort(key=lambda r: (r.name != test_path, -len(r.name), r.lineno))
            return cands[0]

        rust_rows = [r for r in self.rows if r.repo == "codeg" and r.target not in ("vitest", "sdk")]
        if package:
            hit = best([r for r in rust_rows if r.target == package and self._rust_hit(test_path, r.name)])
            if hit:
                return hit
        # The package is unknown or the row names another one: accept only an
        # unambiguous match (test names are meant to be unique).
        cands = [r for r in rust_rows if self._rust_hit(test_path, r.name)]
        if cands and len({r.code for r in cands}) == 1:
            return best(cands)
        return None

    def find_named(self, repo: str, target: Optional[str], names: Iterable) -> Optional[TestRow]:
        names = [n.strip() for n in names if n and n.strip()]
        for r in self.rows:
            if r.repo != repo:
                continue
            if target is not None and r.target != target:
                continue
            if r.name in names:
                return r
        return None


# ── checkpoint records ─────────────────────────────────────────────────────


def record_path(cp: str) -> str:
    return os.path.join(COORD, "checkpoints", f"CP-{cp}.json")


def load_record(cp: str, path: Optional[str] = None) -> Optional[dict]:
    path = path or record_path(cp)
    if not os.path.isfile(path):
        return None
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def logs_dir(cp: str) -> str:
    return os.path.join(CP_LOGS, f"CP-{cp}")


def load_coord_tables(record: Optional[dict], ownership_path: Optional[str] = None,
                      tests_path: Optional[str] = None) -> tuple:
    """ownership.tsv and tests.tsv as of the record's coord commit.

    Explicit paths win; without a record (or without git) the working copies
    in COORD are used. Returns (Ownership, TestsIndex, description, warnings).
    """
    warnings = []
    commit = None
    if record:
        commit = ((record.get("repos") or {}).get("coord") or {}).get("commit")
    desc = []

    def read(name: str, explicit: Optional[str]) -> tuple:
        if explicit:
            with open(explicit, encoding="utf-8") as f:
                return f.read(), explicit
        if commit and is_git_repo(COORD):
            text = git_show(COORD, commit, name)
            if text is not None:
                return text, f"{name} @ 协调仓库 {commit[:12]}"
            warnings.append(f"协调仓库的提交 {commit[:12]} 里没有 {name}，改用工作区里的文件")
        elif not commit:
            warnings.append(f"检查点记录里没有协调仓库的提交，{name} 用的是工作区里的文件")
        path = os.path.join(COORD, name)
        if os.path.isfile(path):
            with open(path, encoding="utf-8") as f:
                return f.read(), path
        return None, None

    own_text, own_src = read("ownership.tsv", ownership_path)
    if own_text is None:
        raise ToolError(f"找不到 ownership.tsv（{COORD}）")
    tests_text, tests_src = read("tests.tsv", tests_path)
    if tests_text is None:
        warnings.append("没有 tests.tsv：失败的测试只按文件分派")
        tests_text, tests_src = "", "（无）"
    desc.append(f"ownership.tsv：{own_src}")
    desc.append(f"tests.tsv：{tests_src}")
    return (
        Ownership.parse(own_text, own_src or "ownership.tsv"),
        TestsIndex.parse(tests_text, tests_src or "tests.tsv"),
        desc,
        warnings,
    )


# ── JSON text with positions (for byte-preserving edits) ──────────────────

_WS = " \t\n\r"
_DECODER = json.JSONDecoder()


def skip_ws(text: str, i: int) -> int:
    n = len(text)
    while i < n and text[i] in _WS:
        i += 1
    return i


@dataclass
class Member:
    key: str
    key_start: int
    value_start: int
    value_end: int


def object_members(text: str, start: int) -> tuple:
    """Members of the JSON object whose `{` is at text[start].

    Returns ([Member], index just past the closing `}`). Positions let a caller
    replace one value and leave every other byte of the file alone.
    """
    if start >= len(text) or text[start] != "{":
        raise ValueError(f"位置 {start} 不是对象")
    members = []
    i = skip_ws(text, start + 1)
    if i < len(text) and text[i] == "}":
        return members, i + 1
    while True:
        if i >= len(text) or text[i] != '"':
            raise ValueError(f"位置 {i} 应该是键")
        key, j = _DECODER.raw_decode(text, i)
        key_start = i
        j = skip_ws(text, j)
        if j >= len(text) or text[j] != ":":
            raise ValueError(f"位置 {j} 应该是冒号")
        j = skip_ws(text, j + 1)
        _, k = _DECODER.raw_decode(text, j)
        members.append(Member(key, key_start, j, k))
        k = skip_ws(text, k)
        if k < len(text) and text[k] == ",":
            i = skip_ws(text, k + 1)
            continue
        if k < len(text) and text[k] == "}":
            return members, k + 1
        raise ValueError(f"位置 {k} 应该是逗号或右括号")


def line_indent(text: str, pos: int) -> str:
    """The whitespace between the start of pos's line and pos."""
    start = text.rfind("\n", 0, pos) + 1
    prefix = text[start:pos]
    return prefix if prefix.strip() == "" else ""


def dumps_at(value, unit: str, depth: int) -> str:
    """json.dumps laid out for a value nested `depth` levels deep."""
    text = json.dumps(value, indent=unit, ensure_ascii=False)
    return text.replace("\n", "\n" + unit * depth)


def replace_value(text: str, path: list, new_value_text: str) -> str:
    """Replace the value at `path` (keys from the top object) in JSON `text`."""
    i = skip_ws(text, 0)
    span = None
    for depth, key in enumerate(path):
        members, _ = object_members(text, i)
        hits = [m for m in members if m.key == key]
        if not hits:
            raise KeyError("/".join(path[: depth + 1]))
        m = hits[-1]
        span = (m.value_start, m.value_end)
        i = m.value_start
    assert span is not None
    return text[: span[0]] + new_value_text + text[span[1]:]


def write_atomic(path: str, data: str) -> None:
    """Write via a temporary file in the same directory, keeping the mode."""
    directory = os.path.dirname(os.path.abspath(path)) or "."
    mode = None
    if os.path.exists(path):
        mode = os.stat(path).st_mode & 0o7777
    fd, tmp = tempfile.mkstemp(prefix=".tmp-", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as f:
            f.write(data)
        if mode is not None:
            os.chmod(tmp, mode)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


# ── misc ───────────────────────────────────────────────────────────────────


def text_width(s: str) -> int:
    import unicodedata

    return sum(2 if unicodedata.east_asian_width(c) in ("W", "F") else 1 for c in s)


def pad(s: str, width: int) -> str:
    return s + " " * max(0, width - text_width(s))


def format_table(header: list, rows: list) -> str:
    widths = [text_width(h) for h in header]
    for row in rows:
        for i, cell in enumerate(row):
            widths[i] = max(widths[i], text_width(str(cell)))
    lines = ["  ".join(pad(str(h), widths[i]) for i, h in enumerate(header)).rstrip()]
    for row in rows:
        lines.append("  ".join(pad(str(c), widths[i]) for i, c in enumerate(row)).rstrip())
    return "\n".join(lines)


def md_table(header: list, rows: list) -> str:
    def cell(x) -> str:
        return str(x).replace("|", "\\|").replace("\n", " ")

    out = ["| " + " | ".join(cell(h) for h in header) + " |", "|" + "---|" * len(header)]
    for row in rows:
        out.append("| " + " | ".join(cell(c) for c in row) + " |")
    return "\n".join(out)


def rel_to(path: str, root: str) -> Optional[str]:
    """`path` relative to `root` if it lies inside it, else None."""
    try:
        ap = os.path.realpath(path)
        ar = os.path.realpath(root)
    except OSError:
        return None
    if ap == ar:
        return ""
    if ap.startswith(ar.rstrip("/") + "/"):
        return ap[len(ar.rstrip("/")) + 1:]
    # The path may not exist (or realpath differs); compare lexically too.
    np, nr = os.path.normpath(path), os.path.normpath(root)
    if np.startswith(nr.rstrip("/") + "/"):
        return np[len(nr.rstrip("/")) + 1:]
    return None

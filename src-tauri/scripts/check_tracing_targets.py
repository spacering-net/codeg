#!/usr/bin/env python3
"""Every tracing event, span and `#[instrument]` in the workspace crates names
its target explicitly.

The code under `src-tauri/crates/` and `src-tauri/apps/` used to live in the
`codeg_lib` crate, where a tracing macro's default target was its module path
(`codeg_lib::parsers::codex`, ...). Moved into a crate of its own, the default
would become `codeg_history::parsers::codex`, and the filters a user saved,
the settings page's presets and the log viewer's search — all of which match
the target string — would stop matching. So each macro there spells out the
target it had (`warn!(target: "codeg_lib::process", ...)`,
`#[instrument(target = "codeg_lib::parsers::codex", ...)]`).

Exempt: the programs' entry points (`apps/*/src/main.rs`, whose default
target already is the program's own name), and integration tests, benches
and examples, which were never part of `codeg_lib`.

Comments, string literals and character literals are blanked out before
matching, so `info!` in a doc comment or a string is not taken for a call.
`log::warn!` and other paths are not tracing; `debug_assert!` is not `debug!`.

Usage: check_tracing_targets.py [SRC_TAURI_DIR]   (default: this script's ..)
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOTS = ("crates", "apps")
EXEMPT_DIRS = {"tests", "benches", "examples", "target"}

MACROS = (
    "trace",
    "debug",
    "info",
    "warn",
    "error",
    "event",
    "span",
    "trace_span",
    "debug_span",
    "info_span",
    "warn_span",
    "error_span",
)

# A bare macro name or one under `tracing::` (`::tracing::` too), not preceded
# by an identifier character or another path (`log::warn!`, `debug_assert!`).
MACRO_CALL = re.compile(
    r"(?<![\w:])(?:(?:::)?tracing::)?(?P<name>"
    + "|".join(MACROS)
    + r")\s*!\s*(?P<open>[(\[{])"
)
# `target:` first; tracing also accepts `name:` ahead of it.
TARGET_FIRST = re.compile(r"\s*(?:name\s*:[^,]*,\s*)?target\s*:(?!:)")
INSTRUMENT = re.compile(r"#\s*\[\s*(?:(?:::)?tracing\s*::\s*)?instrument\b")
INSTRUMENT_TARGET = re.compile(r"(?:^|,)\s*target\s*=")

CLOSE = {"(": ")", "[": "]", "{": "}"}
CHAR_LITERAL = re.compile(
    r"'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'"
)
RAW_STRING = re.compile(r"(?:br|r)(#*)\"")


def blank(source: str) -> str:
    """Return `source` with comments and string/char literal contents replaced
    by spaces (newlines kept), so offsets and line numbers stay valid."""
    out = list(source)
    n = len(source)
    i = 0

    def wipe(start: int, end: int) -> None:
        for k in range(start, min(end, n)):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = source[i]
        nxt = source[i + 1] if i + 1 < n else ""
        if c == "/" and nxt == "/":
            end = source.find("\n", i)
            end = n if end == -1 else end
            wipe(i, end)
            i = end
        elif c == "/" and nxt == "*":
            depth = 1
            j = i + 2
            while j < n and depth:
                if source.startswith("/*", j):
                    depth += 1
                    j += 2
                elif source.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            wipe(i, j)
            i = j
        elif (
            c in "rb"
            and (i == 0 or not (source[i - 1].isalnum() or source[i - 1] == "_"))
            and RAW_STRING.match(source, i)
        ):
            m = RAW_STRING.match(source, i)
            hashes = m.group(1)
            start = m.end()
            end = source.find('"' + hashes, start)
            end = n if end == -1 else end + 1 + len(hashes)
            wipe(start, end - 1 - len(hashes))
            i = end
        elif c == '"':
            j = i + 1
            while j < n and source[j] != '"':
                j += 2 if source[j] == "\\" else 1
            wipe(i + 1, j)
            i = j + 1
        elif c == "'":
            # A char literal ('a', '\n', '\u{1F600}', '\''), else a lifetime.
            m = CHAR_LITERAL.match(source, i)
            if m:
                wipe(i + 1, m.end() - 1)
                i = m.end()
            else:
                i += 1
        else:
            i += 1
    return "".join(out)


def matching(text: str, open_at: int) -> int:
    """Index of the delimiter closing the one at `open_at` (or len(text))."""
    opener = text[open_at]
    closer = CLOSE[opener]
    depth = 0
    for k in range(open_at, len(text)):
        if text[k] == opener:
            depth += 1
        elif text[k] == closer:
            depth -= 1
            if depth == 0:
                return k
    return len(text)


def top_level(args: str) -> str:
    """`args` with everything nested inside (), [] or {} removed."""
    out = []
    depth = 0
    for ch in args:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        elif depth == 0:
            out.append(ch)
    return "".join(out)


def check_file(path: Path) -> list[str]:
    text = blank(path.read_text(encoding="utf-8"))
    problems = []

    def line_of(offset: int) -> int:
        return text.count("\n", 0, offset) + 1

    for m in MACRO_CALL.finditer(text):
        # `macro_rules! warn { ... }` defines, it does not call.
        if re.search(r"macro_rules\s*!\s*$", text[max(0, m.start() - 64) : m.start()]):
            continue
        if not TARGET_FIRST.match(text, m.end()):
            problems.append(
                f"{path}:{line_of(m.start())}: `{m.group('name')}!` has no "
                f'`target:` first argument (use the old module path, e.g. `target: "codeg_lib::..."`)'
            )

    for m in INSTRUMENT.finditer(text):
        open_at = m.end()
        while open_at < len(text) and text[open_at].isspace():
            open_at += 1
        if open_at >= len(text) or text[open_at] != "(":
            problems.append(
                f"{path}:{line_of(m.start())}: `#[instrument]` has no `target = ...`"
            )
            continue
        close_at = matching(text, open_at)
        if not INSTRUMENT_TARGET.search(top_level(text[open_at + 1 : close_at])):
            problems.append(
                f"{path}:{line_of(m.start())}: `#[instrument(...)]` has no `target = ...`"
            )
    return problems


def is_exempt(rel: Path) -> bool:
    parts = rel.parts
    # apps/<pkg>/src/main.rs
    if len(parts) == 4 and parts[0] == "apps" and parts[2:] == ("src", "main.rs"):
        return True
    # <crates|apps>/<pkg>/<tests|benches|examples|target>/...
    return len(parts) > 2 and parts[2] in EXEMPT_DIRS


def main() -> int:
    base = (
        Path(sys.argv[1])
        if len(sys.argv) > 1
        else Path(__file__).resolve().parent.parent
    )
    problems: list[str] = []
    checked = 0
    for root in ROOTS:
        for path in sorted((base / root).rglob("*.rs")):
            rel = path.relative_to(base)
            if is_exempt(rel):
                continue
            checked += 1
            problems.extend(check_file(path))
    for problem in problems:
        print(problem)
    if problems:
        print(
            f"::error::{len(problems)} tracing macro(s) in the workspace crates "
            "lack an explicit target; see the docstring of "
            "scripts/check_tracing_targets.py"
        )
        return 1
    print(f"tracing targets: {checked} files checked, all explicit")
    return 0


if __name__ == "__main__":
    sys.exit(main())

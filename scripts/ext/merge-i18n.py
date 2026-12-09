#!/usr/bin/env python3
"""Merge the streams' i18n fragments into the app's locale files.

Each stream writes only its fragment `src/i18n/extensions/<code>.json`:

    { "en": { …keys… }, "zh-CN": { …the same keys… }, … }   # every locale

and this script copies fragment[locale] into the subtree `extensions.<code>`
of `src/i18n/messages/<locale>.json` (the top-level key `extensions` is added
at the end of the file when missing). Only those subtrees are rewritten; every
other byte of a locale file stays as it was (indentation, key order,
unescaped non-ASCII, final newline). Subtrees of codes that have no fragment
(any more) are left alone and reported.

Checks before writing anything (all problems are listed, nothing is written
when there is one): every locale of src/i18n/messages/ is present, no other
locale is; the key sets of all locales are equal (nested objects compared
recursively, against `en`); leaves are strings; no duplicate keys; no `.` in
a key (next-intl splits on it). An empty fragment ({} for every locale) is
fine.

Usage:
    merge-i18n.py [--check] [--root DIR] [--fragments DIR] [--messages DIR] [-q]

Exit status: 0 done (or nothing to do) · 1 a fragment is invalid · 2 usage
or I/O error · 3 with --check: merging would change these files (listed).
Running it twice changes nothing the second time.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys

sys.dont_write_bytecode = True  # no __pycache__ left in the worktree
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import common  # noqa: E402
from common import ToolError, dumps_at, line_indent, object_members, skip_ws  # noqa: E402

CODE_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_-]*")
EXIT_INVALID, EXIT_USAGE, EXIT_WOULD_CHANGE = 1, 2, 3


class _Obj(dict):
    """A JSON object that remembers keys it saw more than once."""

    dups: list


def _pairs(pairs):
    obj = _Obj()
    obj.dups = []
    for key, value in pairs:
        if key in obj and key not in obj.dups:
            obj.dups.append(key)
        obj[key] = value
    return obj


def _kind(value) -> str:
    if isinstance(value, str):
        return "字符串"
    if isinstance(value, dict):
        return "对象"
    if isinstance(value, list):
        return "数组"
    if isinstance(value, bool):
        return "布尔值"
    if value is None:
        return "null"
    return "数字"


def _walk(node: dict, prefix: str, out: dict, problems: list, where: str) -> None:
    """Collect every path under `node` (objects and leaves) into `out`."""
    for key in getattr(node, "dups", []):
        problems.append(f"{where}: 重复的键 {prefix}{key}")
    for key, value in node.items():
        path = f"{prefix}{key}"
        if key == "":
            problems.append(f"{where}: 空的键名（在 {prefix or '顶层'}）")
        elif "." in key:
            problems.append(f"{where}: 键名 {path!r} 含有「.」（next-intl 用「.」分层）")
        if isinstance(value, dict):
            out[path] = "object"
            _walk(value, path + ".", out, problems, where)
        elif isinstance(value, str):
            out[path] = "string"
        else:
            out[path] = "bad"
            problems.append(f"{where}: 键 {path} 应该是字符串，实际是{_kind(value)}")


def _parent(path: str) -> str:
    return path.rsplit(".", 1)[0] if "." in path else ""


def validate_fragment(code: str, data, locales: list, label: str) -> list:
    problems = []
    if not CODE_RE.fullmatch(code):
        problems.append(f"{label}: 文件名不是合法的开发流代号（字母、数字、- 和 _）")
    if not isinstance(data, dict):
        problems.append(f"{label}: 顶层必须是对象 {{ \"<语言>\": {{ …键… }} }}，实际是{_kind(data)}")
        return problems
    for key in getattr(data, "dups", []):
        problems.append(f"{label}: 语言 {key} 写了不止一次")
    for loc in locales:
        if loc not in data:
            problems.append(f"{label}: 缺语言 {loc}")
    for key in data:
        if key not in locales:
            problems.append(f"{label}: 多出语言 {key}（src/i18n/messages/ 里没有 {key}.json）")

    trees = {}
    for loc in locales:
        if loc not in data:
            continue
        value = data[loc]
        if not isinstance(value, dict):
            problems.append(f"{label} [{loc}]: 必须是对象，实际是{_kind(value)}")
            continue
        paths: dict = {}
        _walk(value, "", paths, problems, f"{label} [{loc}]")
        trees[loc] = paths
    if len(trees) < 2:
        return problems

    ref = "en" if "en" in trees else sorted(trees)[0]
    ref_paths = trees[ref]
    for loc in locales:
        if loc == ref or loc not in trees:
            continue
        paths = trees[loc]
        # A path already reported (missing, extra, or an object on one side
        # and a string on the other) is not reported again for its children.
        reported = set()

        def under_reported(path: str) -> bool:
            parent = _parent(path)
            while parent:
                if parent in reported:
                    return True
                parent = _parent(parent)
            return False

        for path, kind in ref_paths.items():
            if under_reported(path):
                continue
            if path not in paths:
                reported.add(path)
                problems.append(f"{label} [{loc}]: 缺键 {path}（{ref} 里有）")
            elif kind != paths[path] and "bad" not in (kind, paths[path]):
                reported.add(path)
                problems.append(
                    f"{label} [{loc}]: 键 {path} 在 {ref} 里是{'对象' if kind == 'object' else '字符串'}，"
                    f"这里是{'对象' if paths[path] == 'object' else '字符串'}"
                )
        for path in paths:
            if path not in ref_paths and not under_reported(path):
                reported.add(path)
                problems.append(f"{label} [{loc}]: 多出键 {path}（{ref} 里没有）")
    return problems


def merge_into(text: str, subtrees: dict, label: str) -> tuple:
    """Return (new_text, orphans) with `extensions.<code>` = subtrees[code].

    `orphans` are the codes under `extensions` that have no fragment; they are
    kept as they are.
    """
    start = skip_ws(text, 0)
    try:
        top, top_end = object_members(text, start)
    except ValueError as e:
        raise ToolError(f"{label}: 读不懂这个 JSON 文件的结构（{e}）") from e
    unit = (line_indent(text, top[0].key_start) if top else "") or "  "
    orphans: list = []

    ext = [m for m in top if m.key == "extensions"]
    if len(ext) > 1:
        raise ToolError(f"{label}: 顶层有 {len(ext)} 个 extensions 键")
    if not ext:
        if not subtrees:
            return text, orphans
        member = '"extensions": ' + dumps_at(dict(subtrees), unit, 1)
        if top:
            at = top[-1].value_end
            return text[:at] + ",\n" + unit + member + text[at:], orphans
        return text[:start] + "{\n" + unit + member + "\n}" + text[top_end:], orphans

    holder = ext[0]
    if text[holder.value_start] != "{":
        raise ToolError(f"{label}: 顶层的 extensions 不是对象")
    members, ext_end = object_members(text, holder.value_start)
    seen = {}
    for m in members:
        if m.key in seen:
            raise ToolError(f"{label}: extensions 里 {m.key} 出现了不止一次")
        seen[m.key] = m

    edits = []  # (start, end, replacement) on the original text
    added = []
    for code, sub in subtrees.items():
        value = dumps_at(sub, unit, 2)
        if code in seen:
            m = seen[code]
            if text[m.value_start:m.value_end] != value:
                edits.append((m.value_start, m.value_end, value))
        else:
            added.append((code, value))
    for key in seen:
        if key not in subtrees:
            orphans.append(key)
    if added:
        def member(code: str, value: str) -> str:
            return unit * 2 + json.dumps(code, ensure_ascii=False) + ": " + value

        if members:
            at = members[-1].value_end
            edits.append((at, at, "".join(",\n" + member(c, v) for c, v in added)))
        else:
            body = ",\n".join(member(c, v) for c, v in added)
            edits.append((holder.value_start, ext_end, "{\n" + body + "\n" + unit + "}"))

    new = text
    for s, e, rep in sorted(edits, key=lambda x: x[0], reverse=True):
        new = new[:s] + rep + new[e:]
    return new, orphans


def load_fragments(frag_dir: str, locales: list, root: str) -> tuple:
    fragments, problems = {}, []
    names = sorted(n for n in os.listdir(frag_dir) if n.endswith(".json"))
    for name in names:
        code = name[: -len(".json")]
        path = os.path.join(frag_dir, name)
        label = common.rel_to(path, root) or path
        try:
            with open(path, encoding="utf-8") as f:
                data = json.load(f, object_pairs_hook=_pairs)
        except (OSError, UnicodeDecodeError) as e:
            problems.append(f"{label}: 读不了：{e}")
            continue
        except json.JSONDecodeError as e:
            problems.append(f"{label}: 不是合法的 JSON：第 {e.lineno} 行第 {e.colno} 列，{e.msg}")
            continue
        found = validate_fragment(code, data, locales, label)
        if found:
            problems.extend(found)
        else:
            fragments[code] = data
    return fragments, problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(
        description="把 src/i18n/extensions/<代号>.json 合进 src/i18n/messages/<语言>.json 的 extensions.<代号>",
    )
    ap.add_argument("--check", action="store_true", help="不写文件；合并会改动文件时退出码 3 并列出")
    ap.add_argument("--root", default=common.CODEG, help="codeg 工作树（默认 $CODEG）")
    ap.add_argument("--fragments", help="片段目录（默认 <root>/src/i18n/extensions）")
    ap.add_argument("--messages", help="语言文件目录（默认 <root>/src/i18n/messages）")
    ap.add_argument("-q", "--quiet", action="store_true")
    args = ap.parse_args(argv)

    frag_dir = args.fragments or os.path.join(args.root, "src", "i18n", "extensions")
    msg_dir = args.messages or os.path.join(args.root, "src", "i18n", "messages")
    if not os.path.isdir(msg_dir):
        print(f"错误：没有语言文件目录 {msg_dir}", file=sys.stderr)
        return EXIT_USAGE
    locales = sorted(n[: -len(".json")] for n in os.listdir(msg_dir) if n.endswith(".json"))
    if not locales:
        print(f"错误：{msg_dir} 里没有语言文件", file=sys.stderr)
        return EXIT_USAGE
    if not os.path.isdir(frag_dir):
        if not args.quiet:
            print(f"没有片段目录 {frag_dir}，不用合并")
        return 0

    fragments, problems = load_fragments(frag_dir, locales, args.root)
    if problems:
        print(f"i18n 片段有 {len(problems)} 处问题，没有写任何文件：", file=sys.stderr)
        for p in problems:
            print(f"  {p}", file=sys.stderr)
        return EXIT_INVALID

    changed, orphans = [], {}
    try:
        plans = []
        for loc in locales:
            path = os.path.join(msg_dir, f"{loc}.json")
            with open(path, encoding="utf-8", newline="") as f:
                text = f.read()
            subtrees = {code: fragments[code][loc] for code in sorted(fragments)}
            new, left = merge_into(text, subtrees, os.path.basename(path))
            for code in left:
                orphans.setdefault(code, []).append(loc)
            # Self-check: the result parses to the old content plus the subtrees.
            expected = json.loads(text)
            if subtrees:
                ext = expected.setdefault("extensions", {})
                for code, sub in subtrees.items():
                    ext[code] = sub
            if json.loads(new) != expected:
                raise ToolError(f"{path}: 合并结果和预期不一致（脚本的 bug），没有写文件")
            if new != text:
                plans.append((path, new))
        for path, new in plans:
            changed.append(path)
            if not args.check:
                common.write_atomic(path, new)
    except (OSError, ValueError, ToolError) as e:
        print(f"错误：{e}", file=sys.stderr)
        return EXIT_USAGE

    for code, locs in sorted(orphans.items()):
        where = "所有语言文件" if len(locs) == len(locales) else "、".join(locs)
        print(f"提示：extensions.{code} 没有对应的片段文件（{where}里有），保留不动", file=sys.stderr)
    names = "、".join(sorted(fragments)) or "（无）"
    if args.check:
        if changed:
            print(f"合并会改动 {len(changed)} 个文件（片段：{names}）：")
            for p in changed:
                print(f"  {p}")
            return EXIT_WOULD_CHANGE
        if not args.quiet:
            print(f"语言文件已是最新（片段：{names}）")
        return 0
    if not args.quiet:
        if changed:
            print(f"合并了片段 {names}，改了 {len(changed)} 个语言文件：")
            for p in changed:
                print(f"  {p}")
        else:
            print(f"语言文件已是最新（片段：{names}）")
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Layering check for splitting the root crate (`codeg_lib`) into
codeg-core / codeg-acp / codeg-work / codeg-harness / codeg-personal-agent.

Wave 1 of the split keeps one crate and only decouples it in place; this
script is what says "done": every module of `src/` is assigned to a future
crate by `scripts/layering.txt`, and no code may reach a module or item that
will end up in a crate its own crate cannot depend on. Text analysis only (no
compiler), so it is a guard against known kinds of edges, not a proof; the
compiler has the last word once the crates exist (wave 2), after which this
script and layering.txt are deleted.

Checks:
  * references: `crate::…`, `super::…`, `self::…`, `use` trees (nested
    groups too), paths through module aliases (`use crate::a::b; b::x`) and
    child modules (`child::x`). A path is fine when the module it goes
    through is available to the referencing crate. A path through an
    upper-layer module is a violation even when the item it names really
    lives lower (re-export) or in an already split-out crate (codeg_protocol,
    codeg_history, …): in wave 2 the upper module's re-export does not exist
    in the lower crate. The report names the defining path to use instead.
  * impl ownership: an inherent `impl X` must sit in X's crate; a trait impl
    needs the trait, the self type or one of the trait's type arguments to
    belong to the impl's crate (the orphan rule).

Test code (`#[cfg(test)]`-gated modules and items, and any cfg that implies
`test`, e.g. `all(test, unix)`) is reported separately from production code;
the rules are the same.

Usage:
  python3 scripts/check-layering.py              # report, exit 1 on violations
  python3 scripts/check-layering.py --json out.json
  python3 scripts/check-layering.py --self-test
"""
import argparse
import bisect
import collections
import json
import os
import re
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))

# Crates already split out of the root package (phases 1-2) and third-party
# crates are "external": paths into them are never violations by themselves.
L0_CRATES = {
    "codeg_base",
    "codeg_protocol",
    "codeg_db_schema",
    "codeg_history",
    "codeg_mcp",
    "codeg_cli",
    "codeg_computer_helper",
}

# --------------------------------------------------------------------------
# lexing: blank out comments, string and char literals (offsets preserved)
# --------------------------------------------------------------------------

_TOK = re.compile(r"//|/\*|b?r#*\"|b?\"|'")
_CHAR = re.compile(r"'(?:\\(?:[nrt\\0'\"]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]{1,6}\})|[^\\'\n])'")
_STR_END = re.compile(r'\\.|"', re.S)
_NONNL = re.compile(r"[^\n]")


def _ws(text):
    return _NONNL.sub(" ", text)


def blank(s):
    out = []
    i = 0
    n = len(s)
    while True:
        m = _TOK.search(s, i)
        if not m:
            out.append(s[i:])
            break
        j = m.start()
        t = m.group()
        if t[0] in "br" and j > 0 and (s[j - 1].isalnum() or s[j - 1] == "_"):
            out.append(s[i : j + 1])
            i = j + 1
            continue
        out.append(s[i:j])
        if t == "//":
            e = s.find("\n", j)
            e = n if e < 0 else e
            out.append(_ws(s[j:e]))
            i = e
        elif t == "/*":
            d = 0
            k = j
            while k < n:
                if s.startswith("/*", k):
                    d += 1
                    k += 2
                elif s.startswith("*/", k):
                    d -= 1
                    k += 2
                    if d == 0:
                        break
                else:
                    k += 1
            out.append(_ws(s[j:k]))
            i = k
        elif t == "'":
            cm = _CHAR.match(s, j)
            if cm:
                out.append("'" + " " * (cm.end() - j - 2) + "'")
                i = cm.end()
            else:
                out.append("'")
                i = j + 1
        elif "r" in t:
            hashes = t.count("#")
            end = '"' + "#" * hashes
            e = s.find(end, m.end())
            e = n if e < 0 else e + len(end)
            out.append(t + _ws(s[m.end() : max(m.end(), e - len(end))]) + s[max(m.end(), e - len(end)) : e])
            i = e
        else:
            k = m.end()
            while True:
                q = _STR_END.search(s, k)
                if not q:
                    k = n
                    break
                k = q.end()
                if q.group() == '"':
                    break
            out.append(t + _ws(s[m.end() : max(m.end(), k - 1)]) + s[max(m.end(), k - 1) : k])
            i = k
    r = "".join(out)
    assert len(r) == len(s)
    return r


def match_close(code, i, open_ch, close_ch):
    """code[i] == open_ch; return the index after its matching close."""
    d = 0
    for m in re.compile(re.escape(open_ch) + "|" + re.escape(close_ch)).finditer(code, i):
        if m.group() == open_ch:
            d += 1
        else:
            d -= 1
            if d == 0:
                return m.end()
    return len(code)


# --------------------------------------------------------------------------
# cfg predicates
# --------------------------------------------------------------------------


def _cfg_parse(text):
    """Parse a cfg predicate into nested tuples: ('all', [...]), ('not', x),
    ('test',), ('other',)."""
    toks = re.findall(r"\w+|\(|\)|,|=|\"[^\"]*\"|\S", text)
    pos = [0]

    def parse():
        if pos[0] >= len(toks):
            return ("other",)
        t = toks[pos[0]]
        pos[0] += 1
        if t in ("all", "any", "not") and pos[0] < len(toks) and toks[pos[0]] == "(":
            pos[0] += 1
            args = []
            while pos[0] < len(toks) and toks[pos[0]] != ")":
                if toks[pos[0]] == ",":
                    pos[0] += 1
                    continue
                args.append(parse())
            pos[0] += 1
            if t == "not":
                return ("not", args[0] if args else ("other",))
            return (t, args)
        if pos[0] < len(toks) and toks[pos[0]] == "=":
            pos[0] += 2
            return ("other",)
        return ("test",) if t == "test" else ("other",)

    return parse()


def cfg_implies_test(text):
    def imp(p):
        k = p[0]
        if k == "test":
            return True
        if k == "all":
            return any(imp(x) for x in p[1])
        if k == "any":
            return bool(p[1]) and all(imp(x) for x in p[1])
        return False

    return imp(_cfg_parse(text))


_ATTR = re.compile(r"#\s*\[")


def attrs_before(code, pos):
    """Attribute texts (inside #[...]) directly preceding pos (skipping
    whitespace and `pub(...)` / keywords is the caller's job)."""
    out = []
    j = pos
    while True:
        k = j
        while k > 0 and code[k - 1].isspace():
            k -= 1
        if k == 0 or code[k - 1] != "]":
            break
        # find the matching '#[' backwards
        d = 0
        m = k - 1
        while m >= 0:
            c = code[m]
            if c == "]":
                d += 1
            elif c == "[":
                d -= 1
                if d == 0:
                    break
            m -= 1
        h = m - 1
        while h >= 0 and code[h].isspace():
            h -= 1
        if h < 0 or code[h] != "#":
            break
        out.append(code[m + 1 : k - 1])
        j = h
    return out, j


def attrs_imply_test(attrs):
    for a in attrs:
        a = a.strip()
        if a.startswith("cfg") and not a.startswith("cfg_attr"):
            inner = a[a.find("(") + 1 : a.rfind(")")]
            if cfg_implies_test(inner):
                return True
    return False


# --------------------------------------------------------------------------
# source files and the module tree
# --------------------------------------------------------------------------


class SrcFile:
    def __init__(self, path, modpath, is_test):
        self.path = path
        self.modpath = tuple(modpath)
        self.file_test = is_test
        self.raw = open(path, encoding="utf-8", errors="replace").read()
        self.code = blank(self.raw)
        self.nl = [m.start() for m in re.finditer("\n", self.raw)]
        self.crate = None
        self._scan_structure()

    def line(self, pos):
        return bisect.bisect_left(self.nl, pos) + 1

    def _scan_structure(self):
        code = self.code
        # inner #![cfg(test)] at the top of a file
        for m in re.finditer(r"#!\s*\[\s*cfg\s*\(", code):
            a = code[m.end() - 1 : match_close(code, m.end() - 1, "(", ")")]
            if cfg_implies_test(a[1:-1]):
                self.file_test = True
        # braces: inline modules and module-level segments
        self.inline_mods = []  # (start, end, path_suffix tuple, is_test)
        self.segments = []  # (start, end, path_suffix) of module-level text
        self.test_ranges = []
        stack = []  # (kind, suffix, is_test)
        suffix = ()
        seg_start = 0
        prev = 0
        for m in re.finditer(r"[{};]", code):
            p = m.start()
            ch = m.group()
            at_module_level = not stack or stack[-1][0] == "mod"
            if ch == ";":
                prev = p + 1
                continue
            if ch == "{":
                header = code[prev:p]
                mm = re.search(r"(?:\bpub(?:\s*\([^)]*\))?\s+)?\bmod\s+(\w+)\s*$", header)
                if mm and at_module_level:
                    attrs, _ = attrs_before(code, prev + mm.start())
                    is_test = attrs_imply_test(attrs) or (stack and stack[-1][2])
                    if at_module_level:
                        self.segments.append((seg_start, p, suffix))
                    suffix = suffix + (mm.group(1),)
                    stack.append(("mod", suffix, is_test, p))
                    seg_start = p + 1
                else:
                    if at_module_level:
                        self.segments.append((seg_start, p, suffix))
                    stack.append(("block", suffix, stack[-1][2] if stack else False, p))
                prev = p + 1
            else:  # '}'
                if not stack:
                    prev = p + 1
                    continue
                kind, suf, is_test, start = stack.pop()
                if kind == "mod":
                    self.segments.append((seg_start, p, suf))
                    self.inline_mods.append((start, p + 1, suf, is_test))
                    if is_test:
                        self.test_ranges.append((start, p + 1))
                    suffix = stack[-1][1] if stack else ()
                    seg_start = p + 1
                else:
                    if not stack or stack[-1][0] == "mod":
                        seg_start = p + 1
                prev = p + 1
        self.segments.append((seg_start, len(code), suffix))
        # cfg(test)-gated items
        for m in re.finditer(r"#\s*\[\s*cfg\s*\(", code):
            a_end = match_close(code, m.end() - 1, "(", ")")
            if not cfg_implies_test(code[m.end() : a_end - 1]):
                continue
            close = code.find("]", a_end)
            if close < 0:
                continue
            self.test_ranges.append((m.start(), item_end(code, close + 1)))
        self.test_ranges.sort()

    def scope_at(self, pos):
        """Inline module suffix at pos."""
        best = ()
        for s, e, suf, _ in self.inline_mods:
            if s <= pos < e and len(suf) > len(best):
                best = suf
        return best

    def is_test_at(self, pos):
        if self.file_test:
            return True
        for s, e in self.test_ranges:
            if s <= pos < e:
                return True
            if s > pos:
                break
        return False


def item_end(code, pos):
    """End of the item starting at pos (after its attributes)."""
    n = len(code)
    # skip further attributes
    while True:
        m = re.compile(r"\s*#\s*\[").match(code, pos)
        if not m:
            break
        pos = match_close(code, m.end() - 1, "[", "]")
    m = re.compile(r"\s*(?:pub(?:\s*\([^)]*\))?\s+)?(\w+)").match(code, pos)
    kw = m.group(1) if m else ""
    semi_kinds = {"use", "const", "static", "type", "let", "extern"}
    item_kinds = semi_kinds | {"fn", "impl", "struct", "enum", "union", "trait", "mod", "macro_rules", "async", "unsafe"}
    depth = 0
    for t in re.compile(r"[(){}\[\];,]").finditer(code, pos):
        c = t.group()
        if c == ",":
            # a field, variant or match arm: ends at the comma
            if depth == 0 and kw not in item_kinds:
                return t.start()
            continue
        if c in "([":
            depth += 1
        elif c in ")]":
            depth -= 1
        elif c == "{":
            if kw in semi_kinds:
                depth += 1
                continue
            if depth == 0:
                return match_close(code, t.start(), "{", "}")
            depth += 1
        elif c == "}":
            depth -= 1
            if depth < 0:
                return t.start()
        elif c == ";" and depth == 0:
            return t.end()
    return n


_MOD_DECL = re.compile(r"(?:\bpub(?:\s*\([^)]*\))?\s+)?\bmod\s+(\w+)\s*;")


def build_module_tree(src):
    files = {}
    lib = os.path.join(src, "lib.rs")

    def visit(path, modpath, is_test, mod_rs):
        if not os.path.exists(path) or path in files:
            return
        f = SrcFile(path, modpath, is_test)
        files[path] = f
        for m in _MOD_DECL.finditer(f.code):
            name = m.group(1)
            attrs, _ = attrs_before(f.code, m.start())
            child_test = f.file_test or attrs_imply_test(attrs) or f.is_test_at(m.start())
            inline = f.scope_at(m.start())
            pattr = None
            # path attribute value lives in the raw text (strings are blanked)
            raw_attrs, _ = attrs_before(f.raw, m.start())
            for a in raw_attrs:
                pm = re.match(r'\s*path\s*=\s*"([^"]+)"\s*$', a)
                if pm:
                    pattr = pm.group(1)
            d = os.path.dirname(path)
            if pattr:
                cands = [os.path.normpath(os.path.join(d, *inline, pattr)), os.path.normpath(os.path.join(d, pattr))]
            else:
                base = d if mod_rs else os.path.join(d, os.path.basename(path)[:-3])
                base = os.path.join(base, *inline)
                cands = [os.path.join(base, name + ".rs"), os.path.join(base, name, "mod.rs")]
            for c in cands:
                if os.path.exists(c):
                    visit(c, modpath + inline + (name,), child_test, os.path.basename(c) == "mod.rs" if not pattr else False)
                    break

    visit(lib, (), False, True)
    return files


# --------------------------------------------------------------------------
# layering
# --------------------------------------------------------------------------


class Layering:
    def __init__(self, path):
        self.deps = {}
        self.prefixes = {}
        self.allow = []
        self.root_crate = None
        for ln, line in enumerate(open(path, encoding="utf-8"), 1):
            line = line.split("#", 1)[0].strip()
            if not line:
                continue
            parts = line.split()
            if parts[0] == "@crate":
                self.deps[parts[1]] = parts[2:]
                if "*" in parts[2:]:
                    self.root_crate = parts[1]
            elif parts[0] == "@allow":
                self.allow.append((parts[1], parts[2]))
            else:
                if len(parts) != 2:
                    sys.exit(f"layering.txt:{ln}: expected `module::path crate`")
                if parts[1] not in self.deps:
                    sys.exit(f"layering.txt:{ln}: unknown crate {parts[1]}")
                key = () if parts[0] == "crate" else tuple(parts[0].split("::"))
                self.prefixes[key] = parts[1]
        if not self.root_crate:
            sys.exit("layering.txt: one `@crate NAME *` line (the root package) is required")
        self.allowed = {}
        for c in self.deps:
            seen = {c}
            todo = [c]
            while todo:
                x = todo.pop()
                for d in self.deps.get(x, []):
                    if d == "*":
                        seen |= set(self.deps)
                    elif d not in seen:
                        seen.add(d)
                        todo.append(d)
            self.allowed[c] = seen

    def crate_of(self, modpath):
        for k in range(len(modpath), -1, -1):
            c = self.prefixes.get(tuple(modpath[:k]))
            if c:
                return c
        return self.root_crate

    def can_use(self, a, b):
        return b in self.allowed[a]

    def allowed_edge(self, from_mod, to_mod):
        f = "::".join(from_mod)
        t = "::".join(to_mod)
        for a, b in self.allow:
            if (f == a or f.startswith(a + "::")) and (t == b or t.startswith(b + "::")):
                return True
        return False


# --------------------------------------------------------------------------
# items, use trees, resolution
# --------------------------------------------------------------------------

_ITEM = re.compile(
    r"\b(?:pub(?:\s*\([^)]*\))?\s+)?(?:(?:async|unsafe|const|default|extern(?:\s+\"\s*\")?)\s+)*"
    r"(struct|enum|union|type|trait|fn|const|static|macro_rules\s*!)\s+(\w+)"
)
_USE = re.compile(r"(?<![\w:])(pub(?:\s*\([^)]*\))?\s+)?use\s+([^;]*);")


def expand_use(tree):
    """'a::{b, c::{d as e, *}}' -> [(['a','b'], 'b'), (['a','c','d'], 'e'),
    (['a','c','*'], None)]"""
    tree = re.sub(r"\s+", " ", tree).strip()
    out = []

    def rec(prefix, t):
        t = t.strip()
        if not t:
            return
        i = t.find("{")
        if i >= 0:
            head = t[:i].strip()
            head = head[:-2] if head.endswith("::") else head
            pre = prefix + [x for x in head.split("::") if x] if head else prefix
            body = t[i + 1 : t.rfind("}")]
            parts = []
            d = 0
            cur = ""
            for c in body:
                if c == "{":
                    d += 1
                elif c == "}":
                    d -= 1
                if c == "," and d == 0:
                    parts.append(cur)
                    cur = ""
                else:
                    cur += c
            parts.append(cur)
            for p in parts:
                rec(pre, p)
            return
        alias = None
        m = re.match(r"(.*?)\s+as\s+(\w+)$", t)
        if m:
            t, alias = m.group(1), m.group(2)
        segs = prefix + [x.strip() for x in t.split("::") if x.strip()]
        if not segs:
            return
        if segs[-1] == "self":
            segs = segs[:-1]
            if not segs:
                return
        if segs[-1] == "*":
            out.append((segs, None))
        else:
            out.append((segs, alias or segs[-1]))

    rec([], tree.lstrip(":"))
    return out


class Module:
    def __init__(self, path, file, crate, is_test):
        self.path = path
        self.file = file
        self.crate = crate
        self.is_test = is_test
        self.items = {}  # name -> kind
        self.children = set()
        self.reexports = {}  # name -> absolute target (tuple) or ('@ext', ...)
        self.globs = []  # absolute target module tuples or ('@ext', ...)
        self.imports = {}  # all `use` names -> target (for scope lookup)
        self.import_globs = []


class Index:
    def __init__(self, src, layering):
        self.src = src
        self.lay = layering
        self.files = build_module_tree(src)
        self.modules = {}
        for f in self.files.values():
            f.crate = layering.crate_of(f.modpath)
            self.modules[f.modpath] = Module(f.modpath, f, f.crate, f.file_test)
            for s, e, suf, t in f.inline_mods:
                mp = f.modpath + suf
                if mp not in self.modules:
                    self.modules[mp] = Module(mp, f, f.crate, f.file_test or t)
        for mp in list(self.modules):
            if mp:
                parent = self.modules.get(mp[:-1])
                if parent:
                    parent.children.add(mp[-1])
        self.by_name = collections.defaultdict(set)
        for f in self.files.values():
            self._index_file(f)
        # the crate of every module subtree, for facade availability
        self.subtree_crates = collections.defaultdict(set)
        for mp, mod in self.modules.items():
            for k in range(len(mp) + 1):
                self.subtree_crates[mp[:k]].add(mod.crate)

    # ---- indexing
    def _index_file(self, f):
        code = f.code
        for s, e, suf in f.segments:
            mod = self.modules.get(f.modpath + suf)
            if mod is None:
                continue
            seg = code[s:e]
            for m in _ITEM.finditer(seg):
                kind = re.sub(r"\s", "", m.group(1))
                mod.items[m.group(2)] = kind
                if kind in ("struct", "enum", "union", "type", "trait"):
                    self.by_name[m.group(2)].add(mod.path)
        for m in _USE.finditer(code):
            mp = f.modpath + f.scope_at(m.start())
            mod = self.modules.get(mp)
            if mod is None:
                continue
            is_pub = bool(m.group(1))
            for segs, alias in expand_use(m.group(2)):
                if alias is None:
                    segs = segs[:-1]  # the trailing `*`
                tgt = self.absolutize(segs, mp, mod)
                if tgt is None:
                    continue
                if alias is None:
                    mod.import_globs.append(tgt)
                    if is_pub:
                        mod.globs.append(tgt)
                else:
                    mod.imports[alias] = tgt
                    if is_pub:
                        mod.reexports[alias] = tgt

    def absolutize(self, segs, cur, curmod=None):
        """Turn a path as written in module `cur` into ('crate', …) or
        ('@ext', crate, …). None when it is not ours to check (std, tokio…)."""
        if not segs:
            return None
        h = segs[0]
        if h in ("crate", "$crate"):
            return ("crate",) + tuple(segs[1:])
        if h == "self":
            return ("crate",) + cur + tuple(segs[1:])
        if h == "super":
            base = list(cur)
            k = 0
            while k < len(segs) and segs[k] == "super":
                if base:
                    base.pop()
                k += 1
            return ("crate",) + tuple(base) + tuple(segs[k:])
        if h in L0_CRATES:
            return ("@ext",) + tuple(segs)
        if h == "" or h in ("std", "core", "alloc"):
            return None
        mod = self.modules.get(cur)
        if mod is not None and h in mod.children:
            return ("crate",) + cur + tuple(segs)
        return None

    # ---- resolution
    def split_module(self, abspath):
        """('crate', a, b, c, …) -> (module tuple, rest list)."""
        segs = list(abspath[1:])
        mp = ()
        i = 0
        while i < len(segs) and (mp + (segs[i],)) in self.modules:
            mp = mp + (segs[i],)
            i += 1
        return mp, segs[i:]

    def resolve_item(self, mp, name, depth=0):
        """Where `name` in module mp is defined: ('int', module) / ('ext', path)
        / None."""
        if depth > 12:
            return None
        mod = self.modules.get(mp)
        if mod is None:
            return None
        if name in mod.items or name in mod.children:
            return ("int", mp)
        t = mod.reexports.get(name)
        if t is not None:
            return self.resolve_path(t, depth + 1)
        ext = None
        for g in mod.globs:
            if g[0] == "@ext":
                ext = ("ext", "::".join(g[1:]) + "::" + name + " (via a glob re-export)")
                continue
            gm, rest = self.split_module(g)
            if not rest:
                r = self.resolve_item(gm, name, depth + 1)
                if r:
                    return r
        return ext

    def resolve_path(self, t, depth=0):
        if t[0] == "@ext":
            return ("ext", "::".join(t[1:]))
        mp, rest = self.split_module(t)
        if not rest:
            return ("int", mp)
        return self.resolve_item(mp, rest[0], depth)

    def module_available(self, mp, crate):
        """Can code in `crate` name module mp (as a module)?"""
        if self.lay.can_use(crate, self.modules[mp].crate):
            return True
        # a facade: some part of the subtree lives in a usable crate
        return any(self.lay.can_use(crate, c) for c in self.subtree_crates[mp])

    def check_path(self, abspath, crate, from_mod):
        """None if fine, else (kind, through_module, note)."""
        if abspath[0] == "@ext":
            return None
        mp, rest = self.split_module(abspath)
        if self.lay.allowed_edge(from_mod, mp):
            return None
        if not rest:
            if self.module_available(mp, crate):
                return None
            return ("up", mp, "module " + fmt_mod(mp) + " is in " + self.modules[mp].crate)
        mod = self.modules[mp]
        if self.lay.can_use(crate, mod.crate):
            return None
        r = self.resolve_item(mp, rest[0])
        if not mp and r is not None and r[0] == "ext":
            # `crate::paths` and the like: every new crate re-exports the
            # split-out crates' top-level modules at its root, as lib.rs does.
            return None
        through = fmt_mod(mp)
        if r is None:
            return ("up", mp, f"{through}::{rest[0]} ({mod.crate})")
        if r[0] == "ext":
            return ("l0", mp, f"re-export of {r[1]}: use that path directly")
        dmod = self.modules[r[1]]
        if self.lay.can_use(crate, dmod.crate):
            return ("path", mp, f"defined in {fmt_mod(r[1])} ({dmod.crate}): use that path, not the {mod.crate} re-export")
        return ("up", mp, f"{fmt_mod(r[1])}::{rest[0]} is in {dmod.crate}")

    # ---- scope lookup for impl headers
    def lookup_type(self, f, pos, name):
        """Resolve a bare type/trait name at pos: ('int', module) / 'ext' /
        None (unknown)."""
        mp = f.modpath + f.scope_at(pos)
        seen = set()
        while True:
            mod = self.modules.get(mp)
            if mod is None or mp in seen:
                return None
            seen.add(mp)
            if name in mod.items:
                return ("int", mp)
            t = mod.imports.get(name)
            if t is not None:
                return self.resolve_path(t) or "ext"
            for g in mod.import_globs:
                if g[0] == "@ext":
                    continue
                gm, rest = self.split_module(g)
                if not rest:
                    r = self.resolve_item(gm, name)
                    if r:
                        return r
            # inline module: fall back to the parent scope (`use super::*`)
            if len(mp) > len(f.modpath):
                mp = mp[:-1]
                continue
            return "ext"


def fmt_mod(mp):
    return "::".join(mp) if mp else "crate"


# --------------------------------------------------------------------------
# reference scanning
# --------------------------------------------------------------------------

def _path_segments(code, start):
    """Read a path starting at `start` (may contain one trailing use-group);
    returns list of segment strings (stops at a group '{')."""
    m = re.compile(r"(?:\$?\w+)(?:\s*::\s*\w+)*").match(code, start)
    if not m:
        return [], start
    segs = [x.strip() for x in re.split(r"::", m.group()) if x.strip()]
    return segs, m.end()


def scan_references(idx, f):
    """Yield (pos, abspath tuple, text) for every crate-internal path in f."""
    code = f.code
    use_spans = []
    for m in _USE.finditer(code):
        use_spans.append((m.start(), m.end()))
        cur = f.modpath + f.scope_at(m.start())
        mod = idx.modules.get(cur)
        for segs, alias in expand_use(m.group(2)):
            if segs and segs[-1] == "*":
                segs = segs[:-1]
            t = idx.absolutize(segs, cur, mod)
            if t and t[0] == "crate":
                yield m.start(), t, "use " + "::".join(segs)
    use_spans.sort()
    starts = [s for s, _ in use_spans]

    def in_use(p):
        k = bisect.bisect_right(starts, p) - 1
        return k >= 0 and use_spans[k][0] <= p < use_spans[k][1]

    for m in re.finditer(r"(?<![\w:$])(\$?crate|self|super)\s*::", code):
        p = m.start()
        if in_use(p):
            continue
        segs, _ = _path_segments(code, p)
        if len(segs) < 2:
            continue
        cur = f.modpath + f.scope_at(p)
        t = idx.absolutize(segs, cur)
        if t and t[0] == "crate":
            yield p, t, "::".join(segs)
    # paths through child modules and module aliases (`use crate::a::b; b::x`)
    heads = collections.defaultdict(dict)  # scope -> name -> abs module
    for mp, mod in idx.modules.items():
        if mod.file is not f:
            continue
        for c in mod.children:
            heads[mp][c] = ("crate",) + mp + (c,)
        for name, t in mod.imports.items():
            if t[0] != "crate":
                continue
            tm, rest = idx.split_module(t)
            if not rest and tm:
                heads[mp][name] = ("crate",) + tm
    names = set()
    for d in heads.values():
        names |= set(d)
    if not names:
        return
    rx = re.compile(r"(?<![\w:$.])(" + "|".join(sorted(map(re.escape, names), key=len, reverse=True)) + r")\s*::\s*\w")
    for m in rx.finditer(code):
        p = m.start()
        if in_use(p):
            continue
        name = m.group(1)
        cur = f.modpath + f.scope_at(p)
        base = None
        scope = cur
        while True:
            base = heads.get(scope, {}).get(name)
            if base or len(scope) <= len(f.modpath):
                break
            scope = scope[:-1]
        if not base:
            continue
        segs, _ = _path_segments(code, p)
        if len(segs) < 2:
            continue
        yield p, base + tuple(segs[1:]), "::".join(segs)


# --------------------------------------------------------------------------
# impl ownership
# --------------------------------------------------------------------------

_IMPL = re.compile(r"(?:^|(?<=[;{}\]]))\s*(?:unsafe\s+)?impl\b", re.M)
_FUNDAMENTAL = {"Box", "Pin"}


def _split_top(text, sep=","):
    parts = []
    d = 0
    cur = ""
    i = 0
    while i < len(text):
        c = text[i]
        if text.startswith("->", i):
            cur += "->"
            i += 2
            continue
        if c in "<([":
            d += 1
        elif c in ">)]":
            d -= 1
        if c == sep and d == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += c
        i += 1
    parts.append(cur)
    return [p.strip() for p in parts if p.strip()]


def _type_path(t):
    """'&'a mut crate::x::Foo<Bar>' -> (segments, generic args text)."""
    t = t.strip()
    t = re.sub(r"^(?:&\s*(?:'\w+\s+)?(?:mut\s+)?)+", "", t)
    t = re.sub(r"^(?:dyn|mut)\s+", "", t)
    if not t or t[0] in "([":
        return None, ""
    m = re.match(r"((?:\$?\w+\s*::\s*)*\w+)\s*(<.*>)?\s*$", t, re.S)
    if not m:
        return None, ""
    segs = [x.strip() for x in m.group(1).split("::")]
    args = m.group(2)[1:-1] if m.group(2) else ""
    return segs, args


def check_impls(idx, f):
    code = f.code
    out = []
    for m in _IMPL.finditer(code):
        p = m.end()
        # generics
        params = set()
        q = p
        while q < len(code) and code[q].isspace():
            q += 1
        if q < len(code) and code[q] == "<":
            e = _match_angle(code, q)
            for part in _split_top(code[q + 1 : e - 1]):
                pm = re.match(r"(?:const\s+)?(\w+)", part)
                if pm:
                    params.add(pm.group(1))
            q = e
        # header up to the body
        depth = 0
        h = q
        while h < len(code):
            c = code[h]
            if code.startswith("->", h):
                h += 2
                continue
            if c in "<(":
                depth += 1
            elif c in ">)":
                depth -= 1
            elif c == "{" and depth <= 0:
                break
            elif c == ";" and depth <= 0:
                break
            h += 1
        header = code[q:h]
        wm = re.search(r"\bwhere\b", header)
        if wm:
            header = header[: wm.start()]
        header = header.strip()
        parts = _split_for(header)
        line = f.line(m.end())
        if len(parts) == 1:
            segs, _ = _type_path(parts[0])
            if not segs or (len(segs) == 1 and segs[0] in params):
                continue
            r = _resolve_type(idx, f, m.end(), segs)
            if r and r[0] == "int":
                owner = idx.modules[r[1]].crate
                if owner != f.crate:
                    out.append((m.end(), f"inherent `impl {segs[-1]}` belongs in {owner} ({fmt_mod(r[1])}), not {f.crate}"))
            continue
        trait_txt, self_txt = parts
        trait_txt = trait_txt.lstrip("!").strip()
        tsegs, targs = _type_path(trait_txt)
        if not tsegs:
            continue
        participants = []
        tr = _resolve_type(idx, f, m.end(), tsegs)
        participants.append(("trait " + tsegs[-1], tr))

        def peel(t):
            segs, args = _type_path(t)
            while segs and segs[-1] in _FUNDAMENTAL and args:
                segs, args = _type_path(_split_top(args)[0])
            return segs

        ssegs = peel(self_txt)
        if ssegs and not (len(ssegs) == 1 and ssegs[0] in params):
            participants.append(("type " + ssegs[-1], _resolve_type(idx, f, m.end(), ssegs)))
        for a in _split_top(targs):
            asegs = peel(a)
            if asegs and not (len(asegs) == 1 and asegs[0] in params) and not a.startswith("'"):
                participants.append(("arg " + asegs[-1], _resolve_type(idx, f, m.end(), asegs)))
        local = any(r and r[0] == "int" and idx.modules[r[1]].crate == f.crate for _, r in participants)
        ours = [(n, r) for n, r in participants if r and r[0] == "int"]
        if not local and ours:
            desc = ", ".join(f"{n} in {idx.modules[r[1]].crate}" for n, r in ours)
            out.append((m.end(), f"orphan impl `{trait_txt} for {self_txt.strip()}` in {f.crate}: {desc}"))
    return out


def _match_angle(code, i):
    d = 0
    j = i
    while j < len(code):
        if code.startswith("->", j):
            j += 2
            continue
        c = code[j]
        if c == "<":
            d += 1
        elif c == ">":
            d -= 1
            if d == 0:
                return j + 1
        j += 1
    return len(code)


def _split_for(header):
    d = 0
    i = 0
    while i < len(header):
        if header.startswith("->", i):
            i += 2
            continue
        c = header[i]
        if c in "<([":
            d += 1
        elif c in ">)]":
            d -= 1
        elif d == 0 and re.match(r"\bfor\b(?!\s*<)", header[i:]) and (i == 0 or not (header[i - 1].isalnum() or header[i - 1] == "_")):
            return [header[:i].strip(), header[i + 3 :].strip()]
        i += 1
    return [header]


def _resolve_type(idx, f, pos, segs):
    cur = f.modpath + f.scope_at(pos)
    if len(segs) == 1:
        r = idx.lookup_type(f, pos, segs[0])
        return r if isinstance(r, tuple) else None
    head = segs[0]
    t = idx.absolutize(segs, cur)
    if t is None:
        # through an imported module alias
        mod = idx.modules.get(cur)
        while mod is not None:
            if head in mod.imports:
                base = mod.imports[head]
                t = base + tuple(segs[1:])
                break
            if len(mod.path) > len(f.modpath):
                mod = idx.modules.get(mod.path[:-1])
            else:
                break
    if t is None:
        return None
    return idx.resolve_path(t)


# --------------------------------------------------------------------------
# driver
# --------------------------------------------------------------------------


def run(src, layering_path):
    lay = Layering(layering_path)
    idx = Index(src, lay)
    findings = []
    for path in sorted(idx.files):
        f = idx.files[path]
        rel = os.path.relpath(path, os.path.dirname(src))
        seen = set()
        for pos, t, text in scan_references(idx, f):
            from_mod = f.modpath + f.scope_at(pos)
            r = idx.check_path(t, f.crate, from_mod)
            if not r:
                continue
            kind, through, note = r
            line = f.line(pos)
            key = (line, "::".join(t[1:]))
            if key in seen:
                continue
            seen.add(key)
            findings.append(
                {
                    "file": rel,
                    "line": line,
                    "crate": f.crate,
                    "section": "test" if f.is_test_at(pos) else "prod",
                    "kind": kind,
                    "path": text,
                    "through": fmt_mod(through),
                    "through_crate": idx.modules[through].crate,
                    "note": note,
                }
            )
        for pos, note in check_impls(idx, f):
            findings.append(
                {
                    "file": rel,
                    "line": f.line(pos),
                    "crate": f.crate,
                    "section": "impl",
                    "kind": "impl",
                    "path": "",
                    "through": "",
                    "through_crate": "",
                    "note": note,
                }
            )
    return idx, findings


def report(idx, findings, out=sys.stdout):
    for section, title in (("prod", "PRODUCTION"), ("test", "TEST"), ("impl", "IMPL OWNERSHIP")):
        fs = [x for x in findings if x["section"] == section]
        print(f"===== {title}: {len(fs)} =====", file=out)
        by_file = collections.defaultdict(list)
        for x in fs:
            by_file[(x["file"], x["crate"])].append(x)
        for (fn, crate), xs in sorted(by_file.items()):
            print(f"{fn}  [{crate}]", file=out)
            for x in sorted(xs, key=lambda x: x["line"]):
                if section == "impl":
                    print(f"  L{x['line']}: {x['note']}", file=out)
                else:
                    print(f"  L{x['line']}: {x['path']}  [{x['kind']}] {x['note']}", file=out)
    counts = collections.Counter(x["section"] for x in findings)
    crates = collections.Counter(f.crate for f in idx.files.values())
    print(
        f"summary: prod {counts['prod']}, test {counts['test']}, impl {counts['impl']}; "
        f"files per crate: " + ", ".join(f"{c} {n}" for c, n in sorted(crates.items())),
        file=out,
    )


# --------------------------------------------------------------------------
# self-test
# --------------------------------------------------------------------------

_FIXTURE = {
    "lib.rs": """
pub mod low;
pub mod up;
pub use codeg_base::paths;
pub use up::top_fn;
""",
    "low/mod.rs": """
pub mod types;
pub mod child_up;
pub use child_up::Thing;            // low re-exports from an upper child: violation
pub struct LowErr;
pub struct LowApp;
""",
    "low/types.rs": r'''
use crate::{low::{LowErr, LowApp}, up::{self}};   // nested groups; `up` itself is a facade? no: violation
use crate::up::helpers::Helper;                      // violation (prod)
pub fn f() -> &'static str {
    let _s = r#"crate::up::helpers::Nope { } "#;    // raw string: ignored
    let _c = '{';
    up::helpers::call();                             // through module alias: violation
    crate::paths::x();                               // L0 module at the crate root: fine
    crate::top_fn();                                 // root re-export: violation (path)
    ""
}
#[cfg(not(test))]
fn prod_only() { crate::up::helpers::call(); }       // not(test): production
#[cfg(all(test, unix))]
mod unix_tests {
    use super::f;                                    // fine: same file
    fn t() { crate::up::helpers::call(); }           // test violation
}
#[cfg(test)]
fn test_helper() { crate::up::helpers::call(); }     // test violation (item)
''',
    "low/child_up.rs": """
pub struct Thing;
""",
    "up/mod.rs": """
pub mod helpers;
pub mod reexp;
pub fn top_fn() {}
""",
    "up/helpers.rs": """
use crate::low::{LowErr, LowApp};
pub struct Helper;
pub struct UpErr;
pub fn call() {}
impl LowApp { pub fn nope(&self) {} }                // inherent impl on a lower type
impl From<LowErr> for LowApp { fn from(_: LowErr) -> Self { LowApp } }   // orphan
impl From<UpErr> for LowApp { fn from(_: UpErr) -> Self { LowApp } }     // fine: arg is local
impl std::fmt::Display for Helper { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) } }
""",
    "up/reexp.rs": """
pub use crate::low::types::f;
pub use codeg_protocol::acp::question::QuestionSpec;
pub use codeg_protocol::glob_mod::*;
""",
    "low/uses_reexp.rs": "",
}

_FIXTURE_LAYERING = """
@crate lowc
@crate upc lowc
@crate rootc *
low lowc
low::child_up upc
up upc
"""


def self_test():
    d = tempfile.mkdtemp(prefix="layering-selftest-")
    try:
        src = os.path.join(d, "src")
        fx = dict(_FIXTURE)
        fx["low/mod.rs"] += "pub mod uses_reexp;\n"
        fx["low/uses_reexp.rs"] = """
use crate::up::reexp::f;                 // path: defined in low::types
use crate::up::reexp::QuestionSpec;      // l0
use crate::up::reexp::Anything;          // l0 (glob)
"""
        for name, text in fx.items():
            p = os.path.join(src, name)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").write(text)
        lay = os.path.join(d, "layering.txt")
        open(lay, "w").write(_FIXTURE_LAYERING)
        idx, findings = run(src, lay)
        got = sorted((x["file"].split("src/")[-1], x["line"], x["section"], x["kind"]) for x in findings)
        want = sorted(
            [
                ("low/mod.rs", 4, "prod", "up"),
                ("low/types.rs", 2, "prod", "up"),
                ("low/types.rs", 3, "prod", "up"),
                ("low/types.rs", 7, "prod", "up"),
                ("low/types.rs", 9, "prod", "up"),
                ("low/types.rs", 13, "prod", "up"),
                ("low/types.rs", 17, "test", "up"),
                ("low/types.rs", 20, "test", "up"),
                ("low/uses_reexp.rs", 2, "prod", "path"),
                ("low/uses_reexp.rs", 3, "prod", "l0"),
                ("low/uses_reexp.rs", 4, "prod", "l0"),
                ("up/helpers.rs", 6, "impl", "impl"),
                ("up/helpers.rs", 7, "impl", "impl"),
            ]
        )
        if got != want:
            report(idx, findings)
            print("self-test FAILED")
            print("  got: ", got)
            print("  want:", want)
            return 1
        # lexer corner cases
        s = "let a = r##\"x\"# }\"##; let b = '\\''; let c = b'{'; /* /* } */ */ let d = \"\\\"}\";"
        b = blank(s)
        assert "}" not in b, b
        assert cfg_implies_test("all(test, unix)")
        assert not cfg_implies_test("not(test)")
        assert not cfg_implies_test('any(test, feature = "test-utils")')
        assert cfg_implies_test('all(test, feature = "tauri-runtime")')
        assert not cfg_implies_test('feature = "test-utils"')
        print("self-test OK")
        return 0
    finally:
        shutil.rmtree(d)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", default=os.path.join(HERE, "..", "src"))
    ap.add_argument("--layering", default=os.path.join(HERE, "layering.txt"))
    ap.add_argument("--json")
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args()
    if a.self_test:
        sys.exit(self_test())
    idx, findings = run(os.path.abspath(a.src), a.layering)
    report(idx, findings)
    if a.json:
        json.dump(findings, open(a.json, "w"), indent=1, ensure_ascii=False)
    sys.exit(1 if findings else 0)


if __name__ == "__main__":
    main()

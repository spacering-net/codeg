#!/usr/bin/env python3
"""Reference implementation of `contentSha256` (codeg-tree-v1).

Independent of the Rust code in `src/tree_hash.rs`: it follows the
specification written there, and computes the expected values of
`schema/tree-hash-vectors.json`. SRN and the SDK can check their own
implementations against the same vectors.

The algorithm is SRN's `treeHash` (official-website api/harness/files.ts):
sort the files by path (UTF-16 code unit order, JavaScript's `<`), one line
`<x|-> <sha256 of the bytes> <path>` per file, joined with "\\n", SHA-256 of
the whole. Codeg adds one line kind for symbolic links:
`l <sha256 of the UTF-8 target> <path>`.

Usage:
    tree_hash.py DIR                     print the contentSha256 of a directory
    tree_hash.py --vectors FILE          check the vectors' expected values
    tree_hash.py --vectors FILE --write  fill in the expected values
"""

import argparse
import base64
import hashlib
import json
import os
import stat
import sys
import unicodedata

ALGORITHM = "codeg-tree-v1"
MAX_PATH_BYTES = 1024
MAX_SEGMENT_BYTES = 255
DEVICE_NAMES = {"CON", "PRN", "AUX", "NUL"} | {f"COM{i}" for i in range(10)} | {
    f"LPT{i}" for i in range(10)
}
FORBIDDEN = set(':*?"<>|')


class TreeError(Exception):
    """An invalid package: `code` is the vectors' error code."""

    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def is_control(char):
    return unicodedata.category(char) == "Cc"


def path_error(path):
    """The rule `path` breaks, or None for a portable package path."""
    if path == "":
        return "empty"
    if len(path.encode("utf-8")) > MAX_PATH_BYTES:
        return "tooLong"
    if path.startswith("/"):
        return "absolute"
    if "\\" in path:
        return "backslash"
    for segment in path.split("/"):
        if segment == "":
            return "emptySegment"
        if segment in (".", ".."):
            return "dotSegment"
        if len(segment.encode("utf-8")) > MAX_SEGMENT_BYTES:
            return "segmentTooLong"
        if any(is_control(c) or c in FORBIDDEN for c in segment):
            return "forbiddenCharacter"
        if segment.endswith(".") or segment.endswith(" "):
            return "trailingDotOrSpace"
        if segment.split(".")[0].upper() in DEVICE_NAMES:
            return "reservedName"
    return None


def segments_may_alias(a, b):
    """Whether two segments may name the same item on some file system:
    equal ignoring ASCII case, or either has a non-ASCII character or a `~`
    (case folding, Unicode normalization, Windows short names)."""
    return (
        a.lower() == b.lower()
        if a.isascii() and b.isascii() and "~" not in a and "~" not in b
        else True
    )


def may_be_link(path, links):
    """Whether `path` may name one of the package's links."""
    segments = path.split("/")
    for link in links:
        other = link.split("/")
        if len(other) == len(segments) and all(
            segments_may_alias(a, b) for a, b in zip(segments, other)
        ):
            return True
    return False


def resolve_link(link_path, target, links):
    """The lexical target of a link (root = ""), or None when it escapes."""
    if (
        target == ""
        or target.startswith("/")
        or "\\" in target
        or ":" in target
        or "\0" in target
    ):
        return None
    stack = link_path.split("/")[:-1]
    parts = target.split("/")
    for index, part in enumerate(parts):
        if part in ("", "."):
            continue
        if part == "..":
            if not stack:
                return None
            stack.pop()
            continue
        if path_error(part) is not None:
            return None
        stack.append(part)
        if index < len(parts) - 1 and may_be_link("/".join(stack), links):
            return None
    resolved = "/".join(stack)
    if resolved == "" or path_error(resolved) is None:
        return resolved
    return None


def check_entries(entries):
    """Raise TreeError when the entries break a consistency rule."""
    kinds = {}
    spellings = {}

    def note(path):
        folded = path.lower()
        seen = spellings.get(folded)
        if seen is not None and seen != path:
            raise TreeError("caseCollision", f"{seen!r} and {path!r}")
        spellings[folded] = path

    for entry in entries:
        path = entry["path"]
        reason = path_error(path)
        if reason is not None:
            raise TreeError("nonPortablePath", f"{path!r}: {reason}")
        segments = path.split("/")
        prefix = ""
        for segment in segments[:-1]:
            prefix = segment if prefix == "" else prefix + "/" + segment
            kind = kinds.get(prefix)
            if kind in ("file", "symlink"):
                raise TreeError("pathConflict", prefix)
            if kind is None:
                kinds[prefix] = "dir"
                note(prefix)
        kind = kinds.get(path)
        if kind == "dir":
            raise TreeError("pathConflict", path)
        if kind is not None:
            raise TreeError("duplicatePath", path)
        kinds[path] = entry["type"]
        note(path)

    links = {path for path, kind in kinds.items() if kind == "symlink"}
    for entry in entries:
        if entry["type"] == "symlink":
            if resolve_link(entry["path"], entry["target"], links) is None:
                raise TreeError("symlinkEscapes", entry["path"])


def utf16_key(path):
    return path.encode("utf-16-be")


def line(entry):
    if entry["type"] == "file":
        flag = "x" if entry.get("executable") else "-"
        return f"{flag} {sha256_hex(entry['bytes'])} {entry['path']}"
    return f"l {sha256_hex(entry['target'].encode('utf-8'))} {entry['path']}"


def tree_hash(entries):
    """contentSha256 of entries (files carry `bytes`); dirs are ignored."""
    hashed = [e for e in entries if e["type"] in ("file", "symlink")]
    check_entries(hashed)
    ordered = sorted(hashed, key=lambda e: utf16_key(e["path"]))
    text = "\n".join(line(e) for e in ordered)
    return sha256_hex(text.encode("utf-8"))


def walk(root):
    """The entries of a directory, executable bits from the modes."""
    out = []
    pending = [(root, "")]
    while pending:
        directory, rel = pending.pop()
        for name in os.listdir(directory):
            full = os.path.join(directory, name)
            path = name if rel == "" else rel + "/" + name
            info = os.lstat(full)
            if stat.S_ISLNK(info.st_mode):
                out.append({"type": "symlink", "path": path, "target": os.readlink(full)})
            elif stat.S_ISDIR(info.st_mode):
                pending.append((full, path))
            elif stat.S_ISREG(info.st_mode):
                with open(full, "rb") as handle:
                    data = handle.read()
                out.append(
                    {
                        "type": "file",
                        "path": path,
                        "bytes": data,
                        "executable": bool(info.st_mode & 0o111),
                    }
                )
            else:
                raise TreeError("specialFile", path)
    return out


def case_entries(case):
    """A vector case's entries with file bytes decoded."""
    out = []
    for entry in case["entries"]:
        item = dict(entry)
        if entry["type"] == "file":
            if "contentBase64" in entry:
                item["bytes"] = base64.b64decode(entry["contentBase64"])
            else:
                item["bytes"] = entry.get("content", "").encode("utf-8")
        out.append(item)
    return out


def evaluate(case):
    try:
        return {"contentSha256": tree_hash(case_entries(case))}
    except TreeError as error:
        return {"error": error.code}


def run_vectors(path, write):
    with open(path, encoding="utf-8") as handle:
        vectors = json.load(handle)
    failures = 0
    for case in vectors["cases"]:
        result = evaluate(case)
        if write:
            case.pop("contentSha256", None)
            case.pop("error", None)
            case.update(result)
            continue
        expected = {k: case[k] for k in ("contentSha256", "error") if k in case}
        if expected != result:
            failures += 1
            print(f"MISMATCH {case['name']}: expected {expected}, got {result}")
    if write:
        with open(path, "w", encoding="utf-8") as handle:
            json.dump(vectors, handle, ensure_ascii=False, indent=2)
            handle.write("\n")
        print(f"wrote {len(vectors['cases'])} cases to {path}")
        return 0
    print(f"{len(vectors['cases']) - failures} of {len(vectors['cases'])} cases match")
    return 1 if failures else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("dir", nargs="?", help="a package directory to hash")
    parser.add_argument("--vectors", help="a tree-hash-vectors.json file")
    parser.add_argument("--write", action="store_true", help="fill in expected values")
    args = parser.parse_args()
    if args.vectors:
        return run_vectors(args.vectors, args.write)
    if args.dir:
        try:
            print(tree_hash(walk(args.dir)))
            return 0
        except TreeError as error:
            print(f"invalid package ({error.code}): {error}", file=sys.stderr)
            return 1
    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Reference implementation of the grant set, its canonical JSON and the
consent fingerprint (grant set format 1).

Independent of the Rust code in `src/grants.rs`: it follows the
specification written there, and computes the expected values of
`schema/grants-vectors.json`. SRN and the SDK can check their own
implementations against the same vectors.

The input is a manifest that is already valid (this script does not
validate manifests; Codeg's `parse_manifest` and `validate_manifest` do).

Usage:
    grants.py MANIFEST.json [CONTENT_SHA256]   print canonical grant set and fingerprints
    grants.py --vectors FILE                   check the vectors' expected values
    grants.py --vectors FILE --write           fill in the expected values
"""

import argparse
import hashlib
import json
import sys
from decimal import Decimal

GRANTS_FORMAT = 1
MAX_SAFE_INTEGER = 2**53
HIGH_IMPACT_ORDER = ["runsCode", "answersPermissions", "rewritesPrompts", "addsAgentTools"]


# ---------------------------------------------------------------------------
# Canonical JSON (RFC 8785 style)
# ---------------------------------------------------------------------------


def utf16_key(text):
    """Sort key: UTF-16 code unit order (JavaScript's `<`)."""
    return text.encode("utf-16-be")


def es_number(value):
    """A finite double as ECMAScript's Number.prototype.toString writes it."""
    if value == 0 or value != value or value in (float("inf"), float("-inf")):
        return "0"
    sign = "-" if value < 0 else ""
    # repr() gives the shortest digits that read back as the same double.
    digits_tuple = Decimal(repr(abs(value))).normalize().as_tuple()
    digits = "".join(str(d) for d in digits_tuple.digits).rstrip("0") or "0"
    # value = 0.d1d2...dk * 10^n
    k = len(digits)
    n = len(digits_tuple.digits) + digits_tuple.exponent
    if k <= n <= 21:
        body = digits + "0" * (n - k)
    elif 0 < n <= 21:
        body = digits[:n] + "." + digits[n:]
    elif -6 < n <= 0:
        body = "0." + "0" * (-n) + digits
    else:
        e = n - 1
        exponent = f"+{e}" if e >= 0 else str(e)
        body = digits + "e" + exponent if k == 1 else digits[0] + "." + digits[1:] + "e" + exponent
    return sign + body


def canonical_number(value):
    if isinstance(value, bool):
        raise TypeError("booleans are not numbers")
    if isinstance(value, int):
        if abs(value) <= MAX_SAFE_INTEGER:
            return str(value)
        return es_number(float(value))
    return es_number(value)


def canonical_string(text):
    out = ['"']
    for char in text:
        code = ord(char)
        if char == '"':
            out.append('\\"')
        elif char == "\\":
            out.append("\\\\")
        elif char == "\b":
            out.append("\\b")
        elif char == "\f":
            out.append("\\f")
        elif char == "\n":
            out.append("\\n")
        elif char == "\r":
            out.append("\\r")
        elif char == "\t":
            out.append("\\t")
        elif code < 0x20:
            out.append(f"\\u{code:04x}")
        else:
            out.append(char)
    out.append('"')
    return "".join(out)


def canonical_json(value):
    if value is None:
        return "null"
    if value is True:
        return "true"
    if value is False:
        return "false"
    if isinstance(value, (int, float)):
        return canonical_number(value)
    if isinstance(value, str):
        return canonical_string(value)
    if isinstance(value, list):
        return "[" + ",".join(canonical_json(item) for item in value) + "]"
    if isinstance(value, dict):
        members = sorted(value.items(), key=lambda item: utf16_key(item[0]))
        return "{" + ",".join(canonical_string(k) + ":" + canonical_json(v) for k, v in members) + "}"
    raise TypeError(f"not JSON: {value!r}")


# ---------------------------------------------------------------------------
# Grant set
# ---------------------------------------------------------------------------


def sorted_unique(items):
    return sorted(set(items), key=utf16_key)


def put(target, key, value):
    """Sets `key` unless `value` is empty or absent."""
    if value is None or value == [] or value == {}:
        return
    target[key] = value


def mcp_grant(server):
    grant = {"id": server["id"], "command": server["command"]}
    put(grant, "args", list(server.get("args", [])))
    put(grant, "envKeys", sorted_unique(server.get("env", {}).keys()))
    agents = server.get("agents", "all")
    grant["agents"] = "all" if agents == "all" else sorted_unique(agents)
    return grant


def distribution_grant(distribution):
    (kind, spec), = distribution.items()
    if kind in ("npx", "uvx"):
        grant = {"kind": kind, "package": spec["package"]}
        put(grant, "args", list(spec.get("args", [])))
        put(grant, "envKeys", sorted_unique(spec.get("env", {}).keys()))
        cmd = spec.get("cmd")
        if cmd:
            grant["cmd"] = cmd
        return grant
    if kind == "binary":
        platforms = {}
        for platform, artifact in spec.items():
            item = {
                "archive": artifact["archive"] if "archive" in artifact else artifact["url"],
                "sha256": artifact["sha256"],
                "cmd": artifact["cmd"],
            }
            put(item, "args", list(artifact.get("args", [])))
            put(item, "envKeys", sorted_unique(artifact.get("env", {}).keys()))
            platforms[platform] = item
        return {"kind": "binary", "platforms": platforms}
    if kind == "bundled":
        grant = {"kind": "bundled"}
        put(grant, "node", spec.get("node"))
        put(grant, "binary", dict(spec.get("binary", {})))
        put(grant, "args", list(spec.get("args", [])))
        put(grant, "envKeys", sorted_unique(spec.get("env", {}).keys()))
        return grant
    raise ValueError(f"unknown distribution {kind!r}")


def execution_surfaces(manifest):
    contributes = manifest.get("contributes", {})
    surfaces = []
    if "runtime" in manifest:
        surfaces.append("runtime")
    if any(panel.get("ui") == "frame" for panel in contributes.get("panels", [])):
        surfaces.append("frameUi")
    for key in ("mcp", "agents", "tools"):
        if contributes.get(key):
            surfaces.append(key)
    return sorted_unique(surfaces)


def grant_set(manifest):
    contributes = manifest.get("contributes", {})
    grants = {"format": GRANTS_FORMAT}
    put(grants, "capabilities", sorted_unique(manifest.get("capabilities", [])))
    put(grants, "hooks", sorted_unique(hook["event"] for hook in contributes.get("hooks", [])))
    put(grants, "events", sorted_unique(contributes.get("events", [])))
    put(grants, "execution", execution_surfaces(manifest))
    mcp = [mcp_grant(server) for server in contributes.get("mcp", [])]
    put(grants, "mcp", sorted(mcp, key=lambda grant: utf16_key(grant["id"])))
    agents = [
        {"id": agent["id"], "distribution": distribution_grant(agent["distribution"])}
        for agent in contributes.get("agents", [])
    ]
    put(grants, "agents", sorted(agents, key=lambda grant: utf16_key(grant["id"])))
    tools = []
    for tool in contributes.get("tools", []):
        grant = {"id": tool["id"], "description": tool["description"], "input": tool["input"]}
        if "output" in tool:
            grant["output"] = tool["output"]
        tools.append(grant)
    put(grants, "tools", sorted(tools, key=lambda grant: utf16_key(grant["id"])))
    return grants


def is_code(grants):
    return bool(grants.get("execution"))


def high_impact(grants):
    flags = set()
    hooks = grants.get("hooks", [])
    if is_code(grants):
        flags.add("runsCode")
    if "permission.request" in hooks or "permissions:respond" in grants.get("capabilities", []):
        flags.add("answersPermissions")
    if "prompt.before" in hooks:
        flags.add("rewritesPrompts")
    if grants.get("tools") or grants.get("mcp"):
        flags.add("addsAgentTools")
    return [flag for flag in HIGH_IMPACT_ORDER if flag in flags]


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def grants_sha256(grants):
    return sha256_hex(canonical_json(grants).encode("utf-8"))


def consent_sha256(grants, content_sha256):
    data = canonical_json(grants).encode("utf-8")
    if is_code(grants):
        data += content_sha256.encode("ascii")
    return sha256_hex(data)


# ---------------------------------------------------------------------------
# Differences
# ---------------------------------------------------------------------------

SET_KINDS = [
    ("capabilities", "capability", "capability"),
    ("hooks", "hook", "event"),
    ("events", "event", "event"),
    ("execution", "execution", "surface"),
]
KEYED_KINDS = [("mcp", "mcp"), ("agents", "agent"), ("tools", "tool")]


def diff_grants(old, new):
    added, removed, changed = [], [], []
    for member, kind, field in SET_KINDS:
        before, after = set(old.get(member, [])), set(new.get(member, []))
        added += [{"kind": kind, field: name} for name in sorted(after - before, key=utf16_key)]
        removed += [{"kind": kind, field: name} for name in sorted(before - after, key=utf16_key)]
    for member, kind in KEYED_KINDS:
        before = {entry["id"]: entry for entry in old.get(member, [])}
        after = {entry["id"]: entry for entry in new.get(member, [])}
        for key in sorted(after, key=utf16_key):
            if key not in before:
                added.append({"kind": kind, "id": key})
            elif canonical_json(before[key]) != canonical_json(after[key]):
                changed.append({"kind": kind, "id": key})
        for key in sorted(before, key=utf16_key):
            if key not in after:
                removed.append({"kind": kind, "id": key})
    old_flags = set(high_impact(old))
    return {
        "added": added,
        "removed": removed,
        "changed": changed,
        "newHighImpact": [flag for flag in high_impact(new) if flag not in old_flags],
    }


# ---------------------------------------------------------------------------
# Vectors
# ---------------------------------------------------------------------------


def evaluate_case(case):
    grants = grant_set(case["manifest"])
    return {
        "canonical": canonical_json(grants),
        "isCode": is_code(grants),
        "highImpact": high_impact(grants),
        "grantsSha256": grants_sha256(grants),
        "consentSha256": consent_sha256(grants, case["contentSha256"]),
    }


def run_vectors(path, write):
    with open(path, encoding="utf-8") as handle:
        vectors = json.load(handle)
    checks = []
    for case in vectors["cases"]:
        checks.append((case, evaluate_case(case)))
    for case in vectors["canonicalJson"]:
        checks.append((case, {"canonical": canonical_json(case["value"])}))
    for case in vectors["diffs"]:
        result = diff_grants(grant_set(case["old"]), grant_set(case["new"]))
        checks.append((case, {"diff": result}))
    failures = 0
    for case, result in checks:
        if write:
            case.update(result)
            continue
        expected = {key: case.get(key) for key in result}
        if expected != result:
            failures += 1
            print(f"MISMATCH {case['name']}: expected {expected}, got {result}")
    if write:
        with open(path, "w", encoding="utf-8") as handle:
            json.dump(vectors, handle, ensure_ascii=False, indent=2)
            handle.write("\n")
        print(f"wrote {len(checks)} checks to {path}")
        return 0
    print(f"{len(checks) - failures} of {len(checks)} checks match")
    return 1 if failures else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("manifest", nargs="?", help="a codeg-extension.json")
    parser.add_argument("content", nargs="?", help="the package's contentSha256")
    parser.add_argument("--vectors", help="a grants-vectors.json file")
    parser.add_argument("--write", action="store_true", help="fill in expected values")
    args = parser.parse_args()
    if args.vectors:
        return run_vectors(args.vectors, args.write)
    if args.manifest:
        with open(args.manifest, encoding="utf-8-sig") as handle:
            grants = grant_set(json.load(handle))
        print(canonical_json(grants))
        print(f"grantsSha256  {grants_sha256(grants)}")
        if args.content:
            print(f"consentSha256 {consent_sha256(grants, args.content)}")
        return 0
    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())

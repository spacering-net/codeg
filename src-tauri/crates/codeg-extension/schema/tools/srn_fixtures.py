#!/usr/bin/env python3
"""Builds and checks `schema/srn-fixtures.json`: the extension fields of SRN's
answers for two sample packages, `VersionState.extension` cases and
`/config` → `extensions` cases.

Shared by Codeg (`src/install/srn.rs` reads every fixture), the SRN site
(streams S0, S1: what import and `/resolve` must produce) and the SRN client
(I1). The package fields are computed here from the packages' files with the
two other reference implementations (`tree_hash.py`, `grants.py`), never
written by hand.

Usage:
    srn_fixtures.py FILE           check FILE against a fresh build
    srn_fixtures.py FILE --write   (re)write FILE
"""

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import grants as grants_ref  # noqa: E402
import tree_hash as tree_ref  # noqa: E402

OFFICIAL_DEFAULT = {
    "packageBytes": 24 * 1024 * 1024,
    "runtimeBytes": 24 * 1024 * 1024,
    "files": 2000,
    "panelSpecBytes": 256 * 1024,
}
CEILINGS = {
    "packageBytes": 512 * 1024 * 1024,
    "runtimeBytes": 256 * 1024 * 1024,
    "files": 50_000,
    "panelSpecBytes": 8 * 1024 * 1024,
}
COUNT_KEYS = [
    ("settings", None),
    ("tools", "tools"),
    ("commands", "commands"),
    ("panels", "panels"),
    ("statusBar", "statusBar"),
    ("hooks", "hooks"),
    ("events", "events"),
    ("mcp", "mcp"),
    ("agents", "agents"),
    ("themes", "themes"),
    ("terminalThemes", "terminalThemes"),
    ("quickMessages", "quickMessages"),
    ("automationTemplates", "automationTemplates"),
]

CODE_MANIFEST = {
    "format": 1,
    "id": "acme.linear-board",
    "version": "1.2.0",
    "codeg": ">=0.53.0",
    "api": 1,
    "title": {"en": "Linear board", "zh-CN": "Linear 看板"},
    "description": {"en": "Your Linear issues next to your agents."},
    "icon": "media/icon.svg",
    "runtime": {"node": ">=20", "main": "dist/index.js"},
    "capabilities": ["conversations:read", "notify", "hooks:prompt", "events:turn"],
    "contributes": {
        "settings": {
            "version": 1,
            "fields": [
                {"key": "token", "type": "string", "secret": True, "required": True,
                 "title": {"en": "API token"}},
                {"key": "team", "type": "string", "enum": ["eng", "design"], "default": "eng",
                 "title": {"en": "Team"}},
            ],
        },
        "tools": [
            {"id": "search-issues", "description": {"en": "Search Linear issues."},
             "input": {"type": "object", "properties": {"query": {"type": "string"}},
                       "required": ["query"]}}
        ],
        "commands": [{"id": "sync", "title": {"en": "Sync issues"}, "keybinding": "Mod+Shift+L"}],
        "panels": [
            {"id": "board", "title": {"en": "Board"}, "icon": "layout-dashboard",
             "placements": ["workspace", "page"], "nav": {"badge": True}, "ui": "declarative",
             "entry": "panels/board.json"}
        ],
        "hooks": [{"event": "prompt.before", "onError": "pass", "timeoutMs": 3000}],
        "events": ["turn.completed"],
        "mcp": [
            {"id": "linear", "command": "node", "args": ["mcp/server.js"],
             "env": {"LINEAR_TOKEN": "${setting:token}"}, "agents": "all"}
        ],
    },
}

DECLARATIVE_MANIFEST = {
    "format": 1,
    "id": "acme.dusk-theme",
    "version": "2.0.0",
    "codeg": ">=0.53.0",
    "api": 1,
    "title": {"en": "Dusk"},
    "contributes": {
        "themes": [
            {"id": "dusk", "title": {"en": "Dusk"},
             "dark": {"background": "#1b1d2b", "primary": "oklch(0.7 0.15 260)", "radius": "0.5rem"}}
        ],
        "terminalThemes": [
            {"id": "dusk", "title": {"en": "Dusk"}, "dark": {"background": "#1b1d2b", "foreground": "#e5e7eb"}}
        ],
        "quickMessages": [
            {"id": "review", "title": {"en": "Review"}, "content": "Please review the diff."}
        ],
    },
}


def manifest_text(manifest):
    return json.dumps(manifest, ensure_ascii=False, indent=2) + "\n"


PACKAGES = [
    (
        "code-extension",
        CODE_MANIFEST,
        [
            {"path": "dist/index.js", "content": "process.stdin.resume();\n"},
            {"path": "panels/board.json", "content": "{\"root\":\"main\",\"elements\":{}}\n"},
            {"path": "mcp/server.js", "content": "// MCP server\n"},
            {"path": "media/icon.svg", "content": "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n"},
            {"path": "README.md", "content": "# Linear board\n"},
        ],
    ),
    ("declarative-extension", DECLARATIVE_MANIFEST, []),
]


def counts(manifest):
    contributes = manifest.get("contributes", {})
    out = {}
    for key, member in COUNT_KEYS:
        if key == "settings":
            out[key] = len(contributes.get("settings", {}).get("fields", []))
        else:
            out[key] = len(contributes.get(member, []))
    return out


def package_fixture(name, manifest, extra_files):
    files = [{"path": "codeg-extension.json", "content": manifest_text(manifest)}] + extra_files
    entries = [
        {"type": "file", "path": f["path"], "bytes": f["content"].encode("utf-8"),
         "executable": bool(f.get("executable"))}
        for f in files
    ]
    content = tree_ref.tree_hash(entries)
    grants = grants_ref.grant_set(manifest)
    info = {
        "id": manifest["id"],
        "version": manifest["version"],
        "format": manifest["format"],
        "api": manifest["api"],
        "codeg": manifest["codeg"],
        "contentSha256": content,
        "grants": grants,
        "consentSha256": grants_ref.consent_sha256(grants, content),
        "contributes": counts(manifest),
        "size": {"bytes": sum(len(e["bytes"]) for e in entries), "files": len(entries)},
    }
    state = {"consentSha256": info["consentSha256"], "approved": True}
    return {
        "name": name,
        "files": files,
        "isCode": grants_ref.is_code(grants),
        "installInfoExtension": info,
        "versionStateExtension": state,
    }


def read_limit(limits, key):
    value = limits.get(key) if isinstance(limits, dict) else None
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        value = OFFICIAL_DEFAULT[key]
    return min(value, CEILINGS[key])


def config_case(name, config):
    section = config.get("extensions") if isinstance(config, dict) else None
    limits = section.get("limits") if isinstance(section, dict) else None
    min_codeg = section.get("minCodeg") if isinstance(section, dict) else None
    expected = {"limits": {key: read_limit(limits, key) for key in OFFICIAL_DEFAULT}}
    if isinstance(min_codeg, str):
        expected["minCodeg"] = min_codeg
    return {"name": name, "config": config, "expected": expected}


def build():
    packages = [package_fixture(*package) for package in PACKAGES]
    code_consent = packages[0]["installInfoExtension"]["consentSha256"]
    states = [
        {"name": "approved", "value": {"consentSha256": code_consent, "approved": True},
         "expected": {"consentSha256": code_consent, "approved": True}},
        {"name": "awaiting-approval", "value": {"consentSha256": code_consent, "approved": False},
         "expected": {"consentSha256": code_consent, "approved": False}},
        {"name": "missing-fields-read-strict", "value": {},
         "expected": {"approved": False}},
        {"name": "unknown-fields-ignored",
         "value": {"consentSha256": code_consent, "approved": True, "reviewNote": "ok"},
         "expected": {"consentSha256": code_consent, "approved": True}},
    ]
    configs = [
        config_case("no-extensions-section", {"plugins": {"limits": {"packageBytes": 1}}}),
        config_case("given-values", {"extensions": {
            "limits": {"packageBytes": 50_000_000, "runtimeBytes": 20_000_000, "files": 1500,
                       "panelSpecBytes": 131_072},
            "minCodeg": "0.53.0"}}),
        config_case("invalid-values-fall-back", {"extensions": {
            "limits": {"packageBytes": 0, "runtimeBytes": -5, "files": "many",
                       "panelSpecBytes": 1.5}}}),
        config_case("oversized-values-are-capped", {"extensions": {
            "limits": {"packageBytes": 2**40, "runtimeBytes": 2**40, "files": 10**9,
                       "panelSpecBytes": 2**40}}}),
    ]
    return {
        "format": 1,
        "description": (
            "SRN extension fixtures (see src/install/srn.rs). `packages`: a package's files "
            "and the `InstallInfo.extension` and `VersionState.extension` SRN serves for it "
            "(contentSha256 from tools/tree_hash.py over the files, grants and consentSha256 "
            "from tools/grants.py, `contributes` counts setting fields and list entries, "
            "`size` sums the files). `versionStates`: `VersionState.extension` values and how "
            "Codeg reads them (missing `consentSha256` is absent, missing `approved` is false, "
            "unknown fields are ignored). `configs`: a whole `/config` answer and the "
            "`extensions` settings Codeg derives (a missing or non-positive-integer limit "
            "falls back to the default, every limit is capped at Codeg's ceiling). Built by "
            "tools/srn_fixtures.py."
        ),
        "defaultLimits": OFFICIAL_DEFAULT,
        "limitCeilings": CEILINGS,
        "packages": packages,
        "versionStates": states,
        "configs": configs,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("file", help="srn-fixtures.json")
    parser.add_argument("--write", action="store_true", help="rewrite the file")
    args = parser.parse_args()
    fresh = build()
    if args.write:
        with open(args.file, "w", encoding="utf-8") as handle:
            json.dump(fresh, handle, ensure_ascii=False, indent=2)
            handle.write("\n")
        print(f"wrote {args.file}")
        return 0
    with open(args.file, encoding="utf-8") as handle:
        on_disk = json.load(handle)
    if on_disk != fresh:
        print(f"{args.file} differs from a fresh build; rerun with --write")
        return 1
    print(f"{args.file} matches")
    return 0


if __name__ == "__main__":
    sys.exit(main())

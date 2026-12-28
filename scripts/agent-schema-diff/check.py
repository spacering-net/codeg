#!/usr/bin/env python3
"""Scheduled protocol diff for the agents Codeg drives (DESIGN §8.8).

For each source in baselines.json, downloads the pinned baseline version and
the newest release, reads their protocol *surfaces* and reports what changed.
Nothing downloaded is ever run: npm tarballs, GitHub raw files and ZCode's
package are fetched, tarballs are unpacked with tarfile's "data" filter into a
fresh temporary directory, and files are only read.

    python3 -I scripts/agent-schema-diff/check.py --out DIR
    python3 -I scripts/agent-schema-diff/check.py --self-test   # offline

Exit 0 when nothing changed; exit 1 when a surface changed, a catalog `-c` key,
a Pi quota pattern or a route Codeg calls no longer matches upstream, or a
source could not be checked. Python 3.14 (compression.zstd), standard library only.
"""

import argparse
import base64
import difflib
import hashlib
import io
import json
import os
import re
import sys
import tarfile
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from compression import zstd
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
CATALOG = HERE.parents[1] / "src-tauri/crates/codeg-core/src/agents/catalog/data"
NPM = "https://registry.npmjs.org/"
CODEX_RELEASES = "https://api.github.com/repos/openai/codex/releases?per_page=100"
CODEX_RAW = "https://raw.githubusercontent.com/openai/codex/rust-v{}/codex-rs/"
CODEX_BUNDLE = "app-server-protocol/schema/precomputed/app-server-exports-experimental.json.zst"
CODEX_KINDS = ("ClientRequest", "ServerRequest", "ServerNotification", "ClientNotification")
CODEX_DEFINITIONS = (
    "codex_app_server_protocol.v2.schemas.json",
    "codex_app_server_protocol.schemas.json",
)
PI_RPC_TYPES = "dist/modes/rpc/rpc-types.d.ts"
PI_RETRY = "dist/utils/retry.js"
PI_LIMIT_PATTERN = "NON_RETRYABLE_PROVIDER_LIMIT_ERROR_PATTERN"
OPENCODE_RELEASES = "https://api.github.com/repos/anomalyco/opencode/releases?per_page=100"
OPENCODE_API = (
    "https://raw.githubusercontent.com/anomalyco/opencode/v{}/packages/protocol/openapi.json"
)
OPENCODE_EVENTS = "V2Event"  # the union of the stream's events
OPENCODE_STREAM = "GET /api/event"
OPENCODE_ROUTES = (  # what Codeg's driver calls (drivers/opencode/client.rs)
    "DELETE /api/session/{sessionID}",
    "DELETE /api/session/{sessionID}/form/{formID}",
    "DELETE /api/session/{sessionID}/inbox/{inboxID}",
    "DELETE /api/session/{sessionID}/revert",
    "GET /api/agent",
    "GET /api/command",
    "GET /api/config",
    OPENCODE_STREAM,
    "GET /api/experimental/job",
    "GET /api/experimental/session/{sessionID}/log",
    "GET /api/form",
    "GET /api/info",
    "GET /api/mcp",
    "GET /api/model",
    "GET /api/model/default",
    "GET /api/permission/request",
    "GET /api/plugin",
    "GET /api/provider",
    "GET /api/session",
    "GET /api/session/active",
    "GET /api/session/{sessionID}",
    "GET /api/session/{sessionID}/inbox",
    "GET /api/session/{sessionID}/message",
    "GET /api/shell/{id}/output",
    "GET /api/skill",
    "GET /api/vcs",
    "PATCH /api/session/{sessionID}",
    "PATCH /api/session/{sessionID}/inbox/{inboxID}",
    "POST /api/experimental/generate/text",
    "POST /api/experimental/job/{id}/cancel",
    "POST /api/rpc/{rpcID}/{method}",
    "POST /api/session",
    "POST /api/session/{sessionID}/agent",
    "POST /api/session/{sessionID}/background",
    "POST /api/session/{sessionID}/command",
    "POST /api/session/{sessionID}/compact",
    "POST /api/session/{sessionID}/fork",
    "POST /api/session/{sessionID}/form/{formID}/reply",
    "POST /api/session/{sessionID}/interrupt",
    "POST /api/session/{sessionID}/model",
    "POST /api/session/{sessionID}/permission/{requestID}/reply",
    "POST /api/session/{sessionID}/prompt",
    "POST /api/session/{sessionID}/revert/commit",
    "POST /api/session/{sessionID}/revert/stage",
    "PUT /api/experimental/mcp/{server}",
    "PUT /api/experimental/session/{sessionID}/instructions/entries/{key}",
)
ZCODE_NEWEST = (  # where the app itself looks for its updates
    "https://zcode.z.ai/api/v1/releases/electron/manifest?platform=linux-x64&channel=1"
)
ZCODE_BUILD = "https://cdn-zcode.z.ai/zcode/electron/releases/{}/linux-x64/"
ZCODE_SERVER = "/resources/glm/zcode.cjs"
ZCODE_COMMANDS = (  # what Codeg's driver sends (drivers/zcode/types.rs)
    "applyFileRewind",
    "cancelBackgroundWork",
    "compact",
    "createSession",
    "deleteQueueItem",
    "editUserQuery",
    "forkAssistant",
    "pauseGoal",
    "renameSession",
    "resolveInteraction",
    "resumeGoal",
    "sendGoalCommand",
    "sendText",
    "setAutoDrain",
    "stop",
    "stopSubagent",
    "switchCollaborationMode",
    "switchModelConfig",
)
ACP_SCHEMAS = ("schema/v1/schema.json", "schema/v1/schema.unstable.json")
DSH_TYPES = "lib/types/types.d.ts"
DSH_CONDITIONS = (  # R10 §5: all five must hold before a native DSH driver
    "The SDK protocol streams live deltas.",
    "It can cancel a single prompt and close a single session.",
    "It can switch model and effort per session.",
    "It has fork, or a rewind equivalent.",
    "It does version negotiation, or declares compatibility.",
)
EXACT_VERSION = re.compile(r"\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?")
TIMEOUT = 60
MAX_DOWNLOAD = 256 * 1024 * 1024


class CheckError(Exception):
    """A source could not be checked."""


@dataclass
class Section:
    name: str
    baseline: str = "?"
    newest: str = "?"
    findings: list[str] = field(default_factory=list)  # each one fails the run
    notes: list[str] = field(default_factory=list)  # context only
    error: str | None = None

    @property
    def status(self) -> str:
        if self.error:
            return "could not check"
        return "changed" if self.findings else "no change"


# --- downloading -----------------------------------------------------------


def fetch(url: str) -> bytes:
    headers = {"User-Agent": "codeg-agent-schema-diff"}
    if urllib.parse.urlsplit(url).hostname == "api.github.com":
        headers["Accept"] = "application/vnd.github+json"
        if token := os.environ.get("GITHUB_TOKEN"):
            headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(request, timeout=TIMEOUT) as response:
        length = response.length
        data = response.read(MAX_DOWNLOAD + 1)
    if len(data) > MAX_DOWNLOAD:
        raise CheckError(f"{url} is over {MAX_DOWNLOAD} bytes")
    if length and len(data) < length:
        # Reading says nothing when the connection breaks off.
        raise CheckError(f"{url} broke off after {len(data)} of {length} bytes")
    return data


def fetch_json(url: str):
    return json.loads(fetch(url))


def github_newest(releases: str, tag_prefix: str) -> str:
    """The highest stable `<tag_prefix>X.Y.Z` in a GitHub release list."""
    stable = []
    for release in fetch_json(releases):
        tag = release.get("tag_name", "")
        match = re.fullmatch(re.escape(tag_prefix) + r"(\d+)\.(\d+)\.(\d+)", tag)
        if match and not release.get("prerelease") and not release.get("draft"):
            stable.append(tuple(int(part) for part in match.groups()))
    if not stable:
        raise CheckError(f"no stable {tag_prefix}* release among the latest 100")
    return ".".join(map(str, max(stable)))


def npm_meta(package: str) -> dict:
    return fetch_json(NPM + urllib.parse.quote(package, safe="@"))


def npm_version(meta: dict, tag: str) -> str:
    version = meta.get("dist-tags", {}).get(tag)
    if not version:
        raise CheckError(f"{meta.get('name')} has no `{tag}` dist-tag")
    return version


def npm_unpack(meta: dict, version: str, work: Path) -> Path:
    """The package at `version`, checked against the registry's integrity
    and unpacked into a new directory under `work`; returns its root."""
    name = meta["name"]
    info = meta.get("versions", {}).get(version)
    if info is None:
        raise CheckError(f"{name}@{version} is not on npm")
    dist = info["dist"]
    data = fetch(dist["tarball"])
    check_integrity(f"{name}@{version}", data, dist)
    dest = work / re.sub(r"[^0-9A-Za-z._-]+", "_", f"{name}-{version}")
    dest.mkdir(parents=True)
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        archive.extractall(dest, filter="data")
    root = dest / "package"
    return root if root.is_dir() else dest


def check_integrity(label: str, data: bytes, dist: dict) -> None:
    for entry in dist.get("integrity", "").split():
        algorithm, _, digest = entry.partition("-")
        if algorithm in ("sha512", "sha384", "sha256"):
            actual = base64.b64encode(hashlib.new(algorithm, data).digest()).decode()
            if actual != digest:
                raise CheckError(f"{label}: the tarball's {algorithm} doesn't match")
            return
    if dist.get("shasum") != hashlib.sha1(data).hexdigest():
        raise CheckError(f"{label}: the tarball's checksum is missing or wrong")


def locate(root: Path, rel: str) -> Path:
    """`root/rel`, or the one file elsewhere in the package ending in its
    last two path parts."""
    if (root / rel).is_file():
        return root / rel
    tail = Path(rel).parts[-2:]
    for path in sorted(root.rglob(tail[-1])):
        if path.is_file() and path.parts[-len(tail) :] == tail:
            return path
    raise CheckError(f"`{rel}` is not in {root.name}")


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


# --- reporting helpers -----------------------------------------------------


def code(item) -> str:
    text = item if isinstance(item, str) else json.dumps(item)
    return f"`` {text} ``" if "`" in text else f"`{text}`"


def codes(items) -> str:
    return ", ".join(code(item) for item in items)


def added_removed(label: str, old, new) -> list[str]:
    old, new = set(old), set(new)
    lines = []
    if added := sorted(new - old):
        lines.append(f"{label} added: {codes(added)}")
    if removed := sorted(old - new):
        lines.append(f"{label} removed: {codes(removed)}")
    return lines


def save_diff(out: Path, name: str, old: str, new: str, labels: tuple[str, str]) -> int:
    lines = list(
        difflib.unified_diff(
            old.splitlines(keepends=True), new.splitlines(keepends=True), *labels
        )
    )
    (out / name).write_text("".join(lines), encoding="utf-8")
    return len(lines)


# --- JSON Schema -----------------------------------------------------------


def variant_tag(variant) -> str:
    """A union member's name: its `$ref`, its `type`/`method` tag, or its keys."""
    if not isinstance(variant, dict):
        return json.dumps(variant)
    if "$ref" in variant:
        return variant["$ref"].rsplit("/", 1)[-1]
    props = variant.get("properties") or {}
    for key in ("type", "method", "kind"):
        prop = props.get(key)
        if isinstance(prop, dict):
            values = prop.get("enum") or ([prop["const"]] if "const" in prop else [])
            if values:
                return f"{key}={values[0]}"
    if "enum" in variant:
        return "enum:" + ",".join(map(str, variant["enum"]))
    if props:
        return "{" + ",".join(sorted(props)) + "}"
    return str(variant.get("title") or variant.get("type") or "?")


def by_tag(variants) -> dict:
    """Union members keyed by `variant_tag`; a repeated tag gets `#2`, `#3`…"""
    tagged = {}
    for variant in variants if isinstance(variants, list) else []:
        tag = base = variant_tag(variant)
        count = 1
        while tag in tagged:
            count += 1
            tag = f"{base}#{count}"
        tagged[tag] = variant
    return tagged


def show(value) -> str:
    if value is None:
        return "(none)"
    if isinstance(value, dict):
        return "(object)"
    return code(json.dumps(value, sort_keys=True))


def plus_minus(old, new) -> str:
    """`+added -removed`, each item in code; empty when the sets are equal."""
    old, new = set(old), set(new)
    return " ".join(
        [f"+{code(item)}" for item in sorted(new - old)]
        + [f"-{code(item)}" for item in sorted(old - new)]
    )


def segment(name: str) -> str:
    """One JSON Pointer segment (RFC 6901 escaping)."""
    return "/" + name.replace("~", "~0").replace("/", "~1")


def schema_changes(old, new, path: str = "") -> list[tuple[str, str]]:
    """What changed from schema `old` to `new`, as (JSON path, change) pairs.
    Compares `type`, `$ref` targets, `const`, `enum`, `required` and the
    property names, and recurses into each property, `items`,
    `additionalProperties` and the `oneOf`/`anyOf`/`allOf` members (paired by
    `variant_tag`, written `/oneOf[tag]` in the path). `$ref`s are compared,
    not followed: the target is a definition compared on its own. Pure."""
    if not isinstance(old, dict) or not isinstance(new, dict):
        return [] if old == new else [(path or "/", f"{show(old)} → {show(new)}")]
    changes = []
    for key in ("type", "$ref", "const"):
        # A `type` list is a set: ["null", "string"] is ["string", "null"].
        was, now = (
            sorted(map(str, value)) if key == "type" and isinstance(value, list) else value
            for value in (old.get(key), new.get(key))
        )
        if was != now:
            changes.append((f"{path}/{key}", f"{show(was)} → {show(now)}"))

    enums = (
        [json.dumps(item, sort_keys=True) for item in s["enum"]]
        if isinstance(s.get("enum"), list)
        else []
        for s in (old, new)
    )
    if delta := plus_minus(*enums):
        changes.append((f"{path}/enum", delta))
    required = (
        [name for name in s["required"] if isinstance(name, str)]
        if isinstance(s.get("required"), list)
        else []
        for s in (old, new)
    )
    if delta := plus_minus(*required):
        changes.append((f"{path}/required", delta))

    before, after = (
        s.get("properties") if isinstance(s.get("properties"), dict) else {} for s in (old, new)
    )
    if delta := plus_minus(before, after):
        changes.append((f"{path}/properties", delta))
    for name in sorted(set(before) & set(after)):
        changes += schema_changes(before[name], after[name], f"{path}/properties{segment(name)}")

    for key in ("items", "additionalProperties"):
        if key in old or key in new:
            changes += schema_changes(old.get(key), new.get(key), f"{path}/{key}")

    for key in ("oneOf", "anyOf", "allOf"):
        before, after = by_tag(old.get(key)), by_tag(new.get(key))
        if delta := plus_minus(before, after):
            changes.append((f"{path}/{key}", delta))
        for tag in sorted(set(before) & set(after)):
            changes += schema_changes(before[tag], after[tag], f"{path}/{key}[{tag}]")
    return changes


MAX_PATHS = 12  # changed paths listed per definition; the rest are counted


def listing(changes: list[tuple[str, str]], limit: int = MAX_PATHS) -> str:
    """The changes as nested Markdown bullets, at most `limit` of them."""
    lines = [f"{code(path)}: {text}" for path, text in changes[:limit]]
    if len(changes) > limit:
        lines.append(f"+{len(changes) - limit} more")
    return "".join(f"\n  - {line}" for line in lines)


def definitions_of(schema: dict) -> dict:
    return schema.get("definitions") or schema.get("$defs") or {}


def without_definitions(schema: dict) -> dict:
    return {key: value for key, value in schema.items() if key not in ("definitions", "$defs")}


def definition_changes(label: str, old: dict, new: dict) -> list[str]:
    lines = added_removed(f"{label} definitions", old, new)
    for name in sorted(set(old) & set(new)):
        if changes := schema_changes(old[name], new[name]):
            lines.append(f"{label} {code(name)} changed:{listing(changes)}")
    return lines


def self_test() -> None:
    """`--self-test`: asserts the schema diff on two inline schemas."""
    old = {
        "type": "object",
        "required": ["mode"],
        "properties": {
            "mode": {"type": "string", "enum": ["auto", "never"]},
            "policy": {
                "type": "object",
                "properties": {"level": {"type": "string", "enum": ["low", "high"]}},
            },
            "list": {"type": "array", "items": {"$ref": "#/definitions/Old"}},
            "event": {
                "oneOf": [
                    {"type": "object", "properties": {"type": {"const": "start"}}},
                    {
                        "type": "object",
                        "properties": {"type": {"const": "stop"}, "code": {"type": "integer"}},
                    },
                ]
            },
        },
    }
    new = {
        "type": "object",
        "required": ["mode", "policy"],
        "properties": {
            "mode": {"type": "string", "enum": ["auto", "never"]},
            "policy": {
                "type": "object",
                "properties": {"level": {"type": "string", "enum": ["low", "medium"]}},
            },
            "list": {"type": "array", "items": {"$ref": "#/definitions/New"}},
            "event": {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": {
                            "type": {"const": "stop"},
                            "code": {"type": ["integer", "null"]},
                        },
                    },
                    {"type": "object", "properties": {"type": {"const": "pause"}}},
                ]
            },
            "name": {"type": "string"},
        },
    }
    changes = schema_changes(old, new)
    expected = {
        ("/required", "+`policy`"),
        ("/properties", "+`name`"),
        # An enum change two properties down.
        ("/properties/policy/properties/level/enum", '+`"medium"` -`"high"`'),
        ("/properties/list/items/$ref", '`"#/definitions/Old"` → `"#/definitions/New"`'),
        ("/properties/event/oneOf", "+`type=pause` -`type=start`"),
        (
            "/properties/event/oneOf[type=stop]/properties/code/type",
            '`"integer"` → `["integer", "null"]`',
        ),
    }
    assert set(changes) == expected and len(changes) == len(expected), changes
    assert schema_changes(old, old) == [] and schema_changes(new, new) == []
    capped = listing(changes, limit=4)
    assert capped.count("\n  - ") == 5 and capped.endswith("\n  - +2 more"), capped
    lines = definition_changes("t", {"A": old, "B": {}}, {"A": new, "C": {}})
    assert lines[:2] == ["t definitions added: `C`", "t definitions removed: `B`"], lines
    assert len(lines) == 3 and lines[2].startswith("t `A` changed:\n  - "), lines
    opencode_self_test()
    zcode_self_test()


def opencode_self_test() -> None:
    def api(paths: dict, events: list[str], text: dict) -> dict:
        ref = "#/components/schemas/"
        members = {
            name: {"properties": {"type": {"type": "string", "enum": [name]}}} for name in events
        }
        members[OPENCODE_EVENTS] = {"anyOf": [{"$ref": ref + name} for name in events]}
        return {"paths": paths, "components": {"schemas": {**members, "Text": text}}}

    def route(body: dict) -> dict:
        return {"requestBody": {"content": {"application/json": {"schema": body}}}}

    prompt = "/api/session/{sessionID}/prompt"
    body = {"type": "object", "properties": {"text": {"$ref": "#/components/schemas/Text"}}}
    wider = {**body, "required": ["text"]}
    old = api(
        {prompt: {"post": route(body)}, "/api/old": {"get": {}}},
        ["session.created", "session.gone"],
        {"type": "string"},
    )
    new = api(
        {prompt: {"post": route(wider)}, "/api/new": {"put": {}}},
        ["session.created", "session.new"],
        {"type": ["string", "null"]},
    )
    assert opencode_changes(old, new) == [
        "routes added: `PUT /api/new`",
        "routes removed: `GET /api/old`",
        "event types added: `session.new`",
        "event types removed: `session.gone`",
        f"`POST {prompt}` changed:\n  - `/properties/body/required`: +`text`",
        'API `Text` changed:\n  - `/type`: `"string"` → `["null", "string"]`',
    ], opencode_changes(old, new)
    assert opencode_changes(old, old) == []


def zcode_self_test() -> None:
    def server(commands: str, methods: str, row: str, names: tuple[str, str, str]) -> str:
        """As in zcode.cjs, whose variables have other names in each build."""
        zod, base, kind = names
        return (
            f'{base}={{rowId:{zod}.number()}},{kind}={zod}.enum(["queue","guide"]);'
            f'var a={{sessionResume:"session/resume",{methods}}},'
            f'b={{commandsQuery:"v4/commands/query"}},c={{{commands}}},'
            f'e={zod}.object({{...{base},kind:{zod}.literal("turnHeader"),{row}}}),'
            f"g={zod}.object({{pendingInteractions:{zod}.array({kind}),rows:{zod}.array(e)}}),"
            f'h={zod}.object({{status:{zod}.enum(["accepted","rejected"])}}),'
            f'i={zod}.object({{op:{zod}.literal("row.delta"),path:{zod}.string()}});'
        )

    old = server(
        "sendText:d.object({text:d.string(),how:K.optional()}),old:d.object({})",
        'gone:"session/gone"',
        "state:d.string().refine(x=>x.length>0)",
        ("d", "B", "K"),
    )
    same = server(
        "sendText:z.object({text:z.string(),how:q.optional()}),old:z.object({})",
        'gone:"session/gone"',
        "state:z.string().refine(n=>n.length>0)",
        ("z", "w", "q"),
    )
    new = server(
        "sendText:z.object({text:z.string(),how:q,at:z.number()})",
        'came:"session/came"',
        'state:z.enum(["done"])',
        ("z", "w", "q"),
    )
    assert zcode_changes(ZCodeProtocol(old), ZCodeProtocol(same)) == []
    assert zcode_changes(ZCodeProtocol(old), ZCodeProtocol(new)) == [
        "methods added: `session/came`",
        "methods removed: `session/gone`",
        "commands removed: `old`",
        "command `sendText` changed:"
        "\n  - `at`: (none) → `number()`"
        '\n  - `how`: `enum(["queue","guide"]).optional()` → `enum(["queue","guide"])`',
        "row `turnHeader` changed:"
        '\n  - `state`: `string().refine(…)` → `enum(["done"])`',
    ], zcode_changes(ZCodeProtocol(old), ZCodeProtocol(new))


def resolve(node: dict, definitions: dict) -> dict:
    """Follows `$ref`, one-member `allOf` and nullable `anyOf` wrappers."""
    for _ in range(32):
        if "$ref" in node:
            node = definitions.get(node["$ref"].rsplit("/", 1)[-1], {})
            continue
        if "properties" in node or "additionalProperties" in node:
            return node
        wrapped = [
            member
            for member in node.get("allOf") or node.get("anyOf") or []
            if isinstance(member, dict) and member.get("type") != "null"
        ]
        if len(wrapped) != 1:
            return node
        node = wrapped[0]
    return node


def schema_has(schema: dict, key: str) -> bool:
    """Whether the dotted `key` exists; a `*` segment is a map key."""
    definitions, node = definitions_of(schema), schema
    for segment in key.split("."):
        node = resolve(node, definitions)
        if segment == "*":
            extra = node.get("additionalProperties")
            if extra is None or extra is False:
                return False
            node = extra if isinstance(extra, dict) else {}
        else:
            node = (node.get("properties") or {}).get(segment)
            if not isinstance(node, dict):
                return False
    return True


# --- Codex -----------------------------------------------------------------

LEGACY_ARM = re.compile(r'((?:"[^"]*"\s*\|\s*)*"[^"]*")\s*=>\s*(concat!\(.*?\)|"[^"]*")', re.S)


def parse_legacy_fields(source: str) -> dict[str, list[str]]:
    """`codex-rs/utils/cli/src/legacy_fields.rs`: the frozen `-c` vocabulary,
    parent path → accepted names (`*` = any map key, `**` = opaque)."""
    table = {}
    for paths, names in LEGACY_ARM.findall(source.partition("match path")[2]):
        words = " ".join(re.findall(r'"([^"]*)"', names)).split()
        for path in re.findall(r'"([^"]*)"', paths):
            table[path] = words
    if "" not in table:
        raise CheckError("legacy_fields.rs has no root entry: its format changed")
    return table


def legacy_has(table: dict[str, list[str]], key: str) -> bool:
    path = ""
    for segment in key.split("."):
        names = table.get(path, [])
        if names == ["**"]:
            return True
        if segment != "*" and segment in names:
            name = segment
        elif "*" in names:
            name = "*"
        else:
            return False
        path = f"{path}.{name}" if path else name
    return True


def codex_surface(version: str) -> dict:
    raw = CODEX_RAW.format(version)
    bundle = json.loads(zstd.decompress(fetch(raw + CODEX_BUNDLE)))
    schemas = {
        name: json.loads(text) if isinstance(text, str) else text
        for name, text in bundle["json_schema"].items()
    }
    methods = {}
    for kind in CODEX_KINDS:
        if f"{kind}.json" not in schemas:
            raise CheckError(f"rust-v{version}: the bundle has no {kind}.json")
        methods[kind] = []
        for variant in schemas[f"{kind}.json"].get("oneOf", []):
            method = variant.get("properties", {}).get("method", {})
            methods[kind] += method.get("enum") or ([method["const"]] if "const" in method else [])
    definitions = {}
    for name in CODEX_DEFINITIONS:
        for key, value in definitions_of(schemas.get(name, {})).items():
            definitions.setdefault(key, value)
    config = fetch_json(raw + "core/config.schema.json")
    return {"methods": methods, "definitions": definitions, "config": config}


def check_codex(config: dict, work: Path, out: Path, section: Section) -> None:
    section.baseline = config["baseline"]
    section.newest = newest = github_newest(CODEX_RELEASES, "rust-v")
    new = codex_surface(newest)
    if newest != section.baseline:
        old = codex_surface(section.baseline)
        for kind in CODEX_KINDS:
            section.findings += added_removed(
                f"{kind} methods", old["methods"][kind], new["methods"][kind]
            )
        section.findings += definition_changes("protocol", old["definitions"], new["definitions"])
        if changes := schema_changes(
            without_definitions(old["config"]), without_definitions(new["config"])
        ):
            section.findings.append(f"config.schema.json root changed:{listing(changes)}")
        section.findings += definition_changes(
            "config.schema.json", definitions_of(old["config"]), definitions_of(new["config"])
        )
    # The `-c` keys Codeg passes must still be accepted (DESIGN §16.3).
    keys = json.loads(read(CATALOG / "codex.json"))["config_override_keys"]
    try:
        legacy = parse_legacy_fields(
            fetch(CODEX_RAW.format(newest) + "utils/cli/src/legacy_fields.rs").decode()
        )
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
        legacy = None
        section.findings.append(
            f"`legacy_fields.rs` is gone at rust-v{newest}: find where `-c` is validated now"
        )
    for key in keys:
        if not schema_has(new["config"], key):
            section.findings.append(f"`-c` key {code(key)} is not in config.schema.json")
        if legacy is not None and not legacy_has(legacy, key):
            section.findings.append(
                f"`-c` key {code(key)} is not in the frozen `-c` vocabulary (legacy_fields.rs)"
            )
    section.notes.append(f"`-c` keys checked at rust-v{newest}: {codes(keys)}")


# --- Claude ----------------------------------------------------------------

TS_EXPORT = re.compile(
    r"^export declare (?:abstract )?(?:type|interface|class|const|let|var|function|enum|namespace) (\w+)",
    re.M,
)
TS_OBJECT_TYPE = re.compile(r"^(?:export )?declare type (\w+) = \{(.*?)^\};", re.M | re.S)


def claude_surface(text: str) -> tuple[set[str], set[str]]:
    """The exported names, and the `subtype` of each control request."""
    union = re.search(r"\bSDKControlRequestInner\s*=\s*([^;]+);", text)
    if not union:
        raise CheckError("sdk.d.ts has no `SDKControlRequestInner`")
    bodies = dict(TS_OBJECT_TYPE.findall(text))
    subtypes = set()
    for member in (part.strip() for part in union.group(1).split("|")):
        match = re.search(r"\bsubtype:\s*['\"]([^'\"]+)['\"]", bodies.get(member, ""))
        subtypes.add(match.group(1) if match else f"(unread: {member})")
    return set(TS_EXPORT.findall(text)), subtypes


def check_claude(config: dict, work: Path, out: Path, section: Section) -> None:
    meta = npm_meta(config["package"])
    section.baseline = baseline = config["baseline"]
    section.newest = newest = npm_version(meta, "latest")
    if newest == baseline:
        return
    old = read(locate(npm_unpack(meta, baseline, work), "sdk.d.ts"))
    new = read(locate(npm_unpack(meta, newest, work), "sdk.d.ts"))
    (old_exports, old_subtypes), (new_exports, new_subtypes) = map(claude_surface, (old, new))
    section.findings += added_removed("exported names", old_exports, new_exports)
    section.findings += added_removed("control-request subtypes", old_subtypes, new_subtypes)
    count = save_diff(
        out, "claude-sdk.d.ts.diff", old, new, (f"sdk.d.ts@{baseline}", f"sdk.d.ts@{newest}")
    )
    section.notes.append(f"full `sdk.d.ts` diff ({count} lines): artifact `claude-sdk.d.ts.diff`")


# --- Pi --------------------------------------------------------------------

JS_TOKEN = re.compile(
    r"""\s*(?:(?P<end>\])|(?P<string>"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*')|,|//[^\n]*|/\*.*?\*/)""",
    re.S,
)


def js_string_array(source: str, name: str) -> list[str]:
    """The string literals of the array literal that follows `name`. Only
    backslash-escaped characters are unescaped (`\\\\s` → `\\s`), which is all a
    regex source written as a string uses; anything rarer shows up as a
    pattern mismatch for a human to read."""
    start = source.find(name)
    if start < 0:
        raise CheckError(f"`{name}` not found")
    position = source.index("[", start) + 1
    items = []
    while True:
        match = JS_TOKEN.match(source, position)
        if not match:
            raise CheckError(f"`{name}`: cannot read {source[position:position + 40]!r}")
        position = match.end()
        if match.group("end"):
            return items
        if match.group("string"):
            items.append(re.sub(r"\\(.)", r"\1", match.group("string")[1:-1], flags=re.S))


def rpc_commands(text: str) -> set[str]:
    """The `type` literals of Pi's `RpcCommand` union."""
    block = re.search(r"^export type RpcCommand\s*=(.*?)^\};", text, re.M | re.S)
    if not block:
        raise CheckError("rpc-types.d.ts has no `RpcCommand`")
    commands = set()
    for member in re.split(r"\}\s*\|\s*\{", block.group(1)):
        if match := re.search(r"\btype:\s*['\"]([^'\"]+)['\"]", member):
            commands.add(match.group(1))
    if not commands:
        raise CheckError("rpc-types.d.ts: no command `type` literals")
    return commands


def check_pi(config: dict, work: Path, out: Path, section: Section) -> None:
    meta = npm_meta(config["package"])
    section.baseline = baseline = config["baseline"]
    section.newest = newest = npm_version(meta, "latest")
    if newest != baseline:
        old = rpc_commands(read(locate(npm_unpack(meta, baseline, work), PI_RPC_TYPES)))
        new = rpc_commands(read(locate(npm_unpack(meta, newest, work), PI_RPC_TYPES)))
        section.findings += added_removed("RPC commands", old, new)
    # Quota patterns: the pi-ai the newest Pi pins, against the catalog (§5C).
    ai_package = config["ai_package"]
    ai_meta = npm_meta(ai_package)
    pinned = meta["versions"][newest].get("dependencies", {}).get(ai_package, "")
    ai_version = pinned if EXACT_VERSION.fullmatch(pinned) else npm_version(ai_meta, "latest")
    section.notes.append(f"`{ai_package}` {config['ai_baseline']} → {ai_version}")
    retry = read(locate(npm_unpack(ai_meta, ai_version, work), PI_RETRY))
    upstream = js_string_array(retry, PI_LIMIT_PATTERN)
    catalog = [entry["pattern"] for entry in json.loads(read(CATALOG / "pi.json"))["limit_patterns"]]
    if added := [pattern for pattern in upstream if pattern not in catalog]:
        section.findings.append(f"new upstream quota patterns (mirror into pi.json): {codes(added)}")
    if gone := [pattern for pattern in catalog if pattern not in upstream]:
        section.findings.append(f"pi.json quota patterns no longer upstream: {codes(gone)}")


# --- OpenCode --------------------------------------------------------------


def opencode_routes(api: dict) -> dict[str, dict]:
    """`METHOD /path` → the route's operation."""
    return {
        f"{method.upper()} {path}": operation
        for path, item in api["paths"].items()
        for method, operation in item.items()
        if method in ("get", "post", "put", "patch", "delete")
    }


def opencode_events(api: dict) -> set[str]:
    """The `type` of each event of the stream (a plugin's `rpc.` ones have
    none of their own)."""
    schemas = api["components"]["schemas"]
    types = set()
    for member in schemas.get(OPENCODE_EVENTS, {}).get("anyOf", []):
        name = (resolve(member, schemas).get("properties") or {}).get("type", {})
        types.update(name.get("enum") or ([name["const"]] if "const" in name else []))
    if not types:
        raise CheckError(f"openapi.json has no `{OPENCODE_EVENTS}` with event types")
    return types


def opencode_shape(operation: dict) -> dict:
    """An operation's parameters, body and answers (by status) as one schema."""

    def content(holder: dict) -> dict:
        return next(iter((holder.get("content") or {}).values()), {}).get("schema") or {}

    parameters = operation.get("parameters", [])
    return {
        "properties": {
            "parameters": {
                "properties": {item["name"]: item.get("schema") or {} for item in parameters},
                "required": [item["name"] for item in parameters if item.get("required")],
            },
            "body": content(operation.get("requestBody") or {}),
            "answers": {
                "properties": {
                    status: content(answer)
                    for status, answer in operation.get("responses", {}).items()
                }
            },
        }
    }


def reachable(roots: list[dict], schemas: dict) -> dict:
    """The definitions `roots` refer to, directly or through one another."""
    found, open_nodes = {}, list(roots)
    while open_nodes:
        node = open_nodes.pop()
        if isinstance(node, list):
            open_nodes += node
        elif isinstance(node, dict):
            open_nodes += node.values()
            target = node.get("$ref")
            name = target.rsplit("/", 1)[-1] if isinstance(target, str) else None
            if name in schemas and name not in found:
                found[name] = schemas[name]
                open_nodes.append(schemas[name])
    return found


def opencode_changes(old: dict, new: dict) -> list[str]:
    """Every route and event added or removed; for the routes Codeg calls,
    also what changed in them and in the definitions they use, the events'
    among them. The stream itself only repeats the list of event types."""
    before, after = opencode_routes(old), opencode_routes(new)
    lines = added_removed("routes", before, after)
    lines += added_removed("event types", opencode_events(old), opencode_events(new))
    used = {
        route: (opencode_shape(before[route]), opencode_shape(after[route]))
        for route in OPENCODE_ROUTES
        if route in before and route in after
    }
    for route, shapes in used.items():
        if route != OPENCODE_STREAM and (changes := schema_changes(*shapes)):
            lines.append(f"{code(route)} changed:{listing(changes)}")
    old_used, new_used = (
        reachable([shapes[side] for shapes in used.values()], api["components"]["schemas"])
        for side, api in enumerate((old, new))
    )
    for definitions in (old_used, new_used):
        definitions.pop(OPENCODE_EVENTS, None)
    return lines + definition_changes("API", old_used, new_used)


def check_opencode(config: dict, work: Path, out: Path, section: Section) -> None:
    section.baseline = baseline = config["baseline"]
    section.newest = newest = github_newest(OPENCODE_RELEASES, "v")
    new = fetch_json(OPENCODE_API.format(newest))
    if newest != baseline:
        section.findings += opencode_changes(fetch_json(OPENCODE_API.format(baseline)), new)
    routes = opencode_routes(new)
    if gone := [route for route in OPENCODE_ROUTES if route not in routes]:
        section.findings.append(f"routes Codeg calls that v{newest} doesn't have: {codes(gone)}")
    section.notes.append(f"{len(OPENCODE_ROUTES)} routes Codeg calls checked at v{newest}")


# --- ZCode -----------------------------------------------------------------

JS_WORD = re.compile(r'"(?:[^"\\]|\\.)*"|\.?[A-Za-z_$][\w$]*|.', re.S)
JS_FIELD = re.compile(r'([\w$]+|"[^"]*"):')
# What these are given is code or a pattern, not a schema.
ZOD_CODE = (".preprocess", ".refine", ".regex", ".superRefine", ".transform")


def js_end(text: str, start: int) -> int:
    """Where the expression at `start` ends: at a comma, a semicolon or the
    bracket it stands in."""
    depth = 0
    for match in JS_WORD.finditer(text, start):
        word = match.group()
        if depth == 0 and word in (",", ";", ")", "]", "}"):
            return match.start()
        depth += (word in ("(", "[", "{")) - (word in (")", "]", "}"))
    return len(text)


def js_parts(body: str) -> list[str]:
    """What stands between the commas of `body`."""
    parts, at = [], 0
    while at < len(body):
        end = js_end(body, at)
        parts.append(body[at:end])
        at = end + 1
    return parts


def js_object(text: str, start: int) -> str:
    """The inside of the object whose brace is at `start`."""
    end = js_end(text, start + 1)
    while end < len(text) and text[end] == ",":
        end = js_end(text, end + 1)
    return text[start + 1 : end]


class ZCodeProtocol:
    """The schemas in ZCode's server, which is one minified file. Its variables
    have other names in every build: they are followed to what they stand for,
    and the names are never compared."""

    def __init__(self, text: str) -> None:
        self.text = text
        found = re.search(r"\bsendText:([\w$]+)\.object\(", text)
        if not found:
            raise CheckError("zcode.cjs has no `sendText` command")
        self.zod = zod = found.group(1)
        self.defined: dict[str, int] = {}
        for match in re.finditer(
            rf"(?<![\w$.])([\w$]+)=(?={re.escape(zod)}\.|"
            rf"[\w$]+\.(?:extend|omit|partial|pick)\(|\{{|\[\")",
            text,
        ):
            self.defined.setdefault(match.group(1), match.end())
        self.methods = {
            method
            for known in ('sessionResume:"', 'commandsQuery:"')
            for method in re.findall(r':"([\w-]+(?:/[\w-]+)+)"', self.holding(known))
        }
        self.commands = {
            field.group(1): self.fields(part[field.end() :])
            for part in js_parts(self.holding(f"sendText:{zod}.object("))
            if (field := JS_FIELD.match(part))
        }
        # A row begins with the fields that every row has.
        row = r"\{\.\.\.([\w$]+),kind:" + re.escape(zod) + r'\.literal\("(\w+)"\)'
        rows = [(m.group(1), m.group(2), m.start()) for m in re.finditer(row, text)]
        shared = {base for base, kind, _ in rows if kind == "turnHeader"}
        self.rows = {kind: self.fields(text, at) for base, kind, at in rows if base in shared}
        if not self.rows:
            raise CheckError("zcode.cjs has no `turnHeader` row")
        others = {
            "state": f"pendingInteractions:{zod}.array(",
            "row change": f'op:{zod}.literal("row.delta")',
            "answer": f'status:{zod}.enum(["accepted","rejected"',
        }
        self.others = {
            name: self.fields("{" + self.holding(known) + "}") for name, known in others.items()
        }
        # The rows are compared by themselves.
        state = self.others["state"]
        self.others["state"] = {k: v for k, v in state.items() if not k.startswith("rows.")}

    def holding(self, known: str) -> str:
        """The inside of the object that has `known` for a field."""
        at = start = self.text.find(known)
        if at < 0:
            raise CheckError(f"zcode.cjs has no `{known}`")
        depth = 0
        while depth >= 0:
            start -= 1
            depth += (self.text[start] == "}") - (self.text[start] == "{")
        return js_object(self.text, start)

    def fields(self, text: str, start: int = 0) -> dict[str, set[str]]:
        """The path of each field in the schema at `start`, with its type. In a
        union the same field may have several."""
        found: dict[str, set[str]] = {}
        self.follow(text[start : js_end(text, start)], "", found, ())
        return found

    def follow(self, schema: str, path: str, found: dict[str, set[str]], within: tuple) -> str:
        """Adds the fields of `schema` to `found`; returns the schema with
        `{…}` in place of them."""
        said, at = [], 0
        while at < len(schema):
            word = JS_WORD.match(schema, at).group()
            at += len(word)
            if word == self.zod:
                kind = JS_WORD.match(schema, at).group()
                said.append(kind.removeprefix("."))
                at += len(kind)
            elif word == "{":
                inside = js_object(schema, at - 1)
                at += len(inside) + 1
                for part in js_parts(inside):
                    field = JS_FIELD.match(part)
                    if field:
                        inner = f"{path}.{field.group(1)}".lstrip(".")
                        kind = self.follow(part[field.end() :], inner, found, within)
                        found.setdefault(inner, set()).add(kind)
                    else:
                        self.follow(part.removeprefix("..."), path, found, within)
                said.append("{…}")
            elif word in ZOD_CODE and schema[at : at + 1] == "(":
                at += len(js_object(schema, at)) + 2
                said.append(f"{word}(…)")
            elif re.match(r"[A-Za-z_$]", word):
                start = self.defined.get(word)
                if start is None or word in within:
                    said.append("_")
                else:
                    schema_of = self.text[start : js_end(self.text, start)]
                    said.append(self.follow(schema_of, path, found, (*within, word)))
            else:
                said.append(word)
        return "".join(said)


def field_changes(old: dict[str, set[str]], new: dict[str, set[str]]) -> list[tuple[str, str]]:
    def said(kinds: set[str] | None) -> str:
        return code(" or ".join(sorted(kinds))) if kinds else "(none)"

    return [
        (path, f"{said(old.get(path))} → {said(new.get(path))}")
        for path in sorted(old.keys() | new.keys())
        if old.get(path) != new.get(path)
    ]


def zcode_changes(old: ZCodeProtocol, new: ZCodeProtocol) -> list[str]:
    """Every method, command and kind of row added or removed, and the fields
    that changed: of the commands Codeg sends, the rows, the state, a row's
    changes and the answer to a command."""
    lines = added_removed("methods", old.methods, new.methods)
    lines += added_removed("commands", old.commands, new.commands)
    lines += added_removed("rows", old.rows, new.rows)
    pairs = [
        (f"command {code(name)}", old.commands.get(name), new.commands.get(name))
        for name in ZCODE_COMMANDS
    ]
    pairs += [(f"row {code(name)}", old.rows[name], new.rows.get(name)) for name in old.rows]
    pairs += [(name, fields, new.others[name]) for name, fields in old.others.items()]
    for label, before, after in pairs:
        if before is not None and after is not None and (changes := field_changes(before, after)):
            lines.append(f"{label} changed:{listing(changes)}")
    return lines


def zcode_server(version: str) -> ZCodeProtocol:
    """Of the app at `version`, from a package of the vendor's for Linux."""
    build = ZCODE_BUILD.format(version)
    listed = re.search(
        r"url: (\S+\.pkg\.tar\.zst)\s+sha512: (\S+)", fetch(build + "latest.yml").decode()
    )
    if not listed:
        raise CheckError(f"ZCode {version} has no `.pkg.tar.zst` for Linux")
    data = fetch(build + listed.group(1))
    check_integrity(listed.group(1), data, {"integrity": f"sha512-{listed.group(2)}"})
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:zst") as archive:
        for member in archive:
            if member.name.endswith(ZCODE_SERVER):
                return ZCodeProtocol(archive.extractfile(member).read().decode())
    raise CheckError(f"ZCode {version} has no `{ZCODE_SERVER}`")


def check_zcode(config: dict, work: Path, out: Path, section: Section) -> None:
    section.baseline = baseline = config["baseline"]
    manifest = fetch(ZCODE_NEWEST).decode()
    found = re.search(r"^version: (\d+\.\d+\.\d+)$", manifest, re.M)
    if not found:
        raise CheckError(f"no version in what the app's update address says: {manifest[:200]}")
    section.newest = newest = found.group(1)
    if newest != baseline:
        section.findings += zcode_changes(zcode_server(baseline), zcode_server(newest))
        section.notes.append("the parameters of the older methods (`session/…`) aren't compared")


# --- ACP -------------------------------------------------------------------


def acp_surface(path: Path) -> tuple[set[str], dict]:
    definitions = definitions_of(json.loads(read(path)))
    methods = {
        value["x-method"]
        for value in definitions.values()
        if isinstance(value, dict) and value.get("x-method")
    }
    return methods, definitions


def check_acp(config: dict, work: Path, out: Path, section: Section) -> None:
    meta = npm_meta(config["package"])
    section.baseline = baseline = config["baseline"]
    section.newest = newest = npm_version(meta, "latest")
    if newest == baseline:
        return
    old_root, new_root = npm_unpack(meta, baseline, work), npm_unpack(meta, newest, work)
    for rel in ACP_SCHEMAS:
        old_methods, old_definitions = acp_surface(locate(old_root, rel))
        new_methods, new_definitions = acp_surface(locate(new_root, rel))
        section.findings += added_removed(f"`{rel}` methods", old_methods, new_methods)
        section.findings += definition_changes(f"`{rel}`", old_definitions, new_definitions)


# --- DeepSeek DSH ----------------------------------------------------------


def dsh_methods(text: str) -> set[str]:
    """`<Map>: <name>` for each key of the exported `…Map` interfaces (the
    request, client-request and notification tables)."""
    text = re.sub(r"/\*.*?\*/|//[^\n]*", "", text, flags=re.S)
    methods, current, depth = set(), None, 0
    for line in text.splitlines():
        if current is None:
            if match := re.match(r"export interface (\w+Map)\b.*\{\s*$", line):
                current, depth = match.group(1), 1
            continue
        if depth == 1 and (key := re.match(r"\s*['\"]([^'\"]+)['\"]\??\s*:", line)):
            methods.add(f"{current}: {key.group(1)}")
        depth += line.count("{") - line.count("}")
        if depth <= 0:
            current = None
    return methods


def check_dsh(config: dict, work: Path, out: Path, section: Section) -> None:
    meta = npm_meta(config["package"])
    section.baseline = baseline = config["baseline"]
    section.newest = newest = npm_version(meta, config.get("dist_tag", "latest"))
    if newest == baseline:
        return
    old_root, new_root = npm_unpack(meta, baseline, work), npm_unpack(meta, newest, work)
    section.findings.append(
        "a new version: judge the R10 §5 conditions (all five must hold before a native"
        " DSH driver is reconsidered), then bump the baseline"
    )
    section.findings += [f"[ ] {n}. {text}" for n, text in enumerate(DSH_CONDITIONS, 1)]
    old, new = read(locate(old_root, DSH_TYPES)), read(locate(new_root, DSH_TYPES))
    section.findings += added_removed("protocol methods", dsh_methods(old), dsh_methods(new)) or [
        "no protocol method or notification names added or removed"
    ]
    for rel, artifact in ((DSH_TYPES, "dsh-types.d.ts.diff"), ("README.md", "dsh-README.md.diff")):
        try:
            before, after = read(locate(old_root, rel)), read(locate(new_root, rel))
        except CheckError:
            continue
        labels = (f"{rel}@{baseline}", f"{rel}@{newest}")
        count = save_diff(out, artifact, before, after, labels)
        section.notes.append(f"`{rel}` diff ({count} lines): artifact `{artifact}`")


# --- main ------------------------------------------------------------------

CHECKS = {
    "codex": check_codex,
    "claude": check_claude,
    "pi": check_pi,
    "opencode": check_opencode,
    "zcode": check_zcode,
    "acp": check_acp,
    "dsh": check_dsh,
}


def render(sections: list[Section]) -> str:
    lines = [
        "# Agent protocol schema diff",
        "",
        "| Source | Baseline | Newest | Result |",
        "|---|---|---|---|",
    ]
    lines += [f"| {s.name} | {s.baseline} | {s.newest} | {s.status} |" for s in sections]
    for s in sections:
        lines += ["", f"## {s.name}: {s.baseline} → {s.newest}", ""]
        if s.error:
            lines.append(f"Could not check: {s.error}")
        elif not s.findings:
            lines.append("No change.")
        lines += [f"- {finding}" for finding in s.findings]
        if s.notes:
            lines += ["", "Notes:", ""] + [f"- {note}" for note in s.notes]
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description="Diff the protocol surfaces of agent releases.")
    parser.add_argument("--out", type=Path, help="directory for the report and diffs")
    parser.add_argument("--baselines", type=Path, default=HERE / "baselines.json")
    parser.add_argument(
        "--self-test", action="store_true", help="check the schema diff offline, then exit"
    )
    args = parser.parse_args()
    if args.self_test:
        self_test()
        print("self-test passed")
        return 0
    if args.out is None:
        parser.error("--out is required")
    args.out.mkdir(parents=True, exist_ok=True)
    baselines = json.loads(read(args.baselines))
    sections = []
    with tempfile.TemporaryDirectory(prefix="agent-schema-diff-") as temp:
        for name, check in CHECKS.items():
            section = Section(name)
            sections.append(section)
            work = Path(temp) / name
            work.mkdir()
            try:
                check(baselines[name], work, args.out, section)
            except Exception as error:  # any failure: "could not check"
                section.error = f"{type(error).__name__}: {error}"
    report = render(sections)
    (args.out / "report.md").write_text(report, encoding="utf-8")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write(report)
    else:
        sys.stdout.write(report)
    return 1 if any(s.error or s.findings for s in sections) else 0


if __name__ == "__main__":
    sys.exit(main())

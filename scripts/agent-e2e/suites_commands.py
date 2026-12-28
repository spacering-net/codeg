"""Claude Code's commands that Codeg answers itself, `/plugin` and `/status`,
and a plugin installed from the page beside open conversations. As in
suites.py."""

import hashlib
import io
import json
import re
import shutil
import subprocess
import threading
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from harness import PROGRAM, processes, until
from host_os import runs
from suites import elsewhere, play

# Who has the suite.
AGENTS = ("claude_code",)
SKILL = "---\nname: hello\ndescription: Says hello.\n---\nSay hello.\n"


def commands(r):
    site = Site()
    env = r.env
    # Where a server that isn't a release looks for the plugins of the page.
    r.env = lambda: {**env(), "CODEG_SRN_ORIGIN": site.origin}
    r.setup()
    play(r, [status, not_one_of_them, typed, typed_on_another_login, stopped_midway, from_the_page])


# --- helpers ------------------------------------------------------------------


def plugin_files(name):
    """A plugin with one skill, `<name>:hello`."""
    manifest = {"name": name, "version": "1.0.0", "description": "Says hello"}
    return {".claude-plugin/plugin.json": json.dumps(manifest), "skills/hello/SKILL.md": SKILL}


def marketplace(r, name, plugin, source=None):
    """A folder that is a marketplace with one plugin, which is in it or comes
    from `source`."""
    shop = r.root / "shops" / name
    files = {} if source else {f"plugins/{plugin}/{path}": text for path, text in plugin_files(plugin).items()}
    entry = {"name": plugin, "description": "Says hello", "source": source or f"./plugins/{plugin}"}
    about = {"name": name, "owner": {"name": "e2e"}, "plugins": [entry]}
    files[".claude-plugin/marketplace.json"] = json.dumps(about)
    for path, text in files.items():
        (shop / path).parent.mkdir(parents=True, exist_ok=True)
        (shop / path).write_text(text)
    return shop


def told(r, c, conv, text, what):
    """What a command is answered with, without the model being asked."""
    mark = len(r.llm_log())
    r.turn(c, conv, text, what)
    # Without tools it is the title of a turn before.
    asked = [x for x in r.asked_since(mark) if x["tools"]]
    r.check(not asked, "  and the model isn't asked", asked)
    said = r.items(c, "assistant_text")
    return said[-1]["text"] if said else ""


def offers(r, c, plugin):
    """Whether the conversation has the plugin's commands."""
    listed = r.snap(c)["session"].get("commands") or []
    return any(plugin in command["name"] for command in listed)


class Site:
    """SpaceRing's catalog, as much of it as it takes to install one plugin,
    `REF`, which runs nothing by itself."""

    REF, ID, NAME, STATE = "e2e.test/welcomer", "0199b0aa-0000-7000-8000-0000000000e2", "welcomer", "e2e-state-1"

    def __init__(self):
        packed = io.BytesIO()
        files = {path: text.encode() for path, text in plugin_files(self.NAME).items()}
        with zipfile.ZipFile(packed, "w") as z:
            for path, data in files.items():
                z.writestr(path, data)
        self.zip = packed.getvalue()
        sha = lambda data: hashlib.sha256(data).hexdigest()
        self.listing = [
            {"path": path, "sha256": sha(data), "size": len(data), "executable": False} for path, data in files.items()
        ]
        self.sha, self.exec = sha(self.zip), sha(b"nothing runs")
        site = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.answer(site.get(self.path.split("?")[0]))

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
                self.answer(site.post(self.path, body))

            def answer(self, found):
                status, found = (404, {"error": "not_found"}) if found is None else (200, found)
                is_file = isinstance(found, bytes)
                data = found if is_file else json.dumps(found).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/octet-stream" if is_file else "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *_):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.origin = f"http://127.0.0.1:{server.server_port}"

    def get(self, path):
        item, archive = f"/api/harness/v1/items/{self.REF}", f"/api/harness/v1/archives/{self.sha}.zip"
        host = {"host": "claude", "manifest": ".claude-plugin/plugin.json", "skills": 1}
        whole = {"revision": 1, "version": "1.0.0"}
        plugin = {
            "name": self.NAME,
            "hosts": [host],
            "unknownManifests": [],
            "components": [{"kind": "skill", "name": "hello", "path": "skills/hello", "summary": "Says hello."}],
            "autorun": [],
            "autorunFiles": [],
            "mcpUnpinned": [],
            "execSha256": self.exec,
            "approved": True,
            "full": whole,
            "notFull": None,
        }
        published = {**whole, "publishedAt": "2026-11-01T00:00:00.000Z"}
        adapters = {"claude": {"enabled": True, "minVersion": None, "maxVersion": None}}
        return {
            "/api/harness/v1/config": {"plugins": {"adapters": adapters}},
            item: {"id": self.ID, "ref": self.REF, "latest": {"revision": 1}},
            f"{item}/versions/1": {
                "item": {"id": self.ID, "ref": self.REF, "kind": "plugin", "title": {"en": "Welcomer"}},
                "version": {**published, "status": "ok"},
                "archive": {"url": archive, "sha256": self.sha, "size": len(self.zip)},
                "files": self.listing,
                "source": None,
                "plugin": plugin,
                "permissions": {},
                "risk": "low",
                "reviewed": True,
                "advisories": [],
            },
            archive: self.zip,
        }.get(path)

    def post(self, path, body):
        if path != "/api/harness/v1/resolve":
            return None
        whole = {"revision": 1, "version": "1.0.0"}
        state = {
            "revision": 1,
            "status": "ok",
            "risk": "low",
            "reviewed": True,
            "permissions": {},
            "checks": {},
            "packages": [],
            "plugin": {"approved": True, "full": whole, "execSha256": self.exec},
            "stateSha256": self.STATE,
        }
        item = {
            "status": "listed",
            "ref": self.REF,
            "kind": "plugin",
            "latest": {**whole, "publishedAt": "2026-11-01T00:00:00.000Z"},
            "advisories": [],
            "installed": state,
        }
        gone = {"status": "unavailable"}
        return {"items": [{**(item if x["id"] == self.ID else gone), "id": x["id"]} for x in body["installed"]]}


# --- scenes -------------------------------------------------------------------


def status(r):
    """`/status` says which Claude Code runs, and what the conversation is on."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before status", "a conversation begins")
    said = told(r, c, conv, "/status", "/status is answered")
    lines = dict(re.findall(r"^\*\*([^*]+):\*\* (.*?)\s*$", said, re.M))
    ask = [str(r.root / "bin" / PROGRAM[r.agent]), "--version"]
    version = subprocess.run(ask, env=r.env(), capture_output=True, text=True, check=True).stdout.split()[0]
    r.check(lines.get("Version") == version, f"with its version, {version}", said)
    r.check((lines.get("Directory") or "").endswith(f"/{r.ws.name}"), "and the folder it works in", said)
    r.check(lines.get("Session") == f"`{r.session_of(conv)}`", "and its session", said)
    r.turn(c, conv, "SAY after status", "and the conversation goes on")
    r.must("acp_disconnect", {"connectionId": c})


def not_one_of_them(r):
    """What `/plugin` can't do is told so, with what it can."""
    conv = r.new()
    c, _ = r.connect(conv)
    said = told(r, c, conv, "/plugin foo", "/plugin foo is answered")
    r.check("`/plugin foo` can't be run here." in said and "/plugin install" in said, "with what can be typed", said)
    r.must("acp_disconnect", {"connectionId": c})


def installs(r, c, conv, shop, plugin):
    """A marketplace is added and its plugin installed, by what is typed."""
    said = told(r, c, conv, f'/plugin marketplace add "{shop}"', "a marketplace in a folder is added")
    listed = told(r, c, conv, "/plugin marketplace list", "the marketplaces are listed")
    r.check(f"`{shop.name}`" in listed, "with that one", [said, listed])
    said = told(r, c, conv, f"/plugin install {plugin}@{shop.name}", "a plugin of it is installed")
    r.check("The change is in effect in this conversation." in said, "and in effect", said)
    r.check(until(lambda: offers(r, c, plugin), 5), "with its commands", r.snap(c)["session"].get("commands"))
    listed = told(r, c, conv, "/plugin list", "the plugins are listed")
    r.check(f"`{plugin}@{shop.name}`: 1.0.0" in listed, "with that one", listed)


def typed(r):
    """A marketplace in a folder, and a plugin of it."""
    conv = r.new()
    c, _ = r.connect(conv)
    installs(r, c, conv, marketplace(r, "corner", "greeter"), "greeter")
    said = told(r, c, conv, "/plugin", "/plugin shows all of it")
    r.check("`greeter@corner`" in said and "`corner`: " in said and "You can type:" in said, "in one answer", said)
    r.turn(c, conv, "SAY after plugins", "and the conversation goes on")
    r.must("acp_disconnect", {"connectionId": c})


def typed_on_another_login(r):
    """On a login with a folder of its own, the plugins are that folder's."""
    records = r.home / ".claude/plugins/installed_plugins.json"
    before = records.read_text() if records.exists() else None
    other = elsewhere(r)
    r.wait_ready(other)
    conv = r.new(agentInstance=other)
    c, _ = r.connect(conv)
    said = told(r, c, conv, "/plugin", "/plugin on another login")
    # The CLI lists what it brings itself, too.
    clean = "greeter" not in said and "`corner`" not in said
    r.check(clean, "has nothing of the terminal's own", said)
    installs(r, c, conv, marketplace(r, "abroad", "guide"), "guide")
    after = records.read_text() if records.exists() else None
    r.check(after == before, "and the terminal's own plugins are as they were", after)
    r.must("acp_disconnect", {"connectionId": c})


def stopped_midway(r):
    """Stop while a plugin is being fetched: nothing goes on, nothing is
    installed."""
    conv = r.new()
    c, _ = r.connect(conv)
    source = {"source": "url", "url": "https://127.0.0.1/slow.git"}
    shop = marketplace(r, "faraway", "slow", source)
    told(r, c, conv, f'/plugin marketplace add "{shop}"', "a marketplace whose plugin is elsewhere is added")
    # Fetching it takes as long as this.
    waits = "sleep 3137"
    fetching = lambda: [p for p, (_, line) in processes().items() if runs(line, waits)]
    git = r.root / "bin/git"
    git.write_text(f'#!/bin/sh\ncase " $* " in *slow.git*) exec {waits};; esac\nexec "{shutil.which("git")}" "$@"\n')
    git.chmod(0o755)
    try:
        n = len(r.snap(c)["turns"]) + 1
        r.prompt(c, conv, "/plugin install slow@faraway")
        r.check(until(fetching, 30), "its plugin is being fetched", r.snap(c)["items"][-1:])
        r.must("acp_cancel", {"connectionId": c})
        end = r.settled(c, n, 15)
        said = r.items(c, "assistant_text")[-1]["text"]
        r.check(end and said.startswith("Stopped."), "stop ends it", [end, said])
        r.check(until(lambda: not fetching(), 5), "with what it had started", fetching())
    finally:
        git.unlink()
    listed = told(r, c, conv, "/plugin list", "the plugins are listed")
    r.check("slow@faraway" not in listed, "without it", listed)
    r.turn(c, conv, "SAY after the stop", "and the conversation goes on")
    r.must("acp_disconnect", {"connectionId": c})


def from_the_page(r):
    """A plugin installed from the page: a conversation that is idle has it at
    once, one that is at work when it is opened again."""
    idle, busy = r.new(), r.new()
    c, _ = r.connect(idle)
    r.turn(c, idle, "SAY idle", "a conversation is idle")
    d, _ = r.connect(busy)
    n = r.streaming(d, busy, total=120)
    ask = {"itemRef": Site.REF, "agents": [r.agent], "modes": {r.agent: "native"}}
    plan = r.must("harness_plugin_plan", ask)
    r.check(plan["target"] == 1 and not plan["blocking"], "the page offers a plugin", plan)
    body = {
        "itemRef": Site.REF,
        "revision": plan["target"],
        "installName": plan["install_name"],
        "hosts": {r.agent: "native"},
        "stateSha256": Site.STATE,
    }
    done = r.must("harness_plugin_install", body, 120)
    row = next((x for x in done["hosts"] if x["agent"] == r.agent), {})
    r.check(done["outcome"] == "installed" and row.get("status") == "done", "and installs it", done)
    codes = [x["code"] for x in row.get("issues") or []]
    r.check("plugin_conversations_at_work" in codes, "and says that a conversation is at work", row)
    r.check(until(lambda: offers(r, c, Site.NAME), 5), "the idle one has it", r.snap(c)["session"].get("commands"))
    r.check(not offers(r, d, Site.NAME), "the one at work doesn't", r.snap(d)["session"].get("commands"))
    r.check(not r.snap(d)["turns"][-1].get("stop_reason"), "and works on", r.snap(d)["turns"][-1:])
    r.must("acp_cancel", {"connectionId": d})
    r.settled(d, n, 15)
    d = r.reopen(busy, d)
    r.check(until(lambda: offers(r, d, Site.NAME), 10), "opened again it has it", r.snap(d)["session"].get("commands"))
    for x in (c, d):
        r.must("acp_disconnect", {"connectionId": x})


SUITES = {"commands": commands}

"""What the suites run on: one codeg-server on one official CLI, in a throwaway
home, with the scripted model of fake_llm.py."""

import json
import shutil
import socket
import sqlite3
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import host_os
from host_os import EXE, PACE, WINDOWS, processes

HERE = Path(__file__).resolve().parent
DEAD_PROXY = "http://127.0.0.1:9"
# codeg-acp's drivers/unknown.rs, `WARNING`: the CLI sent a kind of frame, or
# asked for something, that this version of Codeg doesn't know.
UNKNOWN = "sent something this version of Codeg doesn't know:"
PROGRAM = {
    "claude_code": "claude",
    "codex": "codex",
    "pi": "pi",
    "open_code": "opencode",
    "zcode": "zcode",
    "kimi_code": "kimi",
    "cline": "cline",
    "grok": "grok",
    "copilot": "copilot",
}
# What each talks to a model provider of Codeg's.
PROTOCOL = {
    "claude_code": "anthropic_messages",
    "codex": "openai_responses",
    "pi": "openai_chat",
    "open_code": "openai_chat",
    "zcode": "anthropic_messages",
    "kimi_code": "openai_chat",
    "cline": "openai_responses",
    "grok": "anthropic_messages",
    "copilot": "openai_chat",
}
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def listening(port):
    with socket.socket() as s:
        return s.connect_ex(("127.0.0.1", port)) == 0


def until(fn, secs, step=0.2):
    """The first true answer of `fn` within `secs`, else None."""
    end = time.time() + secs * PACE
    while time.time() < end:
        if value := fn():
            return value
        time.sleep(step)
    return None


def alive(pids):
    now = processes()
    return [p for p in pids if p in now and "<defunct>" not in now[p][1]]


def brief(item):
    rest = {k: v for k, v in item.items() if k not in ("item_id", "id")}
    text = json.dumps(rest, ensure_ascii=False)
    return f"{item.get('item_id') or item.get('id')} {text[:160]}"


class Run:
    """One agent, one suite, one home."""

    def __init__(self, agent, suite, program, server_dir, work):
        self.agent, self.program, self.server_dir = agent, program, Path(server_dir)
        self.name = f"{PROGRAM[agent]:<8} {suite:<8}"
        self.root = Path(work) / f"{agent}-{suite}"
        if self.root.exists():
            shutil.rmtree(self.root)
        for d in ("home", "data", "ws", "tmp", "bin", "logs", "web"):
            (self.root / d).mkdir(parents=True)
        (self.root / "web/index.html").write_text("<!doctype html>")
        self.path = host_os.path_with(self.root / "bin", program, PROGRAM[agent])
        self.home, self.ws = self.root / "home", self.root / "ws"
        self.port, self.llm = free_port(), free_port()
        self.checks, self.started, self.t0 = [], [], time.time()
        self.server = self.folder = None
        self.source = agent  # what conversations run on; the agent's own settings
        self.keys = {}  # source -> the key its requests carry
        self.seen = {}  # every process that ever ran under the server
        self.also = []  # models its providers have besides the one it starts with
        self.others = {}  # agent -> program, of those the suite needs beside this one
        self.announcements = []  # what `webhook` heard

    # --- telling ------------------------------------------------------------

    def say(self, *words):
        line = " ".join(str(w) for w in words)
        print(f"{self.name} [{time.time() - self.t0:5.1f}] {line}", flush=True)

    def check(self, ok, what, detail=""):
        self.checks.append((bool(ok), what))
        self.say("ok  " if ok else "FAIL", what, "" if ok else f":: {str(detail)[:800]}")
        return ok

    # --- processes ----------------------------------------------------------

    def env(self):
        e = {
            **host_os.home_env(self.home, self.root / "tmp"),
            "PATH": self.path,
            "CODEG_DATA_DIR": str(self.root / "data"),
            "CODEG_PORT": str(self.port),
            "CODEG_HOST": "127.0.0.1",
            "CODEG_TOKEN": "e2e",
            "CODEG_STATIC_DIR": str(self.root / "web"),
            "CODEG_MCP_BIN": str(self.server_dir / f"codeg-mcp{EXE}"),
            "RUST_LOG": "info",
            "RUST_BACKTRACE": "1",
        }
        if self.agent == "zcode":
            # Codeg looks for the app itself first, and this computer may have it.
            e["ZCODE_BIN"] = str(self.program)
        # Everything but this computer is unreachable.
        proxies = {k: DEAD_PROXY for k in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY")}
        proxies["NO_PROXY"] = "127.0.0.1,localhost"
        e.update(proxies)
        # The two spellings are one name on Windows, and a program may fail
        # on finding it twice.
        if not WINDOWS:
            e.update({k.lower(): v for k, v in proxies.items()})
        return e

    def spawn(self, argv, env, log):
        with open(self.root / "logs" / log, "ab") as out:
            group = host_os.own_group()
            p = subprocess.Popen(argv, env=env, stdout=out, stderr=subprocess.STDOUT, cwd=self.root, **group)
        self.started.append(p)
        return p

    def start_server(self):
        p = self.spawn([str(self.server_dir / f"codeg-server{EXE}")], self.env(), "server.log")

        def up():
            if p.poll() is not None:
                raise RuntimeError("the server exited")
            try:
                return self.api("health", timeout=2)[0] == 200
            except OSError:
                return False

        if not until(up, 60):
            raise RuntimeError("the server did not come up")
        self.server = p

    def quit(self, secs):
        """Codeg is asked to end; whether it has, within `secs`."""
        host_os.ask_to_end(self.server)
        try:
            code = self.server.wait(secs * PACE)
        except subprocess.TimeoutExpired:
            return False
        if code:
            # Ended by the signal itself: nothing was put in order.
            self.check(False, "Codeg ends in good order", f"exit {code}")
        return True

    def restart(self):
        """Codeg quits and starts again."""
        if not self.quit(30):
            self.check(False, "the server stops")
            self.server.kill()
            self.server.wait(10)
        self.start_server()

    def children(self):
        """Every process under the server: {pid: command}."""
        ps, seen, todo = processes(), {}, [self.server.pid]
        while todo:
            parent = todo.pop()
            for pid, (ppid, command) in ps.items():
                if ppid == parent and pid not in seen and "ps -axo" not in command:
                    seen[pid] = command[:200]
                    todo.append(pid)
        self.seen.update(seen)
        return seen

    def cli(self):
        """The CLI's own processes, not Codeg's helpers under it."""
        return [p for p, command in self.children().items() if "codeg-mcp" not in command]

    @staticmethod
    def signal(pids, sig):
        host_os.send(pids, sig)

    def finish(self):
        if self.server:
            self.children()
        for p in reversed(self.started):
            host_os.end_group(p)
        time.sleep(1)
        # A frozen CLI doesn't hear SIGTERM.
        now = processes()
        left = [p for p, command in self.seen.items() if p in now and now[p][1][:200] == command]
        self.signal(left, host_os.KILL)
        if self.server:
            log = (self.root / "logs/server.log").read_text(encoding="utf-8", errors="replace")
            news = sorted({line.split(UNKNOWN, 1)[1].strip() for line in log.splitlines() if UNKNOWN in line})
            self.check(not news, "the CLI sent nothing Codeg doesn't know", news)
        bad = [what for ok, what in self.checks if not ok]
        self.say(f"pass={len(self.checks) - len(bad)} fail={len(bad)}")
        return bad

    # --- Codeg's API --------------------------------------------------------

    def api(self, command, body=None, timeout=60):
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.port}/api/{command}",
            data=json.dumps(body or {}).encode(),
            headers={"Content-Type": "application/json", "Authorization": "Bearer e2e"},
        )
        try:
            with OPENER.open(request, timeout=timeout * PACE) as f:
                raw = f.read()
                return f.status, json.loads(raw) if raw else None
        except urllib.error.HTTPError as e:
            raw = e.read()
            try:
                return e.code, json.loads(raw)
            except ValueError:
                return e.code, raw.decode(errors="replace")

    def must(self, command, body=None, timeout=60):
        status, answer = self.api(command, body, timeout)
        if status != 200:
            raise RuntimeError(f"{command}: {status} {str(answer)[:500]}")
        return answer

    def webhook(self):
        """A webhook for what Codeg announces; the kinds of it so far, in order.
        `self.announcements` has all of each."""
        heard, announcements = [], self.announcements

        class Hook(BaseHTTPRequestHandler):
            def do_POST(self):
                told = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                announcements.append(told)
                heard.append(told["event"])
                self.send_response(204)
                self.end_headers()

            def log_message(self, *_):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Hook)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        hook = {"url": f"http://127.0.0.1:{server.server_port}/", "enabled": True}
        self.must("set_chat_event_webhooks", {"webhooks": [hook]})
        return heard

    def all_heard(self, heard, since):
        """How much was announced, once the end of the turn that began at `since`
        is among it: that comes on its own, after the turn."""
        until(lambda: "turn_complete" in heard[since:], 10)
        return len(heard)

    def announced(self, heard, since, kind, what):
        """After the first `since` of `heard`, a turn's end was announced as
        `kind`, once."""

        def ends():
            return [k for k in heard[since:] if k in ("turn_complete", "error")]

        until(ends, 10)
        time.sleep(1)  # a second one
        self.check(ends() == [kind], what, ends())

    def llm_log(self, arg=None):
        """What reached the model, all of it or the requests for `arg`."""
        path = self.root / "logs/llm.jsonl"
        got = [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
        return [x for x in got if arg is None or x.get("arg") == arg]

    def asked_since(self, mark):
        """The model's requests after the first `mark` of the log; lists of
        models aren't any, nor are predictions of the next message and titles
        of conversations, which come when a turn is over."""
        aside = ("NEXT", '{"title":"e2e"}')
        return [
            x for x in self.llm_log()[mark:]
            if x.get("api") and x.get("kind") not in aside and x.get("arg") not in aside
        ]

    def open_gate(self, file):
        """The model goes on with every `GATE <file> …`."""
        (self.root / "logs" / file).touch()

    # --- setting up ---------------------------------------------------------

    def setup(self):
        """The model, the server, the agent pointed at the model, a folder."""
        model = [sys.executable, "-I", str(HERE / "fake_llm.py"), str(self.llm), str(self.root / "logs/llm.jsonl")]
        self.spawn(model, host_os.system_env(), "llm.out")
        if not until(lambda: listening(self.llm), 30):
            raise RuntimeError("the model did not come up")
        if self.agent == "pi":
            self.pi_home(self.home / ".pi/agent", "sk-one")
            self.keys["pi"] = "sk-one"
        if self.agent == "open_code":
            self.opencode_home()
        if self.agent == "zcode":
            self.zcode_home("sk-mine")
        self.start_server()
        self.wait_ready(self.agent, any_state=True)
        if self.agent != "pi":
            self.source = self.add_provider("fake", "sk-one")
        self.folder = self.must("open_folder_in_workspace", {"path": str(self.ws)})["id"]

    def opencode_home(self, key=None, **more):
        """OpenCode's own settings, with `key` for a provider of its own,
        `mine`. Its shell only asks when it is told to."""
        folder = self.home / ".config/opencode"
        folder.mkdir(parents=True, exist_ok=True)
        ask = [{"action": "shell", "resource": "*", "effect": "ask"}]
        config = {"share": "disabled", "update": "disable", "permissions": ask, **more}
        if key:
            model = {"name": "Fake 1", "limit": {"context": 200000, "output": 8000}}
            mine = {
                "name": "Mine",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": {"baseURL": f"http://127.0.0.1:{self.llm}/v1", "apiKey": key},
                "models": {"fake-1": model},
            }
            config["providers"] = {"mine": mine}
        (folder / "opencode.json").write_text(json.dumps(config))

    def zcode_home(self, key):
        """ZCode's own settings, with a provider that the user added in the app."""
        folder = self.home / ".zcode/v2"
        folder.mkdir(parents=True)
        endpoint = {"type": "anthropic-messages", "baseUrl": f"http://127.0.0.1:{self.llm}/v1", "headers": {}}
        mine = {
            "group": "standard-personal",
            "access": {"type": "api-key", "apiKey": key},
            "api": endpoint,
            "personalModelIds": ["fake-1"],
        }
        rule = {"providerId": "custom:mine", "providerName": "Mine", "config": mine}
        config = {
            "providerConfigRules": {"providerRules": [rule]},
            "modelConfigRules": {"providerModelRules": [], "manualProviderModelRules": []},
            "defaultModelSelection": {"providerId": "custom:mine", "modelId": "fake-1"},
        }
        (folder / "provider_config.json").write_text(json.dumps({"schemaVersion": 1, "config": config}))
        self.keys["zcode"] = key

    def pi_home(self, home, key, name="fake"):
        home.mkdir(parents=True, exist_ok=True)
        model = {"id": "fake-1", "name": "Fake 1", "contextWindow": 200000, "maxTokens": 8000}
        provider = {
            "baseUrl": f"http://127.0.0.1:{self.llm}/v1",
            "api": "openai-completions",
            "apiKey": key,
            "models": [model],
        }
        (home / "models.json").write_text(json.dumps({"providers": {name: provider}}))
        (home / "settings.json").write_text(json.dumps({"defaultProvider": name, "defaultModel": "fake-1"}))

    def add_provider(self, name, key, host="127.0.0.1", path="", model="fake-1"):
        """The model, with `key`, as one more source of the agent: its id. By
        another name of this computer, or under a `path`, it is another address."""
        claude = self.agent == "claude_code"
        protocol = PROTOCOL[self.agent]
        # Without the version in this format alone.
        version = "" if protocol == "anthropic_messages" else "/v1"
        endpoint = {
            "protocol": protocol,
            "baseUrl": f"http://{host}:{self.llm}{path}{version}",
        }
        provider = {
            "name": name,
            "apiKey": key,
            "endpoints": [endpoint],
            "models": [{"id": id, "name": id.replace("fake-", "Fake ")} for id in (model, *self.also)],
        }
        made = self.must("create_model_provider", {"input": provider})
        if claude:
            model = json.dumps({"main": model, **({"pickerModels": self.also} if self.also else {})})
        target = {
            "kind": self.agent,
            "protocol": protocol,
            "model": model,
        }
        id = self.must("source_add_provider", {"input": {"providerId": made["id"], "targets": [target]}})[0]["id"]
        self.keys[id] = key
        self.wait_ready(id)
        return id

    def change_key(self, name, key, id):
        """Another key for the provider `name`, which the source `id` runs on."""
        made = next(p for p in self.must("list_model_providers", {}) if p["name"] == name)
        self.must("update_model_provider", {"input": {"id": made["id"], "apiKey": key}})
        self.keys[id] = key

    def add_built_in(self, provider, key):
        """One of the providers in the agent's own settings, which holds `key`:
        its id."""
        listed = self.must("source_built_in_providers", {"kind": self.agent})
        self.check(provider in [x["id"] for x in listed], "its own provider can be a source", listed)
        made = {"kind": self.agent, "nativeProvider": provider}
        id = self.must("source_add_built_in", {"input": made})["id"]
        self.keys[id] = key
        self.wait_ready(id)
        return id

    def add_login(self, **input):
        """One more login of the agent, signed in to already: its id."""
        body = {"input": {"kind": self.agent, **input}}
        if self.agent == "codex":
            # It signs in with OpenAI alone, in no terminal: what that would
            # bring about is put there.
            id = self.must("source_add_login", body)["id"]
            with closing(sqlite3.connect(self.root / "data/codeg.db", timeout=10)) as db, db:
                db.execute("UPDATE agent_instance SET pending = 0 WHERE id = ?", (id,))
            self.must("agent_auth_cancel", {"instance": id})
            return id
        # The login is there already, in the folder or in `env`: Codeg sees no
        # new one come, and takes the user's word.
        added = self.must("source_add_login", {**body, "interaction": {"type": "terminal", "command": ""}})
        id = added["id"]
        flow = lambda: self.must("agent_auth_flow", {"instance": id}) or {}
        if not until(lambda: flow().get("can_confirm"), 60):
            raise RuntimeError(f"the sign-in of {id}: {flow()}")
        self.must("agent_auth_confirm", {"instance": id, "flow": flow()["id"]})
        if not until(lambda: flow().get("phase") == "succeeded", 30):
            raise RuntimeError(f"the sign-in of {id} doesn't end: {flow()}")
        return id

    def wait_ready(self, instance, secs=30, any_state=False):
        """Readiness knows about `instance`, and it can start."""

        def known():
            for row in self.must("agent_readiness_list"):
                if row.get("instance") == instance and "checking" not in json.dumps(row).lower():
                    return any_state or row["launch"]["type"] == "ready"
            return False

        t = time.time()
        ok = until(known, secs)
        self.say("ready" if ok else "NOT READY", instance, f"after {time.time() - t:.1f}s")

    # --- conversations ------------------------------------------------------

    def new(self, **more):
        body = {
            "folderId": self.folder,
            "agentType": self.agent,
            "agentInstance": self.source,
            "title": None,
            **more,
        }
        return self.must("create_conversation", body)

    def row(self, conv):
        rows = self.must("list_all_conversations", {})
        return next((r for r in rows if r["id"] == conv), None)

    def snap(self, c):
        x = self.must("conversation_transcript_snapshot", {"connectionId": c})
        for k in ("turns", "items", "open_requests"):
            x.setdefault(k, [])
        return x

    def caught_up(self, c, held):
        """`held`, an earlier `snap`, with what the server says changed since:
        what a page shows that missed the events (`mergeChanges` there). None
        when the two don't fit."""
        since = {"seq": held["seq"], "older": held.get("older")}
        told = self.must("conversation_transcript_snapshot", {"connectionId": c, "since": since})
        changes = told.get("changes")
        if changes is None:
            return None
        items, turns = told.get("items", []), {t["turn_id"]: t for t in held["turns"]}
        left = {i["id"] for i in items} | set(changes.get("removed", []))
        shown = [i for i in held["items"] if i["id"] not in left]
        for at, item in zip(changes.get("at", []), items):
            shown.insert(at, item)
        turns.update({t["turn_id"]: t for t in told.get("turns", [])})
        if (len(shown), len(turns)) != (changes["items"], changes["turns"]):
            return None
        return {"items": shown, "turns": list(turns.values())}

    def items(self, c, kind):
        return [i for i in self.snap(c)["items"] if i.get("type") == kind]

    def notices(self, c, code):
        return [i for i in self.items(c, "notice") if i.get("code") == code]

    def answer(self, c, request):
        """Yes, by the option that says so."""
        options = request.get("options") or []
        words = ("allow", "accept", "trust", "yes")
        yes = [o for o in options if any(w in json.dumps(o).lower() for w in words)]
        picked = (yes or options or [{}])[0]
        option = picked.get("option_id") or picked.get("id")
        body = {
            "connectionId": c,
            "requestId": request["request_id"],
            "answer": {"type": "option", "option_id": option},
        }
        self.must("conversation_request_respond", body)
        self.say("answered", request.get("subject"), "with", option)

    def opening(self, conv=None, session=None):
        return {"agentType": self.agent, "workingDir": str(self.ws), "conversationId": conv, "sessionId": session}

    def connect(self, conv=None, session=None):
        """Opens a conversation, answering trust cards on the way."""
        t = time.time()
        c = self.must("acp_connect", self.opening(conv, session), 120)
        answered = set()

        def up():
            for q in self.snap(c)["open_requests"]:
                if q["request_id"] not in answered:
                    answered.add(q["request_id"])
                    self.answer(c, q)
            s = self.must("acp_get_session_snapshot", {"connectionId": c}) or {"status": "disconnected"}
            ended = str(s.get("status")).lower() in ("error", "disconnected")
            return s if s.get("selectors_ready") or s.get("last_error") or ended else None

        s = until(up, 90) or {}
        ok = s.get("selectors_ready") and not s.get("last_error")
        self.check(ok, f"connect ({time.time() - t:.1f}s)", {k: s.get(k) for k in ("status", "last_error")})
        return c, s

    def session_of(self, conv):
        d = self.must("get_folder_conversation", {"conversationId": conv})
        return (d.get("summary") or d).get("external_id")

    def reopen(self, conv, c=None):
        if c:
            self.api("acp_disconnect", {"connectionId": c})
        return self.connect(conv, self.session_of(conv))[0]

    def refusal(self, conv):
        """What a conversation that was open before is refused with when it is
        opened again; None when it opens."""
        status, answer = self.api("acp_connect", self.opening(conv, self.session_of(conv)), 120)
        if status != 200:
            return json.dumps(answer)

        def told():
            s = self.must("acp_get_session_snapshot", {"connectionId": answer})
            if s is None:
                return "the connection ended without a word"
            return json.dumps(s["last_error"]) if s.get("last_error") else s.get("selectors_ready")

        said = until(told, 90)
        self.api("acp_disconnect", {"connectionId": answer})
        return None if said is True else str(said)

    def message(self, c, conv, text, **more):
        return {
            "connectionId": c,
            "blocks": [{"type": "text", "text": text}],
            "folderId": self.folder,
            "conversationId": conv,
            "clientMessageId": str(uuid.uuid4()),
            **more,
        }

    def prompt(self, c, conv, text, **more):
        # It may have to go to another source first.
        return self.must("acp_prompt", self.message(c, conv, text, **more), 120)

    def settled(self, c, n, secs=60, answering=False):
        """Turn number `n` (from 1) once it and every other have ended."""
        answered = set()

        def ended():
            now = self.snap(c)
            if answering:
                for q in now["open_requests"]:
                    if q["request_id"] not in answered:
                        answered.add(q["request_id"])
                        self.answer(c, q)
            turns = now["turns"]
            if len(turns) >= n and all(t.get("stop_reason") for t in turns):
                return turns[n - 1]
            return None

        return until(ended, secs)

    def turn(self, c, conv, text, what, secs=60, answering=False):
        """One turn that has to end normally."""
        n = len(self.snap(c)["turns"])
        self.prompt(c, conv, text)
        end = self.settled(c, n + 1, secs, answering)
        self.check(end and end["stop_reason"] == "end_turn", what, end or self.snap(c)["turns"][-1:])
        return end

    def streaming(self, c, conv, words=2, total=60):
        """A reply of `total` words, two a second, once `words` of it are here;
        the turn's number."""
        n = len(self.snap(c)["turns"]) + 1
        self.prompt(c, conv, f"SLOW {total}")
        needle = f"w{words} "
        if not until(lambda: needle in json.dumps(self.snap(c)["items"][-3:]), 60):
            raise RuntimeError("the long reply didn't start")
        return n

    # --- sources ------------------------------------------------------------

    def runs_on(self, conv):
        """What the conversation runs on, and what is picked for its next message."""
        return self.must("conversation_source_get", {"conversationId": conv})

    def switch(self, conv, to, when):
        """The status and the answer of picking `to` for the conversation."""
        return self.api("source_switch", {"conversationId": conv, "to": to, "when": when}, 120)

    def stop(self, conv):
        """The stop of a conversation whose source can't be used, if it has one."""
        return self.must("conversation_stop_get", {"conversationId": conv})

    def stopped(self, conv, phase="asking", secs=60):
        """The conversation's stop once it is that far."""

        def there():
            stop = self.stop(conv)
            return stop if stop and stop["phase"] == phase else None

        return until(there, secs)

    def answer_stop(self, conv, stop, action, others=()):
        """What became of the answer: for this conversation, then the others."""
        body = {
            "conversationId": conv,
            "attemptId": stop["attempt_id"],
            "action": action,
            "remember": False,
            "others": list(others),
        }
        return self.must("source_stop_answer", body, 120)

    def answering_in_the_background(self, c):
        """Answers what `c` asks until the returned function is called."""
        stop, answered = threading.Event(), set()

        def loop():
            while not stop.wait(0.2):
                try:
                    for q in self.snap(c)["open_requests"]:
                        if q["request_id"] not in answered:
                            answered.add(q["request_id"])
                            self.answer(c, q)
                except Exception:  # the connection may be gone by now
                    pass

        threading.Thread(target=loop, daemon=True).start()
        return stop.set

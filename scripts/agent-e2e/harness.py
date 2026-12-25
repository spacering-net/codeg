"""What the suites run on: one codeg-server on one official CLI, in a throwaway
home, with the scripted model of fake_llm.py. Unix only (it uses signals)."""

import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
DEAD_PROXY = "http://127.0.0.1:9"
# codeg-acp's drivers/unknown.rs, `WARNING`: the CLI sent a kind of frame, or
# asked for something, that this version of Codeg doesn't know.
UNKNOWN = "sent something this version of Codeg doesn't know:"
PROGRAM = {"claude_code": "claude", "codex": "codex", "pi": "pi"}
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
    end = time.time() + secs
    while time.time() < end:
        if value := fn():
            return value
        time.sleep(step)
    return None


def processes():
    """{pid: (parent, command)} of this computer."""
    out = subprocess.run(["ps", "-axo", "pid,ppid,command"], capture_output=True, text=True).stdout
    rows = (line.split(None, 2) for line in out.splitlines()[1:])
    return {int(r[0]): (int(r[1]), r[2]) for r in rows if len(r) == 3}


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
        self.agent, self.server_dir = agent, Path(server_dir)
        self.name = f"{PROGRAM[agent]:<6} {suite:<8}"
        self.root = Path(work) / f"{agent}-{suite}"
        if self.root.exists():
            shutil.rmtree(self.root)
        for d in ("home", "data", "ws", "tmp", "bin", "logs", "web"):
            (self.root / d).mkdir(parents=True)
        (self.root / "web/index.html").write_text("<!doctype html>")
        (self.root / "bin" / PROGRAM[agent]).symlink_to(program)
        for tool in ("node", "npm", "npx"):
            if found := shutil.which(tool):
                (self.root / "bin" / tool).symlink_to(found)
        self.home, self.ws = self.root / "home", self.root / "ws"
        self.port, self.llm = free_port(), free_port()
        self.checks, self.started, self.t0 = [], [], time.time()
        self.server = self.folder = None
        self.seen = {}  # every process that ever ran under the server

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
            "HOME": str(self.home),
            "PATH": f"{self.root}/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "TMPDIR": str(self.root / "tmp"),
            "LANG": "en_US.UTF-8",
            "SHELL": "/bin/bash",
            "NO_PROXY": "127.0.0.1,localhost",
            "no_proxy": "127.0.0.1,localhost",
            "CODEG_DATA_DIR": str(self.root / "data"),
            "CODEG_PORT": str(self.port),
            "CODEG_HOST": "127.0.0.1",
            "CODEG_TOKEN": "e2e",
            "CODEG_STATIC_DIR": str(self.root / "web"),
            "CODEG_MCP_BIN": str(self.server_dir / "codeg-mcp"),
            "RUST_LOG": "info",
            "RUST_BACKTRACE": "1",
        }
        # Everything but this computer is unreachable.
        for k in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
            e[k] = e[k.lower()] = DEAD_PROXY
        return e

    def spawn(self, argv, env, log):
        with open(self.root / "logs" / log, "ab") as out:
            p = subprocess.Popen(
                argv, env=env, stdout=out, stderr=subprocess.STDOUT, start_new_session=True, cwd=self.root
            )
        self.started.append(p)
        return p

    def start_server(self):
        p = self.spawn([str(self.server_dir / "codeg-server")], self.env(), "server.log")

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
        for p in pids:
            try:
                os.kill(p, sig)
            except ProcessLookupError:
                pass

    def finish(self):
        if self.server:
            self.children()
        for p in reversed(self.started):
            try:
                os.killpg(p.pid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError):
                pass
        time.sleep(1)
        # A frozen CLI doesn't hear SIGTERM.
        now = processes()
        self.signal([p for p, command in self.seen.items() if p in now and now[p][1][:200] == command], signal.SIGKILL)
        if self.server:
            log = (self.root / "logs/server.log").read_text(errors="replace")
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
            with OPENER.open(request, timeout=timeout) as f:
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

    def llm_log(self, arg=None):
        """What reached the model, all of it or the requests for `arg`."""
        path = self.root / "logs/llm.jsonl"
        got = [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
        return [x for x in got if arg is None or x.get("arg") == arg]

    # --- setting up ---------------------------------------------------------

    def setup(self):
        """The model, the server, the agent pointed at the model, a folder."""
        model = [sys.executable, "-I", str(HERE / "fake_llm.py"), str(self.llm), str(self.root / "logs/llm.jsonl")]
        self.spawn(model, {"PATH": "/usr/bin:/bin"}, "llm.out")
        if not until(lambda: listening(self.llm), 30):
            raise RuntimeError("the model did not come up")
        if self.agent == "pi":
            self.pi_home(self.home / ".pi/agent", "sk-one")
        self.start_server()
        self.wait_ready(self.agent, any_state=True)
        if self.agent != "pi":
            self.bind_provider()
        self.folder = self.must("open_folder_in_workspace", {"path": str(self.ws)})["id"]

    def pi_home(self, home, key):
        home.mkdir(parents=True, exist_ok=True)
        model = {"id": "fake-1", "name": "Fake 1", "contextWindow": 200000, "maxTokens": 8000}
        provider = {
            "baseUrl": f"http://127.0.0.1:{self.llm}/v1",
            "api": "openai-completions",
            "apiKey": key,
            "models": [model],
        }
        (home / "models.json").write_text(json.dumps({"providers": {"fake": provider}}))
        (home / "settings.json").write_text(json.dumps({"defaultProvider": "fake", "defaultModel": "fake-1"}))

    def bind_provider(self):
        claude = self.agent == "claude_code"
        endpoint = {
            "protocol": "anthropic_messages" if claude else "openai_responses",
            "baseUrl": f"http://127.0.0.1:{self.llm}" + ("" if claude else "/v1"),
        }
        provider = {
            "name": "fake",
            "apiKey": "sk-one",
            "endpoints": [endpoint],
            "models": [{"id": "fake-1", "name": "Fake 1"}],
        }
        made = self.must("create_model_provider", {"input": provider})
        self.must(
            "acp_update_agent_env",
            {
                "agentType": self.agent,
                "enabled": True,
                "env": {},
                "modelProviderId": made["id"],
                "modelProviderModel": json.dumps({"main": "fake-1"}) if claude else "fake-1",
            },
        )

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

    def new(self):
        return self.must("create_conversation", {"folderId": self.folder, "agentType": self.agent, "title": None})

    def row(self, conv):
        rows = self.must("list_all_conversations", {})
        return next((r for r in rows if r["id"] == conv), None)

    def snap(self, c):
        x = self.must("conversation_transcript_snapshot", {"connectionId": c})
        for k in ("turns", "items", "open_requests"):
            x.setdefault(k, [])
        return x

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

    def connect(self, conv=None, session=None):
        """Opens a conversation, answering trust cards on the way."""
        t = time.time()
        body = {"agentType": self.agent, "workingDir": str(self.ws), "conversationId": conv, "sessionId": session}
        c = self.must("acp_connect", body, 120)
        answered = set()

        def up():
            for q in self.snap(c)["open_requests"]:
                if q["request_id"] not in answered:
                    answered.add(q["request_id"])
                    self.answer(c, q)
            s = self.must("acp_get_session_snapshot", {"connectionId": c})
            ended = str(s.get("status")).lower() in ("error", "disconnected")
            return s if s.get("selectors_ready") or s.get("last_error") or ended else None

        s = until(up, 60) or {}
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

    def prompt(self, c, conv, text, **more):
        body = {
            "connectionId": c,
            "blocks": [{"type": "text", "text": text}],
            "folderId": self.folder,
            "conversationId": conv,
            "clientMessageId": str(uuid.uuid4()),
            **more,
        }
        return self.must("acp_prompt", body)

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

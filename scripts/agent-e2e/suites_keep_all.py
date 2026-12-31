"""The whole conversation goes along to a source that keeps its sessions in another
folder, when the user says so. As in suites.py.

Codex's logins only talk to OpenAI, and its providers share one folder: there are
no two sources here that a thread could be copied between. What Codeg goes by
there is asked of the CLI itself (`rollouts_are_enough`)."""

import json
import queue
import shutil
import subprocess
import threading
import time

from host_os import PACE, end_group, own_group
from suites import RECORD, elsewhere, found, holds, item_id, play, reaches, repository, same_in_history, words

AGENTS = ("claude_code", "codex", "pi")


def keep(r):
    r.setup()
    if r.agent == "codex":
        return play(r, [rollouts_are_enough])
    r.other = elsewhere(r)
    scenes = [there_and_back, nobody_has_it_open, picked_for_later, went_on_there]
    if r.agent == "claude_code":
        scenes.append(files_put_back)
    play(r, scenes)


def file_of(r, session, there=False):
    """Where the CLI has the session: in the first source's folder, or in the
    other one's."""
    if r.agent == "claude_code":
        folder = r.root / "account" if there else r.home / ".claude"
        kept = folder.glob(f"projects/*/{session}.jsonl")
    else:
        folder = r.root / "account" if there else r.home / ".pi/agent"
        kept = folder.glob(f"sessions/**/*_{session}.jsonl")
    return next(iter(kept), None)


def goes(r, conv, to, c=None, keep=False, carried="recent", when="now"):
    """The conversation goes to another source; `carried` is what the menu says of
    it before."""
    r.wait_ready(to)
    menu = r.must("source_switch_options", {"conversationId": conv})
    row = next((x for x in menu if x["instance"] == to), {})
    said = (row.get("carried"), row.get("can_keep_all", False))
    r.check(said == (carried, carried == "recent"), f"the menu says so of {to}: {said}", menu)
    done = r.answering_in_the_background(c) if c else None
    began = time.time()
    body = {"conversationId": conv, "to": to, "when": when, "keepAll": keep}
    status, now = r.api("source_switch", body, 120)
    if done:
        done()
    where = (now.get("next") or {}).get("instance") if when != "now" else now.get("instance")
    r.check(status == 200 and where == to, f"it goes to {to} ({time.time() - began:.1f}s)", now)


def methods(r, conv):
    saved = r.must("conversation_history_transcript", {"conversationId": conv}).get("items") or []
    return [i["method"] for i in saved if i["type"] == "segment_boundary"]


def is_the_start(r, session, first, there, what):
    """The file of the session on one side begins with all of the other one's, which
    has what it had, `first`, and maybe a last word of its CLI's."""
    one, other = file_of(r, session, not there), file_of(r, session, there)
    is_so = one and other and other.read_bytes().startswith(one.read_bytes())
    r.check(is_so and one.read_bytes().startswith(first), what, [str(one), str(other)])


def leaves_nothing_behind(r):
    left = [str(p) for d in (r.home, r.root / "account") for p in d.rglob("*.codeg-tmp")]
    r.check(not left, "no temporary file is left", left)


def there_and_back(r):
    conv = r.new()
    c, _ = r.connect(conv)
    reaches(r, c, conv, "alpha", "sk-one", "a conversation begins")
    session = r.session_of(conv)
    first = file_of(r, session).read_bytes()

    goes(r, conv, r.other, c, keep=True)
    reaches(r, c, conv, "beta", "sk-two", "it goes on there")
    holds(r, "beta", ["alpha"])
    r.check(r.session_of(conv) == session, "in the session it has", [session, r.session_of(conv)])
    is_the_start(r, session, first, True, "of which the first source has what it had")

    # Back the same way, with nobody asking for it.
    second = file_of(r, session, there=True).read_bytes()
    goes(r, conv, r.source, c, carried="native")
    reaches(r, c, conv, "gamma", "sk-one", "and back")
    holds(r, "gamma", ["alpha", "beta"])
    is_the_start(r, session, second, False, "in the first source's own file")

    goes(r, conv, r.other, c, carried="native")
    reaches(r, c, conv, "delta", "sk-two", "and there again")
    holds(r, "delta", ["alpha", "beta", "gamma"])

    r.check(methods(r, conv) == ["resume_copied"] * 3, "behind a divider each time", methods(r, conv))
    same_in_history(r, c, conv)
    saved = r.must("conversation_history_transcript", {"conversationId": conv})["items"]
    written = [words(i) for i in saved if i["type"] == "user_message"]
    once = written == [f"SAY {word}" for word in ("alpha", "beta", "gamma", "delta")]
    r.check(once and RECORD not in json.dumps(saved), "every message is there once, and no record", written)
    hit = found(r, "beta", conv)
    r.check(hit and hit["matches"] == 2, "the search finds what was said once", hit)
    r.must("token_usage_sync", {"mode": "full"})
    report = r.must("token_usage_report", {"filter": {}})
    used = next((x for x in report["top_conversations"] if x["conversation_id"] == conv), {})
    r.check(used.get("turn_count") == 4, "and its usage is counted once", used)
    rows = [x for x in r.must("list_all_conversations", {}) if x.get("external_id") == session]
    r.check(len(rows) == 1, "it is one conversation in the list", rows)

    c = r.reopen(conv, c)
    reaches(r, c, conv, "epsilon", "sk-two", "opened again, it goes on")
    holds(r, "epsilon", ["alpha", "beta", "gamma", "delta"])
    r.must("acp_disconnect", {"connectionId": c})
    leaves_nothing_behind(r)


def nobody_has_it_open(r):
    """Whether the copy opens is known before the conversation is on it."""
    conv = r.new()
    c, _ = r.connect(conv)
    reaches(r, c, conv, "zeta", "sk-one", "a conversation begins")
    session = r.session_of(conv)
    r.must("acp_disconnect", {"connectionId": c})
    goes(r, conv, r.other, keep=True)
    ask = {"conversationId": conv, "agentType": r.agent, "follow": True}
    open_on = (r.must("acp_find_connection_for_conversation", ask) or {}).get("connection_id")
    r.check(open_on, "it is open there", open_on)
    c = r.reopen(conv, open_on)
    reaches(r, c, conv, "eta", "sk-two", "and goes on")
    holds(r, "eta", ["zeta"])
    r.check(r.session_of(conv) == session, "in the session it had", r.session_of(conv))
    r.must("acp_disconnect", {"connectionId": c})


def picked_for_later(r):
    """The next message takes all of it along, once that is what stands."""
    conv = r.new()
    c, _ = r.connect(conv)
    reaches(r, c, conv, "theta", "sk-one", "a conversation begins")
    session = r.session_of(conv)
    goes(r, conv, r.other, c, when="next_message")
    goes(r, conv, r.other, c, keep=True, when="next_message")
    r.check(r.runs_on(conv)["next"].get("keep_all"), "all of it is to go along", r.runs_on(conv))
    r.check(not file_of(r, session, there=True), "nothing is copied before the message")
    done = r.answering_in_the_background(c)
    reaches(r, c, conv, "iota", "sk-two", "the next message takes it there")
    done()
    holds(r, "iota", ["theta"])
    r.must("acp_disconnect", {"connectionId": c})


def went_on_there(r):
    """What was added to the first source's copy in a terminal stays, and the latest
    goes along."""
    conv = r.new()
    c, _ = r.connect(conv)
    reaches(r, c, conv, "kappa", "sk-one", "a conversation begins")
    session = r.session_of(conv)
    goes(r, conv, r.other, c, keep=True)
    kept = file_of(r, session)
    with open(kept, "ab") as file:
        file.write(b'{"type":"e2e"}\n')
    held = kept.read_bytes()
    reaches(r, c, conv, "lambda", "sk-two", "it goes on there")
    goes(r, conv, r.source, c, carried="native")
    r.check(kept.read_bytes() == held, "the first source's copy is as it was left")
    r.check(r.notices(c, "not_kept_whole"), "which the conversation says", r.items(c, "notice"))
    reaches(r, c, conv, "mu", "sk-one", "and goes on with the latest")
    holds(r, "mu", [], ["kappa", "lambda"])
    r.check(r.session_of(conv) != session, "in a session of its own", session)
    r.must("acp_disconnect", {"connectionId": c})
    leaves_nothing_behind(r)


def files_put_back(r):
    """What a turn did to the files can be taken back where the conversation was
    copied to."""
    before = r.ws, r.folder
    r.ws = repository(r, "put-back")
    r.folder = r.must("open_folder_in_workspace", {"path": str(r.ws)})["id"]
    try:
        conv = r.new()
        c, _ = r.connect(conv)
        note = r.ws / "note.txt"
        # What a command did to a file, Claude Code doesn't put back.
        for word in ("one", "two"):
            r.turn(c, conv, f"WRITE {note} {word}", f"the agent writes {word}", answering=True)
        goes(r, conv, r.other, c, keep=True)
        last = r.items(c, "user_message")[-1]
        text = "".join(b.get("text") or "" for b in last["content"])
        n = len(r.snap(c)["turns"])
        taken_back = {"itemId": item_id(last), "text": text, "restoreFiles": True}
        r.prompt(c, conv, "SAY put back", rewind=taken_back)
        end = r.settled(c, n)
        r.check(end and end["stop_reason"] == "end_turn", "a message is sent in place of the last one", end)
        r.check(note.read_text() == "one\n", "and the file is as it was before that", note.read_text())
        r.must("acp_disconnect", {"connectionId": c})
    finally:
        r.ws, r.folder = before


# --- Codex, without Codeg ----------------------------------------------------


class AppServer:
    """`codex app-server` on the scripted model, in a home of its own."""

    def __init__(self, r, home):
        home.mkdir(exist_ok=True)
        self.r, self.home, self.last = r, home, 0
        address = f"http://127.0.0.1:{r.llm}/v1"
        config = {
            "model_provider": "e2e",
            "model": "fake-1",
            "model_providers.e2e.name": "e2e",
            "model_providers.e2e.base_url": address,
            "model_providers.e2e.wire_api": "responses",
            "model_providers.e2e.env_key": "E2E_KEY",
        }
        argv = [str(r.program), "app-server"]
        for key, value in config.items():
            argv += ["-c", f"{key}={json.dumps(value)}"]
        env = {**r.env(), "CODEX_HOME": str(home), "E2E_KEY": "sk-e2e"}
        pipe = subprocess.PIPE
        log = open(r.root / "logs/app-server.log", "ab")
        self.process = subprocess.Popen(argv, env=env, stdin=pipe, stdout=pipe, stderr=log, **own_group())
        r.started.append(self.process)
        self.frames = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()
        self.ask("initialize", clientInfo={"name": "e2e", "title": "e2e", "version": "0"},
                 capabilities={"experimentalApi": True})
        self.write({"method": "initialized"})

    def read(self):
        for line in self.process.stdout:
            self.frames.put(json.loads(line))

    def write(self, frame):
        self.process.stdin.write(json.dumps(frame).encode() + b"\n")
        self.process.stdin.flush()

    def until(self, wanted, what):
        end = time.time() + 60 * PACE
        while (left := end - time.time()) > 0:
            try:
                frame = self.frames.get(timeout=left)
            except queue.Empty:
                break
            if wanted(frame):
                return frame
        raise RuntimeError(f"Codex didn't answer: {what}")

    def ask(self, method, **params):
        self.last += 1
        id = self.last
        self.write({"id": id, "method": method, "params": params})
        answer = self.until(lambda frame: frame.get("id") == id and "method" not in frame, method)
        if "error" in answer:
            raise RuntimeError(f"{method}: {answer['error']}")
        return answer["result"]

    def say(self, thread, word):
        text = {"type": "text", "text": f"SAY {word}", "text_elements": []}
        self.ask("turn/start", threadId=thread, input=[text])
        over = lambda f: f.get("method") == "turn/completed" and f["params"]["threadId"] == thread
        turn = self.until(over, f"the turn of {word}")["params"]["turn"]
        self.r.check(turn.get("status") == "completed", f"a turn: {word}", turn)

    def resume(self, thread):
        """As Codeg opens it: by its file."""
        self.ask("thread/resume", threadId=thread, path=str(self.rollout(thread)), excludeTurns=True)

    def rollout(self, thread):
        return next(self.home.glob(f"sessions/**/rollout-*-{thread}.jsonl"))

    def quit(self):
        end_group(self.process)
        self.process.wait(20)


def rollouts_are_enough(r):
    """A thread's rollout, copied to another home and brought up to date there, is
    all of the thread; a fork's goes with the one it was forked from."""
    one, two = r.root / "codex-one", r.root / "codex-two"

    def copied(from_, to, thread):
        source = from_.rollout(thread)
        dest = to.home / source.relative_to(from_.home)
        dest.parent.mkdir(parents=True, exist_ok=True)
        before = dest.read_bytes() if dest.exists() else b""
        now = source.read_bytes()
        r.check(now.startswith(before), f"what is there ({len(before)} bytes) is the start of it ({len(now)})")
        shutil.copyfile(source, dest)

    a = AppServer(r, one)
    thread = a.ask("thread/start", cwd=str(r.ws))["thread"]["id"]
    a.say(thread, "alpha")
    fork = a.ask("thread/fork", threadId=thread, excludeTurns=True)["thread"]["id"]
    a.say(fork, "branch")
    a.quit()

    b = AppServer(r, two)
    for each in (thread, fork):
        copied(a, b, each)
    # The one it was forked from first, by its id: only then does Codex know its turns.
    b.ask("thread/resume", threadId=thread, excludeTurns=True)
    b.resume(fork)
    listed = b.ask("thread/turns/list", threadId=fork, limit=50)["data"]
    r.check(len(listed) == 2, "a copied fork has the turns it was forked with", len(listed))
    b.say(fork, "twig")
    holds(r, "twig", ["alpha", "branch"])
    b.say(thread, "beta")
    holds(r, "beta", ["alpha"])
    b.quit()

    # Back over the older one, which this home knows.
    copied(b, a, thread)
    a = AppServer(r, one)
    a.resume(thread)
    a.say(thread, "gamma")
    holds(r, "gamma", ["alpha", "beta"])
    locks = [p.name for p in (one / "thread-writer-locks").glob("*.lock")]
    r.check(f"{thread}.lock" in locks, "Codex has a lock for a thread it has open, where Codeg looks", locks)
    a.quit()


SUITES = {"keep": keep}

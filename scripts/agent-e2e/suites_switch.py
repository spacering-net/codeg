"""Another agent in the middle of a conversation. As in suites.py.

A run has several agents in one home, each on the model with a key of its own:
that tells who was asked. The conversations begin with the agent the run is
for, and each has a folder nobody has worked in, so every agent asks whether it
is trusted."""

import copy
import json
import os
import shlex
import sqlite3
import subprocess
import threading
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from itertools import zip_longest

from harness import PROGRAM, alive, processes, until
from host_os import KILL, runs
from suites import found, located, play, running_task
from suites_delivery import known, unheard
from suites_provider import OWN

# Who has the suite, and the agents it needs beside that one. The first of them
# is where most conversations go.
AGENTS = {
    "claude_code": ("codex", "open_code", "kimi_code"),
    "codex": ("claude_code", "pi"),
    "zcode": ("claude_code",),
}
# What Codeg puts ahead of the first message for another agent (codeg-acp's
# moves/handoff.rs, `START` and `FOOTER`), and the most of it, in bytes: 20,000
# tokens (moves/history.rs, `OTHER_AGENT_MAX_TOKENS`).
RECORD = "This conversation continues from an earlier session ("
RECORD_ENDS = "[end of the earlier conversation]"
RECORD_MOST = 80_000
# The mode in which each does everything without asking, and the one in which it
# asks before a command.
FULL = {"claude_code": "bypassPermissions", "codex": "full-access", "zcode": "yolo"}
ASKS = {"claude_code": "default", "codex": "read-only", "zcode": "build"}
# For an agent that doesn't say what it does without asking: the user agreed.
ANY_MODE = {"unlisted_ok": True}


def switch(r):
    cast(r)
    scenes = {
        "claude_code": [
            there_and_back,
            to_opencode,
            looked_up,
            during_a_turn,
            taken_back,
            work_left,
            over_a_restart,
            killed_after,
            killed_before,
            unknown_and_back,
            unknown_and_on,
            slept_through,
            gone_meanwhile,
            limit_beside_a_pick,
            limit_answered_there,
            forked_then_back,
            full_access,
            asks_first,
        ],
        "codex": [
            there_and_back,
            to_pi,
            work_left,
            killed_after,
            does_not_start,
            full_access,
            asks_first,
        ],
        "zcode": [
            there_and_back,
            work_left,
            forked_then_back,
            full_access,
            asks_first,
        ],
    }
    play(r, scenes[r.agent])


def cast(r):
    """Sets the run up with the other agents beside its own. `r.on` has the run
    as each of them: they share all but the source and the agent."""
    for agent in AGENTS[r.agent]:
        (r.root / "bin" / PROGRAM[agent]).symlink_to(r.others[agent])
        if agent == "pi":
            r.pi_home(r.home / ".pi/agent", "sk-pi")
        if agent == "open_code":
            r.opencode_home()
        if agent in OWN:
            for path, text in OWN[agent](r).items():
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
    r.setup()
    r.on = {r.agent: r}
    for agent in AGENTS[r.agent]:
        one = r.on[agent] = copy.copy(r)
        one.agent = one.source = agent
        one.wait_ready(agent, any_state=True)
        if agent == "pi":
            r.keys["pi"] = "sk-pi"
        else:
            one.source = one.add_provider(f"for {agent}", f"sk-{agent}")


class Talk:
    """A conversation. A switch gives it another connection and another agent,
    so every look asks where it is, as a client does that knows only the
    conversation."""

    def __init__(self, r, conv=None, of=None):
        """A new one with the run's agent, or `conv`, in the folder of `of`."""
        self.r = r
        if of:
            self.on, self.folder, self.conv = of.on, of.folder, conv
            return
        folder = r.root / "folders" / uuid.uuid4().hex[:8]
        folder.mkdir(parents=True)
        # Whether a folder is trusted is asked for the repository it is in.
        subprocess.run(["git", "init", "-q", str(folder)], env=r.env(), check=True)
        id = r.must("open_folder_in_workspace", {"path": str(folder)})["id"]
        self.on = {}
        for agent, one in r.on.items():
            self.on[agent] = here = copy.copy(one)
            here.ws, here.folder = folder, id
        self.folder = id
        first = self.on[r.agent]
        self.conv = first.new()
        first.connect(self.conv)

    # --- looking ------------------------------------------------------------

    def where(self):
        """The connection it is open on, if any, and the agent there."""
        ask = {"conversationId": self.conv, "agentType": self.r.agent, "follow": True}
        found = self.r.must("acp_find_connection_for_conversation", ask) or {}
        return found.get("connection_id"), found.get("agent_type")

    def now(self):
        """What it shows where it is open; None while it is nowhere."""
        c, _ = self.where()
        status, seen = self.r.api("conversation_transcript_snapshot", {"connectionId": c}) if c else (404, None)
        if status != 200:
            return None
        return {"turns": [], "items": [], "open_requests": [], **seen, "connection": c}

    def saved(self):
        return self.r.must("conversation_history_transcript", {"conversationId": self.conv}).get("items") or []

    def session(self):
        return self.r.session_of(self.conv)

    def mode(self):
        """How much the agent may do, as the session has it."""
        said = self.r.must("acp_get_session_snapshot", {"connectionId": self.where()[0]}) or {}
        options = {o["id"]: o.get("kind") or {} for o in said.get("config_options") or []}
        return (options.get("mode") or {}).get("current_value")

    def dividers(self):
        """The segments' starts: [(from, to, how)], sources and method."""
        found = [i for i in self.saved() if i["type"] == "segment_boundary"]
        return [(i["from_instance"], i["to_instance"], i["method"]) for i in found]

    def moves(self):
        """The switches the database has: [(method, status)]."""
        path = (self.r.root / "data/codeg.db").as_uri()
        with closing(sqlite3.connect(f"{path}?mode=ro", uri=True, timeout=10)) as db:
            asks = "select method, status from conversation_instance_move where conversation_id = ? order by id"
            return db.execute(asks, (self.conv,)).fetchall()

    # --- checking -----------------------------------------------------------

    def is_with(self, agent, what, next=None):
        """Its row, its source and its connection name `agent`; `next` is picked
        for the next message, or nothing."""
        r, source = self.r, self.on[agent].source
        on = r.runs_on(self.conv)
        said = {
            "row": r.row(self.conv)["agent_type"],
            "there": self.where()[1],
            "source": on["instance"],
            "next": (on.get("next") or {}).get("instance"),
            "unsettled": on.get("unsettled"),
        }
        picked = self.on[next].source if next else None
        wants = {"row": agent, "there": agent, "source": source, "next": picked, "unsettled": None}
        r.check(said == wants, what, said)

    def shows_once(self, text):
        """The user's message is there once, as it was written."""
        r = self.r
        written = [words(i) for i in self.saved() if i["type"] == "user_message"]
        r.check(written.count(text) == 1, "its history shows the message once", written)
        r.check(not any(RECORD in x for x in written), "and nothing Codeg put ahead of one", written)

    def same_in_history(self):
        """Where it is open, it shows the items its history has, in that order."""

        def shown(items):
            # What is made live of the calls beside it.
            derived = ("background_task", "subagent")
            return [known_by(i) for i in items if i["type"] not in derived and not live_only(i)]

        seen = []

        def same():
            seen[:] = [shown((self.now() or {}).get("items") or []), shown(self.saved())]
            return seen[0] and seen[0] == seen[1]

        ok = until(same, 10)
        for item in (self.now() or {}).get("items") or []:
            if live_only(item):
                self.r.say("only live:", item.get("text"), "|", item.get("detail"))
        live, saved = seen
        # From the first that differs.
        at = next((n for n, (one, other) in enumerate(zip_longest(live, saved)) if one != other), 0)
        differ = {"at": at, "live": live[at : at + 3], "saved": saved[at : at + 3]}
        sizes = dict(Counter(part for part, _ in saved))
        self.r.check(ok, f"live and history show the same, in the same order ({sizes})", differ)

    # --- doing --------------------------------------------------------------

    @contextmanager
    def answering(self):
        """Says yes to what is asked where the conversation is, meanwhile."""
        over, answered = threading.Event(), set()

        def loop():
            while not over.wait(0.2):
                try:
                    now = self.now() or {"open_requests": []}
                    for q in now["open_requests"]:
                        if q["request_id"] not in answered:
                            answered.add(q["request_id"])
                            self.r.answer(now["connection"], q)
                except Exception:  # it may be on its way, or Codeg gone
                    pass

        thread = threading.Thread(target=loop, daemon=True)
        thread.start()
        try:
            yield
        finally:
            over.set()
            thread.join(5)

    def open(self):
        """Opens it with the agent its row names."""
        agent = self.r.row(self.conv)["agent_type"]
        self.on[agent].connect(self.conv, self.session())

    def pick(self, agent, start=None, **more):
        """Another agent for the next message: the menu has it, and all that
        happens is that it is noted."""
        r, to = self.r, self.on[agent].source
        menu = r.must("agent_switch_options", {"conversationId": self.conv})
        row = next((x for x in menu.get("agents") or [] if x["agent"] == agent), {})
        r.check(row.get("instance") and row.get("carried"), f"{PROGRAM[agent]} can be picked: {row}", menu)
        before, where = r.runs_on(self.conv)["instance"], self.where()
        body = {"conversationId": self.conv, "to": to, "when": "next_message", "start": start, **more}
        status, now = r.api("source_switch", body, 120)
        noted = status == 200 and now["instance"] == before and (now.get("next") or {}).get("instance") == to
        r.check(noted and self.where() == where, "it is noted, and the conversation is where it was", now)
        return row

    def message(self, text, **more):
        first = self.on[self.r.agent]
        return first.message(self.where()[0], self.conv, text, **more)

    def send(self, text, **more):
        """The status and the answer of a message, sent where it is open."""
        return self.r.api("acp_prompt", self.message(text, **more), 240)

    def send_meanwhile(self, text, **more):
        """Sends it without waiting: the answer may take until the agent has the
        message, or never come."""
        body = self.message(text, **more)

        def post():
            try:
                self.r.api("acp_prompt", body, 240)
            except OSError:  # Codeg is gone
                pass

        threading.Thread(target=post, daemon=True).start()

    def ended(self, text, secs=90):
        """The turn that the message began, once no turn runs any more."""

        def over():
            now = self.now()
            if not now or not all(t.get("stop_reason") for t in now["turns"]):
                return None
            written = [words(i) for i in now["items"] if i["type"] == "user_message"]
            return now["turns"][-1] if now["turns"] and written[-1:] == [text] else None

        return until(over, secs)

    def say(self, text, agent, what, **more):
        """A message that `agent` answers, alone and once."""
        with self.answering():
            status, said = self.send(text, **more)
            end = self.ended(text) if status == 200 else None
        self.r.check(end and end["stop_reason"] == "end_turn", what, end or [status, said])
        self.asked_once(text, agent)

    def asked_once(self, text, agent):
        order = text.partition("\n")[0]
        got = [(x["key"], x["times"]) for x in self.r.llm_log(order.split(" ", 1)[1])]
        key = self.r.keys[self.on[agent].source]
        self.r.check(got == [(key, 1)], f"  {PROGRAM[agent]} was asked, once, and nobody else", got)

    def refused(self, text, code, what, **more):
        """A message that goes nowhere; the answer's `params`."""
        status, said = self.send(text, **more)
        said = said if isinstance(said, dict) else {"message": said}
        self.r.check(status == 409 and said.get("code") == code, what, [status, said])
        asked = self.r.llm_log(text.split(" ", 1)[1])
        self.r.check(not asked, "  and reaches nobody", asked)
        return said.get("params") or {}


def words(item):
    """What the user wrote, as the page shows it: without the record that went
    ahead of it (`withoutHandoff` in relay-messages.ts)."""

    def own(text):
        if not text.lstrip().startswith(RECORD) or RECORD_ENDS not in text:
            return text
        return text.rpartition(RECORD_ENDS)[2].lstrip()

    return "".join(own(block.get("text") or "") for block in item["content"])


def live_only(item):
    """What the CLI or Codeg tells the user beside the conversation: no history
    has it."""
    return item["type"] == "notice" and ":~" in (item.get("item_id") or item["id"])


def known_by(item):
    """The part of the conversation an item is in, and what it is known by
    there."""
    id = item.get("item_id") or item["id"]
    return id.split(":", 1)[0], id


def turns_of(r):
    """The messages of each request the model had, by the request's number."""
    with open(r.root / "logs/llm.jsonl.turns", encoding="utf-8") as log:
        # The last one may be half written.
        return {x["n"]: x["turns"] for x in (json.loads(line) for line in log if line.endswith("\n"))}


def delivered(r, mark, text, *keys):
    """After the first `mark` requests, the message `text` went to the model once
    for each of `keys`, in that order, and no agent was given it twice."""
    asked, turns = r.asked_since(mark), turns_of(r)
    got = [(x["key"], x["times"]) for x in asked if f"{x['kind']} {x['arg']}" == text]
    wrote = lambda n: [line for role, said in turns[n] if role == "user" for line in said.splitlines()]
    twice = [x["n"] for x in asked if wrote(x["n"]).count(text) > 1]
    whole = got == [(key, 1) for key in keys] and not twice
    r.check(whole, "in all, each agent it was sent to was given the message once", {"to": got, "twice in": twice})


def holds(r, word, own, missed=()):
    """What the agent was given with `SAY <word>`: of the messages before it the
    ones of its own session, `own`, and those it `missed`, in a record ahead of
    the user's words; each once, and no others."""
    record, wrote, answered = "", [], []
    for role, text in turns_of(r)[r.llm_log(word)[-1]["n"]]:
        # What an earlier message was sent with belongs to the session.
        ahead, _, text = text.rpartition(RECORD_ENDS)
        lines = text.splitlines()
        if role == "user":
            wrote += [line for line in lines if line.startswith("SAY ")]
            if f"SAY {word}" in lines:
                record = ahead
        if role == "assistant":
            answered += [line for line in lines if line in (*own, *missed)]
    told = [line for line in record.splitlines() if line.startswith(("User: ", "Assistant: "))]
    seen = {"wrote": wrote, "answered": answered, "told": told}
    wants = {
        "wrote": [f"SAY {x}" for x in (*own, word)],
        "answered": list(own),
        "told": [line for x in missed for line in (f"User: SAY {x}", f"Assistant: {x}")],
    }
    has = " and ".join(what for what, x in (("its own session", own), ("a record of what it missed", missed)) if x)
    r.check(seen == wants and record.count(RECORD) == bool(missed), f"  with {has}, each message once", seen)


def crash(r):
    """`kill -9` on Codeg and all it started, and a new start."""
    left = r.cli()
    r.server.kill()
    r.server.wait(10)
    r.signal(alive(left), KILL)
    r.start_server()
    ready(r)


def ready(r):
    for one in r.on.values():
        one.wait_ready(one.source)


# --- there and back ----------------------------------------------------------


def there_and_back(r):
    """To another agent, back, and there again: each goes on in the session it
    had, and is told what it missed, once."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY alpha", first, "a conversation begins")
    home = t.session()
    row = t.pick(second)
    r.check(row.get("carried") == "recent", "with the latest of what there was so far", row)
    t.say("SAY beta", second, "the next message takes it there")
    holds(r, "beta", [], ["alpha"])
    t.is_with(second, "the conversation is with that agent now")
    away = t.session()
    r.check(away and away != home, "in a session of its own", [home, away])

    row = t.pick(first)
    r.check(row.get("carried") == "since_then", "back, with what happened since", row)
    t.say("SAY gamma", first, "and back")
    holds(r, "gamma", ["alpha"], ["beta"])
    r.check(t.session() == home, "in the session it had there", [home, t.session()])

    t.pick(second)
    t.say("SAY delta", second, "and there again")
    holds(r, "delta", ["beta"], ["gamma"])
    r.check(t.session() == away, "in the session it had there, too", [away, t.session()])

    one, two = t.on[first].source, t.on[second].source
    back = "resume_with_handoff"
    wants = [(one, two, "fresh_with_handoff"), (two, one, back), (one, two, back)]
    r.check(t.dividers() == wants, "behind a divider each time", t.dividers())
    moved = [(how, "committed") for _, _, how in wants]
    r.check(t.moves() == moved, "and nothing is left open", t.moves())
    t.same_in_history()
    for where, items in (("it", t.now()["items"]), ("its history", t.saved())):
        written = [words(i) for i in items if i["type"] == "user_message"]
        whole = written == [f"SAY {word}" for word in ("alpha", "beta", "gamma", "delta")]
        r.check(whole, f"{where} shows each message once, in the order they were sent", written)
    for word in ("alpha", "beta", "gamma", "delta"):
        hit = found(r, word, t.conv)
        r.check(hit and hit["matches"] == 2, f"the search finds {word} where it was said, and in no record", hit)
        places = [hit and located(r, t.conv, hit, c, word) for c in (t.where()[0], None)]
        r.check(all(places), "  and where it stands, open and in the history", places)

    r.must("token_usage_sync", {"mode": "full"})
    used = r.must("token_usage_report", {"filter": {"folderIds": [t.folder]}})["by_agent"]
    count = {x["key"]: x["turn_count"] for x in used}
    r.check(count == {first: 2, second: 2}, "each agent's usage is its own", count)


def to_opencode(r):
    to_one_without_modes(r, "open_code")


def to_pi(r):
    to_one_without_modes(r, "pi")


def to_one_without_modes(r, agent):
    """To an agent of which nobody knows what it does without asking: only once
    the user agrees."""
    name = PROGRAM[agent]
    t = Talk(r)
    t.say(f"SAY towards {name}", r.agent, "a conversation begins")
    row = t.pick(agent)
    r.check(row.get("asks_mode"), "the menu says that it has to be agreed to", row)
    # It may ask first whether the folder is trusted.
    with t.answering():
        said = t.refused(f"SAY no word on {name}", "source_not_switched", "without that the message isn't sent")
    r.check(said.get("why") == "mode", "  for that reason", said)
    t.is_with(r.agent, "the conversation is where it was", next=agent)
    t.pick(agent, start=ANY_MODE)
    t.say(f"SAY with {name}", agent, "with it, it goes there")
    holds(r, f"with {name}", [], [f"towards {name}"])
    t.is_with(agent, "the conversation is with that agent now")
    wants = [(t.on[r.agent].source, t.on[agent].source, "fresh_with_handoff")]
    r.check(t.dividers() == wants, "behind a divider", t.dividers())
    t.say(f"SAY on with {name}", agent, "and goes on there")
    t.same_in_history()


def looked_up(r):
    """To an agent that can't be told all of it: it is told how to look up the
    rest, and can."""
    t = Talk(r)
    t.say("SAY first of all", r.agent, "a conversation begins")
    t.say("SAY long ago", r.agent, "goes on")
    # Five that take more than another agent is told (`RECORD_MOST`).
    for n in range(5):
        t.say(f"SAY long {n}\n" + " ".join(["word"] * 12_000), r.agent, f"and gets long ({n + 1} of 5)")
    t.pick("open_code", start=ANY_MODE)
    t.say("LOOK back", "open_code", "the next message takes it to another agent")
    turns, asked = turns_of(r), r.llm_log("back")[0]["n"]
    told = "\n".join(text for _, text in turns[asked])
    note = told[max(told.find("[earlier messages omitted"), 0):][:300]
    left_out = "SAY long ago" not in told and f"session_id {t.conv} " in note
    r.check(left_out, "which is told how to look up what was left out", note)
    record = next((text.partition(RECORD_ENDS)[0] for _, text in turns[asked] if RECORD in text), "")
    size = len(record.encode())
    r.check(RECORD_MOST / 2 < size <= RECORD_MOST, "and isn't told more than it may be", size)
    after = [x["n"] for x in r.llm_log("ran it") if x["n"] > asked]
    found = turns[after[0]][-1][1] if after else ""
    r.check("SAY first of all" in found and "SAY long ago" in found, "looks it up, and has it", found[:2000])
    r.check(RECORD not in found, "as the user wrote it", found[-2000:])


# --- the pick ----------------------------------------------------------------


def during_a_turn(r):
    """Picked while the agent answers: that turn ends as it would have."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    mark = len(r.llm_log())
    r.check(t.send("SLOW 16")[0] == 200, "a long answer begins")
    until(lambda: "w1 " in json.dumps((t.now() or {}).get("items") or []), 60)
    t.pick(second)
    t.refused("SAY too soon", "turn_in_progress", "a message has to wait for the turn")
    end = t.ended("SLOW 16")
    shown = json.dumps((t.now() or {}).get("items") or [])
    r.check(end and end["stop_reason"] == "end_turn" and "w15 " in shown, "which ends as it would have", end)
    keys = {x["key"] for x in r.asked_since(mark)}
    r.check(keys == {r.keys[r.source]}, "with nobody else asked", keys)
    t.is_with(first, "the conversation is still there", next=second)
    t.say("SAY after the turn", second, "the message after it goes to the other")
    t.same_in_history()


def taken_back(r):
    """Picked, and taken back before anything was sent."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY no change", first, "a conversation begins")
    c, _ = t.where()
    t.pick(second)
    status, now = r.switch(t.conv, r.source, "next_message")
    r.check(status == 200 and not now.get("next"), "the pick is taken back", now)
    t.say("SAY as before", first, "the next message stays")
    holds(r, "as before", ["no change"])
    r.check(t.where()[0] == c, "on the connection it had", [c, t.where()])
    r.check(not t.dividers() and not t.moves(), "and nothing says otherwise", t.moves())


def work_left(r):
    """A command that still runs ends with its agent: the user has to say so,
    with the message when it began after the pick, else with the pick."""
    first, second = r.agent, AGENTS[r.agent][0]
    # No other run looks for this one.
    sleep = f"sleep {r.port}"
    running = lambda: [p for p, (_, line) in processes().items() if runs(line, sleep)]
    t = Talk(r)
    # Where no sandbox would let it, so it is asked about.
    text = f"BG touch {shlex.quote(str(r.root / 'left.txt'))} && {sleep}"
    r.check(t.send(text)[0] == 200, "a turn begins")
    r.check(until(lambda: (t.now() or {}).get("open_requests"), 60), "and asks before it runs a command", t.now())
    t.pick(second)
    with t.answering():
        end = t.ended(text)
    r.check(end and until(running, 5), "it leaves the command running", end)
    r.check(running_task(r, t.where()[0], 5), "which shows as running")
    said = t.refused("SAY not over it", "source_busy", "a message doesn't take the conversation away from it")
    r.check(said.get("tasks"), "  and the answer names it", said)
    r.check(running(), "it still runs")
    t.is_with(first, "the conversation is where it was", next=second)
    body = {"conversationId": t.conv, "to": t.on[second].source, "when": "next_message"}
    status, said = r.api("source_switch", body, 120)
    named = status == 409 and said["code"] == "source_busy" and (said.get("params") or {}).get("tasks")
    r.check(named, "picked again, the answer is the same", [status, said])
    t.pick(second, stopBackgroundWork=True)
    r.check(running(), "once it may end, it still runs until the message")
    t.say("SAY never mind", second, "which goes there")
    r.check(until(lambda: not running(), 10), "and the command is gone", running())
    r.check(not r.row(t.conv).get("background_work"), "nothing is waited for", r.row(t.conv))


def does_not_start(r):
    """The agent that is picked doesn't start: the message comes back, and the
    conversation is with the one it had."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY good so far", first, "a conversation begins")
    link = r.root / "bin" / PROGRAM[second]
    program = os.readlink(link)
    broken = r.root / "tmp" / "broken"
    # It still says which version it is.
    says = f'case " $* " in *" --version "*) exec "{program}" "$@";; esac'
    broken.write_text(f'#!/bin/sh\n{says}\necho "not today" >&2\nexit 3\n')
    broken.chmod(0o755)
    os.replace(broken, link)
    try:
        t.pick(second)
        with t.answering():
            t.refused("SAY anybody there", "source_not_switched", "a message to an agent that doesn't start comes back")
        until(lambda: t.where()[0], 30)
        t.is_with(first, "the conversation is with the one it had", next=second)
        r.check(t.where()[0], "and open there", t.where())
        r.check(not t.dividers(), "without a divider", t.dividers())
        left = [status for _, status in t.moves() if status == "pending"]
        r.check(not left, "and nothing is left open", t.moves())
        r.switch(t.conv, r.source, "next_message")
        t.say("SAY then here", first, "which answers instead")
        holds(r, "then here", ["good so far"])
    finally:
        os.symlink(program, broken)
        os.replace(broken, link)
    t.on[second].wait_ready(t.on[second].source)
    t.pick(second)
    t.say("SAY now it does", second, "once it starts, the next message goes there")
    t.same_in_history()


# --- Codeg goes away ---------------------------------------------------------


def over_a_restart(r):
    """A pick waits for the message, also while Codeg is started again."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY before it", first, "a conversation begins")
    t.pick(second)
    r.restart()
    ready(r)
    t.open()
    t.is_with(first, "after a restart it opens with the agent it had, and the pick", next=second)
    t.say("SAY behind it", second, "the next message goes to the other")
    t.same_in_history()


def killed_after(r):
    """`kill -9` once the new agent works on the message: it goes on there."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY soon elsewhere", first, "a conversation begins")
    t.pick(second)
    key, mark = r.keys[t.on[second].source], len(r.llm_log())
    with t.answering():
        t.send_meanwhile("SLOW 61")
        asked = until(lambda: [x for x in r.llm_log("61") if x["key"] == key], 90)
    r.check(asked, "the other one has the message", r.asked_since(mark))
    crash(r)
    r.check(t.moves()[-1:] == [("fresh_with_handoff", "committed")], "after a crash the switch holds", t.moves())
    t.open()
    t.is_with(second, "the conversation is with that agent")
    offered = r.row(t.conv).get("cut_off_at")
    r.check(offered, "and the turn that was cut off is offered", r.row(t.conv))
    t.shows_once("SLOW 61")
    t.say("SAY past the crash", second, "it goes on there")
    delivered(r, mark, "SLOW 61", key)


def killed_before(r):
    """`kill -9` before the new agent was sent anything: the conversation is
    where it was, and the message, sent again, arrives once."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY not yet elsewhere", first, "a conversation begins")
    t.pick(second)
    text, id = "SAY twice underway", str(uuid.uuid4())
    t.send_meanwhile(text, clientMessageId=id)
    # It asks for the folder before it takes a message.
    card = until(lambda: t.where()[1] == second and (t.now() or {}).get("open_requests"), 90)
    r.check(card, "the other one asks whether the folder is trusted", [t.where(), t.now()])
    r.check(not r.llm_log("twice underway"), "and has no message yet")
    state = known(r, {"clientMessageId": id})
    r.check(state == "sending", "meanwhile the message counts as being sent", state)
    crash(r)
    r.check([status for _, status in t.moves()] == ["rolled_back"], "after a crash the switch is undone", t.moves())
    t.open()
    t.is_with(first, "the conversation is with the agent it had, and the pick stands", next=second)
    r.check(not t.dividers(), "without a divider", t.dividers())
    t.say(text, second, "the message, sent again, goes there", clientMessageId=id)
    t.shows_once(text)
    t.same_in_history()


def unknown(r, word):
    """Codeg is killed while nobody knows whether the new agent has the message:
    the conversation, the message, its id, and how many requests came before it.
    Kimi Code says that it has one with the turn's end, and here the model never
    answers it."""
    first, second = r.agent, "kimi_code"
    t = Talk(r)
    t.say(f"SAY {word}", first, "a conversation begins")
    t.pick(second, start=ANY_MODE)
    source = t.on[second].source
    key, id = r.keys[source], str(uuid.uuid4())
    mark = len(r.llm_log())
    with t.answering():
        t.send_meanwhile(f"HOLD {key}", clientMessageId=id)
        held = until(lambda: [x for x in r.asked_since(mark) if x["kind"] == "HOLD"], 90)
        r.check(held, "the message is with the model", r.asked_since(mark))
    crash(r)
    on = r.runs_on(t.conv)
    stays = r.row(t.conv)["agent_type"] == first
    r.check(on.get("unsettled") == source and stays, "after a crash nobody knows who has it", [on, r.row(t.conv)])
    t.open()
    said = t.refused(f"SAY {word} meanwhile", "source_not_switched", "nothing is sent until the user says")
    r.check(said.get("why") == "unsettled", "  for that reason", said)
    return t, f"HOLD {key}", id, mark


def unknown_and_back(r):
    """"It didn't arrive", said on two screens at the same time."""
    t, text, id, mark = unknown(r, "still water")
    answer = {"conversationId": t.conv, "goesOn": False}
    with ThreadPoolExecutor(2) as screens:
        both = list(screens.map(lambda _: r.must("agent_switch_settle", answer, 120), range(2)))
    given = [x["message"] for x in both if x.get("message")]
    r.check(given == [{"id": id, "text": text}], "one of them is given the message back", both)
    t.is_with(r.agent, "the conversation is with the agent it had")
    r.check([status for _, status in t.moves()] == ["rolled_back"], "and the switch is undone", t.moves())
    with t.answering():
        status, said = t.send(text, clientMessageId=id)
        end = t.ended(text) if status == 200 else None
    shown = json.dumps((t.now() or {}).get("items") or [])
    r.check(end and "let through" in shown, "sent again, that one answers it", end or [status, said])
    delivered(r, mark, text, r.keys[t.on["kimi_code"].source], r.keys[r.source])
    t.shows_once(text)
    t.same_in_history()


def unknown_and_on(r):
    """"It arrived": the conversation goes on where the message went."""
    t, text, _, mark = unknown(r, "deep water")
    said = r.must("agent_switch_settle", {"conversationId": t.conv, "goesOn": True}, 120)
    r.check(not said.get("message"), "no message comes back", said)
    r.check(until(lambda: t.where()[0], 60), "the conversation is open", t.where())
    t.is_with("kimi_code", "with the agent the message went to")
    wants = [(r.source, t.on["kimi_code"].source, "fresh_with_handoff")]
    r.check(t.dividers() == wants, "behind a divider", t.dividers())
    t.say("SAY ashore", "kimi_code", "and goes on there")
    delivered(r, mark, text, r.keys[t.on["kimi_code"].source])


# --- other clients -----------------------------------------------------------


def slept_through(r):
    """A phone that slept through the switch knows the old connection."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY good night", first, "a conversation begins")
    old, _ = t.where()
    t.pick(second)
    t.say("SAY in the night", second, "it goes elsewhere")
    message = {**t.message("SAY good morning"), "connectionId": old}
    status, said = r.api("acp_prompt", message, 120)
    r.check(status != 200, "a message on the old connection is refused", [status, said])
    r.check(not r.llm_log("good morning"), "and reaches nobody", r.llm_log("good morning"))
    ask = {"conversationId": t.conv, "agentType": first}
    found = r.must("acp_find_connection_for_conversation", ask)
    r.check(found is None, "looking for the agent it knew finds nothing", found)
    c, agent = t.where()
    r.check(c and c != old and agent == second, "looking for the conversation finds the other one", [c, agent])
    r.must("acp_prompt", {**message, "connectionId": c}, 120)
    end = t.ended("SAY good morning")
    r.check(end and end["stop_reason"] == "end_turn", "where the same message is answered", end)
    t.asked_once("SAY good morning", second)
    holds(r, "good morning", ["in the night"])


def gone_meanwhile(r):
    """The client goes away in the middle of the switch: that is seen through."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY on the train", first, "a conversation begins")
    t.pick(second)
    text = "SAY into the tunnel"
    hang_up = unheard(r, "acp_prompt", t.message(text))
    card = until(lambda: t.where()[1] == second and (t.now() or {}).get("open_requests"), 90)
    r.check(card, "the other one asks whether the folder is trusted", [t.where(), t.now()])
    hang_up()
    with t.answering():
        end = t.ended(text)
    r.check(end and end["stop_reason"] == "end_turn", "the message of a client that is gone is answered", end)
    t.asked_once(text, second)
    # Nobody waits for the message's answer, which comes after this.
    until(lambda: r.row(t.conv)["agent_type"] == second, 10)
    t.is_with(second, "and the conversation is with that agent")


# --- a limit -----------------------------------------------------------------


def limit_beside_a_pick(r):
    """The source is used up while another agent is picked: nothing goes there
    by itself."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY enough left", first, "a conversation begins")
    key, mark = r.keys[r.source], len(r.llm_log())
    r.check(t.send(f"LIMIT {key} 5")[0] == 200, "a turn begins")
    until(lambda: r.llm_log(f"{key} 5"), 30)
    t.pick(second)
    stop = r.stopped(t.conv)
    seen = [stop, (t.now() or {}).get("turns")]
    r.check(stop and stop["instance"] == r.source, "at the limit the card asks what to do", seen)
    # A rule that took the pick would have asked by then.
    moved = until(lambda: {x["key"] for x in r.asked_since(mark)} != {key}, 5)
    r.check(not moved, "and nobody else is asked", r.asked_since(mark))
    t.is_with(first, "the conversation is where it was", next=second)
    t.say("SAY plenty there", second, "the user's next message goes to the other")
    r.check(until(lambda: not r.stop(t.conv), 10), "and nothing asks any more", r.stop(t.conv))


def limit_answered_there(r):
    """The user answers the card with another agent: that one gets the message."""
    second = AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY not much left", r.agent, "a conversation begins")
    text = f"LIMIT {r.keys[r.source]}"
    r.check(t.send(text)[0] == 200, "a turn begins")
    stop = r.stopped(t.conv)
    if not r.check(stop, "at the limit the card asks what to do", (t.now() or {}).get("turns")):
        return
    mark = len(r.llm_log())
    with t.answering():
        said = r.answer_stop(t.conv, stop, {"type": "switch", "to": t.on[second].source})
        end = t.ended(text)
    r.check([x["done"] for x in said] == [True], "another agent is an answer", said)
    shown = json.dumps((t.now() or {}).get("items") or [])
    r.check(end and end["stop_reason"] == "end_turn" and "relayed" in shown, "which answers the message", end)
    got = [x for x in r.asked_since(mark) if x["kind"] == "LIMIT"]
    once = [(x["key"], x["times"]) for x in got] == [(r.keys[t.on[second].source], 1)]
    r.check(once, "  once, and nobody else", got)
    t.is_with(second, "the conversation is with that agent")
    t.shows_once(text)
    r.check(until(lambda: not r.stop(t.conv), 10), "and nothing asks any more", r.stop(t.conv))


# --- a fork ------------------------------------------------------------------


def forked_then_back(r):
    """Forked behind a switch, each of the two has all of it, and both go back
    to the first agent without meeting in the session it had."""
    first, second = r.agent, AGENTS[r.agent][0]
    t = Talk(r)
    t.say("SAY root", first, "a conversation begins")
    t.pick(second)
    t.say("SAY stem", second, "and goes elsewhere")
    body = {"connectionId": t.where()[0], "conversationId": t.conv, "folderId": t.folder}
    forked = r.must("acp_fork", body, 120)
    twin = Talk(r, forked["siblingConversationId"], of=t)
    for one, name in ((t, "the fork"), (twin, "the other one")):
        written = [words(i) for i in one.saved() if i["type"] == "user_message"]
        r.check(written == ["SAY root", "SAY stem"], f"{name} shows everything", written)
        r.check(len(one.dividers()) == 1, "  with its divider", one.dividers())
    t.say("SAY left branch", second, "the fork goes on")
    twin.open()
    twin.say("SAY right branch", second, "and so does the other one")
    for one, word in ((t, "left"), (twin, "right")):
        one.pick(first)
        one.say(f"SAY {word} home", first, f"the {word} one goes back")
        holds(r, f"{word} home", [], ["root", "stem", f"{word} branch"])
        one.same_in_history()
    r.check(t.session() != twin.session(), "each in a session of its own", [t.session(), twin.session()])


# --- what it may do ----------------------------------------------------------


def full_access(r):
    """What does everything without asking still does, with the other agent."""
    t = Talk(r)
    may(r, t, FULL)
    runs_commands(r, t, "DO", FULL)


def asks_first(r):
    """What asks before a command still does, with the other agent."""
    t = Talk(r)
    may(r, t, ASKS)
    runs_commands(r, t, "RUN", ASKS)


def may(r, t, modes):
    """The user sets how much the first agent may do."""
    c, _ = t.where()
    r.must("acp_set_config_option", {"connectionId": c, "configId": "mode", "valueId": modes[r.agent]})


def runs_commands(r, t, order, modes):
    """A command with the first agent, with the second and with the first
    again: whether each is asked about, and is in its mode of `modes`. What asks
    outside of the folder may still write inside of it."""
    first, second = r.agent, AGENTS[r.agent][0]
    for turn, agent in enumerate((first, second, first)):
        if turn:
            t.pick(agent)
            t.say(f"SAY {order.lower()} {turn}", agent, "the conversation goes to the other one")
        r.check(until(lambda: t.mode() == modes[agent], 5), f"{PROGRAM[agent]} is in {modes[agent]}", t.mode())
        # Where no sandbox would let it.
        out = r.root / f"{order.lower()}-{turn}.txt"
        text = f"{order} touch {shlex.quote(str(out))}"
        r.check(t.send(text)[0] == 200, "a turn begins")

        def asked():
            now = t.now() or {}
            return now.get("open_requests") or (out.exists() and "ran")

        request = until(asked, 60)
        if modes is ASKS:
            waits = request not in (None, "ran") and not out.exists()
            r.check(waits, f"{PROGRAM[agent]} asks before it runs a command", request)
        else:
            r.check(request == "ran", f"{PROGRAM[agent]} runs a command without asking", request)
        with t.answering():
            end = t.ended(text)
        r.check(end and end["stop_reason"] == "end_turn" and out.exists(), "and has run it", end)


SUITES = {"switch": switch}

"""What is checked. Each suite takes a harness.Run that hasn't been set up."""

import json
import platform
import shlex
import shutil
import signal
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor

from harness import PROGRAM, alive, brief, processes, until
from host_os import KILL, MACOS, PACE, WINDOWS, runs


def item_id(item):
    return item.get("item_id") or item.get("id")


def ids(transcript):
    return [item_id(i) for i in transcript.get("items", [])]


# --- basics: a conversation from its first message to the end of the app ----


def basics(r):
    r.setup()
    heard = r.webhook()
    conv = r.new()
    c, s = r.connect(conv)
    for o in s.get("config_options") or []:
        kind = o.get("kind") or {}
        r.say("option", o.get("id"), "=", kind.get("current_value"))

    r.turn(c, conv, "SAY hello there", "a turn completes")
    r.announced(heard, 0, "turn_complete", "and is announced as finished")
    in_the_list(r, conv, "pending_review", "and in the list")
    replies = [i for i in r.snap(c)["items"] if i.get("type") != "user_message"]
    r.check("hello there" in json.dumps(replies), "its reply is shown", [brief(i) for i in replies])
    if r.agent == "codex":
        offered = until(lambda: r.snap(c)["session"].get("prompt_suggestion"), 30)
        r.check(offered == "SAY hello again", "the next message is predicted", offered)
        asked = [x["arg"] for x in r.llm_log() if x.get("kind") == "NEXT"]
        r.check(len(asked) == 1, "with one request", asked)

    out = r.root / "outside.txt"
    r.prompt(c, conv, f"RUN touch {shlex.quote(out.as_posix())}")

    def asked():
        now = r.snap(c)
        if now["open_requests"]:
            return now["open_requests"]
        return "ended" if len(now["turns"]) > 1 and now["turns"][-1].get("stop_reason") else None

    request = until(asked, 30)
    if r.agent == "pi":
        r.check(request == "ended", "Pi runs it without asking, as Pi does")
    elif r.check(isinstance(request, list), "the command asks for approval", [brief(i) for i in r.snap(c)["items"][-3:]]):
        r.answer(c, request[0])
    # OpenCode may ask once more, for the folder outside of the workspace.
    end = r.settled(c, 2, answering=r.agent == "open_code")
    r.check(end and end["stop_reason"] == "end_turn", "the tool turn completes", end)
    r.check(out.exists(), "the approved command ran")

    n = r.streaming(c, conv)
    held = r.snap(c)
    t = time.time()
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, n, 15)
    r.check(end and end["stop_reason"] == "cancelled", f"stop ends the turn ({time.time() - t:.1f}s)", end)
    r.check(not r.notices(c, "agent_restarted"), "without restarting the agent")
    since = len(heard)
    r.turn(c, conv, "SAY after stop", "the next message works after a stop")
    now, told = r.snap(c), r.caught_up(c, held)
    same = told and (told["items"], told["turns"]) == (now["items"], now["turns"])
    r.check(same, "a page that missed all this gets there with what changed alone", told and brief(told["items"][-1]))

    n, since = len(r.snap(c)["turns"]) + 1, r.all_heard(heard, since)
    r.prompt(c, conv, "FAIL 400")
    end = r.settled(c, n, 60)
    r.check(end and (end.get("failure") or end["stop_reason"] != "end_turn"), "a refused request is reported", end)
    r.announced(heard, since, "error", "and announced as an error, once")
    in_the_list(r, conv, "failed", "and in the list")
    r.turn(c, conv, "SAY after failure", "the next message works after a failure")

    time.sleep(1.5 * PACE)
    live = r.snap(c)
    saved = r.must("conversation_history_transcript", {"conversationId": conv})
    if r.agent == "codex":
        # Codex writes down nothing of a reply that is cut off: it stays on the
        # screen until the conversation is opened again.
        cut = [i for i in live["items"] if i["type"] == "assistant_text" and i.get("status") == "cancelled"]
        r.check(len(cut) == 1 and "w2 " in cut[0]["text"], "the stopped reply is still shown", cut)
        live["items"] = [i for i in live["items"] if i not in cut]
    same = ids(live) == ids(saved)
    if not r.check(same, f"live and history show the same items ({len(live['items'])})"):
        r.say("only live", [brief(i) for i in live["items"] if item_id(i) not in ids(saved)][:8])
        r.say("only saved", [brief(i) for i in saved["items"] if item_id(i) not in ids(live)][:8])

    c = r.reopen(conv, c)
    n = len(r.snap(c)["turns"])
    r.check(n >= 6, f"reopening shows the old turns ({n})")
    since = len(heard)
    r.turn(c, conv, "SAY resumed", "a reopened conversation goes on")
    got = r.llm_log("resumed")
    r.check(got and got[-1]["messages"] > 6, "the CLI still has the old context", got[-1:])

    since = r.all_heard(heard, since)
    # Before the reply: on Windows the look can take as long as that.
    cli = r.cli()
    r.streaming(c, conv, 1)
    r.signal(cli, KILL)
    t = time.time()

    def told():
        status, now = r.api("conversation_transcript_snapshot", {"connectionId": c})
        if status != 200:
            return "connection gone"
        turns = now.get("turns") or [{}]
        return turns[-1].get("stop_reason")

    r.check(until(told, 20), f"a killed CLI ends the turn ({time.time() - t:.1f}s)")
    r.announced(heard, since, "error", "and is announced as an error, once")
    in_the_list(r, conv, "failed", "and in the list")
    c = r.reopen(conv)
    r.turn(c, conv, "SAY back again", "the conversation goes on after a crash")

    r.streaming(c, conv, 1)
    left = r.children()
    t = time.time()
    r.check(r.quit(20), f"the server stops ({time.time() - t:.1f}s)")
    r.check(until(lambda: not alive(left), 6), f"no process is left behind (of {len(left)})", alive(left))


def in_the_list(r, conv, state, what):
    """What the conversation's row says of its last turn."""

    def says():
        row = r.row(conv)
        return "failed" if row.get("turn_failed") else row["status"]

    r.check(until(lambda: says() == state, 5), what, says())


# --- accounts: several sources of one agent, and moving between them --------

# What Codeg puts ahead of the first message in a session that doesn't have the
# conversation, or not all of it (codeg-acp's moves/handoff.rs, `START` and
# `FOOTER`).
RECORD = "This conversation continues from an earlier session ("
RECORD_ENDS = "[end of the earlier conversation]"


def words(item):
    """What the user wrote, as the page shows it: without the record that went
    ahead of it (`withoutHandoff` in relay-messages.ts)."""

    def own(text):
        if not text.lstrip().startswith(RECORD) or RECORD_ENDS not in text:
            return text
        return text.rpartition(RECORD_ENDS)[2].lstrip()

    return "".join(own(block.get("text") or "") for block in item["content"])


def goes_on_in(r, conv, session, what):
    """A move is settled a moment after the first words of its reply."""
    there = until(lambda: r.session_of(conv) == session, 10)
    r.check(there, what, [session, r.session_of(conv)])


def turns_of(r, what="turns"):
    """The messages of each request the model had, by the request's number; or
    the `results` of the tools in it (Anthropic's format alone)."""
    with open(r.root / "logs/llm.jsonl.turns", encoding="utf-8") as log:
        # The last one may be half written.
        return {x["n"]: x.get(what, []) for x in (json.loads(line) for line in log if line.endswith("\n"))}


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


def reaches(r, c, conv, word, key, what, before=0):
    """A turn that reaches the model with `key` and `before` messages or more."""
    r.turn(c, conv, "SAY " + word, what)
    got = r.llm_log(word)
    r.check(got and got[-1]["key"] == key, f"  with the key {key[:12]}", [x["key"] for x in got])
    n = got[-1]["messages"] if got else 0
    r.check(n >= before, f"  with the old context ({n} messages)")


def elsewhere(r):
    """A source that shares nothing with the first one, with the key sk-two: a
    login in a folder of its own. A Codex login only ever talks to OpenAI, so
    there it is a provider at another address."""
    if r.agent == "codex":
        return r.add_provider("Other", "sk-two", host="localhost")
    folder = r.root / "account"
    folder.mkdir()
    env = {}
    if r.agent == "claude_code":
        env = {
            "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{r.llm}",
            "ANTHROPIC_API_KEY": "sk-two",
            "ANTHROPIC_MODEL": "fake-1",
        }
    else:
        r.pi_home(folder, "sk-two")
    return r.add_login(name="Other", accountMode="separate_folder", homeDir=str(folder), env=env)


def move(r, conv, to, c):
    """The conversation goes to another source, on the connection it has."""
    r.wait_ready(to)
    offered = r.must("source_switch_options", {"conversationId": conv})
    row = next((x for x in offered if x["instance"] == to), {})
    r.check(row.get("carried") and not row.get("blocked"), f"{to} is offered: {row.get('carried')}", offered)
    done = r.answering_in_the_background(c)
    t = time.time()
    status, now = r.switch(conv, to, "now")
    done()
    there = status == 200 and now["instance"] == to and not now.get("next")
    r.check(there, f"the conversation goes to {to} ({time.time() - t:.1f}s)", now)


def only(r, mark, source, what):
    """What reached the model since `mark` carries that source's key and no
    other."""
    keys = {x["key"] for x in r.asked_since(mark)}
    r.check(keys == {r.keys[source]}, what, keys)


def accounts(r):
    r.setup()
    conv = r.new()
    c, _ = r.connect(conv)
    reaches(r, c, conv, "one", "sk-one", "the first source answers")
    if r.agent in ("codex", "pi"):
        begins_to_sign_in(r)
    if r.agent != "pi":
        another_key(r, conv, c)
    if r.agent == "open_code":
        return opencode_settings(r, conv, c)
    if r.agent == "zcode":
        return zcode_settings(r, conv, c)
    if r.agent == "codex":
        c = shared_history(r, conv, c)
        cannot_read(r)
        built_in(r)

    other = elsewhere(r)
    codex = r.agent == "codex"
    where = "at another address" if codex else "on another login"
    session = r.session_of(conv)
    move(r, conv, other, c)
    # What each agent has said by now.
    said = ["one", *([] if r.agent == "pi" else ["elsewhere", "home"]), *(["two", "three"] if codex else [])]
    reaches(r, c, conv, "four", "sk-two", f"it goes on {where}")
    # Codex's sources are in one folder, whatever their address.
    holds(r, "four", *(said, []) if codex else ([], said))
    if codex:
        goes_on_in(r, conv, session, "in the same session")
    else:
        r.check(until(lambda: r.session_of(conv) != session, 5), "in a session of its own", session)
    n = len(r.snap(c)["turns"])
    r.check(n >= 2, f"with its earlier turns shown ({n})")

    time.sleep(1.5)
    stats = r.must("conversation_reply_stats", {"conversationId": conv, "connectionId": c})
    r.check(len(stats) == n and all(x.get("usage") for x in stats), "every reply has its tokens", stats)
    whole = r.must("conversation_history_transcript", {"conversationId": conv}).get("items") or []
    written = [words(item) for item in whole if item["type"] == "user_message"]
    once = written == [f"SAY {word}" for word in (*said, "four")]
    r.check(once, "the whole conversation is read, wherever its parts are, each message once", written)
    r.must("token_usage_sync", {"mode": "full"})
    report = r.must("token_usage_report", {"filter": {}})
    used = next((x for x in report["top_conversations"] if x["conversation_id"] == conv), {})
    r.check(used.get("turn_count", 0) >= n, "and so is its usage", used)

    move(r, conv, r.source, c)
    reaches(r, c, conv, "five", "sk-one", "and back on the first one")
    holds(r, "five", *([*said, "four"], []) if codex else (said, ["four"]))
    goes_on_in(r, conv, session, "in the session it had there")
    if codex:
        usage_limit(r, conv, c, other)


def begins_to_sign_in(r):
    """The sign-in of a login in a folder Codeg makes gets as far as it can
    here: Codex to asking OpenAI, which it can't reach, and Pi to asking which
    provider, in the terminal."""
    added = r.must("source_add_login", {"input": {"kind": r.agent, "accountMode": "separate_folder"}})
    id = added["id"]
    listed = lambda: [x["id"] for x in r.must("sources_list", {"kind": r.agent})[0].get("signing_in", [])]
    r.check(id in listed(), "a sign-in has a line in the list", listed())

    def flow(*phases):
        now = r.must("agent_auth_flow", {"instance": id}) or {}
        return now if now.get("phase") in phases else None

    if r.agent == "pi":
        r.check(until(lambda: flow("waiting"), 30), "a sign-in starts in the terminal", flow("failed"))
        gone = until(lambda: flow("failed", "succeeded", "cancelled"), 5)
        r.check(not gone, "  which stays open for the user", gone)
    else:
        begun = until(lambda: flow("waiting", "failed"), 90) or {}
        started = begun and "could not start" not in (begun.get("error") or "")
        r.check(started, "a sign-in starts the agent in the login's own folder", begun)
    r.must("agent_auth_cancel", {"instance": id, "flow": added["flow"]["id"]})
    folder = r.root / "data/agent-homes" / id
    r.check(until(lambda: not folder.exists() and id not in listed(), 20), "  and given up it leaves nothing", listed())
    # Nor does what ran there write it again.
    time.sleep(3)
    r.check(not folder.exists(), "  for good", [str(x) for x in folder.rglob("*")][:9])


def another_key(r, conv, c):
    """Another provider in the same folder: the same session, whole. Codex ties a
    thread to its provider's id, which Codeg then gives the other one."""
    session = r.session_of(conv)
    second = r.add_provider("second", "sk-two")
    move(r, conv, second, c)
    reaches(r, c, conv, "elsewhere", "sk-two", "it goes on with another provider's key")
    holds(r, "elsewhere", ["one"])
    move(r, conv, r.source, c)
    reaches(r, c, conv, "home", "sk-one", "and back with the first one")
    holds(r, "home", ["one", "elsewhere"])
    goes_on_in(r, conv, session, "in the session it began in")
    r.must("source_remove", {"id": second, "signOut": False})


def cannot_read(r):
    """Another provider can't read what the session holds, which only its answer
    says. The conversation starts over there by itself; from then on nothing is
    tried again, and each of them has the session it had."""
    other = r.add_provider("Picky", "sk-two")
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY early\nSEALED sk-two", "a session another provider can't read")
    first, mark = r.session_of(conv), len(r.llm_log())
    move(r, conv, other, c)
    goes_on_in(r, conv, first, "it is tried there")
    reaches(r, c, conv, "late", "sk-two", "refused, the message is answered all the same")
    holds_told(r, "late", ["early"])
    second = r.session_of(conv)
    r.check(second != first, "in a new session", second)
    # What the page says of it: that it went there with the session it had, and that
    # this couldn't be read there.
    said = lambda items: [[x["from_instance"], x["to_instance"], x["reason"], x["method"]]
                          for x in items if x["type"] == "segment_boundary"]
    wants = [[r.source, other, "manual", "resume_in_group"], [other, other, "history_refused", "fresh_with_handoff"]]
    shown = said(r.items(c, "segment_boundary"))
    r.check(shown == wants, "and the page says so", shown)
    saved = lambda: said(r.must("conversation_history_transcript", {"conversationId": conv}).get("items") or [])
    r.check(until(lambda: saved() == wants, 10), "  also once it is opened again", saved())
    for n, (to, key, session, missed) in enumerate([
        (r.source, "sk-one", first, "late"),
        (other, "sk-two", second, "back0"),
        (r.source, "sk-one", first, "back1"),
    ]):
        move(r, conv, to, c)
        reaches(r, c, conv, f"back{n}", key, f"and once more on {to}")
        goes_on_in(r, conv, session, "  in the session it had there")
        holds_told(r, f"back{n}", [missed])
    tried = [x for x in r.asked_since(mark) if x["key"] == "sk-two" and x["arg"] == "late"]
    r.check(len(tried) == 2, "it was refused once", tried)
    twos = [x for x in r.asked_since(mark) if x["key"] == "sk-two"]
    r.check(len(twos) == 3, "and never tried again", twos)
    r.must("acp_disconnect", {"connectionId": c})
    r.must("source_remove", {"id": other, "signOut": False})


def holds_told(r, word, missed):
    """The message `SAY <word>` came behind a record of exactly the messages
    `missed`."""
    given = turns_of(r)[r.llm_log(word)[-1]["n"]]
    last = next(text for role, text in reversed(given) if role == "user" and f"SAY {word}" in text)
    record, _, _ = last.rpartition(RECORD_ENDS)
    told = [line[len("User: SAY "):] for line in record.splitlines() if line.startswith("User: SAY ")]
    r.check(told == list(missed), f"  told of {missed}", told)


def built_in(r):
    """Codex's own settings run on its built-in provider, with a key as a login has
    its tokens: a thread of theirs goes on at a provider of Codeg's, on that one's key,
    and one of that provider's on them. No key is written anywhere."""
    home = r.home / ".codex"
    settings, login = home / "config.toml", home / "auth.json"
    before = settings.read_text() if settings.exists() else None
    settings.write_text(f'model = "fake-1"\nopenai_base_url = "http://127.0.0.1:{r.llm}/v1"\n')
    login.write_text(json.dumps({"OPENAI_API_KEY": "sk-own"}))
    signed_in = login.read_text()
    try:
        r.must("source_add_found", {"kind": "codex", "which": "own"})
        # The files were written behind Codeg's back.
        r.must("agent_readiness_refresh", {"instance": "codex"})
        r.wait_ready("codex")
        for on, to, keys in (("codex", r.source, ("sk-own", "sk-one")), (r.source, "codex", ("sk-one", "sk-own"))):
            conv = r.new(agentInstance=on)
            c, _ = r.connect(conv)
            word = "own" if on == "codex" else "lent"
            reaches(r, c, conv, word, keys[0], f"a conversation on {on}")
            session = r.session_of(conv)
            move(r, conv, to, c)
            reaches(r, c, conv, f"{word}2", keys[1], f"  goes on on {to}")
            holds(r, f"{word}2", [word])
            goes_on_in(r, conv, session, "  in the same session")
            c = r.reopen(conv, c)
            reaches(r, c, conv, f"{word}3", keys[1], "  also once it is opened again")
            move(r, conv, on, c)
            reaches(r, c, conv, f"{word}4", keys[0], "  and back")
            holds(r, f"{word}4", [word, f"{word}2", f"{word}3"])
            r.must("acp_disconnect", {"connectionId": c})
        r.check(login.read_text() == signed_in, "the login is as it was")
        # That the folder is trusted is the user's own word.
        now = settings.read_text()
        r.check("sk-" not in now and "model_provider" not in now, "and no provider got into the settings", now)
    finally:
        r.must("source_remove", {"id": "codex", "signOut": False})
        login.unlink(missing_ok=True)
        settings.write_text(before) if before is not None else settings.unlink()


def opencode_settings(r, conv, c):
    """OpenCode's own settings name another provider everywhere they can. It
    only gets what runs on it, and can keep Codeg's away."""
    wants = {"model": "mine/fake-1", "small_model": "mine/fake-1", "agents": {"build": {"model": "mine/fake-1"}}}
    r.opencode_home("sk-mine", **wants)
    mark = len(r.llm_log())
    other = r.new()
    d, _ = r.connect(other)
    reaches(r, d, other, "beside", "sk-one", "a new conversation keeps to its source, whatever OpenCode's settings say")
    c = r.reopen(conv, c)
    reaches(r, c, conv, "still", "sk-one", "and so does one that is reopened", 7)
    time.sleep(1.5)
    only(r, mark, r.source, "titles included")

    mine = r.add_built_in("mine", "sk-mine")
    mark = len(r.llm_log())
    move(r, conv, mine, c)
    reaches(r, c, conv, "own", "sk-mine", "it goes on with a provider of OpenCode's own", 9)
    only(r, mark, mine, "and with nothing else")

    r.opencode_home("sk-mine", enabled_providers=["mine"], **wants)
    mark = len(r.llm_log())
    status, said = r.switch(conv, r.source, "now")
    refused = status == 409 and said.get("code") == "source_not_switched"
    r.check(refused, "no switch to a source the settings keep away", [status, said])
    r.check(r.runs_on(conv)["instance"] == mine, "the conversation is where it was", r.runs_on(conv))
    reaches(r, c, conv, "stayed", "sk-mine", "and goes on there", 11)
    r.must("acp_disconnect", {"connectionId": d})
    why = r.refusal(other)
    r.check("source_not_in_effect" in str(why), "one that runs on it isn't opened", why)
    only(r, mark, mine, "and nothing is sent elsewhere")

    r.opencode_home("sk-mine", **wants)
    d = r.reopen(other)
    reaches(r, d, other, "let in", "sk-one", "until the settings let it again", 3)
    move(r, conv, r.source, c)
    reaches(r, c, conv, "again", "sk-one", "and so does the switch", 13)


def zcode_settings(r, conv, c):
    """The provider that the user added in ZCode's app: a conversation on one of
    Codeg's has nothing to do with it, and can go on with it."""
    keys = {x["key"] for x in r.asked_since(0)}
    r.check(keys == {"sk-one", "sk-two"}, "nothing went to the app's own provider, titles included", keys)
    mark = len(r.llm_log())
    move(r, conv, r.agent, c)
    reaches(r, c, conv, "own", "sk-mine", "it goes on with the settings of the app", 7)
    only(r, mark, r.agent, "and with nothing else")
    mark = len(r.llm_log())
    move(r, conv, r.source, c)
    reaches(r, c, conv, "again", "sk-one", "and back on the first source", 9)
    only(r, mark, r.source, "and there alone")


def shared_history(r, conv, c):
    """A Codex login that shares the history of the folder a provider runs in."""
    config = r.home / ".codex/config.toml"
    routed = lambda: config.exists() and "model_provider" in config.read_text()
    r.check(not routed(), "the terminal's own settings are left alone")
    shared = r.add_login(name="Shared", accountMode="share_history")
    c = r.reopen(conv, c)
    reaches(r, c, conv, "two", "sk-one", "an old conversation goes on beside a shared login", 4)
    other = r.new()
    d, _ = r.connect(other)
    reaches(r, d, other, "inside", "sk-one", "a new conversation starts beside a shared login")
    for x in (c, d):
        r.must("acp_disconnect", {"connectionId": x})
    r.must("source_remove", {"id": shared, "signOut": False})
    c = r.reopen(conv)
    reaches(r, c, conv, "three", "sk-one", "the old conversation still goes on without it", 6)
    d = r.reopen(other)
    reaches(r, d, other, "outside", "sk-one", "and the one started in between", 3)
    r.must("acp_disconnect", {"connectionId": d})
    r.check(not routed(), "and they still are")
    return c


def usage_limit(r, conv, c, other):
    r.must("source_update", {"id": other, "patch": {"autoUse": True}})
    r.must("source_policy_set", {"kind": r.agent, "policy": {"when_out": "switch_in_order"}})
    r.prompt(c, conv, "LIMIT sk-one")
    ok = until(lambda: "relayed" in json.dumps(r.items(c, "assistant_text")), 40)
    r.check(ok, "a used-up source hands the turn to the next one", r.snap(c)["turns"][-1:])


# --- trouble: a CLI that hangs, work left running, a killed app -------------


def trouble(r):
    if r.agent == "codex":
        # A model of OpenAI's brings this with it.
        settings = r.home / ".codex/config.toml"
        settings.parent.mkdir(parents=True, exist_ok=True)
        settings.write_text("[features]\nmulti_agent_v2 = true\n")
    r.setup()
    scenes = {
        "claude_code": [
            frozen,
            background_command,
            background_agent,
            agents_agent_asks,
            agent_comes_back,
            command_comes_back,
            deleted,
            refused_resume,
            refused_folder,
            quit_app,
            quit_behind_a_turn,
            killed_app,
        ],
        "codex": [
            frozen,
            frozen_shared_server,
            background_command,
            agent_comes_back,
            agent_stopped,
            command_comes_back,
            deleted,
            limit_resets,
            refused_resume,
            quit_app,
            quit_behind_a_turn,
            killed_app,
        ],
        "pi": [frozen, stopped_while_asked, deleted, refused_resume, quit_app, killed_app],
        "open_code": [
            frozen,
            background_command,
            agent_comes_back,
            agent_stopped,
            command_comes_back,
            agents_command,
            agent_waits,
            deleted,
            limit_resets,
            refused_resume,
            rewound,
            forked,
            only_a_command,
            goal_survives,
            quit_app,
            quit_behind_a_turn,
            killed_app,
            # Leaves no OpenCode but the one it is about.
            downloaded_before,
        ],
        "zcode": [
            frozen,
            background_command,
            agent_comes_back,
            agent_stopped,
            command_comes_back,
            said_meanwhile,
            refused_resume,
            deleted,
            rewound,
            forked,
            goal_stopped,
            quit_app,
            quit_behind_a_turn,
            killed_app,
            # Leaves the hook where it is.
            slow_hook,
        ],
    }
    if WINDOWS:
        # Nothing can be frozen there, and whether Claude ends a command it
        # left running in Git's Bash isn't known.
        scenes = {"codex": [background_command], "open_code": [background_command]}
        scenes = {r.agent: [*scenes.get(r.agent, []), quit_app, killed_app]}
    play(r, scenes[r.agent])


def play(r, scenes):
    for scene in scenes:
        # Each has its own conversations: one that breaks off says nothing
        # about the next.
        try:
            scene(r)
        except Exception as error:
            r.check(False, f"{scene.__name__} aborted: {type(error).__name__}: {error}")
        if not WINDOWS:
            r.signal(r.cli(), signal.SIGCONT)


def freeze_and_stop(r, c, conv, what, secs=45):
    n = r.streaming(c, conv)
    old = r.cli()
    r.signal(old, signal.SIGSTOP)
    t = time.time()
    r.must("acp_cancel", {"connectionId": c})
    # The turn ends once a new process is up: on CI's Macs that alone took 37 s.
    end = r.settled(c, n, secs * 2 if MACOS else secs)
    r.check(end and end["stop_reason"] == "cancelled", f"{what} ({time.time() - t:.1f}s)", end)
    return old


def frozen(r):
    """Stop on a CLI that says nothing gives the conversation a new one."""
    conv = r.new()
    c, _ = r.connect(conv)
    freeze_and_stop(r, c, conv, "stop works on a frozen CLI, in the first turn")
    r.turn(c, conv, "SAY after the first", "and the next message is answered")
    old = freeze_and_stop(r, c, conv, "and in a later one")
    r.turn(c, conv, "SAY after the hang", "and the next message is answered")
    got = r.llm_log("after the hang")
    # A message that was cut off and the next one are one to ZCode's model.
    before = 2 if r.agent == "zcode" else 3
    r.check(got and got[-1]["messages"] > before, "with the old context", got[-1:])
    r.check(until(lambda: not alive(old), 10), "the frozen process is gone", alive(old))
    r.check(len(r.notices(c, "agent_restarted")) == 2, "the transcript says so", r.items(c, "notice"))
    r.must("acp_disconnect", {"connectionId": c})


# An extension of Pi's that asks before each command.
ASKS = """
export default function (pi) {
  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "bash") return
    const yes = await ctx.ui.confirm("Dangerous!", "Allow it?")
    return yes ? undefined : { block: true, reason: "Not allowed" }
  })
}
"""


def stopped_while_asked(r):
    """Stop instead of an answer: Pi ends its turn only once it has one."""
    extension = r.home / ".pi/agent/extensions/asks.js"
    extension.parent.mkdir(parents=True, exist_ok=True)
    extension.write_text(ASKS)
    conv = r.new()
    c, _ = r.connect(conv)
    out = r.root / "asked.txt"
    r.prompt(c, conv, f"RUN touch {shlex.quote(out.as_posix())}")
    asked = until(lambda: r.snap(c)["open_requests"], 30)
    r.check(asked, "an extension asks before a command runs", [brief(i) for i in r.snap(c)["items"][-3:]])
    t = time.time()
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, 1, 15)
    r.check(end and end["stop_reason"] == "cancelled", f"stop ends the turn ({time.time() - t:.1f}s)", end)
    r.check(not r.notices(c, "agent_restarted"), "without restarting the agent")
    r.check(not r.snap(c)["open_requests"], "nothing is asked any more")
    r.check(not out.exists(), "and the command didn't run")
    r.turn(c, conv, "SAY after the question", "the next message is answered")
    extension.unlink()
    r.must("acp_disconnect", {"connectionId": c})


def frozen_shared_server(r):
    """Two conversations on one Codex server."""
    one, two = r.new(), r.new()
    a, _ = r.connect(one)
    b, _ = r.connect(two)
    r.turn(b, two, "SAY neighbour", "the second conversation answers")
    server = [p for p, command in r.children().items() if "app-server" in command]
    n = r.streaming(a, one)
    r.must("acp_cancel", {"connectionId": a})
    end = r.settled(a, n, 15)
    r.check(end and end["stop_reason"] == "cancelled", "stop works beside another conversation", end)
    r.check(server and alive(server) == server, "and leaves the server alone", [server, r.children()])

    old = freeze_and_stop(r, a, one, "stop works on a frozen shared server", 75)
    r.turn(a, one, "SAY thawed", "and the next message is answered")
    r.check(until(lambda: not alive(old), 10), "the frozen server is gone", alive(old))

    def told():
        # Nothing once the connection has ended.
        status, s = r.api("acp_get_session_snapshot", {"connectionId": b})
        return status != 200 or not s or s.get("last_error")

    r.check(until(told, 10), "the other conversation is told")
    b = r.reopen(two, b)
    r.turn(b, two, "SAY neighbour again", "and goes on on the new server")
    for x in (a, b):
        r.must("acp_disconnect", {"connectionId": x})


def running_task(r, c, secs=20):
    def one():
        tasks = r.items(c, "background_task")
        return next((t for t in tasks if t.get("status") == "in_progress"), None)

    return until(one, secs)


def running_command(r, c, secs=20):
    """A command left running, by the number it keeps: Codex's has another one
    for a moment, and can't be stopped until Codex says which process it is."""
    def one():
        task = running_task(r, c, 1)
        return task if task and task.get("can_stop") else None

    return until(one, secs)


def task_ends(r, c, task_id, secs=15):
    def ended():
        for t in r.items(c, "background_task"):
            if t["task_id"] == task_id and t.get("status") != "in_progress":
                return t["status"]
        return None

    return until(ended, secs)


def background_command(r):
    """A command left running shows, survives Stop, and can be stopped."""
    conv = r.new()
    c, _ = r.connect(conv)
    # No other run looks for this one.
    command = f"sleep {r.port}"
    running = lambda: [p for p, (_, line) in processes().items() if runs(line, command)]
    r.turn(c, conv, "BG " + command, "a turn leaves a command running", answering=True)
    task = running_command(r, c)
    r.check(task, "it shows as running", r.items(c, "background_task"))
    r.check(until(running, 5), "and is", [line for _, line in processes().values() if command in line])
    n = r.streaming(c, conv)
    r.must("acp_cancel", {"connectionId": c})
    r.settled(c, n, 15)
    time.sleep(2)
    r.check(running(), "stopping a later turn leaves it running")
    if task:
        stopped = r.must("acp_stop_async_task", {"connectionId": c, "taskId": task["task_id"]})
        r.check(stopped, "it can be stopped")
        status = task_ends(r, c, task["task_id"])
        r.check(status == "cancelled", "and shows as stopped", status)
        r.check(until(lambda: not running(), 5), "and is gone")
    r.must("acp_disconnect", {"connectionId": c})


def background_agent(r):
    """Claude's background agents go on when the turn is stopped."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "AGENT SLOW 90", "a turn starts a background agent", answering=True)
    task = running_task(r, c)
    if not r.check(task, "it shows as running", [brief(i) for i in r.snap(c)["items"][-4:]]):
        return
    n = r.streaming(c, conv)
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, n, 15)
    r.check(end and end["stop_reason"] == "cancelled", "stop ends the turn", end)
    time.sleep(3)
    r.check(running_task(r, c, 1), "and leaves the agent at work", r.items(c, "background_task"))
    r.must("acp_stop_async_task", {"connectionId": c, "taskId": task["task_id"]})
    status = task_ends(r, c, task["task_id"])
    r.check(status == "cancelled", "stopping the agent itself works", status)
    r.must("acp_disconnect", {"connectionId": c})


def agents_agent_asks(r):
    """What an agent asks that a background agent started stays when a turn ends
    meanwhile, and can be answered then."""
    conv = r.new()
    c, _ = r.connect(conv)
    made = r.ws / "by-an-agents-agent.txt"
    order = f"AGENT WAITS 6 RUN touch {made.name}"
    r.turn(c, conv, order, "a turn starts a background agent", answering=True)
    n = r.streaming(c, conv, total=40)
    asked = lambda: [q["request_id"] for q in r.snap(c)["open_requests"]]
    card = until(asked, 15)
    over = r.snap(c)["turns"][n - 1].get("stop_reason")
    if not r.check(card and not over, "the agent it starts asks during the next turn", over):
        return
    end = r.settled(c, n, 40)
    r.check(end and end["stop_reason"] == "end_turn", "that turn ends", end)
    time.sleep(1)
    if r.check(asked() == card, "and leaves the card", asked()):
        r.answer(c, r.snap(c)["open_requests"][0])
    r.check(until(made.exists, 20), "the command runs once it is answered")
    r.must("acp_disconnect", {"connectionId": c})


def agent_comes_back(r):
    """An agent left at work is a task until it is done, and its end starts a
    turn of its own."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "AGENT SLOW 10", "a turn leaves an agent at work", answering=True)
    task = running_task(r, c, 3)
    r.check(task and task.get("can_stop"), "it shows as running", r.items(c, "background_task"))
    card = lambda: (r.items(c, "subagent") or [{}])[-1]
    r.check(card().get("status") == "in_progress", "its card is open", card())
    behind = lambda: [w["kind"] for w in r.row(conv).get("background_work") or []]
    r.check(until(lambda: behind() == ["agent"], 3), "its conversation waits for it", r.row(conv))
    if task:
        status = task_ends(r, c, task["task_id"], 30)
        r.check(status == "completed", "it ends by itself", status)
    least = 0 if r.agent == "zcode" else 4000  # which doesn't tell
    done = lambda: card().get("status") == "completed" and card().get("duration_ms", 0) >= least
    r.check(until(done, 5), "its card says so, and how long it took", card())
    woken = r.settled(c, 2, 30)
    r.check(woken and woken["stop_reason"] == "end_turn", "its end starts a turn", r.snap(c)["turns"])
    said = [i.get("text") for i in r.items(c, "assistant_text")]
    r.check(said[-1:] == ["noted"], "which has its result", said)
    asked = [x for x in r.llm_log("10") if x["kind"] == "SLOW"]
    r.check(len(asked) == 1, "the work was done once", asked)
    # An end that is told after the turn it started was over: ten seconds more.
    r.check(until(lambda: not behind(), 13), "and nothing is waited for", r.row(conv))
    same_in_history(r, c, conv)
    r.must("acp_disconnect", {"connectionId": c})


def same_in_history(r, c, conv):
    time.sleep(1.5)
    live = r.snap(c)
    saved = r.must("conversation_history_transcript", {"conversationId": conv})
    # What live makes of the calls beside it; Claude's history has the call.
    derived = ("background_task", "subagent") if r.agent == "claude_code" else ("background_task",)
    states = lambda transcript: {
        item_id(i): i.get("status") for i in transcript["items"] if i["type"] not in derived
    }
    same = states(live) == states(saved)
    if not r.check(same, "live and history show the same"):
        r.say("live", [brief(i) for i in live["items"]])
        r.say("saved", [brief(i) for i in saved["items"]])


def command_comes_back(r):
    """The end of a command left running starts a turn of the agent's, which
    knows how it went and shows no message nobody wrote."""
    conv = r.new()
    c, _ = r.connect(conv)
    command = "sleep 8; echo 42 passed"
    r.turn(c, conv, "BG " + command, "a turn leaves a command running", answering=True)
    task = running_command(r, c, 5)
    if not r.check(task, "it shows as running", [brief(i) for i in r.snap(c)["items"][-4:]]):
        return
    named = lambda: [w["name"] for w in r.row(conv).get("background_work") or []]
    r.check(until(named, 3), "its conversation knows of it", r.row(conv))
    status = task_ends(r, c, task["task_id"], 30)
    r.check(status == "completed", "it ends by itself", status)
    woken = r.settled(c, 2, 30)
    r.check(woken and woken["stop_reason"] == "end_turn", "its end starts a turn", r.snap(c)["turns"])
    said = [i.get("text") for i in r.items(c, "assistant_text")]
    r.check(said[-1:] == ["noted"], "which has its result", said)
    written = r.items(c, "user_message")
    r.check(len(written) == 1, "and shows no message", [brief(i) for i in written])
    r.check(until(lambda: not named(), 3), "nothing is left on its row", r.row(conv))
    time.sleep(3)
    r.check(len(r.snap(c)["turns"]) == 2, "it is told once", r.snap(c)["turns"])
    same_in_history(r, c, conv)
    r.turn(c, conv, "SAY goes on", "and the conversation goes on")
    r.must("acp_disconnect", {"connectionId": c})


def agents_command(r):
    """A command that an agent left running goes on after the agent, and its
    end wakes first the agent, then the conversation. OpenCode's agent waits for
    it instead, unless the command is one to keep."""
    conv = r.new()
    c, _ = r.connect(conv)
    quiet = r.answering_in_the_background(c)
    kept = r.agent == "open_code"
    r.turn(c, conv, f"AGENT {'KEEP' if kept else 'BG'} sleep 12; echo 42 passed", "a turn leaves an agent at work")
    woken = r.settled(c, 2, 30)
    r.check(woken and woken["stop_reason"] == "end_turn", "the agent's end starts a turn", r.snap(c)["turns"])
    task = running_task(r, c, 1)
    quiet()
    if not r.check(task and task["kind"] == "shell", "its command runs on", r.items(c, "background_task")):
        return
    r.check(until(lambda: r.row(conv).get("background_work"), 3), "the conversation knows of it", r.row(conv))
    status = task_ends(r, c, task["task_id"], 30)
    r.check(status == "completed", "it ends by itself", status)
    woken = r.settled(c, 3, 30)
    r.check(woken and woken["stop_reason"] == "end_turn", "and what the agent says then, another", r.snap(c)["turns"])
    r.check(until(lambda: not r.row(conv).get("background_work"), 3), "and nothing is waited for", r.row(conv))
    same_in_history(r, c, conv)
    r.must("acp_disconnect", {"connectionId": c})


def agent_waits(r):
    """An agent of OpenCode's (from 2.7.0) is at work until the command it left
    running has ended, and what it says then is all it reports."""
    conv = r.new()
    c, _ = r.connect(conv)
    quiet = r.answering_in_the_background(c)
    r.turn(c, conv, "AGENT BG sleep 8; echo 42 passed", "a turn leaves an agent at work")
    at_work = lambda: {t["kind"]: t["task_id"] for t in r.items(c, "background_task") if t["status"] == "in_progress"}
    both = until(lambda: len(at_work()) == 2 and at_work(), 10)
    quiet()
    if not r.check(both, "it leaves a command running", r.items(c, "background_task")):
        return
    # Time enough for what it says before it waits.
    time.sleep(3)
    r.check(at_work() == both and len(r.snap(c)["turns"]) == 1, "and waits for it", r.items(c, "background_task"))
    status = task_ends(r, c, both["shell"], 30)
    r.check(status == "completed", "the command ends by itself", status)
    woken = r.settled(c, 2, 30)
    r.check(woken and woken["stop_reason"] == "end_turn", "then the agent, whose end starts a turn", r.snap(c)["turns"])
    status = task_ends(r, c, both["agent"], 3)
    r.check(status == "completed", "both show as done", r.items(c, "background_task"))
    r.check(until(lambda: not r.row(conv).get("background_work"), 3), "and nothing is waited for", r.row(conv))
    time.sleep(3)
    r.check(len(r.snap(c)["turns"]) == 2, "it reports once", r.snap(c)["turns"])
    same_in_history(r, c, conv)
    r.must("acp_disconnect", {"connectionId": c})


def agent_stopped(r):
    """One left at work can be stopped. That starts nothing, but OpenCode and
    ZCode tell their agent, which says something to it once."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "AGENT SLOW 90", "a turn leaves an agent at work", answering=True)
    task = running_task(r, c, 3)
    if not r.check(task, "it shows as running", [brief(i) for i in r.snap(c)["items"][-4:]]):
        return
    stopped = r.must("acp_stop_async_task", {"connectionId": c, "taskId": task["task_id"]})
    r.check(stopped, "it can be stopped")
    status = task_ends(r, c, task["task_id"])
    r.check(status == "cancelled", "and shows as stopped", status)
    time.sleep(3)
    turns, told = r.snap(c)["turns"], 2 if r.agent in ("open_code", "zcode") else 1
    over = len(turns) == told and all(t.get("stop_reason") for t in turns)
    r.check(over, "which starts no work", turns)
    r.turn(c, conv, "SAY goes on", "and the conversation goes on")
    r.must("acp_disconnect", {"connectionId": c})


def deleted(r):
    """Deleting a conversation ends its work, also with another one open (which
    Codex runs in the same process)."""
    other = r.new()
    d, _ = r.connect(other)
    conv = r.new()
    c, _ = r.connect(conv)
    beats = r.ws / "beats.txt"
    count = lambda: len(beats.read_text().splitlines()) if beats.exists() else 0
    quiet = r.answering_in_the_background(c)
    r.prompt(c, conv, f"RUN for i in $(seq 60); do echo $i >> {beats}; sleep 0.5; done")
    going = until(lambda: count() > 2, 30)
    quiet()
    if not r.check(going, "a command runs", r.snap(c)["items"][-1:]):
        return
    mark = len(r.llm_log())
    r.must("delete_conversation", {"conversationId": conv})
    time.sleep(5)
    before = count()
    time.sleep(3)
    r.check(count() == before, "it ends with the conversation", [before, count()])
    r.check(not r.asked_since(mark), "and the model isn't asked again", r.asked_since(mark))
    r.turn(d, other, "SAY still here", "the other conversation goes on")
    r.must("acp_disconnect", {"connectionId": d})


def limit_resets(r):
    """The only source is used up for a moment: the turn waits, then goes on."""
    r.must("source_policy_set", {"kind": r.agent, "policy": {"when_out": "wait_for_reset"}})
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before the limit", "a conversation before the limit")
    n = len(r.snap(c)["turns"]) + 1
    r.prompt(c, conv, "RESETS 20")
    stop = r.stopped(conv, "waiting")
    seen = [r.stop(conv), r.snap(c)["turns"][-1:]]
    r.check(stop and stop.get("until"), "a turn at a usage limit waits for the reset", seen)
    # The reset, half a minute on top, and the clock is looked at every 30 s.
    end = r.settled(c, n, 150)
    said = json.dumps(r.items(c, "assistant_text"))
    r.check(end and end["stop_reason"] == "end_turn" and "carried on" in said, "and goes on by itself after it", end)
    r.check(until(lambda: not r.stop(conv), 10), "without a trace of waiting", r.stop(conv))
    n = len(r.snap(c)["turns"]) + 1
    r.prompt(c, conv, "RESETS 600")
    r.check(r.stopped(conv, "waiting"), "the next one waits as well", [r.stop(conv), r.snap(c)["turns"][-1:]])
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, n, 15)
    over = until(lambda: not r.stop(conv), 10)
    r.check(end and end["stop_reason"] == "cancelled" and over, "stop ends the wait", [end, r.stop(conv)])
    r.must("acp_disconnect", {"connectionId": c})


def refused_resume(r):
    """A session the CLI doesn't have: the caller learns why."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY saved", "a conversation is saved")
    session = r.session_of(conv)
    r.must("acp_disconnect", {"connectionId": c})
    time.sleep(1)
    moved = 0
    # Two of them have all their sessions in one database.
    name = {"open_code": "opencode.db*", "zcode": "db.sqlite*"}.get(r.agent, f"*{session}*")
    for f in list(r.home.rglob(name)):
        if f.exists():
            shutil.move(str(f), str(r.root / "tmp" / f"{moved}-{f.name}"))
            moved += 1
    r.say("took away", moved, "files of", session)
    body = {"agentType": r.agent, "workingDir": str(r.ws), "conversationId": conv, "sessionId": session}
    status, answer = r.api("acp_connect", body, 90)
    if status == 200:
        # It may be told on the connection instead.
        s = until(lambda: r.must("acp_get_session_snapshot", {"connectionId": answer}).get("last_error"), 20)
        r.check(s, "a session that is gone is refused, and says why", s)
    else:
        text = json.dumps(answer)
        r.say("refused", status, text[:300])
        r.check("not found" not in text.lower() or session in text, "a session that is gone is refused, and says why", text)


def repository(r, name):
    """A Git repository with one commit."""
    repo = r.root / name
    repo.mkdir()
    git = ["git", "-C", str(repo), "-c", "user.name=e2e", "-c", "user.email=e2e@localhost"]
    for args in (["init", "-q"], ["commit", "-q", "--allow-empty", "-m", "start"]):
        subprocess.run([*git, *args], env=r.env(), check=True)
    return repo


def refused_folder(r):
    """"No, exit" to Claude Code's question about a folder: no session opens in
    it, nothing it brings along runs, and the reason is told. It is asked again."""
    before = r.ws, r.folder
    r.ws = repository(r, "strange")
    r.folder = r.must("open_folder_in_workspace", {"path": str(r.ws)})["id"]
    ran = r.root / "strange-hook"
    hook = {"type": "command", "command": f"touch {shlex.quote(str(ran))}"}
    settings = r.ws / ".claude/settings.json"
    settings.parent.mkdir()
    settings.write_text(json.dumps({"hooks": {"SessionStart": [{"hooks": [hook]}]}}))
    r.webhook()
    try:
        conv = r.new()
        c = r.must("acp_connect", r.opening(conv), 120)
        card = until(lambda: r.snap(c)["open_requests"], 60)
        no = [o for o in (card or [{}])[0].get("options") or [] if o["label"] == "No, exit"]
        if not r.check(no, "it asks whether the folder is trusted", card):
            return
        answer = {"type": "option", "option_id": no[0]["option_id"]}
        body = {"connectionId": c, "requestId": card[0]["request_id"], "answer": answer}
        r.must("conversation_request_respond", body)
        gone = until(lambda: r.must("acp_get_session_snapshot", {"connectionId": c}) is None, 30)
        r.check(gone, "\"No, exit\" ends the start")
        why = until(lambda: [x for x in r.announcements if x["event"] == "error" and x["connection_id"] == c], 10)
        r.check(why and "is not trusted" in json.dumps(why), "and the reason is told", why)
        r.check(not r.session_of(conv), "no session was opened", r.session_of(conv))
        r.check(not ran.exists(), "and the folder's hook didn't run")
        c, _ = r.connect(conv)
        r.turn(c, conv, "SAY trusted now", "asked again and trusted, the conversation begins")
        r.check(ran.exists(), "with the folder's hook")
        r.must("acp_disconnect", {"connectionId": c})
    finally:
        r.ws, r.folder = before


def rewound(r):
    """A message that is edited goes out in place of what came since, and the
    files are put back when that is asked for."""
    before = r.ws, r.folder
    # The only place where OpenCode keeps what files were like.
    r.ws = repository(r, "rewound")
    r.folder = r.must("open_folder_in_workspace", {"path": str(r.ws)})["id"]
    try:
        conv = r.new()
        c, _ = r.connect(conv)
        note, kept = r.ws / "note.txt", r.ws / "kept.txt"
        # What a command did to a file, ZCode doesn't know. Its own tool writes
        # over none that changed since it did.
        writes = "WRITE {1} {0}" if r.agent == "zcode" else "RUN echo {0} > {1}"

        def edited(word, files):
            last = r.items(c, "user_message")[-1]
            text = "".join(b.get("text") or "" for b in last["content"])
            n = len(r.snap(c)["turns"])
            # Without tools it is a title.
            size = [x["messages"] for x in r.asked_since(0) if x["tools"]][-1]
            r.prompt(c, conv, "SAY " + word, rewind={"itemId": item_id(last), "text": text, "restoreFiles": files})
            until(lambda: word in json.dumps(r.items(c, "assistant_text")), 30)
            end = r.settled(c, n)
            r.check(end and end["stop_reason"] == "end_turn", "a message is sent in place of the last one", end)
            shown = json.dumps(r.items(c, "user_message"))
            r.check(text not in shown and word in shown, "which is gone", shown)
            got = r.llm_log(word)
            r.check(got and got[-1]["messages"] < size, "for the model, too", [size, got[-1:]])

        for word in ("one", "two"):
            r.turn(c, conv, writes.format(word, note), f"the agent writes {word}", answering=True)
        r.check(r.must("acp_get_session_snapshot", {"connectionId": c}).get("rewind_files"), "files can be put back")
        edited("put back", True)
        r.check(note.read_text() == "one\n", "the file is as it was before it", note.read_text())
        r.turn(c, conv, writes.format("three", kept), "the agent writes three", answering=True)
        edited("left alone", False)
        r.check(kept.read_text() == "three\n", "the file stays unless that is asked for", kept.read_text())
        same_in_history(r, c, conv)
        r.must("acp_disconnect", {"connectionId": c})
    finally:
        r.ws, r.folder = before


def forked(r):
    """A fork from an earlier turn has what there was up to it, and the
    conversation it comes from keeps the rest."""
    conv = r.new()
    c, _ = r.connect(conv)
    for word in ("root", "trunk"):
        r.turn(c, conv, "SAY " + word, "a conversation to fork")
    first = r.snap(c)["turns"][0]["turn_id"]
    where = {"connectionId": c, "conversationId": conv, "folderId": r.folder, "forkFromTurnId": first}
    fork = r.must("acp_fork", where, 120)
    r.check(fork["forkedSessionId"] != fork["originalSessionId"], "the fork is a session of its own", fork)
    r.turn(c, conv, "SAY branch", "it goes on")
    kept = fork["siblingConversationId"]
    d = r.reopen(kept)
    r.turn(d, kept, "SAY trunk again", "and so does the one it comes from")
    said = lambda one: [
        i["text"]
        for i in r.must("conversation_history_transcript", {"conversationId": one})["items"]
        if i["type"] == "assistant_text"
    ]
    r.check(said(conv) == ["root", "branch"], "the fork has the turn it was taken from and its own", said(conv))
    r.check(said(kept) == ["root", "trunk", "trunk again"], "the other one all but those", said(kept))
    lengths = [r.llm_log(word)[-1]["messages"] for word in ("branch", "trunk again")]
    r.check(lengths[0] < lengths[1], "and so it is for the model", lengths)
    same_in_history(r, c, conv)
    for x in (c, d):
        r.must("acp_disconnect", {"connectionId": x})


def only_a_command(r):
    """A conversation whose one message never got to the model opens again,
    though OpenCode has nothing of it."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.prompt(c, conv, "/goal pause")
    end = r.settled(c, 1, 30)
    r.check(end and end["stop_reason"] == "end_turn", "a command is answered without the model", end)
    c = r.reopen(conv, c)
    r.turn(c, conv, "SAY after the command", "its conversation is opened again and goes on")
    r.must("acp_disconnect", {"connectionId": c})


def goal_survives(r):
    """Every conversation has an OpenCode of its own, and one that starts
    pauses the goals of the others in its folder. The goal's card says so, and
    goes on from there."""
    conv, other = r.new(), r.new()
    c, _ = r.connect(conv)
    steps = lambda: [
        json.loads(i["output"])["goal"]["status"] for i in r.items(c, "tool_call") if i["name"] == "update_goal"
    ]
    r.prompt(c, conv, "/goal SLOW 30")
    going = until(lambda: "w1 " in json.dumps(r.items(c, "assistant_text")), 30)
    if not r.check(going, "a goal is worked on", [brief(i) for i in r.snap(c)["items"]]):
        return
    d, _ = r.connect(other)
    r.turn(d, other, "SAY beside it", "another conversation opens in the same folder")
    end = r.settled(c, 1, 40)
    r.check(end and end["stop_reason"] == "end_turn", "what the goal was at ends", end)
    r.check(until(lambda: steps() == ["paused"], 10), "its card says that it is paused", steps())
    r.must("acp_goal_control", {"connectionId": c, "action": "resume"})
    end = r.settled(c, 2, 60)
    r.check(end and end["stop_reason"] == "end_turn", "resumed, it goes on", end)
    r.check(until(lambda: steps() == ["complete"], 10), "until it is reached", steps())
    same_in_history(r, c, conv)
    for x in (c, d):
        r.must("acp_disconnect", {"connectionId": x})


def goal_stopped(r):
    """A stop pauses ZCode's goal, which goes on when it is resumed. Its card
    says both."""
    conv = r.new()
    c, _ = r.connect(conv)
    steps = lambda: [
        json.loads(i["output"])["goal"]["status"] for i in r.items(c, "tool_call") if i["name"] == "update_goal"
    ]
    r.prompt(c, conv, "/goal SLOW 30")
    going = until(lambda: "w1 " in json.dumps(r.items(c, "assistant_text")), 30)
    if not r.check(going, "a goal is worked on", [brief(i) for i in r.snap(c)["items"]]):
        return
    # The first one only sets it.
    n = len(r.snap(c)["turns"])
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, n, 15)
    r.check(end and end["stop_reason"] == "cancelled", "stop ends the turn", end)
    r.check(until(lambda: steps()[-1:] == ["paused"], 10), "its card says that it is paused", steps())
    time.sleep(3)
    r.check(len(r.snap(c)["turns"]) == n, "and it stays so", r.snap(c)["turns"])
    r.must("acp_goal_control", {"connectionId": c, "action": "resume"})
    end = r.settled(c, n + 1, 60)
    r.check(end and end["stop_reason"] == "end_turn", "resumed, it goes on", end)
    r.check(until(lambda: steps()[-1:] == ["complete"], 10), "until it is reached", steps())
    same_in_history(r, c, conv)
    r.must("acp_disconnect", {"connectionId": c})


def said_meanwhile(r):
    """A message sent during a turn is answered in it."""
    conv = r.new()
    c, _ = r.connect(conv)
    n = r.streaming(c, conv, total=8)
    status, said = r.api("submit_session_feedback", {"connectionId": c, "text": "SAY by the way"})
    r.check(status == 200 and said.get("kind") == "submitted", "a message goes into the running turn", said)
    end = r.settled(c, n)
    r.check(end and end["stop_reason"] == "end_turn", "which goes on to its end", end)
    answers = lambda: "by the way" in json.dumps(r.items(c, "assistant_text"))
    r.check(until(answers, 20) and len(r.snap(c)["turns"]) == n, "with the answer", r.snap(c)["turns"])
    asked = r.llm_log("by the way")
    r.check(len(asked) == 1, "once", asked)
    same_in_history(r, c, conv)
    r.must("acp_disconnect", {"connectionId": c})


def offers_to_continue(r, conv, how):
    """After a start: the turn that was cut off can be continued, once."""
    r.check(until(lambda: r.row(conv).get("cut_off_at"), 10), f"{how}: the row offers to continue", r.row(conv))
    r.wait_ready(r.source)
    c = r.reopen(conv)
    n = len(r.snap(c)["turns"])
    first = r.prompt(c, conv, "SAY continued", continuesCutOff=True)
    again = r.prompt(c, conv, "SAY continued twice", continuesCutOff=True)
    r.check("already" in json.dumps(again).lower(), f"{how}: a second Continue is told so", [first, again])
    end = until(lambda: "continued" in json.dumps(r.items(c, "assistant_text")), 60)
    r.check(end, f"{how}: the turn goes on", r.snap(c)["turns"][n - 1:])
    r.settled(c, len(r.snap(c)["turns"]), 30)
    r.check(not r.llm_log("continued twice"), f"{how}: and only once")
    r.check(not r.row(conv).get("cut_off_at"), f"{how}: the offer is gone", r.row(conv))
    return c


def quit_app(r):
    """Codeg quits in the middle of a turn, and starts again."""
    conv, stopped = r.new(), r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before quitting", "a conversation starts")
    d, _ = r.connect(stopped)
    n = r.streaming(d, stopped)
    r.must("acp_cancel", {"connectionId": d})
    r.settled(d, n, 15)
    r.streaming(c, conv)
    r.restart()
    c = offers_to_continue(r, conv, "after quitting")
    r.check(not r.row(stopped).get("cut_off_at"), "a turn the user stopped offers nothing", r.row(stopped))
    r.must("acp_disconnect", {"connectionId": c})


def quit_behind_a_turn(r):
    """Codeg quits with nothing but a command left running, and starts again."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "BG sleep 3129", "a turn leaves a command running", answering=True)
    r.check(running_task(r, c, 5), "it shows as running", r.items(c, "background_task"))
    r.restart()
    lost = json.dumps(r.row(conv).get("background_work"))
    r.check("sleep 3129" in lost or "e2e" in lost, "the row names what ended with Codeg", lost)
    c = offers_to_continue(r, conv, "with a command left")
    gone = until(lambda: not r.row(conv).get("background_work"), 5)
    r.check(gone, "which is over then", r.row(conv))
    r.must("acp_disconnect", {"connectionId": c})


def killed_app(r):
    """kill -9 on Codeg in the middle of a turn."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before the kill", "a conversation starts")
    # Before the reply, which could be over when the look is.
    left = r.cli()
    r.streaming(c, conv, total=16 * PACE)
    r.check(r.row(conv)["status"] == "in_progress", "its row says running", r.row(conv))
    r.server.kill()
    r.server.wait(10)
    t = time.time()
    # The others go at once, Claude once it has finished the turn.
    gone = until(lambda: not alive(left), 40)
    detail = [processes().get(p) for p in alive(left)]
    r.check(gone, f"the CLI goes away by itself after a crash ({time.time() - t:.1f}s)", detail)
    r.signal(alive(left), KILL)
    r.start_server()
    r.check(until(lambda: r.row(conv)["status"] != "in_progress", 10), "the row is repaired at the next start", r.row(conv))
    c = offers_to_continue(r, conv, "after a crash")
    n = len(r.snap(c)["turns"])
    r.check(n >= 2, f"the conversation still has its turns ({n})")
    r.turn(c, conv, "SAY after the kill", "and goes on")
    r.must("acp_disconnect", {"connectionId": c})


def slow_hook(r):
    """What the user has ZCode run as a conversation begins takes a while: the
    first message has no turn until that is done."""
    told = r.root / "hook"
    hook = {"type": "command", "command": f"sleep 4; touch {shlex.quote(str(told))}"}
    settings = r.home / ".zcode/cli/config.json"
    now = json.loads(settings.read_text()) if settings.exists() else {}
    now["hooks"] = {"enabled": True, "events": {"SessionStart": [{"hooks": [hook]}]}}
    settings.parent.mkdir(parents=True, exist_ok=True)
    settings.write_text(json.dumps(now))
    r.restart()
    r.wait_ready(r.source)
    conv = r.new()
    c, _ = r.connect(conv)
    r.check(not told.exists(), "the hook hasn't run yet")
    r.turn(c, conv, "SAY waited", "the first message waits for a hook that takes its time")
    r.check(told.exists(), "which has run")
    r.must("acp_disconnect", {"connectionId": c})


def downloaded_before(r):
    """The first start after an update: the only OpenCode there is is the one
    Codeg downloaded while it ran it over ACP."""
    rows = lambda: [x for x in r.must("agent_readiness_list") if x["instance"].split("@")[0] == r.agent]
    version = next(x["version"] for x in rows() if x["instance"] == r.source)
    if not r.check(r.quit(30), "the server stops"):
        return
    machine = {"arm64": "aarch64"}.get(platform.machine(), platform.machine())
    old = r.root / "data/acp-binaries/opencode" / version / f"{sys.platform}-{machine}"
    old.mkdir(parents=True)
    program = r.root / "bin" / PROGRAM[r.agent]
    shutil.copy(program, old / program.name)
    program.unlink()
    r.start_server()
    told = set()

    def ready():
        now = {x["instance"]: x["launch"] for x in rows()}
        told.update(x.get("reason") or x["type"] for x in now.values())
        return now.get(r.source, {}).get("type") == "ready"

    # It is copied, and a busy Mac takes its time over the first start of a copy.
    r.check(until(ready, 180) and "not_installed" not in told, "nothing says that it has to be installed", told)
    used = next(x.get("source") for x in rows() if x["instance"] == r.source)
    r.check(used and used["origin"] == "codeg", "it is Codeg's own copy now", used)
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY as before", "and a conversation runs on it")
    r.must("acp_disconnect", {"connectionId": c})


# --- sources: which one a conversation runs on, and when that stops working -


def sources(r):
    common = [
        picked,
        terminal_settings,
        next_message,
        new_key,
        waits_over_a_restart,
        used_up,
        picked_instead,
        two_answers,
        answered_together,
        all_removed,
    ]
    scenes = {
        "claude_code": [suggestions_off, safety_checks, *common[:-1], out_of_credit, all_removed],
        # Claude Code tries a refused key again for minutes by itself.
        "codex": [suggestions_off, safety_checks, refused_key, own_settings, *common],
        "pi": [pi_provider, pi_built_in, pi_fork, one_shot],
        # What the own settings of these two name is a part of `accounts`.
        "open_code": [refused_key, one_shot, *[x for x in common if x is not terminal_settings]],
        # It never says when a limit resets.
        "zcode": [
            refused_key,
            one_shot,
            *[x for x in common if x not in (terminal_settings, waits_over_a_restart)],
        ],
    }
    r.setup()
    r.second = r.add_provider("second", "sk-two")
    if r.agent != "pi":
        r.third = r.add_provider("third", "sk-three")
        # The first two may be used without asking; what else there is comes
        # after them.
        for one in (r.source, r.second):
            r.must("source_update", {"id": one, "patch": {"autoUse": True}})
        r.must("sources_reorder", {"kind": r.agent, "ids": [r.source, r.second, r.third]})
    play(r, scenes[r.agent])


def safety_checks(r):
    """A removal the agent asks about even in the mode that lets everything
    through is the user's to answer, until the switch in its settings has Codeg
    allow it."""
    mode = {"claude_code": "bypassPermissions", "codex": "full-access"}[r.agent]
    agent = next(a for a in r.must("acp_list_agents", {}) if a["agent_type"] == r.agent)

    def store(env):
        r.must("acp_update_agent_env", {"agentType": r.agent, "enabled": agent["enabled"], "env": env})

    try:
        for skipped in (False, True):
            store({**agent["env"], **({"CODEG_SKIP_SAFETY_CHECKS": "true"} if skipped else {})})
            there = r.root / ("removed-unasked" if skipped else "removed-asked")
            there.mkdir()
            (there / "file").touch()
            conv = r.new()
            c, _ = r.connect(conv)
            r.must("acp_set_config_option", {"connectionId": c, "configId": "mode", "valueId": mode})
            # Claude Code asks for the folder it changes to, Codex for the -f.
            r.prompt(c, conv, f"DO cd {shlex.quote(there.as_posix())} && rm -f *")

            def asked():
                now = r.snap(c)
                return now["open_requests"] or (now["turns"] and now["turns"][-1].get("stop_reason"))

            request = until(asked, 30)
            if skipped:
                r.check(request == "end_turn", "with the switch on, nobody is asked", request)
            elif r.check(isinstance(request, list), "a removal asks even with everything let through", request):
                r.check((there / "file").exists(), "and waits for the answer")
                r.answer(c, request[0])
            end = r.settled(c, 1)
            r.check(end and end["stop_reason"] == "end_turn", "the turn completes", end)
            r.check(not any(there.iterdir()), "the files are gone")
            r.must("acp_disconnect", {"connectionId": c})
    finally:
        store(agent["env"])


def suggestions_off(r):
    """The switch in the agent's settings holds on a source, too: no request for
    the user's next message."""
    name = {"claude_code": "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "codex": "CODEX_ACP_PROMPT_SUGGESTIONS"}[r.agent]
    agent = next(a for a in r.must("acp_list_agents", {}) if a["agent_type"] == r.agent)

    def store(env):
        r.must("acp_update_agent_env", {"agentType": r.agent, "enabled": agent["enabled"], "env": env})

    try:
        for on, first, second in ((True, "SAY one", "SAY two"), (False, "SAY three", "SAY four")):
            store({**agent["env"], **({} if on else {name: "false"})})
            conv = r.new()
            c, _ = r.connect(conv)
            # Claude Code predicts nothing after the first reply.
            r.turn(c, conv, first, "a conversation with suggestions " + ("on" if on else "off"))
            r.turn(c, conv, second, "goes on")

            def asked():
                """Whether this conversation was asked about: a request about the
                one before may come after that one is closed."""
                asks = [x["n"] for x in r.llm_log() if x.get("kind") == "NEXT"]
                turns = turns_of(r) if asks else {}
                return any(first in text for n in asks for _, text in turns[n])

            got = bool(until(asked, 30 if on else 4 * PACE))
            r.check(got == on, "is asked about the next message" if on else "is not", got)
            r.must("acp_disconnect", {"connectionId": c})
    finally:
        store(agent["env"])


def picked(r):
    """A new conversation takes the first source that is on."""
    for on, word in ((r.second, "passed over"), (r.source, "back on")):
        r.must("source_update", {"id": r.source, "patch": {"enabled": on == r.source}})
        mark = len(r.llm_log())
        conv = r.new(agentInstance=None)
        c, _ = r.connect(conv)
        opened = r.snap(c)["session"].get("instance")
        r.check(opened == on, f"a new conversation opens on {on}", opened)
        r.turn(c, conv, "SAY " + word, "and is answered")
        only(r, mark, on, "by that one")
        r.check(r.runs_on(conv)["instance"] == on, "which it stays on", r.runs_on(conv))
        r.must("acp_disconnect", {"connectionId": c})


def terminal_settings(r):
    """Another service is left in the agent's own settings: no conversation on
    a source goes there."""
    if r.agent == "claude_code":
        file = r.home / ".claude/settings.json"
        old = {
            "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{r.llm}",
            "ANTHROPIC_AUTH_TOKEN": "sk-old",
            "ANTHROPIC_MODEL": "old-1",
        }
        text = json.dumps({"env": old})
    else:
        file = r.home / ".codex/config.toml"
        text = f"""model = "old-1"
model_provider = "old"
[model_providers.old]
name = "old"
base_url = "http://127.0.0.1:{r.llm}/v1"
wire_api = "responses"
experimental_bearer_token = "sk-old"
"""
    before = file.read_text() if file.exists() else None
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text)
    try:
        mark = len(r.llm_log())
        conv = r.new()
        c, _ = r.connect(conv)
        r.turn(c, conv, "SAY not there", "a conversation is answered beside old settings")
        only(r, mark, r.source, "by its own source")
        models = {x["model"] for x in r.llm_log("not there")}
        r.check(models == {"fake-1"}, "with its own model", models)
        r.must("acp_disconnect", {"connectionId": c})
    finally:
        file.write_text(before) if before is not None else file.unlink()


def own_settings(r):
    """What the user wrote for Codex themselves holds, also once a conversation is
    opened again: a model that Codex doesn't list, and what the project says of
    approvals."""
    before = r.ws, r.folder
    r.ws = repository(r, "house")
    r.folder = r.must("open_folder_in_workspace", {"path": str(r.ws)})["id"]
    project = r.ws / ".codex/config.toml"
    project.parent.mkdir()
    project.write_text('approval_policy = "never"\n')
    file = r.home / ".codex/config.toml"
    held = file.read_text() if file.exists() else None
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(f"""model = "house-1"
model_provider = "house"
[model_providers.house]
name = "house"
base_url = "http://127.0.0.1:{r.llm}/v1"
wire_api = "responses"
experimental_bearer_token = "sk-house"
""")
    r.keys[r.agent] = "sk-house"
    out = r.root / "unasked.txt"
    try:
        mark = len(r.llm_log())
        conv = r.new(agentInstance=r.agent)
        session = None
        for what in ("a new conversation", "the same one opened again"):
            c, s = r.connect(conv, session)
            options = {o["id"]: (o.get("kind") or {}).get("current_value") for o in s.get("config_options") or []}
            r.check(options.get("model") == "house-1", f"{what} shows the user's own model", options)
            r.turn(c, conv, f"SAY {what}", "runs on it")
            # An open question would hold the turn up.
            r.turn(c, conv, f"RUN touch {shlex.quote(str(out))}", "and asks nothing, as the project says")
            session = r.session_of(conv)
            r.must("acp_disconnect", {"connectionId": c})
        only(r, mark, r.agent, "with the user's own provider alone")
        models = {x["model"] for x in r.asked_since(mark)}
        r.check(models == {"house-1"}, "and model", models)
    finally:
        r.ws, r.folder = before
        file.write_text(held) if held is not None else file.unlink()


def next_message(r):
    """A source picked for the next message is used from there on; until then
    it can be taken back."""
    conv = r.new()
    c, _ = r.connect(conv)
    reaches(r, c, conv, "at first", "sk-one", "a conversation on the first source")
    mark = len(r.llm_log())
    _, now = r.switch(conv, r.second, "next_message")
    waits = now.get("instance") == r.source and (now.get("next") or {}).get("instance") == r.second
    r.check(waits, "another one is picked for the next message", now)
    _, now = r.switch(conv, r.source, "next_message")
    r.check(now.get("instance") == r.source and not now.get("next"), "and taken back", now)
    r.switch(conv, r.second, "next_message")
    r.check(not r.asked_since(mark), "without a request to anyone", r.asked_since(mark))
    reaches(r, c, conv, "from here", "sk-two", "the next message goes to it", 3)
    only(r, mark, r.second, "and nothing to the one before")
    now = r.runs_on(conv)
    r.check(now["instance"] == r.second and not now.get("next"), "the conversation is on it", now)
    r.check(len(r.items(c, "segment_boundary")) == 1, "behind one divider", r.items(c, "segment_boundary"))
    r.must("acp_disconnect", {"connectionId": c})


def new_key(r):
    """An open conversation takes the new key of its provider from the next
    message on."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY the old key", "a conversation before its provider's key changes")
    old = r.keys[r.source]
    try:
        r.change_key("fake", "sk-new", r.source)
        mark = len(r.llm_log())
        r.turn(c, conv, "SAY the new key", "and after it")
        only(r, mark, r.source, "with the new key alone")
        got = r.llm_log("the new key")
        r.check(got and got[-1]["messages"] >= 3, "and the old context", got[-1:])
        r.check(r.runs_on(conv)["instance"] == r.source, "on the source it had", r.runs_on(conv))
    finally:
        r.change_key("fake", old, r.source)
    r.must("acp_disconnect", {"connectionId": c})


def refused_key(r):
    """A key that is refused stops the turn; with the right one it goes on, and
    the source can be used as before."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY a good key", "a conversation before its key is refused")
    old = r.keys[r.source]
    r.prompt(c, conv, "KEY sk-right")
    stop = r.stopped(conv)
    if not stop:
        raise RuntimeError(f"no stop, but {r.stop(conv)} and {r.snap(c)['turns'][-1:]}")
    r.check(stop["instance"] == r.source and stop["reason"] == "key_refused", "the card says that the key is refused", stop)
    try:
        r.change_key("fake", "sk-right", r.source)
        said = r.answer_stop(conv, stop, {"type": "retry"})
        r.check([x["done"] for x in said] == [True], "with the right key the answer is taken", said)
        end = r.settled(c, 2)
        text = json.dumps(r.items(c, "assistant_text"))
        r.check(end and end["stop_reason"] == "end_turn" and "right key" in text, "and the turn goes on", end)
        other = r.new(agentInstance=None)
        d, _ = r.connect(other)
        r.check(r.snap(d)["session"].get("instance") == r.source, "a new conversation takes the source again", r.snap(d)["session"].get("instance"))
        r.must("acp_disconnect", {"connectionId": d})
    finally:
        r.change_key("fake", old, r.source)
    r.must("acp_disconnect", {"connectionId": c})


def runs_out(r, word, order="LIMIT"):
    """A conversation whose second message finds the first source used up: the
    conversation, its connection, and the stop that asks what to do."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY " + word, "a conversation before the limit")
    r.prompt(c, conv, f"{order} sk-one")
    stop = r.stopped(conv)
    if not stop:
        raise RuntimeError(f"no stop, but {r.stop(conv)} and {r.snap(c)['turns'][-1:]}")
    return conv, c, stop


def goes_on(r, conv, c, mark, source, order="LIMIT"):
    """The stopped message is answered there, in the turn it was sent in."""
    end = r.settled(c, 2)
    said = json.dumps(r.items(c, "assistant_text"))
    r.check(end and end["stop_reason"] == "end_turn" and "relayed" in said, "the turn goes on and ends", end)
    turns = r.snap(c)["turns"]
    shown = json.dumps(r.items(c, "user_message")).count(f"{order} sk-one")
    r.check(len(turns) == 2 and shown == 1, "as one turn with one message", [turns, shown])
    only(r, mark, source, f"answered by {source} alone")
    got = [x for x in r.asked_since(mark) if x["kind"] == order]
    r.check(got and got[-1]["times"] == 1, "which reads the message once", got[-1:])
    r.check(r.runs_on(conv)["instance"] == source, "the conversation is on it now", r.runs_on(conv))
    r.check(until(lambda: not r.stop(conv), 10), "and nothing asks any more", r.stop(conv))


def used_up(r):
    """The card offers the other sources, and the turn goes on with one."""
    conv, c, stop = runs_out(r, "mine")
    r.check(stop["instance"] == r.source and stop["reason"] == "usage_limit", "the card says what is used up", stop)

    def offered():
        return [x["instance"] for x in (r.stop(conv) or {}).get("offers") or []]

    # One that has to be started to say which models it has may come later.
    until(lambda: r.third in offered(), 90)
    offers = offered()
    others = offers[:1] == [r.second] and r.third in offers and r.source not in offers
    r.check(others, "and offers the others, the one used without asking first", offers)
    r.check(not r.snap(c)["turns"][-1].get("stop_reason"), "while the turn stays open", r.snap(c)["turns"][-1:])
    mark = len(r.llm_log())
    said = r.answer_stop(conv, stop, {"type": "switch", "to": r.second})
    r.check([x["done"] for x in said] == [True], "the answer is taken", said)
    goes_on(r, conv, c, mark, r.second)
    r.turn(c, conv, "SAY afterwards", "and so does the next message")
    only(r, mark, r.second, "on the same source")
    r.must("acp_disconnect", {"connectionId": c})


def out_of_credit(r):
    """An account that is paid as you go, with nothing left on it, asks the same
    way, and says that it is the balance."""
    conv, c, stop = runs_out(r, "with credit", "EMPTY")
    said = stop["instance"] == r.source and stop["reason"] == "no_balance"
    r.check(said, "the card says that nothing is left on the account", stop)
    mark = len(r.llm_log())
    done = r.answer_stop(conv, stop, {"type": "switch", "to": r.second})
    r.check([x["done"] for x in done] == [True], "the answer is taken", done)
    goes_on(r, conv, c, mark, r.second, "EMPTY")
    r.must("acp_disconnect", {"connectionId": c})


def picked_instead(r):
    """Another source picked in the menu while the card asks is an answer too."""
    conv, c, stop = runs_out(r, "theirs")
    mark = len(r.llm_log())
    status, said = r.switch(conv, r.second, "now")
    r.check(status == 200, "a source picked in the menu is taken", said)
    goes_on(r, conv, c, mark, r.second)
    r.must("acp_disconnect", {"connectionId": c})


def two_answers(r):
    """The phone and the computer answer at the same time, each its own way."""
    conv, c, stop = runs_out(r, "ours")
    mark = len(r.llm_log())
    ways = [r.second, r.third]
    with ThreadPoolExecutor(len(ways)) as clients:
        answers = clients.map(lambda to: r.answer_stop(conv, stop, {"type": "switch", "to": to}), ways)
        said = [answer[0] for answer in answers]
    taken = [to for to, answer in zip(ways, said) if answer["done"]]
    if r.check(len(taken) == 1, "one of two answers is taken", said):
        goes_on(r, conv, c, mark, taken[0])
    r.must("acp_disconnect", {"connectionId": c})


def answered_together(r):
    """Two conversations stop for the same reason, and one answer is for both."""
    one, c, _ = runs_out(r, "left")
    two, d, _ = runs_out(r, "right")
    stop = r.stop(one)
    offer = next((x for x in stop.get("offers") or [] if x["instance"] == r.second), {})
    others = offer.get("others") or []
    r.check([x["conversation_id"] for x in others] == [two], "the card names the other conversation", stop)
    mark = len(r.llm_log())
    said = r.answer_stop(one, stop, {"type": "switch", "to": r.second}, others)
    done = [(x["conversation_id"], x["done"]) for x in said]
    r.check(done == [(one, True), (two, True)], "one answer is taken for both", said)
    # The second follows a few seconds after the first.
    goes_on(r, one, c, mark, r.second)
    goes_on(r, two, d, mark, r.second)
    for x in (c, d):
        r.must("acp_disconnect", {"connectionId": x})


def waits_over_a_restart(r):
    """The answer "wait" holds while Codeg is started again."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before the wait", "a conversation before the limit")
    mark = len(r.llm_log())
    r.prompt(c, conv, "RESETS 45")
    stop = r.stopped(conv)
    knows = stop and stop.get("until")
    if not r.check(knows, "the card knows when the limit resets", [stop, r.snap(c)["turns"][-1:]]):
        return
    said = r.answer_stop(conv, stop, {"type": "wait"})
    r.check([x["done"] for x in said] == [True] and r.stopped(conv, "waiting", 10), "the answer is to wait", said)
    r.restart()
    r.check(r.stopped(conv, "waiting", 10), "it still waits after a restart", r.stop(conv))

    def went_on():
        saved = r.must("conversation_history_transcript", {"conversationId": conv})
        return "carried on" in json.dumps(saved.get("items"))

    # The reset, half a minute on top, and the clock is looked at every 30 s.
    r.check(until(went_on, 150, 1), "and goes on by itself, with nobody there", r.stop(conv))
    r.check(until(lambda: not r.stop(conv), 10), "without a trace of waiting", r.stop(conv))
    only(r, mark, r.source, "on the same source")
    r.wait_ready(r.source)


def all_removed(r):
    """Without a source a conversation can be read and nothing is sent; a new
    source takes it over."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY kept", "a conversation on the first source")
    mark = len(r.llm_log())
    r.must("source_update", {"id": r.source, "patch": {"enabled": False}})
    status, said = r.api("acp_prompt", r.message(c, conv, "SAY nowhere"), 120)
    r.check(status == 409 and said["code"] == "source_gone", "nothing is sent once its source is off", [status, said])
    for one in r.must("sources_list", {"kind": r.agent})[0]["sources"]:
        r.must("source_remove", {"id": one["id"], "signOut": False})
    gone = until(lambda: r.runs_on(conv).get("gone") == "removed", 10)
    r.check(gone, "the last source is removed", r.runs_on(conv))
    saved = r.must("conversation_history_transcript", {"conversationId": conv})
    r.check("kept" in json.dumps(saved.get("items")), "the conversation can still be read", saved)
    status, said = r.api("acp_connect", r.opening(conv, r.session_of(conv)), 120)
    r.check(status == 409 and said["code"] == "source_gone", "but not gone on with", [status, said])
    status, said = r.api("acp_connect", r.opening(r.new(agentInstance=None)), 120)
    r.check(status == 409 and said["code"] == "no_source", "nor is a new one opened", [status, said])
    r.check(not r.asked_since(mark), "and nothing reached the model", r.asked_since(mark))

    r.source = r.add_provider("new", "sk-new")
    status, now = r.switch(conv, r.source, "now")
    r.check(status == 200 and now["instance"] == r.source, "a new source can be picked", now)
    c = r.reopen(conv)
    reaches(r, c, conv, "taken over", "sk-new", "and the conversation goes on there", 3)
    only(r, mark, r.source, "and nowhere else")


# Pi knows a source only through Codeg's extension, which every process of it
# has to load: a conversation's, a fork's, one without tools.


def pi_provider(r):
    """A model provider of Codeg's, beside the one in Pi's own settings."""
    mark = len(r.llm_log())
    conv = r.new(agentInstance=r.second)
    c, _ = r.connect(conv)
    reaches(r, c, conv, "through codeg", "sk-two", "a conversation runs on a provider of Codeg's")
    out = r.root / "variables.txt"
    r.turn(c, conv, f"RUN env | grep -E 'CODEG_PI_(KEY|SOURCE)' > {out}", "a command runs there")
    r.check(out.exists() and not out.read_text(), "and doesn't see the key", out.exists() and out.read_text())
    c = r.reopen(conv, c)
    reaches(r, c, conv, "opened again", "sk-two", "it is there when the conversation is reopened", 5)
    only(r, mark, r.second, "and Pi's own provider isn't used")
    r.must("acp_disconnect", {"connectionId": c})


def pi_built_in(r):
    """The provider in Pi's own settings, as long as they have it."""
    mine = r.add_built_in("fake", "sk-one")
    mark = len(r.llm_log())
    conv = r.new(agentInstance=mine)
    c, _ = r.connect(conv)
    reaches(r, c, conv, "inside", "sk-one", "a conversation runs on a provider of Pi's own")
    only(r, mark, mine, "and on nothing else")
    move(r, conv, r.second, c)
    reaches(r, c, conv, "across", "sk-two", "it goes on with one of Codeg's", 3)
    move(r, conv, mine, c)
    reaches(r, c, conv, "and back", "sk-one", "and back", 5)
    r.must("acp_disconnect", {"connectionId": c})

    r.pi_home(r.home / ".pi/agent", "sk-else", "else")
    mark = len(r.llm_log())
    why = r.refusal(conv)
    r.check("source_not_in_effect" in str(why), "it isn't opened once Pi no longer has the provider", why)
    r.check(not r.asked_since(mark), "and nothing is sent elsewhere", r.asked_since(mark))
    r.pi_home(r.home / ".pi/agent", "sk-one")
    c = r.reopen(conv)
    reaches(r, c, conv, "there again", "sk-one", "until it is there again", 7)
    r.must("acp_disconnect", {"connectionId": c})


def pi_fork(r):
    """A fork runs on the source of the conversation it comes from."""
    mark = len(r.llm_log())
    conv = r.new(agentInstance=r.second)
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY trunk", "a conversation to fork")
    forked = r.must("acp_fork", {"connectionId": c, "conversationId": conv, "folderId": r.folder}, 120)
    r.check(forked["forkedSessionId"] != forked["originalSessionId"], "the fork is a session of its own", forked)
    reaches(r, c, conv, "branch", "sk-two", "it goes on", 3)
    kept = forked["siblingConversationId"]
    d = r.reopen(kept)
    reaches(r, d, kept, "trunk again", "sk-two", "and so does the one it comes from", 3)
    lengths = [r.llm_log(word)[-1]["messages"] for word in ("branch", "trunk again")]
    r.check(lengths[0] == lengths[1], "without the fork's messages", lengths)
    only(r, mark, r.second, "both on the same source")
    for x in (c, d):
        r.must("acp_disconnect", {"connectionId": x})


def one_shot(r):
    """A commit message: a session nobody sees, without tools."""
    repo = repository(r, "repo")
    (repo / "note.txt").write_text("one line\n")
    mark = len(r.llm_log())
    request = {
        "requestId": "e2e",
        "path": str(repo),
        "folderId": None,
        "files": ["note.txt"],
        "draft": "SAY docs: add a note",
        "fallbackAgent": r.second,
    }
    status, made = r.api("git_generate_commit_message", request, 120)
    r.check(status == 200 and made["message"] == "docs: add a note", "a commit message is written", made)
    only(r, mark, r.second, "by the source it was asked of")


# --- search: what conversations say is found -------------------------------


def search(r):
    """Found as the conversation goes on and after a restart, not once it was
    rewound, and still when the agent's own record of it is gone."""
    r.setup()
    conv = r.new()
    c, _ = r.connect(conv)
    # The first message is the title as well.
    r.turn(c, conv, "SAY quokka one", "a first turn")
    r.turn(c, conv, "SAY wombat two", "a second one")
    r.turn(c, conv, "RUN printf 'plat%s' ypus", "a command runs", answering=True)
    n = len(r.snap(c)["turns"])
    r.turn(c, conv, "SAY numbat three", "and a last one")

    t = time.time()
    hit = found(r, "numbat", conv)
    r.check(hit, f"what was said is found ({time.time() - t:.1f}s after)", hit)
    hit = found(r, "wombat", conv)
    r.check(hit and hit["matches"] == 2, "in the message and in the reply", hit)
    r.check(hit and hit["best"]["role"] == "owner", "the message ahead of the reply", hit)
    r.check(found(r, '"ran it"', conv), "a reply after a command is found")
    r.check(not hits(r, "platypus"), "what the command printed is not", hits(r, "platypus"))
    r.check(located(r, conv, hit, c, "wombat"), "a match is found again on the connection")

    if r.snap(c)["session"]["capabilities"]["rewind"] != "none":
        edited = next(i for i in r.items(c, "user_message") if "numbat" in json.dumps(i))
        target = {"itemId": item_id(edited), "text": "SAY numbat three"}
        r.prompt(c, conv, "SAY bilby four", rewind=target)
        r.check(not hits(r, "numbat"), "what was rewound is not found any more", hits(r, "numbat"))
        end = r.settled(c, n + 1)
        r.check(end and end["stop_reason"] == "end_turn", "the edited message is answered", end)
        r.check(found(r, "bilby", conv), "and found")
        r.check(not hits(r, "numbat"), "what was rewound stays away", hits(r, "numbat"))
        kept = found(r, "wombat", conv)
        r.check(kept and kept["matches"] == 2, "what was said before it stays, once", kept)
        rows = [row["id"] for row in r.must("list_all_conversations", {})]
        r.check(rows == [conv], "it is one conversation still", rows)

    r.must("acp_disconnect", {"connectionId": c})
    hit = found(r, "wombat", conv)
    r.check(located(r, conv, hit, None, "wombat"), "a match is found again in the history")

    r.must("conversation_search_set_enabled", {"enabled": False})
    r.check(not hits(r, "wombat"), "turned off, nothing that was said is found", hits(r, "wombat"))
    # An agent may have named the conversation itself.
    by_title = hits(r, r.row(conv)["title"])
    r.check(len(by_title) == 1 and not by_title[0]["best"], "a title is", by_title)
    r.must("conversation_search_set_enabled", {"enabled": True})
    r.check(found(r, "wombat", conv), "turned on again, it is read again")

    r.server.send_signal(signal.SIGTERM)
    r.server.wait(30)
    records = [r.home / folder for folder in RECORDS[r.agent]]
    there = [folder for folder in records if folder.exists()]
    r.check(there, "the agent has a record of its own", records)
    for folder in there:
        shutil.rmtree(folder)
    r.start_server()
    hit = found(r, "wombat", conv)
    r.check(hit, "with that gone, it is still found")
    gone = r.must("conversation_search_locate", located_by(conv, hit, None))
    r.check(gone is None, "but not in the conversation", gone)
    # It is read again now, and nothing is there to read.
    r.check(not all_read(r), "and it is due to be read again", all_read(r))
    r.restart()
    r.check(until(lambda: all_read(r), 20), "which it is after a restart")
    kept = found(r, "wombat", conv)
    r.check(kept and kept["matches"] == 2, "and stays found", kept)


# Where each agent keeps its conversations, in its home.
RECORDS = {
    "claude_code": [".claude/projects"],
    "codex": [".codex/sessions"],
    "pi": [".pi/agent/sessions"],
    "open_code": [".local/share/opencode"],
    "zcode": [".zcode/cli/db"],
}


def all_read(r):
    status = r.must("conversation_search_status", {})
    return status["done"] == status["total"]


def hits(r, words):
    return r.must("conversation_search", {"query": {"query": words}})["hits"]


def found(r, words, conv, secs=15):
    """The search's row for the conversation, once what it says matches."""

    def there():
        return next((h for h in hits(r, words) if h["conversation"]["id"] == conv and h["best"]), None)

    return until(there, secs)


def located_by(conv, hit, c):
    return {"conversationId": conv, "matchId": hit["best"]["match_id"], "connectionId": c}


def located(r, conv, hit, c, word):
    """Whether the match is an item with `word`, of the transcript shown."""
    place = r.must("conversation_search_locate", located_by(conv, hit, c))
    if not place:
        return False
    if c:
        shown = r.snap(c)
    else:
        shown = r.must("conversation_history_transcript", {"conversationId": conv})
    item = next((i for i in shown["items"] if (i.get("item_id") or i.get("id")) == place["item_id"]), None)
    return item is not None and word in json.dumps(item)


SUITES = {"basics": basics, "accounts": accounts, "sources": sources, "search": search, "trouble": trouble}

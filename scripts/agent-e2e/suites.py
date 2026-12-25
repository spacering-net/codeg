"""What is checked. Each suite takes a harness.Run that hasn't been set up."""

import json
import shutil
import signal
import subprocess
import time

from harness import alive, brief, processes, until


def ids(transcript):
    return [i.get("item_id") or i.get("id") for i in transcript.get("items", [])]


# --- basics: a conversation from its first message to the end of the app ----


def basics(r):
    r.setup()
    conv = r.new()
    c, s = r.connect(conv)
    for o in s.get("config_options") or []:
        kind = o.get("kind") or {}
        r.say("option", o.get("id"), "=", kind.get("current_value"))

    r.turn(c, conv, "SAY hello there", "a turn completes")
    replies = [i for i in r.snap(c)["items"] if i.get("type") != "user_message"]
    r.check("hello there" in json.dumps(replies), "its reply is shown", [brief(i) for i in replies])

    out = r.root / "outside.txt"
    r.prompt(c, conv, f"RUN touch {out}")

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
    end = r.settled(c, 2)
    r.check(end and end["stop_reason"] == "end_turn", "the tool turn completes", end)
    r.check(out.exists(), "the approved command ran")

    n = r.streaming(c, conv)
    t = time.time()
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, n, 15)
    r.check(end and end["stop_reason"] == "cancelled", f"stop ends the turn ({time.time() - t:.1f}s)", end)
    r.check(not r.notices(c, "agent_restarted"), "without restarting the agent")
    r.turn(c, conv, "SAY after stop", "the next message works after a stop")

    n = len(r.snap(c)["turns"]) + 1
    r.prompt(c, conv, "FAIL 400")
    end = r.settled(c, n, 60)
    r.check(end and (end.get("failure") or end["stop_reason"] != "end_turn"), "a refused request is reported", end)
    r.turn(c, conv, "SAY after failure", "the next message works after a failure")

    time.sleep(1.5)
    live = r.snap(c)
    saved = r.must("conversation_history_transcript", {"conversationId": conv})
    same = ids(live) == ids(saved)
    if not r.check(same, f"live and history show the same items ({len(live['items'])})"):
        r.say("only live", [brief(i) for i in live["items"] if (i.get("item_id") or i.get("id")) not in ids(saved)][:8])
        r.say("only saved", [brief(i) for i in saved["items"] if (i.get("item_id") or i.get("id")) not in ids(live)][:8])

    c = r.reopen(conv, c)
    n = len(r.snap(c)["turns"])
    r.check(n >= 6, f"reopening shows the old turns ({n})")
    r.turn(c, conv, "SAY resumed", "a reopened conversation goes on")
    got = r.llm_log("resumed")
    r.check(got and got[-1]["messages"] > 6, "the CLI still has the old context", got[-1:])

    r.streaming(c, conv, 1)
    r.signal(r.cli(), signal.SIGKILL)
    t = time.time()

    def told():
        status, now = r.api("conversation_transcript_snapshot", {"connectionId": c})
        if status != 200:
            return "connection gone"
        turns = now.get("turns") or [{}]
        return turns[-1].get("stop_reason")

    r.check(until(told, 20), f"a killed CLI ends the turn ({time.time() - t:.1f}s)")
    c = r.reopen(conv)
    r.turn(c, conv, "SAY back again", "the conversation goes on after a crash")

    r.streaming(c, conv, 1)
    left = r.children()
    t = time.time()
    r.server.send_signal(signal.SIGTERM)
    try:
        r.server.wait(20)
    except subprocess.TimeoutExpired:
        pass
    r.check(r.server.poll() is not None, f"the server stops ({time.time() - t:.1f}s)")
    r.check(until(lambda: not alive(left), 6), f"no process is left behind (of {len(left)})", alive(left))


# --- accounts: several logins of one agent, and moving between them ---------


def reaches(r, c, conv, word, key, what, before=0):
    """A turn that reaches the model with `key` and `before` messages or more."""
    r.turn(c, conv, "SAY " + word, what)
    got = r.llm_log(word)
    r.check(got and got[-1]["key"] == key, f"  with the key {key}", [x["key"] for x in got])
    n = got[-1]["messages"] if got else 0
    r.check(n >= before, f"  with the old context ({n} messages)")


def own_folder(r, folder):
    """An account folder signed in to the model with the key sk-two."""
    folder.mkdir(parents=True, exist_ok=True)
    if r.agent == "codex":
        (folder / "config.toml").write_text(
            f"""model = "fake-1"
model_provider = "two"
[model_providers.two]
name = "two"
base_url = "http://127.0.0.1:{r.llm}/v1"
wire_api = "responses"
experimental_bearer_token = "sk-two"
"""
        )
    elif r.agent == "pi":
        r.pi_home(folder, "sk-two")


def move(r, conv, instance, c):
    r.wait_ready(instance)
    status, plan = r.api("conversation_move_facts", {"conversationId": conv, "instance": instance})
    r.say("plan", json.dumps((plan or {}).get("plan") if status == 200 else plan)[:200])
    done = r.answering_in_the_background(c)
    t = time.time()
    request = {"conversation_id": conv, "instance_id": instance, "action": {"type": "move"}}
    status, moved = r.api("conversation_switch_instance", {"req": request}, 60)
    done()
    r.check(status == 200, f"the conversation moves to {instance} ({time.time() - t:.1f}s)", moved)
    # A summary goes with the next message; until then the move is open.
    return c if status == 200 and moved.get("pending") else r.reopen(conv, c)


def accounts(r):
    r.setup()
    conv = r.new()
    c, _ = r.connect(conv)
    reaches(r, c, conv, "one", "sk-one", "the default account answers")
    if r.agent == "codex":
        c = shared_history(r, conv, c)

    folder = r.root / "account"
    own_folder(r, folder)
    env = {}
    if r.agent == "claude_code":
        env = {
            "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{r.llm}",
            "ANTHROPIC_API_KEY": "sk-two",
            "ANTHROPIC_MODEL": "fake-1",
        }
    account = {
        "kind": r.agent,
        "slug": "own",
        "name": "Own",
        "accountMode": "separate_folder",
        "homeDir": str(folder),
        "env": env,
    }
    r.must("agent_instances_create", {"input": account})
    c = move(r, conv, f"{r.agent}@own", c)
    reaches(r, c, conv, "four", "sk-two", "it goes on on the other account", 1)
    n = len(r.snap(c)["turns"])
    r.check(n >= 2, f"with its earlier turns shown ({n})")

    time.sleep(1.5)
    stats = r.must("conversation_reply_stats", {"conversationId": conv, "connectionId": c})
    r.check(len(stats) == n and all(x.get("usage") for x in stats), "every reply has its tokens", stats)
    whole = r.must("get_folder_conversation", {"conversationId": conv})
    text = json.dumps(whole.get("turns"))
    r.check("one" in text and "four" in text, "the whole conversation is read, from both accounts", text)
    r.must("token_usage_sync", {"mode": "full"})
    report = r.must("token_usage_report", {"filter": {}})
    used = next((x for x in report["top_conversations"] if x["conversation_id"] == conv), {})
    r.check(used.get("turn_count", 0) >= n, "and so is its usage", used)

    c = move(r, conv, r.agent, c)
    reaches(r, c, conv, "five", "sk-one", "and back on the default account", 1)
    if r.agent == "codex":
        usage_limit(r, conv, c)


def shared_history(r, conv, c):
    """Codex accounts that share one history, beside a model provider bound to
    the default account."""
    config = r.home / ".codex/config.toml"

    def routed():
        return config.exists() and 'model_provider = "codeg"' in config.read_text()

    r.check(routed(), "the provider is in the default account's file")
    account = {
        "kind": r.agent,
        "slug": "shared",
        "name": "Shared",
        "accountMode": "share_history",
        "shareWith": None,
        "env": {},
    }
    r.must("agent_instances_create", {"input": account})
    r.check(not routed(), "a shared account takes the routing out of the shared file")
    c = r.reopen(conv, c)
    reaches(r, c, conv, "two", "sk-one", "an old conversation goes on beside a shared account", 4)
    other = r.new()
    d, _ = r.connect(other)
    reaches(r, d, other, "inside", "sk-one", "a new conversation starts beside a shared account")
    for x in (c, d):
        r.must("acp_disconnect", {"connectionId": x})
    r.must("agent_instances_delete", {"id": "codex@shared"})
    r.check(routed(), "deleting the last shared account puts the routing back")
    c = r.reopen(conv)
    reaches(r, c, conv, "three", "sk-one", "the old conversation still goes on", 6)
    d = r.reopen(other)
    reaches(r, d, other, "outside", "sk-one", "and the one started in between", 3)
    r.must("acp_disconnect", {"connectionId": d})
    return c


def usage_limit(r, conv, c):
    r.must("agent_instances_update", {"id": "codex@own", "patch": {"useAsBackup": True}})
    r.must("agent_instances_set_auto_switch", {"on": True})
    r.prompt(c, conv, "LIMIT sk-one")
    ok = until(lambda: "relayed" in json.dumps(r.items(c, "assistant_text")), 40)
    r.check(ok, "a used-up account hands the turn to the backup", r.snap(c)["turns"][-1:])


# --- trouble: a CLI that hangs, work left running, a killed app -------------


def trouble(r):
    r.setup()
    scenes = {
        "claude_code": [frozen, background_command, background_agent, refused_resume, quit_app, killed_app],
        "codex": [frozen, frozen_shared_server, background_command, limit_resets, refused_resume, quit_app, killed_app],
        "pi": [frozen, refused_resume, quit_app, killed_app],
    }
    for scene in scenes[r.agent]:
        # Each has its own conversations: one that breaks off says nothing
        # about the next.
        try:
            scene(r)
        except Exception as error:
            r.check(False, f"{scene.__name__} aborted: {type(error).__name__}: {error}")
        r.signal(r.cli(), signal.SIGCONT)


def freeze_and_stop(r, c, conv, what, secs=45):
    n = r.streaming(c, conv)
    old = r.cli()
    r.signal(old, signal.SIGSTOP)
    t = time.time()
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, n, secs)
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
    r.check(got and got[-1]["messages"] > 3, "with the old context", got[-1:])
    r.check(until(lambda: not alive(old), 10), "the frozen process is gone", alive(old))
    r.check(len(r.notices(c, "agent_restarted")) == 2, "the transcript says so", r.items(c, "notice"))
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
    command = "sleep 3127"
    running = lambda: [p for p, (_, line) in processes().items() if line.strip().endswith(command)]
    r.turn(c, conv, "BG " + command, "a turn leaves a command running", answering=True)
    task = running_task(r, c)
    r.check(task and task.get("can_stop"), "it shows as running", r.items(c, "background_task"))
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


def limit_resets(r):
    """The only account is used up for a moment: the turn waits, then goes on."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before the limit", "a conversation before the limit")
    waits = lambda: (r.snap(c).get("session") or {}).get("retry")
    n = len(r.snap(c)["turns"]) + 1
    r.prompt(c, conv, "RESETS 20")
    limit = until(lambda: (waits() or {}).get("limit") and waits(), 30)
    r.check(limit and limit.get("next_at"), "a turn at a usage limit waits for the reset", r.snap(c)["turns"][-1:])
    # The reset, half a minute on top, and the clock is looked at every 30 s.
    end = r.settled(c, n, 150)
    said = json.dumps(r.items(c, "assistant_text"))
    r.check(end and end["stop_reason"] == "end_turn" and "carried on" in said, "and goes on by itself after it", end)
    r.check(not waits(), "without a trace of waiting", waits())
    n = len(r.snap(c)["turns"]) + 1
    r.prompt(c, conv, "RESETS 600")
    r.check(until(waits, 30), "the next one waits as well", r.snap(c)["turns"][-1:])
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, n, 15)
    r.check(end and end["stop_reason"] == "cancelled" and not waits(), "stop ends the wait", [end, waits()])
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
    for f in list(r.home.rglob(f"*{session}*")):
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


def offers_to_continue(r, conv, how):
    """After a start: the turn that was cut off can be continued, once."""
    r.check(until(lambda: r.row(conv).get("cut_off_at"), 10), f"{how}: the row offers to continue", r.row(conv))
    r.wait_ready(r.agent)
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
    r.server.send_signal(signal.SIGTERM)
    try:
        r.server.wait(30)
    except subprocess.TimeoutExpired:
        r.check(False, "the server stops")
        r.server.kill()
        r.server.wait(10)
    r.start_server()
    c = offers_to_continue(r, conv, "after quitting")
    r.check(not r.row(stopped).get("cut_off_at"), "a turn the user stopped offers nothing", r.row(stopped))
    r.must("acp_disconnect", {"connectionId": c})


def killed_app(r):
    """kill -9 on Codeg in the middle of a turn."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before the kill", "a conversation starts")
    r.streaming(c, conv, total=16)
    r.check(r.row(conv)["status"] == "in_progress", "its row says running", r.row(conv))
    left = r.cli()
    r.server.kill()
    r.server.wait(10)
    t = time.time()
    # Codex and Pi go at once, Claude once it has finished the turn.
    gone = until(lambda: not alive(left), 40)
    detail = [processes().get(p) for p in alive(left)]
    r.check(gone, f"the CLI goes away by itself after a crash ({time.time() - t:.1f}s)", detail)
    r.signal(alive(left), signal.SIGKILL)
    r.start_server()
    r.check(until(lambda: r.row(conv)["status"] != "in_progress", 10), "the row is repaired at the next start", r.row(conv))
    c = offers_to_continue(r, conv, "after a crash")
    n = len(r.snap(c)["turns"])
    r.check(n >= 2, f"the conversation still has its turns ({n})")
    r.turn(c, conv, "SAY after the kill", "and goes on")


SUITES = {"basics": basics, "accounts": accounts, "trouble": trouble}

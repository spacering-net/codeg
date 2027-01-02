"""Agents that start others with Codeg's own tools, `start_agent`, `tell_agent`,
`list_agents` and `stop_agent`, and hear from them. As in suites.py.

What an agent says is held back until its gate is opened, so nothing here
depends on who is faster."""

import json
import re
import time
from urllib.parse import quote

from harness import alive, brief, until
from host_os import KILL
from suites import in_the_list, play, same_in_history, turns_of
from suites_restart import comes_back

# Who has the suite. Pi's model gets Codeg's tools another way.
AGENTS = ("claude_code", "codex", "open_code", "zcode")
# No agent gets these any more.
# Without the first of them, whose name `start_agent` mentions.
OLD = {"get_delegation_status", "cancel_delegation", "resume_delegation", "steer_delegation"}
NEW = {"start_agent", "tell_agent", "list_agents", "stop_agent"}
# Behind a message whose sender gets no report of the one it is to.
HOW_TO_ANSWER = (
    "(From another session, not from the user. It is not sent what you write here: "
    "to answer it, use tell_agent.)"
)


def agents(r):
    r.also = ["fake-2"]
    r.setup()
    r.must("set_delegation_settings", {"settings": {"enabled": True, "depth_limit": 1}})
    scenes = [
        reports_back,
        into_the_turn,
        asks_its_parent,
        among_themselves,
        stopped_by_the_user,
        looked_up_and_stopped,
        with_options,
        not_to_be_had,
        after_quitting,
        after_a_crash,
    ]
    if r.agent in ("claude_code", "open_code"):
        # The others have one process for both conversations.
        scenes.insert(2, parent_gone)
    play(r, scenes)


def parent(r):
    """A conversation, the connection it is open on and what that offers. Codex
    asks nothing in Full Access; the others ask before an agent is started."""
    conv = r.new()
    c, s = r.connect(conv)
    if r.agent == "codex":
        r.must("acp_set_config_option", {"connectionId": c, "configId": "mode", "valueId": "full-access"})
    return conv, c, s


def says(r, c, conv, text, what):
    return r.turn(c, conv, text, what, answering=r.agent != "codex")


def tree(r, conv):
    return r.must("get_collab_tree", {"conversationId": conv}) or {"agents": [], "runs": [], "messages": []}


def titled(name):
    """What the model titles the agent of `START <name>`."""
    return f"Work of {name}"


def look(r, conv, name):
    """The agent `name` of `conv` and what it was asked so far, the oldest first."""
    now = tree(r, conv)
    one = next((a for a in now["agents"] if a["title"] == titled(name) and not a["deleted"]), None)
    return one, [run for run in now["runs"] if one and run["conversation_id"] == one["conversation_id"]]


def number(r, conv, name):
    """The agent's session_id; 0 when there is none."""
    one = look(r, conv, name)[0]
    return one["conversation_id"] if one else 0


def whose(r, conv, name):
    """How a message says that it is the agent's, or about it."""
    return f'session_id="{number(r, conv, name)}" title="{titled(name)}"'


def came_to(r, conv, name, state, n=1, secs=60):
    """The agent's `n`th run, once that is in `state`."""

    def there():
        runs = look(r, conv, name)[1]
        return runs[n - 1] if len(runs) == n and runs[-1]["state"] == state else None

    return until(there, secs)


def heard(r, word, mark=0):
    """What wasn't the model's in each request since `mark` that has `word` there."""
    # The requests first: the messages of one are written down before it is.
    asked, turns, results = r.asked_since(mark), turns_of(r), turns_of(r, "results")
    # What comes during a command may be put with the command's output.
    texts = (
        "\n".join([*(text for role, text in turns[x["n"]] if role != "assistant"), *results.get(x["n"], [])])
        for x in asked
    )
    return [text for text in texts if word in text]


def report(r, conv, name, status, words=None):
    """How a report reads; its beginning, without the words."""
    start = f'<codeg-report {whose(r, conv, name)} status="{status}">'
    return start if words is None else f"{start}\n{words}\n</codeg-report>"


def message(r, conv, name, words):
    """How a message of the agent's reads to the one that started it, and to
    another beside it."""
    return f"<codeg-message {whose(r, conv, name)}>\n{words}\n</codeg-message>\n{HOW_TO_ANSWER}"


def is_told(r, c, text, what, mark=0, secs=60):
    """`text` gets to the model, and the turn it does so in ends."""
    told = until(lambda: heard(r, text, mark), secs)
    seen = told
    if not seen:
        # What the last request with tools had instead.
        last = [x["n"] for x in r.asked_since(mark) if x["codeg"]][-1:]
        texts, results = turns_of(r), turns_of(r, "results")
        seen = ["\n".join([*(words for _, words in texts.get(n, [])), *results.get(n, [])]) for n in last] or [""]
    r.check(told and told[-1].count(text) == 1, what, seen[-1][-900:])
    r.settled(c, len(r.snap(c)["turns"]), 30)
    return told


def reports_back(r):
    """An agent's last words come back as a message, which starts a turn; asked
    again, it knows what it did."""
    conv, c, _ = parent(r)
    says(r, c, conv, "START ui GATE ui-1 all done", "an agent is started, and the turn ends")
    if not r.check(came_to(r, conv, "ui", "running"), "it is at work", tree(r, conv)):
        return
    came_back = json.dumps(r.items(c, "tool_call")[-1:]).replace("\\", "")
    one = number(r, conv, "ui")
    r.check(f'"session_id":{one}' in came_back.replace(" ", ""), "the call came back with its number", came_back[-600:])
    begun = r.llm_log("ui GATE ui-1 all done")[-1]["codeg"]
    r.check(NEW <= set(begun) or r.agent == "codex", "the four tools are there", begun)
    named = {tool for x in r.asked_since(0) for tool in x["codeg"]}
    r.check(not named & OLD, "and none of the old ones", named & OLD)
    asked = until(lambda: r.llm_log("ui-1 all done"), 60)
    can = set(asked[-1]["codeg"]) if asked else {"nothing"}
    r.check(not can & {"start_agent", "ask_user_question"}, "it can't start any itself, nor ask the user", can)
    snapshot = lambda: r.must("acp_get_session_snapshot", {"connectionId": c})
    behind = lambda: [a["title"] for a in snapshot().get("agents_at_work", [])]
    r.check(until(lambda: behind() == [titled("ui")], 5), "its conversation waits for it", behind())
    r.check(conv in r.must("get_collab_at_work")["roots"], "and is listed as at work")
    # A turn that is over with that behind it reads as at work there.
    waits = lambda: [work["kind"] for work in r.row(conv).get("background_work") or []]
    r.check(until(lambda: "agent" in waits(), 5), "and in the list", r.row(conv))

    r.open_gate("ui-1")
    is_told(r, c, report(r, conv, "ui", "completed", "all done"), "its last words come back as a report")
    turns, words = r.snap(c)["turns"], r.items(c, "assistant_text")
    r.check(len(turns) == 2 and turns[-1]["stop_reason"] == "end_turn", "which starts a turn", turns)
    r.check(words[-1:] and words[-1].get("text") == "heard you", "that is answered", [brief(i) for i in words])
    r.check(until(lambda: not behind(), 10), "nothing is waited for", behind())
    in_the_list(r, conv, "pending_review", "and the list says so")

    says(r, c, conv, "TELL ui GATE ui-2 done again", "it is asked for more")
    asked = until(lambda: r.llm_log("ui-2 done again"), 60)
    knows = asked and [text for _, text in turns_of(r)[asked[-1]["n"]]]
    r.check(knows and "all done" in knows, "it knows what it did", knows)
    told = "\n".join(knows or [])
    from_parent = rf'<codeg-message session_id="{conv}"[^\n]* relation="parent">\nGATE ui-2 done again\n</'
    r.check(re.search(from_parent, told), "it is told who asks", told[-600:])
    r.check(HOW_TO_ANSWER not in told, "and nothing about an answer, which its report is", told[-600:])
    r.open_gate("ui-2")
    is_told(r, c, report(r, conv, "ui", "completed", "done again"), "and reports again")
    r.check(len(tree(r, conv)["agents"]) == 1, "there is one agent", tree(r, conv)["agents"])
    same_in_history(r, c, conv)
    r.must("acp_disconnect", {"connectionId": c})


def into_the_turn(r):
    """A report that comes while its conversation is at work goes into the turn."""
    conv, c, _ = parent(r)
    says(r, c, conv, "START scout GATE scout found it", "an agent is started")
    running, go_on = r.ws / "at-work", r.ws / "go-on"
    n = len(r.snap(c)["turns"]) + 1
    quiet = r.answering_in_the_background(c)
    # In Full Access Codex refuses to be asked for more.
    order = "DO" if r.agent == "codex" else "RUN"
    r.prompt(c, conv, f"{order} touch at-work; until [ -f go-on ]; do sleep 0.2; done")
    r.check(until(running.exists, 30), "its conversation is at work", r.snap(c)["items"][-1:])
    r.open_gate("scout")
    sent = lambda: next((m for m in tree(r, conv)["messages"] if m["kind"] == "report"), {})
    there = until(lambda: sent().get("state") in ("sending", "delivered"), 60)
    go_on.touch()
    r.check(there and sent()["channel"] == "steer", "the report goes into the turn", sent())
    end = r.settled(c, n)
    quiet()
    r.check(end and end["stop_reason"] == "end_turn", "which goes on to its end", end)
    is_told(r, c, report(r, conv, "scout", "completed", "found it"), "with the report")
    r.check(len(r.snap(c)["turns"]) == n, "and starts no other", r.snap(c)["turns"])
    r.check(sent()["state"] == "delivered", "it counts as delivered", sent())
    same_in_history(r, c, conv)
    r.must("acp_disconnect", {"connectionId": c})


def parent_gone(r):
    """The process of the conversation ends while its agent works: the agent
    goes on, and its report opens the conversation again."""
    others = r.cli()
    conv, c, _ = parent(r)
    own = [p for p in r.cli() if p not in others]
    says(r, c, conv, "START heir GATE heir still here", "an agent is started")
    r.check(until(lambda: r.llm_log("heir still here"), 60), "it is at work")
    r.signal(own, KILL)

    def gone():
        s = r.must("acp_get_session_snapshot", {"connectionId": c})
        return not s or str(s.get("status")).lower() in ("error", "disconnected")

    r.check(until(gone, 20) and not alive(own), "the process of its conversation ends", alive(own))
    r.check(came_to(r, conv, "heir", "running", secs=5), "the agent goes on", tree(r, conv))
    r.open_gate("heir")
    told = until(lambda: heard(r, report(r, conv, "heir", "completed", "still here")), 90)
    r.check(told, "its report arrives", tree(r, conv)["messages"])
    r.check(told and "START heir" in told[-1], "in the conversation as it was", told and told[-1][-600:])
    c = r.reopen(conv)
    end = r.settled(c, len(r.snap(c)["turns"]), 30)
    r.check(end and end["stop_reason"] == "end_turn", "and is answered", end)
    r.must("acp_disconnect", {"connectionId": c})


def asks_its_parent(r):
    """An agent writes to the one that started it. Nobody approves that."""
    conv, c, _ = parent(r)
    says(r, c, conv, "START asker TELL parent which colour", "an agent is started")
    is_told(r, c, message(r, conv, "asker", "which colour"), "what it writes arrives")
    is_told(r, c, report(r, conv, "asker", "completed", "ran it"), "and its report")
    runs = look(r, conv, "asker")[1]
    r.check(runs and runs[-1]["steps"] >= 1, "and what it did is counted", runs)
    r.must("acp_disconnect", {"connectionId": c})


def among_themselves(r):
    """Two side by side write to each other. Their reports go to the one that
    started them alone, and the report of one that set another to work waits
    until that is done."""
    conv, c, _ = parent(r)
    says(r, c, conv, "START api SAY ready", "an agent is started")
    is_told(r, c, report(r, conv, "api", "completed", "ready"), "and reports")
    says(r, c, conv, "START web TELL api GATE api looked into it", "so is another, which writes to the first")
    r.check(came_to(r, conv, "api", "running", 2), "that sets it going again", tree(r, conv)["runs"])
    r.check(came_to(r, conv, "web", "waiting_for_agents"), "the other waits for it", tree(r, conv)["runs"])
    r.check(not heard(r, report(r, conv, "web", "completed")), "and has reported nothing yet")
    r.open_gate("api")
    is_told(r, c, report(r, conv, "api", "completed", "looked into it"), "the first reports")
    is_told(r, c, report(r, conv, "web", "completed", "ran it"), "and so does the other")
    says(r, c, conv, "TELL web TELL api TELL web SAY thanks", "the other asks again, for an answer")
    told = until(lambda: heard(r, message(r, conv, "api", "SAY thanks")), 60)
    r.check(told, "which it gets as a message", tree(r, conv)["messages"])
    is_told(r, c, report(r, conv, "web", "completed", "thanks"), "and goes on with, before it reports")
    reports = [m for m in tree(r, conv)["messages"] if m["kind"] == "report"]
    r.check(all(m["to_id"] == conv for m in reports), "neither had a report of the other's", reports)
    r.must("acp_disconnect", {"connectionId": c})


def stopped_by_the_user(r):
    conv, c, _ = parent(r)
    says(r, c, conv, "START lint GATE never linted", "an agent is started")
    r.check(until(lambda: r.llm_log("never linted"), 60), "it is at work")
    r.must("stop_collab_agent", {"conversationId": number(r, conv, "lint")})
    run = came_to(r, conv, "lint", "stopped", secs=15)
    r.check(run and run["stopped_by"] == "user", "the user stops it", tree(r, conv)["runs"])
    notice = f"<codeg-notice {whose(r, conv, 'lint')}>\nThe user stopped it.\n</codeg-notice>"
    is_told(r, c, notice, "its conversation is told")
    says(r, c, conv, "TELL lint SAY at it again", "which writes to it")
    run = came_to(r, conv, "lint", "completed", 2)
    r.check(run and run["reply"] == "at it again", "and sets it going again", tree(r, conv)["runs"])
    is_told(r, c, report(r, conv, "lint", "completed", "at it again"), "with a report")
    r.must("acp_disconnect", {"connectionId": c})


def looked_up_and_stopped(r):
    """An agent looks up what it started, and stops it: that it knows."""
    conv, c, _ = parent(r)
    says(r, c, conv, "START job GATE never worked", "an agent is started")
    r.check(until(lambda: r.llm_log("never worked"), 60), "it is at work")
    says(r, c, conv, "LIST", "the agents are looked up")
    calls = json.dumps(r.items(c, "tool_call")[-1:], ensure_ascii=False)
    line = f"{number(r, conv, 'job')} · {titled('job')} · {r.agent} · running"
    r.check("Agents you started:" in calls and line in calls, "it is among them", calls[-600:])
    n = len(r.snap(c)["turns"]) + 1
    says(r, c, conv, "STOP job", "and stopped")
    run = came_to(r, conv, "job", "stopped", secs=15)
    r.check(run and run["stopped_by"] == "parent", "by the one that started it", tree(r, conv)["runs"])
    time.sleep(5)
    r.check(len(r.snap(c)["turns"]) == n, "which hears no more of it", r.snap(c)["turns"][n:])
    r.must("acp_disconnect", {"connectionId": c})


def with_options(r):
    """The model picked in a mention is the one the agent runs on."""
    conv, c, s = parent(r)
    kind = next((o["kind"] for o in s["config_options"] if o["id"] == "model"), {})
    offered = [*kind.get("options", []), *(x for group in kind.get("groups", []) for x in group["options"])]
    others = [x["value"] for x in offered if x["value"] != kind.get("current_value")]
    model = next((x for x in others if x.endswith("fake-2")), others[0] if others else None)
    if r.agent == "zcode" and not model:
        return  # It offers the one its provider was added with.
    if not r.check(model, "another model is offered", kind):
        return
    # As the provider calls it.
    called = re.split(r"[\\/]", model)[-1]
    named = f"model={quote(model, safe='')}"
    mention = f"[@Helper · Fake 2](codeg://agent/{r.agent}?{named})"
    says(r, c, conv, f"{mention}\nSTART picked SAY another model", "an agent is mentioned with a model")
    run = came_to(r, conv, "picked", "completed")
    r.check(run, "it is started", tree(r, conv))
    asked = {x["model"] for x in r.llm_log("another model")}
    r.check(asked == {called}, "and runs on that model", asked)
    asked = {x["model"] for x in r.llm_log("picked SAY another model")}
    r.check(asked == {"fake-1"}, "while its conversation stays on its own", asked)
    is_told(r, c, report(r, conv, "picked", "completed", "another model"), "its report arrives")
    r.must("acp_disconnect", {"connectionId": c})


def not_to_be_had(r):
    """A model that isn't offered: no agent is started, on another one either."""
    conv, c, _ = parent(r)
    says(r, c, conv, "START wrong ?model=no-such SAY anything", "an agent is asked for with a model there isn't")
    told = is_told(r, c, f'title="{titled("wrong")}">', "its conversation is told")
    r.check(told and "`no-such` is not available" in told[-1], "why", told and told[-1][-600:])
    r.check(not look(r, conv, "wrong")[0], "nothing is left of it", tree(r, conv)["agents"])
    r.check(not r.llm_log("anything"), "and no model was asked", r.llm_log("anything"))
    r.must("acp_disconnect", {"connectionId": c})


def after_quitting(r):
    cut_off(r, "quit", crash=False)


def after_a_crash(r):
    cut_off(r, "crash", crash=True)


def cut_off(r, name, crash):
    """Codeg goes while an agent works. After the start its conversation hears
    that it failed; nothing is done a second time, until it is asked for."""
    conv, c, _ = parent(r)
    says(r, c, conv, f"START {name} GATE never {name}", "an agent is started")
    r.check(until(lambda: r.llm_log(f"never {name}"), 60), "it is at work")
    mark = comes_back(r, crash)
    r.check(came_to(r, conv, name, "failed"), "after the start its work counts as failed", tree(r, conv)["runs"])
    told = until(lambda: heard(r, report(r, conv, name, "failed"), mark), 90)
    r.check(told, "its conversation is told, with nobody there", tree(r, conv)["messages"])
    again = [x for x in r.asked_since(mark) if x["kind"] == "GATE"]
    r.check(not again, "and the work isn't begun again", again)
    c = r.reopen(conv)
    r.settled(c, len(r.snap(c)["turns"]), 30)
    says(r, c, conv, f"TELL {name} SAY carried on", "it is asked to go on")
    run = came_to(r, conv, name, "completed", 2, 90)
    r.check(run and run["reply"] == "carried on", "and does", tree(r, conv)["runs"])
    is_told(r, c, report(r, conv, name, "completed", "carried on"), "with a report", mark)
    r.must("acp_disconnect", {"connectionId": c})


SUITES = {"agents": agents}

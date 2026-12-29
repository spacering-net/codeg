"""Conversations that go on by themselves after Codeg was gone, where that is
turned on. As in suites.py; with it turned off, see suites_restart.py.

The model gives the last order it finds once more: a reply that was cut off
begins again."""

import json
import signal
import time

from harness import alive, until
from host_os import KILL
from suites import offers_to_continue, play, running_task, turns_of
from suites_restart import AGENTS, comes_back  # noqa: F401  # who has it: the same

# What Codeg tells the agent begins with this (codeg-acp's
# sources/stops/continuation.rs).
TURN = "Codeg was restarted, and your last turn was cut off."
WORK = "Codeg was restarted, and background work of this conversation ended with it."


def restart_goes_on(r):
    r.setup()
    r.second = r.add_provider("second", "sk-two")
    r.must("set_continue_after_restart", {"enabled": True})
    scenes = [after_quitting, after_a_crash, asks_again, behind_a_turn, one_by_one, used_up_meanwhile]
    if r.agent == "claude_code":
        scenes.insert(2, outlived)
    play(r, scenes)


def told(r, c, text):
    """The messages of Codeg's own that begin with `text`."""
    return [i for i in r.items(c, "user_message") if text in json.dumps(i)]


def open_on(r, conv):
    """The connection the conversation is open on. Answers nothing."""
    return r.must("acp_connect", r.opening(conv, r.session_of(conv)), 120)


def goes_on(r, conv, mark, arg):
    """The conversation goes on with nobody there, with the order that was cut
    off; the connection it does so on."""
    asked = lambda: [x for x in r.asked_since(mark) if x["arg"] == arg]
    if not until(asked, 90):
        raise RuntimeError(f"it doesn't go on: {r.row(conv)}")
    c = open_on(r, conv)
    r.check(len(told(r, c, TURN)) == 1, "the turn that was cut off goes on by itself", r.items(c, "user_message"))
    row = r.row(conv)
    r.check(row["status"] == "in_progress" and not row.get("cut_off_at"), "and isn't offered any more", row)
    # Whatever went on a second time would have asked by then.
    time.sleep(8)
    r.check(len(asked()) == 1, "it does so once", asked())
    return c


def after_quitting(r):
    conv, stopped = r.new(), r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before quitting", "a conversation starts")
    d, _ = r.connect(stopped)
    n = r.streaming(d, stopped, total=61)
    r.must("acp_cancel", {"connectionId": d})
    r.settled(d, n, 15)
    r.streaming(c, conv, total=30)
    mark = comes_back(r, crash=False)
    c = goes_on(r, conv, mark, "30")
    end = r.settled(c, len(r.snap(c)["turns"]), 60)
    r.check(end and end["stop_reason"] == "end_turn", "the turn ends", end)
    again = [x for x in r.asked_since(mark) if x["arg"] == "61"]
    r.check(not again, "a turn the user stopped doesn't go on", again)
    r.turn(c, conv, "SAY afterwards", "the next message works")
    r.must("acp_disconnect", {"connectionId": c})


def after_a_crash(r):
    """One that Codeg crashes on twice is for the user to go on with."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.streaming(c, conv, total=62)
    mark = comes_back(r, crash=True)
    c = goes_on(r, conv, mark, "62")
    r.check(not r.snap(c)["turns"][-1].get("stop_reason"), "its turn runs", r.snap(c)["turns"][-1:])
    mark = comes_back(r, crash=True)
    time.sleep(15)
    r.check(not r.asked_since(mark), "after the second crash it doesn't go on by itself", r.asked_since(mark))
    c = offers_to_continue(r, conv, "after the second crash")
    r.must("acp_disconnect", {"connectionId": c})


def outlived(r):
    """After a crash Claude finishes the turn alone: nobody goes on beside it."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.streaming(c, conv, total=66)
    left = r.cli()
    r.server.kill()
    r.server.wait(10)
    r.start_server()
    mark = len(r.llm_log())
    time.sleep(12)
    r.check(alive(left), "Claude is still at work")
    r.check(not r.asked_since(mark), "the conversation doesn't go on beside it", r.asked_since(mark))
    r.check(r.row(conv).get("cut_off_at"), "it is offered", r.row(conv))
    r.signal(alive(left), KILL)


def asks_again(r):
    """An approval that was open is asked for again, and answered works."""
    conv = r.new()
    c, _ = r.connect(conv)
    out = r.root / "asked-again.txt"
    command = f"echo once >> {out.as_posix()}"
    asks = lambda: r.snap(c)["open_requests"]
    r.prompt(c, conv, "RUN " + command)
    r.check(until(asks, 30), "a command asks for approval", r.snap(c)["turns"])
    mark = comes_back(r, crash=False)
    c = goes_on(r, conv, mark, command[:80])
    request = until(asks, 30)
    if not r.check(request, "it asks once more", r.snap(c)["turns"][-1:]):
        return
    r.answer(c, request[0])
    end = r.settled(c, len(r.snap(c)["turns"]), 60)
    r.check(end and end["stop_reason"] == "end_turn", "the turn ends", end)
    ran = out.read_text().split() if out.exists() else []
    r.check(ran == ["once"], "the command ran once", ran)
    r.must("acp_disconnect", {"connectionId": c})


def behind_a_turn(r):
    """A sub-agent that is lost has its conversation go on. Whether a command is
    still wanted is for the user to say."""
    command, agent = r.new(), r.new()
    c, _ = r.connect(command)
    r.turn(c, command, "BG sleep 3137", "a turn leaves a command running", answering=True)
    d, _ = r.connect(agent)
    r.turn(d, agent, "AGENT SLOW 90", "another leaves an agent at work", answering=True)
    r.check(running_task(r, c, 5) and running_task(r, d, 5), "both show as running")
    named = until(lambda: all(r.row(x).get("background_work") for x in (command, agent)), 5)
    r.check(named, "and both rows name it", [r.row(command), r.row(agent)])
    mark = comes_back(r, crash=False)

    def dealt_with():
        """Codeg tells it, unless it has heard by itself what it lost and
        answered that: it answers Codeg's message with the same word."""
        by_itself = "noted" in json.dumps(r.items(d, "assistant_text"))
        return told(r, d, WORK) or ([True] if by_itself else [])

    taken = until(lambda: not r.row(agent).get("cut_off_at"), 30)
    r.check(taken, "the lost agent's conversation goes on by itself", r.row(agent))
    d = open_on(r, agent)
    until(dealt_with, 60)
    time.sleep(10)
    said = dealt_with()
    r.check(len(said) == 1, "its agent hears of it once", said)
    if said and said[0] is not True:
        r.check("\\n- " in json.dumps(said[0]), "and what it was", said)
    r.check(not r.row(agent).get("cut_off_at"), "nothing is offered there any more", r.row(agent))
    row = r.row(command)
    r.check(row.get("cut_off_at") and row.get("background_work"), "the lost command is only offered", row)
    again = [x for x in r.asked_since(mark) if x["arg"] == "sleep 3137"]
    r.check(not again, "and its agent told nothing", again)
    r.must("acp_disconnect", {"connectionId": d})


def one_by_one(r):
    """Two on one source don't go on at the same moment."""
    totals = {r.new(): total for total in (63, 64)}
    for conv, total in totals.items():
        c, _ = r.connect(conv)
        r.streaming(c, conv, total=total)
    # Looked at from the start: the first is taken up as soon as the agent is ready.
    mark = comes_back(r, crash=False, ready=False)
    # A conversation is taken up as its mark goes. When the model is asked says
    # less: the first may have to wait for its program to start.
    taken = {}

    def both_taken():
        for conv in totals:
            if conv not in taken and not r.row(conv).get("cut_off_at"):
                taken[conv] = time.time()
        return len(taken) == 2

    until(both_taken, 60)
    asked = lambda: {x["arg"] for x in r.asked_since(mark) if x["arg"] in ("63", "64")}
    both = until(lambda: len(asked()) == 2, 120)
    if r.check(both and len(taken) == 2, "both go on", [asked(), taken]):
        first, second = sorted(taken.values())
        # They are taken up 5 s apart.
        r.check(second - first >= 2, f"one after the other ({second - first:.1f}s)")
    for conv in totals:
        r.must("acp_disconnect", {"connectionId": open_on(r, conv)})


def used_up_meanwhile(r):
    """The source ran out while Codeg was gone: its card asks, as ever, and the
    conversation doesn't move by itself."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, "SAY before the limit", "a conversation before the limit")
    # A model that doesn't answer yet: the turn runs, and nobody knows.
    model = [r.started[0].pid]
    r.signal(model, signal.SIGSTOP)
    try:
        r.prompt(c, conv, "LIMIT sk-one")
        time.sleep(3)
        r.check(r.row(conv)["status"] == "in_progress", "a turn runs", r.row(conv))
        r.check(r.quit(30), "Codeg quits")
    finally:
        r.signal(model, signal.SIGCONT)
    r.start_server()
    r.wait_ready(r.source)
    stop = r.stopped(conv, secs=90)
    if not r.check(stop, "it goes on, and its source is used up", [r.row(conv), r.stop(conv)]):
        return
    r.check(stop["instance"] == r.source and stop["reason"] == "usage_limit", "the card says so", stop)
    r.check(r.runs_on(conv)["instance"] == r.source, "the conversation stays where it is", r.runs_on(conv))
    c = open_on(r, conv)
    mark = len(r.llm_log())
    r.answer_stop(conv, stop, {"type": "switch", "to": r.second})
    last = lambda: (r.snap(c)["turns"] or [{}])[-1]
    ended = lambda: r.asked_since(mark) and last().get("stop_reason") == "end_turn"
    if r.check(until(ended, 60), "an answer to the card has it go on", last()):
        # In its own session or in a new one that is told the conversation. An
        # agent may ask for a title, or whether it is there, before.
        asked = r.asked_since(mark)
        turns = turns_of(r)
        given = ["\n".join(text for _, text in turns[x["n"]]) for x in asked]
        knows = any("LIMIT sk-one" in text and TURN in text for text in given)
        keys = {x["key"] for x in asked}
        shown = [keys, [text[-300:] for text in given]]
        r.check(knows and keys == {"sk-two"}, "with the other key, and what it was asked", shown)
    r.must("acp_disconnect", {"connectionId": c})


SUITES = {"restart-on": restart_goes_on}

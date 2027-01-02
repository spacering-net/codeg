"""The questions an agent asks with Codeg's own tool, `ask_user_question`: no
driver asks them, and they wait as a card of the conversation all the same, also
when the call that asked is gone. As in suites.py."""

import json

from harness import until
from host_os import KILL
from suites import play
from suites_agents import heard

# Who has the suite. Claude Code, OpenCode and ZCode ask with a tool of their
# own, and get none of Codeg's.
AGENTS = ("codex",)
# In the user's own words: none of the options, which the call itself names.
ANSWER = "Straight on"


def questions(r):
    r.setup()
    play(r, [answered_on_its_card, answered_later, gone_with_its_turn])


def card(r, c, answered):
    """The question that waits. An agent may ask first whether it may use the
    tool."""

    def there():
        for request in r.snap(c)["open_requests"]:
            if request["type"] == "question":
                return request
            if request["request_id"] not in answered:
                answered.add(request["request_id"])
                r.answer(c, request)
        return None

    return until(there, 30)


def reply(r, c, asked):
    body = {
        "connectionId": c,
        "requestId": asked["request_id"],
        "answer": {
            "type": "answers",
            "answers": [{"question_id": asked["questions"][0]["id"], "labels": [ANSWER]}],
        },
    }
    outcome = r.must("conversation_request_respond", body)
    r.check(outcome == "applied", "which takes an answer", outcome)


def answered_on_its_card(r):
    conv = r.new()
    c, _ = r.connect(conv)
    n = len(r.snap(c)["turns"]) + 1
    r.prompt(c, conv, "ASK Which way?")
    asked = card(r, c, set())
    if not r.check(asked, "a question of Codeg's own tool is a card", r.snap(c)["items"][-2:]):
        return
    reply(r, c, asked)
    end = r.settled(c, n)
    r.check(end and end["stop_reason"] == "end_turn", "the turn goes on with it", end)
    calls = json.dumps(r.items(c, "tool_call"))
    r.check(ANSWER in calls, "the agent got it", calls[-600:])
    r.check(not r.snap(c)["open_requests"], "and the card is gone")
    r.must("acp_disconnect", {"connectionId": c})


def answered_later(r):
    """The call that asked breaks off, as one does that an agent waits for no
    longer: the question stays, and its answer comes as a message."""
    conv = r.new()
    c, _ = r.connect(conv)
    n = len(r.snap(c)["turns"]) + 1
    r.prompt(c, conv, "ASK Which way?")
    asked = card(r, c, set())
    if not r.check(asked, "a question waits", r.snap(c)["items"][-2:]):
        return
    r.signal([p for p, command in r.children().items() if "codeg-mcp" in command], KILL)
    end = r.settled(c, n)
    r.check(end and end["stop_reason"] == "end_turn", "the turn goes on without its answer", end)
    waiting = [x["request_id"] for x in r.snap(c)["open_requests"]]
    r.check(waiting == [asked["request_id"]], "and the card stays", waiting)
    reply(r, c, asked)
    end = r.settled(c, n + 1)
    r.check(end and end["stop_reason"] == "end_turn", "the answer starts a turn", r.snap(c)["turns"])
    told = heard(r, "<user-answer>")
    r.check(told and told[-1].count(ANSWER) == 1, "which has it, once", told[-1:])
    r.check(not r.snap(c)["open_requests"], "and the card is gone")
    r.must("acp_disconnect", {"connectionId": c})


def gone_with_its_turn(r):
    conv = r.new()
    c, _ = r.connect(conv)
    n = len(r.snap(c)["turns"]) + 1
    r.prompt(c, conv, "ASK Which way?")
    r.check(card(r, c, set()), "a question waits")
    r.must("acp_cancel", {"connectionId": c})
    end = r.settled(c, n, 15)
    r.check(end and end["stop_reason"] == "cancelled", "a stop ends its turn", end)
    r.check(until(lambda: not r.snap(c)["open_requests"], 5), "and takes its card away")
    r.turn(c, conv, "SAY after the card", "the next message works")
    r.must("acp_disconnect", {"connectionId": c})


SUITES = {"questions": questions}

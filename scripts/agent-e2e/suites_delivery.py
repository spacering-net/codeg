"""Messages whose answer got lost: the page asks what became of one, or sends it
again under the id it had. As in suites.py."""

import http.client
import json
import signal
import uuid
from concurrent.futures import ThreadPoolExecutor

from harness import alive, until
from host_os import KILL
from suites import play
from suites_restart import comes_back

# Who has the suite.
AGENTS = ("claude_code", "codex", "pi", "open_code", "zcode")


def delivery(r):
    r.setup()
    scenes = [
        never_arrived,
        twice_at_once,
        answer_lost,
        connection_of_before,
        quit_while_answering,
        killed_with_a_frozen_agent,
        killed_right_after,
    ]
    play(r, scenes)


def unheard(r, command, body):
    """Sends a request whose answer nobody will read; hangs up when the
    returned function is called."""
    connection = http.client.HTTPConnection("127.0.0.1", r.port)
    headers = {"Content-Type": "application/json", "Authorization": "Bearer e2e"}
    connection.request("POST", f"/api/{command}", json.dumps(body), headers)
    return connection.close


def send(r, message):
    """The answer to a message, as the page gets it: told that it is still being
    sent, it asks again."""

    def answer():
        said = r.must("acp_send_prompt", message)
        return None if said == {"sending": True} else said

    return until(answer, 60)


def went_out(conv):
    """The answer to a message that was sent."""
    return {"kind": "admitted", "conversationId": conv}


def known(r, message):
    """What Codeg says became of the message."""
    id = message["clientMessageId"]
    return r.must("acp_prompts_sent", {"ids": [id]})[id]


def talk(r, word):
    """A conversation with one turn, and the connection it is open on."""
    conv = r.new()
    c, _ = r.connect(conv)
    r.turn(c, conv, f"SAY {word}", "a conversation begins")
    return conv, c


def once(r, word, what):
    got = r.llm_log(word)
    r.check(len(got) == 1 and got[0]["times"] == 1, what, got)


def never_arrived(r):
    """The way broke off before Codeg had the message."""
    state = known(r, {"clientMessageId": str(uuid.uuid4())})
    r.check(state == "notSent", "a message that never arrived counts as not sent", state)


def twice_at_once(r):
    """The same message twice at the same time, and once more after its turn."""
    conv, c = talk(r, "before the two")
    n = len(r.snap(c)["turns"])
    message = r.message(c, conv, "SAY one of two")
    with ThreadPoolExecutor(2) as callers:
        both = list(callers.map(lambda _: send(r, message), range(2)))
    r.check(both == [went_out(conv)] * 2, "sent twice at once, both get the same answer", both)
    end = r.settled(c, n + 1)
    r.check(end and end["stop_reason"] == "end_turn", "the agent answers it", end)
    late = send(r, message)
    r.check(late == went_out(conv), "sent once more after that, the answer is the same", late)
    # A second one would be answered before this.
    r.turn(c, conv, "SAY behind the two", "the next message is answered")
    once(r, "one of two", "and the agent was given the first one once")
    r.must("acp_disconnect", {"connectionId": c})


def answer_lost(r):
    """The way breaks off before the answer is there; the page asks what became
    of the message, and sends it again."""
    conv, c = talk(r, "before the tunnel")
    n = len(r.snap(c)["turns"])
    message = r.message(c, conv, "SAY in the tunnel")

    def arrived():
        state = known(r, message)
        return None if state == "notSent" else state

    hang_up = unheard(r, "acp_send_prompt", message)
    state = until(arrived, 10)
    hang_up()
    r.check(state in ("sending", "sent"), f"with the answer lost, Codeg knows of the message ({state})", state)
    again = send(r, message)
    r.check(again == went_out(conv), "sent again, it is said to be out", again)
    end = r.settled(c, n + 1)
    r.check(end and end["stop_reason"] == "end_turn", "the agent answers it", end)
    r.check(known(r, message) == "sent", "and it counts as sent", known(r, message))
    r.turn(c, conv, "SAY behind the tunnel", "the next message is answered")
    once(r, "in the tunnel", "and the agent was given the first one once")
    r.must("acp_disconnect", {"connectionId": c})


def connection_of_before(r):
    """Codeg was started again: a message on the connection there was goes
    nowhere, and once it is sent on the new one it goes out once."""
    conv, c = talk(r, "before the restart")
    r.restart()
    r.wait_ready(r.source)
    message = r.message(c, conv, "SAY sent again")
    status, said = r.api("acp_send_prompt", message)
    refused = status != 200 and "connection not found" in json.dumps(said)
    r.check(refused, "a message on the connection of before is refused", [status, said])
    r.check(known(r, message) == "notSent", "it counts as not sent", known(r, message))
    r.check(not r.llm_log("sent again"), "and reaches nobody", r.llm_log("sent again"))
    c = r.reopen(conv)
    n = len(r.snap(c)["turns"])
    again = send(r, {**message, "connectionId": c})
    r.check(again == went_out(conv), "on the new one the same message goes out", again)
    end = r.settled(c, n + 1)
    r.check(end and end["stop_reason"] == "end_turn", "and is answered", end)
    once(r, "sent again", "once")
    r.must("acp_disconnect", {"connectionId": c})


def quit_while_answering(r):
    """Codeg quits while the agent answers, and starts again."""
    conv, c = talk(r, "before the end")
    message = r.message(c, conv, "SLOW 63")
    send(r, message)
    begun = until(lambda: "w2 " in json.dumps(r.items(c, "assistant_text")[-1:]), 60)
    r.check(begun, "the answer has begun", r.items(c, "assistant_text")[-1:])
    comes_back(r, crash=False)
    r.check(known(r, message) == "sent", "after the start the message counts as sent", known(r, message))
    c = r.reopen(conv)
    again = send(r, {**message, "connectionId": c})
    r.check(again == went_out(conv), "sent again, it is said to be out", again)
    r.turn(c, conv, "SAY past the end", "the next message is answered")
    once(r, "63", "and the agent was given the first one once")
    r.must("acp_disconnect", {"connectionId": c})


def killed_with(r, message, left):
    """`kill -9` on Codeg as soon as the message is handed to the agent, then on
    `left`, the agent's processes, and a new start; what is known of it."""
    hang_up = unheard(r, "acp_send_prompt", message)
    handed = until(lambda: known(r, message) == "sent", 30, step=0.01)
    r.server.kill()
    r.server.wait(10)
    hang_up()
    r.signal(alive(left), KILL)
    r.check(handed, "a message is handed over, and Codeg is killed")
    r.start_server()
    r.wait_ready(r.source)
    return known(r, message)


def killed_with_a_frozen_agent(r):
    """`kill -9` before the agent said that it has the message: whether it has
    can't be told, so only the user sends it again, as a message of its own."""
    conv, c = talk(r, "before the frost")
    message = r.message(c, conv, "SAY in the frost")
    left = r.cli()
    r.signal(left, signal.SIGSTOP)
    state = killed_with(r, message, left)
    r.check(state == "unknown", "after the start nobody knows whether the agent has it", state)
    # It may: the system wakes a frozen process whose parent is gone.
    had = len(r.llm_log("in the frost"))
    c = r.reopen(conv)
    again = send(r, {**message, "connectionId": c})
    r.check(again == {"unknown": True}, "sent again, that is the answer", again)
    r.turn(c, conv, "SAY past the frost", "the next message is answered")
    got = r.llm_log("in the frost")
    r.check(len(got) == had, "and the first one went out no second time", got)
    r.turn(c, conv, "SAY in the frost", "as a new message it is answered")
    got = r.llm_log("in the frost")
    r.check(len(got) == had + 1, "once", got)
    r.must("acp_disconnect", {"connectionId": c})


def killed_right_after(r):
    """`kill -9` right after the message was handed over: the agent may have said
    that it has it, or not. Either way it isn't given it twice."""
    conv, c = talk(r, "before the crash")
    message = r.message(c, conv, "SAY in the crash")
    state = killed_with(r, message, r.cli())
    answers = {"sent": went_out(conv), "unknown": {"unknown": True}}
    r.check(state in answers, f"after the start it counts as sent, or nobody knows ({state})", state)
    c = r.reopen(conv)
    again = send(r, {**message, "connectionId": c})
    r.check(again == answers.get(state), "sent again, that is the answer", again)
    r.turn(c, conv, "SAY past the crash", "the next message is answered")
    got = r.llm_log("in the crash")
    r.check(len(got) <= 1 and all(x["times"] == 1 for x in got), "and the agent wasn't given the first one twice", got)
    r.must("acp_disconnect", {"connectionId": c})


SUITES = {"delivery": delivery}

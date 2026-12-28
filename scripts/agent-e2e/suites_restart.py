"""What is offered after Codeg was gone, and that nothing goes on by itself: how
Codeg comes. With that turned on, see suites_restart_goes_on.py. As in
suites.py."""

import time

from harness import alive, until
from host_os import KILL
from suites import play, running_task

# Who has the suite: a command left running is a task of theirs.
AGENTS = ("claude_code", "codex", "open_code", "zcode")


def restart(r):
    r.setup()
    play(r, [offered_after_quitting, offered_after_a_crash])


def comes_back(r, crash, ready=True):
    """Codeg quits, or is killed with all it started, and starts again, until the
    agent is `ready`; how many requests had reached the model by then."""
    if crash:
        left = r.cli()
        r.server.kill()
        r.server.wait(10)
        r.signal(alive(left), KILL)
    else:
        r.check(r.quit(30), "Codeg quits")
    mark = len(r.llm_log())
    r.start_server()
    if ready:
        r.wait_ready(r.source)
    return mark


def offered_after_quitting(r):
    only_offered(r, crash=False)


def offered_after_a_crash(r):
    only_offered(r, crash=True)


def only_offered(r, crash):
    """As Codeg comes: what was cut off or lost is offered, and nothing goes on
    by itself."""
    cut, behind = r.new(), r.new()
    c, _ = r.connect(behind)
    r.turn(c, behind, "BG sleep 3135", "a turn leaves a command running", answering=True)
    r.check(running_task(r, c, 5), "it shows as running", r.items(c, "background_task"))
    named = until(lambda: r.row(behind).get("background_work"), 5)
    r.check(named, "its row names it", r.row(behind))
    d, _ = r.connect(cut)
    r.streaming(d, cut)
    mark = comes_back(r, crash)
    offered = until(lambda: r.row(cut).get("cut_off_at"), 10)
    r.check(offered, "the turn that was cut off is offered", r.row(cut))
    r.check(r.row(behind).get("background_work"), "and what was lost is named", r.row(behind))
    # Whatever went on by itself would have asked by then.
    time.sleep(12)
    r.check(not r.asked_since(mark), "nothing goes on by itself", r.asked_since(mark))
    r.check(r.row(cut).get("cut_off_at"), "it is still offered", r.row(cut))


SUITES = {"restart": restart}

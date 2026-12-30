"""A job Claude Code scheduled, which its process runs by itself: once nobody
looks at the conversation any more, the process stays until then. As in
suites.py."""

from harness import until
from suites import play

# Who has the suite.
AGENTS = ("claude_code",)
# For how many seconds an agent is left alone here before Codeg ends it, for
# which it looks once a minute.
ALONE = 20


def scheduled(r):
    env = r.env
    r.env = lambda: {**env(), "CODEG_ACP_IDLE_TIMEOUT_SECS": str(ALONE)}
    r.setup()
    play(r, [kept_for_its_job])


def kept_for_its_job(r):
    later, idle = r.new(), r.new()
    c, _ = r.connect(later)
    r.turn(c, later, "LATER 3 SAY time is up", "a turn leaves a job for later", answering=True)
    d, _ = r.connect(idle)
    r.turn(d, idle, "SAY that is all", "another leaves nothing")
    ended = lambda connection: r.must("acp_get_session_snapshot", {"connectionId": connection}) is None
    r.check(until(lambda: ended(d), ALONE + 60 + 20), "an agent left alone ends")
    if not r.check(not ended(c), "but not one with a job to come"):
        return
    said = lambda: [i.get("text") for i in r.items(c, "assistant_text")]
    r.check(until(lambda: "time is up" in said(), 180), "which runs in its time", said())
    r.must("acp_disconnect", {"connectionId": c})


SUITES = {"scheduled": scheduled}

"""Signing in with Codeg, from adding the login to its line in the list. Nobody can
sign in to a real account here, so the two CLIs are stand-ins that say and write
what the real ones do. As in suites.py."""

import json
import time

from harness import until
from suites import play

# They need no agent of the run's own; it is there for the server to start with.
AGENTS = ("claude_code",)

# GitHub Copilot: a page and a code in the terminal. It writes its login once it is
# let to, and runs on.
COPILOT = """#!/bin/sh
case "$1" in
--version) echo "1.0.200" ;;
login)
  echo "To authenticate, visit https://github.com/login/device and enter code AB12-CD34."
  while [ ! -f "$HOME/copilot-goes-on" ]; do sleep 0.2; done
  mkdir -p "$COPILOT_HOME"
  echo '{"lastLoggedInUser": {"host": "https://github.com", "login": "octo"}}' > "$COPILOT_HOME/config.json"
  sleep 600 ;;
esac
"""
# Antigravity: a link, and one code for it.
AGY = """#!/bin/sh
case "$1" in
--version) echo "1.6.7" ;;
acp)
  [ "$2" = --login ] || exit 1
  echo "  https://accounts.google.com/o/oauth2/auth?client_id=fixture&n=$$"
  read -r code
  [ "$code" = good ] || { echo "couldn't log in: invalid code" >&2; exit 1; }
  mkdir -p "$4/antigravity-cli"
  echo '{"token": {"refresh_token": "t"}, "id_token_email": "me@example.com"}' \\
    > "$4/antigravity-cli/antigravity-oauth-token" ;;
esac
"""


def sign_in(r):
    for name, script in (("copilot", COPILOT), ("agy", AGY)):
        path = r.root / "bin" / name
        path.write_text(script)
        path.chmod(0o755)
    r.setup()
    for kind in ("copilot", "antigravity"):
        r.must("agent_readiness_apply_fix", {"instance": kind, "fix": "enable"})
    play(r, [in_a_terminal, with_a_code, given_up, cut_off])


def flow_of(r, id):
    return r.must("agent_auth_flow", {"instance": id}) or {}


def reaches(r, id, phase, secs=30):
    return until(lambda: (now := flow_of(r, id)).get("phase") == phase and now, secs)


def sources(r, kind):
    return r.must("sources_list", {"kind": kind})[0]


def on_its_way(r, kind):
    return [x["id"] for x in sources(r, kind).get("signing_in", [])]


def in_a_terminal(r):
    """What the terminal shows is a page and a code; the login ends the sign-in
    though the command runs on."""
    login = {"input": {"kind": "copilot", "homeDir": str(r.root / "copilot")}}
    added = r.must("source_add_login", login)
    id = added["id"]
    shown = lambda: (flow_of(r, id).get("interaction") or {}).get("user_code")
    r.check(until(shown, 30) == "AB12-CD34", "the terminal's code is shown beside it", flow_of(r, id))
    page = flow_of(r, id)["interaction"].get("url")
    r.check(page == "https://github.com/login/device", "and its page", page)

    # The page is reloaded, or somebody adds it again: it is the same sign-in.
    again = r.must("source_add_login", login)
    r.check((again["id"], again["flow"]["id"]) == (id, added["flow"]["id"]), "another page joins it", again)
    r.check(on_its_way(r, "copilot") == [id], "it has one line in the list", on_its_way(r, "copilot"))
    (r.home / "copilot-goes-on").touch()
    began = time.time()
    r.check(reaches(r, id, "succeeded"), "the login ends it, though the command runs on", flow_of(r, id))
    r.say("after", f"{time.time() - began:.1f}s")
    now = sources(r, "copilot")
    listed = next((x for x in now["sources"] if x["id"] == id), {})
    r.check(listed.get("account") == "octo", "it is in the list, with its account", now)
    r.check(listed.get("folder", {}).get("place") == "chosen", "and its folder", listed)
    r.check(not now.get("signing_in"), "and no longer on its way", now)
    left = lambda: [c for c in r.children().values() if "sleep 600" in c]
    r.check(until(lambda: not left(), 15), "and its terminal is closed", left())


def with_a_code(r):
    """Antigravity's link takes one code: after a wrong one there is another."""
    login = {"input": {"kind": "antigravity", "accountMode": "separate_folder"}}
    added = r.must("source_add_login", login)
    id, flow = added["id"], added["flow"]["id"]
    first = reaches(r, id, "waiting")
    if not r.check(first and first["interaction"]["type"] == "paste_code", "there is a link", flow_of(r, id)):
        return
    late, _ = r.api("agent_auth_submit_code", {"instance": id, "flow": flow - 1, "code": "good"})
    r.check(late != 200, "a page from before can't hand over a code", late)
    status, why = r.api("agent_auth_submit_code", {"instance": id, "flow": flow, "code": "bad"})
    r.check(status != 200 and "invalid code" in json.dumps(why), "a wrong code says why", why)
    second = reaches(r, id, "waiting")
    r.check(second and second["interaction"] != first["interaction"], "and there is another link", second)
    r.must("agent_auth_submit_code", {"instance": id, "flow": flow, "code": "good"})
    r.check(reaches(r, id, "succeeded"), "the right one signs in", flow_of(r, id))
    listed = next((x for x in sources(r, "antigravity")["sources"] if x["id"] == id), {})
    r.check(listed.get("account") == "me@example.com", "with its account", listed)
    auth = lambda: next((x["auth"] for x in r.must("agent_readiness_list") if x["instance"] == id), None)
    r.check(until(lambda: auth() == "signed_in", 20), "and it is known to be signed in", auth())

    r.must("agent_auth_sign_out", {"instance": id})
    token = r.root / "data/agent-homes" / id / "antigravity-cli/antigravity-oauth-token"
    r.check(not token.exists() and until(lambda: auth() == "signed_out", 20), "signed out, it isn't", auth())


def given_up(r):
    added = r.must("source_add_login", {"input": {"kind": "antigravity", "accountMode": "separate_folder"}})
    id = added["id"]
    reaches(r, id, "waiting")
    r.must("agent_auth_cancel", {"instance": id, "flow": added["flow"]["id"]})
    gone = lambda: not (r.root / "data/agent-homes" / id).exists() and not on_its_way(r, "antigravity")
    r.check(until(gone, 20), "cancelled, nothing is left of it", on_its_way(r, "antigravity"))


def cut_off(r):
    id = r.must("source_add_login", {"input": {"kind": "antigravity", "accountMode": "separate_folder"}})["id"]
    reaches(r, id, "waiting")
    r.restart()
    gone = lambda: not (r.root / "data/agent-homes" / id).exists()
    r.check(until(gone, 30), "nor when Codeg quit in the middle of it")
    r.check(not on_its_way(r, "antigravity"), "  and it has no line", on_its_way(r, "antigravity"))


SUITES = {"sign-in": sign_in}

"""Agents on a model provider of Codeg's, beside settings of the user's own. As
in suites.py; the agents in OWN have these scenes and no others."""

import json

from harness import PROTOCOL
from suites import move, only, reaches, until

OWN_KEY, OWN_MODEL = "sk-own", "own-1"
# Where the requests of each format go.
PATH = {
    "anthropic_messages": "/v1/messages",
    "openai_chat": "/v1/chat/completions",
    "openai_responses": "/v1/responses",
}


# The settings a user of each agent has: a provider of his own, over Chat
# Completions (Grok's over Messages), with OWN_KEY and OWN_MODEL. {file: text}


def kimi_code(r):
    config = f"""default_model = "mine"

[providers.mine]
type = "openai"
base_url = "http://127.0.0.1:{r.llm}/v1"
api_key = "{OWN_KEY}"

[models.mine]
provider = "mine"
model = "{OWN_MODEL}"
max_context_size = 128000
"""
    return {r.home / ".kimi-code/config.toml": config}


def cline(r):
    # Whatever Cline doesn't expect in them makes it take the files for empty.
    id = "openai-compatible"
    goes = {"baseUrl": f"http://127.0.0.1:{r.llm}/v1", "protocol": "openai-chat", "client": id}
    settings = {"provider": id, "apiKey": OWN_KEY, "model": OWN_MODEL, **goes}
    entry = {"settings": settings, "updatedAt": "2026-01-01T00:00:00.000Z", "tokenSource": "manual"}
    about = {"name": "Mine", "defaultModelId": OWN_MODEL, "capabilities": ["tools"], **goes}
    model = {"id": OWN_MODEL, "name": "Own 1", "contextWindow": 128000, "capabilities": ["streaming", "tools"]}
    folder = r.home / ".cline/data/settings"
    providers = {"version": 1, "modes": {}, "lastUsedProvider": id, "providers": {id: entry}}
    models = {"version": 1, "providers": {id: {"provider": about, "models": {OWN_MODEL: model}}}}
    return {folder / "providers.json": json.dumps(providers), folder / "models.json": json.dumps(models)}


def grok(r):
    # The models xAI has for everyone are left out: without them Grok gives a
    # conversation the one model there is when it knows its last one no more.
    config = f"""[models]
default = "{OWN_MODEL}"
session_summary = "{OWN_MODEL}"
web_search = "{OWN_MODEL}"
allowed_models = ["{OWN_MODEL}"]

[model.{OWN_MODEL}]
model = "{OWN_MODEL}"
base_url = "http://127.0.0.1:{r.llm}/v1"
api_key = "{OWN_KEY}"
api_backend = "messages"
context_window = 128000
"""
    return {r.home / ".grok/config.toml": config}


def copilot(r):
    mine = {"name": "mine", "type": "openai", "baseUrl": f"http://127.0.0.1:{r.llm}/v1", "apiKey": OWN_KEY}
    config = {"providers": [mine], "models": [{"id": OWN_MODEL, "provider": "mine"}]}
    return {r.home / ".copilot/providers.json": json.dumps(config)}


OWN = {"kimi_code": kimi_code, "cline": cline, "grok": grok, "copilot": copilot}


def answers(r, c, conv, word, source, what, before=0):
    """A turn that goes to `source`: with its key, to its address, for its
    model, with `before` messages or more."""
    reaches(r, c, conv, word, r.keys[source], what, before)
    wants = r.goes[source]
    asked = [(x["path"].split("?")[0], x["model"]) for x in r.llm_log(word)]
    r.check(asked and set(asked) == {wants}, "  at {} for {}".format(*wants), asked)


def files_with(r, keys):
    """The files of the agent, and Codeg's for it, that hold one of `keys`."""
    found = []
    for path in [*r.home.rglob("*"), *(r.root / "data/agent-homes").rglob("*")]:
        try:
            text = path.read_bytes() if path.is_file() else b""
        except OSError:  # gone since
            continue
        if any(key.encode() in text for key in keys):
            found.append(str(path))
    return found


def provider(r):
    """A conversation goes from the user's own settings to a provider of
    Codeg's, on to another one, and back. Copilot's starts on Codeg's: what it
    does on his own without an account isn't known."""
    settings = OWN[r.agent](r)
    for path, text in settings.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    r.setup()
    mine, first = r.agent, r.source
    r.keys[mine] = OWN_KEY
    second = r.add_provider("second", "sk-two", path="/second", model="fake-2")
    path = PATH[PROTOCOL[r.agent]]
    r.goes = {
        mine: (PATH["anthropic_messages" if r.agent == "grok" else "openai_chat"], OWN_MODEL),
        first: (path, "fake-1"),
        second: ("/second" + path, "fake-2"),
    }

    at_home = r.agent != "copilot"
    conv = r.new(agentInstance=mine if at_home else first)
    c, _ = r.connect(conv)
    if at_home:
        answers(r, c, conv, "at home", mine, "a conversation runs on the user's own settings")
    # The agent may have put them in order itself.
    before = {path: path.read_bytes() for path in settings}

    left, old = len(r.llm_log()), 2 if at_home else 0
    if at_home:
        move(r, conv, first, c)
    answers(r, c, conv, "through codeg", first, "it goes on with a provider of Codeg's", old + 1)
    r.change_key("fake", "sk-new", first)
    mark = len(r.llm_log())
    answers(r, c, conv, "the new key", first, "the next message has the provider's new key", old + 3)
    only(r, mark, first, "and nothing the old one")
    move(r, conv, second, c)
    answers(r, c, conv, "elsewhere", second, "it goes on with another provider", old + 5)
    c = r.reopen(conv, c)
    answers(r, c, conv, "opened again", second, "and is there when it is reopened", old + 7)

    other = r.new(agentInstance=first)
    d, _ = r.connect(other)
    answers(r, d, other, "beside", first, "a new conversation runs on the first one meanwhile")
    r.must("acp_disconnect", {"connectionId": d})
    keys = {x["key"] for x in r.asked_since(left)}
    r.check(keys == {"sk-one", "sk-new", "sk-two"}, "nothing went out with the user's own key", keys)
    after = {path: path.read_bytes() if path.exists() else None for path in settings}
    r.check(after == before, "his settings are as they were", after)
    held = files_with(r, keys)
    r.check(not held, "and no file has a provider's key", held)

    if at_home:
        move(r, conv, mine, c)
        answers(r, c, conv, "home again", mine, "it goes back to the user's own settings, and their model", 11)
    r.must("acp_disconnect", {"connectionId": c})
    if r.agent == "grok":
        second_thoughts(r, first)


def second_thoughts(r, source):
    """A message during a turn, an earlier one edited, and a fork after an
    earlier reply."""
    conv = r.new(agentInstance=source)
    c, _ = r.connect(conv)
    n = r.streaming(c, conv, total=8)
    status, said = r.api("submit_session_feedback", {"connectionId": c, "text": "SAY by the way"})
    r.check(status == 200 and said.get("kind") == "submitted", "a message goes into the running turn", said)
    end = r.settled(c, n)
    r.check(end and end["stop_reason"] == "end_turn", "which goes on to its end", end)
    r.check(until(lambda: "by the way" in shown(r, c, "assistant_text"), 20), "  and answers it", r.snap(c)["items"])
    asked = r.llm_log("by the way")
    r.check(len(asked) == 1, "  once", asked)

    r.turn(c, conv, "SAY second", "a turn completes")
    r.turn(c, conv, "SAY third", "and another one")
    edited = next(i for i in r.items(c, "user_message") if "SAY second" in json.dumps(i))
    n = len(r.snap(c)["turns"]) - 1
    r.prompt(c, conv, "SAY instead", rewind={"itemId": edited["id"], "text": "SAY second"})
    end = until(lambda: "instead" in shown(r, c, "assistant_text") and r.settled(c, n), 60)
    r.check(end, "a message sent earlier is edited", r.snap(c)["turns"])
    r.check("third" not in shown(r, c, "user_message"), "  what came after it is gone")
    r.check(context(r, "instead") < context(r, "third"), "  for the model too", context(r, "instead"))

    first = r.snap(c)["turns"][0]["turn_id"]
    body = {"connectionId": c, "conversationId": conv, "folderId": r.folder, "forkFromTurnId": first}
    forked = r.must("acp_fork", body, 120)
    r.check(forked["forkedSessionId"] != forked["originalSessionId"], "a fork is a session of its own", forked)
    r.turn(c, conv, "SAY branch", "it goes on")
    r.check("instead" not in shown(r, c, "user_message"), "  after the reply it was made at")
    kept = forked["siblingConversationId"]
    d = r.reopen(kept)
    r.turn(d, kept, "SAY trunk", "and so does the one it comes from")
    r.check(context(r, "branch") < context(r, "trunk"), "  with all it had", context(r, "trunk"))
    for x in (c, d):
        r.must("acp_disconnect", {"connectionId": x})


def shown(r, c, kind):
    return json.dumps(r.items(c, kind))


def context(r, word):
    """How many messages the model had with this one."""
    return r.llm_log(word)[-1]["messages"]


SUITES = {"provider": provider}

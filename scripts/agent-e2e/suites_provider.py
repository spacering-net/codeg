"""Agents on a model provider of Codeg's, beside settings of the user's own. As
in suites.py; the agents in OWN have these scenes and no others."""

import json

from harness import PROTOCOL
from suites import move, only, reaches

OWN_KEY, OWN_MODEL = "sk-own", "own-1"
# Where the requests of each format go.
PATH = {
    "anthropic_messages": "/v1/messages",
    "openai_chat": "/v1/chat/completions",
    "openai_responses": "/v1/responses",
}


# The settings a user of each agent has: a provider of his own, over Chat
# Completions, with OWN_KEY and OWN_MODEL. {file: text}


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


OWN = {"kimi_code": kimi_code, "cline": cline}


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
    Codeg's, on to another one, and back."""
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
        mine: (PATH["openai_chat"], OWN_MODEL),
        first: (path, "fake-1"),
        second: ("/second" + path, "fake-2"),
    }

    conv = r.new(agentInstance=mine)
    c, _ = r.connect(conv)
    answers(r, c, conv, "at home", mine, "a conversation runs on the user's own settings")
    # The agent may have put them in order itself.
    before = {path: path.read_bytes() for path in settings}

    left = len(r.llm_log())
    move(r, conv, first, c)
    answers(r, c, conv, "through codeg", first, "it goes on with a provider of Codeg's", 3)
    r.change_key("fake", "sk-new", first)
    mark = len(r.llm_log())
    answers(r, c, conv, "the new key", first, "the next message has the provider's new key", 5)
    only(r, mark, first, "and nothing the old one")
    move(r, conv, second, c)
    answers(r, c, conv, "elsewhere", second, "it goes on with another provider", 7)
    c = r.reopen(conv, c)
    answers(r, c, conv, "opened again", second, "and is there when it is reopened", 9)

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

    move(r, conv, mine, c)
    answers(r, c, conv, "home again", mine, "it goes back to the user's own settings, and their model", 11)
    r.must("acp_disconnect", {"connectionId": c})


SUITES = {"provider": provider}

# Agents, end to end

Runs a built `codeg-server` against the official Claude Code, Codex, Pi,
OpenCode, Kimi Code, Cline, Grok and GitHub Copilot CLIs, the way a user does:
it opens conversations, answers approvals, stops, reopens, switches between
logins and providers, freezes and kills things. The unit tests replay recorded
frames; this is what shows that a CLI release still behaves like its recording.
Kimi Code, Cline, Grok and GitHub Copilot only run on a model provider here
(`provider`).

- **No accounts.** The model is `fake_llm.py`, a local server that answers the
  way the last message says (`SAY …`, `RUN …`, `SLOW`, `FAIL 400`, …). It
  writes down with which key each request came, so a check can tell which
  source it went out on.
- **No network.** The CLIs are downloaded first. During a run every proxy
  variable points at a dead port, and only `127.0.0.1` is let through.
- **Nothing of yours.** Each run has its own `HOME`, data folder and
  workspace under `--work`, removed when the same run starts again.

```sh
cd src-tauri
cargo build -p codeg-mcp
cargo build --no-default-features --features server-bin --bin codeg-server
cd ..
python3 -I scripts/agent-e2e/run.py --server src-tauri/target/debug \
  --work /path/to/scratch            # everything
  # --agent codex --suite trouble    one agent, one suite
  # --cli latest | 2.1.358 | FOLDER  which CLI; default: the version Codeg installs
```

Needs macOS or Linux, Python 3.9 or newer, Node (24.15 for Kimi Code) and npm.

On Windows it runs a part, for Claude Code, Codex and Pi: `basics`, and of
`trouble` quitting, `kill -9` and, with Codex, a command left running. It
needs Git for Windows, and a machine that can be thrown away: Codeg and some
of the CLIs find the account's own home there, whatever the environment says.
What differs between the systems, the longer time limits too, is in
`host_os.py`.

| Suite | What it goes through |
|---|---|
| `basics` | a first turn, an approval, Stop, a refused request, live against saved history, reopening, a killed CLI, quitting mid-turn; what a webhook hears, and the list shows, of a finished, a refused and a killed turn |
| `accounts` | switching a conversation to another key in the same folder, to a login in a folder of its own (with Codex, whose logins only talk to OpenAI, to a provider at another address), and back; usage of both; a Codex login that shares the history; the switch at a usage limit; OpenCode's own settings, which name another provider or keep Codeg's away |
| `sources` | which source a new conversation takes; another service left in the agent's own settings; a source picked for the next message; a new key of its provider in an open conversation, and a key that is refused; a source that is used up: the card and its answers, a source picked in the menu instead, two answers at once, one answer for two conversations, waiting over a restart; every source removed. For Pi: a provider of Codeg's, one of Pi's own and one that is gone, a fork. For Pi and OpenCode: a commit message |
| `trouble` | a frozen CLI, a frozen Codex server two conversations share, commands and agents left running, the turn an agent's or a command's end starts, a conversation deleted while its agent works, a usage limit that resets, a session that is gone, quitting and `kill -9` in the middle of a turn, quitting with a command left running, and going on after it. With OpenCode also a command its agent left running, an edited message with and without the files, a fork from an earlier turn, a goal that another conversation pauses, and the first start with the copy Codeg downloaded while it ran it over ACP |
| `provider` | Kimi Code, Cline, Grok and GitHub Copilot alone: a conversation on settings of the user's own goes to a model provider of Codeg's, takes its new key, goes on to a second provider, is reopened there and goes back; each request with the key, the address and the model of its source, and the user's settings as they were. Copilot's starts on the provider and stays with Codeg's. With Grok also a message during a turn, an edited one and a fork after an earlier reply |

Every run also fails when the server's log names a kind of frame or request
Codeg doesn't know ("sent something this version of Codeg doesn't know"): show
it, or add it to what the driver knows and has nothing to show for.

## In CI

`.github/workflows/agent-e2e.yml` runs it on Linux and macOS when the drivers
or the sources change, with the versions Codeg installs, and every day with the
newest releases, then on Windows too. A red daily run means a new CLI release breaks something: fix
the driver, or mark the version broken in the compatibility manifest
(`scripts/agent-schema-diff/README.md`).

**Raise a `tested` version in the manifest, or the one of Kimi Code, Cline, Grok
or GitHub Copilot in their catalog entry, only to one this has passed with**
(`--cli <version>`).

## When it fails

Each check prints `ok` or `FAIL` with what it saw. `<work>/run/<agent>-<suite>/logs`
has the server's log, what reached the model (`llm.jsonl`) and the last request
in full (`llm.jsonl.body`); CI uploads them.

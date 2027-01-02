# Agents, end to end

Runs a built `codeg-server` against the official Claude Code, Codex, Pi,
OpenCode, Kimi Code, Cline, Grok and GitHub Copilot CLIs and the server in the
ZCode app, the way a user does: it opens conversations, answers approvals,
stops, reopens, switches between logins, providers and agents, freezes and
kills things. The unit tests replay recorded frames; this is what shows that a
CLI release still behaves like its recording. Kimi Code, Cline, Grok and GitHub
Copilot only run on a model provider here (`provider`).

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

Needs macOS or Linux, Python 3.9 or newer, Node (24.15 for Kimi Code, which
Claude Code's `switch` takes along) and npm.

ZCode is an app, which Codeg finds and doesn't install. Its package is
downloaded from ZCode's own update server (some 300 MB) and unpacked under
`--work`, on Linux with `dpkg-deb`; the app itself is never started, and one
installed on this computer isn't touched. By default it is the oldest version
Codeg takes. What needs an account of Z.ai's or BigModel's isn't checked here:
signing in, their plans and limits.

An agent's suites run one after the other, side by side with those of other
agents. The last eleven below don't wait for their agent's: each runs as soon as
there is room.

On Windows it runs a part, for Claude Code, Codex, Pi and OpenCode: `basics`,
`keep`, and of `trouble` quitting, `kill -9` and, with Codex and OpenCode, a
command left running. It needs Git for Windows, and a machine that can be thrown away:
Codeg and some of the CLIs find the account's own home there, whatever the
environment says.
What differs between the systems, the longer time limits too, is in
`host_os.py`.

| Suite | What it goes through |
|---|---|
| `basics` | a first turn, an approval, Stop, a refused request, live against saved history, reopening, a killed CLI, quitting mid-turn; what a webhook hears, and the list shows, of a finished, a refused and a killed turn |
| `accounts` | switching a conversation to another key in the same folder, to a login in a folder of its own (with Codex, whose logins only talk to OpenAI, to a provider at another address), and back: which session it goes on in each time, and what it is told of the rest; with Codex, a provider that can't read the session, several times there and back, and between a provider and Codex's own settings on its built-in one; usage of both; a Codex login that shares the history; a Codex and a Pi sign-in begun in a folder Codeg makes, and given up; the switch at a usage limit; OpenCode's own settings, which name another provider or keep Codeg's away; the provider added in ZCode's app |
| `sources` | which source a new conversation takes; another service left in the agent's own settings; with Codex, a model and an approval policy of the user's own; with Claude Code and Codex, suggestions of the next message turned off, and a removal asked about with everything let through, then allowed by Codeg; a source picked for the next message; a new key of its provider in an open conversation, and a key that is refused; a source that is used up: the card and its answers, a source picked in the menu instead, two answers at once, one answer for two conversations, waiting over a restart; every source removed. With Claude Code also an account without credit. For Pi: a provider of Codeg's, one of Pi's own and one that is gone, a fork. For Pi, OpenCode and ZCode: a commit message |
| `search` | what was said is found within seconds, and where it stands on the connection and in the history; not once it was rewound, nor what a command printed; turned off and on; with the agent's own record deleted |
| `trouble` | a frozen CLI, a frozen Codex server two conversations share, commands and agents left running, the turn an agent's or a command's end starts, what an agent of a background agent asks (Claude Code), a conversation deleted while its agent works, a usage limit that resets, a session that is gone, quitting and `kill -9` in the middle of a turn, quitting with a command left running, and going on after it. With Claude Code also a folder that isn't trusted. With Pi also Stop while an extension waits for an answer. With OpenCode also a command its agent left running, an agent that waits for its own command, an edited message with and without the files, a fork from an earlier turn, a conversation with nothing but a command, a goal that another conversation pauses, and the first start with the copy Codeg downloaded while it ran it over ACP. With ZCode also an edited message and a fork, a message during a turn, a goal that is stopped and resumed, and a first message that waits for a hook |
| `provider` | Kimi Code, Cline, Grok and GitHub Copilot alone: a conversation on settings of the user's own goes to a model provider of Codeg's, takes its new key, goes on to a second provider, is reopened there and goes back; each request with the key, the address and the model of its source, and the user's settings as they were. Copilot's starts on the provider and stays with Codeg's. With Grok also a message during a turn, an edited one and a fork after an earlier reply |
| `switch` | another agent in the middle of a conversation, with several agents in one home. From Claude Code: to Codex, back and there again, with all of it found by the search, to OpenCode; picked during a turn, taken back, kept over a restart; a command left running; `kill -9` before and after the new agent has the message, and while nobody knows whether it has (Kimi Code), with both answers; a client that knew the old connection, one that went away; a usage limit beside a pick, and one answered with another agent; a fork, then both back; full access and asking first. From Codex: to Claude Code, back and there again, to Pi; an agent that doesn't start. From ZCode: to Claude Code, back and there again; a command left running; a fork, then both back; full access and asking first |
| `agents` | Claude Code, Codex, OpenCode and ZCode, each with agents of its own kind started with Codeg's tools: what one says last comes back as a report and starts a turn, or goes into the one that runs; asked again, it knows what it did; it writes to the one that started it; two that ask each other, with their answers and one report each to the one that started them; the user stops one, or the one that started it does; a mention with a model picked in it, and a model there isn't; quitting and `kill -9` while one works, and going on after it. With Claude Code and OpenCode also the process of the conversation killed meanwhile |
| `commands` | Claude Code alone, what Codeg answers in its place: `/status`; `/plugin` with a marketplace in a folder, on a login in a folder of its own, and stopped while it fetches; a plugin installed from the page beside an idle and a busy conversation |
| `keep` | keeping the whole conversation on a source with a folder of its own. Claude Code and Pi: there, back and there again, in one session with every message once, for the model, the page, the history, the search and the usage, and the first copy as it was; with nobody having it open; picked for the next message; a copy that something was added to meanwhile, which stays; with Claude Code also a file put back after it. Codex, whose logins only talk to OpenAI, without Codeg: its rollouts in another home are all of a thread, a fork's with the one it was forked from, and one brought up to date in the home that knows it |
| `restart` | Claude Code, Codex, OpenCode and ZCode: a turn that was cut off and a command that was lost, by quitting and by `kill -9`, are offered, and nothing goes on by itself |
| `restart-on` | the same agents with "go on after a restart" turned on: a turn that quitting or `kill -9` cut off, an open approval, a lost sub-agent go on once and by themselves, two on one source one after the other; one whose source is used up shows its card |
| `delivery` | Claude Code, Codex, Pi, OpenCode and ZCode: a message whose answer got lost is asked about and sent again, and goes out once: one that never arrived, one sent twice at once and again later, one whose sender hung up, one on a connection from before a restart, one Codeg quit in the answer to, one it was killed with (`kill -9`), with the agent frozen and not |
| `scheduled` | Claude Code alone: a job it scheduled runs with nobody looking at the conversation, while an agent with none to come is ended |
| `sign-in` | with stand-ins for GitHub Copilot and Antigravity, as nobody can sign in here: a page and a code that a terminal shows, joined by a second page, and done by the login that comes while the command runs on; a link that takes one code, a wrong one and a page from before; signing out; given up, and cut off by a restart |
| `questions` | Codex alone (Claude Code, OpenCode and ZCode ask with a tool of their own): a question asked with Codeg's is a card of the conversation, whose answer reaches the agent, and a stop takes it away; with the call broken off the card stays, and the answer comes as a message |

Every run also fails when the server's log names a kind of frame or request
Codeg doesn't know ("sent something this version of Codeg doesn't know"): show
it, or add it to what the driver knows and has nothing to show for.

## In CI

`.github/workflows/agent-e2e.yml` runs it on Linux and macOS when the drivers
or the sources change, with the versions Codeg installs, and every day with the
newest releases, then on Windows too. A red daily run means a new CLI release breaks something: fix
the driver, or mark the version broken in the compatibility manifest
(`scripts/agent-schema-diff/README.md`). ZCode's app updates itself, so there
only the first one helps.

**Raise a `tested` version in the manifest, or the one of Kimi Code, Cline, Grok
or GitHub Copilot in their catalog entry, only to one this has passed with**
(`--cli <version>`). The same goes for ZCode's `floor_app_version`.

## When it fails

Each check prints `ok` or `FAIL` with what it saw. `<work>/run/<agent>-<suite>/logs`
has the server's log, what reached the model (`llm.jsonl`), the messages of
each of those requests (`llm.jsonl.turns`, by the same number `n`) and the last
request in full (`llm.jsonl.body`); CI uploads them.

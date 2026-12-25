# Agents, end to end

Runs a built `codeg-server` against the official Claude Code, Codex and Pi
CLIs, the way a user does: it opens conversations, answers approvals, stops,
reopens, moves between accounts, freezes and kills things. The unit tests
replay recorded frames; this is what shows that a CLI release still behaves
like its recording.

- **No accounts.** The model is `fake_llm.py`, a local server that answers the
  way the last message says (`SAY …`, `RUN …`, `SLOW`, `FAIL 400`, …).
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

Needs macOS or Linux, Python 3.9 or newer, Node and npm.

| Suite | What it goes through |
|---|---|
| `basics` | a first turn, an approval, Stop, a refused request, live against saved history, reopening, a killed CLI, quitting mid-turn |
| `accounts` | moving a conversation between accounts and back, usage of both, Codex accounts that share a history, the switch at a usage limit |
| `trouble` | a frozen CLI, a frozen Codex server two conversations share, commands and agents left running, a usage limit that resets, a session that is gone, quitting and `kill -9` in the middle of a turn, and going on after it |

Every run also fails when the server's log names a kind of frame or request
Codeg doesn't know ("sent something this version of Codeg doesn't know"): show
it, or add it to what the driver knows and has nothing to show for.

## In CI

`.github/workflows/agent-e2e.yml` runs it on Linux and macOS when the drivers
change, with the versions Codeg installs, and every day with the newest
releases. A red daily run means a new CLI release breaks something: fix the
driver, or mark the version broken in the compatibility manifest
(`scripts/agent-schema-diff/README.md`).

**Raise a `tested` version in the manifest only to one this has passed with**
(`--cli <version>`).

## When it fails

Each check prints `ok` or `FAIL` with what it saw. `<work>/run/<agent>-<suite>/logs`
has the server's log, what reached the model (`llm.jsonl`) and the last request
in full (`llm.jsonl.body`); CI uploads them.

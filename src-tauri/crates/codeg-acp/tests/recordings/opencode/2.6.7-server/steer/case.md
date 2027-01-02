# OpenCode 2.6.7, its own server — `delivery: "steer"` into a command, with nothing running, with the command sent to the background, and left waiting by a stop

- Program: OpenCode 2.6.7, official release `opencode-darwin-arm64.zip` (sha256 `d9e33dc8611784f98bfdf290a43fa3cd08c6c3da81e241bea583fe09c728ce51`, the digest GitHub gives; `codesign --verify --strict` passes), run as `opencode serve --stdio --port 0` and driven over HTTP and `GET /api/event`.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order. No account.

## Environment

Clean environment: `HOME`, the four `XDG_*` folders, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `OPENCODE_PASSWORD`, `OPENCODE_DISABLE_AUTOUPDATE=1`, `OPENCODE_DISABLE_MODELS_FETCH=1`, `NO_PROXY` and proxies that lead nowhere. `opencode.json` has one provider `gw` (`@opencode/ai/providers/openai-compatible/responses`). 

## Steps

1. During `RUN sleep 3; echo done`. 2. With nothing running. 3. During `RUN sleep 8`, followed by `POST .../background`. 4. During a command that is then interrupted; `GET .../inbox`, `DELETE .../inbox/:id`.

## What to look at

- 1: `session.inbox.enqueued`, then `session.inbox.delivered` in the same execution, after the tool result. 2: an execution of its own. 3: read after 0.05 s; the command's end comes later as a turn the program starts itself. 4: the message stays in the inbox until it is deleted.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`. `c2a`: `{request: "<method> <path>", body?}`. `a2c`: `{response: "<method> <path>", status, body?}`, `{event: <one event of /api/event>}` (heartbeats left out) or `{stdout: <a line>}`. `ts_ms` counts from the start of the case and is shared by its files. `transcript/opencode-db.json`: the rows of `opencode.db` Codeg's parser reads, taken after the last program ended. The scripts are in `../../harness/`.

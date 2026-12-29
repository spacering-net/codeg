# OpenCode 2.6.7, its own server — Text, a command, a file written and read; message ids of our own

- Program: OpenCode 2.6.7, official release `opencode-darwin-arm64.zip` (sha256 `d9e33dc8611784f98bfdf290a43fa3cd08c6c3da81e241bea583fe09c728ce51`, the digest GitHub gives; `codesign --verify --strict` passes), run as `opencode serve --stdio --port 0` and driven over HTTP and `GET /api/event`.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order. No account.

## Environment

Clean environment: `HOME`, the four `XDG_*` folders, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `OPENCODE_PASSWORD`, `OPENCODE_DISABLE_AUTOUPDATE=1`, `OPENCODE_DISABLE_MODELS_FETCH=1`, `NO_PROXY` and proxies that lead nowhere. `opencode.json` has one provider `gw` (`@opencode/ai/providers/openai-compatible/responses`). 

## Steps

Prompts `THINK SAY hello` with `id: msg_000000000000codegOwnId00001`, the same request again, `RUN echo hi`, `TOOL write`, `TOOL read`, `SAY last` with a lower id.

## What to look at

- The second request with the same id gives back the first item and starts nothing.
- The stored user row has our id, and the order is `seq`, not the id.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`. `c2a`: `{request: "<method> <path>", body?}`. `a2c`: `{response: "<method> <path>", status, body?}`, `{event: <one event of /api/event>}` (heartbeats left out) or `{stdout: <a line>}`. `ts_ms` counts from the start of the case and is shared by its files. `transcript/opencode-db.json`: the rows of `opencode.db` Codeg's parser reads, taken after the last program ended. The scripts are in `../../harness/`.

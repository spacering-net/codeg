# OpenCode 2.6.7, its own server — Another server on the same data; the log in the middle of a reply

- Program: OpenCode 2.6.7, official release `opencode-darwin-arm64.zip` (sha256 `d9e33dc8611784f98bfdf290a43fa3cd08c6c3da81e241bea583fe09c728ce51`, the digest GitHub gives; `codesign --verify --strict` passes), run as `opencode serve --stdio --port 0` and driven over HTTP and `GET /api/event`.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order. No account.

## Environment

Clean environment: `HOME`, the four `XDG_*` folders, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `OPENCODE_PASSWORD`, `OPENCODE_DISABLE_AUTOUPDATE=1`, `OPENCODE_DISABLE_MODELS_FETCH=1`, `NO_PROXY` and proxies that lead nowhere. `opencode.json` has one provider `gw` (`@opencode/ai/providers/openai-compatible/responses`). 

## Steps

A turn, the server closed; a second one, a turn, `SLOW 30`, `GET /api/experimental/session/:id/log?after=<last seq>` while it writes.

## What to look at

- The log answers with `log.synced {seq}` alone, although events 24 to 29 had been sent: the program doesn't store its events (`persist` is off outside the hosted build). After a lost stream only the messages can be read again.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`. `c2a`: `{request: "<method> <path>", body?}`. `a2c`: `{response: "<method> <path>", status, body?}`, `{event: <one event of /api/event>}` (heartbeats left out) or `{stdout: <a line>}`. `ts_ms` counts from the start of the case and is shared by its files. `transcript/opencode-db.json`: the rows of `opencode.db` Codeg's parser reads, taken after the last program ended. The scripts are in `../../harness/`.

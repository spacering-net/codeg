# terminal-turns

- CLI: `@openai/codex` 0.180.0 (native `codex` binary of `@openai/codex@0.180.0-darwin-arm64` from `https://registry.npmjs.org`, npm integrity `sha512-19IG8fNGmwNPqdkP9EusfDJKCP1iexr+WqpgUMSBD5fSstK25p4G+g4w43G1Mlu286PI+nFEDWyA1bjVSTxAJA==`), `codex app-server` over stdio, in a home of its own
- Env: `HOME`, `CODEX_HOME`, `CODEG_FAKE_KEY`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere
- Model: `fake-1` of a scripted stand-in (`../../../zcode/harness/fake2.py.txt`), as a custom Responses provider
- Thread config: `approvalPolicy: never`, `sandbox: danger-full-access`
- Command: a Python line that asks `name? `, greets, asks `more? `, says goodbye

## Steps

1. The model starts the command and ends its turn.
2. The next prompt: `write_stdin` with `Ada\n`, `Bo\n`, then `late\n` after the command has ended.

## What to look at

- The frames, the output and `item/completed` of the command belong to the second turn by their `turnId`, though the item was started in the first.
- A `write_stdin` to a command that has ended makes no frame; the rollout has the call and `write_stdin failed: Unknown process id <n>`.

`transcript/`: the rollout below `CODEX_HOME/sessions/`, texts over 700 characters cut. The script is `../../harness/scenes.py.txt`.

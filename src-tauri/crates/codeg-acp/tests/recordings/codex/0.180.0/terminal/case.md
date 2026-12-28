# terminal

- CLI: `@openai/codex` 0.180.0 (native `codex` binary of `@openai/codex@0.180.0-darwin-arm64` from `https://registry.npmjs.org`, npm integrity `sha512-19IG8fNGmwNPqdkP9EusfDJKCP1iexr+WqpgUMSBD5fSstK25p4G+g4w43G1Mlu286PI+nFEDWyA1bjVSTxAJA==`), `codex app-server` over stdio, in a home of its own
- Env: `HOME`, `CODEX_HOME`, `CODEG_FAKE_KEY`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere
- Model: `fake-1` of a scripted stand-in (`../../../zcode/harness/fake2.py.txt`), as a custom Responses provider
- Thread config: `approvalPolicy: never`, `sandbox: danger-full-access`
- Command: a Python line that asks `name? `, greets, asks `more? `, says goodbye

## Steps

1. One prompt; the model calls `exec_command {tty: true}`, then three times `write_stdin`: `Ada\n`, nothing (a look at the output), `Bo\n`. The command ends.

## What to look at

- `item/commandExecution/terminalInteraction {threadId, turnId, itemId, processId, stdin}`: `itemId` is the command's own item, `stdin` is what was typed. **The call that typed it has no id on the wire**; in the rollout it is a `function_call` `write_stdin {session_id, chars}` with a `call_id` of its own, `session_id` = `processId`.
- The frame comes when `write_stdin` returns, so **after** the output that it caused, up to `yield_time_ms` later.
- A look at the output comes as a frame too, with `stdin: ""`.
- The first output (`name? `) has no `outputDelta`; it is in `aggregatedOutput` when the item is completed.

`transcript/`: the rollout below `CODEX_HOME/sessions/`, texts over 700 characters cut. The script is `../../harness/scenes.py.txt`.

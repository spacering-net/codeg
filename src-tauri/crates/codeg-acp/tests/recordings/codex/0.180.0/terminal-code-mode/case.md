# terminal-code-mode

- CLI: `@openai/codex` 0.180.0 (native `codex` binary of `@openai/codex@0.180.0-darwin-arm64` from `https://registry.npmjs.org`, npm integrity `sha512-19IG8fNGmwNPqdkP9EusfDJKCP1iexr+WqpgUMSBD5fSstK25p4G+g4w43G1Mlu286PI+nFEDWyA1bjVSTxAJA==`), `codex app-server` over stdio, in a home of its own
- Env: `HOME`, `CODEX_HOME`, `CODEG_FAKE_KEY`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere
- Model: `gpt-6.2-sol` of a scripted stand-in (`../../../zcode/harness/fake2.py.txt`), as a custom Responses provider
- Thread config: `approvalPolicy: never`, `sandbox: danger-full-access`
- Command: a Python line that asks `name? `, greets, asks `more? `, says goodbye

## Steps

1. One prompt; the model writes one script (`exec`) that calls `tools.exec_command` and twice `tools.write_stdin`.

## What to look at

- The same frames as without code mode; the command's item id is `exec-<uuid>`.
- The rollout has one `custom_tool_call` `exec` with the script, and no `write_stdin` of its own.

`transcript/`: the rollout below `CODEX_HOME/sessions/`, texts over 700 characters cut. The script is `../../harness/scenes.py.txt`.

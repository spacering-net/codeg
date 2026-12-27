# child-wake

- CLI: `@openai/codex` 0.180.0 (native `codex` binary from the darwin-arm64 package), `codex app-server` over stdio, in a home of its own
- Model: `fake-1` of `scripts/agent-e2e/fake_llm.py`, as a custom Responses provider; `features.multi_agent_v2 = true` in `config.toml` (a real model has it in the catalog)
- Thread config: `features.wake_on_agent_messages` and `suppress_unstable_features_warning`, as Codeg sends them (`session::wake_when_agents_end`)

## Steps

1. One prompt, `AGENT RUN sleep 3; echo child-ran`: the root starts a sub-agent, says `ran it` and ends its turn without waiting.
2. The sub-agent runs the command, says `ran it` and ends three seconds after the root did.
3. Codex starts a turn of its own on the root, which says `noted`.

## What to look at

- The sub-agent's `turn/started` and `turn/completed` around the root's end; the `subAgentActivity` `completed` belongs to the root's turn that is over.
- The second `turn/started` of the root, that nobody asked for. Without the switch there is none: the result waits for the next prompt.

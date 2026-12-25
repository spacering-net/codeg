# trust-untrusted-policy

- CLI: `@openai/codex` 0.179.0 (native binary, launched directly via `/usr/bin/env -i`), `codex app-server -c cli_auth_credentials_store="file"`
- No model turns.

## Steps

1. Fresh CODEX_HOME, one git repo.
2. Four `thread/start` calls, each with per-thread `config.projects.<repo>.trust_level = "untrusted"`:
   explicit `approvalPolicy:"never"` + workspace-write; explicit `"on-request"` + workspace-write;
   explicit `"never"` + danger-full-access; **no** `approvalPolicy` + danger-full-access.

## What to look at

- `notes.txt`: an explicit `approvalPolicy` is kept; when it is omitted, an untrusted project makes the
  effective policy `"untrusted"` (see also the `trust` case, scenario "workspace-write + per-thread untrusted").

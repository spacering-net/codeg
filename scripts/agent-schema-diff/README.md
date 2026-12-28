# Agent schema diff and the compatibility manifest

Two pieces of DESIGN §8.8: a scheduled job that notices when an agent's
protocol changes, and the signed manifest that can mark agent versions broken
without a Codeg release.

## The schema diff (`check.py`)

`.github/workflows/agent-handshake.yml` runs it every six hours (and on
demand). For each source it downloads the baseline version pinned in
`baselines.json` and the newest release, and compares their protocol surfaces.
It never runs anything it downloads: npm tarballs (checked against the
registry's integrity hash), GitHub raw files and ZCode's package (checked
against the sum its vendor lists) are only unpacked and read.

| Source | Newest | Compared |
|---|---|---|
| `codex` | latest `rust-v*` GitHub release that isn't a pre-release | The precomputed experimental export (`app-server-exports-experimental.json.zst`): ClientRequest / ServerRequest / ServerNotification / ClientNotification methods and definition changes. `codex-rs/core/config.schema.json`: root and definition changes. Every `config_override_keys` entry of the catalog's `codex.json` must still be in the newest config schema and in the frozen `-c` vocabulary (`codex-rs/utils/cli/src/legacy_fields.rs`). |
| `claude` | `@anthropic-ai/claude-agent-sdk` `latest` | `sdk.d.ts`: exported names and control-request `subtype`s; the full diff is saved as `claude-sdk.d.ts.diff`. |
| `pi` | `@earendil-works/pi-coding-agent` `latest` | `rpc-types.d.ts`: the RPC command table. `@earendil-works/pi-ai` (the version that Pi pins): `NON_RETRYABLE_PROVIDER_LIMIT_ERROR_PATTERN` against the catalog's `pi.json` `limit_patterns`, both ways. |
| `opencode` | latest `v*` GitHub release that isn't a pre-release | `packages/protocol/openapi.json`: routes and event types; for the routes Codeg calls (`OPENCODE_ROUTES`, kept in step with `drivers/opencode/client.rs`), also their parameters, bodies and answers and the definitions behind them. Each of these routes must still be there. |
| `zcode` | the version the app itself is told to update to | The server in the app (`zcode.cjs`, from the vendor's package for Linux; the public source is behind it): its methods, commands and kinds of rows; for the commands Codeg sends (`ZCODE_COMMANDS`, kept in step with `drivers/zcode/types.rs`), the rows, the conversation's state, a row's changes and a command's answer, also each field and its type. The parameters of the older methods (`session/…`) aren't compared. Both packages, 190 MB each, are only fetched when there is a new version. |
| `acp` | `@agentclientprotocol/sdk` `latest` | `schema/v1/schema.json` and `schema.unstable.json`: methods, and definition changes. |
| `dsh` | `@deepseek-ai/dsh-sdk-protocol` `next` (`latest` is stale) | A new version prints the R10 §5 checklist and the protocol methods and notifications added or removed, for a person to judge; diffs of `types.d.ts` and `README.md` are saved. |

A definition change is any change to a schema's `type`, `$ref` target,
`const`, `enum`, `required` or property names, found recursively through
properties, `items`, `additionalProperties` and `oneOf` / `anyOf` / `allOf`
members (paired by their tag). Each one is listed by its JSON path, such as
`/properties/policy/properties/level/enum`, up to 12 per definition with
"+N more" after. `check.py --self-test` checks this offline, and the workflow
runs it first.

The report goes to the job summary (stdout when run elsewhere) and, with the
diffs, to the `agent-schema-diff` artifact. The run fails when a surface
changed, a `-c` key or Pi pattern no longer matches, a route Codeg calls is
gone, or a source could not be checked (a failed download counts).

When it fails: read the report, make whatever change Codeg needs (driver,
catalog data, or a `broken` mark in the manifest), then set that source's
`baseline` in `baselines.json` to the version you checked. For DeepSeek, a
native driver is reconsidered only when all five R10 §5 conditions hold.

Locally (Python 3.14, standard library only; keep `--out` and `TMPDIR` off
your home directory if you like):

```sh
python3.14 -I scripts/agent-schema-diff/check.py --out /path/to/out
```

## The compatibility manifest

Codeg reads it in `src-tauri/crates/codeg-core/src/agents/manifest/` (format
and rules in its `mod.rs`). The payload is `bundled.json` there: compiled into
every build, and the file `.github/workflows/agent-manifest-publish.yml` signs
and publishes as `compat-manifest.json` on the `agent-manifest` pre-release.
Each Codeg uses the valid manifest with the highest `sequence` among the one
it was built with, its disk cache and the published one, and checks for a new
one every six hours.

### Kill switch: marking a version broken

1. Edit `bundled.json`: add the version to the agent's `broken` list (an exact
   version, or a range that spells its operator, such as
   `">=2.1.310, <2.1.312"`; a bare `"2.1.300"` is that version alone; a
   pre-release is marked only by listing it exactly, never by a range), and
   raise `sequence` by one.
2. Merge it to the default branch.
3. Run **Agent manifest publish** (Actions → Run workflow) on the default
   branch. It refuses a `sequence` that isn't higher than the published one.

Running Codeg instances pick it up on their next check; builds made after the
merge carry it compiled in.

### Raising a tested version

Raise `tested` (and Codex's and OpenCode's `supported`) only to a version the end-to-end run
has passed with on Linux and macOS (**Agent end-to-end** → Run workflow, `cli` =
the version; `scripts/agent-e2e/README.md`). The catalog's `tested_version`
follows it.

### Signing keys

The workflow signs with the `AGENT_MANIFEST_SIGNING_KEY` secret, an Ed25519
private key in PEM (`openssl genpkey -algorithm ed25519`). Codeg accepts a
signature from any key in `PINNED_KEYS` (`manifest/mod.rs`); the workflow
lists the same keys in `PINNED_KEYS` and refuses a key that isn't one of them.

To rotate: the `next` key is already pinned. Once a release that pins it is
what users run, switch the secret to the `next` private key, then in a later
release move it to the `current` slot and pin a new `next` (update both
lists).

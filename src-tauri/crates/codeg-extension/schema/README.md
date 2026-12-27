# `codeg-extension` schemas and test data

Everything here is consumed outside this crate: the SDK (`@spacering-net/codeg-extension`)
syncs it from a pinned Codeg commit, the frontend generates its extension
types from it, SRN validates manifests with it, and the documentation's method
reference is made from it.

## Generated (never edit by hand)

`cargo run -p codeg-extension --example export_schema` rewrites these from the
Rust types; the `schema_committed_files_match_the_code` test fails while the
committed files differ.

| File | What | Root | Extra sections |
|---|---|---|---|
| `manifest.schema.json` | `codeg-extension.json` | the manifest | — |
| `theme-drawing.schema.json` | a drawing of a theme: the file a name in `decor.art` points to | the drawing | — |
| `api.schema.json` | the host API | — (`$defs` only) | `x-codeg-api` (version), `x-codeg-methods` (one entry per method: name, kind, summary, capability, sideEffects, allowedInHook, allowedInMigration, surfaces, since, deprecatedSince, params, result), `x-codeg-errors` |
| `protocol.schema.json` | the process protocol (JSON-RPC 2.0 over stdio, NDJSON) | one protocol line | `x-codeg-protocol`, `x-codeg-methods` (protocol methods with direction and timeout), `x-codeg-hooks` (input and output per hook), `x-codeg-events` (payload per event) |
| `frame.schema.json` | the iframe panel bridge | — | `x-codeg-frame` (bootstrap element id, hello type, bootstrap/hello/port message schemas), `x-codeg-methods` (`frame/*`), `x-codeg-host-methods` (host methods a frame may call) |
| `frontend.schema.json` | what the backend gives the Codeg frontend about extensions | — | `x-codeg-events` (`extensions://…` events and payloads), `x-codeg-queries` (snapshot, deltas, the iframe panel's document) |

All are JSON Schema draft 2020-12. Named types live under `$defs` (sorted);
every `$ref` points into the same file; a type that appears in several files
has the same name and the same schema in each, so generators may merge them.
Type generators that only emit the root should be told to emit every `$defs`
entry (json-schema-to-typescript: `unreachableDefinitions: true`).

Conventions of the wire types: camelCase field names; ids are strings; times
are Unix epoch milliseconds; tagged unions use `kind` (events use
`event`/`payload`); within API major version 1 fields and values are only
added, so readers ignore unknown fields and treat unknown enum values as
"other".

## Hand-written test data

| File | Owner | Used by |
|---|---|---|
| `mcp-relay.fixture.json` | K0a-2 | the MCP relay (P1) and the launcher (C2): the descriptor, the handshake request and answer byte for byte, and every rejection with its status |
| `samples/protocol-*.json` | K0a-2 | one JSON-RPC line per protocol message: handshake, host → extension requests and notifications, host API calls and answers, errors, cancellation |
| `samples/frame-*.json` | K0a-2 | the iframe bridge: bootstrap, hello, port messages |
| `samples/contrib-*.json` | K0a-2 | the frontend contract: snapshot, deltas, frontend events |
| `theme-decor-vectors.json` | task 825 | decors, with their drawings in `art` as both check them, that `src/manifest/theme_decor.rs` and `src/lib/theme-decor/sanitize.ts` must both accept, leaving out the places in `ignored`, or both refuse at the given place; and colors for the two and the schema |
| `tree-hash-vectors.json`, `grants-vectors.json`, `srn-fixtures.json`, `samples/manifest-*.json`, `tools/*.py` | K0a-1 | see K0a-1's report |

Every `protocol-*`, `frame-*` and `contrib-*` sample reads as its Rust type and
writes back to the same JSON value (`tests/contract_samples.rs`, which also
fails on such a file no test reads; other prefixes belong to other tests); the
fixture is checked against the code in `tests/mcp_relay_fixture.rs`.

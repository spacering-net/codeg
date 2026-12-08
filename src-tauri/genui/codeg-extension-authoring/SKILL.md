---
name: codeg-extension-authoring
description: Write, test and load Codeg extensions with the @codeg/extension SDK and the codeg-cli extension commands — the codeg-extension.json manifest, hooks (session.open.before, prompt.before, permission.request, hostTool.before), events, commands, declarative and iframe panels, model tools, MCP servers, settings, storage, secrets, themes. Use when the user asks to create, change, fix or package a Codeg extension.
---

# Writing a Codeg extension

A Codeg extension is a folder (the **package**) with a `codeg-extension.json`
manifest at its root. It may contribute declarative things (themes, terminal
colours, quick messages, automation templates, agents, MCP servers) and, with
a `runtime`, run its own Node.js process that handles hooks, events, commands,
panel requests and model tools, and calls Codeg's host API through the SDK
`@codeg/extension`.

Ground rules:

- **Check everything with the tools before you call it done.** After every
  change: build, then `codeg-cli extension validate dist`, then load it with
  `codeg-cli extension dev` and read its log. Never report an extension as
  working on the strength of reading your own code.
- **Use only what exists.** Every manifest field, capability, hook, event and
  host method below is the complete list for API version 1. Codeg refuses a
  manifest with a field, capability, hook, event or contribution kind it does
  not know. Do not invent `codeg.*` methods; when unsure, look in
  `node_modules/@codeg/extension/dist/index.d.ts` (the SDK's types are the
  truth) or run `validate`, which flags host methods Codeg does not have.
- **Run the CLI as `"${CODEG_CLI:-codeg-cli}"`.** Inside Codeg's terminals and
  agent processes `CODEG_CLI` holds the full path of Codeg's own
  `codeg-cli` (a development build calls it `codeg-cli-dev`). The examples
  below write `codeg-cli` for short.
- **The Extensions switch must be on** (Settings › General › Experimental ›
  Extensions) for `dev`, `logs`, `emit`, `request`, `install` and friends,
  and **Command-line access** (Settings › System) too. `init`, `validate` and
  `pack` work offline.

## 1. Workflow

```sh
codeg-cli extension init my-board --template panel --id acme.my-board
cd my-board
npm install
npm run build                       # writes the package into dist/
codeg-cli extension validate dist   # fix every error it reports
codeg-cli extension dev dist --no-follow   # load into the running Codeg (asks consent; see §12)
codeg-cli extension logs dev:acme.my-board # read the process's log
```

- Templates: `panel` (default: a declarative panel answered by the process),
  `hook` (`prompt.before` and `turn.completed`), `mcp` (an MCP server, no
  process), `theme` (an interface theme and terminal colours, no code).
- `init [DIR] [--template T] [--id <publisher>.<name>] [--force] [--json]`:
  `DIR` defaults to the current folder and must be empty unless `--force`
  (which keeps existing files). Without `--id` the id is `local.<folder>`;
  pick a real publisher.
- **The SDK is not on npm yet.** Before the first `init`, ask the user for a
  local SDK tarball (built from the `codeg-extension-sdk` repository with
  `pnpm install && pnpm build && npm pack`) and run `init` with
  `CODEG_EXT_SDK_SPEC="file:/absolute/path/codeg-extension-1.0.0-alpha.0.tgz"`
  set. If the project already exists (`init` refuses a non-empty folder, and
  `--force` keeps the `package.json` already there), put that `file:` spec as
  `@codeg/extension` in `devDependencies` yourself and run `npm install` again.
- While `dev` is linked, Codeg reloads the extension when files in the folder
  change: rebuild (`npm run build`) and read the log again. A change to the
  grants (capabilities, hooks, events, MCP servers, agents, tools, how it runs
  code) stops it instead until the user consents again — in Harness ›
  Extensions, or by running `codeg-cli extension dev dist` again.

## 2. Project and package

The project root holds sources; **`dist/` is the package** Codeg installs.

```text
my-board/                  project root
  codeg-extension.json     the manifest (source)
  package.json             private; no "type": "module"
  build.mjs                esbuild: assembles dist/
  src/index.ts             the process        -> dist/dist/index.js
  src/mcp/<name>.ts        MCP server scripts -> dist/mcp/<name>.js
  panels/ media/ locales/  copied as they are -> dist/panels/ …
  dist/                    THE PACKAGE: codeg-extension.json at its root
```

- Every path in the manifest is a path **inside the package**:
  `"main": "dist/index.js"` is `my-board/dist/dist/index.js`. Point
  `validate`, `dev` and `pack` at `dist`, never at the project root.
- Codeg never runs `npm install` or install scripts for an extension: the
  build bundles every dependency (esbuild, `platform: "node"`,
  `format: "cjs"`, `target: "node20"`). Keep `"type": "module"` out of the
  project's `package.json` — the bundles are CommonJS.
- The template's `build.mjs` copies `codeg-extension.json`, `README.md`,
  `panels/`, `media/`, `locales/`, bundles `src/index.ts` and `src/mcp/*.ts`,
  and writes `dist/package.json` (name, version, `files`). It does **not**
  build iframe panels; add that step yourself (§8.2).

## 3. The manifest

```json
{
  "format": 1,
  "id": "acme.my-board",
  "version": "0.1.0",
  "codeg": ">=0.52.0",
  "api": 1,
  "title": { "en": "My board", "zh-CN": "我的看板" },
  "description": { "en": "One line about it." },
  "icon": "layout-dashboard",
  "runtime": { "node": ">=20", "main": "dist/index.js" },
  "capabilities": ["hooks:prompt", "events:turn"],
  "contributes": {
    "hooks": [{ "event": "prompt.before", "onError": "pass", "timeoutMs": 3000 }],
    "events": ["turn.completed"]
  }
}
```

- Required: `format: 1`, `id`, `version` (SemVer), `codeg` (version
  comparators such as `>=0.52.0`; keep what `init` wrote — `>=` the version of
  the `codeg-cli` that ran it — since a range that excludes the Codeg in use
  fails `validate`), `api: 1`,
  `title`. Optional: `description`, `icon` (a package image or a
  [Lucide](https://lucide.dev/icons/) name), `runtime`, `capabilities`,
  `contributes`, `recommends` (`[{ "ref": "<publisher>/<name>" }]`).
- **id**: `<publisher>.<name>`, lowercase letters, digits and `-`, one dot,
  at most 64 characters, the publisher has no dot.
- **Localized text** (`title`, `description`, panel titles, …) is an object
  by locale: `en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`, `de`, `fr`, `pt`, `ar`.
  Always include `en`.
- **runtime**: `{ "node": ">=20", "main": "dist/index.js" }`, or
  `{ "binary": { "darwin-aarch64": "bin/darwin-aarch64/ext", … } }` with one
  executable per platform key (`darwin-aarch64`, `darwin-x86_64`,
  `linux-aarch64`, `linux-x86_64`, `windows-aarch64`, `windows-x86_64`).
- Every object rejects unknown fields. Contribution ids are a letter or digit
  then up to 63 of letters, digits, `.`, `_`, `-`, unique within their kind.

**Needs `runtime`**: hooks, events, commands, tools, status bar items, a
navigation badge, a declarative panel without `entry`, `settings.migrate`.

**Capabilities** (only these exist):

| Capability | Gives |
| --- | --- |
| `conversations:read` | `conversations.list/get/messages` |
| `conversations:write` | `conversations.create/sendPrompt/cancel` |
| `permissions:respond` | `permissions.respond` |
| `folders:read` | `folders.list/get`, `git.status/head` |
| `tasks:read` / `tasks:write` | `tasks.list/get` / `tasks.create/start/cancel/addNote` |
| `automations:read` / `automations:write` | `automations.list` / `automations.create/runNow` |
| `notify` | `notify.system/toast/channel` |
| `agents:read` | `agents.list` |
| `usage:read` | `usage.summary` |
| `hooks:session` `hooks:prompt` `hooks:permission` `hooks:hostTool` | the four hooks, in that order (§5) |
| `events:session` `events:turn` `events:tool` `events:permission` `events:task` `events:automation` `events:git` `events:conversation` | the events (§6) |

`ui.*`, `storage.*`, `settings.get`, `secrets.*` and `log` need no
capability. Ask only for what the code uses: every capability is shown to the
user, and a call without one fails with `capability_denied`.

## 4. The process

```ts
// src/index.ts
import { defineExtension } from "@codeg/extension"

export default defineExtension({
  activate(codeg) {
    // register every handler here
  },
  deactivate() {
    // optional: clean up timers; 2 s before the process is ended
  },
})
```

- Codeg starts `node dist/index.js` with `CODEG_EXTENSION_ID` set, and
  `defineExtension` then runs the JSON-RPC client on stdin/stdout by itself.
  **stdout belongs to the protocol**: never `console.log`; use `codeg.log`
  (`codeg.log.info(message, data?)`, also `error`, `warn`, `debug`,
  `trace`). Anything written to stderr also lands in the extension's log.
- **Register every handler inside `activate`.** When it returns, the SDK tells
  Codeg what the process handles; Codeg sends only what the manifest declares
  *and* the process registered.
- **Never `await` a host call inside `activate`.** Host calls are served once
  the handshake (10 s in all) completes; awaiting one stalls it, and after 5 s
  such calls fail with `invalid_state`. Start the work without awaiting it
  (`void codeg.storage.get({ key }).then(…)`). `codeg.statusBar.set` and
  `codeg.nav.setBadge` called in `activate` go out with the handshake.
- The `codeg` object: `codeg.extension` (`id`, `instance` — `dev:<id>` for a
  development link — `activation`, `name`, `version`, `dataDir`),
  `codeg.locale` (such as `zh-CN`), `codeg.platform`, `codeg.codegVersion`,
  `codeg.api`, `codeg.mode`, `codeg.grantedCapabilities`,
  `codeg.has(method)`, `codeg.call(method, params, options?)`.
- **Host API** by namespace, each method takes one params object and an
  optional `{ signal, timeoutMs }`:
  - `codeg.conversations`: `list({ folderId?, limit?, cursor? })`,
    `get({ id })`, `messages({ id, … })`,
    `create({ folderId, agent, model?, mode?, title? })` → `{ id }`,
    `sendPrompt({ id, text, attachments? })` → `{ kind: "sent" } | { kind: "denied", reason }`,
    `cancel({ id })`;
  - `codeg.permissions.respond({ … })`; `codeg.folders.list/get`;
    `codeg.git.status/head`; `codeg.tasks.list/get/create/start/cancel/addNote`;
    `codeg.automations.list/create/runNow`; `codeg.agents.list()`;
    `codeg.usage.summary({ … })`;
  - `codeg.notify.toast({ message, title?, tone?, open? })`,
    `codeg.notify.system({ … })`, `codeg.notify.channel({ … })`;
  - `codeg.ui.openPanel({ panel, placement?, folderId? })`;
  - `codeg.storage.get({ key })` → `{ found, value? }`,
    `set({ key, value })`, `delete({ key })`, `keys({ prefix? })` → `{ keys }`;
    values are JSON, at most 256 KiB each and 5 MiB per extension, not
    encrypted;
  - `codeg.secrets.get({ key })` → `{ value? }`, `set({ key, value })`,
    `delete({ key })`; OS keyring, at most 2 KiB each;
  - `codeg.settings.get()` → `{ values }`, `codeg.settings.initial` (the
    values at start, secrets included), `codeg.settings.onDidChange(({ values }) => …)`.

  The exact params of every method are in the SDK's types
  (`ListMessagesParams`, `CreateTaskParams`, …, all exported from
  `@codeg/extension`); read them instead of guessing field names.
- A failed call rejects with `CodegError` (`error.code` is one of
  `ErrorCode.CapabilityDenied`, `NotFound`, `Conflict`, `Unavailable`,
  `Timeout`, `RateLimited`, `InvalidState`, `InvalidParams`, …;
  `isCodegError(error, ErrorCode.NotFound)` tests it). Throw a `CodegError`
  from a handler to answer with a specific code.

## 5. Hooks

Declare each hook under `contributes.hooks` with its capability, then
handle it with `codeg.hooks.on(event, (input, context) => output)`. Return
nothing (or `null`, or `{}`) to change nothing. Every extension's handler runs
in turn (by extension id); a `deny` stops the chain.

| Hook | Capability | Input | Output |
| --- | --- | --- | --- |
| `session.open.before` | `hooks:session` | `agent`, `folderId?`, `conversationId?`, `workingDir?`, `reason` (`new`/`resume`/`load`/`fork`), `origin` | `env?`, `mcp?` (`[{ id, enabled?, env? }]` for your own servers), `instructions?` (strings, ≤ 8 KiB each), `deny?` |
| `prompt.before` | `hooks:prompt` | `conversationId?`, `folderId?`, `agent`, `kind` (`prompt`/`steer`/`feedback`), `origin`, `text`, `attachments?` | `replace?`, `removeAttachments?` (attachment ids), `append?` (`[{ text, visible? }]`), `deny?` |
| `permission.request` | `hooks:permission` | `conversationId?`, `folderId?`, `agent`, `requestId`, `toolCall`, `options` | `decision?`, `reason?` |
| `hostTool.before` | `hooks:hostTool` | `conversationId?`, `folderId?`, `agent`, `tool` (`{ kind: "writeFile", path }` or `{ kind: "terminal", command, args?, cwd? }`) | `deny?` |

- `deny` is an object: `{ deny: { reason: "…" } }` (the reason is shown).
- **`permission.request` uses the Agent Client Protocol's words**:
  `decision` is `allow_once`, `allow_always`, `reject_once`, `reject_always`
  or `ask`. There is no `deny`; `{ decision: "deny" }` makes the hook fail.
  Codeg takes your allow or reject only when the request's `options` hold
  **exactly one** option of that kind; otherwise Codeg drops your decision
  and goes on with the chain (another extension may still decide it). When
  that dropped decision is why the user is asked, the session shows a warning
  naming your extension and the decision it could not apply (an earlier
  extension's `ask` takes precedence as the reason shown). The hook
  does not run for an extension whose **Answer permissions automatically**
  switch (its settings in Harness › Extensions, on by default) is off.
- `prompt.before`: `append` blocks with `visible: false` reach the agent as
  hidden context (≤ 32 KiB per extension); `attachments` can only be removed.
- Manifest entry: `{ "event": "…", "onError": "pass" | "deny", "timeoutMs": 1–10000 }`
  (defaults `pass`, 3000). A throw, timeout or wrongly shaped field counts as
  a failure and `onError` decides. An extension's allow is turned into `ask`
  when any handler in the chain failed.
- **While a hook runs, only read-only methods, `log`, `notify.*`, `ui.*`,
  `storage.*`, `settings.get` and `secrets.*` may be called.** Anything that
  changes state (`conversations.sendPrompt`, `tasks.addNote`, …) fails with
  `invalid_state`: return from the hook first, then call (or do it from an
  event).

```ts
codeg.hooks.on("prompt.before", (input) => {
  if (input.kind !== "prompt") return
  const keys = input.text.match(/\b[A-Z][A-Z0-9_]+-\d+\b/g)
  if (!keys) return
  return { append: [{ text: `Issues mentioned: ${keys.join(", ")}`, visible: false }] }
})

codeg.hooks.on("permission.request", (input) => {
  const command = JSON.stringify(input.toolCall.rawInput ?? "")
  if (!/\brm\s+-rf\s+\//.test(command)) return
  const offered = (kind: string) => input.options.filter((option) => option.kind === kind).length
  if (offered("reject_once") === 1) return { decision: "reject_once", reason: "rm -rf / is blocked" }
  if (offered("reject_always") === 1) return { decision: "reject_always", reason: "rm -rf / is blocked" }
  return { decision: "ask", reason: "rm -rf / needs your decision" }
})

codeg.hooks.on("hostTool.before", (input) => {
  if (input.tool.kind === "writeFile" && input.tool.path.endsWith(".env")) {
    return { deny: { reason: "Writing .env files is blocked" } }
  }
})
```

## 6. Events

List them under `contributes.events`, hold their capability, then
`codeg.events.on(name, (payload) => …)`. Best effort, never replayed.

| Capability | Events |
| --- | --- |
| `events:session` | `session.started`, `session.closed`, `session.error` |
| `events:turn` | `turn.completed` (`conversationId?`, `agent`, `folderId?`, `origin`, `stopReason`, `usage?`) |
| `events:tool` | `tool.called`, `tool.updated` |
| `events:permission` | `permission.requested`, `permission.resolved` |
| `events:task` | `task.changed` |
| `events:automation` | `automation.run.started`, `automation.run.finished` |
| `events:git` | `git.committed`, `git.pushed` |
| `events:conversation` | `conversation.changed` |

Event handlers are not hooks: they may call any granted method.

## 7. Commands, status bar, navigation badge

```json
"contributes": {
  "commands": [{ "id": "sync", "title": { "en": "Sync now" }, "keybinding": "Mod+Shift+Y" }],
  "statusBar": [{ "id": "count", "alignment": "right" }]
}
```

```ts
codeg.commands.register("sync", async (args, { signal }) => {
  // runs from the command palette, its shortcut or a status bar item
  return { ok: true }
})
codeg.statusBar.set("count", {
  text: "3 open",              // ≤ 64 characters
  icon: "ticket",
  tone: "attention",           // neutral | attention | success | warning | error
  tooltip: "Open issues",      // ≤ 512 characters
  command: { id: "sync" },
})
codeg.nav.setBadge("board", 3, "attention") // panel with "nav": { "badge": true }; 0 hides it
```

- `keybinding`: modifiers `Mod`, `Alt`, `Shift` and one key joined by `+`,
  with `Mod` or `Alt`. At most three status bar items. Each
  `statusBar.set` replaces the item's whole state (`hidden: true` hides it).

## 8. Panels

```json
"panels": [
  {
    "id": "main",
    "title": { "en": "My board" },
    "icon": "layout-dashboard",
    "placements": ["workspace", "page"],
    "nav": { "badge": true },
    "ui": "declarative",
    "entry": "panels/main.json"
  }
]
```

`placements`: `workspace` (a tab beside the chat) and/or `page` (a full
page). `nav` (needs `page`, one panel per extension) adds a sidebar row.

### 8.1 Declarative panels (`"ui": "declarative"`)

A json-render spec `{ root, elements, state }` (≤ 256 KiB; state ≤ 1 MiB),
from `entry` or pushed by the process:

```json
{
  "root": "main",
  "elements": {
    "main": { "type": "Card", "props": { "title": "Board" }, "children": ["body"] },
    "body": { "type": "Stack", "props": { "direction": "vertical", "gap": "md" }, "children": ["message", "refresh"] },
    "message": { "type": "Text", "props": { "text": { "$state": "/message" } }, "children": [] },
    "refresh": {
      "type": "Button",
      "props": { "label": "Refresh" },
      "on": { "press": { "action": "codeg.request", "params": { "name": "refresh", "resultPath": "/message" } } },
      "children": []
    }
  },
  "state": { "message": "Press Refresh." }
}
```

```ts
codeg.panels.handle("main", "refresh", (input, { where }) => `Updated ${new Date().toISOString()}`)
// or several at once: codeg.panels.handle("main", { refresh() { … }, open(input) { … } })
codeg.panels.post("main", { state: { "/message": "pushed" } }) // JSON Pointer → value; "" replaces all
```

- Components: `Card`, `Stack`, `Grid`, `Text`, `Heading`, `Button`, `Badge`,
  `Alert`, `Table`, `Tabs`, `Accordion`, `Input`, `Textarea`, `Select`,
  `Switch`, `Checkbox`, `Progress`, `Separator`, `Link`, `Image`, … and
  `BarChart`, `LineChart`, `AreaChart`, `PieChart`, `RadarChart`,
  `RadialChart`, `ScatterChart` (the full list is `KnownComponent` in
  `@codeg/extension/spec`). They are the components of Codeg's chat cards,
  with the same props: `Text { text, variant? }`, `Heading { text, level? }`,
  `Badge { text, variant? }`, `Button { label, variant?, disabled? }`,
  `Card { title?, description? }`, `Stack { direction?, gap?, align?, justify? }`;
  when the `ui-render` skill is installed, its `SKILL.md` lists every
  component's props.
- Values read state with `{ "$state": "/path" }`, form fields write it with
  `{ "$bindState": "/path" }`; `repeat: { statePath: "/items" }` repeats the
  children, which read the item with `{ "$item": "field" }`.
- Actions: `codeg.request` (`{ name, input?, resultPath? }`, answered by
  `codeg.panels.handle`), and the ones Codeg performs itself:
  `codeg.openConversation` (`conversationId`), `codeg.openFolder`
  (`folderId`), `codeg.openTask` (`taskId`), `codeg.draftMessage` (`text`,
  `conversationId?`; fills the composer, does not send), `codeg.openUrl`
  (`url`), `codeg.copy` (`text`).
- Build specs in code with `@codeg/extension/spec`: `spec(root, elements, state?)`,
  `createSpec().add(key, el).state(s).build(root)`, `element(type, props, children?)`,
  `state(path)`, `bindState(path)`, `item(field)`, `request(name, input?)`,
  `hostAction("codeg.openUrl", { url })`, `statePatch({...})`. `spec()`
  throws on a missing child or a cycle.

### 8.2 iframe panels (`"ui": "frame"`)

`entry` is one self-contained HTML file under `ui/` (`"entry": "ui/board.html"`,
scripts and styles inlined), shown in a sandboxed iframe. In the page:

```ts
// src/ui/board.ts, bundled (as an IIFE, so no top-level await) and inlined into ui/board.html
import { connect, type FrameContext } from "@codeg/extension/frame"

function render(items: unknown, context: FrameContext): void {
  const root = document.getElementById("root")
  if (root) root.textContent = `${JSON.stringify(items)} (${context.locale})`
}

async function main(): Promise<void> {
  const codeg = await connect()                            // applies Codeg's theme variables
  const items = await codeg.request("load", { page: 1 })   // the process's panels.handle("board", "load", …)
  render(items, codeg.context)
  codeg.onContext((context) => render(items, context))     // theme, locale, workspace, conversation
  codeg.autoResize()
  // host methods marked for frames go through the same capability checks:
  // if (codeg.has("conversations/create")) await codeg.call("conversations/create", { folderId, agent })
}

void main()
```

The template's `build.mjs` does not build frames. Add this to it **before**
the line `const files = readdirSync(OUT)` (the `dist/package.json` step lists
what is in `dist/` at that point, and npm publishes only that), keeping `src/ui/<name>.html` as the page (with a
`<div id="root"></div>` and a `</body>`) and `src/ui/<name>.ts` as its script:

```js
for (const name of existsSync("src/ui") ? readdirSync("src/ui") : []) {
  if (!name.endsWith(".html")) continue
  const result = await build({
    entryPoints: [join("src/ui", name.replace(/\.html$/, ".ts"))],
    bundle: true, write: false, platform: "browser", format: "iife", target: "es2020", minify: true,
  })
  const code = result.outputFiles[0].text.replace(/<\/script/gi, "<\\/script")
  const html = readFileSync(join("src/ui", name), "utf8")
  mkdirSync(join(OUT, "ui"), { recursive: true })
  writeFileSync(join(OUT, "ui", name), html.replace("</body>", `<script>${code}</script>\n</body>`))
}
```

(`writeFileSync`, `readFileSync`, `readdirSync`, `mkdirSync`, `existsSync`
and `join` are already imported there.) A frame panel makes the extension a
code extension even without `runtime`; `request` needs `runtime`.

## 9. Model tools

```json
"tools": [
  {
    "id": "search",
    "description": { "en": "Search issues by text. Returns key and title of each match." },
    "input": { "type": "object", "properties": { "query": { "type": "string" } }, "required": ["query"] }
  }
]
```

```ts
codeg.tools.handle("search", async (input, { signal, conversationId }) => {
  const { query } = input as { query: string }
  return `Found nothing for ${query}`   // a string goes to the agent as text
})
```

- Agents see it as `ext_<name>__<id>` (`<name>` = the part of the extension id
  after the dot). `input` (and optional `output`) are object JSON Schemas; with
  `output`, return an object matching it. The input already matches `input`.
- Tools reach sessions started after the extension is enabled.

## 10. MCP servers

```json
"mcp": [
  {
    "id": "main",
    "command": "node",
    "args": ["mcp/server.js"],
    "env": { "API_TOKEN": "${setting:token}" },
    "agents": "all"
  }
]
```

- `command` is `node` (script in `args`, relative to the package root) or an
  executable in the package. `env` values may use `${setting:<key>}` (secrets
  included). `agents` is `"all"` or a list such as `["claude_code", "codex"]`.
- Write the server in `src/mcp/<name>.ts`; the build bundles it to
  `dist/mcp/<name>.js` (the `mcp` template has a dependency-free stdio server).
- A `session.open.before` hook can switch your own servers per session:
  `return { mcp: [{ id: "main", enabled: false }] }`, or add `env`.

## 11. Settings, storage, secrets

```json
"settings": {
  "version": 1,
  "fields": [
    { "key": "baseUrl", "type": "string", "title": { "en": "Server URL" }, "required": true },
    { "key": "token", "type": "string", "title": { "en": "API token" }, "secret": true },
    { "key": "limit", "type": "integer", "title": { "en": "Limit" }, "default": 20, "min": 1, "max": 100 },
    { "key": "mode", "type": "string", "title": { "en": "Mode" }, "enum": ["fast", "full"], "default": "fast" }
  ]
}
```

- Field `type`: `string`, `number`, `integer`, `boolean`; also `description`,
  `placeholder`, `enum` + `enumTitles`, `multiline`, `required`, `min`/`max`.
  A `secret` field is a string with no `default` and no `enum`.
- Read with `codeg.settings.initial` / `await codeg.settings.get()` and follow
  `codeg.settings.onDidChange`. Validate values yourself; they come from a form.
- Raise `version` when stored settings would no longer fit; with
  `"migrate": true` export `migrateSettings(params, { codeg })` from the
  definition (only `codeg.log` and `codeg.settings.get` work there; return the
  new values, never secrets).

## 12. Check, load, debug

1. `npm run build`.
2. `codeg-cli extension validate dist` — manifest, files, rules, grants and
   fingerprint, plus a hint listing host methods Codeg does not have. Exit
   code 1 means errors; fix them all. `--official` also applies size limits
   like the official center's, but its built-in numbers (64 MiB per package,
   32 MiB per platform runtime) are above what the center currently accepts
   (24 MiB for both): keep an official upload under 24 MiB. `--json` for
   machine output.
3. `codeg-cli extension dev dist` — links the folder as `dev:<id>`. It first
   shows the grants and asks for consent on the terminal; without a terminal
   it fails asking for `--yes`. **`--yes` consents on the user's behalf: show
   the user the grants `validate` printed and get their go-ahead first, or ask
   them to run `dev` themselves or use Harness › Extensions › Install
   extension › Load a local folder (development).** From an agent shell add
   `--no-follow` (otherwise it follows the log until Ctrl-C and unlinks on
   exit). An installed extension with the same id is paused while the link
   exists.
4. `codeg-cli extension logs dev:<id>` (`-f` to follow) — the process's log:
   your `codeg.log` lines, its stderr, crashes, refused calls.
5. Drive it without the UI:
   `codeg-cli extension emit dist turn.completed --data '{"agent":"claude_code","origin":"prompt","stopReason":"end_turn"}'`
   and `codeg-cli extension request dist main refresh --input '{}'`
   (`--data`/`--input` also take `@file.json`).
6. `codeg-cli extension list` shows what is installed and linked.

Common failures: `Needs Node.js …` (no matching Node 20+ on the backend);
a `required` setting with no value (the extension cannot run until the user
fills it in); a handler that never
runs (not declared in the manifest, its capability missing, or registered
after `activate` returned); `invalid_state` (a state-changing call inside a
hook, or awaited inside `activate`); `capability_denied`; a bundle that fails
to load (`"type": "module"` in a `package.json` above it, or an import esbuild
left external).

## 13. Tests

```ts
import { describe, expect, it } from "vitest"
import { createTestHost } from "@codeg/extension/testing"
import extension from "../src/index.js"

describe("my extension", () => {
  it("adds context to prompts", async () => {
    const host = createTestHost({ grantedCapabilities: ["hooks:prompt"], settings: { baseUrl: "https://x" } })
    await host.load(extension)
    const out = await host.runHook("prompt.before", {
      agent: "claude_code", kind: "prompt", origin: { kind: "user" }, text: "fix PROJ-1",
    })
    expect(out?.append?.[0]?.visible).toBe(false)
    await host.unload()
  })
})
```

`createTestHost({ grantedCapabilities, settings, secrets, locale, mode, … })`
runs the real SDK runtime against a fake Codeg that checks capabilities and
the hook rule like Codeg does. Then: `load(extension)`, `runHook`,
`emit(event, payload)`, `invokeCommand(id, args?)`,
`requestPanel(panel, name, input?, context?)`, `callTool(tool, input,
conversationId?)`, `setSettings(values)`, `migrateSettings(params)`;
`mock(method, valueOrFunction)` for host methods (`storage`, `settings.get`
and `secrets` work in memory); `calls(method?)`, `assertCalled(method,
params?)`, `assertNotCalled(method)`; `statusBar`, `navBadges`, `panelPosts`,
`logs`, `storage`, `secrets`; `unload()`. Add `vitest` to `devDependencies`
and a `"test": "vitest run"` script if the project has none.

## 14. Declarative contributions (no process)

```json
"contributes": {
  "themes": [{ "id": "dusk", "title": { "en": "Dusk" },
               "light": { "background": "#fafafa", "primary": "hsl(250deg 60% 50%)" },
               "dark": { "background": "#1b1d2b", "primary": "oklch(0.7 0.15 260 / 90%)", "radius": "0.625rem" } }],
  "terminalThemes": [{ "id": "dusk", "title": { "en": "Dusk" },
                       "dark": { "background": "#1b1d2b", "foreground": "#e5e7eb", "brightBlue": "#93c5fd" } }],
  "quickMessages": [{ "id": "explain", "title": { "en": "Explain" }, "content": "Explain this code step by step." }],
  "automationTemplates": [{ "id": "daily", "title": { "en": "Daily summary" }, "prompt": "Summarize yesterday's commits.",
                            "trigger": "schedule", "cron": "0 9 * * *" }],
  "agents": [{ "id": "my-agent", "name": "My agent",
               "distribution": { "npx": { "package": "@acme/my-agent-acp@1.2.3" } } }]
}
```

- Theme tokens: `background`, `foreground`, `card`, `card-foreground`,
  `popover`, `popover-foreground`, `primary`, `primary-foreground`,
  `secondary`, `secondary-foreground`, `muted`, `muted-foreground`, `accent`,
  `accent-foreground`, `destructive`, `border`, `input`, `ring`, `chart-1`…`chart-5`,
  `sidebar`, `sidebar-foreground`, `sidebar-primary`,
  `sidebar-primary-foreground`, `sidebar-accent`, `sidebar-accent-foreground`,
  `sidebar-border`, `sidebar-ring`, `radius` (a length). Colours: `#rgb`,
  `#rrggbb`, `#rrggbbaa`, `rgb()`, `hsl()`, `oklch()`.
- Terminal keys are xterm's (`foreground`, `background`, `cursor`, …,
  `black`…`white`, `brightBlack`…`brightWhite`), hex only.
- Agents use the ACP registry's format with exactly one `distribution`:
  `npx` / `uvx` (exact versions only), `binary` (per platform `archive`,
  `sha256`, `cmd`) or `bundled` (`node` script or `binary` per platform in
  the package). Codeg names the agent `ext~<extension id>~<agent id>`.

## 15. Package and publish

- `codeg-cli extension pack dist` writes `<id>-<version>.zip` (`-o FILE`) and
  prints its `contentSha256`: upload it to the official center, a GitHub
  release asset named `codeg-extension.zip`, or any URL.
- npm: `npm run build`, optionally `npm pack ./dist` and
  `codeg-cli extension pack dist --npm <tgz>` to check the tarball, then
  `npm publish ./dist` (never the project root).
- Installs: `codeg-cli extension install npm:@scope/pkg[@version]`,
  `github:owner/repo[/dir][#ref]`, an archive URL (`#sha256=…` optional) or
  an absolute folder; `update <id>`, `uninstall <id>`. Bump `version` for
  every release.

## 16. Before you finish

- [ ] `npm run build` succeeded and `codeg-cli extension validate dist` reports
      no errors (and no unknown-method hints you did not expect).
- [ ] Every hook, event, command, tool, status bar item and panel request the
      code registers is declared in the manifest, with its capability.
- [ ] No host call is awaited in `activate`; no state-changing call happens
      inside a hook; `permission.request` returns ACP decisions.
- [ ] The extension was loaded with `dev` (with the user's consent) and its
      log shows it activating without errors; the feature was exercised
      (`emit`, `request`, or in the UI) and the log checked again.
- [ ] Tests (`createTestHost`) cover the hooks and handlers you wrote.

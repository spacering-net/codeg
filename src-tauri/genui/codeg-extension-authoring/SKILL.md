---
name: codeg-extension-authoring
description: Write, test and load Codeg extensions with the @spacering-net/codeg-extension SDK and the codeg-cli extension commands — the codeg-extension.json manifest, hooks (session.open.before, prompt.before, permission.request, hostTool.before, worktree.create.before, workspace.open.before, conversation.create.before), events, commands, declarative and iframe panels with page header actions, mount points (slash commands, composer, session and workspace actions, tool renderers, attachment sources, file viewers, sidebar views, timeline items, workspace badges, new-workspace items, usage sources), model tools, MCP servers, settings, storage, secrets, themes. Use when the user asks to create, change, fix or package a Codeg extension.
---

# Writing a Codeg extension

A Codeg extension is a folder (the **package**) with a `codeg-extension.json`
manifest at its root. It may contribute declarative things (themes, terminal
colours, quick messages, automation templates, agents, MCP servers) and, with
a `runtime`, run its own Node.js process that handles hooks, events, commands,
panel requests, mount point requests and model tools, and calls Codeg's host
API through the SDK `@spacering-net/codeg-extension`.

This file covers **host API 1.4**: SDK `@spacering-net/codeg-extension` 1.4
and Codeg 0.54.0, the first Codeg with extensions.

Ground rules:

- **Check everything with the tools before you call it done.** After every
  change: build, then `codeg-cli extension validate dist`, then load it with
  `codeg-cli extension dev` and read its log. Never report an extension as
  working on the strength of reading your own code.
- **Use only what exists.** Every manifest field, capability, hook, event,
  contribution kind and host method below is the complete list for host API
  1.4. Codeg refuses a
  manifest with a field, capability, hook, event or contribution kind it does
  not know. Do not invent `codeg.*` methods; when unsure, look in
  `node_modules/@spacering-net/codeg-extension/dist/index.d.ts` (the SDK's types are the
  truth) or run `validate`, which flags host methods Codeg does not have.
- **Run the CLI as `"${CODEG_CLI:-codeg-cli}"`.** Inside Codeg's terminals and
  agent processes `CODEG_CLI` holds the full path of Codeg's own
  `codeg-cli` (a development build calls it `codeg-cli-dev`). The examples
  below write `codeg-cli` for short.
- **The Extensions switch must be on** (Settings › General › Experimental ›
  Extensions) for `dev`, `unlink`, `logs`, `emit`, `request`, `install` and
  friends, and **Command-line access** (Settings › System) too. `init`,
  `validate` and `pack` work offline.
- **Those online commands work only on the machine Codeg's backend runs
  on.** They use its local channel; with `--url` or `CODEG_URL` (a Codeg
  server elsewhere) they are refused. Inside Codeg's own terminals and agent
  processes that is already the case. When Codeg is a server or Docker
  deployment, the extension folder must be on that machine too.
- **Capabilities limit the host API, not the code.** An extension's Node.js
  process (or native binary, or MCP server) runs as the operating system
  account Codeg's backend runs as: it can read and write that account's
  files, start programs and use the network, whatever its capabilities say.
  Say so when you ask the user to consent to loading it (§13).

## 1. Workflow

```sh
codeg-cli extension init my-board --template panel --id acme.my-board
cd my-board
npm install
npm run build                       # writes the package into dist/
codeg-cli extension validate dist   # fix every error it reports
codeg-cli extension dev dist --no-follow   # load into the running Codeg (asks consent; see §13)
codeg-cli extension logs dev:acme.my-board # read the process's log
codeg-cli extension unlink acme.my-board   # when done: remove the link (see §13)
```

- Templates: `panel` (default: a declarative panel answered by the process),
  `hook` (`prompt.before` and `turn.completed`), `mcp` (an MCP server, no
  process), `theme` (an interface theme and terminal colours, no code).
- `init [DIR] [--template T] [--id <publisher>.<name>] [--force] [--json]`:
  `DIR` defaults to the current folder and must be empty unless `--force`
  (which keeps existing files). Without `--id` the id is `local.<folder>`;
  pick a real publisher.
- The project's `package.json` takes the SDK, `@spacering-net/codeg-extension`,
  from npm. Only when the user asks for an SDK they built themselves, run
  `init` with `CODEG_EXT_SDK_SPEC` set to its `file:` path (it replaces the
  npm version range).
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
  src/ui/<name>.html + .ts iframe panel pages -> dist/ui/<name>.html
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
  builds every iframe panel (§8.2), and writes `dist/package.json` (name,
  version, `files`).

## 3. The manifest

```json
{
  "format": 1,
  "id": "acme.my-board",
  "version": "0.1.0",
  "codeg": ">=0.54.0",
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

- Required: `format: 1`, `id`, `version` (SemVer; the same as
  `package.json`'s, §16), `codeg` (version comparators such as `>=0.54.0`),
  `api: 1`, `title`.
- **`codeg`** says which Codeg releases the extension works on. Extensions
  exist from Codeg 0.54.0 (host API 1.4), so never write a lower bound than
  `>=0.54.0`; keep what `init` wrote (`>=` the version of the `codeg-cli`
  that ran it). When the code uses something a later Codeg added (a method,
  hook, event or contribution that is not in this file), raise the lower
  bound to that release, or check `codeg.has("namespace/method")` before the
  call. A range that excludes the Codeg in use fails `validate`.
- Optional: `description`, `icon` (a package image or a
  [Lucide](https://lucide.dev/icons/) name), `runtime`, `capabilities`,
  `contributes`, `recommends` (`[{ "ref": "<publisher>/<name>" }]`; accepted,
  but Codeg does nothing with it yet).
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

**`contributes` keys** (only these exist): `settings` (§12), `tools` (§9),
`commands` and `statusBar` (§7), `panels` (§8), `hooks` (§5), `events`
(§6), `mcp` (§11), `agents`, `themes`, `terminalThemes`, `quickMessages`
and `automationTemplates` (§15), and the mount points `timelineItems`,
`toolRenderers`, `slashCommands`, `attachmentSources`, `composerActions`,
`sessionActions`, `workspaceActions`, `workspaceBadges`, `fileViewers`,
`sidebarViews`, `newWorkspaceItems` and `usageSources` (§10).

**Needs `runtime`**: hooks, events, commands, tools, status bar items, a
navigation badge, a declarative panel without `entry`, `settings.migrate`,
and the mount points `timelineItems`, `toolRenderers`, `slashCommands`,
`attachmentSources`, `workspaceBadges`, `newWorkspaceItems` and
`usageSources` (§10).

**Capabilities** (only these exist) and the host methods they allow, by wire
name:

| Capability | Gives |
| --- | --- |
| `conversations:read` | `conversations/list`, `conversations/get`, `conversations/messages` |
| `conversations:write` | `conversations/create`, `conversations/sendPrompt`, `conversations/cancel` |
| `permissions:respond` | `permissions/respond` |
| `folders:read` | `folders/list`, `folders/get`, `git/status`, `git/head` |
| `tasks:read` | `tasks/list`, `tasks/get` |
| `tasks:write` | `tasks/create`, `tasks/start`, `tasks/cancel`, `tasks/addNote` |
| `automations:read` | `automations/list` |
| `automations:write` | `automations/create`, `automations/runNow` |
| `notify` | `notify/system`, `notify/toast`, `notify/channel` |
| `agents:read` | `agents/list` |
| `usage:read` | `usage/summary` |
| `timeline:write` | `conversations/appendTimelineItem`, `conversations/removeTimelineItem` (§10) |
| `hooks:session` `hooks:prompt` `hooks:permission` `hooks:hostTool` | the session, prompt, permission and host tool hooks (§5) |
| `hooks:workspace` | `worktree.create.before`, `workspace.open.before`, `conversation.create.before` (§5) |
| `events:session` `events:turn` `events:tool` `events:permission` `events:task` `events:automation` `events:git` `events:conversation` `events:workspace` | the events (§6) |

No capability: `ui/openPanel`, `ui/panelPost`, `ui/statusBar`, `ui/navBadge`,
`storage/get`, `storage/set`, `storage/delete`, `storage/keys`,
`settings/get`, `secrets/get`, `secrets/set`, `secrets/delete` and `log`.
Ask only for what the code uses: every capability is shown to the user, and a
call without one fails with `capability_denied`.

## 4. The process

```ts
// src/index.ts
import { defineExtension } from "@spacering-net/codeg-extension"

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
- `codeg.onDidChangeLocale((locale) => …)` (SDK 1.1.0+): the user switched
  Codeg's language; `codeg.locale` already says the new one. Write again in
  it what the process showed (status bar text, panel state).
- **Host API**: the method `<namespace>/<method>` is
  `codeg.<namespace>.<method>(params, { signal, timeoutMs }?)` (also
  `codeg.call("namespace/method", params)`; `codeg.has("namespace/method")`
  says whether this Codeg grants it). `ui/panelPost`, `ui/statusBar`,
  `ui/navBadge` and `log` have friendlier helpers: `codeg.panels.post`,
  `codeg.statusBar.set`, `codeg.nav.setBadge`, `codeg.log.info` (§7, §8). By
  namespace:
  - `codeg.conversations`: `list({ folderId?, limit?, cursor? })`,
    `get({ id })`, `messages({ id, … })`,
    `create({ folderId, agent, model?, mode?, title? })` → `{ id }`,
    `sendPrompt({ id, text, attachments? })` → `{ kind: "sent" } | { kind: "denied", reason }`,
    `cancel({ id })`;
  - `codeg.permissions.respond({ … })`; `codeg.folders.list/get`;
    `codeg.git.status/head` (`status` lists at most 10,000 entries and says
    `truncated: true` past that); `codeg.tasks.list/get/create/start/cancel/addNote`;
    `codeg.automations.list/create/runNow`; `codeg.agents.list()`;
    `codeg.usage.summary({ … })`;
  - `codeg.notify.toast({ message, title?, tone?, open? })`,
    `codeg.notify.system({ … })`, `codeg.notify.channel({ … })`; the three
    share one rate limit per extension (a burst of 5, then 1 per second;
    past it `rate_limited`);
  - `codeg.ui.openPanel({ panel, placement?, folderId? })`;
  - `codeg.storage.get({ key })` → `{ found, value? }`,
    `set({ key, value })`, `delete({ key })`, `keys({ prefix? })` → `{ keys }`;
    values are JSON, at most 256 KiB each (`invalid_params` past it); keys
    and values together at most 5 MiB and 10,000 keys per extension (a `set`
    past that fails with `rate_limited` and changes nothing); not encrypted;
  - `codeg.secrets.get({ key })` → `{ value? }`, `set({ key, value })`,
    `delete({ key })`; OS keyring, at most 2 KiB each;
  - `codeg.settings.get()` → `{ values }`, `codeg.settings.initial` (the
    values at start, secrets included), `codeg.settings.onDidChange(({ values }) => …)`;
  - `codeg.conversations.appendTimelineItem` / `removeTimelineItem`
    (`timeline:write`, §10).

  The exact params of every method are in the SDK's types
  (`ListMessagesParams`, `CreateTaskParams`, …, all exported from
  `@spacering-net/codeg-extension`); read them instead of guessing field names.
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
| `worktree.create.before` | `hooks:workspace` | `folderId?`, `repositoryPath`, `path`, `branch`, `origin` | `path?` (absolute, not existing yet, no `.`/`..`, not inside `.git`; taken means the creation fails), `deny?` |
| `workspace.open.before` | `hooks:workspace` | `path` (a folder about to be opened by its path) | `path?` (an existing folder, not inside `.git`), `deny?` |
| `conversation.create.before` | `hooks:workspace` | `agent`, `folderId?`, `kind` (`regular`/`delegation`), `parentConversationId?`, `title?`, `origin?` | `title?` (≤ 200 characters); no `deny` |

`origin` is `{ kind, instance? }` with `kind` one of `user`, `automation`,
`task`, `chatChannel`, `assistant`, `delegation`, `cli`, `extension`.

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
  (defaults `pass`, 3000). `conversation.create.before` cannot deny, so its
  `onError` must stay `pass`. A throw, timeout or wrongly shaped field counts as
  a failure and `onError` decides. An extension's allow is turned into `ask`
  when any handler in the chain failed.
- **A hook handler, and whatever it starts until it returns (across awaits
  and timers), may only call read-only methods, `log`, `notify/*`, `ui/*`,
  `storage/*`, `settings/get` and `secrets/*`.** Anything that changes state
  (`conversations/sendPrompt`, `tasks/addNote`, …) fails with
  `invalid_state`: return from the hook first, then call (or do it from an
  event). The rule is per call (host API 1.4): an event handler, command or
  panel request running at the same time calls as usual.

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
| `events:workspace` | `workspace.opened`, `workspace.closed`, `workspace.archived` (`folderId`, `path`, `origin?`); `worktree.created`, `worktree.archived` (`folderId?`, `repositoryFolderId?`, `path`, `branch?`, `origin`; only worktrees Codeg made); `conversation.created` (`conversationId`, `folderId?`, `agent`, `kind`, `parentConversationId?`, `title?`, `origin?`) |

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
page); empty only for a panel used just by a sidebar view, file viewer or
timeline item (§10). `nav` (needs `page`, one panel per extension) adds a
sidebar row; `nav.badge` needs `runtime` and keeps the process running.

**Page header actions** (`actions`, at most 3, on a panel with the `page`
placement): icon buttons Codeg draws in the window's top-right corner while
the panel is shown as a page.

```json
"actions": [
  { "id": "sync", "title": { "en": "Sync now" }, "icon": "refresh-cw", "command": "sync" },
  { "id": "queue", "title": { "en": "Queue" }, "icon": "list" }
]
```

- With `command` (one of `contributes.commands`) the click runs it, with no
  arguments. Without `command` the panel must be `"ui": "frame"`: the click
  goes to the page's frame, which hears it with `codeg.onAction((id) => …)`
  and sets the button's state with
  `codeg.call("ui/setPageAction", { id, badge?, disabled?, busy? })`
  (omitted fields keep theirs; a badge of `0` or `null` removes it).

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
  `@spacering-net/codeg-extension/spec`). They are the components of Codeg's chat cards,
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
  (`url`), `codeg.copy` (`text`), `codeg.launchPanel` (`panel`,
  `placement?`, `launch?`: opens one of the extension's own panels; a frame
  panel finds `launch` in `context.launch`; press only).
- `/codeg/context` is the window's `{ folderId, conversationId }` (strings
  or `null`; no folder in chat mode), read-only. It changes when the panel
  appears and on each folder or conversation switch, so
  `"watch": { "/codeg/context": { "action": "codeg.request", "params": { "name": "load", "resultPath": "/view" } } }`
  reloads the panel for where the window is (the handler gets the same
  values as `where`). Never write under `/codeg`.
- Build specs in code with `@spacering-net/codeg-extension/spec`: `spec(root, elements, state?)`,
  `createSpec().add(key, el).state(s).build(root)`, `element(type, props, children?)`,
  `state(path)`, `bindState(path)`, `item(field)`, `request(name, input?)`,
  `hostAction("codeg.openUrl", { url })`, `statePatch({...})`. `spec()`
  throws on a missing child or a cycle.

### 8.2 iframe panels (`"ui": "frame"`)

`entry` is one self-contained HTML file under `ui/` (`"entry": "ui/board.html"`,
scripts and styles inlined), shown in a sandboxed iframe. In the page:

```ts
// src/ui/board.ts, bundled (as an IIFE, so no top-level await) and inlined into ui/board.html
import { connect, type FrameContext } from "@spacering-net/codeg-extension/frame"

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

- **Window methods** the Codeg window answers itself (no capability; check
  with `codeg.has(…)`): `ui/openUrl` (`{ url }`, http(s)/mailto/tel, the
  user confirms → `{ opened }`), `ui/open` (`{ kind: "conversation" |
  "task" | "folder", id }`), `ui/launchPanel` (`{ panel, placement?,
  launch? }`, `launch` ≤ 4096 bytes of JSON), `ui/setPageAction` (above).
- **Launch values**: a panel opened by `ui/launchPanel` or `codeg.launchPanel`
  gets `{ id, data }` in `codeg.context.launch` (first context, or a later
  `onContext`); each launch has a new `id`, act on an `id` once.
- A frame may call the host methods its extension's capabilities allow,
  except the process-only ones (`permissions/respond`, `ui/panelPost`,
  `ui/statusBar`, `ui/navBadge`, `settings/get`, `secrets/*`, `log` and the
  timeline methods: ask the process with `codeg.request`). A sandboxed
  frame cannot open links, use `localStorage` or show toasts itself: use
  `ui/openUrl`, `storage/*` and `notify/toast`.
- **UI kit** (optional, React 19): `@spacering-net/codeg-extension/ui` has
  Codeg's own components (`Button`, `Card`, `Badge`, `Select`, `Dialog`,
  `Table`, …) and `cn`, `/ui/markdown` has `Markdown`; import
  `@spacering-net/codeg-extension/ui/styles.css` once. Add `react` and
  `react-dom` 19 to the project and bundle them in.

The template's `build.mjs` builds every `"ui": "frame"` panel of the
manifest: for `"entry": "ui/board.html"` it bundles `src/ui/board.ts` for the
browser (an IIFE, minified) and inlines it before `</body>` of
`src/ui/board.html` (keep a `<div id="root"></div>` and a `</body>` there; a
bare page is used when the file is missing), writing `dist/ui/board.html`.
A page without a `.ts` script is copied as it is. Nothing to add to the build.
A frame panel makes the extension a code extension even without `runtime`;
`request` needs `runtime`.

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

## 10. Mount points

Places in Codeg's own interface an extension can add to. Each is a
`contributes` key holding a list of entries with an `id` (unique within the
key) and exactly the fields its table row lists (every other field is
refused; `toolRenderers` has no `title`).

**Actions** (no process needed for these themselves) take a mount action:
exactly one of `{ "command": "<commands id>", "args"?: … }`,
`{ "panel": "<panel id>" }` (the panel needs a placement) or, in composer
actions only, `{ "insertText": "…" }` (inserted at the caret). A command with
no `args` gets the place's `{ conversationId?, folderId? }`.

| Key | At most | Entry | Shown |
| --- | --- | --- | --- |
| `composerActions` | 4 | `id`, `title`, `icon?`, and `action` or `menu` (≤ 16 of `{ id, title, action }`) | buttons in the message composer |
| `sessionActions` | 8 | `id`, `title`, `icon?`, `placements?` (`header`, `menu`; default both), `action` (`command` or `panel`) | a conversation's header and its menu in the sidebar |
| `workspaceActions` | 4 | `id`, `title`, `icon?`, `action` (`command` or `panel`) | the workspace title bar (not in chat mode) |
| `sidebarViews` | 2 | `id`, `title`, `icon?`, `panel` (any `ui`; needs no placement) | a view in the sidebar |
| `fileViewers` | 8 | `id`, `title`, `patterns` (1–16 globs over the path inside the folder), `panel` (a `frame` panel), `writable?` | "Open with" for matching text files |

A file viewer's frame reads the file with
`callMount(codeg, "fileViewer/read", {})` → `{ path, content, revision,
writable }` and, when `writable`, writes with
`callMount(codeg, "fileViewer/write", { content, baseRevision, save? })` →
`{ revision }` (`conflict` when the file changed meanwhile). `callMount`
comes from `@spacering-net/codeg-extension/frame` (SDK 1.4.1 or later; it
types the calls `codeg.call` does not take).

**Answered by the process** (need `runtime`; Codeg starts the process on
demand). Register each with
`codeg.contrib.handle(kind, id, (input, { kind, id }) => result)` in
`activate`; Codeg checks the result against the kind's limits and waits at
most 30 s. Without a handler the request fails with `not_found`.

| Key | At most | Entry | `contrib.handle` kind: input → result |
| --- | --- | --- | --- |
| `slashCommands` | 16 | `id`, `name` (1–32 of `a-z`, `0-9`, `-`), `title`, `description?`, `scope?` (`any`/`workspace`/`conversation`) | `slashCommand`: `{ args, draft, conversationId?, folderId? }` → `{ kind: "clear" }`, `{ kind: "insertText", text }`, `{ kind: "replaceDraft", text }`, `{ kind: "runCommand", command, args? }` or `{ kind: "openPanel", panel }`; never sent to the agent |
| `attachmentSources` | 4 | `id`, `title`, `icon?`, `placeholder?` | `attachmentSearch`: `{ query, conversationId?, folderId? }` → `{ items: [{ id, title, description? }] }` (≤ 50); `attachmentResolve`: `{ itemId, … }` → `{ name, text, mimeType? }` (text ≤ 1 MiB) |
| `toolRenderers` | 16 | `id` (no `title`), `tools?` (names, a trailing `*` matches the rest), `kinds?` (`read`, `edit`, `command`, `search`, `fetch`, `mcp`, `think`, `other`): 1–16 entries in `tools` and `kinds` together; `phases?` (`running`, `completed`; default both) | `toolRender`: `{ conversationId, toolCallId, phase, tool: { name?, kind, title, status, rawInput?, output?, … } }` → `{ kind: "keep" }`, `{ kind: "omit" }` or `{ kind: "replace", spec }` (a §8.1 spec); display only |
| `workspaceBadges` | 1 | `id`, `title` | `workspaceBadges`: `{ folderIds }` → `{ badges: { [folderId]: { text (≤ 12), tone?, tooltip? } } }` |
| `newWorkspaceItems` | 4 | `id`, `title`, `description?`, `control` (`select`/`toggle`/`search`), `targets?` (`workspace`, `worktree`) | `newWorkspaceOptions`: `{ draft, query? }` → `{ options: [{ value, title, description? }] }` (≤ 100); `newWorkspaceApply`: `{ draft, value }` → `{ patch: { path?, branch?, baseRef? } }` |
| `usageSources` | 4 | `id`, `title`, `icon?` | `usageReport`: `{}` → `{ accounts: [{ id, label, plan?, windows: [{ id, label, usedPercent, resetsAt?, durationMins? }], balances: [{ id, label, unit, used?, remaining?, limit? }] }] }`, shown on the usage limits page |

```ts
codeg.contrib.handle("slashCommand", "issue", (input) => ({
  kind: "insertText",
  text: `PROJ-${input.args.trim()}`,
}))
```

**Timeline items** (`timelineItems`, at most 16, need `timeline:write` and
`runtime`): `{ id, title, spec? }` (a `.json` declarative spec) or
`{ id, title, panel }` (a `frame` panel), exactly one. The process adds an
item to a conversation with
`codeg.conversations.appendTimelineItem({ conversationId, kind, id, data })`
(`kind` = the entry's `id`; `data` ≤ 64 KiB of JSON becomes the spec's state,
a non-object under `value`; the same `kind` and `id` again replaces its
`data`; at most 64 items per extension per conversation, past that
`rate_limited`)
and removes it with `removeTimelineItem({ conversationId, kind, id })`. Not
from inside a hook. A frame panel reads its item with
`callMount(codeg, "timelineItem/read", {})`.

Test with `host.requestContrib(kind, id, input)` (§14).

## 11. MCP servers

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

## 12. Settings, storage, secrets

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

## 13. Check, load, debug

1. `npm run build`.
2. `codeg-cli extension validate dist` — manifest, files, rules, grants and
   fingerprint, plus a hint listing host methods Codeg does not have. Exit
   code 1 means errors; fix them all. `--official` also applies the official
   center's size limits (24 MiB per package and per platform runtime, 2000
   files, 256 KiB per panel spec). `--json` for machine output.
3. `codeg-cli extension dev dist` — links the folder as `dev:<id>`. It first
   shows the grants and asks for consent on the terminal; without a terminal
   it fails asking for `--yes`. **`--yes` consents on the user's behalf: show
   the user the grants `validate` printed, tell them the code will run with
   all the permissions of the operating system account Codeg's backend runs
   as (capabilities only limit the host API),
   and get their go-ahead first, or ask them to run `dev` themselves or use
   Harness › Extensions › Install extension › Load a local folder
   (development).** From an agent shell add `--no-follow` (otherwise it
   follows the log until Ctrl-C and unlinks on exit).
   **An installed extension with the same id is paused while the link
   exists** — the user's real copy stops working until you unlink.
4. `codeg-cli extension logs dev:<id>` (`-f` to follow) — the process's log:
   your `codeg.log` lines, its stderr, crashes, refused calls.
5. Drive it without the UI:
   `codeg-cli extension emit dist turn.completed --data '{"agent":"claude_code","origin":"prompt","stopReason":"end_turn"}'`
   and `codeg-cli extension request dist main refresh --input '{}'`
   (`--data`/`--input` also take `@file.json`).
6. `codeg-cli extension list` shows what is installed and linked (the
   STATUS column says `paused` for an installed copy a link paused).
7. **Unlink when you are done:** `codeg-cli extension unlink <id>` (or
   `dev:<id>`) removes the link a `--no-follow` left; the installed copy it
   paused starts again. Run `codeg-cli extension list` afterwards: no
   `dev:<id>` row, and the installed `<id>` (if any) no longer `paused`.
   Leave the link in place only when the user asks to keep testing it.

Common failures: `Needs Node.js …` (no matching Node 20+ on the backend);
a `required` setting with no value (the extension cannot run until the user
fills it in); a handler that never
runs (not declared in the manifest, its capability missing, or registered
after `activate` returned); `invalid_state` (a state-changing call inside a
hook, or awaited inside `activate`); `capability_denied`; a bundle that fails
to load (`"type": "module"` in a `package.json` above it, or an import esbuild
left external).

## 14. Tests

```ts
import { describe, expect, it } from "vitest"
import { createTestHost } from "@spacering-net/codeg-extension/testing"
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
conversationId?)`, `requestContrib(kind, id, input)` (§10), `setSettings(values)`, `migrateSettings(params)`;
`mock(method, valueOrFunction)` for host methods (`storage`, `settings.get`
and `secrets` work in memory); `calls(method?)`, `assertCalled(method,
params?)`, `assertNotCalled(method)`; `statusBar`, `navBadges`, `panelPosts`,
`logs`, `storage`, `secrets`; `unload()`. Add `vitest` to `devDependencies`
and a `"test": "vitest run"` script if the project has none.

## 15. Declarative contributions (no process)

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

## 16. Package and publish

- `codeg-cli extension pack dist` writes `<id>-<version>.zip` (`-o FILE`) and
  prints its `contentSha256`: upload it to the official center, a GitHub
  release asset named `codeg-extension.zip`, or any URL.
- npm: `npm run build`, `npm pack ./dist` and
  `codeg-cli extension pack dist --npm <tgz>` to check the tarball, then
  `npm publish ./dist` (never the project root).
- **One version, two files**: `version` in `codeg-extension.json` and in the
  project's `package.json` must be the same. npm publishes the one (and
  Codeg's update check reads it), Codeg installs and shows the other. The template's build stops when
  they differ, `pack --npm` refuses such a tarball and `validate` warns.
- Installs: `codeg-cli extension install npm:@scope/pkg[@version]`,
  `github:owner/repo[/dir][#ref]`, an archive URL (`#sha256=…` optional) or
  an absolute folder; `update <id>`, `uninstall <id>`. Bump `version` (in
  both files) for every release.

## 17. Before you finish

- [ ] `npm run build` succeeded and `codeg-cli extension validate dist` reports
      no errors (and no unknown-method hints you did not expect).
- [ ] Every hook, event, command, tool, status bar item and panel request the
      code registers is declared in the manifest, with its capability.
- [ ] No host call is awaited in `activate`; no state-changing call happens
      inside a hook; `permission.request` returns ACP decisions.
- [ ] The extension was loaded with `dev` (with the user's consent) and its
      log shows it activating without errors; the feature was exercised
      (`emit`, `request`, or in the UI) and the log checked again.
- [ ] Tests (`createTestHost`) cover the hooks and handlers you wrote, and
      `npm test` passes.
- [ ] The development link is gone (`codeg-cli extension unlink <id>`, then
      `codeg-cli extension list`: no `dev:<id>`, the installed copy not
      `paused`), unless the user asked to keep it.
- [ ] `codeg` in the manifest is `>=0.54.0` or higher (higher when the code
      needs a later Codeg), never copied from an older example.
- [ ] For a release: `version` bumped in `codeg-extension.json` and
      `package.json` alike; `validate --official` and `pack` (or
      `pack --npm <tgz>`) checked the very files you publish.

---
name: codeg-extension-authoring
description: Write, test and load Codeg extensions — the codeg-extension.json manifest, the @spacering-net/codeg-extension SDK and the codeg-cli extension commands; hooks, events, commands, panels (declarative and iframe), mount points, model tools, MCP servers, settings, storage, secrets, themes. Use when the user asks to create, change, fix or package a Codeg extension.
---

# Writing a Codeg extension

A Codeg extension is a folder (the **package**) with a `codeg-extension.json`
manifest at its root. It may contribute declarative things (themes, quick
messages, agents, MCP servers, …) and, with a `runtime`, run a Node.js process
that handles hooks, events, commands, panel requests and model tools and calls
Codeg's host API through the SDK `@spacering-net/codeg-extension`.

This file covers **host API 1.8**: SDK `@spacering-net/codeg-extension` 1.8.
Codeg 0.54.0 was the first with extensions; what came later says so.

**How to read it.** Read this part and §17 (the checklist) first, whole.
Then read, whole, every section for what you build — `rg -n '^##' SKILL.md`
lists them:

| Building | Sections |
| --- | --- |
| any extension | §1 workflow, §2 project, §3 manifest, §13 check and load |
| code that runs (`runtime`) | §4 process, §14 tests |
| a panel or any other UI | §8 panels (and §10 mount points) |
| hooks, events, commands, status bar | §5, §6, §7 |
| model tools, MCP servers, settings | §9, §11, §12 |
| themes, agents, quick messages | §15 |
| a release | §16 |

## Rules

- **Check with the tools before you call it done.** After every change:
  build, `codeg-cli extension validate dist`, load with `dev`, read the log
  (§13). Never report an extension as working from reading your own code.
- **Use only what exists.** The manifest fields, capabilities, hooks, events,
  contribution kinds and host methods here are all of them for host API 1.8;
  Codeg refuses anything else. Exact shapes are the SDK's types
  (`node_modules/@spacering-net/codeg-extension/dist/index.d.ts`: `HookMap`,
  `EventMap`, `HostMethods`, `ContribKinds`, …): read them, never guess a
  field or invent a `codeg.*` method.
- **Look like Codeg.** For UI, prefer a declarative panel (§8.1): it is drawn
  with Codeg's own components, nothing to style. When you need an iframe
  panel, start from `codeg-cli extension init --template frame` and draw
  every control — buttons, inputs, selects, checkboxes, tabs, cards, dialogs,
  tables — with the UI kit `@spacering-net/codeg-extension/ui`, from the
  first version; never native `<select>` or hand-styled controls. Codeg's
  theme (colours, font, zoom, radius) comes with `connect()`; your own CSS
  does layout only (§8.2).
- **Run the CLI as `"${CODEG_CLI:-codeg-cli}"`** (Codeg's own `codeg-cli`
  in its terminals and agents). Examples write `codeg-cli`.
- `dev`, `unlink`, `logs`, `emit`, `request`, `install` need the Extensions
  switch (Settings › General › Experimental) and Command-line access
  (Settings › System) on, and run only on the machine Codeg's backend runs
  on (a server or Docker Codeg needs the folder there). `init`, `validate`
  and `pack` work offline.
- **Capabilities limit the host API, not the code**: the process runs as the
  operating system account Codeg's backend runs as. Say so when you ask the
  user to consent to loading it (§13).

## 1. Workflow

```sh
codeg-cli extension init my-board --template frame --id acme.my-board
cd my-board
npm install
npm run build                       # writes the package into dist/
codeg-cli extension validate dist   # fix every error it reports
codeg-cli extension dev dist --no-follow   # load into the running Codeg (asks consent; see §13)
codeg-cli extension logs dev:acme.my-board # read the process's log
codeg-cli extension unlink acme.my-board   # when done; install first if the user will use it (§13 step 7)
```

- Templates: `panel` (default: a declarative panel answered by the process),
  `frame` (an iframe panel in React with the UI kit, answered by the
  process), `hook` (`prompt.before` and `turn.completed`), `mcp` (an MCP
  server, no process), `theme` (an interface theme and terminal colours, no
  code).
- `init [DIR] [--template T] [--id <publisher>.<name>] [--force] [--json]`:
  `DIR` (default: the current folder) must be empty unless `--force` (which
  keeps existing files). Without `--id` the id is `local.<folder>`; pick a
  real publisher.
- The SDK comes from npm (a self-built one only when the user asks:
  `CODEG_EXT_SDK_SPEC=file:<path>` for `init`).
- While `dev` is linked, Codeg reloads the extension when its files change:
  rebuild and read the log again. A change to the grants stops it until the
  user consents again (Harness › Extensions, or `dev` again).

## 2. Project and package

The project root holds sources; **`dist/` is the package** Codeg installs.

```text
my-board/                  project root
  codeg-extension.json     the manifest (source)
  package.json             private; no "type": "module"
  build.mjs                esbuild: assembles dist/
  src/index.ts             the process        -> dist/dist/index.js
  src/mcp/<name>.ts        MCP server scripts -> dist/mcp/<name>.js
  src/ui/<name>.html       iframe panel page, with its script
    + <name>.tsx (or .ts)    and the CSS that imports, inlined -> dist/ui/<name>.html
  panels/ media/ locales/  copied as they are -> dist/panels/ …
  dist/                    THE PACKAGE: codeg-extension.json at its root
```

- Every path in the manifest is a path **inside the package**:
  `"main": "dist/index.js"` is `my-board/dist/dist/index.js`. Point
  `validate`, `dev` and `pack` at `dist`, never at the project root.
- Codeg never runs `npm install` for an extension: the build bundles every
  dependency (CommonJS for Node, `target: "node20"`). Keep `"type": "module"`
  out of `package.json`.
- The template's `build.mjs` does all of the above and writes
  `dist/package.json` (name, version, `files`); nothing to add to it.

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

- Required: `format: 1`, `id`, `version` (SemVer, the same as
  `package.json`'s, §16), `codeg`, `api: 1`, `title`. Optional:
  `description`, `icon` (a package image or a [Lucide](https://lucide.dev/icons/)
  name), `runtime`, `capabilities`, `contributes`, `keepPagesAlive` (§8),
  `recommends`
  (`[{ "ref": "<publisher>/<name>" }]`; Codeg does nothing with it yet).
- **`codeg`**: never lower than `>=0.54.0` (keep what `init` wrote); raise
  it when the code needs a later Codeg, or check `codeg.has(method)` first.
- **id**: `<publisher>.<name>`, lowercase letters, digits and `-`.
- **Localized text** is an object by locale (`en`, `zh-CN`, `zh-TW`, `ja`,
  `ko`, `es`, `de`, `fr`, `pt`, `ar`); always include `en`.
- **runtime**: `{ "node": ">=20", "main": "dist/index.js" }`, or
  `{ "binary": { "darwin-aarch64": "bin/darwin-aarch64/ext", … } }` with one
  executable per platform (`darwin-aarch64`, `darwin-x86_64`,
  `linux-aarch64`, `linux-x86_64`, `windows-aarch64`, `windows-x86_64`).
- Every object rejects unknown fields; contribution ids are unique within
  their kind.

**`contributes` keys** (only these): `settings` (§12), `tools` (§9),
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
`usageSources`.

**Capabilities** (only these) and the host methods they allow:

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
Ask only for what the code uses: the user sees every capability, and a call
without one fails with `capability_denied`.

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

- **stdout belongs to the protocol**: never `console.log`; use `codeg.log`
  (`codeg.log.info(message, data?)`, also `error`, `warn`, `debug`, `trace`).
  stderr also lands in the extension's log.
- **Register every handler inside `activate`.** Codeg sends only what the
  manifest declares *and* the process registered by the time it returned.
- **Never `await` a host call inside `activate`**: calls are served once the
  handshake completes, so awaiting one stalls it (after 5 s it fails with
  `invalid_state`). Start the work without awaiting it
  (`void codeg.storage.get({ key }).then(…)`). `codeg.statusBar.set` and
  `codeg.nav.setBadge` in `activate` go out with the handshake.
- The `codeg` object: `codeg.extension` (`id`, `instance` — `dev:<id>` for a
  development link — `name`, `version`, `dataDir`), `codeg.locale`,
  `codeg.onDidChangeLocale((locale) => …)`, `codeg.platform`, `codeg.mode`,
  `codeg.grantedCapabilities`, `codeg.has(method)`.
- **Host API**: method `<namespace>/<method>` (the §3 table) is
  `codeg.<namespace>.<method>(params, { signal, timeoutMs }?)`, or
  `codeg.call("namespace/method", params)`; params and results are in
  `HostMethods`. Notes:
  - `codeg.conversations.create({ folderId, agent, model?, mode?, title? })`
    → `{ id }`, then `sendPrompt({ id, text })` →
    `{ kind: "sent" } | { kind: "denied", reason }`; read answers with
    `messages`, or follow `turn.completed` (§6);
  - `notify/*` share one rate limit (a burst of 5, then 1 per second);
  - `codeg.storage.get({ key })` → `{ found, value? }`, `set`, `delete`,
    `keys({ prefix? })`: JSON values ≤ 256 KiB each, ≤ 5 MiB in all, not
    encrypted; `codeg.secrets.*`: the OS keyring, ≤ 2 KiB each;
  - `codeg.settings.initial`, `codeg.settings.get()` → `{ values }`,
    `codeg.settings.onDidChange(({ values }) => …)`;
  - helpers: `codeg.panels.post`, `codeg.statusBar.set`,
    `codeg.nav.setBadge`, `codeg.log.info` (§7, §8).
- A failed call rejects with `CodegError`: `error.code` is one of
  `ErrorCode.CapabilityDenied`, `NotFound`, `Conflict`, `Unavailable`,
  `Timeout`, `RateLimited`, `InvalidState`, `InvalidParams`, …
  (`isCodegError(error, ErrorCode.NotFound)` tests it). Throw a `CodegError`
  from a handler to answer with a specific code.

## 5. Hooks

Declare each under `contributes.hooks` with its capability and handle it with
`codeg.hooks.on(event, (input, context) => output)`. Return nothing (or
`null`, `{}`) to change nothing. Every extension's handler runs in turn (by
extension id); a `deny` stops the chain.

Inputs and outputs in full: `HookMap` in the SDK.

| Hook | Capability | Runs | May return |
| --- | --- | --- | --- |
| `session.open.before` | `hooks:session` | an agent session starts, resumes, loads or forks | `env`, `mcp` (`[{ id, enabled?, env? }]`, your own servers), `instructions` (≤ 8 KiB each), `deny` |
| `prompt.before` | `hooks:prompt` | a prompt, steer or feedback goes to the agent | `replace`, `removeAttachments`, `append` (`[{ text, visible? }]`), `deny` |
| `permission.request` | `hooks:permission` | the agent asks for permission | `decision`, `reason` |
| `hostTool.before` | `hooks:hostTool` | Codeg writes a file or runs a terminal for the agent | `deny` |
| `worktree.create.before` | `hooks:workspace` | a worktree is about to be made | `path` (absolute, not existing yet), `deny` |
| `workspace.open.before` | `hooks:workspace` | a folder is about to be opened by path | `path` (an existing folder), `deny` |
| `conversation.create.before` | `hooks:workspace` | a conversation is about to be made | `title` (≤ 200 characters); no `deny` |

`origin` is `{ kind, instance? }`, `kind` one of `user`, `automation`,
`task`, `chatChannel`, `assistant`, `delegation`, `cli`, `extension`.

- `deny` is `{ deny: { reason: "…" } }` (the reason is shown).
- **`permission.request` speaks the Agent Client Protocol**: `decision` is
  `allow_once`, `allow_always`, `reject_once`, `reject_always` or `ask` — no
  `deny`. Codeg applies an allow or reject only when the request's `options`
  hold **exactly one** option of that kind (otherwise it is dropped and the
  chain goes on). The user can switch the hook off per extension.
- `prompt.before`: `append` with `visible: false` reaches the agent as
  hidden context (≤ 32 KiB per extension).
- Manifest entry: `{ "event": "…", "onError": "pass" | "deny", "timeoutMs": 1–10000 }`
  (defaults `pass`, 3000; `conversation.create.before` must stay `pass`); a
  throw, timeout or misshapen output is a failure and `onError` decides; an
  allow becomes `ask` when any handler in the chain failed.
- **A hook handler, and what it starts until it returns, may only call
  read-only methods, `log`, `notify/*`, `ui/*`, `storage/*`, `settings/get`
  and `secrets/*`.** A call that changes state (`conversations/sendPrompt`,
  `tasks/addNote`, …) fails with `invalid_state`: return first, then call,
  or do it from an event. Other handlers running meanwhile are not limited.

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
```

## 6. Events

List them under `contributes.events`, hold their capability, then
`codeg.events.on(name, (payload) => …)`. Best effort, never replayed; event
handlers may call any granted method.

| Capability | Events |
| --- | --- |
| `events:session` | `session.started`, `session.closed`, `session.error` |
| `events:turn` | `turn.completed` |
| `events:tool` | `tool.called`, `tool.updated` |
| `events:permission` | `permission.requested`, `permission.resolved` |
| `events:task` | `task.changed` |
| `events:automation` | `automation.run.started`, `automation.run.finished` |
| `events:git` | `git.committed`, `git.pushed` |
| `events:conversation` | `conversation.changed` |
| `events:workspace` | `workspace.opened`, `workspace.closed`, `workspace.archived`, `worktree.created`, `worktree.archived`, `conversation.created` |

Payloads: `EventMap` in the SDK. A turn that failed may end `end_turn` all
the same: `turn.completed`'s `failure` then says what it failed on (Codeg
0.60.0 and older don't send it). With `agentsAtWork: true` the conversation
isn't done with its turn: agents it started still work, or a question waits for
the user (host API 1.8). Tell "finished" by a turn that ends without it.

## 7. Commands, status bar, navigation badge

```json
"contributes": {
  "commands": [{ "id": "sync", "title": { "en": "Sync now" }, "keybinding": "Mod+Shift+Y" }],
  "statusBar": [{ "id": "count", "alignment": "right" }]
}
```

```ts
codeg.commands.register("sync", async (args, { signal }) => ({ ok: true }))
codeg.statusBar.set("count", {
  text: "3 open",              // ≤ 64 characters
  compactText: "3",            // ≤ 24 characters, shown on narrow status bars
  icon: "ticket",
  tone: "attention",           // neutral | attention | success | warning | error
  tooltip: "Open issues",      // ≤ 512 characters
  command: { id: "sync" },
})
codeg.nav.setBadge("board", 3, "attention") // panel with "nav": { "badge": true }; 0 hides it
```

- `keybinding`: `Mod`, `Alt`, `Shift` and one key joined by `+`, with `Mod`
  or `Alt`. At most three status bar items; each `statusBar.set` replaces
  the item's whole state (`hidden: true` hides it).
- A status bar entry's optional `popover` names a panel in
  `contributes.panels` (any `ui`; needs no placement): a click opens it in a
  popover above the item instead of running the item's `command`. On a narrow status bar an item with an
  `icon` shows the icon alone unless it sets `compactText`.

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
    "entry": "panels/main.json",
    "actions": [{ "id": "sync", "title": { "en": "Sync now" }, "icon": "refresh-cw", "command": "sync" }]
  }
]
```

- `placements`: `workspace` (a tab beside the chat, often only about 320 px
  wide) and/or `page` (a full page); empty only for a panel used just by a
  §10 mount point. `nav` (needs `page`, one per extension) adds a sidebar
  row; `nav.badge` needs `runtime`.
- **A page is unmounted as soon as the user leaves it** and loads again when
  they come back: keep what must last in `storage/*` or the process. With
  `"keepPagesAlive": true` at the manifest's top level (needs a panel with
  `page`; host API 1.6, so a Codeg before 0.59.0 refuses the manifest: set
  `codeg` to `>=0.59.0`) its pages stay mounted, hidden, until the extension
  is reloaded, updated or turned off. Ask for it only when reloading would
  lose the user's place (a long form, a live view): a hidden page keeps its
  memory, and its timers and requests keep running. It is a default: the
  user can change it in the extension's settings, so the page must work
  either way.
- `actions` (at most 3, needs `page`): icon buttons in the window's
  top-right corner. With `command` a click runs it; without, the panel must
  be a frame, which hears `codeg.onAction((id) => …)` and sets the button
  with `codeg.call("ui/setPageAction", { id, badge?, disabled?, busy? })`.
- **Which `ui`**: `declarative` whenever its components can show it (forms,
  lists, tables, charts, buttons that ask the process); `frame` when the page
  needs its own script (live updates, rich editors, custom interaction).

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
  `Switch`, `Checkbox`, `Progress`, `Link`, `Image`, charts (`BarChart`,
  `LineChart`, `PieChart`, …), …: `KnownComponent` in
  `@spacering-net/codeg-extension/spec` lists them, the `ui-render` skill
  (when installed) their props.
- Values read state with `{ "$state": "/path" }`, form fields write it with
  `{ "$bindState": "/path" }`; `repeat: { statePath: "/items" }` repeats the
  children, which read the item with `{ "$item": "field" }`.
- Actions: `codeg.request` (`{ name, input?, resultPath? }`, answered by
  `codeg.panels.handle`), and Codeg's own `codeg.openConversation`
  (`conversationId`), `codeg.openFolder` (`folderId`), `codeg.openTask`
  (`taskId`), `codeg.draftMessage` (`text`, `conversationId?`; does not
  send), `codeg.openUrl` (`url`), `codeg.copy` (`text`), `codeg.launchPanel`
  (`panel`, `placement?`, `launch?`).
- `/codeg/context` is the window's `{ folderId, conversationId }`, read-only;
  `"watch": { "/codeg/context": { "action": "codeg.request", "params": { "name": "load", "resultPath": "/view" } } }`
  reloads the panel on each folder or conversation switch. Never write under
  `/codeg`.
- Build specs in code with `@spacering-net/codeg-extension/spec` (`spec`,
  `createSpec`, `element`, `state`, `bindState`, `item`, `request`,
  `hostAction`, `statePatch`).

### 8.2 iframe panels (`"ui": "frame"`)

`entry` is one HTML file under `ui/` (`"entry": "ui/main.html"`), shown in a
sandboxed iframe. Start from `init --template frame`: `src/ui/main.tsx`
(React 19 and the UI kit), `src/ui/main.css` (layout), `src/ui/main.html`
(keep `<div id="root"></div>` and `</body>`) and a process answering the
page's requests. The build inlines the bundled script (an IIFE: no top-level
await) and the CSS it imports into `dist/ui/main.html`.

```tsx
import { createRoot } from "react-dom/client"
import { connect, type FrameClient } from "@spacering-net/codeg-extension/frame"
import { Button, Card, CardContent, CardHeader, CardTitle } from "@spacering-net/codeg-extension/ui"
import "@spacering-net/codeg-extension/ui/styles.css" // once, before your own CSS
import "./main.css"

function App({ codeg }: { codeg: FrameClient }) {
  return (
    <main className="page">
      <Card>
        <CardHeader><CardTitle>Board</CardTitle></CardHeader>
        <CardContent className="stack">
          <Button onClick={() => void codeg.request("greet", { name: "Ada" })}>Greet</Button>
        </CardContent>
      </Card>
    </main>
  )
}

async function main(): Promise<void> {
  const codeg = await connect() // applies Codeg's theme, font and zoom to the page, keeps them current
  createRoot(document.getElementById("root")!).render(<App codeg={codeg} />)
}

void main()
```

**Looking like Codeg** (the user sees the panel next to Codeg's own UI):

- **Every control from the kit** (`@spacering-net/codeg-extension/ui`,
  Codeg's own components): `Button`, `Input`, `Textarea`, `Label`, `Field`,
  `Select`, `Checkbox`, `Switch`, `RadioGroup`, `Tabs`, `Card` with
  `CardHeader` / `CardTitle` / `CardContent` (they hold the padding),
  `Badge`, `Table`, `Dialog`, `DropdownMenu`, `Popover`, `Tooltip`,
  `Progress`, `Skeleton`, `Empty`, … — no `Alert` (props:
  `node_modules/@spacering-net/codeg-extension/dist/ui/components/<name>.d.ts`);
  `Markdown` from `@spacering-net/codeg-extension/ui/markdown`. Never a
  native `<select>` (the operating system draws its menu) or hand-styled
  buttons and inputs.
- **The theme is Codeg's**: `connect()` sets its colour variables
  (`--background`, `--foreground`, `--primary`, `--muted-foreground`,
  `--border`, … the §15 tokens), the `dark` class, the font (`--font-sans`)
  and the zoom (the root font size). Anything you draw yourself uses those
  variables and `rem`; no hard-coded colours or `px` font sizes.
- **Let the user's theme through**: a theme may paint components and a scene
  behind the workspace. The kit's components take its looks by themselves
  (host API 1.7); mark what you draw yourself with `data-decor-part`:
  `card`, `button`, `field`, `menu`, `menuItem` or `notice`. Give the page's
  outermost element no background: `<body>` has Codeg's, and turns clear
  over a scene or a background image.
- **Your CSS does layout only** (padding, gaps, grids, widths), in plain CSS
  like `main.css`: `styles.css` has only the utility classes the kit itself
  uses, so a Tailwind class of yours (`p-3`, `mt-5`) may silently do
  nothing. Your rules sit in no cascade layer and beat the kit's classes; to
  size a kit component, target it
  (`.field [data-slot="select-trigger"] { width: 100% }`). A project running
  Tailwind itself imports `@spacering-net/codeg-extension/ui/theme.css`
  instead (its header says how).
- **Fit a narrow tab**: grids that wrap
  (`repeat(auto-fit, minmax(min(100%, 12rem), 1fr))`), text that wraps, no
  horizontal scrolling.

**The page's API** (`codeg` from `connect()`):

- `codeg.request(name, input?)` → the process's
  `codeg.panels.handle(panel, name, …)` (needs `runtime`).
- `codeg.context` / `codeg.onContext((context) => …)`: `theme`, `locale`,
  `workspace` (`{ folderId, name, path }` or `null`), `conversation`,
  `launch` (`{ id, data }` of a launch; act on each `id` once).
  `codeg.autoResize()` asks for the content's height (for places sized by
  their content, such as a timeline item).
- `codeg.call(method, params)`: the host methods the capabilities allow
  (`codeg.has(…)` checks), except the process-only `permissions/respond`,
  `ui/panelPost`, `ui/statusBar`, `ui/navBadge`, `settings/get`,
  `secrets/*`, `log` and the timeline methods (ask the process). And the
  window's own: `ui/openUrl` (`{ url }`, the user confirms), `ui/open`
  (`{ kind: "conversation" | "task" | "folder", id }`), `ui/launchPanel`
  (`{ panel, placement?, launch? }`), `ui/setPageAction`.
- `codeg.onFileDrag((drag) => …)`: files dragged from the system over the
  page in the desktop app, where the DOM has no drag events for them (host
  API 1.8). `drag.kind` is `enter` or `over` (`x`, `y` as `clientX`,
  `clientY`), `leave`, or `drop` (`x`, `y`, `paths`: absolute, on the machine
  Codeg's backend runs on, for the process to read or for a
  `conversations/sendPrompt` attachment; a folder may be among them). In a
  remote workspace `leave` comes at the drop, and `drop` once the files are
  uploaded. In a browser the page gets the DOM's `dragover` and `drop` with
  `File`s and no paths: handle both where dropping files matters. Listen only
  while the page takes files, and `dispose()` what it returned after.
- The sandbox has no links, `localStorage` or toasts: use `ui/openUrl`,
  `storage/*`, `notify/toast`. A frame panel makes the extension a code
  extension even without `runtime`.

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

- Agents see it as `ext_<name>__<id>` (`<name>`: the extension id after the
  dot). `input` (and optional `output`) are object JSON Schemas; with
  `output`, return an object matching it. Tools reach sessions started after
  the extension is enabled.

## 10. Mount points

Places in Codeg's interface an extension adds to. Each is a `contributes` key
holding entries with an `id` and exactly the fields listed (`toolRenderers`
has no `title`).

**Actions** take a mount action: exactly one of
`{ "command": "<commands id>", "args"?: … }`, `{ "panel": "<panel id>" }`
(the panel needs a placement) or, in composer actions only,
`{ "insertText": "…" }`. A command with no `args` gets the place's
`{ conversationId?, folderId? }`.

| Key | At most | Entry | Shown |
| --- | --- | --- | --- |
| `composerActions` | 4 | `id`, `title`, `icon?`, and `action` or `menu` (≤ 16 of `{ id, title, action }`) | buttons in the message composer |
| `sessionActions` | 8 | `id`, `title`, `icon?`, `placements?` (`header`, `menu`; default both), `action` (`command` or `panel`) | a conversation's header and its sidebar menu |
| `workspaceActions` | 4 | `id`, `title`, `icon?`, `action` (`command` or `panel`) | the workspace title bar (not in chat mode) |
| `sidebarViews` | 2 | `id`, `title`, `icon?`, `panel` (any `ui`; needs no placement) | a view in the sidebar |
| `fileViewers` | 8 | `id`, `title`, `patterns` (1–16 globs over the path inside the folder), `panel` (a `frame` panel), `writable?` | "Open with" for matching text files |

A file viewer's frame reads the file with `codeg.call("fileViewer/read", {})`
→ `{ path, content, revision, writable }` and, when `writable`, writes with
`codeg.call("fileViewer/write", { content, baseRevision, save? })` →
`{ revision }` (`conflict` when the file changed meanwhile).

**Answered by the process** (need `runtime`; Codeg starts it on demand):
register `codeg.contrib.handle(kind, id, (input, { kind, id }) => result)` in
`activate`, within 30 s per request. Input and result of each kind:
`ContribKinds` in the SDK.

| Key | At most | Entry | `contrib.handle` kind: input → result |
| --- | --- | --- | --- |
| `slashCommands` | 16 | `id`, `name` (1–32 of `a-z`, `0-9`, `-`), `title`, `description?`, `scope?` (`any`/`workspace`/`conversation`) | `slashCommand`: the args and draft → clear, insert text, replace the draft, run a command or open a panel; never sent to the agent |
| `attachmentSources` | 4 | `id`, `title`, `icon?`, `placeholder?` | `attachmentSearch`: a query → up to 50 items; `attachmentResolve`: an item → `{ name, text, mimeType? }` |
| `toolRenderers` | 16 | `id`, `tools?` (names, a trailing `*` matches the rest), `kinds?` (`read`, `edit`, `command`, `search`, `fetch`, `mcp`, `think`, `other`): 1–16 in `tools` and `kinds` together; `phases?` (`running`, `completed`) | `toolRender`: a tool call → keep, omit, or replace with a §8.1 spec; display only |
| `workspaceBadges` | 1 | `id`, `title` | `workspaceBadges`: folder ids → a badge (≤ 12 characters) per folder |
| `newWorkspaceItems` | 4 | `id`, `title`, `description?`, `control` (`select`/`toggle`/`search`), `targets?` (`workspace`, `worktree`) | `newWorkspaceOptions`: the draft → options; `newWorkspaceApply`: the chosen value → a patch of `path`, `branch`, `baseRef` |
| `usageSources` | 4 | `id`, `title`, `icon?` | `usageReport` → accounts with usage windows and balances, on the usage limits page |

```ts
codeg.contrib.handle("slashCommand", "issue", (input) => ({ kind: "insertText", text: `PROJ-${input.args.trim()}` }))
```

**Timeline items** (`timelineItems`, at most 16, need `timeline:write` and
`runtime`): `{ id, title, spec? }` (a `.json` declarative spec) or
`{ id, title, panel }` (a `frame` panel), exactly one. The process adds one
with `codeg.conversations.appendTimelineItem({ conversationId, kind, id, data })`
(`kind` = the entry's `id`; `data`, ≤ 64 KiB of JSON, becomes the spec's
state; the same `kind` and `id` replaces it) and removes it with
`removeTimelineItem({ conversationId, kind, id })`; not from inside a hook. A frame item reads its data with `codeg.call("timelineItem/read", {})`.

## 11. MCP servers

```json
"mcp": [
  { "id": "main", "command": "node", "args": ["mcp/server.js"], "env": { "API_TOKEN": "${setting:token}" }, "agents": "all" }
]
```

- `command` is `node` (script in `args`, relative to the package root) or an
  executable in the package. `env` values may use `${setting:<key>}`
  (secrets included). `agents` is `"all"` or a list such as
  `["claude_code", "codex"]`.
- Write it in `src/mcp/<name>.ts`; the build bundles it to
  `dist/mcp/<name>.js` (the `mcp` template is a dependency-free stdio
  server). A `session.open.before` hook can switch it per session:
  `return { mcp: [{ id: "main", enabled: false }] }`.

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

- Field `type`: `string`, `number`, `integer`, `boolean`; also
  `description`, `placeholder`, `enum` + `enumTitles`, `multiline`,
  `required`, `min`/`max`. A `secret` field is a string with no `default`
  and no `enum`.
- Read `codeg.settings.initial` / `await codeg.settings.get()` and follow
  `codeg.settings.onDidChange`; validate values yourself.
- Raise `version` when stored settings no longer fit; with `"migrate": true`
  export `migrateSettings(params, { codeg })` from the definition (only
  `codeg.log` and `codeg.settings.get` work there; return the new values,
  never secrets).

## 13. Check, load, debug

1. `npm run build`.
2. `codeg-cli extension validate dist`: exit code 1 means errors; fix them
   all. `--official` adds the official center's size limits; `--json` for
   machine output.
3. `codeg-cli extension dev dist --no-follow` links the folder as
   `dev:<id>` (without `--no-follow` it follows the log until Ctrl-C and
   unlinks on exit). It asks for consent on the terminal; without one it
   asks for `--yes`. **`--yes` consents on the user's behalf: first show them
   the grants `validate` printed, say the code runs with all the permissions
   of the operating system account Codeg's backend runs as, and get their
   go-ahead** — or ask them to run `dev` themselves, or use Harness ›
   Extensions › Install extension › Load a local folder (development).
   **An installed extension with the same id is paused while the link
   exists.**
4. `codeg-cli extension logs dev:<id>` (`-f` to follow).
5. Drive it without the UI:
   `codeg-cli extension emit dist turn.completed --data '{"agent":"claude_code","origin":"prompt","stopReason":"end_turn"}'`
   and `codeg-cli extension request dist main greet --input '{"name":"Ada"}'`
   (the `frame` template's request; the `panel` template's is `refresh`;
   `--data`/`--input` also take `@file.json`).
6. **Look at the UI** you made in Codeg: the panel in a narrow workspace tab
   and wide, a dropdown or dialog opened, light and dark. When you cannot
   see it (no screenshots), say so and ask the user to look.
7. **Leave it the way the user will use it.** A `dev` link is for testing
   only: it is gone when Codeg restarts, and `dev:<id>` keeps its own
   storage, settings and secrets (what was saved while testing does not
   carry over to an installed copy).
   - The user wants to use the extension (they asked you to build one for
     them): install the package —
     `codeg-cli extension install /absolute/path/to/dist`, which shows its
     own preview to agree to (`--yes` only with the user's go-ahead, as for
     `dev`) — and once it is installed, unlink. Tell them what was saved
     while testing (storage, settings, secrets) stayed with the link.
   - Otherwise (a change to an extension they install elsewhere, or one to
     publish): just unlink. Not sure which: ask.

   Unlink with `codeg-cli extension unlink <id>`; then
   `codeg-cli extension list` shows no `dev:<id>` row, and `<id>` (if
   installed) no longer `paused` (normally `active`). Keep the link only
   when the user asks.

Common failures: `Needs Node.js …` (no Node 20+ on the backend); a
`required` setting with no value; a handler that never runs (not declared,
capability missing, or registered after `activate` returned);
`invalid_state` (a state-changing call in a hook, or awaited in
`activate`); `capability_denied`; a bundle that fails to load (`"type":
"module"` in a `package.json` above it, or an import esbuild left external).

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

`createTestHost` runs the real SDK runtime against a fake Codeg that checks
capabilities and the hook rule: `runHook`, `emit`, `invokeCommand`,
`requestPanel`, `callTool`, `requestContrib`, `setSettings`; `mock(method,
value)` for host methods (storage, settings and secrets work in memory);
`calls`, `assertCalled`, `assertNotCalled`; `statusBar`, `panelPosts`,
`logs`. Add vitest with `npm install -D vitest` and a
`"test": "vitest run"` script.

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
  `secondary`, `secondary-foreground`, `muted`, `muted-foreground`,
  `accent`, `accent-foreground`, `destructive`, `border`, `input`, `ring`,
  `chart-1`…`chart-5`, `sidebar`, `sidebar-foreground`, `sidebar-primary`,
  `sidebar-primary-foreground`, `sidebar-accent`,
  `sidebar-accent-foreground`, `sidebar-border`, `sidebar-ring`, `radius`
  (a length). Colours: `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `hsl()`,
  `oklch()`.
- A theme may also have a `decor`: drawings, a scene behind the workspace, a
  look for each kind of component (host API 1.7: Codeg 0.60.0 and older
  refuse the manifest). `ThemeDecor` in the SDK's
  `schema/manifest.schema.json` has every field; the guide is
  `docs/theme-decor.md` in Codeg's repository.
- Terminal keys are xterm's (`foreground`, `background`, `cursor`, …,
  `black`…`white`, `brightBlack`…`brightWhite`), hex only.
- Agents use the ACP registry's format with exactly one `distribution`:
  `npx` / `uvx` (exact versions only), `binary` (per platform `archive`,
  `sha256`, `cmd`) or `bundled` (`node` script or `binary` per platform in
  the package). Codeg names the agent `ext~<extension id>~<agent id>`.

## 16. Package and publish

- `codeg-cli extension pack dist` writes `<id>-<version>.zip`: upload it to
  the official center, a GitHub release asset named `codeg-extension.zip`,
  or any URL.
- npm: `npm run build`, `npm pack ./dist`,
  `codeg-cli extension pack dist --npm <tgz>` to check the tarball, then
  `npm publish ./dist` (never the project root).
- **One version, two files**: `version` in `codeg-extension.json` and
  `package.json` must be the same; bump both for every release.
- Installs: `codeg-cli extension install npm:@scope/pkg[@version]`,
  `github:owner/repo[/dir][#ref]`, an archive URL (`#sha256=…` optional) or
  an absolute folder; `update <id>`, `uninstall <id>`.

## 17. Before you finish

- [ ] `npm run build` succeeded and `codeg-cli extension validate dist`
      reports no errors (and no unknown-method hints you did not expect).
- [ ] Every hook, event, command, tool, status bar item and panel request the
      code registers is declared in the manifest, with its capability.
- [ ] No host call is awaited in `activate`; no state-changing call happens
      inside a hook; `permission.request` returns ACP decisions.
- [ ] Loaded with `dev` (with the user's consent), its log shows it
      activating without errors, the feature was exercised (`emit`,
      `request`, or in the UI) and the log checked again.
- [ ] UI looks like Codeg: a declarative panel, or a frame drawn with the UI
      kit (no native or hand-styled controls, no hard-coded colours), its
      layout checked in a narrow workspace tab and wide, with a dropdown or
      dialog opened (§13 step 6) — or you told the user it is unchecked.
- [ ] Tests (`createTestHost`) cover the hooks and handlers you wrote, and
      `npm test` passes.
- [ ] Left the way the user will use it (§13 step 7): installed when they
      want to use it, and the development link gone (`codeg-cli extension
      list`), unless they asked to keep it.
- [ ] `codeg` in the manifest is `>=0.54.0` or higher, never copied from an
      older example.
- [ ] For a release: `version` bumped in `codeg-extension.json` and
      `package.json` alike; `validate --official` and `pack` (or
      `pack --npm <tgz>`) checked the very files you publish.

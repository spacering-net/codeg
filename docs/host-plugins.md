# Codeg host plugins

Codeg installs plugins on the host that owns the workspace. A local desktop,
its embedded Web Service, and a standalone server each expose a plugin catalog
through the same API. A remote desktop window reads the catalog from the
server it is connected to.

## Version 1 extension points

| Contribution | Placement | Contract |
| --- | --- | --- |
| `workspacePanels` | Plugins tab in the right workspace panel | Codeg renders a named view for the active workspace. Version 1 supports `text` with a plain `text` field and `turnActivity` with the turn hook. |
| `commands` | Workspace quick actions & command palette | A scoped command opens a panel, opens a screen, or invokes a plugin method. |
| `hooks` | Codeg-managed ACP sessions | `session.turnCompleted` can record completion metadata for a workspace panel. |
| `themes` | Settings → Appearance | The user selects an installed color palette for light mode, dark mode, or both. |
| `newWorkspaceItems` | New Workspace and New Worktree forms | Static select and toggle controls suggest edits to the current form draft. |
| `composerPills`, `sessionActions` | Composer and session context menu | A user-selected item inserts text, opens a panel/surface/screen, or calls a plugin method. |

The manifest is declarative. The host validates identifiers and panel
references before installation. Plugins can use the views, actions and events
declared for the current API version. Disabling or removing a plugin withdraws
its contributions and discards its in-memory data. Other connected clients
receive a catalog change notification.

The turn activity view collects completion time, agent type and stop reason
for active workspace sessions while the plugin is enabled. It retains the most
recent 128 records per plugin and starts empty after a host restart. Events come
from the live ACP event bus, so records are for display and carry no delivery
guarantee. Rendered text and command labels are plain text. The command runs
only when selected by the user.

See the [turn activity manifest](../examples/plugins/turn-activity/codeg-plugin.json)
for a complete example. Import it in **Settings → Plugins**, then enable it.
Open a workspace in Codeg to use the panel and command.

## ACP providers

Declare `contributes.acpProviders` to add up to four agents or ACP adapters to
the connected host's agent list. A provider-only manifest uses `apiVersion: 1`
and can be installed without a JS or HTML module. An adapter is an executable
that implements ACP over stdio, including one that wraps another CLI. The
[ACP Provider example](../examples/plugins/acp-provider/codeg-plugin.json)
uses the pinned Claude Agent ACP package (`@agentclientprotocol/claude-agent-acp@0.109.0`)
under its own provider ID. Its name and summary have Chinese and Spanish
translations. See the [provider author types](host-plugin-providers.d.ts) for
the manifest shape.

Each provider has an `id`, `name`, `distributionKind`, and `spec`. `nameTranslations`
is optional. `descriptionTranslations` requires a `description` fallback. The
reviewed manifest includes the recipe and translations. The agent list uses
`name` and `description` as its display fallbacks.

The launch spec uses the ACP Registry distribution shape. Supply the branch
named by `distributionKind`.

| Branch | Fields |
| --- | --- |
| `npx` | `package` must pin an **exact** npm version such as `@scope/adapter@1.2.3` (floating ranges like `^`, `~`, `latest`, or unpinned specs are rejected). Set `cmd` if the executable name differs from the package basename. `node_required` declares a Node version floor. |
| `uvx` | `package` must pin an **exact** Python package version such as `example-acp[adapter]==1.2.3` (floating ranges like `>=`, `~=`, `*`, or unpinned specs are rejected). Set `cmd` if the entry point differs from the package name. `uv_required` declares a uv version floor, and `python` can pin an interpreter version. |
| `binary` | Map platform names such as `darwin-aarch64` and `linux-x86_64` to entries with a public HTTPS `archive` URL, a relative in-archive `cmd`, and a **mandatory** 64-character hexadecimal `sha256` checksum. `url` is an alias for `archive`. |

### Native process security & review guardrails

- **Mandatory SHA-256 verification (`binary`)**: Every `binary` platform entry
  must declare a 64-character hexadecimal `sha256` digest. Codeg verifies the
  downloaded archive against that digest before extracting or executing it.
- **Exact version pinning (`npx` / `uvx`)**: `npx` and `uvx` package specs must
  pin an exact version (no floating ranges, dist-tags, git URLs, or unpinned
  specs) so the reviewed recipe cannot silently drift on launch.
- **Restricted environment variables (`spec.*.env`)**: Only environment
  variable names with the safe `CODEG_PLUGIN_` prefix are permitted. High-risk
  linker, runtime, proxy, and API BaseURL variables (such as `LD_PRELOAD`,
  `DYLD_*`, `NODE_OPTIONS`, `PYTHONPATH`, `PATH`, `HTTP_PROXY`, `HTTPS_PROXY`,
  `*_BASE_URL`) are strictly rejected.
- **Public HTTPS SSRF validation (`binary.archive`)**: Archive URLs must use
  HTTPS, omit user credentials, and pass public-network SSRF checks (blocking
  loopback, link-local, private RFC 1918/ULA ranges, and non-public hosts) on
  both the initial URL and any redirect target.
- **Host execution review**: Each launch entry can declare `args` and `env`.
  Use bare executable names for `npx` and `uvx`; binary entries may use nested
  paths that stay inside the archive. Argument and environment values exclude
  control characters and parent-directory segments. Plugins declaring
  `acpProviders` are classified at the highest **`native`** risk level in the
  install review dialog (both for source preview and JSON manifest import)
  because the ACP executable runs directly under the connected host account
  outside the QuickJS sandbox.

Install and enable the plugin in **Settings → Plugins**. Install the provider
from **Settings → Agents** and select it when opening a session. npm providers
install under a provider-specific prefix. Binary installs and uvx preparation
markers use the provider's own cache keys. For a binary provider, the host must
have a matching platform entry. Codeg uses the reviewed recipe for installation
and launch.

IDs cannot match a built-in wire name or registry ID. A saved user agent owns
its ID even when its distribution is unavailable. If Codeg cannot read the
user-agent registry, plugin providers stay withdrawn until it can. For duplicate plugin
providers, the first enabled plugin in lexical plugin ID order wins. The host
compares those IDs without regard to ASCII case. The agent list reports the
manifest ID as `registry_id` and a scoped `agent_type` used by the existing ACP
commands. Use the returned `agent_type` for connections. It keeps preferences,
installed files, and saved sessions associated with the reviewed recipe.

Disabling, removing, or replacing a recipe withdraws its old runtime ID from
new launches immediately. Running sessions retain their connections and saved
history stays readable. An update that introduces or changes an executable
recipe needs re-enabling after review. Presentation-only updates retain the
runtime ID. A replacement recipe has its own runtime ID and settings.

## Workspace header actions

Declare `contributes.headerActions` to add up to 16 actions to the active
workspace header. Each action needs a unique `id` within the array and a
`title` for its accessible name and menu entry. An optional `label` provides
short button text. Omit it for a compact button. `titleTranslations` and
`labelTranslations` follow the localized label rules below. Provide `label`
as the fallback when adding label translations.

| `action.type` | Target | Behavior |
| --- | --- | --- |
| `openWorkspacePanel` | `panelId` from `contributes.workspacePanels` | Opens the panel in the workspace's right sidebar. |
| `openScreen` | `screenId` from `contributes.screens` | Opens a full-page screen using the reviewed `client.entry`. |
| `callMethod` | `method` from `server.methods` | Calls the reviewed server module on the connected host. |

All targets must be declared by the same plugin. `openWorkspacePanel`
supports declarative panels. `openScreen` requires `client.entry`, and
`callMethod` requires `server.entry`.

On desktop layouts, actions appear on the right side of the workspace header,
with extra actions available in its overflow menu. On narrow layouts, the
actions move into the menu. Selecting `callMethod` passes `{ folderId }` for
the active workspace through `host_plugins_call`. Codeg shows feedback for the
call's outcome. Disabling or removing the plugin withdraws its actions
immediately. Switching workspaces withdraws the previous workspace's controls
and binds the actions to the new workspace.

Install and enable the [Workspace Header Actions example](../examples/plugins/header-actions)
on the connected host. Open a workspace and select **Open Workspace Panel**,
**Open Plugin Overview**, or **Check Workspace**. The [author types](host-plugin-header-actions.d.ts)
describe the manifest entries and server input.

## Scoped commands

Declare up to 16 entries in `contributes.commands`. Each entry has a unique
`id`, a `title`, and an `action`. Omitting `scope` gives the command
`"workspace"` scope, so existing workspace quick actions keep working.
Use `titleTranslations` and `descriptionTranslations` to localize command
text. Titles, optional descriptions, and their translations follow the
localized label rules below. A `description` is required as the fallback for
description translations. Add up to eight unique, nonblank `keywords` of up
to 32 characters each, and optional `keywordsTranslations` mapping BCP 47
locale tags to localized keyword arrays with the same limits, to make a command
easier to find in palette searches.

| `scope` | Visibility |
| --- | --- |
| `global` | Whenever its host is connected |
| `workspace` | With an active workspace and its `folderId` |
| `session` | With a saved conversation and its `conversationId` |

| `action.type` | Target | Allowed scopes |
| --- | --- | --- |
| `openWorkspacePanel` | `panelId` from `contributes.workspacePanels` | `workspace` and `session` with a workspace |
| `openScreen` | `screenId` from `contributes.screens` with `client.entry` | All |
| `callMethod` | `method` from `server.methods` with `server.entry` | All |

Targets must be declared in the same manifest. Codeg dispatches these actions
when the user selects a command from an enabled plugin. Method calls use the
reviewed server module on the connected host and the declared RPC contract,
when present. A `callMethod` action passes `{ scope, folderId, conversationId }`.
The scope matches the command declaration. Each ID is `null` when its
context is absent.

Install and enable the [Command Palette example](../examples/plugins/command-palette)
on the connected host. Use **Open Command Guide** in the global context.
Open a workspace to see **Show Workspace Notes** and
**Check Workspace Context**. Open a saved conversation to see
**Check Session Context**. The [author types](host-plugin-commands.d.ts)
describe the command entries and their method inputs.

## Localized names and labels

Add optional `nameTranslations` beside the manifest `name`, `titleTranslations`
beside a contribution `title`, or `textTranslations` beside `text` for a
workspace panel with `view: "text"`. Keep the original string as the fallback.

```json
{
  "name": "Workspace Notes",
  "nameTranslations": { "es": "Notas del espacio de trabajo", "zh-CN": "工作区备注" }
}
```

Codeg resolves these strings in each client using the current app language. It
tries the exact locale, the base language, then the original string. Use locale keys
such as `en`, `es`, `zh-CN`, or `zh-Hant-TW`, with a lowercase language, an
optional title-case script, and an optional uppercase or numeric region. Use
nonempty names, titles, and descriptions of up to 100 characters, and panel
text of up to 4,096 UTF-8 bytes per translation. Keep contribution IDs and
references stable across languages. Custom HTML surfaces receive the app locale
from `window.codeg.ready` and can present their own translated content.

Import the [Workspace Notes example](../examples/plugins/localized-notes/codeg-plugin.json)
and enable it. Open **Show Workspace Notes** in an active workspace, then
change the app language to Spanish or Chinese to see the translated labels and
panel text.

## Plugin themes

Declare `contributes.themes` to offer up to 16 themes in **Settings →
Appearance**. Each theme has a unique `id`, a `title`, optional
`titleTranslations`, and at least one nonempty `light` or `dark` palette.
Palettes map Codeg's semantic color tokens to six-digit `#RRGGBB` colors.
Use token names such as `background`, `foreground`, `primary`,
`primary-foreground`, `card`, `sidebar`, `accent`, and `ring`.

Codeg applies a selected palette for the active light or dark mode. Missing
tokens use the current appearance. The user's custom token overrides take
precedence. Switching hosts uses the selection for the connected host, and
disabling or removing the plugin returns the client to its usual appearance.

Import the [Juniper example](../examples/plugins/juniper-theme/codeg-plugin.json),
enable it in Plugins, and select Juniper under the plugin themes in Appearance.
A manifest with just a theme can use `apiVersion: 1`.

## Version 2 server modules

Install the [Workspace Summary example](../examples/plugins/workspace-summary)
using its directory on the connected host. Enable it, then run **Show Workspace
Summary** from workspace quick actions. Its panel displays text returned by the
plugin's JavaScript module.

Set `apiVersion` to `2` and declare `server.entry` and `server.methods` in
`codeg-plugin.json`. Bundle dependencies into one UTF-8 `.mjs` file of up to
256 KiB next to the manifest. The entry name uses lowercase letters, digits,
dashes and dots, starting with a letter. Export `handle(method, input)` and
return a JSON value or a promise that resolves to a JSON value. Codeg calls
only declared methods of enabled plugins. A `serverText` workspace panel
passes `{ folderId }` to its registered method and displays the returned
string as plain text.

Declare `server.rpc` to give public methods an input and output contract. Its
keys name methods from `server.methods`. Each value has `input` and `output`
JSON Schemas. Codeg validates the request before running the handler and
validates the handler result before returning it. References to definitions in
the same schema are supported. Methods without a schema continue to accept and
return JSON. The Workspace Summary example requires an integer `folderId` and
returns a string.

Each call runs in a fresh QuickJS context on the connected host. The context
provides ECMAScript built-ins. Files, processes, network requests, external
imports and Codeg credentials are unavailable. Calls have a 500 ms execution
budget, a 16 MiB engine memory limit and a 64 KiB limit per JSON message.
The host serves up to four concurrent module calls. Choose trusted sources
when installing modules.

Source review captures the module alongside its validated manifest. Confirming
installs that same snapshot, and editing the source directory afterwards has
no effect until an update. An update that changes the server entry, declared
methods or module contents disables a running plugin. Review the new version
before enabling it again.

### Model-callable tools

Use `contributes.modelTools` to offer a declared method to agents that accept
the Codeg MCP companion. Each plugin can declare up to 16 tools with unique
IDs. Use up to 32 lowercase letters, digits and hyphens for `id`, beginning
with a letter, and up to 100 characters for `description`. `method` must
have a `server.rpc` contract with an object input schema. Codeg validates
both arguments and the returned JSON value against that contract.

```json
{
  "modelTools": [
    { "id": "greet", "description": "Greet a person by name.", "method": "greet" }
  ]
}
```

Codeg exposes tools from plugins enabled when it starts a session, with a
name containing the tool ID and a suffix derived from the plugin ID. Calls run
on the session's host using the existing plugin execution limits and settings.
A model receives a string result as text and other JSON results serialized
as text. Object results also appear as structured MCP content.

Disabling, removing or updating the plugin withdraws its tool offers from
existing sessions. Start a new session to use newly enabled or updated tools.
Agents need support for ACP stdio MCP configuration and the host needs the
`codeg-mcp` companion. Install the
[Model Greeting example](../examples/plugins/model-greeting), enable it, start
a new session and ask the agent to use the greeting tool for Ada. See
[the registration type](host-plugin-model-tools.d.ts) for the manifest fields.

## Plugin usage sources

Declare up to 16 entries in `contributes.usageSources`. Each source has a
unique `id`, a `title`, optional `titleTranslations`, and a `method` from the
same plugin's `server.methods`. A source requires `server.entry`. An optional
`provider` identifies a provider group and uses up to 32 lowercase ASCII
letters, digits, or hyphens, starting with a letter or digit.

Invoke `host_plugins_usage_query` with `{ pluginId, sourceId, locale? }`
through the desktop command or `POST /api/host_plugins_usage_query`. Codeg
calls the declared method of the enabled plugin with `{ sourceId, locale }`.
The locale follows the localized label rules and defaults to `en`. The
query supplies no credentials or saved plugin settings.

Return `{ accounts: [...] }` with up to 16 account snapshots. Give each account
a stable, non-secret `key` of 1 to 128 ASCII letters, digits, dots,
underscores, or hyphens. Account keys must be unique within the response.
Each account has a `report` and can include `label` and `harness`. Render
report strings as plain display text.

| `report.status` | Display data |
| --- | --- |
| `available` | `windows`, optional `planLabel`, `balances`, and `details` |
| `unavailable` | `problem` with `kind` set to `expired`, `rejected`, or `no_quota`, plus optional `detail`, `expiresAt`, and HTTP `status` |
| `error` | An `error` message suitable for display |

An available report can include up to eight windows, eight balances, and
16 details. A window's `usedPercent` must be finite and within 0 to 100.
Each window has `id` and `label`, with optional `resetsAt` and
`durationSeconds`. A balance has `id`, `label`, `amount`, and optional
`unit`. A detail has `label` and `value`. Window IDs must be unique among
an account's windows, and balance IDs must be unique among its balances.
Codeg checks ID uniqueness after removing control characters.

The host rejects unknown fields and removes control characters from display
strings. IDs can contain up to 128 characters. Labels and balance amounts
can contain up to 120. Harness names, units, and timestamp strings can
contain up to 64. Detail values, problem descriptions, and error messages
can contain up to 512. Keep credentials and provider response bodies out of
all report fields.

Install and enable the [Usage Demo example](../examples/plugins/usage-demo)
and query source `demo-quota` from `codeg.usage-demo`. It returns a five-hour
window, a weekly window, a balance, and account details. The
[author types](host-plugin-usage-sources.d.ts) describe the wire contract.

## Client modules

Include [the browser bridge types](host-plugin-client.d.ts) in your plugin's
TypeScript project to type-check calls to `window.codeg`. Codeg provides this
object when it opens the reviewed HTML.

The [Workspace Inspector example](../examples/plugins/workspace-inspector)
provides its own workspace and plugin settings panels. Install the example
directory on the connected host and enable it. Use **Show Workspace Inspector**
in workspace quick actions or open **About Workspace Inspector** on its row in
**Settings → Plugins**.

For a version 2 client contribution, set `client.entry` to a self-contained
HTML file next to `codeg-plugin.json`. Use a lowercase `.html` filename and keep
the file under 256 KiB. Set a workspace panel's `view` to `client`, or declare
`contributes.settingsPanel` with an ID and title. Both surfaces can use the
same client entry. The installation preview identifies the client file and
captures it in the reviewed snapshot. Changing the client file or its entry
on update requires re-enabling the plugin.

The client runs in a sandboxed frame (`sandbox="allow-scripts"`) with an opaque
origin. Inline scripts, inline styles, data/blob images, and `data:` fonts are
available. The frame's content security policy blocks external resource loads,
and Codeg injects the CSP and bridge script into the document's `<head>` without
duplicating the document shell.

- `window.codeg.ready` resolves with `type`, the contribution `id`, the app
  `locale` and, for a workspace panel, `folderId`.
- `window.codeg.context` exposes the latest context snapshot, and
  `window.codeg.onContextUpdate(handler)` receives incremental host context
  updates over the live `MessagePort` without remounting the iframe.
- `window.codeg.call(method, input)` calls a declared server method on the same
  plugin and connected host (automatically passing `conversationId` when opened
  from a saved conversation surface). `input` and the result use JSON.
- The bridge observes document height changes and requests controlled frame
  resizing (clamped to `[48, 480]` px by default). Codeg disconnects the
  message port when the contribution closes, switches hosts, or is disabled.

Declare `contributes.clientSurfaces` to add entries to the session header or
composer. Each entry has a unique `id`, a `title`, and `slot` set to
`sessionHeader` or `composer`. When a user opens the contribution,
`window.codeg.ready` resolves with `type: "clientSurface"`, the selected `slot`,
`folderId` if the session belongs to a workspace, and `conversationId` once
the conversation has been saved. The Workspace Inspector example declares one
entry in each slot.

### Plugin details and setup

A client bundle can contribute `contributes.pluginDetail` for its enabled
plugin details and `contributes.activationPanel` for setup after enablement.
Each contribution has an `id` and a `title`, and uses the reviewed
`client.entry`.

```json
{
  "pluginDetail": { "id": "details", "title": "About this plugin" },
  "activationPanel": { "id": "setup", "title": "Set up this plugin" }
}
```

Both contributions open on demand from Settings. The frame receives
`type: "pluginDetail"` or `type: "activationPanel"` from `window.codeg.ready`
and can use the same settings, server call, and event APIs as `settingsPanel`.

### Plugin screens and sidebar navigation

Declare `contributes.screens` for full-page client surfaces and
`contributes.sidebarItems` for entries at the top or bottom of Codeg's sidebar.
Each item opens a screen declared by the same plugin.

```json
{
  "screens": [{ "id": "overview", "title": "Overview" }],
  "sidebarItems": [
    {
      "id": "overview",
      "title": "Open Overview",
      "placement": "header",
      "screenId": "overview"
    }
  ]
}
```

Each array accepts up to 16 entries with unique IDs within that array.
`placement` accepts `header` or `footer`. Use `titleTranslations` to translate
either title. The screen body uses the reviewed `client.entry`, and
`window.codeg.ready` resolves with `type: "screen"`, its `id`, and the
app `locale`. Settings, declared server methods, and events use the connected
host.

Install and enable the [Plugin Navigation example](../examples/plugins/plugin-navigation)
to open its overview from the sidebar header and its help screen from the footer.

### Sidebar views

Declare `contributes.sidebarViews` to offer an alternative view in the
sidebar's content area. The user chooses a view in the sidebar's view options.
Each item has an `id`, `title`, and optional `titleTranslations`. Declare up
to 16 views with unique IDs in the same plugin and include `client.entry`.

Selecting a view opens its reviewed HTML entry and resolves
`window.codeg.ready` with `type: "sidebarView"`, the contribution `id`, and
the app `locale`. It uses the connected host's RPC, settings, and event APIs.
The sidebar header and footer remain available along with the view picker.
The selection is saved per connected host. If the contribution is withdrawn,
the sidebar returns to its conversation list.

Install and enable [Focus Notes](../examples/plugins/focus-notes), then select
it from the sidebar's view options. Enter a note and select **Save note** to
save it on that host.

### File panels

Declare `contributes.filePanels` to add views to matching text files in the
workspace file editor. Panels are read-only by default.

```json
{
  "filePanels": [
    { "id": "outline", "title": "JSON Outline", "extensions": ["json"] }
  ]
}
```

Include `client.entry` and declare up to 16 panels with unique IDs. Each panel
accepts `titleTranslations` and 1 to 16 unique lowercase ASCII extensions without
leading dots. Extensions match the final suffix of the file name
case-insensitively. Users open a panel from the file editor's view selector.

The reviewed HTML receives `{ type: "filePanel", id, fileName, locale }` from
`window.codeg.ready`. Call `await window.codeg.file.readText()` to read
`{ text, truncated, bufferRevision }` for the open file. The method takes no
path, truncates content cleanly at 64 KiB of UTF-8 text (`truncated: true`)
when larger, and is available while the panel is selected for that file. Use the
[JSON Outline example](../examples/plugins/json-outline) to view the structure
of an open JSON file.

Declare `writable: true` on a file panel to enable editing. Its reviewed HTML
can call `await window.codeg.file.writeText(text, options?)` to replace the
current open file's editor buffer. Pass a string of up to 64 KiB of UTF-8 text
and optional `{ expectedRevision?: number }`. The bridge automatically captures
`bufferRevision` from `readText()` and supplies it when `expectedRevision` is
omitted. Writes reject NUL characters, read-only files, files exceeding the
64 KiB truncation cap, and stale buffer revisions when user edits or external
reloads advanced the tab's `bufferRevision` (preventing silent overwrites). On
success it returns `{ updated: true, length, bufferRevision }`, where `length`
is the JavaScript string length. Codeg uses its usual save and external-change
conflict handling for the updated buffer. Leaving or hiding the file editor,
switching the file, or withdrawing the panel revokes access.

Install and enable the [JSON Editor example](../examples/plugins/json-editor),
open a `.json` file, and choose **JSON Editor** from the file view selector.
Edit the JSON and select **Apply to editor** to validate it and update the
open buffer.

### Workspace row badges

Declare `contributes.workspaceBadges` (legacy alias `workspaceRowBadges` is
also accepted on input) to put short status labels on
workspace rows in the sidebar. Each plugin can declare up to 16 badges with
unique IDs. `title` and optional `titleTranslations` name the badge. `method`
names a method in the same plugin's `server.methods`.

```json
{
  "workspaceBadges": [
    { "id": "worktree", "title": "Git worktree", "method": "worktree-badges" }
  ]
}
```

Codeg calls the method with the app `locale` and a batch of `workspaces`.
Each workspace has `folderId`, `parentFolderId`, and `branch`. A batch
contains up to 64 workspaces and fits the 64 KiB JSON request limit.
Treat a `null` branch as unavailable. Return an
array with one entry per workspace that needs a badge. An entry contains the
requested `folderId`, a nonempty plain-text `label` of up to 32 characters and
an optional `tone` of `muted`, `success`, `warning`, `danger`, or `info`.
Omit a folder to leave its row without this badge. See the
[input and result types](host-plugin-workspace-badges.d.ts).

Install and enable the [Workspace Row Badges example](../examples/plugins/workspace-row-badges)
to display a badge on Git worktree rows.

### Composer slash commands

Declare `contributes.slashCommands` to run a plugin method from the composer.
Each entry names a method in the same plugin's `server.methods`. This example
registers a workspace command.

```json
{
  "name": "workspace-check",
  "description": "Show the workspace handling this command",
  "argumentHint": "[label]",
  "scope": "workspace",
  "method": "show-context"
}
```

Declare up to 16 commands with unique names in each plugin. Use 1–48 lowercase
ASCII letters, digits and hyphens, starting with a letter. Codeg adds the leading
slash. The optional `argumentHint` and `descriptionTranslations` appear in
autocomplete. Codeg gives built-in commands priority, then enabled plugin
commands in catalog order, then commands advertised by the agent.

The `workspace` scope is available in workspace conversations, including drafts.
The `session` scope requires a saved conversation and also supports folderless
chats. Submitting a matching plain-text command calls the method on the current
host, with `{ name, args, folderId, conversationId }`. `args` is the trimmed
remainder of the text and accepts up to 8 KiB of UTF-8. For workspace commands,
`conversationId` is `null`. For folderless sessions, `folderId` is `null`.
Codeg displays a plain-text `message` of up to 512 characters when the method
returns `{ message }`. Return `null` for silent success.

Codeg handles the command locally and leaves a failed command in the draft for
retry. Commands use plain-text drafts without attachments or reference badges.
Disabling the plugin withdraws its commands from the composer.

Install and enable the [Composer Commands example](../examples/plugins/composer-commands),
then submit `/workspace-check hello` in a workspace or `/session-check hello`
in a saved session. See the [author types](host-plugin-slash-commands.d.ts) for
the manifest and method contracts.

### Insert text into the composer

An open `composer` contribution can call
`await window.codeg.composer.insertText(text)` to insert plain text at the
caret or replace the current selection. Codeg updates the draft through its
usual editor path and leaves sending to the user. The API accepts up to 16 KiB
of UTF-8 text after normalizing line endings to `\n`. Empty text and NUL
characters are rejected. On success it returns `{ inserted: true, length }`,
where `length` is the normalized JavaScript string length.

```js
await window.codeg.ready
await window.codeg.composer.insertText("Summarize the changes in this workspace.")
```

The method is available only to the active composer contribution. Closing
the surface, hiding the session or changing the session, workspace, or connected
host revokes its access. It works for a conversation's composer and the
composer within its canvas card.

## Plugin timeline items

Declare `contributes.timelineRenderers` with up to 16 entries. Each entry
has a `kind` of 1 to 32 lowercase ASCII letters, digits, or hyphens, starting
with a letter. Provide a positive `version`, a `title`, and optional
`titleTranslations`. The `(kind, version)` pair must be unique within the
plugin. The optional `dataSchema` uses the same JSON Schema rules as server
RPC contracts. Every renderer uses the plugin's reviewed `client.entry`.

Call a declared plugin method with a saved `conversationId` — or run a
conversation lifecycle hook — to receive the frozen fourth argument
`ctx` (`handle(method, input, settings, ctx)`). When a saved conversation is
bound, `ctx.timeline.append({ id, kind, version, data })` queues a timeline
item for that conversation. Methods called without a conversation omit
`ctx.timeline`.

An appended item must match a renderer declared by the calling plugin. It
uses an `id` of up to 64 lowercase ASCII letters, digits, hyphens, or dots,
starting with a letter. `data` may be any JSON value up to 64 KiB when
serialized as UTF-8. Codeg rejects oversized data and enforces the matching
renderer schema when present. The host assigns `pluginId`, `conversationId`,
and `updatedAt`. A plugin can keep up to 64 items per conversation and submit
up to 64 appends in one call. An existing `(conversationId, pluginId, id)`
is replaced. Codeg commits the appends atomically after a successful method
return and RPC output validation.

`host_plugins_timeline_list` takes `{ conversationId }` and returns items
from enabled plugins on that host, ordered by `updatedAt`, `pluginId`, and
`id`. The `host-plugins://timeline` event carries incremental updates
`{ conversationId, upserted?, removedIds?, fullReload? }` so clients merge
changes locally without refetching the full list unless `fullReload: true`
is set. Disabling a plugin hides its rows. Removing a plugin deletes its
stored rows.

The reviewed client receives `{ type: "timelineItem", kind, version, itemId,
conversationId, data, updatedAt?, locale }` from `window.codeg.ready` when
Codeg renders an item owned by that plugin, and receives subsequent data
updates over `window.codeg.onContextUpdate` without remounting the iframe.
Use a new renderer version when changing the shape of its stored data. See
the [timeline author types](host-plugin-timeline.d.ts) for the manifest and
method contracts.

Install and enable the [Timeline Review example](../examples/plugins/timeline-review)
on the connected host. Call `record-review` on `codeg.timeline-review` with a
saved `conversationId` and input such as
`{ "summary": "The review is ready.", "status": "passed" }`. The example
calls `ctx.timeline.append(...)` to upsert a `review-result` timeline item for
that conversation.

### Transform native timeline items

Declare `contributes.timelineTransformers` with up to 16 entries and unique
slug IDs. An API version 2 plugin needs both `server.entry` and `client.entry`.
Each entry has an `id`, an `itemType` of `tool_call` or `assistant_message`,
a `method` declared in the same plugin's `server.methods`, and
`rendererKind` and `rendererVersion` matching a renderer in that plugin.
A `tool_call` transformer can specify `toolNames` (exact matches) and/or
`toolNamePrefixes` (prefix matches), each selecting 1–16 distinct entries that
are nonblank, control-free, and at most 128 UTF-8 bytes. Matching is
case-sensitive. Leave both filters out to consider all tools.

Invoke `host_plugins_timeline_transform` through the current host transport
using the same flat request body on desktop and at
`POST /api/host_plugins_timeline_transform`.

```ts
{
  pluginId, transformerId, itemType, phase, conversationId?, locale?,
  item: { id, toolName?, status?, rawInput?, rawOutput?, text? }
}
```

Pass `phase: "streaming"` for an evolving source row and `"complete"` for
finished output or fetched history. `item.id` is the native source row ID
and must be nonblank and control-free. The serialized JSON `item` limit is
64 KiB. A supplied conversation ID must identify an existing, non-deleted
conversation on this host. Omit it or set it to `null` for an unsaved
session. The locale defaults to `en` and accepts nonblank, control-free
text up to 128 UTF-8 bytes.

The host verifies plugin availability and registration. An item type or
tool name that fails the selector returns `{ action: "keep" }` without
running the method. The method receives `{ transformerId, itemType, phase,
conversationId, locale, item }` and the plugin's saved settings through the
usual `handle(method, input, settings, ctx)` contract. Fields missing from the
source snapshot remain absent. When a saved conversation is bound, `ctx.timeline.append`
is available to API version 2 plugins just like other conversation-scoped calls.
Declared `server.rpc` schemas are enforced. JavaScript `undefined` is
converted to JSON `null` before RPC output validation. When a matched plugin's
settings change (`host-plugins://settings-changed`), Codeg automatically
re-evaluates affected timeline transforms so completed rows refresh promptly.

| Method result | Host result and rendering |
| --- | --- |
| `null`, `undefined` or `{ action: "keep" }` | `{ action: "keep" }` keeps the native source row. |
| `{ action: "omit" }` | Hide the source row in the current view. |
| `{ action: "replace", items: [...] }` | Render 1–4 replacements with the selected plugin's timeline renderer. |

A replacement is `{ id?, kind, version, data }`. `kind` and `version` must
match the transformer target exactly. Each `data` must fit within 64 KiB
of JSON and satisfy the renderer's `dataSchema`, when present. Explicit
IDs must be unique within the response and follow the timeline item slug
rules. When an ID is omitted, the index identifies that replacement.

The host returns a controlled error on timeout, exception, or invalid output.
The UI falls back to the native row on errors and keeps the native row until
a plugin returns `omit` or `replace`.

Install and enable the [Tool Output Card example](../examples/plugins/tool-output-card)
on the connected host to transform test runner output into a live-updating
result card.

## Composer attachment sources

Declare up to 16 entries in `contributes.attachmentSources` to add searchable
sources to the composer's attachment menu. Each entry has a unique `id`, a
`title`, and a `method` declared in the same plugin's `server.methods`.
Attachment sources require a reviewed `server.entry`.
Optional `pickerTitle` and `searchPlaceholder` customize the picker. Use
`titleTranslations`, `pickerTitleTranslations`, and
`searchPlaceholderTranslations` to localize those fields. A picker title or
search placeholder needs a nonempty fallback when its translations are
present.

Codeg searches through `host_plugins_call` with
`{ query, folderId, conversationId, locale }`. The IDs are `null` when their
workspace or saved conversation is absent. Return `{ items: [...] }` with
`id`, `title`, and `text` on each item. Add `identifier`, `subtitle`, `url`,
or `resourceType` as optional metadata.

The picker accepts up to 20 results. Each `text` snapshot has a 16 KiB UTF-8
limit and may not contain NUL characters. An optional `url` must use HTTP or
HTTPS. Searches also use the server module's shared JSON message limit.
Selecting a result attaches its text snapshot to the current composer draft.
Disabling the plugin, switching conversations, or replacing the host Transport
invalidates previous search results.

Install and enable the [Issue Attachments example](../examples/plugins/issue-attachments),
then open **Example Issues** from the composer's attachment menu and search
for `DEMO-104` or `docs`. The [author types](host-plugin-attachment-sources.d.ts)
describe the manifest, search input, and search output.

## Composer pills, input activities, and session actions

Declare `contributes.composerPills` for buttons in the active composer,
`contributes.sessionActions` for entries in its session context menu, and
`contributes.inputActivities` for status text beside the editor. A plugin can
declare up to 16 pills, 16 session actions, and 8 input activities. Each entry
has a slug `id`, a `title`, and optional `titleTranslations`. IDs are unique
within each contribution array.

Pills and session actions accept `description` and `descriptionTranslations`.
A pill can also provide `label` and `labelTranslations` for its visible text.
The localized title is the default visible label. Every nonempty translation
map needs its corresponding fallback text. On desktop viewports, Codeg shows up
to 3 pills inline and folds additional pills into an overflow menu; on narrow
or mobile viewports, pills collapse into the overflow menu so the composer bar
remains compact.

Set `scope` to `draft`, `session`, or `all`. Pills and activities default to
`all`. Session actions default to `session`. Default scopes may be omitted
from the catalog. Match the scope to the current composer or context menu.
The runtime scope is always `draft` or `session`. A draft or an unsaved
session can have a `null` conversation ID.

Pills and session actions declare `action` using the platform-wide `type`
discriminator.

| `action.type` | Fields and behavior |
| --- | --- |
| `openWorkspacePanel` | Open `panelId` in the active workspace. This needs an active folder. |
| `openClientSurface` | Open `surfaceId` in its declared slot for the current context. |
| `openScreen` | Open `screenId` on the connected host. |
| `callMethod` | Call `method` and apply its result to the active composer. |
| `insertText` | Insert `text` at the caret or replace the selection. Optional `textTranslations` localize the inserted text. |
| `menu` | On a pill, show 1–16 `items` with unique slug IDs, titles, optional title translations, and one of the five leaf actions above. |

Navigation targets must be declared in the same plugin's `workspacePanels`,
`clientSurfaces`, or `screens`. Method targets must be declared in the same
plugin's `server.methods`. A plugin with only static insertions or declarative
workspace panels can use API version 1. Server methods and client surfaces
require the corresponding API version 2 module.

All dynamic calls use `{ pluginId, method, input }` through the connected
host's `host_plugins_call` command or `POST /api/host_plugins_call` route.
The host checks plugin availability and method registration, and applies
any `server.rpc` contracts. For `callMethod`, send
`{ source, itemId, menuItemId?, scope, folderId, conversationId, locale }`.
Use `source: "composerPill"` for a pill or its menu item, and
`source: "sessionAction"` for a session action. Include `menuItemId` only
when a pill menu item is selected. Use `null` for unavailable IDs.

The method returns `{ insertText?, notice? }`. For manifest text, translations,
and returned `insertText`, clients normalize CRLF and CR line endings to LF
and validate the result as nonempty, NUL-free text of at most 16 KiB in UTF-8.
The host applies the same check to manifest text during installation. The
editor handles insertion as a draft edit and leaves sending to the user.
Show `notice` as plain text.

Each input activity declares a `method`. Its input is
`{ activityId, scope, folderId, conversationId, locale }`, using the same
context rules. The result is `null` or
`{ visible, tone?, title, detail? }`. Hide the activity if the result is
`null` or `visible` is false. The optional `tone` is `muted` or `warning`.
Display `title` and optional `detail` as plain text, with UTF-8 limits of
256 and 1,024 bytes respectively and no control characters. Validate dynamic
results before applying them, including when the plugin omits its RPC schema.

Recompute contributions from the enabled catalog when the active workspace,
session, composer scope, or connected transport changes. Withdraw items when
their plugin is disabled, removed, or their context is left. Scope pending
requests to the transport, plugin, and active composer or session identity.
Discard superseded results and responses from an old context, including
after a workspace or host switch, plugin update, or composer close. Apply
activity results as display state and run actions only on user selection.

See the [author types](host-plugin-composer-pills.d.ts). Install and enable
the [Composer Review example](../examples/plugins/composer-pills) to try a
localized Review tools menu, checklist and summary pills, a session review
action, and an input activity that appears in a workspace.

## Persist plugin settings

Declare `settings` with a positive integer `version`, a JSON Schema whose root
has `type: "object"`, and a `defaults` object that satisfies that schema. Codeg
keeps one value per installed plugin on the connected host. Values may contain
up to 16 KiB of JSON. Schema references resolve within the supplied schema.

`await window.codeg.settings.read()` gives `{ version, revision, value }`.
Save an edited copy with `await window.codeg.settings.save(revision, value)`.
If another client saved first, read the latest revision and apply the edit to
that value. Saving settings emits a `host-plugins://settings-changed` event
(`{ pluginId, revision }`) so subscribed clients can react immediately. Server
methods get the active settings as the third argument to
`handle(method, input, settings)`.

Increase `settings.version` when changing the shape. When the stored value
satisfies the new schema, Codeg can keep it directly. To transform an older
value, declare `settings.migrate: true` and handle `settings.migrate` in the
server entry. The method receives `{ fromVersion, toVersion, value }`. Return
the replacement settings object. Codeg calls the migration when the user
enables the update, then validates and stores the result together with
enablement. If it fails, the original value stays available for a later retry.

## New Workspace form items

Declare `contributes.newWorkspaceItems` to add up to 16 controls per plugin.
Each item has an `id` and `title`. IDs are unique within the plugin and use the
usual manifest slug rules. `titleTranslations`, `descriptionTranslations`,
`placeholderTranslations`, and static option `labelTranslations` follow the
localized label rules above. A nonempty translation map needs its corresponding
fallback text. Set `target` to `"workspace"` or `"worktree"` to show the
control in one form. The default `"all"` shows it in both forms and may be
omitted from the catalog.

| `control.type` | Fields and behavior |
| --- | --- |
| `combobox` | `searchMethod` takes the current `query` and returns up to 20 matches. `placeholder` and `placeholderTranslations` are optional. Selecting a match applies its `patch`. |
| `select` | Supply exactly one of `options` (1–32 static options) or `optionsMethod` (returns up to 32 options). Each static option has a unique slug `id`, `label`, and optional `labelTranslations`, `description`, `descriptionTranslations`, and `patch`. The control accepts the same placeholder fields as `combobox`. |
| `toggle` | `defaultValue` defaults to `false`. On user change, use `enabledPatch` or `disabledPatch` for the new value and call `onChangeMethod` if declared. Supply a method or at least one nonempty patch. |
| `action` | Call `method` when the user activates the control and apply its returned `patch`, if present. |

A plugin with only static items can use `apiVersion: 1`. A dynamic control
uses `apiVersion: 2` with a server module. All referenced methods must appear
in the same plugin's `server.methods`.

The form sends `{ pluginId, method, input }` through the connected host's
transport, using the desktop command `host_plugins_call` or the server route
`POST /api/host_plugins_call`. The host checks that the plugin is enabled and
the method is declared, supplies that plugin's saved settings, and enforces
any `server.rpc` schemas for the method. The input is
`{ itemId, target, query?, value?, folderPath?, baseRef?, branch?, metadata?, locale }`.
The runtime `target` is `"workspace"` or `"worktree"`. `query` carries
combobox search text, including an empty string for an empty search. `value`
carries the new boolean for a toggle. The host omits unavailable form fields.
`metadata` contains only this plugin's metadata from the current draft.

Search and options methods return `{ items: [{ id, label, description?, patch? }] }`
with unique slug IDs within the result. An empty `items` array is valid.
Return display text for the supplied `locale`. Toggle and action methods
return `{ patch? }`, where `{}` leaves the draft as it is.

A `patch` can include `branch`, `baseRef`, `rootPath`, and `metadata`. Omitted
fields retain their draft values. An explicit `null` clears a branch, base ref,
or root path suggestion.

- `branch` and `baseRef` accept up to 256 UTF-8 bytes of nonempty Git ref text.
  Git ref restrictions include `..`, `@{`, an initial `-`, and path
  components beginning with `.` or ending with `.lock`.
- `rootPath` accepts nonempty single-line text up to 1,024 UTF-8 bytes.
  All three string fields reject control characters and Unicode line and
  paragraph separators. The user can edit the suggested path, and submitting
  the form runs the normal path, Git, and worktree validation.
- `metadata` accepts up to 16 keys matching `[A-Za-z0-9._-]{1,64}`.
  Values are strings, finite numbers, booleans, or `null`. Strings are limited
  to 512 UTF-8 bytes and reject control characters. The compact JSON metadata
  object is limited to 4 KiB. Merge entries by key, with `null` removing a
  key. Keep metadata scoped to its contributing plugin and the current form
  draft.

Clients validate dynamic result shapes, limits, and patches before displaying
or applying them, including for methods without RPC schemas. Render result
labels and descriptions as plain text. When a toggle supplies both a static
patch and a dynamic result, validate the result before applying the combined
patch. The dynamic patch takes precedence for fields and metadata keys that it
supplies.

Debounce combobox searches and cancel or discard superseded requests. Mount
items from the enabled catalog for the current host and form target. Invalidate
pending results when the dialog closes, the selected repository, target, or
transport changes, or a plugin is disabled, updated, or removed. Freeze the
draft while submission is in progress. Withdraw disabled or removed controls
and their pending results. Discard plugin metadata when the draft is
discarded, its host or repository changes, or the contributing plugin is
withdrawn.

See the [author types](host-plugin-new-workspace-items.d.ts) and the
[New Workspace Issues example](../examples/plugins/new-workspace-issues).
Install the example from its directory and enable it. Search for `DEMO-12` in
either form and select the issue to suggest a branch and attach its ID to the
draft. The New Worktree form also offers a **Mark as draft** toggle.

## Plugin services and published events

API version 2 plugins with `server.entry` can declare top-level `services`
and `events` alongside `server` and `settings`. See the [author types](host-plugin-services.d.ts).

### Services

`services.provides` lists up to eight `{ name, version, methods,
description?, descriptionTranslations? }` contracts. Use a unique slug such
as `workspace.metrics`, an integer version from 1 to 4,294,967,295, and 1–16
unique methods from this plugin's `server.methods`. A nonempty description
translation map requires a fallback description.

`services.requires` lists up to eight `{ service, minVersion?, optional?,
providerPluginId? }` dependencies, with unique service slugs. `minVersion`
defaults to `1` and `optional` defaults to `false`. A plugin cannot require
a service it provides.

To prevent another plugin from impersonating a sensitive service name, set
**`providerPluginId`** on a `services.requires` entry (P1-5). When pinned,
Codeg only allows that exact plugin ID to satisfy the dependency at activation
and call time; another enabled plugin exposing the same service name is
rejected.

Enable the provider before enabling a plugin with a strong dependency.
Activation requires an enabled provider at or above each strong dependency's
minimum version (and matching `providerPluginId`, when set). An
`already_exists` error identifies a service name and its enabled provider. A
`dependency_missing` error lists unavailable services and services with
insufficient versions. The structured `i18nParams` fields are `service` and
`providerId` for conflicts, or `missingServices` and `incompatibleServices`
for dependency failures.

Disabling, removing, or updating a provider can disable its strong
dependents and their dependents in the same catalog transaction. The
`host-plugins://changed` event tells clients to refresh their catalog.
Re-enable a compatible provider, then explicitly re-enable the affected
plugins in dependency order. Optional dependencies leave the caller enabled.

### Unified server method context (`ctx`)

API version 2 handlers receive the unified frozen fourth argument
`handle(method, input, settings, ctx)` where
`ctx = { conversationId, services?, events?, timeline? }` (P0-3). A single
method invocation can combine `ctx.services.call`, `ctx.events.emit`, and
`ctx.timeline.append` together when the manifest declares those capabilities
and a saved conversation is bound. `settings.migrate` continues to receive
three arguments.

`ctx.services.call(serviceName, method, input)` synchronously returns a JSON
value. The service must be a declared dependency. The enabled provider must
meet the requested version, match any pinned `providerPluginId`, and expose
the method in the named service. Codeg runs the provider in its own QuickJS
sandbox with its own saved settings, and checks any `server.rpc` input and
output schemas. An unavailable optional service or a failed call throws a
JavaScript error.

The top-level call and its descendants share the 500 ms execution deadline.
Each tree allows up to two service hops, eight service calls, and 64 KiB of
serialized service input and output combined. A service cannot call back
into a plugin already on the active stack. The regular size limit still
applies per RPC message.

### Published events

Declare up to 16 `events.publishes` contracts with
`{ name, scope?, payloadSchema?, description?, descriptionTranslations? }`.
Use unique slug names such as `metrics.summary`. The optional payload schema
uses the same JSON Schema rules as server RPCs.

Call `ctx.events.emit(name, payload, target?)` to stage a declared event.
Payloads are JSON and limited to 16 KiB each. Up to 16 events can be staged
across a top-level call and its service calls. The scope determines the target.

| Scope | Target |
| --- | --- |
| `host` (default) | Omit the target or pass `{}`. |
| `workspace` | Pass `{ folderId }` for an existing workspace. |
| `session` | Pass `{ conversationId }` for an existing conversation, optionally with its matching `folderId`. |

The host validates target records and publishes the queued batch in order
after the outer handler and its RPC output checks succeed. It rechecks the
activation generations of the caller and successful providers before
publishing. A failed service call discards its own queued events, even when
the caller catches the error. A failed top-level call or an invalid target
record discards the entire batch.

The `host-plugins://plugin-event` channel carries
`{ pluginId, event, scope, folderId, conversationId, payload, emittedAt }`.
The host stamps the plugin ID of the emitting handler, including when that
handler runs as a service provider. Absent IDs appear as `null` and
`emittedAt` is a UTC timestamp. Events are live notifications on the connected
host.

To integrate the client bridge, subscribe on the active transport and forward
the surface's own enabled plugin events through `window.codeg.events.subscribe`.
Require the matching `folderId` for workspace events, and the matching
`conversationId` and any supplied `folderId` for session events. Withdraw
subscriptions when the surface closes, its context changes, or its plugin
is disabled or removed. Typed events expose `payload`. Existing lifecycle
observations expose `data`.

Install and enable the [metrics provider](../examples/plugins/service-provider),
then install and enable the [metrics consumer](../examples/plugins/service-consumer).
Open **Workspace Metrics** in the right workspace panel and select **Refresh
metrics**. The consumer calls `workspace.metrics` v1 (pinned to
`codeg.metrics-provider`) and publishes `metrics.summary` for the active
workspace. The examples use English, Spanish, and Simplified Chinese.

## Workspace lifecycle hooks

Declare `contributes.lifecycleHooks` as a list of `{ event, method }` entries.
The server entry receives these private methods through `handle`. Keep hook
methods out of `server.methods`. Use the [lifecycle TypeScript declarations](host-plugin-lifecycle.d.ts)
to type a handler and its result before bundling your server entry.

| Event | Input | Effect |
| --- | --- | --- |
| `workspace.open.before` | `{ path }` | Runs when a user opens by path. Return `null` to keep the path, or `{ path }` with an absolute replacement. |
| `workspace.open.after` | `{ folderId, path }` | Observes a completed open by path or reopening a saved folder by ID. |
| `workspace.close.after` | `{ folderId }` | Observes removing an open folder from the workspace. |
| `workspace.create.before` | `{ path }` | For a path first registered through the workspace UI, after `workspace.open.before`. Return `null` or an absolute replacement `{ path }`. |
| `workspace.create.after` | `{ folderId, path, name, parentId }` | Observes the first registration of a workspace, including closed workspaces and worktrees registered by CLI runs or delegated agents. |
| `workspace.archive.after` | `{ folderId, path, name, parentId }` | Observes removing the saved workspace record from history or archiving it through worktree cleanup. |

The host applies before hooks in plugin ID order and uses each replacement as
the next hook's input. An error, invalid response or timeout stops the open.
The create transformation runs when the path returned by the open hooks has
no saved workspace ID. A worktree is registered at the checkout's actual path.
Reopening a saved or previously archived folder reuses its workspace ID.
Closing a workspace keeps the record available in history.
After hooks run asynchronously. Return a JSON value to publish it to that
plugin's open client surfaces, or `null` to skip publishing. Check for `data`
before reading a lifecycle event.

```js
const unsubscribe = window.codeg.events.subscribe((event) => {
  if ("data" in event) {
    console.log(event.event, event.folderId, event.data)
  }
})
```

Call `unsubscribe()` when the listener is no longer needed. A workspace client
surface receives events for its own folder. The stream delivers live events
without replay.

Install the [Workspace Lifecycle example](../examples/plugins/workspace-lifecycle)
and open its **Workspace Events** settings panel. Open or close a folder in a
second Codeg window connected to the same host to see the events. Opening
`workspace-alias` by path opens the sibling `workspace-real` directory.
For a first registration, the same example maps `workspace-create-alias` to
`workspace-real` in `workspace.create.before`.

## Worktree lifecycle hooks

Register `worktree.create.before` to choose the destination for a new worktree.
Codeg awaits the hook before creating the checkout for workspace actions,
per-run automations, work tasks, and CLI runs. Return `null` to keep the
proposed path or `{ path }` with a new absolute path. The destination must be
unused and outside Git metadata. Codeg runs enabled handlers in plugin ID
order. A handler error, invalid destination, or timeout aborts creation.
The source, branch and base commit come from the original operation.

The Workspace Lifecycle example places a path ending in `-request` at the
corresponding `-checkout` path. Clients calling `git_worktree_add` directly
can set `allowPluginDestination: true` and use the returned path for workspace
registration. The older request shape retains the requested path and `null`
response.

Declare `worktree.create.after` to observe new checkouts made through the
desktop or Web workspace, per-run automations, work tasks, or `codeg-cli run
--worktree`. Recreating a task checkout from its saved branch also emits this
event. Declare `worktree.archive.after` to observe removals from the workspace
or task cleanup and the checkout removed after a failed CLI launch.

All three hooks receive `{ folderId, repositoryPath, path, branch, origin }`.
`folderId` identifies the owning project when known. `path` is the proposed or
actual checkout path, `branch` may be `null`, and `origin` is `workspace`,
`automation`, `task`, or `cli`. The archive event refers to the checkout. A branch can survive
archive. The after hooks are live observers and use the same client event stream
as workspace hooks. Changes made directly in an external Git process are
outside this stream.

With the Workspace Lifecycle example enabled, create and remove a worktree
from a test repository. The example's settings panel shows the checkout path
for both events.

## Awaited session hooks

Declare these events in `contributes.lifecycleHooks` with private method names.
Codeg runs enabled handlers in plugin ID order, with a shared three-second
deadline for each chain and the usual per-invocation execution limit.
`conversationId` and `folderId` may be `null` before a session is linked.

### `session.prompt.before`

The hook receives `{ conversationId, folderId, agentType, prompt }` before
Codeg records or sends the user prompt. `prompt` joins user text blocks with
newlines and is empty for attachment-only input. Attachments and Codeg's
internal prompt suffix are outside the hook input.

Return `null` or `undefined` to carry the current prompt forward. Return
`{ prompt: string }` to pass replacement text to the next hook. The replacement
must contain non-whitespace text and fit in 128 KiB of UTF-8. NUL is invalid
and Codeg strips the reserved routing separator. When the chain supplies a
replacement, Codeg puts a single text block where the first text block was,
or at the start for attachment-only input, and preserves the attachment blocks.

Return `{ reject: string }` to block the send. Use a nonblank reason of up to
512 UTF-8 bytes without control characters. The command error includes the
plugin ID and reason. A thrown error, timeout, invalid response, or oversized
runtime message also blocks the send. The session stays available for retry
without a turn, transcript entry, or user-message event for the blocked prompt.

### `session.permission.before`

The hook receives `{ conversationId, folderId, agentType, requestId, title,
toolKind?, rawInputPreview?, options }` before Codeg queues a permission card.
Each option has `{ optionId, name, kind }`. The optional `rawInputPreview`
is a UTF-8 prefix of the tool input's JSON representation, up to 4 KiB.
A shortened preview may end inside a JSON value. ACP metadata and tool output
are outside the hook input.

- Return `null` or `undefined` to defer to the next hook. If each hook defers,
  Codeg queues the request in the normal approval flow.
- Return `{ action: "select", optionId }` to choose an exact option ID from
  this request, or `{ action: "cancel" }` to send ACP `Cancelled`. Either
  valid decision ends the chain and bypasses the permission card.
- **Fail-closed safety guardrails**:
  - Plugins are **never** allowed to select an `allow_always` option; any
    attempt to grant persistent approval is rejected by the host.
  - When the tool input exceeds 4 KiB and `rawInputPreview` is truncated,
    plugins are **forbidden from auto-approving** (selecting any `allow_*`
    option is rejected; deferring, rejecting, or cancelling remains allowed).
  - A thrown error, timeout, unknown option ID, disallowed selection, or
    invalid response ends automation for that request (fail-closed). Codeg
    logs the failure, marks the queued permission request with
    `requireHuman: true`, displays a human-review fallback badge on the
    approval card, and blocks chat-channel auto-approval so a human must
    confirm the action. No later hook can approve the request after a failed
    or rejected hook.

A plugin decision emits `session.permission.resolved` for workspace sessions
with `origin: { kind: "host_plugin", plugin_id }` and the selected option ID
or `null` for cancellation. A selected option also records a tool approval when
the request identifies a tool call. Stopping the turn or withdrawing the ACP
request cancels pending policy evaluation. Codeg's interactive-question bridges
and explicit `codeg-cli` run policies keep their existing approval flows.
Disabling or removing a plugin excludes it from new hook chains and invalidates
its in-flight result.

Install the [Session Guard example](../examples/plugins/session-guard) to
reject a prompt containing `EXAMPLE_SECRET_PLACEHOLDER`. For a tool of kind
`delete`, it chooses an offered `reject_once` option or cancels the request.

## Live session hooks

Plugins can observe Codeg-managed ACP sessions associated with a workspace.
These hooks receive `folderId`, `connectionId`, `conversationId` when linked,
`agentType` and the event-specific `detail` below. Results use the same live
client event stream as workspace hooks.

| Event | `detail` |
| --- | --- |
| `session.started` | `{ sessionId }` from the agent when starting or loading a session. |
| `session.turn.started` | `null` when the connection enters its prompting state. |
| `session.turn.completed` | `{ stopReason }` from the completed turn. |
| `session.permission.requested` | `{ requestId, queued }` when a request becomes visible. |
| `session.permission.resolved` | `{ requestId, optionId, origin }` when the request is answered or withdrawn. |

### Tool result events

Register `session.tool.completed` to observe a live ACP tool call in a
saved conversation when its status first becomes `completed` or `failed`.
The handler receives the conversation and connection IDs, workspace ID when
available, agent type, and `detail` with `toolCallId`, `kind`, `status`, and
`outputKind`.

For text and errors, `outputPreview` contains up to 4 KiB of the recorded
UTF-8 text. `previewTruncated` marks a shortened preview. Structured
results use `outputKind: "structured"` with a null preview. The hook runs as
an observer and the original tool result continues to the agent.

The Workspace Lifecycle example emits the tool ID, status, and output kind
to its settings panel without including the preview.

## Agent creation, launch, close, and archive hooks

Register `agent.create.before` to set an initial conversation title. It
receives `agentType`, `folderId`, `kind`, `parentConversationId`, and the
proposed `title`. `kind` is `regular`, `chat`, or `delegate`. Folderless chat
has a `null` `folderId` at this stage. Return `null` to keep the proposed
title, or `{ title }` with up to 200 characters, at least one non-whitespace
character, and no control characters. Later hooks receive the preceding
hook's title. Invalid output, a failed handler, or a timeout aborts creation
before the conversation row is inserted. Codeg's normal automatic title
updates can still rename the conversation.

Register `agent.create.after` to observe the new conversation. It receives
the saved title and IDs, including `conversationId` and a `folderId` that
identifies the hidden folder for folderless chat. These hooks cover workspace
and folderless conversations, delegated agents, CLI runs, automation, work
tasks, and chat-channel tasks. A live ACP connection may already exist when
the first prompt creates the conversation. In that flow the after hook runs
once the connection is linked to the row. Importing or forking a conversation
uses its own lifecycle.

To try the Workspace Lifecycle example, pass `Plugin creation demo` as the
title to the create-conversation API. The plugin sets the title to
`Plugin-created agent` and displays the event in its settings panel.

Register `agent.open.before` to contribute environment variables before Codeg
launches a new ACP process or resumes a saved session in a fresh process. It
receives `agentType`, `workingDirectory`, `sessionId` when resuming, and the
`env` returned by earlier plugin handlers. Return `null` or `{ env }` with the
complete plugin environment. Codeg accepts up to 16 keys prefixed with
`CODEG_PLUGIN_`. Use uppercase letters, digits, and underscores after the
prefix. Values may contain up to 1,024 UTF-8 bytes without control characters.

Existing configured environment values take precedence. The handler receives
the plugin contributions only. Codeg skips this hook when returning a reused
connection. Throwing, returning an invalid result, or timing out aborts the
launch before the process starts. In the Workspace Lifecycle example, launches
from a directory named `plugin-launch-demo` get a `CODEG_PLUGIN_WORKSPACE_LABEL`.

Register `agent.close.after` to observe the teardown of an ACP connection
that had a live agent session. Its input has `agentType`, `sessionId`,
`connectionId`, optional `folderId` and `conversationId`, and an `outcome` of
`closed` or `error`. The payload comes from the connection's own session
state, including when Codeg has already removed it from the live map.

Register `agent.archive.after` to observe the normal conversation delete
operation after Codeg saves its archive state. Its input has `folderId`,
`conversationId`, `agentType` and `sessionId` when known. Concurrent delete
requests emit the archive hook once for the persisted transition.

## Install from a source

**Settings → Plugins → Add Plugin** accepts these public sources:

- An npm name such as `@scope/package`, with an optional exact version or tag.
  Publish `codeg-plugin.json` at the package root. Codeg reads the manifest
  from the SHA-512-verified tarball. The npm registry selector also offers the
  China mirror.
- A GitHub repository such as `owner/repo` or `https://github.com/owner/repo`.
  Append `#ref` to select a branch, tag, or commit. Codeg resolves the reference
  to a commit and reads `codeg-plugin.json` at that commit's repository root.
  For a manifest in a subdirectory, use a GitHub `/tree/<commit>/<directory>` URL.
- An absolute directory path containing `codeg-plugin.json`. The path is on the
  connected Codeg host, including when you use a remote workspace.

For a file on the browser's machine, use **Import Manifest**. The catalog stores
the manifest and its resolved source. Codeg starts each installed plugin
disabled. Contributions run through the host APIs described above.

## Review the installation

All source-based installations use a two-step review flow
(`host_plugins_preview_install` followed by `host_plugins_confirm_install`).
Select **Review installation** to load and validate the manifest on the
connected host before anything is installed.

The installation review shows:

- The plugin name, ID, version, and resolved source (the full commit for
  GitHub, the exact package version and registry for npm, or the resolved path
  for a host directory).
- A **capability risk summary** derived from the manifest:
  - **Standard**: declarative manifest contributions only.
  - **Elevated risk**: active host capabilities such as a server runtime,
    client UI, server methods, lifecycle hooks (distinguishing **Blocking**
    interception hooks from **Read-only** observers), writable file panels,
    model tools, or inter-plugin services.
  - **Native execution**: highest-severity warning for plugins that register
    native binaries or ACP providers executing directly on the connected host,
    listing each provider's name, distribution type, command/package summary,
    arguments, environment variable keys, and SHA-256 digest when present.

When you select **Install**, the host commits the reviewed manifest from
memory. A preview ticket is valid for up to five minutes, can be used once, and
is strictly bound to the connected host that created it. Switching hosts
automatically closes any open installation review and cancels pending actions
bound to the previous host. Codeg runs the manifest's declared contributions
only after you enable the plugin.

## Update an installed plugin

Use the update button next to a source-installed plugin in **Settings → Plugins**.
Codeg reads the manifest from the same host directory, GitHub reference, or npm
registry and version selector used at installation. An unqualified npm package
follows `latest`. A GitHub repository without a reference follows its default
branch. An exact npm version or GitHub commit stays pinned. Older catalog entries
with only a resolved version or commit stay pinned to it. For older npm entries
with no saved registry, Codeg uses the official npm registry.

Codeg verifies the same plugin ID and rejects older manifest or npm package
versions. A GitHub reference advancing to a new commit updates the stored source
even if the manifest is identical. A successful update keeps the enabled state
when the server module, client module, and their declarations are unchanged.
An update that changes the turn hook clears the plugin's in-memory turn activity.
Other connected clients receive a catalog change notification after the update.
For plugins imported as standalone files, remove the plugin and import the new
manifest to replace it.

## Discover plugins from an index

Select **Discover Plugins** in **Settings → Plugins** and enter an HTTPS URL to
a trusted index. Codeg validates the index before showing its entries. An index
uses this shape:

```json
{
  "apiVersion": 1,
  "plugins": [
    {
      "id": "codeg.turn-activity",
      "name": "Turn Activity",
      "description": "Show completed agent turns.",
      "versions": [
        {
          "version": "1.0.0",
          "source": "https://github.com/owner/repository#v1.0.0",
          "registry": "npm"
        }
      ]
    }
  ]
}
```

Index metadata is third-party content. Codeg resolves the selected source,
validates the `codeg-plugin.json` manifest, and checks its ID and version against
the index entry before showing the installation review. Index entries may
use exact npm versions or GitHub references, while absolute host directories
and floating npm selectors are rejected by the index validator.

See the [example index](../examples/plugins/index.json) for a complete file.
Codeg keeps up to eight successfully loaded index URLs in the browser profile so
they can be selected again from **Saved indexes**. The index content is fetched
again each time it is loaded.

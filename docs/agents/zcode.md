# ZCode

Codeg runs the program inside your own [ZCode app](https://zcode.z.ai): its app-server, started with `zcode.cjs app-server --stdio` and spoken to in ZCode's own protocol. Nothing sits between the two, and there is nothing to install beside the app.

## Setup

1. Install the ZCode app, version `4.2.1` or later. It updates itself: open it when Codeg says that a later version is needed.
2. Install Node.js 22.16 or newer (Bun is not supported).
3. Sign in in the ZCode app, or in Codeg under **Settings → Agents → ZCode**, or give ZCode an API key there.
4. Select ZCode in a workspace.

On a server, all of this is on the machine that runs Codeg's backend, not on the one with the browser.

Codeg looks for the app where its installers put it, then for the `zcode` command on PATH, and uses the first Node.js on PATH or in a Node version manager that can run ZCode. For a nonstandard installation, set `ZCODE_BIN` to ZCode's JavaScript entry (`resources/glm/zcode.cjs` inside the app) and `ZCODE_NODE` to a Node executable in ZCode's environment variables in Codeg. Use absolute paths or command names on PATH; a relative path is refused because each workspace would resolve it differently. Paths with spaces are supported; do not put extra shell quotes around values. An invalid explicit override fails instead of selecting another installation. npm and pnpm launchers and Unix links are resolved to their JavaScript target. The preflight rows **Official ZCode runtime** and **Node.js** show what was found.

## What it runs on

**The app's own settings.** ZCode uses what is set up in its app: a sign-in, a team's plan, or a GLM Coding Plan key added under its model provider settings. Codeg reads these files and writes none of them. The sign-in that Codeg offers is ZCode's own `zcode login`, for Z.ai accounts; for a BigModel account, sign in in the app or run `zcode login bigmodel`. Where the system keyring holds the sign-in and Codeg cannot open it, as on a server, use a key. Keys that `zcode-acp setup` of the community bridge has saved still work.

**A model provider of Codeg's.** Add one to ZCode under **Settings → Agents → ZCode** to run it on any service that speaks Anthropic Messages, OpenAI Chat Completions or OpenAI Responses. The conversation then has that provider's models only, and the app's settings stay as they are.

The requests of a ZCode Start Plan may need a captcha that only the app can show. GLM Coding Plans are not affected.

## Attachments

Images, PDFs and other embedded files are uploaded to ZCode, up to 20 MiB each. An embedded text goes into the message under its path. File links remain references that ZCode opens with its own tools.

## Skills

Codeg's Skills settings can list, read, create, edit, delete and import ZCode
directory bundles (`<id>/SKILL.md`). ZCode also appears in the custom, expert,
science, Office and UI Render skill installation matrices.

Codeg uses the folders the official ZCode runtime loads skills from. Global
skills live in `~/.zcode/skills/` and then the shared `~/.agents/skills/`, both
in your home directory. New global skills and Codeg installation links go into
`~/.zcode/skills/`, which keeps them separate from the shared store. Flat `.md`
files are not ZCode skill bundles.

Project skills are created in `<session cwd>/.zcode/skills/`, where ZCode's
own settings create them. Codeg also lists and edits the other project skills
ZCode loads: those in `<session cwd>/.agents/skills/` and, when the session cwd
is inside a Git repository, those in both folders of every parent folder up to
the repository root. A skill from a parent folder is edited where it is. When
several of these folders contain the same skill folder, Codeg lists and edits
only the first: the one nearest the session cwd, and within one folder the
`.zcode` copy. ZCode ranks these folders in the same order, but it picks a skill
by the `name` in its `SKILL.md`, and prefers a global skill with the same name.

`ZCODE_HOME` does not move these folders. The runtime's global skill folders
always hang off the home directory, and its project folders off the session
cwd. Extra folders added with ZCode's `skills.roots` setting are not listed. Codeg finds the home directory the way ZCode's Node runtime does, from
`HOME`, or `USERPROFILE` on Windows, in Codeg's own process environment. It does
not read the agent's environment overrides.

In a conversation a skill is called by `$name`, and the command menu lists the
ones in these folders. Codeg manages user-owned files and installation links.
Native per-path disable flags in `cli/config.json` still apply; Codeg does not
rewrite those flags or edit plugin caches. Reconnect the conversation after
changing skills so that the menu has them.

## Conversations

ZCode keeps its conversations in `~/.zcode/cli/db/db.sqlite`, and Codeg reads them there, those of the app and of its command line too: **Import Local Sessions** lists them. No environment variable moves this database.

A new conversation starts in Build mode, which asks before it runs a command, unless another mode is saved for ZCode. The modes, the models and their reasoning levels are those ZCode offers.

- **While it works**, a message can join the running turn or wait for the next one. A slash command waits.
- **Fork** from any reply.
- **Edit a message** and send it again, with the files put back or left as they are. ZCode puts back what it wrote and edited itself, not what a command changed. A message that joined a running turn can't be edited: edit the one that turn began with.
- **Goals.** `/goal <objective>` has ZCode go on until the objective is reached. `/goal pause`, `/goal resume` and `/goal clear` control it, and `/goal` alone says what it is. Stopping a turn pauses the goal. No goal can be set in plan mode.
- **`/compact`** compacts the conversation.
- **Sub-agents and commands in the background** show how far they are, and can be stopped one by one.

MCP servers that you assign to ZCode in Codeg are kept in `mcp/zcode.json` in Codeg's data directory and handed over when a conversation opens; ZCode takes **stdio** servers from Codeg only. The servers set up in ZCode itself stay available. When multi-agent delegation is enabled, Codeg adds its `codeg-mcp` companion the same way.

## Conversations from before

Codeg used to reach ZCode through the community's [zcode-acp-server](https://github.com/william0wang/zcode-acp), and kept a transcript of its own for every conversation. These conversations are still there and go on: from ZCode's own database when it has all of the conversation, and otherwise from Codeg's transcript, which goes to ZCode in short form with your next message.

Codeg does not use the bridge any more. You can uninstall it, unless a custom agent of yours runs it: such an agent keeps its registration, its launch configuration and its history, apart from the built-in ZCode.

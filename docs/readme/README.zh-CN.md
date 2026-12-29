<h1 align="center">
  <a href="https://docs.codeg.app"><img src="../../public/icon.svg" alt="Codeg logo" width="64" align="absmiddle" /></a> Codeg
</h1>

<p align="center">
  <a href="https://github.com/spacering-net/codeg"><img src="https://img.shields.io/github/stars/spacering-net/codeg?style=flat&color=e91e63" alt="GitHub stars" /></a>
  <a href="https://github.com/spacering-net/codeg/releases/latest"><img src="https://img.shields.io/github/v/release/spacering-net/codeg?style=flat&color=e91e63" alt="Latest release" /></a>
  <a href="https://github.com/spacering-net/codeg/releases"><img src="https://img.shields.io/github/downloads/spacering-net/codeg/total?style=flat&color=e91e63" alt="Total downloads" /></a>
  <a href="../../LICENSE"><img src="https://img.shields.io/github/license/spacering-net/codeg?style=flat&color=e91e63" alt="License" /></a>
  <a href="https://docs.codeg.app"><img src="https://img.shields.io/badge/docs-docs.codeg.app-3451b2?style=flat" alt="Documentation" /></a>
  <a href="https://docs.codeg.app/zh/getting-started/installation"><img src="https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux%20%7C%20Docker%20%7C%20iOS%20%7C%20Android-03a9f4?style=flat" alt="Platforms: macOS, Windows, Linux, Docker, iOS, Android" /></a>
</p>

<p align="center">
  <sub><a href="../../README.md">English</a> · <strong>简体中文</strong> · <a href="./README.zh-TW.md">繁體中文</a> · <a href="./README.ja.md">日本語</a> · <a href="./README.ko.md">한국어</a> · <a href="./README.es.md">Español</a> · <a href="./README.de.md">Deutsch</a> · <a href="./README.fr.md">Français</a> · <a href="./README.pt.md">Português</a> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>多智能体编码工作台。</strong><br/>
  把所有 AI 编码智能体收进同一个地方 —— 并让它们协同工作。
</p>

<h3 align="center"><a href="https://github.com/spacering-net/codeg/releases/latest"><ins>下载 Codeg</ins></a> · <a href="https://docs.codeg.app/zh"><ins>使用文档</ins></a></h3>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../images/workspace-dark.png" />
    <img src="../images/workspace-light.png" alt="Codeg 工作区：与智能体的对话、实时 diff 与项目文件并排呈现" width="960" />
  </picture>
</p>

<table>
  <tr>
    <td width="50%" valign="top">🧩 <strong>一个界面，容纳所有智能体</strong><br/>内置二十一个智能体，任何兼容 ACP 的智能体都能加入——全部呈现为同一套结构化对话，而不是一个终端。</td>
    <td width="50%" valign="top">🔎 <strong>会话随你流转</strong><br/>导入、搜索、续接每个智能体留在磁盘上的历史，还能把它交给另一个智能体接着做。</td>
  </tr>
  <tr>
    <td width="50%" valign="top">🤝 <strong>智能体协同工作</strong><br/>一个 <code>@</code> 就能跨智能体委派，也可以把待办任务排进队列，在各自的工作树里无人值守地跑。</td>
    <td width="50%" valign="top">🌍 <strong>随时随地</strong><br/>桌面应用、自托管服务器或 Docker，iPhone、iPad 与 Android——还有 Telegram、飞书和微信。</td>
  </tr>
</table>

## ✨ 功能特性

<table>
<tr>
<td width="50%" valign="middle">

### 个人助手

有自己人设与记忆的助手。可单独聊天，也能在任意会话里 `@` 它；它会分派工作，一路跟到 PR。

[文档 →](https://docs.codeg.app/zh/guide/assistants) · [偏好设置 →](https://docs.codeg.app/zh/guide/assistant-preferences)

</td>
<td width="50%" valign="middle">

- **分派工作**并检查结果
- **盯住 PR**，转达评审意见
- **替你回答**智能体的提问
- **早报**让你随时了解进展

</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 一个界面，容纳所有智能体

二十一个内置智能体，兼容任意 ACP 智能体。工具卡片、实时 diff 与交互式回复，尽在同一界面。

[文档 →](https://docs.codeg.app/zh/guide/supported-agents) · [自定义智能体 →](https://docs.codeg.app/zh/guide/custom-agents) · [界面渲染 →](https://docs.codeg.app/zh/guide/skills#cards-tables-and-charts-in-replies)

</td>
<td width="50%">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/features/agents-dark.gif" />
  <img src="../images/features/agents-light.gif" alt="一个界面，容纳所有智能体" width="100%" />
</picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 每个会话，都搜得到

一键导入、搜索和续聊历史会话。用 `@` 跨智能体分享上下文，用标签整理对话。

[文档 →](https://docs.codeg.app/zh/guide/aggregation) · [标签 →](https://docs.codeg.app/zh/guide/workspace#tag-conversations)

</td>
<td width="50%">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/features/sessions-dark.gif" />
  <img src="../images/features/sessions-light.gif" alt="每个会话，都搜得到" width="100%" />
</picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 多智能体协作

用 `@` 委派任务，让多个智能体并行协作，进度实时汇入当前对话。

[文档 →](https://docs.codeg.app/zh/guide/multi-agent)

</td>
<td width="50%">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/features/multi-agent-dark.gif" />
  <img src="../images/features/multi-agent-light.gif" alt="多智能体协作" width="100%" />
</picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 无人值守的待办任务

任务独享工作树，可立即执行或定时启动。智能体完成工作，你来验收改动。

[文档 →](https://docs.codeg.app/zh/guide/tasks) · [自动处理 →](https://docs.codeg.app/zh/guide/repository#let-it-pick-items-up-by-itself)

</td>
<td width="50%">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/features/todos-dark.gif" />
  <img src="../images/features/todos-light.gif" alt="无人值守的待办任务" width="100%" />
</picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 无限画布

在无限画布上摆放对话、文件、终端与便签，让多个智能体的工作一目了然。

[文档 →](https://docs.codeg.app/zh/guide/canvas)

</td>
<td width="50%">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/features/canvas-dark.gif" />
  <img src="../images/features/canvas-light.gif" alt="无限画布" width="100%" />
</picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 桌面、服务器、手机与聊天

支持桌面、服务器、Docker 与移动端，也能通过 Telegram、飞书和微信与智能体对话。

[文档 →](https://docs.codeg.app/zh/getting-started/deployment) · [远端工作区 →](https://docs.codeg.app/zh/guide/workspace#desktop-and-browser) · [移动应用 →](https://docs.codeg.app/zh/getting-started/installation#mobile-apps) · [消息渠道 →](https://docs.codeg.app/zh/guide/chat-channels)

</td>
<td width="50%">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/features/anywhere-dark.gif" />
  <img src="../images/features/anywhere-light.gif" alt="桌面、服务器、手机与聊天" width="100%" />
</picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Office 文档与科学研究

生成 Office 文档并实时预览，直接查看 PDF。内置科研技能，任意智能体都能调用。

[文档 →](https://docs.codeg.app/zh/guide/office) · [科学研究 →](https://docs.codeg.app/zh/guide/research)

</td>
<td width="50%">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/features/office-dark.gif" />
  <img src="../images/features/office-light.gif" alt="Office 文档与科学研究" width="100%" />
</picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 浏览器与电脑操作

从桌面内置浏览器分享页面与报错，用电脑操作（预览版）让智能体操作共享窗口。

[文档 →](https://docs.codeg.app/zh/guide/browser) · [电脑操作 →](https://docs.codeg.app/zh/guide/computer-use)

</td>
<td width="50%">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/features/browser-dark.gif" />
  <img src="../images/features/browser-light.gif" alt="浏览器与电脑操作" width="100%" />
</picture>
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 命令行与 CI

`codeg-cli` 将脚本与 CI 接入正在运行的 Codeg，输出智能体回复或 JSON 事件。

[文档 →](https://docs.codeg.app/zh/guide/command-line)

</td>
<td width="50%" valign="middle">

```bash
codeg-cli -a codex \
  -p "Review the latest commit"

git diff | codeg-cli -a codex \
  -p "Review this diff"
```

</td>
</tr>
<tr>
<td width="50%" valign="middle">

### 扩展

为 Codeg 添加面板、命令、主题和钩子，或给智能体提供新工具。可从扩展中心、npm 或 GitHub 安装。

[文档 →](https://docs.codeg.app/zh/guide/extensions) · [编写扩展 →](https://docs.codeg.app/zh/reference/extensions/) · [让智能体来写 →](https://docs.codeg.app/zh/reference/extensions/#let-an-agent-write-it)

</td>
<td width="50%" valign="middle">

```bash
codeg-cli extension init my-board \
  --template panel --id acme.my-board
cd my-board
npm install && npm run build
codeg-cli extension dev dist
```

</td>
</tr>
</table>

**还有这些：**

- **[完整的工程闭环](https://docs.codeg.app/zh/guide/workspace)** — 代码编辑器、实时 diff、[Git 与工作树](https://docs.codeg.app/zh/guide/git)、三栏合并编辑器、终端与分屏
- **[仓库面板](https://docs.codeg.app/zh/guide/repository)** — GitHub、GitLab、Gitea 与 Forgejo 的议题、拉取请求、检查与合并；任意议题或 PR 都能变成待办任务
- **[自动化](https://docs.codeg.app/zh/guide/automations)** — 把配置好的输入框存成自动化，按 cron 计划或手动触发、无界面运行
- **[接入方式](https://docs.codeg.app/zh/guide/connections)** — 把一个智能体的登录账号和模型供应商密钥排进同一个列表，在会话里随时选用哪一个，某一个用完了怎么办也由你定
- **[更换智能体](https://docs.codeg.app/zh/guide/conversations#switch-agent)** — 把会话交给另一个智能体：从下一条消息起由它接着做，前面聊过什么它都知道
- **[Token 用量](https://docs.codeg.app/zh/guide/token-usage)** — 趋势与缓存命中率、活跃热力图、按文件夹、智能体、模型与会话的分项统计，以及按 API 标价估算的花费
- **[分叉与插话](https://docs.codeg.app/zh/guide/workspace#follow-along-%E2%80%94-the-conversation)** — 在支持的智能体上，从已完成的回复分叉出新会话，或者在回合进行中插进一条消息
- **[技能](https://docs.codeg.app/zh/guide/skills) 与 [MCP](https://docs.codeg.app/zh/guide/mcp)** — 按智能体启用的技能包、本地 MCP 扫描，以及注册表搜索与安装
- **[项目启动器](https://docs.codeg.app/zh/guide/project-boot)** — 可视化创建新项目，并实时预览
- **[通知与提醒](https://docs.codeg.app/zh/reference/settings/general#desktop-notifications)** — 回合结束或智能体需要你时，发出桌面通知和提示音，并让任务栏按钮闪烁、Dock 图标跳动
- **[外观自定义](https://docs.codeg.app/zh/reference/settings/appearance)** — 十二套主题都能逐个色彩 token 重新调色，还有壁纸、圆角、聊天区域宽度、自定义 CSS 与桌面宠物——界面支持十种语言
- **[备份与同步](https://docs.codeg.app/zh/reference/settings/system#backup-restore)** — 可加密的备份，以及通过文件或你自己的 WebDAV 服务器在多台机器之间同步配置
- **[URL Scheme](../../docs/url-scheme.md)** — 用 `codeg://session/<id>` 从其它应用直接打开一个会话（桌面端）
- **还有更多** — 几乎每个版本都有新东西；完整清单见 [发布说明](https://github.com/spacering-net/codeg/releases)

## 🤖 支持的智能体

Codeg 通过 Claude Code、Codex、Pi、OpenCode 和 ZCode 自己的程序运行它们，通过 [Agent Client Protocol](https://agentclientprotocol.com) 与其他智能体对话，所以它们拿到的都是同一套结构化界面。内置二十一个，其中大部分 Codeg 都能替你安装、锁定版本并更新：

<p>
  <a href="https://www.anthropic.com/claude-code"><kbd><img src="../images/agents/claude-code.svg" alt="" width="16" valign="middle" /> Claude Code</kbd></a> &nbsp;
  <a href="https://github.com/openai/codex"><kbd><img src="../images/agents/codex.svg" alt="" width="16" valign="middle" /> Codex</kbd></a> &nbsp;
  <a href="https://github.com/google-gemini/gemini-cli"><kbd><img src="../images/agents/gemini-cli.svg" alt="" width="16" valign="middle" /> Gemini CLI</kbd></a> &nbsp;
  <a href="https://openclaw.ai"><kbd><img src="../images/agents/openclaw.svg" alt="" width="16" valign="middle" /> OpenClaw</kbd></a> &nbsp;
  <a href="https://opencode.ai"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/opencode-dark.svg" /><img src="../images/agents/opencode.svg" alt="" width="16" valign="middle" /></picture> OpenCode</kbd></a> &nbsp;
  <a href="https://cline.bot"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/cline-dark.svg" /><img src="../images/agents/cline.svg" alt="" width="16" valign="middle" /></picture> Cline</kbd></a> &nbsp;
  <a href="https://hermes-agent.nousresearch.com"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/hermes-agent-dark.svg" /><img src="../images/agents/hermes-agent.svg" alt="" width="16" valign="middle" /></picture> Hermes Agent</kbd></a> &nbsp;
  <a href="https://www.codebuddy.ai"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/codebuddy-dark.svg" /><img src="../images/agents/codebuddy.svg" alt="" width="16" valign="middle" /></picture> CodeBuddy</kbd></a> &nbsp;
  <a href="https://www.kimi.com/code"><kbd><img src="../images/agents/kimi-code.svg" alt="" width="16" valign="middle" /> Kimi Code</kbd></a> &nbsp;
  <a href="../agents/minimax-code.md"><kbd><img src="../images/agents/minimax-code.svg" alt="" width="16" valign="middle" /> MiniMax Code</kbd></a> &nbsp;
  <a href="https://pi.dev"><kbd><img src="../images/agents/pi.svg" alt="" width="16" valign="middle" /> Pi</kbd></a> &nbsp;
  <a href="https://x.ai/cli"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/grok-dark.svg" /><img src="../images/agents/grok.svg" alt="" width="16" valign="middle" /></picture> Grok</kbd></a> &nbsp;
  <a href="https://cursor.com/cli"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/cursor-dark.svg" /><img src="../images/agents/cursor.svg" alt="" width="16" valign="middle" /></picture> Cursor</kbd></a> &nbsp;
  <a href="https://deepseek-harness.github.io/deepseek-harness/"><kbd><img src="../images/agents/deepseek-harness.svg" alt="" width="16" valign="middle" /> DeepSeek Harness</kbd></a> &nbsp;
  <a href="https://qoder.com"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/qoder-dark.svg" /><img src="../images/agents/qoder.svg" alt="" width="16" valign="middle" /></picture> Qoder</kbd></a> &nbsp;
  <a href="https://antigravity.google"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/google-antigravity-dark.svg" /><img src="../images/agents/google-antigravity.svg" alt="" width="16" valign="middle" /></picture> Google Antigravity</kbd></a> &nbsp;
  <a href="https://kiro.dev/cli/"><kbd><img src="../images/agents/kiro.svg" alt="" width="16" valign="middle" /> Kiro CLI</kbd></a> &nbsp;
  <a href="../agents/zcode.md"><kbd><img src="../images/agents/zcode.svg" alt="" width="16" valign="middle" /> ZCode</kbd></a> &nbsp;
  <a href="https://docs.trae.cn/cli_about-trae-code-cli-2"><kbd><img src="../images/agents/trae.svg" alt="" width="16" valign="middle" /> TRAE CLI</kbd></a> &nbsp;
  <a href="https://commandcode.ai"><kbd><img src="../images/agents/command-code.svg" alt="" width="16" valign="middle" /> Command Code</kbd></a> &nbsp;
  <a href="https://github.com/github/copilot-cli"><kbd><picture><source media="(prefers-color-scheme: dark)" srcset="../images/agents/github-copilot-dark.svg" /><img src="../images/agents/github-copilot.svg" alt="" width="16" valign="middle" /></picture> GitHub Copilot</kbd></a> &nbsp;
  <a href="https://docs.codeg.app/zh/guide/custom-agents"><kbd>+ 任意 ACP 智能体</kbd></a>
</p>

名单之外的呢？从公开的 ACP 注册表里挑一个，或者粘贴它的 distribution JSON——Codeg 会安装它、预检它能否启动，然后像对待内置智能体一样对待它。各自的运行环境要求以及会话在磁盘上的存放位置，见 [支持的智能体](https://docs.codeg.app/zh/guide/supported-agents)。

## 📦 安装

**桌面端** — macOS、Windows 与 Linux 的安装包都在 [Releases](https://github.com/spacering-net/codeg/releases/latest)，安装步骤见 [安装](https://docs.codeg.app/zh/getting-started/installation)。

**服务器** — 无界面运行 Codeg，用任意浏览器访问。Linux 或 macOS：

```bash
curl -fsSL https://raw.githubusercontent.com/spacering-net/codeg/main/install.sh | bash
CODEG_STATIC_DIR=/usr/local/share/codeg/web codeg-server
```

Windows（PowerShell）：

```powershell
irm https://raw.githubusercontent.com/spacering-net/codeg/main/install.ps1 | iex
$env:CODEG_STATIC_DIR="$env:LOCALAPPDATA\codeg-server\web"; codeg-server
```

**Docker** — 同一个服务器，装进一个容器：

```bash
docker run -d -p 3080:3080 -v codeg-data:/data -v codeg-home:/root ghcr.io/spacering-net/codeg:latest
```

无论哪种方式，都在浏览器里打开 `http://<host>:3080`，输入服务器启动时打印的访问令牌（容器用 `docker logs` 查看）；也可以用 `CODEG_TOKEN` 自己指定。

**移动端** — 安装 [iOS 应用](https://apps.apple.com/app/codeg-client/id6785199071) 或 [Android APK](https://github.com/spacering-net/codeg/releases?q=mobile-v2&expanded=true)，再把它指向桌面应用的 **Web 服务**或你自己的 `codeg-server`：填地址、填令牌，完成。配对步骤见 [移动应用](https://docs.codeg.app/zh/getting-started/installation#mobile-apps)。

Compose、预编译二进制、源码构建与就地升级见 [部署](https://docs.codeg.app/zh/getting-started/deployment)；环境变量见 [配置](https://docs.codeg.app/zh/getting-started/configuration)。

## 👥 社区与支持

- **微信** — 扫描下方二维码加入我们的微信群，参与讨论、反馈与更新：

  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../images/weixin-dark.jpg" />
    <img src="../images/weixin-light.jpg" alt="WeChat" width="200" />
  </picture>

- **问题反馈** — 遇到 bug，或者缺了什么功能？[提交 issue](https://github.com/spacering-net/codeg/issues)。
- **隐私** — 默认本地优先：解析、存储与项目操作都在你的机器上完成，Web 模式与服务器模式均使用令牌认证。详见 [隐私与安全](https://docs.codeg.app/zh/reference/privacy)。
- **LinuxDO** — 感谢 [LinuxDO](https://linux.do) 社区的支持。
- **支持我们** — [给仓库点个 Star](https://github.com/spacering-net/codeg)，关注后续进展。

## 🤝 参与贡献

欢迎提交 issue 与 pull request。想自己构建 Codeg，可以从 [开发](https://docs.codeg.app/zh/reference/development) 与 [架构](https://docs.codeg.app/zh/reference/architecture) 开始。

<a href="https://github.com/spacering-net/codeg/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=spacering-net/codeg" alt="Codeg 贡献者" />
</a>

## ⭐ Star 历史

<a href="https://www.star-history.com/?repos=spacering-net%2Fcodeg&type=date&releases=&legend=bottom-right">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=spacering-net/codeg&type=date&theme=dark&legend=bottom-right" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=spacering-net/codeg&type=date&legend=bottom-right" />
   <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=spacering-net/codeg&type=date&legend=bottom-right" />
 </picture>
</a>

## 🙏 鸣谢

- [Agent Client Protocol](https://agentclientprotocol.com)：Codeg 用来连接大多数智能体的开放标准
- [Superpowers](https://github.com/obra/superpowers)：为 Codeg 的专家技能模块提供支持
- [OfficeCLI](https://github.com/iOfficeAI/OfficeCLI)：为 Codeg 的 Office 文档工作流提供支持
- [scientific-agent-skills](https://github.com/K-Dense-AI/scientific-agent-skills)：为 Codeg 的科学研究技能提供支持（MIT 许可的子集）
- [json-render](https://github.com/vercel-labs/json-render)：为 Codeg 的界面渲染（卡片、表格与图表）提供支持
- [cua-driver](https://github.com/trycua/cua)：为 Codeg 的电脑操作提供支持

## 📜 许可证

Apache-2.0，详见 [LICENSE](../../LICENSE)。

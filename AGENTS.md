# AGENTS.md

This file provides guidance to coding agents when working with code in this repository.

## 项目概述

Codeg（Code Generation）是一个多智能体编码工作台，它将多个智能体（Claude Code、Codex CLI、OpenCode、Gemini CLI、OpenClaw、Cline 等）统一到一个工作区中，支持会话聚合和多智能体协作，支持桌面安装，服务器/Docker 部署。

## 技术栈

- **桌面运行时**: Tauri 2（Rust 后端 + webview 前端）
- **服务器运行时**: 独立 Rust 二进制（Axum HTTP + WebSocket）
- **前端**: Next.js 16（静态导出模式）+ React 19 + TypeScript（strict）
- **样式**: Tailwind CSS v4 + shadcn/ui（radix-maia 风格）
- **国际化**: next-intl
- **数据库**: SeaORM + SQLite
- **包管理器**: pnpm

## 代码检查与测试（任务完成后进行必要的检查）

### 前端

```bash
pnpm lint .                    # lint
pnpm test                      # vitest 全跑（CI 用同一条命令）
pnpm test:watch                # 开发时增量重跑
pnpm test:coverage             # 覆盖率报告（输出到 coverage/index.html）
pnpm build                     # 静态导出构建
```

### 后端 Rust（在 `src-tauri/` 目录下执行）

`src-tauri/` 是 Cargo workspace，`default-members = ["."]`：不带 `-p`/`--workspace` 的命令只作用于根包 `codeg`。根包与中间层五个包（`codeg-core`、`codeg-acp`、`codeg-work`、`codeg-harness`、`codeg-personal-agent`）在 CI 里一起测，下面用 `$APP` 代表这组 `-p`：

```bash
APP="-p codeg -p codeg-core -p codeg-acp -p codeg-work -p codeg-harness -p codeg-personal-agent"

# 桌面模式（默认 feature）
cargo check
cargo test $APP --features codeg/test-utils
cargo clippy $APP --all-targets --features codeg/test-utils -- -D warnings

# 服务器模式
cargo check --no-default-features --features server-bin --bin codeg-server
cargo test $APP --no-default-features --features codeg/server-bin --lib --bins
cargo clippy $APP --no-default-features --features codeg/server-bin --lib --bins -- -D warnings

# 单个中间层包（改了哪个包就只测它和它上面的包，下面的包不重编）
cargo test -p codeg-acp --features codeg-acp/test-utils

# 其余拆出的库与程序包（crates/codeg-{base,protocol,db-schema,history,macros,extension}、apps/*，CI 的 crates 格）
cargo test --workspace --exclude codeg --exclude codeg-core --exclude codeg-acp --exclude codeg-work --exclude codeg-harness --exclude codeg-personal-agent --exclude codeg-mobile --exclude tauri-plugin-codeg-native --exclude tauri-plugin-codeg-secrets --features codeg-history/test-utils,codeg-extension/test-utils
cargo clippy --workspace --exclude codeg --exclude codeg-core --exclude codeg-acp --exclude codeg-work --exclude codeg-harness --exclude codeg-personal-agent --exclude codeg-mobile --exclude tauri-plugin-codeg-native --exclude tauri-plugin-codeg-secrets --all-targets --features codeg-history/test-utils,codeg-extension/test-utils -- -D warnings
cargo check -p codeg-mcp                       # 单个包：codeg-mcp / codeg-cli / codeg-computer-helper / codeg-history / codeg-extension …
cargo clippy -p codeg-mcp --all-targets -- -D warnings
bash scripts/check-crate-boundaries.sh         # 依赖方向（见下文）与服务器构建不含 tauri
python3 scripts/check_tracing_targets.py       # crates/、apps/ 里的 tracing 宏必须写明原 target（codeg_lib::…）

# 解析器快照评审（输出变化时）
cargo insta review
INSTA_UPDATE=auto cargo test -p codeg-history --features test-utils    # 解析器快照（crates/codeg-history/tests）
INSTA_UPDATE=auto cargo test --features test-utils                     # 根包里的快照
```

## 架构

### 双模式运行与 workspace

`src-tauri/` 是 Cargo workspace，依赖自下而上：

- **底层库**（`crates/`）：`codeg-base`（paths、process、logging）、`codeg-protocol`（跨进程消息类型）、`codeg-db-schema`（entities、migration）、`codeg-history`（parsers、消息与会话模型）、`codeg-macros`、`codeg-extension`（扩展的契约：清单与校验、宿主 API 方法表、进程协议、钩子与运行时的 trait、撤销闸门；`test-utils` 下的替身 `codeg_extension::testing`）。不依赖其它层和 tauri/wry/axum；sea-orm 仅限 `codeg-db-schema`、`codeg-history`。
- **中间层**（`crates/`）：`codeg-core` → `codeg-acp` → `codeg-work` / `codeg-harness`（互不依赖）→ `codeg-personal-agent`。
- **根包 `codeg`**（lib 名 `codeg_lib`）：桌面二进制 `codeg`（默认 feature）；服务器二进制 `codeg-server`（`--no-default-features --features server-bin`，不含 tauri）。
- **`apps/`**：`codeg-mcp`（注入 agent 的 MCP 服务，提供智能体协作、向用户提问等工具）、`codeg-cli`、`codeg-computer-helper`。不依赖根包，由 `pnpm tauri:prepare-sidecars` 构建为 sidecar。`codeg-speech`（本机语音识别引擎，只依赖 `codeg-protocol`）默认构建是测试用的假引擎；真引擎用 `pnpm tauri:prepare-sidecars --speech` 编译（需要 cmake），发布由 `.github/workflows/speech.yml` 产出。
- **移动端 App**：`apps/codeg-mobile`（Tauri 2，iOS / Android，单独版本号）只是一层壳，界面是各台电脑自己的 `/mobile` 页，经本机回环代理打开；代理、电脑列表、直连与中继配对在 `crates/codeg-mobile-core`，中继协议的设备端（隧道）在 `crates/codeg-relay-client`（都不依赖 tauri，进 CI 的 crates 格）。启动器页从 `relay-shell/src/native/` 构建到 `apps/codeg-mobile/launcher/`（入库，`pnpm relay:shell` 生成）。在 iOS / Android 上跑：`pnpm mobile:ios:dev`、`pnpm mobile:android:dev`。

约定：

- 模块路径与所在包无关：`crates/codeg-acp/src/acp/manager.rs` 是 `crate::acp::manager`，根包以 `codeg_lib::acp::manager` 重导出。同一模块跨多个包时，上层同名模块重导出下层部分。
- 下层用到上层功能时走钩子：下层定义，上层启动时注入（`acp::pa_bridge`、`work_task::pa_hooks`、`db::init_database_with`），未注入即视为没有上层。
- 中间层包的 feature 为 `tauri-runtime`、`test-utils`，由根包转发；跨包共用的测试辅助放在 `#[cfg(any(test, feature = "test-utils"))]` 下。
- `crates/`、`apps/` 中的 tracing 宏和 `#[instrument]` 必须写 `target: "codeg_lib::<模块路径>"`。
- 被根包直接 await 的中间层 async 函数加 `#[codeg_macros::boxed_async]`（紧贴 `fn`，泛型函数不适用）。
- 版本号在 `src-tauri/Cargo.toml` 的 `[workspace.package].version`、`tauri.conf.json`、`package.json` 三处保持一致；改后在 `src-tauri/` 下跑 `cargo update --workspace --offline` 同步 `Cargo.lock`。

### 共享核心

- **`app_state.rs`** — `AppState` 共享状态结构，两种模式通过 `EventEmitter` 枚举区分事件发射方式
- **`web/event_bridge.rs`** — `EventEmitter::Tauri(AppHandle)` 或 `EventEmitter::WebOnly(Arc<WebEventBroadcaster>)`
- **`web/router.rs`** — Axum 路由，接受 `Arc<AppState>`
- **`web/handlers/`** — HTTP API 端点，全部使用 `Extension<Arc<AppState>>`

### Rust 后端（`src-tauri/src/`，以及 `crates/`、`apps/`；下面按模块路径列，实际文件可能在中间层某个包里）

后端负责读取和解析本地文件系统上的代理会话文件：

- **`app_state.rs`** — 共享状态（db、连接管理器、终端管理器、事件广播器）
- **`models/`** — 共享数据结构（消息与会话模型在 `crates/codeg-history`）
- **`parsers/`** — 每个智能体一个解析器（在 `crates/codeg-history/src/parsers/`，根包重导出）
- **`commands/`** — 业务逻辑，`_core` 函数供两种模式共用，`#[tauri::command]` 函数仅桌面模式
- **`web/`** — Axum HTTP API + WebSocket + 静态文件服务 + 认证中间件
- **`driver/`、`drivers/`** — 智能体连接的公共运行时，以及 Claude Code、Codex、Pi、OpenCode、ZCode 的原生驱动（见下文「智能体连接」）
- **`acp/`** — 走 Agent Client Protocol 的其他智能体（含自定义智能体），以及所有智能体共用的连接管理（`acp/manager.rs`）、智能体之间的协作（`acp/collab/`，见下文）、会话状态
- **`db/`** — SeaORM + SQLite（entities 与 migration 在 `crates/codeg-db-schema`）
- **会话搜索**（⌘K、⌘F、手机搜索页、助手的历史搜索）— 正文存在 `conversation_search_doc`，所有写入只在 `codeg-core` 的 `conversation_search_service.rs`；读会话和定位在 `codeg-acp/src/conversation_search/`。CLI 会清理自己的会话文件，**这份正文可能是唯一副本**：不能先清空再重建，拿不准就留着。取正文的规则变了就升 `READER_VERSION`；把底层会话交给另一行会话时要调 `move_text`；取法与界面折叠后看得见的一致，两边共用 `codeg-protocol/tests/fixtures/conversation-search` 的样例

### 智能体连接（`crates/codeg-acp/src/`）

**两条路，一种结果。** Claude Code、Codex、Pi、OpenCode、ZCode 由 `drivers/{claude,codex,pi,opencode,zcode}` 直接驱动各自的程序；其余智能体走 `acp/connection`，各自的怪癖写在 `acp/dialect/<智能体>.rs`，公共代码里不按 `AgentType` 分支。两条路都产出 `codeg-protocol` 的 `agent/` 契约（事件、条目、请求、选项、失败）：

- **对话只有一种形状：条目**（`codeg_protocol::agent::Item`）。原生驱动直接发条目，ACP 帧经 `acp/items` 转成条目，历史由 `codeg-history` 的 `history_events` 转成 id 相同的条目。实时与历史必须一致：改一边就要改另一边，id 规则在 `codeg-history/src/item_ids/`。
- **契约的 TypeScript 镜像**在 `src/lib/agent-contract/`，两边改动要同步（`codeg-protocol/tests/fixtures` 供两边测试共用）。
- **`driver/` 的分工**：`shell`（一个连接的生命周期、命令队列、发布事件流、信任卡片）、`turn`（唯一决定并发布回合起止的地方）、`broker`（唯一持有未回答请求的地方，先答者生效）、`registry`（哪些智能体由原生驱动承载）。驱动只报告协议事实，不自己判定回合结束，也不留存请求。每次调用和事件都带连接代次 `Fence`，过期的丢弃。
- **CLI 协议里没有的斜杠命令由驱动应答**（`drivers/{codex,pi,opencode}/commands.rs`，Claude Code 的 `drivers/claude/{mcp,plugin,status}_command.rs`）：回复是本回合的一条消息，派发结果为 `Handled`；其余 `/词` 原样交给 CLI。
- **消息送没送到有记录**：客户端发出的每条消息和引导都带自己的 id，都经 `acp/send_requests.rs`；交给智能体之前先在 `sent_prompt` 记一行，回执和回合的结果来确认它，或在确实没送到时撤掉。同一个 id 再问，得到的是它的下落，不会再发一次。
- **测试进程不注册原生驱动**：默认全部走 ACP 路径，要测驱动时显式传入（`driver::fake`，录制的协议帧在 `codeg-acp/tests/recordings`）。

**智能体之间的协作（`acp/collab/`，模块分工和必须成立的几条见 `mod.rs` 顶部）。** 智能体用 codeg-mcp 的 `start_agent`、`tell_agent`、`list_agents`、`stop_agent` 派出别的智能体、和别的会话说话。派出的是一条普通会话，做完不销毁。只有三条规则，别再加第四种：

1. **会话编号是地址，标题只用来认**，可以重复；没有名字，别的写法都不收。
2. **报告只交给派它的会话**：它最后一次工具调用之后的文字，做完自动送回，没有轮询、没有抄送。「做完」指它停下了，而且它叫起来的（它派出的，和它用消息叫起来的同级）也都停下了。
3. **其它都是一次性的消息**，要回就再发一条。能发给任何打开着的会话，不管是谁在跑、也不看权限，做不做由收到的会话自己判断；只有助手自己聊天的那条会话除外，它的消息由助手的引擎送。

给智能体看的话（工具说明、返回、`render.rs`）是拿真实的 Claude Code 和 Codex 试出来的，改措辞前先想清楚。**工具定义里只写对任何智能体、任何宿主都成立的事**：助手、账号、计费、@ 链接、看板这些不写进去——跟一次调用的结果有关的写在返回和报错里，跟用户那条消息有关的写在 @ 附带的说明里（`agent_mentions.rs`），偏好和花费归设置。`src/lib/agent-tools.ts` 靠其中几个开头词判断状态。Claude Code 自带的 `ListAgents` 按整台电脑列会话（别的 Codeg 的也在内），给了 `list_agents` 的会话里用 deny 规则拿掉它（`drivers/claude/launch.rs`）。旧的五个委派工具只在历史解析和旧卡片里还认得：

- **以数据库为准，四张表**：`collab_session`（会话在哪棵树）、`collab_run`（一轮：从交代到报告）、`collab_message`（智能体之间的每条消息）、`pending_question`（没答的提问，工具调用返回后还在）。只由 `codeg-core` 的 `collab_service.rs`、`pending_question_service.rs` 写；先写库，再动连接。
- **一棵树一个进程负责**：桌面和服务器可能共用一个数据库，谁负责由 `codeg-core/src/runtimes.rs` 的文件锁判断；别的进程只写库，负责的那个每 2 秒看一次。
- **投递**：每次送出有编号（`cd-…`），先领取再送，编号写在正文后的操作帧里，历史靠它认出这不是用户说的话。说不准送没送到时，派活和消息不重发，报告、通知和用户的回答再送一次。
- **还有没有事没完**：`AcpEvent::AgentsAtWork` 是状态不是增量，已接进连接的 `background_work()` 和释放判断；看板、自动化、`codeg-cli run` 这类要结算的地方问 `Collab::holds_open`。
- **断开不等于停工**：`ConnectionManager::disconnect` 连下级一起停，`let_go` 只放开连接，`cancel` 只停这个回合，`stop_work` 停整项工作。

**智能体的固定资料**（协议、最低与推荐版本、主目录变量、账号方式、登录方式、能力、设置分区）在 `codeg-core/src/agents/catalog/data/*.json`，读这里，不要新写按 `AgentType` 的 `match`。

**接入方式（代码里叫 source）。** 一个智能体用谁的额度运行，是它有序列表里的一项，即 `agent_instance` 的一行：id 为 `<kind>`（`own`：它在终端里自己的设置）或 `<kind>@<slug>`（`login` 登录或厂商密钥、`provider` 模型供应商、`built_in` CLI 自带的服务）；`account_mode` 决定会话存在哪个文件夹。移除只写 `removed_at`，旧会话还要认得它。会话的 `agent_instance` 为空表示按规则选。凡是要知道「用哪个登录、哪个主目录」的地方都传 `AgentInstanceId`，不要只传 `AgentType`；启动、登录、额度、设置页都经 `codeg-core/src/agents/resolver.rs` 解析成 `ResolvedLaunch`，不要自己拼环境变量。地址和密钥只在接入方式或模型供应商上，不写进 `agent_setting`。有没有登录由 `sources/own.rs` 从智能体自己的文件里看（没有专用探针的智能体用 `FilesAuthProbe`），只有「确认没有」才拦启动，读不出算不知道；登录能不能放进智能体的默认文件夹也由它判断（`room_for_login`），默认文件夹存成 `same_folder`，不写路径。共享历史由 `history_group.rs`、`shadow_home.rs` 处理；v0.60.0 及以前的设置由 `source_conversion.rs` 一次性转换。

围绕它们的模块：

- **`runtime_store/`** — 查找、安装、升级、回滚 Claude Code、Codex、Pi、OpenCode 的 CLI（ZCode 用的是用户自己装的应用）；**`readiness/`** — 每个接入方式能否启动、差哪一步，前端只读它的快照；它还定时升级 Codeg 自己安装的副本（`spawn_upgrade_loop`，只升级正在使用的，运行中的会话保持原版本）
- **`agent_auth/`** — 登录：每次登录由后端负责到底（关掉页面不会中断，15 分钟没完成自动结束，添加到一半的登录取消或超时后什么都不留）。没有自带应用内登录的智能体在终端里跑自己的登录命令，登录好了没有由 `LoginCheck` 看登录文件（或钥匙串）判断，判断不了才问用户；**`trust/`** — 工作区信任，只读写智能体自己的文件，Codeg 不另存名单
- **`sources/`** — 接入方式：选用（`picker.rs`，唯一一处）、换（`switch.rs`，唯一一处；会话怎么接着进行由 **`moves/`** 定，见下）、用不了时怎么办（`stops/`：每个停下的会话是 `conversation_stop` 的一行，重启后还在；同一个逻辑回合里换另一个、等恢复、或者问人）。会话的 `instance_pinned`（「留在此接入方式」）只挡自动切换
- **`moves/`** — 换过去后会话怎么接着进行，所有智能体、账号、平台同一条规则（`plan.rs`）：现在的会话在那边打得开就接着用，不管是谁写的；否则回到离开过的、能接的那个会话，补上之后发生的；否则开新会话，带最多 2 万 token 的文字。对方读不了（发消息时才知道）就在那边重新开始，同一会话里不再重试，之后来回切换时两边各用自己的会话（`record.rs` 的 `Past`）。Codex 把会话绑在供应商 id 上，打不打得开由 `resolver::codex_opens_thread` 定。只有用户选了「保留完整对话」才把会话文件复制到对方的文件夹（`moves/copy.rs`；哪些智能体能复制看目录里的 `session_copy`），之后沿原路来回自动跟上；目标那份只有是源文件的开头才会被替换
- **会话换智能体** — 选了只是记下（`conversation_source` 的 `next_*`），用户的下一条消息才把会话带过去（`sources/another_agent.rs` → `sources/switch.rs` → `moves/`）；从不自动换智能体。换过的会话是一串分段（`codeg-history/src/segments.rs`），每段由一个智能体写；`conversation.agent_type` 只是现在这一个，读历史按分段来
- **`native_cutover.rs`** — 适配器时代保存的程序路径与选项的一次性转换；再改选项 id 时要考虑它、旧备份和配置同步的导入

上游协议变化由 `scripts/agent-schema-diff/`（CI 定时）比对，说明见其中的 README。真 CLI 的端到端检查在 `scripts/agent-e2e/`（改动驱动时在 CI 跑，每天再用最新版 CLI 跑一次）；改了驱动、换接入方式或安装，就在那里补对应场景。

### 前端（`src/`）

#### 核心库（`lib/`）

- **`transport/`** — Transport 抽象层（自动检测 Tauri/Web 环境切换 `invoke()`/`fetch()`）
- **`adapters/`** — AI 响应到组件渲染的适配器
- **`agent-contract/`** — 智能体契约（`codeg_protocol::agent`）的 TypeScript 镜像
- **`types.ts`** — Rust 模型的 TypeScript 镜像
- **`api.ts`** — 主 API 客户端
- **`tauri.ts`** — Tauri API 封装

#### 国际化（`i18n/`）

- 支持 10 种语言：英语、简体中文、繁体中文、日语、韩语、西班牙语、德语、法语、葡萄牙语、阿拉伯语
- 使用 next-intl 框架，消息文件存放在 `i18n/messages/`

#### 设置页的两套 UI（桌面 `/settings` 窗口与手机 `/mobile` 的「设置」tab）

- **唯一清单**：设置分区只在 `components/settings/settings-catalog.ts` 列一次，桌面导航、手机分组、`?s=` 合法值、`openSettingsWindow` 改道都由它派生，不另写清单。
- **同一组件，不分叉**：手机上的分区就是桌面那个组件（`components/mobile/settings/mobile-settings-sections.tsx` 按分区挂上），不另写 `Mobile*Settings` 版本。
- **布局差异放共用件或适配层**：「上下排」「铺满」之类放进 `SettingRow`、`SettingsSection` 等共用组件，或 `components/mobile/settings/` 的适配层；分区组件内部不写。
- **分区里的 `useMobileUi()` 只做两件事**：隐藏只对桌面窗口有意义的项，选用适配层给的布局件；不堆手机专用 JSX。
- **列表 + 详情类分区走同一接缝**：一个状态持有者加可替换的 `renderLayout(parts)`，手机的列表、详情、编辑顺序都在适配层实现，大组件里没有手机分支；逐层点进用地址里的 `sub`，同一个页面实例不重挂。
- **新增分区**：在目录里加一项并写明 `phone`（分组和组内顺序，或 `false`），类型检查和 `settings-catalog.test.ts` 会挡住漏项。
- **测试**：每个分区至少一条在 `MobileUiProvider` 下能渲染、隐藏项确实不在的冒烟测试，与桌面默认渲染测试并存。

### 数据流

桌面模式：前端 `invoke()` → Tauri 命令 → 业务逻辑 → 返回数据
服务器模式：前端 `fetch()` → Axum HTTP API → 同一业务逻辑 → 返回 JSON
实时通信：后端事件 → EventEmitter（Tauri 事件 / WebSocket 广播）→ 前端

### 条件编译约定

- `#[cfg(feature = "tauri-runtime")]` — 仅桌面模式编译（Tauri 窗口、通知、`tauri::State` 参数等）
- `#[cfg_attr(feature = "tauri-runtime", tauri::command)]` — 函数始终可用，仅在桌面模式标记为 Tauri 命令；新命令注册到 `src-tauri/src/invoke_handler.rs` 里列着同模块其它命令的那一组（每组一个 `generate_handler!`，按命令名分派；拆组是为了 release 构建不必优化一个几百个分支的大函数）
- `_core` 后缀函数 — 接受普通引用参数（`&AppDatabase`、`&EventEmitter`），供 Web handlers 和 Tauri 命令共用

## 关键约束

- **仅支持静态导出**：`next.config.ts` 设置 `output: "export"`，不支持动态路由（`[param]`），必须使用查询参数替代
- **路径别名**：`@/*` 映射到 `./src/*`，导入写法为 `@/lib/utils`、`@/components/ui/button`
- **服务器部署**：通过环境变量配置（`CODEG_PORT`、`CODEG_HOST`、`CODEG_TOKEN`、`CODEG_DATA_DIR`、`CODEG_STATIC_DIR`）
- **Docker 支持**：多阶段构建（Node.js + Rust），支持 `docker-compose` 一键部署

## 代码风格

- Prettier：无分号、尾逗号（es5）、2 空格缩进、80 字符宽度
- ESLint：next/core-web-vitals + typescript + prettier
- TypeScript：strict 模式，启用 `noUnusedLocals` 和 `noUnusedParameters`
- Rust：2021 edition，使用 `thiserror` 定义错误类型

<!-- BEGIN:nextjs-agent-rules -->

## This is NOT the Next.js you know

This version has breaking changes — APIs, conventions, and file structure may all differ from your training data. Read the relevant guide in `node_modules/next/dist/docs/` (resolved from this file's directory; in monorepos the `next` package may not be visible from the repo root) before writing any code. Heed deprecation notices.

This block is written and re-added by `next dev` — verify at `node_modules/next/dist/server/lib/generate-agent-files.js`. Removing it from a diff only re-creates the uncommitted change; committing it with your work keeps the tree clean.

<!-- END:nextjs-agent-rules -->

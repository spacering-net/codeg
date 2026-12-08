# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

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
cargo test --workspace --exclude codeg --exclude codeg-core --exclude codeg-acp --exclude codeg-work --exclude codeg-harness --exclude codeg-personal-agent --features codeg-history/test-utils,codeg-extension/test-utils
cargo clippy --workspace --exclude codeg --exclude codeg-core --exclude codeg-acp --exclude codeg-work --exclude codeg-harness --exclude codeg-personal-agent --all-targets --features codeg-history/test-utils,codeg-extension/test-utils -- -D warnings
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

`src-tauri/` 是一个 Cargo workspace。根包 `codeg`（lib 名 `codeg_lib`）通过 feature flags 产出两种二进制：

- **`codeg`**（`tauri-runtime`，默认）：完整桌面应用，包含 Tauri 窗口管理、系统通知、自动更新等
- **`codeg-server`**（`--no-default-features --features server-bin`）：独立服务器模式，仅编译 Axum HTTP API + WebSocket。`server-bin` 默认不开：Tauri CLI 会把根包里所有 feature 已开的二进制目标打进桌面安装包，不开就不进包。

`apps/` 下是三个独立的程序包，各出一个同名二进制。它们不依赖根包，Tauri CLI 不编译它们；由 `pnpm tauri:prepare-sidecars`（`cargo build --release -p codeg-mcp -p codeg-computer-helper -p codeg-cli`）构建成 sidecar，服务器归档与 Docker 镜像也用 `-p` 单独构建：

- **`codeg-mcp`**：per-launch stdio MCP 伴生进程，被注入到代理 CLI 的 MCP 配置中，向 LLM 暴露**异步**子智能体委托工具。
- **`codeg-cli`**：命令行客户端（`codeg-cli run …`）。
- **`codeg-computer-helper`**：computer use 执行端（执行部分在它的默认 feature `exec` 下；根包以 `default-features = false` 依赖它与宿主共用的模块）。

`crates/` 下是从根包拆出的库，分两层：

- 底层：`codeg-base`（paths、process、logging 等）、`codeg-protocol`（跨进程的消息与值类型）、`codeg-db-schema`（db entities、migration）、`codeg-history`（parsers、消息与会话模型）、`codeg-extension`（扩展的契约：清单与校验、宿主 API 方法表、进程协议、钩子与运行时的 trait、撤销闸门，`test-utils` 下的替身 `codeg_extension::testing`）。不得依赖 `codeg`、中间层、tauri、wry、axum、sea-orm（`codeg-db-schema`、`codeg-history` 除外）。
- 中间层，自下而上：`codeg-core`（models、db 服务、事件接口 `web::event_bridge`、ACP 数据类型、agent 目录、会话公共函数 `commands::conversation_ops` 等）→ `codeg-acp`（ACP 连接、终端、computer use、MCP 配置）→ `codeg-work`（看板、forge、提交信息）与 `codeg-harness`（Harness、技能、SRN），两者互不依赖 → `codeg-personal-agent` → 根包 `codeg`。哪个模块在哪个包，看 `crates/*/src/` 的目录。

模块在各包里保持原路径（`src/acp/manager.rs` 搬到 `crates/codeg-acp/src/acp/manager.rs`，仍是 `crate::acp::manager`）。一个模块分在几个包里时，上层包里的同名模块是“门面”：放本包的部分，并重导出下层包的部分；根包在原路径重导出全部（`codeg_lib::…` 路径不变）。下层需要上层的东西时，用下层定义、上层在启动时注入的钩子（`acp::pa_bridge`、`acp::chat_bridge`、`work_task::pa_hooks`、`db::init_database_with` 等），钩子没装时的行为等于“上层不在”。中间层包都有 `tauri-runtime`（tauri 只是它的可选依赖）和 `test-utils` 两个 feature，由根包转发；某个包的测试辅助要给别的包的测试用时，放在 `#[cfg(any(test, feature = "test-utils"))]` 下。依赖方向和“服务器构建不含 tauri”由 `scripts/check-crate-boundaries.sh` 检查。所有拆出的包里，tracing 宏、`#[instrument]` 都显式写原来的 target（`target: "codeg_lib::…"`），保住用户按 target 保存的日志过滤。

**跨包的 async 入口**：release 构建里 async 函数体在每个 await 它的包里都要重编一遍（连带它 await 的整条链），根包因此曾重编中间层近一半的 async 代码。中间层里被根包（命令胶水、web handler、启动流程）直接 await 的 async 函数加 `#[codeg_macros::boxed_async]`（`crates/codeg-macros`）：签名不变，函数体装箱后只在本包编译，代价是每次调用一次分配。写在 `fn` 那一行正上方（`tauri::command`、`#[instrument]` 等在它上面）；泛型函数不适用。新加这类入口时照做。

**版本**：发版改 `src-tauri/Cargo.toml` 的 `[workspace.package]` 里的 `version`（所有成员继承），同时改 `tauri.conf.json`、`package.json`，再在 `src-tauri/` 下跑 `cargo update --workspace --offline`（不编译），把 `Cargo.lock` 里所有成员的版本行一起更新。别对 `Cargo.lock` 按版本号全局替换：有第三方包（`windows` 等）恰好同号。锁文件没跟上时 Test 的 crates 格（`--locked`）会失败，发版构建本身不受影响。`release.yml` 可手动触发（`workflow_dispatch`）做发版演练：按 `tauri.conf.json` 的版本构建全部产物并作为 workflow artifact 上传，不建 release、不推镜像。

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
- **`acp/`** — Agent Client Protocol 连接管理
- **`db/`** — SeaORM + SQLite（entities 与 migration 在 `crates/codeg-db-schema`）

### 前端（`src/`）

#### 核心库（`lib/`）

- **`transport/`** — Transport 抽象层（自动检测 Tauri/Web 环境切换 `invoke()`/`fetch()`）
- **`adapters/`** — AI 响应到组件渲染的适配器
- **`types.ts`** — Rust 模型的 TypeScript 镜像
- **`api.ts`** — 主 API 客户端
- **`tauri.ts`** — Tauri API 封装

#### 国际化（`i18n/`）

- 支持 10 种语言：英语、简体中文、繁体中文、日语、韩语、西班牙语、德语、法语、葡萄牙语、阿拉伯语
- 使用 next-intl 框架，消息文件存放在 `i18n/messages/`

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

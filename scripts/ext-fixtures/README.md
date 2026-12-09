# scripts/ext-fixtures · 「扩展」端到端测试环境

E2E-1、E2E-2 用（方案 §11.5 FX、§11.9、§11.10）。全部在本机：假 GitHub、假 npm registry、本机索引和压缩包、本机 SRN，再用 §11.4.1 的地址覆盖变量起一个 **debug 构建**的 codeg-server 连上它们。不连外网。

| 文件 | 做什么 |
|---|---|
| `start.sh` | 起齐下面四个服务，再 `env -i` 起 codeg-server；写 `run/env.sh` |
| `stop.sh [--sweep]` | 按进程组停掉全部（核对启动时间，不碰复用了 pid 的别的进程）；列出命令行里还带数据目录、HOME 的进程，`--sweep` 才结束它们 |
| `advance.sh [--reset]` | 让三个假服务一起「发布」下一版（测更新、设置迁移） |
| `fake-github.mjs` | 假 GitHub：API 端口 + codeload 端口（I3 测试替身的独立版） |
| `fake-npm.mjs` | 假 npm registry（I2 测试替身的独立版） |
| `fixtures-http.mjs` | 本机索引 `index.json`、压缩包、反例索引 |
| `lib/common.mjs` | 共用：参数、HTTP、git 读取、确定性的 tar/tgz/zip |
| `test/fixtures.test.mjs` | `node --test scripts/ext-fixtures/test/fixtures.test.mjs`：临时仓库上起三个假服务逐条核对 |

本机 SRN 的脚本在 SRN 仓库里：`/Users/xggz/work/ext-srn/scripts/ext-fixtures/{srn-env,seed,serve}.mjs`（用 SRN 自己的代码，见下文）。示例仓库的测试标签和后继提交由 `/Users/xggz/work/codeg-extensions/scripts/fixture-refs.mjs` 生成（`start.sh` 会调用）。

只用 bash 3.2、Node（22.18+、23.6+ 或 24：要 `zlib.crc32`、不带开关的 `node:sqlite` 和类型剥离，本机 24）、git、curl、perl（起独立会话用）；不装依赖。

## 之前要准备的

都由整合者在 E2E 前做，`start.sh` 只检查、不构建：

1. **检查点产物**：示例仓库有测试分支 `fixtures/cp-<n>`（`scripts/ext/cp-prepare.sh <n> --with-sdk` 产出，CP-1 是 `0a07a9b`）；SDK 包 `codeg-extension-sdk/.pack/codeg-extension-cp<n>.tgz`（有就导出 `CODEG_EXT_SDK_SPEC`，给 `codeg-cli extension create` 用）。
2. **debug 构建**（在要测的 codeg 检出的 `src-tauri/` 下；地址覆盖只在 debug/test-utils 生效，D29）：
   ```bash
   cargo build --no-default-features --features server-bin --bin codeg-server
   cargo build -p codeg-cli -p codeg-mcp
   ```
   codeg-server 只认它旁边**非空**的 `codeg-cli`（扩展的 MCP server 经 `codeg-cli extension mcp-launch` 起）。桌面构建会把 `target/debug/codeg-cli` 换成 0 字节（项目记忆），那样的话先重编 codeg-cli。
3. **Web 界面**（要在浏览器里点的话）：在这个检出里 `pnpm build`，产物 `out/`；没有就只有 API。
4. **本机 SRN**：`/Users/xggz/work/ext-srn` 里装过依赖（`pnpm install`，检查点会装）。没有 `node_modules` 时 `start.sh` 报错退出（不想要本机 SRN 就加 `--no-srn`：Codeg 仍拿到一个没人应答的回环 SRN 地址，不会连 spacering.net）。
5. 这一份脚本要和 codeg 一起合进集成分支：`start.sh` 默认把它所在的检出当 `CODEG`（取 `target/debug/codeg-server` 和 `out/`）。

## 起停

```bash
cd /Users/xggz/work/ext-integration
scripts/ext-fixtures/start.sh --fresh --enable      # 起齐；打开「实验性：扩展」并订阅本机索引
source /Users/xggz/work/ext-e2e/run/env.sh           # CODEG_DATA_DIR（codeg-cli 由它找到这次的本机通道）、FX_* 地址
# … 测 …
scripts/ext-fixtures/advance.sh                      # 「发布」下一版；--reset 撤回
scripts/ext-fixtures/stop.sh                         # --sweep：连残留的扩展、MCP、agent 进程一起结束
```

**codeg-cli**：`env.sh` 先清掉当前 shell 里**所有** `CODEG_*` 变量，再只导出 `CODEG_DATA_DIR`（和打好 SDK 包时的 `CODEG_EXT_SDK_SPEC`）。扩展子命令（`extension install|dev|logs|…`）只在本机通道上（CLI 访问开关控制，`--enable` 已打开），`CODEG_URL` 会把 CLI 指到 Web API，那里没有扩展路由；在真 Codeg 的会话里跑时环境里还有 `CODEG_CLI_ENDPOINT_FILE`、`CODEG_CLI_CALLER` 等，`codeg-cli` 会优先用它们、连到那个 Codeg（桌面应用）而不是这次起的服务。自己写驱动脚本、不 `source env.sh` 时也一样：调 CLI 前清掉全部 `CODEG_*`，再设 `CODEG_DATA_DIR`。Web API 用 `FX_CODEG_URL` + `Authorization: Bearer $FX_CODEG_TOKEN`。

**重启**：不带 `--fresh` 时 Codeg 的数据和本机 SRN 的种子都保留（重新种子会给条目换 id，Codeg 会当成下架）；换检查点（`--cp`）必须 `--fresh`，两边一起重来。

`start.sh` 的选项：`--cp N`（默认取最大的 `fixtures/cp-*`）、`--fresh`（先清数据目录、SRN 状态，以及 `E2E_ROOT/home`；`E2E_HOME` 指到别处时不清，也不许指向真实 home）、`--enable`（打开「实验性：扩展」和 CLI 访问，订阅本机索引）、`--fixtures-only`（不起 codeg-server，比如用桌面 debug 版连）、`--no-srn`、`--server-bin PATH`。

全部写在 `E2E_ROOT`（默认 `/Users/xggz/work/ext-e2e`）下：

| 目录 | 内容 |
|---|---|
| `data/` | codeg-server 的 `CODEG_DATA_DIR`（数据库、扩展根、日志） |
| `home/` | codeg-server 的 `HOME`（不碰真实 home；见下文「agent」） |
| `srn/` | 本机 SRN 的状态：`harness.sqlite`、`r2/`、`seed.json` |
| `dirs/cp-<n>/<示例>/` | 各示例 `dist/` 的解出副本：本机目录安装、本地开发链接用 |
| `logs/` | 每个服务一份日志，`srn-seed.log` |
| `run/` | pid 文件、`env.sh` |
| `tmp/` | codeg-server 的 `TMPDIR` |

端口（`FX_PORT_BASE`，默认 47310）：

| 服务 | 端口 | codeg-server 的变量 |
|---|---|---|
| 假 GitHub API | +1 = 47311 | `CODEG_EXT_GITHUB_API_BASE=http://127.0.0.1:47311` |
| 假 GitHub codeload | +2 = 47312 | `CODEG_EXT_GITHUB_CODELOAD_BASE=http://127.0.0.1:47312` |
| 假 npm | +3 = 47313 | `CODEG_EXT_NPM_REGISTRY=http://127.0.0.1:47313` |
| 索引和压缩包 | +4 = 47314 | 不经变量：订阅 `http://127.0.0.1:47314/index.json` |
| 本机 SRN | +5 = 47315 | `CODEG_SRN_ORIGIN=http://127.0.0.1:47315`（http 只认回环） |
| codeg-server | +6 = 47316 | `CODEG_PORT`；`CODEG_HOST=127.0.0.1`；令牌 `FX_TOKEN`（默认 `fx-e2e-token`） |

codeg-server 是 `env -i` 起的（它没有 `--help`，任何参数都会直接起、落数据目录）：只有上表的变量、`HOME`、`PATH`（node 所在目录 + 系统目录）、`TMPDIR`、`LANG`、`NO_PROXY=127.0.0.1,localhost,::1`，不继承你 shell 里的代理变量。`CODEG_HARNESS` 不设（D39：`off` 只拦 SRN）。

## 每种来源怎么装

在 Web 界面「驾驭工程 → 扩展 → 安装」里输入，或者 `codeg-cli extension install <输入>`（先 `source run/env.sh`，见上文「codeg-cli」）。`<n>` 是检查点号，`<sha>` 是 `fixtures/cp-<n>` 的提交（`curl --noproxy '*' -s http://127.0.0.1:47311/_fx/state`）。

**GitHub**（假 GitHub 只提供 `fixtures/cp-<n>`，它也是默认分支，和它上面的标签）：

| 场景 | 输入 |
|---|---|
| 分支 | `github:spacering-net/codeg-extension-examples/jira/dist#fixtures/cp-<n>` |
| 默认分支（不写 ref） | `github:spacering-net/codeg-extension-examples/jira/dist` |
| 轻量 tag | `github:spacering-net/codeg-extension-examples/jira/dist#fixtures/cp-<n>/light` |
| 注解 tag | `github:spacering-net/codeg-extension-examples/jira/dist#fixtures/cp-<n>/annotated` |
| sha | `github:spacering-net/codeg-extension-examples/jira/dist#<sha>` |
| 最新 Release 资产 | `github:spacering-net/codeg-extension-examples`（不写子目录、不写 ref；资产是 `theme-dusk/dist` 打的 zip，`--release-example` 可换） |
| 匿名被限流 | `github:fx-limited/codeg-extension-examples/jira/dist`（403 + `x-ratelimit-remaining: 0`，应提示添加账号） |
| 私有仓库、匿名 | `github:fx-private/codeg-extension-examples/jira/dist`（404 → 应报需要账号） |
| 私有仓库、有账号 | 见下文「账号」 |

**npm**（包名是各示例 `dist/package.json` 的 `name`，D87）：

| 场景 | 输入 |
|---|---|
| 确切版本 | `npm:@spacering-net/codeg-extension-command-guard@0.1.0` |
| dist-tag | `npm:@spacering-net/codeg-extension-command-guard`（`latest`）；`advance.sh` 之后有 `next` |
| integrity 不符 | `npm:@fx-negative/bad-integrity` |
| 没有 sha512 | `npm:@fx-negative/no-sha512`（预览就拒） |
| 私有 registry（要令牌） | `npm:@fx-private/codeg-extension-command-guard`：先在「扩展来源」里给 npm registry 设令牌 `fx-npm-token`（覆盖变量生效时，令牌记在覆盖地址名下） |

**压缩包**（`http://127.0.0.1:47314/archives/sha256.txt` 列出全部 sha256）：

| 场景 | 输入 |
|---|---|
| 带 sha256 | `http://127.0.0.1:47314/archives/cp-<n>/sentry.zip#sha256=<hex>` |
| 不带 | `http://127.0.0.1:47314/archives/cp-<n>/sentry.zip` |
| tar.gz（单个顶层目录） | `http://127.0.0.1:47314/archives/cp-<n>/sentry.tar.gz` |
| 带 `__MACOSX/`（D88） | `http://127.0.0.1:47314/archives/cp-<n>/sentry-macos.zip` |

**索引**：`--enable` 已订阅 `http://127.0.0.1:47314/index.json`（否则在「扩展来源」里加）。条目：jira、theme-dusk 走假 GitHub（按提交 sha 钉住），command-guard 走假 npm，sentry 走本服务的 zip（带 sha256）。`fixtures-http.mjs --sources dir=github|npm|archive,…` 可改。

**本机目录**：`/Users/xggz/work/ext-e2e/dirs/cp-<n>/<示例>`（装的是快照：之后改这个目录不影响已装的那份，§11.10）。**本地开发链接**：`codeg-cli extension dev /Users/xggz/work/ext-e2e/dirs/cp-<n>/<示例>`，改里面的文件测热重载。

**SRN**：本机 SRN 里是测试分支上的四个示例，发布者 `spacering-net`（示例 id 是 `codeg.*`，SRN 的维护者前缀表把 `codeg` 给了 `spacering-net`；D75），条目 `spacering-net/command-guard`、`spacering-net/jira`、`spacering-net/sentry`、`spacering-net/theme-dusk`。**只有 command-guard 已批准**（`exec_approvals`）；jira、sentry 是未批准的代码类扩展（应拒装），theme-dusk 是声明式（不需要批准）。`logs/srn-seed.log` 里有实际种子结果（被检查拦下的会列在 `skipped`）。经 SRN 装和经 GitHub 装的同一份包，树哈希可能不同（D23），别拿两者比。

## 反例

订阅 `http://127.0.0.1:47314/index-negative.json`（「扩展来源」里加）：

| 条目 | 应该 |
|---|---|
| `codeg.theme-dusk` 9.9.9 | 包是 0.1.0：条目与包不一致，拒绝 |
| `codeg.command-guard` | sha256 是全 0：校验不符，拒绝 |
| `fx.traversal` | zip 里有 `../escape.txt`：解包拒绝 |
| `fx.symlink` | tar.gz 里有指向 `/etc/passwd` 的链接：解包拒绝 |

「预览后来源变了：拒绝安装」：预览一个分支来源后跑 `advance.sh`，再确认安装。

## 更新

`advance.sh`：假 GitHub 把 `fixtures/cp-<n>` 挪到 `fixtures/cp-<n>-next`（各示例版本号加一，其余不变；`fixture-refs.mjs` 生成），假 npm 发布新版本并把 `latest` 指过去，索引列出新版本（GitHub 来源钉在新提交上）。之后在 Codeg 里「检查更新」应看到分支、默认分支、dist-tag、索引来源有更新；tag、sha、确切版本来源是 `Pinned`。`advance.sh --reset` 撤回。

## 账号

- **GitHub 私有仓库（有账号）**：github.com 的账号用的是真 `https://api.github.com`，覆盖变量不替换账号自己的 API（I3 假设 4，免得 debug 版把真令牌发到覆盖地址），所以在本机走 GitHub Enterprise 写法：在 Codeg 的 forge 设置里加一个 **GitHub** 账号，服务器地址 `http://127.0.0.1:47311`、令牌 `fx-github-token`（Codeg 按它算出 API `http://127.0.0.1:47311/api/v3`，假 GitHub 两种前缀都认，`GET /user` 答 `fx-user`）。然后装 `https://127.0.0.1/fx-private/codeg-extension-examples/tree/<sha>/jira/dist`（主机 `127.0.0.1` 对上账号；URL 写法里 `tree/` 后面只取一段当 ref，所以用 sha）。源码 tarball 走 API 的 `/tarball/<sha>`，302 到 codeload 端口（另一个源，令牌在这一跳去掉；私有仓库的地址带签名）。
- **npm 私有 registry**：见上表。

## agent

codeg-server 的 `HOME` 是 `E2E_ROOT/home`，读不到你真实 home 里 agent 的登录。测钩子、MCP、工具时三选一：

1. 在这个 HOME 里登录 agent（例如 `HOME=/Users/xggz/work/ext-e2e/home claude` 登录一次），之后 `--fresh` 会清掉它；
2. `E2E_HOME=<另一个目录>` 指向一个已登录的 home 副本（别直接用真实 home：会话文件会写进去）；
3. 用零成本的假模型网关（项目记忆：`/Users/xggz/work/t415-e2e`），不花 API 费用。

## 已知限制

- **Sentry 的 MCP 工具**要等 CCR X1-1（`McpServerRef.env` 转发钩子给的 env）落地才可用，之前按设计一律回「没有绑定的项目」（EX 报告 §5 第 5 条）。
- **本机 SRN 不是 wrangler**：用 Node 跑 SRN 自己的 Hono 应用（`harnessApi`，只挂 `/api/harness/v1`），D1 是 `node:sqlite` 文件、R2 是目录（`srn-env.mjs`），和 `tests/harness/env.mjs` 同形。种子直接调 `readExtension`/`extensionInput`/`saveVersions`（导入时用的同一组函数），不走假 GitHub 导入；条目不管检查结果一律上架（`status = 'public'`）。要测 SRN 自己的导入流程，用 `ext-srn` 的 `pnpm ext:dev`（wrangler 本地）另测。
- **GitHub 的 Release 资产**只在「不写子目录、不写 ref」时用（I3 假设 3），所以只有 `github:spacering-net/codeg-extension-examples` 这一个写法走它。
- `stop.sh` 按进程组停服务；扩展进程如果自己另起了进程组且 codeg-server 没来得及收拾，`stop.sh` 会列出来，`--sweep` 才结束（先看清单）。
- 端口被占（比如另一个 `E2E_ROOT` 的环境还开着）时 `start.sh` 直接报错，不会把别人的服务当成自己的。
- 脚本是 bash + Node，只在 macOS、Linux 上起；假服务的地址都是 `127.0.0.1`（SRN 的 http 也只认回环），Windows 的验收由 E2E-2 另行安排。
- 示例里 jira、sentry 要真的 Jira/Sentry 账号才有数据（不连外网时只能测到「未配置」的界面和钩子放行）；command-guard、theme-dusk 不需要外部服务。

## 自测

```bash
node --test scripts/ext-fixtures/test/fixtures.test.mjs   # 假 GitHub、假 npm、索引（临时 git 仓库，随机端口）
cd /Users/xggz/work/ext-srn && pnpm test        # 含 tests/harness/ext-fixtures.test.mjs（种子 + 服务）
cd /Users/xggz/work/codeg-extensions && pnpm test   # 含 test/fixture-refs.test.ts
```

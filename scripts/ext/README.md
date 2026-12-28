# scripts/ext · 「扩展」并行实施的检查点脚本

整合者在检查点用（方案 §11.7）。开发流不跑这些脚本。

| 文件 | 做什么 | 对应 §11.7 |
|---|---|---|
| `cp-prepare.sh <n>` | 静态预检（越界、格式、余量）、合并 i18n、产出 SDK 包和示例的测试分支、写检查点记录、打标签。不编译 | 第 2 步 |
| `checkpoint.sh quick\|full` | 编译和测试，每步一份日志 | 第 3 步 |
| `route-errors.py <n>` | 按 `ownership.tsv`、`tests.tsv` 把错误分派给开发流 | 第 4 步 |
| `merge-i18n.py` | 把 `src/i18n/extensions/<代号>.json` 合进 10 个语言文件（`cp-prepare.sh` 的 i18n 步骤调用它） | 第 2 步 |
| `common.sh`、`common.py` | 路径变量和共用函数（`ownership.tsv`、`tests.tsv` 的解析和匹配在 `common.py`） | |
| `cp_tool.py` | 两个 shell 脚本背后的逻辑。人用得上的只有 `cp_tool.py owner --cp <n> <路径>…`（查一个文件归谁） | |
| `selftest.py`、`testdata/` | 自测：样例输入跑一遍全部脚本，不跑 cargo、pnpm | |

全部只用 bash 3.2 和 python3 标准库（macOS 自带的环境就能跑）。

## 路径变量

`common.sh` 和 `common.py` 开头，都可以用同名环境变量覆盖：

| 变量 | 默认 | |
|---|---|---|
| `CODEG` | `/Users/xggz/work/ext-integration` | 集成工作树 |
| `COORD` | `/Users/xggz/work/ext-coord` | 协调仓库 |
| `SDK` | `/Users/xggz/work/codeg-extension-sdk` | |
| `EXAMPLES` | `/Users/xggz/work/codeg-extensions` | |
| `SRN` | `/Users/xggz/work/ext-srn` | |
| `DOCS` | `/Users/xggz/work/ext-docs` | 不存在就跳过 |
| `CP_LOGS` | `/Users/xggz/work/ext-cp` | 日志在 `CP-<n>/`，预检结果在 `CP-<n>/prepare/` |
| `EXT_BRANCH` | `feat/extensions` | 集成分支 |
| `EXT_BASE` | `beef119a6` | 集成分支的起点；还没有 `cp/<n>` 标签时，「改了什么」从这里算 |
| `SDK_BRANCH`、`EXAMPLES_BRANCH` | `main` | |
| `EXT_SHARED_BRANCHES` | `ext/w0` | 不是单个开发流的分支（第 0 波共用工作树） |
| `EXT_CP_WAVE` | | 检查点属于第几波（也可以 `--wave`）。默认：CP0 是 0，`<w>.<k>`（如 2.0）是 w，其余是 1 |

## 一次检查点

```bash
cd /Users/xggz/work/ext-integration
git merge --no-ff ext/X1            # 用 --no-ff：越界检查靠合并提交找「合并前的基点」
scripts/ext/cp-prepare.sh 3 --with-sdk
scripts/ext/checkpoint.sh quick --cp 3     # 或 full；由用户跑，或者用户说「你跑」
python3 scripts/ext/route-errors.py 3      # → $COORD/checkpoints/CP-3/<代号>.md、SUMMARY.md
```

**CP0 多两步**（schema 要编译 `codeg-extension` 才导得出来，SDK 要从提交过的 schema 同步）：

```bash
scripts/ext/cp-prepare.sh 0 --step deps          # cargo update --workspace、pnpm install，提交 lockfile
scripts/ext/checkpoint.sh --only schema --cp 0   # 导出四份 schema，重新生成 types.gen.ts
git add src-tauri/crates/codeg-extension/schema src/lib/extensions/types.gen.ts && git commit -m "…"
scripts/ext/cp-prepare.sh 0 --with-sdk --files-from k0a1.txt --stream K0a-1 --files-from f0.txt --stream F0 …
scripts/ext/checkpoint.sh full --cp 0
python3 scripts/ext/route-errors.py 0
```

## cp-prepare.sh

```
cp-prepare.sh <n> [--step 步骤,…] [--with-deps] [--with-sdk]
                  [--streams X1,H,K0b-L=ext/K0bL,P2@<基点>] [--files-from 清单 --stream 代号]… [--repo R]
                  [--since REF] [--wave W] [--fixture-tag T]… [--allow-dirty] [--dry-run]
```

步骤，按顺序（默认跑带 * 的）：

| 步骤 | 做什么 | 结果 |
|---|---|---|
| `ownership` * | 每个开发流的改动是否都在自己名下。分支的改动是 `git diff --name-only <基点>...<分支>`：没合并的从和集成分支的分叉点算；合并过的，基点是把它合进来的那个合并提交的第一父提交（快进合并找不到，用 `代号@基点` 指定）。不给 `--streams` 就取上一个 `cp/<n>`（没有就 `EXT_BASE`）之后合进来的 `ext/*` 分支（`ext/K0bL` 认作 `K0b-L`）。第 0 波共用工作树用 `--files-from 清单 --stream 代号`（可重复，按顺序成对） | `prepare/ownership.tsv` |
| `format` * | 这次改动的 `.rs` 跑 `rustfmt --check --edition 2021`（跳过大文件名单，默认 `acp/connection/ manager.rs commands/acp/ delegation/listener.rs`，以 `/` 结尾的是目录，`EXT_RUSTFMT_SKIP` 可改），前端文件跑 `node_modules/.bin/prettier --check`。只报告，不改。查的是集成工作树里的文件，所以在合并之后跑 | `prepare/format.{tsv,txt}` |
| `markers` * | 各仓库里 `NOT_IMPLEMENTED(<代号>)`、`#[ignore = "<代号>: pending"]`、`it.todo` 的数量（`git grep`，不算 `*.md` 和 `scripts/ext/`）。`it.todo` 按文件归属算到开发流，用第 1 波起的归属（骨架开发流留的 todo 是给第 1 波主人的） | `prepare/markers{,-detail}.tsv` |
| `i18n` * | `merge-i18n.py`；语言文件有变化就提交 `chore(extensions): merge i18n fragments for CP-<n>` | 集成分支上一个提交 |
| `deps` | （`--with-deps`）`cargo update --workspace`、`pnpm install`，lockfile 有变化就提交 | 同上 |
| `sdk` | （`--with-sdk`）SDK 仓库：`pnpm install`，`pnpm run sync-schema --repo $CODEG --ref <codeg HEAD>`，提交 `schema/`、`src/generated/`、lockfile（`EXT_SDK_SYNC_PATHS`）；有 `build` 脚本就构建；`pnpm pack` 成 `.pack/codeg-extension-cp<n>.tgz`（已存在就拒绝） | `prepare/sdk-pack.sha256` |
| `examples` | （`--with-sdk`）示例仓库：核对包的 sha256，`@spacering-net/codeg-extension` 改成 `file:…/codeg-extension-cp<n>.tgz`（根和一级子目录的 package.json），`pnpm install`，提交 package.json 和 lockfile；构建；把 `*/dist` 强制加进一个临时索引，根目录 `index.json` 里的 `#fixtures/cp-<k>` 改成 `#fixtures/cp-<n>`（`cp_tool.py fixture-index`，只改这些字节，只进测试分支的提交，源分支那份不动；`--dry-run` 也列出要改的来源），提交成 `fixtures/cp-<n>`（不切分支、不动工作区）；`--fixture-tag` 另打标签 | 两个提交 |
| `record` * | 写 `$COORD/checkpoints/CP-<n>.md` 和同内容的 `CP-<n>.json`：各仓库的确切提交、SDK 包 sha256、协调仓库的提交（`ownership.tsv`、`tests.tsv` 的版本）、合进来的开发流、余量表、要跑的命令。任何仓库有未提交的改动（协调仓库只看那两张表，未跟踪也算）就不写，`--allow-dirty` 可放行 | 记录 |
| `tag` * | 在记录的提交上打本机标签 `cp/<n>`（codeg、SDK、SRN、文档、协调仓库；示例打 `cp/<n>/src` 和 `cp/<n>/fixture`）。已存在且指向别的提交就报错，指向同一提交就跳过 | 标签 |

- 一步失败不中断，但 `i18n`、`deps`、`sdk`、`examples` 失败时跳过 `record` 和 `tag`（记录要写最终的提交），`record` 失败时跳过 `tag`。有步骤失败或查出问题，退出码 1。结果表也写到 `prepare/summary.tsv`。
- `--dry-run`（`-n`）不改任何东西：不写文件、不提交、不打标签、不跑 pnpm、rustfmt、prettier，只打印这些命令；只读的查询（git、越界和余量的统计、`merge-i18n.py --check`、记录的内容）照常跑，好把命令里的参数算出来。
- 提交信息不带署名尾注。会提交的步骤先检查分支（`EXT_BRANCH`、`SDK_BRANCH`、`EXAMPLES_BRANCH`）和工作区是否干净。
- `pnpm run sync-schema` 后面不加 `--`：pnpm 把脚本名后面的参数原样传过去，有的版本会把 `--` 也传给脚本。

## checkpoint.sh

```
checkpoint.sh quick|full [--cp N] [--only 步骤,…] [--from 步骤] [--dry-run] [--force] [-v]
checkpoint.sh --list
```

| 步骤 | 命令（在 `src-tauri/` 或仓库根目录） |
|---|---|
| `check-desktop` | `cargo check --workspace --all-targets --features codeg/test-utils,codeg-history/test-utils,codeg-extension/test-utils` |
| `check-server` | `cargo check $APP -p codeg-extension --no-default-features --features codeg/server-bin,codeg/test-utils,codeg-extension/test-utils --all-targets` |
| `clippy-desktop`、`clippy-server` | 同上两条换成 `cargo clippy … -- -D warnings` |
| `boundaries` | `cargo update --workspace`（让 `Cargo.lock` 跟上新包，边界脚本自己带 `--locked`），然后 `bash scripts/check-crate-boundaries.sh` |
| `tracing` | `python3 scripts/check_tracing_targets.py` |
| `fixtures` | `node --test --test-reporter=tap scripts/ext-fixtures/test/fixtures.test.mjs`（端到端测试环境的假服务，FX；工作树里没有这个文件就跳过；失败按 JS 测试分派） |
| `tsc` | `node_modules/.bin/tsc --noEmit --pretty false -p tsconfig.json` |
| `lint` | `pnpm lint .` |
| `sdk-typecheck`、`examples-typecheck`、`srn-typecheck` | `pnpm run <脚本>`，脚本取 package.json 里第一个有的：`typecheck`、`check`（`EXT_CP_TYPECHECK_SCRIPTS`） |
| `test-desktop` | `cargo test $APP -p codeg-extension --features codeg/test-utils,codeg-extension/test-utils --no-fail-fast` |
| `test-server` | `cargo test $APP -p codeg-extension --no-default-features --features codeg/server-bin --lib --bins --no-fail-fast` |
| `test-server-integration` | `cargo test $APP -p codeg-extension --no-default-features --features codeg/server-bin,codeg/test-utils,codeg-extension/test-utils --tests --no-fail-fast` |
| `test-crates` | `cargo test --workspace --exclude <$APP 的六个包> --features codeg-history/test-utils --no-fail-fast` |
| `vitest` | `pnpm test --reporter=default --reporter=json --outputFile=$CP_LOGS/CP-<n>/vitest.json` |
| `sdk-test`、`examples-test`、`srn-test` | `pnpm run <脚本>`：`test`、`ci` 里第一个有的（`EXT_CP_TEST_SCRIPTS`） |
| `schema-check` | SDK 的 `schema/*` 和 codeg HEAD 的 `src-tauri/crates/codeg-extension/schema/*` 逐字节比对；SDK 有 `sync-schema` 脚本就跑 `--check`；`gen-extension-types.mjs` 支持 `--check` 就跑 |
| `schema`（只能 `--only`） | `cargo run -p codeg-extension --example export_schema`，再 `node scripts/ext/gen-extension-types.mjs`（存在的话），列出生成的文件等你提交 |

`$APP` = `-p codeg -p codeg-core -p codeg-acp -p codeg-work -p codeg-harness -p codeg-personal-agent`（CLAUDE.md）。quick 是前 12 步（到 `fixtures`），full 再加 test-* 到 schema-check。`cargo test` 加了 `--no-fail-fast`，一次收集全部失败。

- **只有一个在跑**：整个脚本拿 `$CP_LOGS/.lock` 的 flock（macOS 没有 `flock` 命令，用 python 在继承下来的文件描述符上加锁）。脚本和它起的所有进程都退出了锁才释放，所以上次中断留下的 cargo/rustc 还在跑时，新的一次会被拒绝。
- **日志**：`$CP_LOGS/CP-<n>/<步骤>.log`；cargo 的步骤另有 `<步骤>.json`（`--message-format=json` 的全部消息），`.log` 里是从 `rendered` 抽出来的诊断加上其余的输出（测试结果等），按原来的顺序。`-v` 同时打到终端，也可以 `tail -f` 日志。
- **一步失败不中断**；`check-desktop` 失败时跳过 `clippy-desktop`、`test-desktop`、`test-crates`，`check-server` 失败时跳过 `clippy-server`、`test-server`、`test-server-integration`，并注明。最后打印「步骤、结果、用时、说明」表，并合并进 `summary.tsv`（只重跑几步时，其余步骤的上次结果保留，标「（上次）」）。这次有步骤失败，退出码 1。
- **`--only a,b`**、**`--from a`**：只跑一部分；`--only` 可以不写 quick/full。**`--dry-run`**（`-n`）：只打印每一步的命令。
- **跑的是记录的提交**：`--cp` 默认取 codeg HEAD 上的 `cp/<n>` 标签；HEAD 不是 `CP-<n>.json` 记录的 codeg 提交就拒绝（`--force` 照跑）。SDK、示例、SRN 也核对 HEAD；示例装依赖前按记录核对 SDK 包的 sha256。
- **依赖**：每个 JS 仓库第一次用之前跑一次 `pnpm install --frozen-lockfile`（`EXT_CP_INSTALL=0` 不跑）。
- **结束时**删掉 `src-tauri/target/debug/incremental`（`CARGO_TARGET_DIR` 不动；设了它就删它下面的）。codeg 工作树有改动（比如新包让 `Cargo.lock` 变了）会提示提交。
- Tauri 的 build script 要 `out/` 存在：没有就写一个和 CI 一样的占位 `out/index.html`（已在 `.gitignore`）。
- 其他环境变量：`EXT_CP_JOBS`（cargo `-j`，默认不传）、`EXT_CP_NODE_HEAP`（tsc 的 Node 堆，MB）、`EXT_CP_DEBUGINFO`（设成 `line-tables-only` 之类会导出为 `CARGO_PROFILE_DEV_DEBUG`：省内存，但和没设时编的 target 不共用，第一次要全量重编）、`EXT_CP_SCHEMA_CARGO_ARGS` / `EXT_CP_SCHEMA_ARGS`（`export_schema` 的额外 cargo 参数 / `--` 之后的参数）。`RUST_BACKTRACE` 默认 `short`、`INSTA_UPDATE` 默认 `no`（和 CI 一样）。

## route-errors.py

```
route-errors.py <n> [--logs DIR] [--out DIR] [--record FILE] [--ownership FILE] [--tests FILE] [--wave W]
```

读 `$CP_LOGS/CP-<n>/`，写 `$COORD/checkpoints/CP-<n>/<代号>.md` 和 `SUMMARY.md`。`ownership.tsv`、`tests.tsv` 取检查点记录里协调仓库那个提交的版本（没有记录就用工作区的，并在汇总里注明）；波次也取记录里的。

- **cargo 诊断**（`<步骤>.json` 里的 `compiler-message`）：按主 span（`spans[].is_primary`）的文件分派；主 span 在宏里、不在仓库里的，沿 `expansion.span` 往外找到调用处。次 span、`children` 里的位置（`note: required by a bound in …` 之类）、宏的调用处在别人的文件里的，抄送那个开发流。同一条诊断（code、文件、行、消息）在几个步骤里出现只列一次，注明步骤；同一条既是警告又是错误（clippy 的 `-D warnings`）按错误算。`aborting due to …` 这类汇总不算。
- **失败的 Rust 测试**（`test … FAILED` 和 `---- … stdout ----` 那一段）：测试属于哪个包，靠 `Running … (target/debug/deps/<名字>-<哈希>)` 对上 json 里 `compiler-artifact` 的 `executable`（doc test 靠 `Doc-tests <crate>`）。先按测试名查 `tests.tsv`（等于、或以 `::<名字>` 结尾），查不到按 panic 位置的文件查 `ownership.tsv`，没有 panic 位置就按模块路径猜文件（集成测试就是那个测试文件）。测试进程崩溃（没有单个失败的测试）按测试二进制的源文件分派。
- **tsc**（`文件(行,列): error TSxxxx: …`，含续行）、**ESLint**（stylish 输出）、**vitest**（json 报告：失败的用例先按 `tests.tsv` 的 vitest 行查，再按文件；整个文件没跑起来的按文件）、**tracing 检查**：按文件。SDK、示例、SRN 的输出同理，按各自仓库的归属；认不出的按仓库的主人。
- **边界检查、schema 步骤**、没有位置的、`ownership.tsv` 没有匹配行的：归整合者 `INT`。失败了却认不出任何错误的步骤，日志尾部 60 行归整合者（或那个仓库的主人）。
- `prepare/` 下的格式问题按文件分派（不阻断）；越界的改动列在那个开发流的文件里，全部列在 `INT.md` 和 `SUMMARY.md`。
- 每份分派文件开头：哪个检查点、从哪个提交拉修复分支（codeg `cp/<n>`，示例 `cp/<n>/src`；建议分支名 `ext/<代号>-cp<n>`）、规矩；然后按文件分组列出每条的完整渲染文本，每条最多 60 行。重跑会先删掉上次生成的文件（只删第一行是生成标记的）。

## merge-i18n.py

```
merge-i18n.py [--check] [--root DIR] [--fragments DIR] [--messages DIR] [-q]
```

- 片段 `src/i18n/extensions/<代号>.json` = `{ "<语言>": { …键… } }`，写进 `src/i18n/messages/<语言>.json` 的 `extensions.<代号>`（顶层没有 `extensions` 就加在最后）。只换这几棵子树，文件其余部分逐字节不变；已有的代号原位替换，新的按代号顺序加在后面；没有片段的子树保留不动并提示。
- 写之前全部检查，有一处不合格就一个文件都不写：10 种语言齐全（语言表取 `src/i18n/messages/` 的文件名）、不多语言；各语言的键集合和 `en` 完全一致（嵌套对象递归比，缺的、多的、一边是对象一边是字符串的逐条报）；叶子是字符串；没有重复的键；键名不含 `.`；文件名是合法的代号。空片段（各语言都是 `{}`）合法。
- 退出码：0 完成或不用改；1 片段不合格；2 用法或读写错误；3 `--check` 时合并会改文件（列出来）。幂等。

## 自测

```bash
python3 scripts/ext/selftest.py        # -v 看每一条；EXT_SELFTEST_KEEP=1 保留 testdata/_scratch
```

不跑 cargo、pnpm、tsc、vitest。覆盖：merge-i18n（合并、逐字节保留、幂等、`--check`、已有子树、各种不合格）；ownership 的匹配（第 0/1 波、共有、平局、起止、glob）；`tests.tsv`；cargo-filter；`route-errors.py` 跑 `testdata/route/` 的样例（跨文件抄送、去重、宏、测试按名字/panic 位置/模块路径/崩溃、doc test、tsc、ESLint、vitest、tracing、边界、SDK、SRN、60 行截断、重跑）；在临时 git 仓库里跑越界检查（真的合并提交）、格式、余量、记录、标签、schema 比对；两个 shell 脚本的 `bash -n` 和 `--dry-run`；再用假的 cargo、pnpm、tsc 真跑一遍 `checkpoint.sh full`（锁、日志、依赖跳过、汇总、只重跑一步、清 incremental）。

`testdata/`：`i18n/`（语言文件和合格、不合格的片段）、`route/`（一次检查点的日志：cargo json 诊断经真的 cargo-filter 生成、`cargo test` 失败输出、tsc、ESLint、vitest json、tracing、边界、SDK、SRN；`ownership.tsv` 是 12-07 的快照，`tests.tsv`、`CP-9.json` 是样例；日志里的 `@CODEG@` 自测时换成临时目录）、`cargo-filter/raw.txt`（`cargo … --message-format=json 2>&1` 的原始输出）。

## 文件格式

- **`ownership.tsv`**：`仓库⇥路径或glob⇥开发流⇥起止[⇥说明]`，`#` 开头是注释。glob：`*` 不跨 `/`，`**` 跨任意层，`**/` 也匹配零层。起止：`W0`（只在第 0 波）、`W1-`、`W1-W1`、`CP3-`（从 CP3 起，含 CP3）、`-CP5`、空（一直有效）；检查点编号按数字逐段比。一个文件匹配多行：先按起止筛，再取不含通配的前缀最长的；前缀一样长时，确切路径胜过 glob，再按行序。**共有**：和胜出行平局的其他行的开发流，加上胜出行说明里「归 <代号>」点到的开发流（如 `共有：Steer 归 K0b-P`），文件归胜出的，分派里注明「共有文件，另见 …」，越界检查里它们改这个文件也不算越界。说明里只提到代号、没有「归」的（如 `P2、P3、X2 只经接缝`）不算共有。
- **`tests.tsv`**：`仓库⇥测试目标⇥测试名⇥开发流`。目标：Rust 写包名，前端 `vitest`，SDK `sdk`。
- **`summary.tsv`**（`checkpoint.sh` 和 `prepare/`）：`step⇥status(pass|fail|skip)⇥seconds⇥kind⇥repo⇥finished⇥note`。
- **`CP-<n>.json`**：`cp`、`wave`、`repos.{codeg,sdk,examples,srn,docs,coord}.{path,branch,commit,dirty}`，`sdk.pack.{file,sha256}`、`sdk.schema_source`，`examples.{fixture_branch,fixture_commit}`，`streams[]`，`markers[]`，`prepare`。`cp_tool.py record-field <n> <点分路径>` 取一个字段。

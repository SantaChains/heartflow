# AGENTS.md

本仓库的 agent 指令文件。heartflow 逐级向上读取 `<dir>/AGENTS.md` 与 `<dir>/AGENTS.local.md`，仅当同目录无 `AGENTS.md` 时回退旧名 `CLAUDE.md`（排他回退，避免双注入）——`crates/runtime/src/prompt.rs:291`。

## 定位与硬约束

- crate 名 `heartflow`，二进制 `hf`，edition 2021，MSRV 1.95（2026-11 起下限来自 windows-registry 0.100 与 std `Atomic::try_update`，声明在根 `Cargo.toml` 的 `[workspace.package] rust-version`），工具链由 `rust-toolchain.toml` 指向 `stable` 跟随最新（2026-11 起不再钉版本号）+ rustfmt/clippy。
- 身份不变量：`FRONTIER_MODEL_NAME = "heartflow"`（`crates/runtime/src/prompt.rs:18`）。系统提示词禁止模型冒充其他厂商身份，改提示词时保留该约束。
- 版本号唯一维护点：根 `Cargo.toml` 的 `[workspace.package]`；各 crate 一律 `version.workspace = true`。
- 分层边界不可破：`api`（传输，仅 reqwest/serde/tokio）→ `provider`（协议桥接）→ `runtime`（会话循环，不感知传输细节）；`cli` 只做装配与交互。`runtime` 不得引用具体协议类型。

## 依赖拓扑与发布顺序

```text
cli ─→ {provider, runtime, api, tools, mcp, store, commands, proxy}
provider ─→ {api, runtime, proxy}      tools ─→ {runtime, proxy}      store ─→ runtime      commands ─→ runtime
api ─→ proxy      mcp ─→ proxy      runtime / proxy ─→ 无内部依赖
```

`proxy`、`runtime`、`api`、`mcp` 中仅 `proxy` 与 `runtime` 无内部依赖，故 `scripts/release.sh` 按
`heartflow-proxy → heartflow-runtime → heartflow-api → heartflow-provider → heartflow-mcp → heartflow-tools → heartflow-store → heartflow-commands → heartflow` 逐个发。

## 构建与质量门

```bash
cargo build --release          # target/release/hf(.exe)
cargo run -p heartflow         # 直接进 REPL
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings -A clippy::pedantic
cargo test --workspace         # 单测:cargo test -p <crate> <name>;重点 crates/store/tests/io_correctness.rs
```

`clippy::all` 为零告警是硬门；pedantic 已降为提示（存量基线 ~27 处，效率优先，不强求清零）。冒烟：`cargo run -p heartflow -- --help`、`cargo run -p heartflow -- doctor`、`cargo run -p heartflow -- system-prompt`（后两者是**子命令**，别写成 `--doctor` / `--system-prompt`——那是 flag 形态，会被参数解析器判为 usage error 并以 exit 2 退出）。

**panic 预算棘轮（提交前手动跑）**：`python3 scripts/check_panic_budget.py`（`--list` 逐个列出分类，`--update` 刷新基线）。只统计 `crates/*/src/**/*.rs` 的**生产**行——剔除 `#[cfg(test)]` 项、测试文件、注释与字符串内容；基线在 `scripts/panic_budget.json`（**本机、不入库**，语义见下条），**`debt` 只许变小，新增文件带 panic 一律失败**。刻意保留的 panic（即找不到「同样清晰且局部」的非 panic 写法）必须在命中行**行尾**或**紧邻上一行**标注 `// panic-ok: <理由 ≥8 字符>`，否则计为新增债。存量债已清零（`debt=0`）、合理 hack `justified=7`（`api/retry.rs` ×1、`runtime/bash.rs` ×2、`runtime/redact.rs` ×4）——这些数字由脚本**随时报告**，且基线是本机的（见下条），别把它当成跨机器常量记在脑子里。真的清理掉存量债之后再跑 `--update`——**不要为了让门禁变绿而标注**，棘轮被频繁刷新就等于没有。

脚本认的模式是 `panic!` / `todo!` / `unimplemented!` / `unreachable!` / `.expect(` / `.unwrap(` / `.expect_err(` / `.unwrap_err(`——后三者 2026-09-22 补入（`unreachable!` 就是 panic 宏；`unwrap_err`/`expect_err` **在 `Ok` 分支 panic**，与名字给人的直觉相反；补入时生产命中 **0**，只为接住未来第一个）。**刻意不含 `assert!`**：生产里的 `assert!` 是「我要强制的不变量」，本仓数百处几乎全在 `#[cfg(test)]`，计进去只会淹没信号。

**预算基线是本机棘轮、刻意不入库**：`scripts/panic_budget.json` 在 `.gitignore` 里（`.gitignore:33`），它约束的是「**这台机器上**不许比上次更差」，而不是源码树的属性——所以它跑不进 CI，新克隆也没有基线。于是脚本把两种「没有可用基线」拆开对待：**基线缺失**（新机器 / 首次运行 / 刚手工删掉）是正常状态，脚本**采纳当前树为新起点**、打印采纳明细后 exit 0；**基线损坏**（无法解析或结构不对）才是真错误，exit 1 拒绝猜测——静默覆盖只会把数据丢失藏起来。注意这与 `scripts/bench-gate.sh` 的约定是**同向**的（两者都是机器本地量测、从不提交），别再当成一对相反项。唯一不变的纪律：**不要为了让门禁变绿而 `--update`**；现在 `--update` 会把「这次赦免了哪些回归」逐条打印出来，但打印出来不等于获准。

**第三方代码归属**：任何衍生/移植自外部项目的代码（脚本、片段、算法）须在根 `NOTICE` 追加版权声明与许可证全文，并在 `README.md` §致谢与第三方代码点名来源。当前唯一项：`scripts/check_panic_budget.py`（衍生自 MIT 许可的 jcode，Copyright (c) 2025 Jeremy Huang）。`archive/` 已在 `.gitignore` 中、**不随仓库分发**，所以归属信息不能只写在存档里。

CI 有三条链：`release.yml`（发版）、`docs.yml`（文档站，`docs/**`/`scripts/gen-llms.sh` 变动才触发）、`ci.yml`（**只在 `pull_request` 上跑的 fmt/clippy/test 质量门**，不接任何 secrets，不阻断写权限）；`ci.yml.bak` 是旧形态备份，GitHub 不识别 `.bak` 后缀。本仓库无每-push 质量门（作者自推不烧 Actions 额度，本地跑），但**外部 PR 会过 `ci.yml`**。Actions 不跑发布以外的代码检查。

## 接口面

改下列任一公共契约，须同步 README、`docs/src`、根 `llms.txt`/`llms-full.txt`（`bash scripts/gen-llms.sh`）、`bucket/heartflow.json` 的 notes、`.devin/wiki.json`。

### CLI（`crates/cli/src/shell.rs` 的 `Cli`/`Command`，Phase 1 从 `main.rs` 拆出）

全局：`--provider NAME`、`--model MODEL`、`--version`（`-v`，`-V` 为可见短别名；内建版本 flag 已禁用）、`--resume[=PATH]`（`require_equals`，裸形式进选择器）、`--run CMD`（`requires = "resume"`）、`-c`/`--config PATH`（最高优先级文件层，见「配置键」节末尾的优先级说明）。

子命令：`chat`、`prompt [TEXT...] [-q|--quiet] [--json]`、`search <QUERY...> [--limit N=20] [--json]`、`system-prompt [--cwd PATH] [--date YYYY-MM-DD]`、`config export [SURFACE=config|theme|keymap|settings|provider] [--output FILE]` / `config import FILE`、`doctor [--fix] [--ai]`、`init [--force]`、`models [--balance]`（`--provider`/`--model` 是全局 flag，须置于子命令之前，如 `hf --provider deepseek models`）。

交互契约：无参数或 `hf chat` 进 REPL（唯一可弹确认的模式）；子命令永不阻塞等人。退出码 0 成功 / 1 运行时与 provider 错误 / 2 用法错误。

### 权限策略（`crates/cli/src/permissions.rs:21` `default_permission_mode`、`:44` `permission_policy_for_mode`）

默认模式：`HEARTFLOW_PERMISSION_MODE` 优先；未设时交互式 `workspace-write`、非交互 `full`。`/mode` 认六值：`read-only`/`workspace-write`/`full`（`auto` 归一为 `full`）/`plan`/`spec`/`loop`。`plan` 硬门禁只允许写 `.heartflow/plans/*.md`；`spec` 经 `SpecPrompter` 只允许写 `.heartflow/specs/` 下的 Markdown（研究先行、不实现）；`loop` = full + autopilot 自主续跑。`read-only`/`plan`/`spec` 三档把 `McpToolset::read_only_tool_names` 并入 Allow，使远程只读 MCP 可用。注意 `permission_policy_for_mode_in`（`permissions.rs:58`）的白名单只覆盖前五个字符串，`spec`/`loop` 传入会回落到 `workspace-write` 策略；两档的实际约束分别由 `SpecPrompter` 与 autopilot 在回合层实现（已登记 KI-007）。

### REPL（`crates/cli/src/main.rs` 的 REPL 循环；slash 分发在 `crates/cli/src/slash.rs`）

`/help /status /model [NAME] /provider [NAME] [MODEL] /models /bootstrap <provider> [MODEL] [--reorganize] /mode [NAME] /web on|off|local /effort none|low|medium|high|max /plan [GOAL|approve|end|status] /spec [GOAL|approve [PATH]|end|status|list] /schedule /mission /compact /pin /focus /save /clear /sessions [FILTER] /open N|TOPIC /remember T /search Q /mcp /expand [ID] /checkpoints /restore N [--purge] /queue [send [--lane]|lane|edit|remove|move|relane|merge|pop|clear] /guide [TASK|draft T|queue T] /jobs [spawn [--write]|stop|log] /init /restart /exit`（`/quit` 为别名），以及不走模型的 `!CMD` 前缀。`/focus` 切换聚焦模式（隐藏 mascot 伴侣、收窄输入区为最小 chrome）。`/mode` 六值含 plan（写门禁至 .heartflow/plans，省 token 提示段）/spec（写门禁至 .heartflow/specs，先搜后设计不实现）/loop（full+自主驱动提示段）；`/web` 三态过滤 web 工具面（local 保留 doc_search）；`/effort` 贯通 reasoning_effort（none=关思考）并持久化到用户 config.toml（env 型 selection 无此旋钮不写，防抹手写值）——模式段经 set_turn_context 逐回合注入。`/spec <GOAL>` 镜像 `/plan`：预留 `.heartflow/specs/` 路径→研究先行回合→三选确认 overlay（立即执行/取消/添加修改，取消后可用 `/spec approve <path>` 再执行）；`loop` 模式回合后由 autopilot（`crates/cli/src/autopilot.rs`）自动续跑：单一 active mission 判据未满足即自动下一回合，连续 3 次失败经 `mark_blocked` 翻为 Blocked 停机，Ctrl+C/完成/软上限 64 回合均停。（隐藏 mascot 伴侣、收窄输入区为最小 chrome）。

回合遥测与终端标记（接口面的一部分）：回合末 usage 行 = `ctx` 段（10 格 ▮▯ 进度条对窗口取比例 + 余量；占用口径是**最后一次请求的计费输入**（含缓存三项，事后真相）——与 auto-compact 的 estimated-tokens 半窗阈值（事前估计）是**并存的双口径**，两数分叉是设计而非 bug，文档需保留这个说明）+ `in/out/cache` 命中 + `session` 累计 + 成对 `price_in`/`price_out` 才追加的 `req/session` 成本估算（req=最近一次请求，工具循环一回合多请求，故标签不是 turn）；各段由 config.toml `[status]` 四开关（context_bar/cache_hit/cost/session_total）控制，热重载生效。终端侧发 OSC 133（A=提示符、B/C=提交、D=回合结束——**B 提交、D 提交**，一次提交恰一次 D，由 REPL 循环按 TurnOutcome.ok 发；turn.rs 不发 D）与 kitty 键盘协议 flag 1 裸 CSI（`CSI >1u`/`<u`，**unix only**：crossterm 的 Windows 事件源不解码 CSI u 输入，WT 会把编码序列透传成字面字符，实测导致 Ctrl/Esc 全部变成乱码文本；Windows 的 console records 本就带 SHIFT，Shift+Enter 无需协议。unix 走 editor.rs 的 best-effort `csi()` writer，unix 无 kitty 支持的终端静默忽略）。

### 刻意写法（勿「修正」）

- `crates/cli/src/slash.rs` 顶部 `use crate::*;` 与 `main.rs` 的 `pub(crate) use slash::*;` 互为 crate 根桥接：slash 拆峰刻意让 54 个 handler 复用根装配域，免逐名列导入百余个根项；「本地项静默遮蔽 glob 名无编译错」是已知代价。同模式的还有 `main.rs` 的逐模块 wildcard 转发（Phase 1 thinning 系列）。
- usage_line 测试留在 `main.rs` 的 `mod tests`（定义已迁 turn.rs）：本仓惯例是「测试留原处」而非「随定义走」，勿为整齐迁移。
- `editor.rs` 的 `osc133()`/`csi()` 裸写转义是统一的 best-effort 控制序列出口（crossterm 0.29 无 push/pop helper；OSC 133 全部标记、kitty 协议进出都走它），勿换回一次性 `write!`。kitty 协议是 unix only（Windows 事件源不解码 CSI u，会透传成乱码文本）。

`/model`（无参）打印当前**真实**传输身份——`provider`（目录键，未命中则 `custom`）/ `protocol` / `base_url` / `model` / `key from`（凭据来源，§12 P-A：环境变量名或 `inline [provider] api_key`，只报来源永不打印值）/ `known models`（目录中该 provider 的模型），取代旧的写死 DeepSeek 清单，使传输失败一眼可辨协议而非误读厂商（env-anthropic 路径显示 `provider: anthropic (env)`；来源字段让「config 层端点 + builtin 层 key 环境变量」的交叉配对直接可见）；`/model NAME` 切换成功后把该模型记入 `~/.heartflow/provider.toml`（`source=user`），并把切换写回用户层 `config.toml` 的 `[provider]`（`provider::persist_selection`，toml_edit 注释保留式；只动 name/model 两键，**跨 provider 切换时额外移除绑定五键** `base_url`/`api_key`/`api_key_env`/`protocol`/`context_window`——它们描述旧传输，残留会让新 provider 打错端点/方言/预算（401 实测教训）；同 provider 的 /model 切换不触碰，自建端点安全；项目层 config.toml 残留由 /provider 切换后的 base_url 偏差警告提示，不自动改写）——`/provider NAME [MODEL]` 同样持久化，跨启动生效；项目层 config.toml 带 `[provider]` 覆盖时打印提示。REPL 补全不止命令名：`/model `、`/mode `、`/open ` 后跟空格按命令弹出参数候选表格（分别为目录中当前 provider 的模型 / 权限三档 / 会话序号），↑/↓ 选择、Tab 或 Enter 只补全当前参数位，Esc 取消高亮。`/sessions [FILTER]` 列出已存会话（每行以开场消息主题打头，FILTER 大小写不敏感匹配主题）；`/open N|TOPIC` 按序号跳回，或按开场消息主题匹配——唯一命中直接打开，多个命中列出编号。

### 原生工具（`crates/tools/src/lib.rs:137` `mvp_tool_specs` 注册，`:366` `execute_tool` 分发）

固定注册：`bash`、`read_file`、`write_file`、`edit_file`、`glob_search`、`grep_search`、`search_files`（nucleo 模糊路径检索）、`apply_patch`（先全量校验后写入的事务式多文件编辑）、`todo_write`（`crates/tools/src/todo.rs:158`）、`ask_user`、`verify_graphics`、`web_fetch`、`web_search`、`generate_image`。

条件注册：`search_documents`，仅当外部 `rga`（ripgrep-all）在 PATH 上时下发（`crates/runtime/src/doc_search.rs:165` `rga_available`，装配点在 `crates/cli/src/tool_exec.rs` 的 `ToolExecutor::specs`），用于 zip/tar/docx/pdf/epub 内文本检索。

执行归属：`ask_user` 的实现留在 CLI 层（需真终端），`tools` crate 只持 wire spec；其余经 `execute_tool`。新增工具须同时补 spec、`execute_tool` 分支、`specs()` 装配与权限策略条目。`search_files`/`apply_patch` 的入参 schema 由 schemars 从输入类型派生，其余为手写 `json!`。

并发调度：`crates/cli/src/tool_exec.rs:128` `is_concurrent_safe` 决定哪些工具可批跑——只读类（read/glob/grep/search_files/search_documents/verify_graphics/web_fetch/web_search）并行，写类与交互类（bash/write/edit/apply_patch/generate_image/todo_write/ask_user 及非只读 MCP）严格串行。

### 环境变量

| 变量                                                                | 语义                                                          | 读取处                                        |
|---------------------------------------------------------------------|---------------------------------------------------------------|-----------------------------------------------|
| `ANTHROPIC_AUTH_TOKEN` / `ANTHROPIC_API_KEY` / `ANTHROPIC_BASE_URL` | 环境型 provider 的密钥与基址                                  | `crates/api/src/client.rs:159`、provider 解析 |
| `DEEPSEEK_API_KEY`                                                  | 内置 `deepseek` provider 密钥（默认模型 `deepseek-flash`）  | `crates/provider/src/config.rs:123`           |
| `ZAI_API_KEY` / `ZHIPU_API_KEY` / `MOONSHOT_API_KEY` / `DASHSCOPE_API_KEY` / `OPENAI_API_KEY` | 内置 `zai`（智谱国际）/`zhipu`/`kimi`/`qwen`/`openai` provider 密钥 | `crates/provider/src/config.rs:129-161`       |
| `DEEPSEEK_BASE_URL` / `ZAI_BASE_URL` / `ZHIPU_BASE_URL` / `MOONSHOT_BASE_URL` / `DASHSCOPE_BASE_URL` / `OPENAI_BASE_URL` | 重定向对应内置 provider 的基址（仅内置名生效、空值忽略）；优先级位于显式 config `base_url` 之下、内置默认之上 | `crates/provider/src/config.rs`（`env_base_url_override`） |
| `HEARTFLOW_LOG`                                                     | tracing 过滤，默认 `warn`，仅 stderr                          | `crates/cli/src/main.rs:233`                  |
| `HEARTFLOW_PERMISSION_MODE`                                         | 见权限策略                                                    | `crates/cli/src/permissions.rs:22`            |
| `HEARTFLOW_SHELL`                                                   | 覆盖 bash 工具的 shell                                        | `crates/runtime/src/bash.rs:599`              |
| `HEARTFLOW_PROXY` / `HEARTFLOW_PROXY_MODE` / `HEARTFLOW_NO_PROXY`   | 传输代理：地址 / `direct`\|`global`\|`auto` / 绕过列表，优先级见 `crates/proxy/src/env.rs` | `crates/proxy/src/lib.rs`（`init_global` 于 `crates/cli/src/main.rs` 启动处调用） |
| `HEARTFLOW_AUTO_COMPACT_TOKENS`                                     | 模型窗口 tokens，优先级高于 `[provider] context_window`       | `crates/cli/src/main.rs`（`resolve_context_window`，env 读取在 `env_context_window`） |
| `HEARTFLOW_REPLAY_VERBATIM_TAIL`                                    | 回放时逐字保留的近期 `tool_result` 条数，默认 12              | `crates/cli/src/main.rs:1579`                 |
| `HEARTFLOW_CASSETTE`                                                 | 传输层录制/回放：`record:<path>` / `replay:<path>`（AgentEvent 保真、请求逐字节比对；已录真实夹具与离线回放集成套件在 `crates/provider/tests/fixtures/`——流式路径改动的铁律前置） | `crates/cli/src/main.rs` 装配、`crates/provider/src/cassette.rs` |
| `HEARTFLOW_IMAGE_API_KEY` / `_BASE_URL` / `_MODEL` / `_SIZE`        | 启用并参数化 `generate_image`                                 | `crates/tools/src/image.rs:166`               |
| `HEARTFLOW_COOKIE_JAR`                                              | 指定文件即开启 `web_fetch` 会话 cookie 复用                   | `crates/tools/src/web.rs:253`                 |
| `HEARTFLOW_CONFIG_HOME`                                             | 覆盖用户配置根（默认 `~/.heartflow`）                         | `crates/runtime/src/config.rs:69`             |
| `HEARTFLOW_RESTART_DEPTH`                                           | `/restart` 链式重启深度守卫，勿手工设置                       | `crates/cli/src/main.rs:196`                  |

### 配置键（`version` 当前为 1，`crates/provider/src/config.rs:13`）

`[provider]`：`name`、`protocol`（`anthropic` | `openai`/`openai-compatible`/`openai_compat` | `openai-responses`/`responses`/`openai_responses`）、`base_url`、`api_key_env`、`api_key`（内联明文，导出时永不写出）、`auth_token_env`、`model`、`max_tokens`、`reasoning_effort`、`context_window`（`crates/provider/src/config.rs:123-140`、`:165-181`）。字段全可选，未识别字段仅 debug 记录，坏字段跳过不阻断。缺省模型 `mimo-v2.5-pro`、缺省 `max_tokens` 4096（`crates/provider/src/config.rs:7-8`）。

`[provider]` 采样参数：`temperature`、`top_p`、`top_k`、`frequency_penalty`、`presence_penalty`、`seed`——全部默认省略（=不改服务端默认，请求 JSON 不含这些键），逐项经 `SamplingParams`（`crates/api/src/types.rs`）落到请求；按方言过滤透传：Anthropic 只透传 temperature/top_p/top_k，OpenAI chat 只透传 temperature/top_p/frequency_penalty/presence_penalty/seed（无 top_k），Responses 只透传 temperature/top_p。

`[proxy]`：`mode`（`direct` | `global` | `auto`，默认 `auto`）、`address`（如 `http://127.0.0.1:7890`、`socks5://…`）、`rules`（Clash 风格 `TYPE,VALUE,ACTION` 行数组）、`no_proxy`（绕过列表）；解析归 `crates/proxy`（`ProxyConfig::from_table`），空表折叠为「无意见」。生效链：`[proxy]` config.toml（项目层盖用户层，字段级）> `HEARTFLOW_PROXY*` env > `HTTPS_PROXY→ALL_PROXY→HTTP_PROXY` + `NO_PROXY` > Windows WinINET 注册表（`crates/proxy/src/system.rs`，仅 Windows）> direct。回环/RFC1918/link-local/IPv6 ULA 永不走代理；启动时 1s TCP 探测，死代理降级 direct 并 `tracing::warn`。所有 reqwest 客户端构造点（`api/retry.rs`、`tools/web.rs`、`tools/image.rs`、`mcp/http.rs`）一律 `.no_proxy()` + `hfproxy::resolution()` 闭包，**禁止**裸 `Client::new()`。

`[mcp.servers.NAME]`：`command`、`args`、`env`、`url`、`headers`（值支持 `${VAR}` 展开）、`bearer_token_env`、`read_only`。`url` 与 `command` 二选一，两者皆缺则跳过并告警；`url` 存在即走 Streamable-HTTP/SSE（`crates/cli/src/config.rs:12-29`、`:55-110`）。

`[theme]`：`heading`、`accent`、`muted`、`success`、`error`，可选 `emphasis`、`strong`、`inline_code`、`link`、`quote`；用户层 `~/.heartflow/theme.toml`、项目层 `.heartflow/theme.toml` 逐项覆盖（加载器 `crates/cli/src/theme.rs` 的 `theme_file_paths`）。

`[keymap]`：动作名 → 键串或键串数组（`submit`/`steer_submit`/`interrupt`/`escape`/`toggle_fold`/`scroll_up`/`scroll_down`/`guide`/`queue_panel`/`next_section`/`prev_section`/`new_section`/`help`；`steer_submit` 默认 Ctrl+S——回合运行中把输入注入在飞回合（§11.2 Steer），空闲时等同 `submit`；`queue_panel` 默认 Ctrl+Q——待发队列编辑面板（选择/取出回炉/撤条/重排/改派 lane，§11.1 P-C））；空数组解绑（键回落编辑器），`ctrl`/`alt`/`super` 参与匹配、`shift` 忽略、字符大小写不敏感；同 theme 两层逐动作覆盖（`crates/cli/src/keymap.rs`）。

`[settings]`：`scroll_step`（u16，默认 3）、`tool_inline_lines`（usize，默认 3）、`fold_thinking`（bool，默认 true）、`frame_budget_ms`（u64，默认 80，仅启动时读取）；同 theme 两层逐项覆盖（`crates/cli/src/settings.rs`）。

`~/.heartflow/provider.toml`（`crates/provider/src/load.rs`）是 provider/模型**目录**（已知宇宙的注册表），**不是活动配置**——它从不决定某回合打哪个端点（那由 `config.toml` 经 `resolve_spec`/`materialize` 选定），只服务 `/model` 状态行、补全下拉与 `hf --provider NAME` 的可选清单。三层合并：编译进二进制的国内常用 OpenAI 兼容供应商种子（`default_catalog`，永不落盘）+ 用户可编辑覆盖层 + heartflow 自记层（`hf models` 发现记 `source=discovered`、`/model` 切换记 `source=user`）。表结构 `[providers.KEY]`（`protocol`/`base_url`/`api_key_env`）与 `[[providers.KEY.models]]`（`id`/`context_window`/`price_in`/`price_out`/`note`/`source`/`last_seen`）；坏字段跳过并告警，文件缺失或损坏降级回种子，绝不阻断启动。只有用户/发现层被原子回写（temp+rename）。种子含 `context_window`（错窗会错触发 compact 且有 env/config 覆盖链兜底）但**不含价格**（`price_in`/`price_out` 只能由用户写入：端点随时改价，编译进二进制的陈旧价格会误导成本段；成对价格才显示成本，缺失即降级省略）——这是有意分级，勿「补全」。

`hf config export [SURFACE]`（`config` 默认 / `theme` / `keymap` / `settings` / `provider`）导出该面生效值为可编辑模板，永不落密钥；`provider` 面导出合并后的目录（种子+用户+发现）作为可编辑模板。

配置优先级：CLI 参数（`--provider`/`--model`）> `-c`/`--config` 显式文件 > 项目 `.heartflow/config.toml` > 用户 `~/.heartflow/config.toml` > 内置 provider 表 > 环境变量；同名字段逐项覆盖。`{NAME}_BASE_URL` 基址重定向环境变量插在用户/项目 config 与内置 provider 表之间（显式 config `base_url` 胜出，env 胜出内置默认）。`-c`/`--config` 由 `crates/cli/src/main.rs` 在 `run()` 开头经 `provider::set_config_override`（`OnceLock`，首次写入即固定）录入绝对路径，`crates/provider/src/config.rs` 的 `config_file_paths` 将其拼在用户/项目两层之后作为最高层合并（仅影响 `config.toml` 这一面，不影响 theme/keymap/settings/provider 四面）；CLI 的 `--provider`/`--model` 仍优先于它。`ConfigWatcher`（`crates/cli/src/config.rs`）每回合边界按 mtime 逐面探测 config/theme/keymap/settings/provider 五面并热重载：`changed() -> ChangedSurfaces` 逐面上报，config 重建 runtime、theme 换入进程级调色板、keymap/settings 就地重载、provider 重载模型目录（仅供 `/model` 展示与补全，绝不重建 runtime 或改活动传输）（改 theme 绝不触发 config 重载）。

### 运行时可写路径

| 路径                                             | 角色                                                                                                                                               |
|--------------------------------------------------|----------------------------------------------------------------------------------------------------------------------------------------------------|
| `~/.heartflow/sessions/<id>.json`                | 权威会话快照，simd-json 序列化后 temp+rename 原子覆盖（`crates/runtime/src/session.rs:157`）                                                       |
| `~/.heartflow/sessions/<id>.jsonl`               | 只读的追加段（header 记录其扩展的快照长度），坏段降级回快照（`crates/runtime/src/session.rs:204`）                                                 |
| `~/.heartflow/heartflow.db`                      | SQLite 镜像缓存：WAL、FTS5 trigram、`user_version` 迁移；`append_messages` 增量追加，转录缩短或原地改动时回退全量重写。JSON 恒为权威，库可删库重建 |
| `~/.heartflow/provider.toml`                     | provider/模型**目录**（非活动配置）：用户可编辑覆盖层 + `hf models`/`/model` 自记层，原子 temp+rename 回写，种子编译进二进制不落盘；仅服务 `/model` 展示与补全，绝不选路传输（`crates/provider/src/load.rs`）                       |
| `~/.heartflow/MEMORY.md`、`.heartflow/MEMORY.md` | 跨会话长期记忆，user/project 两层公平夹紧后注入提示词 Memory 段                                                                                    |
| `~/.agent/rules/*.md`、`.agent/rules/`           | 规则全量注入（按名排序，上限 32 个，单个截断 32KB）                                                                                                |
| `~/.agent/skills/*/SKILL.md`、`.agent/skills/`   | 技能仅注入 name/description 元数据（上限 64 个），正文按需读取                                                                                     |
| `.heartflow/plans/`                              | `/plan` 规划期唯一可写目录；`.heartflow/reflections/` 收尾复盘；可选沉淀为 `.agent/skills/<slug>/SKILL.md`                                         |

## 上下文注入纪律

磁盘转录 ≠ 注入视图。构造请求时 `crates/runtime/src/conversation.rs` 的 `build_replay_messages` 把超出 `replay_verbatim_tail`（默认 12）条的旧 `tool_result` 正文折成占位，落盘仍存全文；`tool_use`/`tool_result` 的配对与顺序不可破；`/pin` 标记的消息逐字存活于压缩之后。窗口压缩阈值取半窗（`>50%`，summarize-then-compact）。

## 代码约定

- `unsafe_code = forbid`；可失败路径禁用 `unwrap`/`expect`，用 `Result` + crate 内自定义错误（`ApiError`/`StoreError`/`RuntimeError`/`ConfigError`），不把 `anyhow` 风格泛型下沉到库。
- `Mutex` 取锁必须区分**两种降级**：污染后结果会**变错**的用 `unwrap_or_else(PoisonError::into_inner)` **恢复**——凭据登记/剔除、会话 id 铸造/重绑、镜像写与重写标记、工具入参校验缓存、并发扫描收集器、MCP `Mcp-Session-Id`；`SessionState` 字段互相独立、无跨字段不变量，故恢复可证安全，收口点是 `crates/cli/src/storage.rs::lock_state`。只有降级**更安全**的才保留显式 `Err` 分支并注明原因（`redact_for_save` 退回全量清洗、折叠渲染器输出全文）。**不要写 `if let Ok(guard) = mutex.lock()`**——那会让锁污染静默丢弃工作。
- 工具入参在执行前用 `jsonschema` crate 做完整 JSON-Schema 校验（draft 全能力；空/布尔/编译失败的 schema 一律放行，不误拦合法调用）；转发 provider 前对 MCP schema 做规整（object 补 `properties`、array 补 `items`、单元素 `type` 联合折叠）。
- 全链路 UTF-8：BOM 剥除、非 UTF-8 字节经 `chardetng` 嗅探 + `encoding_rs` 解码遗留码页、CJK 宽度对齐；工具输出 32K 截断。Windows 走 PowerShell（`pwsh` 优先），提交的命令须跨平台可移植。
- 日志走 `tracing` + `HEARTFLOW_LOG` 门控，一律 stderr，不污染渲染 stdout。
- 输出风格：纯文本精简，不用 emoji、分隔线、无谓注释，只注释关键逻辑。
- 传输层与事件流的缺口只有真服务器冒烟能暴露（历史缺陷：SSE `message_stop` 未转发、工具输入拼接损坏）。改流式或工具往返必须跑端到端冒烟。

## 发布流程

三段式 `plan(dry) → publish → windows-zip`，零 Node；发布逻辑集中在 `scripts/release.sh`，CI 与本地共用同一事实源。**推送纪律（2026-10-22 事故铁律）：`release.yml` 挂在 `on: push: branches: [main]`——推 main 即自动 bump 版本 + 发 Release + 回写 bucket manifest，不可撤回；未经用户当次明确指令禁止 `git push`，commit 一律本地。**

- 本地预检（必须先于 push，不得用 Actions 试错）：`bash scripts/release.sh plan`；`RELEASE_TAG=<tag> RELEASE_BUMP=<bump> RELEASE_DRY_RUN=1 bash scripts/release.sh publish`（只读预演，需本地 git-cliff；tag/bump 取 plan 输出——脚本不自动继承）。质量门本地全绿后才 push。
- 版本语义：`feat:` → minor、`fix:` → patch；`!` 或 `BREAKING CHANGE:` 也只进 minor——中间位允许 0..99，只有 99 需要进位时才升 major（`release.sh` 的 plan 统一改写；`cliff.toml` 仍先产 major 供识别）；`chore/docs/test/ci/style/build` 不入正文且 plan job 秒级短路。提交 scope 用 crate 名，如 `feat(tools): ...`。
- crates.io：裸名 `api/runtime/mcp/tools/store/commands` 已被占用，内部 crate 统一挂 `heartflow-` 前缀发布，`[lib] name` 与源码 `use` 保持不变（靠 `[workspace.dependencies]` 的 `package =` 重命名）。认证走仓库 secret `CRATES_IO_TOKEN`；单 crate 失败自动重试（429 退避），"already uploaded" 幂等跳过；版本一次性，同版本不可重发。
- 续发：publish 中途失败时 tag 与 Release 已建，重跑整链会因 "tag 之后无 feat/fix" 判 `released=false` 而短路；改用 `RELEASE_TAG=<tag> RELEASE_BUMP=<bump> bash scripts/release.sh publish`。
- 机器人提交 `chore(release): vX.Y.Z [skip ci]` 自动同步 Cargo.toml/Cargo.lock/CHANGELOG、打 tag、建 Release；勿手工仿写。
- Windows amd64 便携 zip（`hf.exe` 置于包根 + `.sha256` + `SHA256SUMS`）随发布上传；SLSA provenance **不在 release assets 里**——`attest-build-provenance@v4`（release.yml）把它存进仓库 attestations API，用 `gh attestation verify <zip> -R <repo>` 验证（2026-11-21 澄清：此前文档误写为随发布上传的资产）。`bucket/heartflow.json` 的 version/url/hash 由 windows-zip job 按 tag 确定性回写（CI 是唯一写入者，哈希取自本地构建产物）。自托管 bucket 无自动更新机器人，故不配 autoupdate 块，仅留 checkver。
- git-cliff 版本钉在 `.github/actions/install-git-cliff/action.yml`（模板引擎行为随版本变动，升级须显式改并先过本地 dry-run）。所有 action 按 SHA 固定。

## 其他

- **动手前若觉得某处「写法很脏」**：本仓有几类**刻意为之、别去"修"**的写法，理由就地写在代码里——`build.rs` 扫盘找 `rc.exe`、`panic-ok` 标注的 7 处（`api/retry.rs`×1、`runtime/bash.rs`×2、`runtime/redact.rs`×4，见 panic 预算一节）、锁污染恢复与刻意保留显式 `Err` 的收口（见「代码约定」）、只重试 `PermissionDenied` 的原子写、`taskkill /T` 取代 Job Object。本机构建/环境的坑：构建脚本黑名单 `reg.exe`/`wmic.exe`（会挂起等输入）、盘满报 `LNK1108`、`os error 5` 多为瞬时（重试即愈）、同文件批量编辑会静默丢改动（逐次写盘）。原 `hack.md`/`list.md` 清单已删（2fdf341），需要原文时查 git 历史。

- `.gitignore` 忽略 `target/`、`.heartflow/`、`archive/`、`.history/`、`.trae/`，以及本地笔记 `openmemory.md`、`ref.md`、`error.md`。
- 文档源在 `docs/src`（mdBook，输出 `docs/book/` 已忽略）；`scripts/gen-llms.sh` 按 llms.txt v2 从 `docs/src/SUMMARY.md` 生成仓库根 `llms.txt`/`llms-full.txt`，改文档后重跑（本机 PATH 的 `bash` 若非 GNU bash 会缺 `mapfile`，用 Git 的 bash）。GitHub Pages 由 `docs.yml` 发布。
- 许可证 Apache-2.0（`LICENSE`）。
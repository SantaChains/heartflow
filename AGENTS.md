# AGENTS.md

本文件是仓库的 agent 指令文件，面向开发与接口改动，供 AI 理解和修改代码。

heartflow 逐级向上读取 <dir>/AGENTS.md 与 <dir>/AGENTS.local.md。仅当同目录没有 AGENTS.md 时才回退旧名 CLAUDE.md。排他回退避免双注入，依据 crates/runtime/src/prompt.rs:291。

## 定位与硬约束

- crate 名 heartflow，二进制 hf，edition 2021，MSRV 1.95。下限自 2026-11 起来自 windows-registry 0.100 与 std Atomic::try_update，声明在根 Cargo.toml 的 [workspace.package] rust-version。
- 工具链由 rust-toolchain.toml 指向 stable 跟随最新，2026-11 起不再钉版本号，并带 rustfmt 与 clippy。
- 身份不变量：FRONTIER_MODEL_NAME = "heartflow"，位于 crates/runtime/src/prompt.rs:18。系统提示词禁止模型冒充其他厂商身份，改提示词时保留该约束。
- 版本号唯一维护点是根 Cargo.toml 的 [workspace.package]。各 crate 一律用 version.workspace = true。
- 分层边界不可破。api 负责传输，仅依赖 reqwest、serde、tokio。provider 负责协议桥接。runtime 负责会话循环，不感知传输细节。cli 只做装配与交互。runtime 不得引用具体协议类型。

## 依赖拓扑与发布顺序

依赖拓扑如下。

    cli ─→ {provider, runtime, api, tools, mcp, store, commands, proxy}
    provider ─→ {api, runtime, proxy}      tools ─→ {runtime, proxy}
    store ─→ runtime                       commands ─→ runtime
    api ─→ proxy                           mcp ─→ proxy
    runtime / proxy ─→ 无内部依赖

proxy 与 runtime 无内部依赖，api 与 mcp 各依赖 proxy。scripts/release.sh 据此逐个发布，顺序是 heartflow-proxy → heartflow-runtime → heartflow-api → heartflow-provider → heartflow-mcp → heartflow-tools → heartflow-store → heartflow-commands → heartflow。

## 构建与质量门

    cargo build --release
    cargo run -p heartflow
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings -A clippy::pedantic
    cargo test --workspace

cargo build --release 产出 target/release/hf(.exe)。cargo run -p heartflow 直接进 REPL。单测写法是 cargo test -p <crate> <name>。重点测试文件是 crates/store/tests/io_correctness.rs。

clippy::all 零告警是硬门。pedantic 已降为提示，存量基线约 27 处，效率优先，不强求清零。

冒烟命令有三条：cargo run -p heartflow -- --help，cargo run -p heartflow -- doctor，cargo run -p heartflow -- system-prompt。后两者是子命令，写成 --doctor 或 --system-prompt 会被参数解析器判为 usage error 并以 exit 2 退出。

### panic 预算棘轮

提交前手动运行 python3 scripts/check_panic_budget.py。参数 --list 逐个列出分类，--update 刷新基线。统计范围是 crates/*/src/**/*.rs 的生产行，剔除 #[cfg(test)] 项、测试文件、注释与字符串内容。

基线在 scripts/panic_budget.json，该文件在本机且不入库，见下文。debt 只许变小。新增文件带 panic 一律失败。

刻意保留的 panic 指找不到同样清晰且局部的非 panic 写法。这类 panic 必须在命中行的行尾或紧邻上一行标注 // panic-ok: <理由 ≥8 字符>，否则计为新增债。不要为了让门禁变绿而标注。

存量债已清零，debt=0。合理 hack 有 7 处，justified=7：api/retry.rs 1 处，runtime/bash.rs 2 处，runtime/redact.rs 4 处。这些数字由脚本随时报告。基线是本机的，不是跨机器常量。真的清理掉存量债之后再跑 --update。

脚本识别的模式是 panic!、todo!、unimplemented!、unreachable!、.expect(、.unwrap(、.expect_err(、.unwrap_err(。后三种在 2026-09-22 补入。unreachable! 就是 panic 宏。unwrap_err 与 expect_err 在 Ok 分支 panic，与名字给人的直觉相反。补入时生产命中为 0，只为接住未来第一个。

刻意不含 assert!。生产里的 assert! 是强制不变量的表达，本仓数百处几乎全在 #[cfg(test)]，计进去只会淹没信号。

基线是本机棘轮，刻意不入库。scripts/panic_budget.json 在 .gitignore:33 里，约束的是这台机器上不许比上次更差，不是源码树的属性，所以跑不进 CI，新克隆也没有基线。

脚本区分两种没有可用基线的状态。基线缺失指新机器、首次运行或刚手工删掉，属正常状态，脚本采纳当前树为新起点，打印采纳明细后 exit 0。基线损坏指无法解析或结构不对，属真错误，exit 1 拒绝猜测，因为静默覆盖会把数据丢失藏起来。

这与 scripts/bench-gate.sh 的约定同向：两者都是机器本地量测，从不提交，不是相反项。唯一不变的纪律是不要为了让门禁变绿而 --update。--update 会逐条打印这次赦免了哪些回归，但打印出来不等于获准。

### 第三方代码归属

任何衍生或移植自外部项目的代码，包括脚本、片段、算法，须在根 NOTICE 追加版权声明与许可证全文，并在 README.md 的致谢与第三方代码节点名来源。

当前唯一项是 scripts/check_panic_budget.py，衍生自 MIT 许可的 jcode，Copyright (c) 2025 Jeremy Huang。archive/ 已在 .gitignore 中，不随仓库分发，所以归属信息不能只写在存档里。

### CI

CI 有三条链。release.yml 负责发版。docs.yml 负责文档站，仅当 docs/** 或 scripts/gen-llms.sh 变动时触发。ci.yml 是 fmt、clippy、test 质量门，只在 pull_request 上跑（paths-ignore：docs/**、**/*.md、llms*.txt 纯文档 PR 跳过——质量门对 markdown 无输入；依赖类 PR 照跑），不接任何 secrets，不阻断写权限；test 步注入占位 ANTHROPIC_API_KEY 让离线 wire 测试的客户端构造通过（2026-12-10 事故补丁），ACP harness 测试一律用 `seeded_profile_selection` 钉编译内置目录 seed——ambient `resolve_selection` 会让三选择器断言在无配置跑机上塌成 `["web"]`（2026-12-11 事故根因）。stale.yml 每周一跑（2026-12-13 自每日降频）。ci.yml.bak 是旧形态备份，GitHub 不识别 .bak 后缀。

本仓库无每 push 质量门，作者自推不烧 Actions 额度，质量门在本地跑。外部 PR 会过 ci.yml——dependabot PR 是套件在 Linux 上的唯一执行点，main 自身零 CI 覆盖，PR 红不等于依赖坏，先查是否暴露了非密封测试。Actions 不跑发布以外的代码检查。

## 接口面

改动下列任一公共契约时，须同步 README、docs/src、根目录 llms.txt 与 llms-full.txt（运行 bash scripts/gen-llms.sh）、bucket/heartflow.json 的 notes、.devin/wiki.json。

### CLI

定义在 crates/cli/src/shell.rs 的 Cli 与 Command，Phase 1 从 main.rs 拆出。

全局参数：--provider NAME，--model MODEL，--version（-v，-V 为可见短别名，内建版本 flag 已禁用），--resume[=PATH]（require_equals，裸形式进选择器），--run CMD（requires = "resume"），-c/--config PATH（最高优先级文件层，见配置键节末尾的优先级说明）。

子命令如下。

    chat
    prompt [TEXT...] [-q|--quiet] [--json] [--jsonl]
    search <QUERY...> [--limit N=20] [--json]
    acp
    system-prompt [--cwd PATH] [--date YYYY-MM-DD]
    capabilities
    config export [SURFACE=config|theme|keymap|settings|provider] [--output FILE]
    config import FILE
    doctor [--fix] [--ai]
    init [--force]
    models [--balance]

--provider 与 --model 是全局 flag，须置于子命令之前，例如 hf --provider deepseek models。

交互契约：无参数或 hf chat 进 REPL，这是唯一可弹确认的模式。子命令永不阻塞等人。退出码 0 成功，1 为运行时与 provider 错误，2 为用法错误。

ACP 与 JSONL（roadmap §20 P1+P2，2026-11-30 落地）：`hf acp` 服务一条 ACP v1 stdio 连接（唯一新依赖 agent-client-protocol 5.7.x，stdio feature）。架构是双世界桥接——hf 的回合 future 非 Send（runtime 携带 Cell），SDK handler 必须 Send，两界经通道相接：handler 收发命令给专职 hf 线程（current-thread runtime，持有全部会话 runtime），连接侧 with_spawned 转发任务把 hf 事件转为 outbound `session/update` 通知与 `session/request_permission` 请求。`session/cancel` 是通知，prompt 回答经 spawned task 发出（不阻塞 dispatch 循环）。权限走 `acp` 模式（permissions.rs 新策略臂）：读安全工具放行，一切会动的工具（bash/写/补丁/网络/图）发权限请求由客户端裁决，永不默认 full；/mode 三档经 session/set_mode 映射。request_permission 发四选项（allow once / allow always / reject once / reject always）——「Allow always」按**工具 kind**（execute/edit/fetch/other，permission_kind_key 手写映射防 SDK 改名）记入会话级 PermissionMemory，命中后同类工具本会话不再打扰客户端；记忆只活在本连接进程，`hf acp` 重启即清零，无持久化。session/new 后发 `available_commands_update` 宣布 ACP 可执行命令白名单（slash.rs ACP_COMMANDS：无状态/磁盘态子集，描述与参数提示取自 editor::COMMANDS）；`/` 前缀的 prompt 在宿主分流到该子集，handler 的 println 输出经 slash.rs 的 thread_local Capture 转发为 reply chunk，永不转模型；白名单外命令如实回「needs the blocking REPL」——命令不进权限判定、REPL 深状态命令（/plan /open /queue 等）不在列。session/new 与 session/load 响应声明三组 configOptions 选择器（model_config=模型列表（catalog 当前 provider）、thought_level=effort 五档、web 三态），客户端原生 UI 切换；`session/set_config_option` 应用为**会话级**值——model/effort 重建会话 runtime（transcript 与 session id 保留），web 翻 tool_exec 原子量，永不写 provider.toml/config.toml（持久化仍走终端 /model）。SDK feature `unstable_session_options`（schema 1.23.1 起）。`hf prompt --jsonl`（§20 P2）逐行输出：首行 session，随后 text_delta/thinking_delta/tool_use/tool_result/usage/notice 事件带单调 seq，末行 done 或 error（Truncated §24 映射 stop_reason=max_tokens；done 另带 stop 字段，KI-015：completed/step_budget/token_budget，说明是哪个限制结束回合）；stdout 纯 JSONL，诊断走 stderr。ACP 与 JSONL 的事件语义单源在 crates/cli/src/acp/map.rs（semantic()），两表面禁止各自维护映射。实现面 crates/cli/src/acp/mod.rs。

### 权限策略

定义在 crates/cli/src/permissions.rs:21 的 default_permission_mode 与 :44 的 permission_policy_for_mode。

默认模式由 HEARTFLOW_PERMISSION_MODE 决定；未设时交互式为 workspace-write，非交互为 full。

/mode 认六值：read-only、workspace-write、full（auto 归一为 full）、plan、spec、loop。

plan 是硬门禁，只允许写 .heartflow/plans/*.md。spec 只允许写 .heartflow/specs/ 下的 Markdown，研究先行、不实现：/mode spec 走策略级门禁，越界写入转人工确认；/spec 引导流程的回合另装 SpecPrompter，硬拒越界写入。loop 等于 full 加 autopilot 自主续跑。

read-only、plan、spec 三档把 McpToolset::read_only_tool_names 并入 Allow，使远程只读 MCP 可用。session_search 与 session_read 是只读工具，在 read-only、plan、spec、acp 四个 Deny 默认档里都显式 Allow，否则会落到 Deny 默认值，模型在受限模式下无法回溯。

permission_policy_for_mode_in（permissions.rs:58）的归一化白名单覆盖 read-only、workspace-write、full、auto、plan、spec、loop、acp 八值（KI-007 已修，535fb0e），spec 与 loop 下发各自的硬门禁/full 策略；归一化与 base match 的取值集合一致性由 permissions.rs 的 invariant 测试钉住。

### REPL

REPL 循环在 crates/cli/src/main.rs，slash 分发在 crates/cli/src/slash.rs。

回合 dock（§35 P0 + §39 v2，crates/cli/src/dock.rs）：真机 TTY 上回合不再独占终端——四行内嵌视口（空行间隔/横线+状态行/输入行/提示行，`DockLayout` 按 settings 旋钮收缩为 2–4 行）钉在底部；回合输出经 **DECSTBM 滚动区域**插入 dock 上方的历史区（codex insert_history 机制，csi() 裸序列），dock 行从机制上不可写——v1 的锚点自愈逐行写已返工废除（同位覆盖 bug：块首行即标题被删）。`turn.rs` 的 Sink Plain/Dock 双投影，print 点全收敛。thinking 计数：dock 隐藏 raw 思考流（fold_thinking 的默认姿态），状态行显示 thinking 字符量（`add_thinking` 千位节流重绘）。回合内 Enter 入队（loop 顶 `deliver_queued_injection` 逐条投递）、Ctrl+S steer（SteerMailbox，未消费的回合后降级入队）、键位走 keymap 可重绑、Ctrl+C 恒中断；`/` 开头的行被截留进 `captured`，回合后进 `held_backlog`（FIFO，loop 顶每迭代出队一条）重走完整 dispatch，命令永不进提示队列，且先于 autopilot 的下一回合。权限提示（DockedPrompter）与 ask_user（interact.rs 经 ACTIVE_DOCK 槽位）各自挂起 dock（停读键线程、退 raw、抹视口）再恢复。管道与测试自动回落 plain 路径（dock_available 双流 TTY 才启用）；dock 建立失败也回落 plain；`[settings] dock_enabled=false` 同样回落（dock_hints/dock_status 收行，走 settings.toml 两层覆盖与热重载）。11 处 `run_turn_interactive` 调用点显式传 `DockEnv`（model/jobs/captured 三槽）。折叠（Ctrl+O/工具组 Disclosure）是 §39 留位设计，沿 §32 合流，未实现。TUI 会话链投影（§46，fold.rs Item）：用户提交是 tinted 块（theme user_bg 底色+markdown 管线+❯ gutter，多行保真，永不折叠），thinking 折叠行带首句 gist（40 cell CJK 安全截断）与流式墙钟时长，工具折叠行带调用语义摘要（tool_summary 按 name 取字段：bash 命令/read 路径/grep pattern/web url，60 cell）与 keep:end 尾 3 行预览（hint 计数隐藏行数）；running 态由状态行承担（render.rs 的 running banner 同带摘要），同类计数折叠留位未做。

可用命令如下。

    /help /status /model [NAME] /provider [NAME] [MODEL] /models
    /bootstrap <provider> [MODEL] [--reorganize] /mode [NAME]
    /web on|off|local /effort none|low|medium|high|max /summary off|brief|detailed
    /plan [GOAL|approve|end|status] /spec [GOAL|approve [PATH]|end|status|list]
    /schedule /mission /compact /pin /focus /save /clear
    /sessions [FILTER] /open N|TOPIC /remember T /search Q /mcp /expand [ID]
    /checkpoints /restore N [--purge]
    /queue [send [--lane]|lane|edit|remove|move|relane|merge|pop|clear]
    /guide [TASK|draft T|queue T] /jobs [spawn [--write]|stop|log]
    /init /restart /exit

/quit 是 /exit 的别名。!CMD 前缀不经模型直接执行。

REPL 启动行与 /status 列出本会话注入的约束资产与来源层（§42 可观测性）。runtime 每次构建把注入面捕获为 SessionState.workspace_brief（纯内存，不入 snapshot），两个呈现面共享同一投影：`context injected: agents N · rules N · skills N · memory … · git repo|cwd-subtree|none` 摘要 + 逐文件路径·字节·inline/index 投影缩进明细。清单按 [workspace] scope 投影——cwd 档不列祖先文件并尾加 `instruction=cwd` 标签（偏离默认才显示）；git 段只描述注入快照口径，与漂移检测刻意保持的全仓口径是两本账。纯观测，永不进权限判定（§27 P4 不变量不受扰）。

/focus 切换聚焦模式，隐藏 mascot 伴侣，把输入区收窄为最小 chrome。

/mode 六值含 plan（写门禁至 .heartflow/plans，省 token 提示段）、spec（写门禁至 .heartflow/specs，先搜后设计不实现）、loop（full 加自主驱动提示段）。

/web 三态过滤 web 工具面，local 保留 doc_search。/effort 贯通 reasoning_effort，none 表示关思考，并持久化到用户 config.toml。env 型 selection 无此旋钮，不写，防止抹掉手写值。模式段经 set_turn_context 逐回合注入。

/summary 三态（§26 P2）贯通 config.toml `[summary] mode`，默认 brief。brief 由 runtime 从回合事件确定性生成（目标/改动文件/跑过的命令与结果/未完成项/下一步），先打印给人看再落进 Session 快照，不写 AGENTS/MEMORY。恢复会话时最近 ≤5 条注入一次 "Recent work (already done, do not redo)"，live 回合与 /effort 重建不重复注入。detailed 当前等同 brief（模型润色未落地，命令会明说）。

/spec <GOAL> 镜像 /plan：预留 .heartflow/specs/ 路径，进入研究先行回合，再给三选确认 overlay（立即执行、取消、添加修改）。取消后可用 /spec approve <path> 再执行。

loop 模式回合后由 autopilot（crates/cli/src/autopilot.rs）自动续跑。单一 active mission 的判据未满足即自动进入下一回合。连续 3 次失败经 mark_blocked 翻为 Blocked 停机。Ctrl+C、完成、软上限 64 回合均停。

/model 无参时打印当前真实传输身份。字段包括 provider（目录键，未命中则 custom）、protocol、base_url、model、key from（凭据来源，见 §12 P-A，只报来源永不打印值）、known models（目录中该 provider 的模型）。这取代旧的写死 DeepSeek 清单，使传输失败一眼可辨协议而非误读厂商。env-anthropic 路径显示 provider: anthropic (env)。来源字段让 config 层端点加 builtin 层 key 环境变量的交叉配对直接可见。

/model NAME 切换成功后把该模型记入 ~/.heartflow/provider.toml，source=user。同时把切换写回用户层 config.toml 的 [provider]，由 provider::persist_selection 以 toml_edit 注释保留式写入。只动 name 与 model 两键。跨 provider 切换时额外移除绑定五键 base_url、api_key、api_key_env、protocol、context_window，因为它们描述旧传输，残留会让新 provider 打错端点、方言或预算，有 401 实测教训。同 provider 的 /model 切换不触碰这些键，自建端点安全。项目层 config.toml 残留由 /provider 切换后的 base_url 偏差警告提示，不自动改写。

/provider NAME [MODEL] 同样持久化，跨启动生效。项目层 config.toml 带 [provider] 覆盖时打印提示。

REPL 补全不止命令名。/model 、/mode 、/open 后跟空格按命令弹出参数候选表格，分别是目录中当前 provider 的模型、权限三档、会话序号。↑/↓ 选择，Tab 或 Enter 只补全当前参数位，Esc 取消高亮。

/sessions [FILTER] 列出已存会话，每行以开场消息主题打头，FILTER 大小写不敏感匹配主题。/open N|TOPIC 按序号跳回，或按开场消息主题匹配，唯一命中直接打开，多个命中列出编号。

回合遥测与终端标记属于接口面的一部分。

回合末 usage 行由以下段构成。ctx 段是 10 格 ▮▯ 进度条，对窗口取比例并给出余量。占用口径是最后一次请求的计费输入，含缓存三项，属事后真相。auto-compact 的 estimated-tokens 用半窗阈值，属事前估计。两者并存，是双口径，两数分叉是设计而非 bug，文档需保留这个说明。in/out/cache 段给出命中；provider 在输出上限截断该回合时（§24，`hit_output_ceiling` 分类）out 段变 `out N/上限`（plain 与 TUI 同规则，TUI 上限来自 selection）。session 段给出累计。成本估算仅在 price_in 与 price_out 成对时追加，显示 req/session；req 是最近一次请求，工具循环一回合发多个请求，故标签不是 turn。默认全价口径（缓存三项也按 price_in 计）；catalog 配了 price_cache_read / price_cache_write 后按三项拆分（未缓存×price_in + 缓存读×price_cache_read + 缓存写×price_cache_write），只配一边时另一边回落 price_in——默认回落保证未配置时与旧全价估算逐字节一致。

各段由 config.toml [status] 五开关控制：context_bar、cache_hit、cost、session_total、icons。icons 开启后段标签换 glyph（↓ 代 in、↑ 代 out、↻ 代 cache、Σ 代 session，进度条去 ctx 字样），默认关（字面标签）。热重载生效。

终端侧发 OSC 133。A 是提示符，B 与 C 是提交，D 是回合结束。B 提交、D 提交，一次提交恰一次 D，由 REPL 循环按 TurnOutcome.ok 发送，turn.rs 不发 D。

kitty 键盘协议使用 flag 1 裸 CSI（CSI >1u / <u），仅 unix。crossterm 的 Windows 事件源不解码 CSI u 输入，WT 会把编码序列透传成字面字符，实测导致 Ctrl 与 Esc 全部变成乱码文本。Windows 的 console records 本就带 SHIFT，Shift+Enter 无需协议。unix 走 editor.rs 的 best-effort csi() writer，unix 上不支持 kitty 的终端静默忽略。

### 刻意写法（勿修正）

- crates/cli/src/slash.rs 顶部 use crate::*; 与 main.rs 的 pub(crate) use slash::*; 互为 crate 根桥接。slash 拆峰刻意让 54 个 handler 复用根装配域，免逐名列导入百余个根项。已知代价是本地项静默遮蔽 glob 名而无编译错。同模式的还有 main.rs 的逐模块 wildcard 转发，属 Phase 1 thinning 系列。
- usage_line 测试留在 main.rs 的 mod tests，定义已迁 turn.rs。本仓惯例是测试留原处而非随定义走，勿为整齐而迁移。
- parse_duckduckgo 与 decode_ddg_redirect 连同测试留在 web.rs，search 模块反向引用它们与 html_to_text 等纯函数。同一个「测试留原处」约定。
- editor.rs 的 osc133() 与 csi() 裸写转义是统一的控制序列出口，best-effort。crossterm 0.29 无 push/pop helper，OSC 133 全部标记与 kitty 协议进出都走它。勿换回一次性 write!。kitty 协议仅 unix，原因是 Windows 事件源不解码 CSI u，会透传成乱码文本。

### 原生工具

定义在 crates/tools/src/lib.rs:143 的 mvp_tool_specs 注册与 :436 的 execute_tool 分发。

固定注册：bash、read_file、write_file、edit_file、glob_search、grep_search、search_files（nucleo 模糊路径检索）、apply_patch（先全量校验后写入的事务式多文件编辑）、memory_append、memory_replace、memory_delete（§33，Prompt 门控的写工具）、todo_write（crates/tools/src/todo.rs:158）、ask_user、session_search、session_read（§18 S1，只读回溯）、verify_graphics、web_fetch、web_search、generate_image。

条件注册：search_documents，仅当外部 rga（ripgrep-all）在 PATH 上时下发。用途是 zip、tar、docx、pdf、epub 内文本检索。判定在 crates/runtime/src/doc_search.rs:165 的 rga_available，装配点在 crates/cli/src/tool_exec.rs 的 ToolExecutor::specs。

执行归属：ask_user 的实现留在 CLI 层，因为需要真终端，tools crate 只持 wire spec。session_search 与 session_read 同理留在 CLI 层（crates/cli/src/session_tools.rs），因为历史库与压缩归档归 CLI 所有。其余经 execute_tool。新增工具须同时补 spec、execute_tool 分发、specs() 装配与权限策略条目。search_files 与 apply_patch 的入参 schema 由 schemars 从输入类型派生，其余为手写 json!。

会话回溯（§18 S1）：session_search(query, limit ≤ 50, session_id?) 与 session_read(session_id?, source = live|archive, offset, limit ≤ 100, compact?) 只读。两个数据面，缺一不可：历史库镜像只保留会话的现行转录，压缩缩短转录后镜像被整体重写；压缩归档保留被压掉的消息。所以 live 的位置与检索命中沿用历史库的消息序号，archive 的位置是归档内的先后序号，两套序号不互通。session_read 省略 session_id 时读当前会话，id 取自 SessionState 且不铸造；从会话树外恢复的快照，其归档根随快照位置走，默认根下的同名目录不再扫描。历史库按次以只读句柄打开（同 hf search），库里没有该会话时回退到权威快照文件。输出有预算，超限在结果里明说而不静默截断：检索 6000 字符、读取 12000 字符（单条正文 1200，compact 模式 200）、归档扫描 32MB 封顶。session_id 必须是单一路径分量，拒绝两种分隔符，防目录穿越。工具描述只写做什么，不暴露存储布局（§18 接口边界原则）。

并发调度：crates/cli/src/tool_exec.rs:354 的 is_concurrent_safe 决定哪些工具可批跑。只读类并行，包括 read、glob、grep、search_files、search_documents、session_search、session_read、verify_graphics、web_fetch、web_search。写类与交互类严格串行，包括 bash、write、edit、apply_patch、generate_image、todo_write、ask_user 及非只读 MCP。

web_search 是多引擎。crates/tools/src/search.rs 扇出与装配，search/normalize.rs 是去重键，search/fuse.rs 是 RRF（k=60），search/health.rs 是每引擎闸门，search/engines.rs 是 ddg、bing、hn（Hacker News 官方 Algolia API，§48）与可选 searxng:<实例地址>，清单读 HEARTFLOW_SEARCH_ENGINES。闸门保证每引擎并发 1、间隔不低于 120ms，失败进冷却：普通失败 30s 起逐次翻倍封顶 10min，403/429 为 5min 起，成功清零。聚合按引擎配置序而非完成序，结果与线程完成顺序无关。去重键去掉跟踪参数（utm_* 前缀与 fbclid 等十个）、fragment、尾斜杠与 index.html|htm|php，折叠 locale 前缀（ISO 639-1 锚定，/go 不算）；保留 scheme、path 与 query 大小写，http 与 https 不合并。locale 只在带前缀与不带前缀之间、或同 locale 不同写法之间合并，不同语言是两份文档。同引擎重复出现只按最好名次计一票，rank 只对 URL 可解析的结果递增。回给模型的 URL 是引擎原拼写去掉跟踪参数与 fragment，路径与 locale 不动。searxng 实例地址是运维配置，不走 ensure_public，局域网实例可用。报告字段是 provider（应答引擎，+ 连接）、hits[].engines 与 ranks、failed（失败或冷却中或答非所问）、excluded（KI-009 站点策略剔除，条目→唯一 URL 数）、char_budget、truncated。站点策略表在 crates/tools/src/site_policy.rs（种子 7 条：zhihu/mp.weixin.qq.com/xiaohongshu/weibo/linkedin=Wall，douyin=Shell，toutiao=Wall；匹配「等于条目或以 .条目 结尾」，HEARTFLOW_WEB_BLOCKED_SITES 只增）：搜索在融合前剔除（名次只对存活者递增），抓取在解析后、SSRF 与缓存前拒绝。相关性护栏（KI-011）：查询词项按空白切分小写，拉丁取前 5 字母前缀、CJK 整串子串，引擎命中率 ≤1/2 判离题，有对题同伴时离题引擎不进融合进 failed（不进冷却），全部离题照给并 note 置顶；零结果引擎不判离题。Bing 请求带 Accept-Language（随查询脚本）、mkt 与 setlang（随查询脚本，§48——mkt 是 Bing 官方主 locale 信号，缺它时 CN 出口 302 到 cn.bing.com 把英文查询锁进中文索引）与 adlt=moderate、不带 count；重定向落到 cn.bing.com 且查询非 CJK 时带 ensearch=1 重试一次；ck/a?u=a1<base64url> 追踪链接解包（www/cn）。web_search 工具带 freshness 参数（day/week/month/year，§48）：只有服务端时间过滤的引擎生效（searxng time_range、hn numericFilters created_at_i 下限），HTML SERP（ddg/bing）无视它；未知词丢弃。事实核验与时效查询优先结构化引擎（hn/站点适配器）或 web_fetch 官方源——CN 出口下 HTML SERP 是粗筛不是事实源。离线测试是 cargo test -p heartflow-tools search::，真机冒烟是 cargo test -p heartflow-tools --lib live_search -- --ignored --nocapture，HF_LIVE_QUERY 与 HF_LIVE_MAX 换查询词与条数。

### 环境变量

| 变量 | 语义 | 读取处 |
| --- | --- | --- |
| ANTHROPIC_AUTH_TOKEN / ANTHROPIC_API_KEY / ANTHROPIC_BASE_URL | 环境型 provider 的密钥与基址 | crates/api/src/client.rs:159、provider 解析 |
| DEEPSEEK_API_KEY | 内置 deepseek provider 密钥，默认模型 deepseek-flash | crates/provider/src/config.rs:123 |
| ZAI_API_KEY / ZHIPU_API_KEY / MOONSHOT_API_KEY / DASHSCOPE_API_KEY / OPENAI_API_KEY | 内置 zai（智谱国际）、zhipu、kimi、qwen、openai provider 密钥 | crates/provider/src/config.rs:129-161 |
| DEEPSEEK_BASE_URL / ZAI_BASE_URL / ZHIPU_BASE_URL / MOONSHOT_BASE_URL / DASHSCOPE_BASE_URL / OPENAI_BASE_URL | 重定向对应内置 provider 的基址，仅内置名生效、空值忽略。优先级在显式 config base_url 之下、内置默认之上 | crates/provider/src/config.rs 的 env_base_url_override |
| HEARTFLOW_LOG | tracing 过滤，默认 warn，仅 stderr | crates/cli/src/main.rs:233 |
| HEARTFLOW_PERMISSION_MODE | 见权限策略 | crates/cli/src/permissions.rs:22 |
| HEARTFLOW_SHELL | 覆盖 bash 工具的 shell | crates/runtime/src/bash.rs:599 |
| HEARTFLOW_PROXY / HEARTFLOW_PROXY_MODE / HEARTFLOW_NO_PROXY | 传输代理：地址、direct|global|auto、绕过列表。优先级见 crates/proxy/src/env.rs | crates/proxy/src/lib.rs，init_global 于 crates/cli/src/main.rs 启动处调用 |
| HEARTFLOW_AUTO_COMPACT_TOKENS | 模型窗口 tokens，优先级高于 [provider] context_window | crates/cli/src/main.rs 的 resolve_context_window，env 读取在 env_context_window |
| HEARTFLOW_MAX_ITERATIONS | 每回合步数预算，优先级高于 [turn] max_iterations，未设或 0 回落配置 | crates/cli/src/main.rs 的 resolve_max_iterations，env 读取在 env_max_iterations |
| HEARTFLOW_WEB_BLOCKED_SITES | 站点策略表追加项，逗号分隔主机名只增不减，非法条目进搜索 note | crates/tools/src/site_policy.rs 的 env_entries |
| HEARTFLOW_REPLAY_VERBATIM_TAIL | 回放时逐字保留的近期 tool_result 条数，默认 12 | crates/cli/src/main.rs:1579 |
| HEARTFLOW_CASSETTE | 传输层录制与回放：record:<path> 或 replay:<path>。AgentEvent 保真，请求逐字节比对。已录真实夹具与离线回放集成套件在 crates/provider/tests/fixtures/。这是流式路径改动的铁律前置 | crates/cli/src/main.rs 装配、crates/provider/src/cassette.rs |
| HEARTFLOW_IMAGE_API_KEY / _BASE_URL / _MODEL / _SIZE | 启用并参数化 generate_image | crates/tools/src/image.rs:166 |
| HEARTFLOW_COOKIE_JAR | 指定文件即开启 web_fetch 会话 cookie 复用 | crates/tools/src/web.rs:303 |
| HEARTFLOW_SEARCH_ENGINES | web_search 的引擎清单，逗号分隔：ddg（别名 duckduckgo）、bing、hn（别名 hackernews）、searxng:<实例地址>、wikipedia:<lang> 与站点适配器（arxiv/github/crossref/wayback）。未设或留空为 ddg,bing；不可用条目在结果 note 点名，全部不可用时回落默认 | crates/tools/src/search/engines.rs 的 configured |
| HEARTFLOW_CONFIG_HOME | 覆盖用户配置根，默认 ~/.heartflow | crates/runtime/src/config.rs:69 |
| HEARTFLOW_RESTART_DEPTH | /restart 链式重启深度守卫，勿手工设置 | crates/cli/src/main.rs:196 |

### 配置键

配置文件 version 当前为 1，定义在 crates/provider/src/config.rs:13。

[provider] 字段：name、protocol（anthropic、openai/openai-compatible/openai_compat、openai-responses/responses/openai_responses）、base_url、api_key_env、api_key（内联明文，导出时永不写出）、auth_token_env、model、max_tokens、reasoning_effort、context_window。定义在 crates/provider/src/config.rs:123-140 与 :165-181。字段全可选，未识别字段仅 debug 记录，坏字段跳过不阻断。缺省模型 mimo-v2.5-pro，缺省 max_tokens 8192（§24 P3 自 4096 提起——真机会话在 4096 恰好截断 tool_use 参数报废整回合；按量计费下天花板不影响实际计费）。provider.toml 目录的 [[providers.X.models]] 可配 max_output_tokens（CatalogModel 字段，§24 P3）：某模型的真实输出上限，命中时胜过 config 层 max_tokens（catalog 描述模型，config 描述账户默认）；覆盖点在 crates/cli/src/main.rs 的 apply_catalog_output_ceiling（resolve_selection 内，全宿主共用），usage 行的 out N/上限随之同口径。

[provider] 采样参数：temperature、top_p、top_k、frequency_penalty、presence_penalty、seed。全部默认省略，即不改服务端默认，请求 JSON 不含这些键。逐项经 SamplingParams（crates/api/src/types.rs）落到请求。按方言过滤透传：Anthropic 只透传 temperature、top_p、top_k；OpenAI chat 只透传 temperature、top_p、frequency_penalty、presence_penalty、seed，无 top_k；Responses 只透传 temperature、top_p。

[summary] 字段：mode（off、brief、detailed，默认 brief），逐层合并，坏值跳过。/summary 经 provider::persist_summary_mode 以 toml_edit 写回用户层，/effort 式的 config 热重载下回合生效。定义在 crates/provider/src/config.rs 的 SummaryConfig 与 TurnSummaryMode。与 runtime 的 compact::SummaryMode（Deterministic/Model，压缩摘要来源，env 控制）是两个东西，勿混。

[turn] 字段：max_iterations（每回合步数预算，内置默认 64；0 与负数视为未设）。解析与合并同 [summary] 的纪律，定义在 crates/provider/src/config.rs 的 TurnConfig。KI-015：剩余 ≤8 步起每请求系统提示追加独立一块收尾预警（独立块保 prompt cache 前缀），上限命中后 wrap_up_after_step_budget 发一次不带工具的收尾请求（只有 Ctrl+C 传播），TurnSummary.stop 带类型（TurnStop），REPL/TUI 醒目停止状态，JSONL done 带 stop 字段，回合摘要 next 带 [stopped by the step budget…] 标记；token 预算截停不加收尾。解析点 build_runtime_with_mcp 四宿主共用。

[journal] 字段（§41，工程日志，全部默认关）：enabled（默认 false——整个特性 opt-in，关时零写入零注入）、dir（默认 .heartflow/journal）、max_bytes_per_day（默认 65536，单 UTC 日字节上限，超限跳过不截断）、inject_today_head（默认 false，开启才把当日尾部 ≤8 条/1.5KB 注入回合上下文）。日结文件 = # UTC 日期 标题 + - HH:MM:SS bullet（回合摘要 goal/changed/next，next 自带 KI-015 截停标记；时间戳去重防重放）；best-effort——journal 写失败绝不影响回合。骨架只覆盖 REPL/TUI 宿主（DiskSaver 拒点）与 REPL start/exit 事件；ACP/prompt 宿主与晋升信号源待后续批次。实现面 crates/cli/src/journal.rs。

[workspace] 字段（§42 P0）：git_status_scope（repo 默认 / cwd_subtree，后者给 git status 加 `-- .` pathspec 只看启动目录子树）、instruction_scope（git_root 默认 / cwd，后者祖先链截断为本层）。全可选缺省零变化，非法值 warn+skip，两层逐字段覆盖，随 config 热重载生效。漂移检测刻意保持全仓口径，不随本表收紧。解析在 crates/provider/src/config.rs 的 WorkspaceConfig，映射点在 crates/cli/src/main.rs 的 workspace_scope_params。

[memory.promotion] 字段（§40 P2 后半，记忆晋升管线，默认关）：enabled（默认 false——关时零提议零路由）、min_repeats（默认 3，摘要重复与热文件共用的重复阈值，0 视为未设）、window_turns（默认 20，重复扫描只看最近 N 条回合摘要）、per_turn_proposals（默认 1，单回合候选封顶，§27 提醒组 2 条封顶仍在外层兜底）、mode（notice 默认——提醒指向操作者 /remember；agent——提醒指示模型走 memory_append，Prompt 门仍在）。管线只提议永不写盘：三个信号源全是纯函数、全部来自既有账本——plan_pitfalls（plan/spec 收尾 SKIPPED 笔记，收编 record_pitfalls 特例：enabled 时改走管线挂 promotion_pending，关闭时保留原静默写逐字节不变）、read_ledger_hot（ReadLedger 同窗重读超阈值的文件，经 SessionState 共享 Arc）、summary_repeats（turn_summaries 跨回合重复目标，相似度复用 store memory_candidates FTS5 trigram，查询经 runtime 新导出的 query_keywords 过停用词——防「the/why」把所有目标连成一簇）。候选带冷却账本（SessionState.promotion_proposed，键与重复计数解耦防 3x→4x 重扰），写入永远过既有审批（§33 Prompt 门 / /remember）落 memory_history 审计表。落层判据单点 decide_layer 纯函数（路径/构建命令/源码树 → project，否则 user，默认规则可争议改一个函数即可）。接入点在 crates/cli/src/promotion.rs，提醒挂 turn.rs optional_reminders 第四源（最低优先级）。

[hooks] 字段（§41 A 级 #2，生命周期钩子，默认空表零成本）：[[hooks]] 数组表逐条规则——event（九枚：turn_start/turn_end/tool_pre/tool_post/permission_denied/budget_stop/compact/session_start/session_end；未知名整条跳过。permission_denied 与 compact 留枚举不埋——策略与压缩在 runtime 循环内无 cli 可见点，需 AgentEvent 变体或策略装饰器，后续小批）、command（经平台 shell 执行，与 bash 工具同一 HEARTFLOW_SHELL 解析——runtime resolve_shell 导出复用，不重推第二份）、match（可选，tool 事件按工具名精确匹配）、timeout_ms（默认 5000，0 视为未设，超时杀子进程）。两层拼接合并（用户+项目都安装，不去重，两条同文规则=两次触发）。信任分层按来源固定（§44 P1 ironclaw 判据）：配置文件安装=installed，sink 只有 observe + tool_pre 的 deny（exit code 2 拒绝工具调用，stderr 截 500 字符作 tool_result 错误回给模型），规则不可自声明更高信任。事件 JSON 走 stdin（event/timestamp_ms/cwd/tool_name/tool_input/is_error/duration_ms/ok/stop/saved/input），payload 超 56KB 丢 tool_input 防管道满阻塞。fail-open 纪律：spawn 失败/超时/非 deny 非零退出一律 tracing warn 继续——hook 是顾问不是权威，权限策略输入永不包含 hooks（permissions.rs 不变量测试 + executor deny 接线测试双钉）。埋点点位：tool_pre/post 在 AgentToolExecutor::execute（全宿主生效，bus 在 build_runtime_with_mcp 构造、runtime 重建自动刷新）；turn_start/turn_end/budget_stop 在 run_turn_interactive_in 单一漏斗（REPL/TUI 同覆盖）；session_start/session_end 在 REPL 启动与 exit_with_resume_hint，与 journal 同埋点两消费者（journal 直写未重构，渐进）。空规则集零 spawn。实现面 crates/cli/src/hooks.rs。

[proxy] 字段：mode（direct、global、auto，默认 auto）、address（如 http://127.0.0.1:7890、socks5://…）、rules（Clash 风格 TYPE,VALUE,ACTION 行数组）、no_proxy（绕过列表）。解析归 crates/proxy 的 ProxyConfig::from_table，空表折叠为无意见。

代理生效链：[proxy] config.toml（项目层盖用户层，字段级）> HEARTFLOW_PROXY* env > HTTPS_PROXY→ALL_PROXY→HTTP_PROXY 加 NO_PROXY > Windows WinINET 注册表（crates/proxy/src/system.rs，仅 Windows）> direct。回环、RFC1918、link-local、IPv6 ULA 永不走代理。启动时做 1s TCP 探测，死代理降级 direct 并 tracing::warn。所有 reqwest 客户端构造点（api/retry.rs、tools/web.rs、tools/image.rs、mcp/http.rs）一律用 .no_proxy() 加 hfproxy::resolution() 闭包，禁止裸 Client::new()。

[mcp.servers.NAME] 字段：command、args、env、url、headers（值支持 ${VAR} 展开）、bearer_token_env、read_only。url 与 command 二选一，两者皆缺则跳过并告警。url 存在即走 Streamable-HTTP/SSE，见 crates/cli/src/config.rs:12-29 与 :55-110。

[theme] 字段：heading、accent、muted、success、error，可选 emphasis、strong、inline_code、link、quote、user_bg（§46 会话链用户消息块底色，浅色终端适配自动换浅雾）。用户层 ~/.heartflow/theme.toml 与项目层 .heartflow/theme.toml 逐项覆盖，加载器是 crates/cli/src/theme.rs 的 theme_file_paths。

[keymap] 把动作名映射到键串或键串数组。动作包括 submit、steer_submit、interrupt、escape、toggle_fold、scroll_up、scroll_down、guide、queue_panel、next_section、prev_section、new_section、help。steer_submit 默认 Ctrl+S，回合运行中把输入注入在飞回合（§11.2 Steer），空闲时等同 submit。queue_panel 默认 Ctrl+Q，待发队列编辑面板，支持选择、取出回炉、撤条、重排、改派 lane（§11.1 P-C）。空数组解绑，键回落编辑器。ctrl、alt、super 参与匹配，shift 忽略，字符大小写不敏感。同 theme 两层逐动作覆盖，见 crates/cli/src/keymap.rs。

[settings] 字段：scroll_step（u16，默认 3）、tool_inline_lines（usize，默认 3）、fold_thinking（bool，默认 true）、frame_budget_ms（u64，默认 80，仅启动时读取）。同 theme 两层逐项覆盖，见 crates/cli/src/settings.rs。

~/.heartflow/provider.toml（crates/provider/src/load.rs）是 provider 与模型目录，即已知宇宙的注册表，不是活动配置。它从不决定某回合打哪个端点，那由 config.toml 经 resolve_spec 与 materialize 选定。目录只服务 /model 状态行、补全下拉与 hf --provider NAME 的可选清单。

目录三层合并：编译进二进制的国内常用 OpenAI 兼容供应商种子（default_catalog，永不落盘）、用户可编辑覆盖层、heartflow 自记层（hf models 发现记 source=discovered，/model 切换记 source=user）。表结构是 [providers.KEY] 的 protocol、base_url、api_key_env，以及 [[providers.KEY.models]] 的 id、context_window、price_in、price_out、price_cache_read、price_cache_write、note、source、last_seen（缓存价可选，缺省回落 price_in 计全价）。坏字段跳过并告警，文件缺失或损坏降级回种子，绝不阻断启动。只有用户层与发现层被原子回写，即 temp 加 rename。

种子含 context_window，因为错窗会错触发 compact 且有 env/config 覆盖链兜底；种子不含价格，因为 price_in 与 price_out 只能由用户写入，端点随时改价，编译进二进制的陈旧价格会误导成本段。成对价格才显示成本，缺失即降级省略。这是有意分级，勿补全。

hf config export [SURFACE] 导出该面生效值为可编辑模板，永不落密钥。SURFACE 是 config（默认）、theme、keymap、settings、provider。provider 面导出合并后的目录，即种子加用户加发现，作为可编辑模板。

配置优先级：CLI 参数（--provider、--model）> -c/--config 显式文件 > 项目 .heartflow/config.toml > 用户 ~/.heartflow/config.toml > 内置 provider 表 > 环境变量。同名字段逐项覆盖。{NAME}_BASE_URL 基址重定向环境变量插在用户/项目 config 与内置 provider 表之间，显式 config base_url 胜出，env 胜出内置默认。

-c/--config 由 crates/cli/src/main.rs 在 run() 开头经 provider::set_config_override（OnceLock，首次写入即固定）录入绝对路径。crates/provider/src/config.rs 的 config_file_paths 把它拼在用户与项目两层之后作为最高层合并。它仅影响 config.toml 这一面，不影响 theme、keymap、settings、provider 四面。CLI 的 --provider 与 --model 仍优先于它。

ConfigWatcher 在 crates/cli/src/config.rs，每回合边界按 mtime 逐面探测 config、theme、keymap、settings、provider 五面并热重载。changed() 返回 ChangedSurfaces 逐面上报。config 重建 runtime，theme 换入进程级调色板，keymap 与 settings 就地重载，provider 重载模型目录（仅供 /model 展示与补全，绝不重建 runtime 或改活动传输）。改 theme 绝不触发 config 重载。

### 运行时可写路径

| 路径 | 角色 |
| --- | --- |
| ~/.heartflow/sessions/<id>.json | 权威会话快照，simd-json 序列化后 temp 加 rename 原子覆盖。除消息外携带会话级元数据（§26 P1）：cwd（保存时刷新，恢复不匹配时交互选原项目/当前目录，--run 走响亮警告）、provider_model（协议+脱敏凭据来源+模型）、tasks（todo 账本投影，逐条含请求分区号，恢复时回填账本）。手写字段损坏降级为 None，绝不阻断加载 |
| ~/.heartflow/sessions/<id>.jsonl | 只读追加段，header 记录其扩展的快照长度，坏段降级回快照 |
| ~/.heartflow/sessions/archive/<id>/NNNN.json 与 manifest.jsonl | 压缩前归档（§19 P0）：压缩丢弃的消息在快照保存前脱敏写入，只增不改，manifest 是回放索引。历史库镜像不保留被压掉的消息，这里是唯一留存处，也是 session_read(source=archive) 的读源。从会话树外恢复的快照，归档写在快照旁的 archive/ 下 |
| ~/.heartflow/heartflow.db | SQLite 镜像缓存：WAL、FTS5 trigram、user_version 迁移。append_messages 增量追加，转录缩短或原地改动时回退全量重写。JSON 恒为权威，库可删库重建 |
| ~/.heartflow/provider.toml | provider 与模型目录，非活动配置。用户可编辑覆盖层加 hf models 与 /model 自记层，原子 temp 加 rename 回写，种子编译进二进制不落盘。仅服务 /model 展示与补全，绝不选路传输，见 crates/provider/src/load.rs |
| ~/.heartflow/MEMORY.md、.heartflow/MEMORY.md | 跨会话长期记忆，user 与 project 两层公平夹紧后注入提示词 Memory 段 |
| ~/.agent/rules/*.md、.agent/rules/ | 规则全量注入，按名排序，上限 32 个，单个截断 32KB |
| ~/.agent/skills/*/SKILL.md、.agent/skills/ | 技能仅注入 name 与 description 元数据，上限 64 个，正文按需读取 |
| .heartflow/plans/ | /plan 规划期唯一可写目录。.heartflow/reflections/ 收尾复盘，可选沉淀为 .agent/skills/<slug>/SKILL.md |
| .heartflow/journal/YYYY-MM-DD.md | 工程日志（§41，[journal] enabled 默认关）：UTC 日结 markdown，回合摘要 bullet（含预算截停标记）与会话 start/exit 事件，best-effort 只增不改；默认不注入上下文（inject_today_head 才注入当日尾部）；是记忆晋升管线（§40）的信号源 |

## 上下文注入纪律

磁盘转录不等于注入视图。crates/runtime/src/conversation.rs 的 build_replay_messages 把超出 replay_verbatim_tail（默认 12）条的旧 tool_result 正文折成占位，落盘仍存全文。tool_use 与 tool_result 的配对与顺序不可破。/pin 标记的消息逐字存活于压缩之后。窗口压缩阈值取半窗，即大于 50%，采用 summarize-then-compact。

回合上下文是单一出口。REPL 与 TUI 两宿主都经 crates/cli/src/turn.rs 的 build_turn_context 组装回合投影——mission 提醒、mode 契约、todo 账本投影（Task ledger 段，压缩后模型靠它看任务状态）、可选提醒组、按请求命中的约束全文——禁止宿主各自拼接。工作区漂移由 runtime::workspace_context_inventory 在回合边界比对（AGENTS/rules/skills/memory/git，内容 hash），第一条建立基线不提示，其后每次漂移提示一次并刷新基线。可选提醒（§27 P3）：deferred 工具发现提醒（一次性）、recent work（恢复后一次）、工作区漂移（每次漂移一次）、记忆晋升候选（§40，[memory.promotion] enabled 才有）四者按优先级封顶 2 条/回合，沉默默认。

分级注入（§27 P1-P4，2026-12-01 落地）：超 8KB 且带 ## 标题的 AGENTS.md 注入改为章节索引（路径+行号区间+首句 gist）+ 显式 read_file 契约，正文由 build_turn_context 按当前请求关键词命中后注入全文（≤3 节、6KB/回合）；小文件与无标题大文件保持全文注入。MCP 工具超 24 个时 schema 不再逐请求下发，改由 search_tools 元工具按需物化（Codex tool_search 四步协议：schema 进 tool_result，tools 数组不重建）。hf capabilities 输出系统能力矩阵（system 保证 vs agent 判断）；权限不变量测试坐实 AGENTS.md 内容永远进不了权限判定输入。实测本仓注入 42,439 → 6,778 字节（-84%）。实现面 crates/runtime/src/context_budget.rs、capabilities.rs，crates/cli/src/tool_exec.rs、turn.rs。

## 代码约定

- unsafe_code = forbid。可失败路径禁用 unwrap 与 expect，用 Result 加 crate 内自定义错误（ApiError、StoreError、RuntimeError、ConfigError），不把 anyhow 风格泛型下沉到库。
- Mutex 取锁必须区分两种降级。污染后结果会变错的，用 unwrap_or_else(PoisonError::into_inner) 恢复，适用于凭据登记与剔除、会话 id 铸造与重绑、镜像写与重写标记、工具入参校验缓存、并发扫描收集器、MCP Mcp-Session-Id。SessionState 字段互相独立、无跨字段不变量，故恢复可证安全。收口点是 crates/cli/src/storage.rs::lock_state。
- 只有降级更安全的才保留显式 Err 分支并注明原因，即 redact_for_save 退回全量清洗、折叠渲染器输出全文。不要写 if let Ok(guard) = mutex.lock()，那会让锁污染静默丢弃工作。
- 工具入参在执行前用 jsonschema crate 做完整 JSON-Schema 校验，覆盖 draft 全能力。空、布尔、编译失败的 schema 一律放行，不误拦合法调用。转发 provider 前对 MCP schema 做规整：object 补 properties，array 补 items，单元素 type 联合折叠。
- 全链路 UTF-8：BOM 剥除，非 UTF-8 字节经 chardetng 嗅探加 encoding_rs 解码遗留码页，CJK 宽度对齐，工具输出 32K 截断。Windows 走 PowerShell，pwsh 优先，提交的命令须跨平台可移植。
- 日志走 tracing 加 HEARTFLOW_LOG 门控，一律 stderr，不污染渲染 stdout。
- 输出风格：纯文本精简，不用 emoji、分隔线、无谓注释，只注释关键逻辑。
- 传输层与事件流的缺口只有真服务器冒烟能暴露。历史缺陷包括 SSE message_stop 未转发、工具输入拼接损坏。改流式或工具往返必须跑端到端冒烟。

## 发布流程

三段式 plan(dry) → publish → windows-zip，零 Node。发布逻辑集中在 scripts/release.sh，CI 与本地共用同一事实源。

推送纪律是 2026-10-22 事故后的铁律。release.yml 挂在 on: push: branches: [main]，推 main 即自动 bump 版本、发 Release、回写 bucket manifest，不可撤回。未经用户当次明确指令禁止 git push，commit 一律本地。

本地预检必须先于 push，不得用 Actions 试错。依次运行 bash scripts/release.sh plan，以及 RELEASE_TAG=<tag> RELEASE_BUMP=<bump> RELEASE_DRY_RUN=1 bash scripts/release.sh publish。后一条是只读预演，需本地 git-cliff，tag 与 bump 取 plan 输出，脚本不自动继承。质量门本地全绿后才 push。

版本语义：feat: 触发 minor，fix: 触发 patch。! 或 BREAKING CHANGE: 也只进 minor，中间位允许 0..99，只有 99 需要进位时才升 major。release.sh 的 plan 统一改写，cliff.toml 仍先产 major 供识别。chore、docs、test、ci、style、build 不入正文且 plan job 秒级短路。提交 scope 用 crate 名，例如 feat(tools): ...。

发版代码门：区间内除 feat/fix/BREAKING 外，还必须命中 `crates/**`、`Cargo.toml`、`Cargo.lock`、`rust-toolchain.toml` 或 `.cargo/**`；纯 docs/scripts/bucket 改动即使写成 feat/fix 也不产 tag/Release。release.yml 的 push `paths` 只是同一组路径的预过滤，最终以 release.sh 的 `range_has_code_change` 为准。

crates.io 上裸名 api、runtime、mcp、tools、store、commands 已被占用，内部 crate 统一挂 heartflow- 前缀发布。[lib] name 与源码 use 保持不变，靠 [workspace.dependencies] 的 package = 重命名。认证走仓库 secret CRATES_IO_TOKEN。单 crate 失败自动重试，429 退避，already uploaded 幂等跳过。版本一次性，同版本不可重发。

续发场景：publish 中途失败时 tag 与 Release 已建，重跑整链会因 tag 之后无 feat/fix 判 released=false 而短路。改用 RELEASE_TAG=<tag> RELEASE_BUMP=<bump> bash scripts/release.sh publish。

机器人提交 chore(release): vX.Y.Z [skip ci] 自动同步 Cargo.toml、Cargo.lock、CHANGELOG，打 tag，建 Release。勿手工仿写。

发布正文分工：`release-notes.md` 用 `cliff.release.toml`，只留新功能/缺陷修复/性能优化/不兼容变更，保持短而新；`CHANGELOG.md` 用 `cliff.toml` 全量归档。`release-notes.md` 仍是 gitignored 的本地/CI 产物，不提交。

Windows amd64 便携 zip 随发布上传，内含置于包根的 hf.exe、.sha256 与 SHA256SUMS。SLSA provenance 不在 release assets 里。attest-build-provenance@v4（release.yml）把它存进仓库 attestations API，用 gh attestation verify <zip> -R <repo> 验证。2026-11-21 澄清：此前文档误写为随发布上传的资产。

bucket/heartflow.json 的 version、url、hash 由 windows-zip job 按 tag 确定性回写，CI 是唯一写入者，哈希取自本地构建产物。自托管 bucket 无自动更新机器人，故不配 autoupdate 块，仅留 checkver。

git-cliff 版本钉在 .github/actions/install-git-cliff/action.yml。模板引擎行为随版本变动，升级须显式改并先过本地 dry-run。所有 action 按 SHA 固定。

## 其他

动手前若觉得某处写法很脏，先查本节。本仓有几类刻意为之、别去修的写法，理由就地写在代码里：build.rs 扫盘找 rc.exe；panic-ok 标注的 7 处，见 panic 预算节；锁污染恢复与刻意保留显式 Err 的收口，见代码约定节；只重试 PermissionDenied 的原子写；taskkill /T 取代 Job Object。

本机构建与环境坑：构建脚本黑名单 reg.exe 与 wmic.exe，它们会挂起等输入；盘满报 LNK1108；os error 5 多为瞬时，重试即愈；同文件批量编辑会静默丢改动，要逐次写盘。原 hack.md 与 list.md 清单已删于 2fdf341，需要原文时查 git 历史。

.gitignore 忽略 target/、.heartflow/、archive/、.history/、.trae/，以及本地笔记 openmemory.md、ref.md、error.md。

文档源在 docs/src，mdBook 输出 docs/book/ 已忽略。scripts/gen-llms.sh 按 llms.txt v2 从 docs/src/SUMMARY.md 生成根目录 llms.txt 与 llms-full.txt，改文档后重跑。本机 PATH 的 bash 若非 GNU bash 会缺 mapfile，用 Git 的 bash。GitHub Pages 由 docs.yml 发布。

许可证 Apache-2.0，见 LICENSE。

# heartflow

[![license: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.95%2B-orange.svg)](https://www.rust-lang.org/)
[![docs](https://img.shields.io/badge/docs-mdBook-informational)](https://github.com/SantaChains/heartflow/tree/main/docs/src)
[![context7](https://img.shields.io/badge/Context7-enabled-blue)](https://context7.com/SantaChains/heartflow)
[![deepwiki](https://img.shields.io/badge/DeepWiki-ask-green)](https://deepwiki.com/SantaChains/heartflow)
[![zread](https://img.shields.io/badge/Zread-read-lightgrey)](https://zread.ai/SantaChains/heartflow)

Rust 实现的终端 AI agent。二进制命令 `hf`，在 REPL 中通过流式输出与模型协作，可执行 shell、读写文件、检索代码、挂载 MCP 工具，并以任务循环自迭代完成多步工作。

仓库：[github.com/SantaChains/heartflow](https://github.com/SantaChains/heartflow)

文档：[文档源 docs/src](https://github.com/SantaChains/heartflow/tree/main/docs/src) · [文档站](https://santachains.github.io/heartflow/) · [llms.txt](https://raw.githubusercontent.com/SantaChains/heartflow/main/llms.txt) · [llms-full.txt](https://raw.githubusercontent.com/SantaChains/heartflow/main/llms-full.txt) · [DeepWiki](https://deepwiki.com/SantaChains/heartflow) · [Context7](https://context7.com/SantaChains/heartflow) · [Zread](https://zread.ai/SantaChains/heartflow)。站点由 [.github/workflows/docs.yml](https://github.com/SantaChains/heartflow/blob/main/.github/workflows/docs.yml) 构建并发布到 [santachains.github.io/heartflow](https://santachains.github.io/heartflow/)（仓库 Pages 已配为 GitHub Actions 源，`/api` 挂 rustdoc）；细节见 [docs/src/ai-integration.md](https://github.com/SantaChains/heartflow/blob/main/docs/src/ai-integration.md)。

## 特性

- 真流式架构：SSE 增量经 mpsc 通道推送，思考与正文实时渲染，markdown 与代码高亮输出
- 三方言接入：Anthropic `/v1/messages`、OpenAI Chat Completions、OpenAI Responses（`/v1/responses`）；内置 DeepSeek，自定义 provider 通过 `[provider.NAME]` 的 `protocol` 选方言
- 原生工具：bash、read_file、write_file、edit_file、glob_search、grep_search、search_files（nucleo 模糊文件检索，fzf 的非交互正解）、search_documents（仅当外部 `rga` 在 PATH 上时下发，直读 zip/tar/docx/pdf/epub 内文本）、apply_patch（跨多文件事务式批量编辑，先全量校验再写入，任一 old_string 缺失/歧义则整批不落盘）、todo_write、ask_user、verify_graphics、web_fetch（SSRF 防护，仅 http/https，拒绝内网/回环/云元数据地址；HTML 抽取为保留标题/列表/代码/链接结构的 markdown，而非压成一行的文本墙）、web_search（免 key 的 DuckDuckGo 文本检索，返回排好序的标题/链接/摘要引用，供 agent 挑定后 web_fetch 展开）；write/edit/apply_patch 的输出用 `similar` 生成真正的行级带上下文 unified diff（非整文件 -旧/+新 转储）
- MCP 支持：JSON-RPC 2.0 双传输——本地 stdio 与远程 Streamable-HTTP/SSE（`[mcp.servers.NAME]` 给 `command` 走 stdio、给 `url` 走 HTTP，零新依赖复用已内置的 reqwest/tokio），`readOnlyHint` 标注或 `read_only` 配置声明只读工具，原生工具优先
- 任务循环：todo_write 登记计划，未完成任务自动续推，受最大续推次数约束。工具调度按读/写分类：连续的只读工具（read_file/grep/glob/search_files/search_documents/verify_graphics/web_fetch/web_search）并行批跑，写类与交互式工具（bash/write/edit/apply_patch/generate_image/todo_write/ask_user 及非只读 MCP）严格串行，保证写不会与并发读竞态、两个 ask_user 不抢终端
- Hermes 任务环：`/plan approve` 后逐任务执行，每个任务在新鲜上下文里跑（复用同一 runtime，仅重置会话消息、绝不重连 MCP），确定性 verify（无 judge，看工具错误与完成标记），失败按 重试→换策略→询问 升级，收尾落盘复盘
- 上下文工程：`>50%` 窗口预压缩——设 `config.toml` 的 `[provider] context_window` 或环境变量 `HEARTFLOW_AUTO_COMPACT_TOKENS`（= 模型上下文窗口 tokens，env 优先）后，回合内每次请求前若会话估算越过半窗即 summarize-then-compact（旧消息折成可续摘要、近若干条原样保留）；`/compact` 为手动强制压缩（忽略阈值立即压缩）。摘要按近期加权：越靠近存活窗口的轮次保留越多细节（每块 80→240 字预算）；`/pin` 把关键消息标记为永不压缩，逐字存活于每次压缩之后
- 会话持久化：每个对话一份权威 JSON 快照，原子（temp+rename）写入 `~/.heartflow/sessions/<id>.json`，每回合覆盖同一文件而非另存新档；resume/`/open` 沿用同一 `<id>` 原地续写，`/clear` 轮换到新 `<id>`。支持 compact；`/exit` 打印本段 resume 命令，`/open N|TOPIC` 在 REPL 内直接跳回历史会话（N 按编号，TOPIC 按开场消息主题匹配）；`/sessions [F]` 每行以开场消息主题打头、可按主题过滤
- 全文历史检索：每回合自动镜像进系统级 SQLite 库 `~/.heartflow/heartflow.db`（FTS5 trigram，中英文通吃，JSON 仍为权威存储），`hf search` 与 REPL `/search` 跨会话检索
- 自迭代记忆：`~/.heartflow/MEMORY.md`（或项目 `.heartflow/MEMORY.md`）作为跨会话的坑/决策/偏好记录，以极小 token（截断 4KB）注入系统提示词的 Memory 段；`/remember` 手动追加（去重），任务环遇硬坑（多次尝试失败被跳过）自动记录（非向量嵌入）
- Unix 管道组合：stdin 被管道时读入为上下文，`git diff | hf prompt "评审这次改动"`；`--quiet` 只输出答案、`--json` 输出结构化结果，方便脚本串联
- 外部 CLI 工具按需感知：系统提示词只广播主机上确已安装的非交互文本过滤器（jq/yq/gron/jc/rg/fd/tree/tokei/hyperfine/difft/xsv/gh），并约定首次使用前先 `<tool> --help` 学当前 flag 而非臆测；交互式/装饰性 TTY 工具（fzf、git-delta、less）归人类终端，不进 agent 提示（其能力已由原生 search_files 模糊检索与 apply_patch/真实 diff 覆盖）
- 配置热重载：REPL 每回合边界按 mtime 探测 config/theme/keymap/settings/provider 五面变更——config 自动重建 provider 并保留会话，theme/keymap/settings 就地生效，provider 重载模型目录供 /model 与补全（绝不动活动传输）（零依赖轮询，逐面上报，改 theme 不触发 config 重载）
- 模型目录与参数补全：`~/.heartflow/provider.toml` 是 provider/模型**目录**（已知宇宙的注册表，非活动配置——选路仍由 `config.toml` 决定），内置国内常用 OpenAI 兼容供应商种子（DeepSeek/Kimi/GLM/Qwen/…，2026-10 已刷新至 GLM-5.3/Kimi-K3.1/Qwen3.8/deepseek-flash 一代），`hf models` 自举发现与 `/model` 切换即时回写并热更；`/model NAME` 与 `/provider NAME [MODEL]` 切换成功还会把 `name`/`model` 注释保留式写回用户层 `config.toml` 的 `[provider]`（只动两键），跨启动生效；`/bootstrap` 的端点探测同样把发现清单回写目录（种子过时失效时的自动兜底），三协议（openai/openai-responses/anthropic）都有真实凭据+可达性预检——验证不过绝不切换；点名模型永不自动更改，智能选择（flash 档自动选）仅作用于未点名时；REPL 补全从命令名升级到参数值，`/model `/`/mode `/`/open ` 后敲空格弹出对齐表格下拉（模型附上下文窗口与来源）
- 自检自愈：`hf doctor [--fix]` 校验配置解析、目录可写、provider 与密钥，并对历史库跑 `PRAGMA integrity_check`（库体过大时自动降级 `quick_check`）；`--fix` 建缺失目录、坏配置备份移开
- 权限模型：read-only / workspace-write / full 三档，REPL 内 `/mode` 热切换（`auto` 归一为 full；`HEARTFLOW_PERMISSION_MODE` 另接受 `plan`，其硬门禁只允许写 `.heartflow/plans/*.md`），工具级覆盖；/plan 规划模式（硬门禁：仅可写 `.heartflow/plans/*.md`，其余写/bash 一律拒绝），审批后进入 Hermes 任务环逐任务新鲜上下文执行，收尾把复盘写入 `.heartflow/reflections/`（可选沉淀为 `.agent/skills`）；六档模式再含 `spec`（硬门禁只写 `.heartflow/specs/*.md`，先搜后设计，写毕三选确认）与 `loop`（full + mission 自动续跑：判据未满足即自动下一回合，blocked 三连停机，Ctrl+C 可中断）；read-only 与 plan/spec 两档自动放行标注为只读的 MCP 工具（`readOnlyHint`/`read_only`），让远程只读 MCP 在受限模式下亦可用
- 健壮性：connect/read 双超时、子进程 kill_on_drop、UTF-8 全链路（BOM 剥除、PowerShell 编码前缀，非 UTF-8 字节经 `chardetng` 嗅探 + `encoding_rs` 解码 GBK 等遗留码页、不再 lossy 碎字、CJK 宽度对齐）、工具输出 32K 截断、缓存目录剪枝；工具入参执行前用 `jsonschema` crate 做完整 JSON-Schema 校验（draft 全能力；空/布尔/无法编译的 schema 一律放行，绝不误拦合法调用），转发给 provider 前对（MCP）schema 做规整（object 补 `properties`、array 补 `items`、单元素 `type` 联合折叠），MCP 握手（initialize+tools/list）失败按 200/400ms 退避重试 3 次（幂等），工具调用本身不自动重试（非幂等危险）交由模型层决策

## 安装

Windows amd64 便携包与 crates.io 包随每次发布自动产出,五条安装通道:

**scoop(Windows,推荐,带自动更新)**

```powershell
scoop bucket add heartflow https://github.com/SantaChains/heartflow
scoop install heartflow
```

**mise(Windows,GitHub Release 后端)**

```powershell
mise use -g github:SantaChains/heartflow
```

mise 自动选中 `heartflow-<版本>-win-amd64.zip`,按 Release 校验和与构建溯源验证,命令名仍是 `hf`;锁版本用 `mise use -g github:SantaChains/heartflow@1.6.1`。其他平台暂无预编译包。

**cargo([crates.io](https://crates.io/crates/heartflow))**

```bash
cargo install heartflow
```

**cargo(直接从 Git,不经过 crates.io)**

```bash
cargo install --git https://github.com/SantaChains/heartflow --locked heartflow
```

**便携 zip 直下**:到 [Releases](https://github.com/SantaChains/heartflow/releases) 下载 `heartflow-<版本>-win-amd64.zip`(内含 `hf.exe`),解压后把目录加入 PATH。

## 构建

需要 Rust 1.95+。

```bash
# 克隆后在仓库根目录（含 Cargo.toml）执行
git clone https://github.com/SantaChains/heartflow.git
cd heartflow
cargo build --release
target/release/hf.exe --help   # Linux/macOS 为 target/release/hf
```

## 快速开始

```bash
# 方式一：环境变量（默认 anthropic 协议）
export ANTHROPIC_AUTH_TOKEN=sk-...

# 方式二：DeepSeek（OpenAI 方言，密钥走环境变量名）
export DEEPSEEK_API_KEY=sk-...
hf --provider deepseek
```

无参数启动即进入 REPL。输入基于 ratatui 内联视口（保留原生 scrollback、真实光标供 CJK/IME 候选）：Enter 发送，Shift/Alt+Enter 或 Ctrl+J 换行，输入 `/` 在下方弹出可选命令列表，命令后敲空格（如 `/model `）进一步弹出该命令的参数候选（模型/权限模式/会话序号）（↑/↓ 选择、高亮项按 Enter 或 Tab 补全、Esc 取消高亮；无高亮时 Enter 原样发送），空闲时 ↑/↓ 翻历史，Ctrl+C 取消当前回合（空闲行则仅清空），/exit 退出。命令列表需要高度随候选增减的内联视口，而 stock `Viewport::Inline` 高度构造时固定、一改即整屏 clear，故 `crates/cli/src/viewport_term.rs` 按 astrcodey/codex 的 resize-reflow 思路实现了动态高度行内视口终端（仅用 ratatui 公开 Backend/Buffer，零新依赖）；非 `/` 路径仍锁定 2 行，输入体验与既往逐像素一致。

> **进不去 REPL / 输出乱码？** 几乎都是终端环境问题而非程序故障。一是密钥只在别的 shell 会话里设过：在**当前**终端重新 `export`（Windows 用 `setx` 后要重启终端），再 `hf doctor` 复核 provider 与密钥是否解析成功。二是 Windows 控制台默认 GBK 代码页把 UTF-8 显示成乱码（库内字节始终正确）：执行 `chcp 65001` 或 `[Console]::OutputEncoding=[Text.Encoding]::UTF8`，并换用支持中文的等宽字体即可。

## CLI 用法

```text
hf [--provider NAME] [--model MODEL]              进入交互 REPL（等价 hf chat）
hf -c|--config FILE ...                           全局参数，任何子命令皆可附加：把 FILE 作为最高优先级配置层合并（位于项目/用户 config.toml 之上，--provider/--model 仍胜出）；TOML，路径以 .json 结尾则按 JSON 解析
hf [--provider NAME] [--model MODEL] prompt TEXT  单次提问，流式输出
hf -p TEXT                                        prompt 的短写法（等价 hf prompt TEXT，stdin 语义相同）
hf prompt -q|--quiet TEXT                         只打印答案（去掉进度/用量行，脚本友好）
hf prompt --json TEXT                             输出 {text, usage, session_id} 结构化 JSON
echo TEXT | hf prompt "指令"                       stdin 作为上下文与指令拼接（Unix 管道）
hf search QUERY [--limit N] [--json]              跨会话全文检索历史（非交互，可管道）
hf --resume[=SESSION.json] [--run /compact]       恢复会话（省略 PATH 进选择器），--run 恢复后立即执行 slash 命令
hf config export [SURFACE] [--output FILE]        导出某一面配置（不含密钥）；SURFACE=config（默认）|theme|keymap|settings|provider（provider 面导出合并后的模型目录）
hf config import FILE                             导入配置（自动备份 .bak）
hf doctor [--fix] [--ai]                          诊断环境（含历史库完整性）；--fix 应用安全修复，--ai 请内置模型给修复建议
hf init [--force]                                 在当前目录生成 AGENTS.md 指令骨架（已存在不动，--force 覆盖）
hf --provider NAME models [--balance]              provider 自举：列模型、报当前模型上下文窗口，发现的模型回写进 ~/.heartflow/provider.toml 目录；--balance 才查余额（省额度）
hf system-prompt [--cwd PATH] [--date YYYY-MM-DD] 打印系统提示词
hf -v | -V | --version                            打印版本号
```

`hf -p` 是 `hf prompt` 的短写法，参数与 stdin 语义完全一致。`hf prompt` 的 TEXT 省略时从 stdin 读提示词；退出码 0 成功、1 运行时或 provider 错误、2 用法错误。

## REPL 命令

```text
/help     帮助              /model [NAME] 显示真实协议/base_url 或切换模型
/provider NAME [MODEL] 显示或切换 provider（+可选模型；与 /model 切换都写回 config.toml，跨启动生效）  /models  从端点刷新当前 provider 的模型目录
/mode     [NAME] 显示或切换权限模式（read-only/workspace-write/full/plan/spec/loop）
/status   会话状态          /compact      手动强制压缩会话历史（忽略阈值）
/pin      切换末条消息的永不压缩标记（跨 /compact 逐字存活）
/checkpoints 列出 shadow-git 快照（写类工具执行前自动记录）  /restore N 恢复 tracked 文件到第 N 快照（可传 sha）
/focus    切换聚焦模式（隐藏 mascot 伴侣、收窄为最小 chrome）
/web on|off|local  web 工具面三态（local 保留 doc_search）  /effort LEVEL  reasoning 深度 none|low|medium|high|max
/save     立即持久化        /clear        开启新会话
/sessions [F] 列出已存会话（F 按开场消息主题过滤）   /open N|TOPIC  跳回第 N 个已存会话，或按开场消息主题匹配打开
/remember T 追加一条长期记忆到 ~/.heartflow/MEMORY.md（自动去重）
/mcp      列出 MCP 服务器与工具
/search Q 全文检索历史      /exit         退出（自动保存并打印 resume 命令，/quit 为别名）
/init     生成 AGENTS.md 骨架  /expand [ID]  展开上次折叠的工具输出
/guide T  零 token 组装“前情/现状/下一步”三段引导并直接作为下一回合发送（/guide draft 只打印、/guide queue 入队）
/queue [sub]  逐条队列：send [--lane] 排队 / lane 按泳道查看 / edit 改文本 / remove 撤回 / move 调序 / merge 整队合并 / pop / clear（递送一条一回合，失败按条重排）
/jobs [sub]  子代理工人：spawn [--write] 启动上下文隔离工人会话 / stop 协作停止 / log 看事件流（默认 read-only，结果作为下一回合注入）
/mission [sub]  耐久任务账本：create 开任务 / criterion 加完成判据 / approve 人工判据 / complete（全判据过验才放行）/ pause|resume / blocked / turn（反过早完成与反过早放弃由代码强制）
/schedule [sub]  定时任务：add interval|once 注册 / run-due 外部触发到期工作（无常驻 daemon，overlap=skip，--quiet 成功不唤醒监工）
!CMD  不经模型直接跑一条 shell 命令取输出（Windows 走 pwsh，危险命令先确认，输出同工具一样可折叠/展开）
/plan GOAL 规划先行（写仅门禁到 plans/）  /plan approve 逐任务新鲜上下文执行+收尾复盘  /plan end 退出规划
/spec GOAL 设计先行（写仅门禁到 specs/）  /spec approve 三选确认（立即执行/取消/添加修改）  /spec list 列已存 spec  /spec end 退出
/restart 以全新的配置与 MCP 装载重启进程（链式重启受深度上限约束）
```

每个提示与回合都输出 OSC 133 shell 集成标记（A 提示 / B+C 提交与输出 / D 完成），ghostty、tmux 3.4+、iTerm2 等终端可原生跳转上一条提示、接收回合完成通知。

## 管道与脚本

hf 遵循 Unix 过滤工具约定：当 stdin 被管道或重定向（非交互终端）时自动读入全文，与命令行指令拼接为一个提示词（`指令\n\n<stdin>`）；`--quiet` 只输出回答正文，`--json` 输出 `{text, usage, session_id}`，便于与 `jq`、`Select-String`、`git` 等串联。每回合自动镜像进 SQLite 历史库，`hf search` 因此可在管道里非交互地检索历史。

```bash
git diff HEAD | hf prompt --quiet "评审这次改动，只列风险点"
git diff HEAD | hf -p "评审这次改动，只列风险点"   # -p 是 prompt 的短写法，同一个过滤器
hf prompt --json "用三句话总结上面这段日志" | jq -r .text
hf search 中文笔记 --json | jq -r '.[].snippet'   # ≥ 3 码点走 FTS5 trigram，短词/中文回退转义 LIKE
```

## 会话历史库

对话以每会话一份 JSON 快照为权威存储写入 `~/.heartflow/sessions/<id>.json`（原子 temp+rename，一对话一文件）；同时 best-effort 镜像进系统级 SQLite 库 `~/.heartflow/heartflow.db`（镜像失败绝不阻断保存）。库采用 WAL、外键级联与 `user_version` 迁移，历史消息存于 `messages`、`messages_fts`（FTS5 trigram）供检索。中文、空格、Windows 全路径均按 UTF-8 正确处理。REPL 内 `/search <Q>` 与非交互 `hf search <Q>` 共用同一检索引擎；查询 ≥ 3 码点走 trigram 索引，更短的词回退到转义后的 `LIKE`。

镜像与会话文件共用同一个稳定 `<id>`（resume/`/open` 沿用、`/clear` 轮换），故一次对话在库中恒为一行、跨进程续写也归并到同一行，且随回合**增量追加**新消息（`append_messages` 仅写尾部），而非每回合重刷一份全量快照——把逐回合镜像从 O(会话长度) 降到 O(新增消息)。当回合使转录**缩短**（compact）或原地改动已镜像行（`/pin` 翻标志、任务环重置换种子）时自动回退全量重写；若发现镜像基数漂移（其他进程改写或库被重建），追加会在不动一行的前提下拒绝并即时回退全量。JSON 始终权威，被拒的追加从不丢失或重复历史，只是让位于已验证的重写。

因为库是从 JSON 派生的缓存，`hf doctor` 会对其跑一次结构体检（只读、非破坏）：默认用完整的 `PRAGMA integrity_check`（逐页/逐索引/含 FTS5 影子表），仅当库超 64 MiB 才降级为跳过索引交叉校验的 `quick_check` 以保持秒级响应。检出损坏时不会静默改数据，而是提示“JSON 转录仍为权威，删除 `heartflow.db` 即会在下次保存时重建检索索引”。

## 配置

优先级从高到低：CLI 参数（`--provider`/`--model`）> `-c`/`--config` 显式文件 > 项目 `.heartflow/config.toml` > 用户 `~/.heartflow/config.toml` > 内置 provider 表 > 环境变量。同名字段逐项覆盖，坏字段跳过并告警，单条配置不阻断启动。`-c`/`--config` 是一次性的最高文件层（不落盘、不影响其余面），适合临时切换 provider/密钥而不改动用户或项目配置。

REPL 运行期间编辑并保存 `config.toml` / `theme.toml` / `keymap.toml` / `settings.toml` / `provider.toml` 任一，下一回合边界会自动热重载（`config` 重建 provider 并保留当前会话与权限模式，`theme`/`keymap`/`settings` 就地生效，`provider` 重载模型目录供 `/model` 与补全、绝不动活动传输）。环境异常可用 `hf doctor` 诊断，`hf doctor --fix` 应用安全修复。

```toml
version = 1

[provider.deepseek]
protocol = "openai"          # anthropic | openai(兼容别名 openai-compatible/openai_compat) | openai-responses(别名 responses)
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"   # 只写变量名；也可用 api_key 内联明文(导出时永不写出)
auth_token_env = "DEEPSEEK_AUTH_TOKEN"  # 可选：Bearer token 来源变量
model = "deepseek-chat"
max_tokens = 4096              # 缺省 4096
reasoning_effort = "high"      # 思考等级：openai 协议直传，anthropic 协议映射为 extended thinking 预算
context_window = 65536         # 模型上下文窗口 tokens，驱动回合内 >50% 预压缩（等价于 HEARTFLOW_AUTO_COMPACT_TOKENS，后者优先）

[provider.my-proxy]
protocol = "anthropic"
base_url = "https://my-proxy.example.com"
api_key_env = "MY_PROXY_TOKEN"

[mcp.servers.filesystem]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]
env = { "NODE_OPTIONS" = "--max-old-space-size=512" }  # stdio 子进程环境变量

[mcp.servers.remote-search]            # 远程/网络型 MCP：给 url 即走 Streamable-HTTP/SSE（无需 command）
url = "https://mcp.example.com/stream" # 与 command 二选一；两者都缺则跳过并告警
headers = { "X-Tenant" = "acme" }      # 额外请求头；值支持 ${ENV_VAR} 展开
bearer_token_env = "SEARCH_MCP_TOKEN"  # 从此环境变量读 Bearer token（为空则不发）
read_only = true                       # 声明该 server 工具均只读：read-only/plan 模式下也放行
```

### provider/模型目录（provider.toml）

`~/.heartflow/provider.toml` 是 provider 与模型的**目录**（已知宇宙的注册表），**不是活动配置**：它从不决定某回合打哪个端点——那始终由 `config.toml`（或 `--provider`/环境变量）选定，目录只服务 `/model` 状态行与参数补全、`/model` 切换后的模型留档。三层合并（后者按 id 覆盖前者）：编译进二进制的国内常用 OpenAI 兼容供应商种子（DeepSeek、Moonshot/Kimi、智谱 GLM、阿里 Qwen、MiniMax、百川、千帆、硅基流动、火山方舟、零一 Yi、阶跃 StepFun 及 OpenAI，随版本更新、永不落盘）+ 用户手写覆盖层 + heartflow 自记层（`hf models` 发现记 `source="discovered"`、`/model` 切换记 `source="user"`，原子 temp+rename 回写）。坏字段跳过并告警、缺失或损坏降级回种子，改后于回合边界热重载；参数不确定的模型留空 `context_window` 而非臆造。`hf config export provider` 导出合并后的完整目录作为可编辑模板。

```toml
[providers.deepseek]
protocol = "openai"                 # 参考信息；活动协议仍由 config.toml 决定
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"    # 只写变量名，供发现与提示

[[providers.deepseek.models]]
id = "deepseek-v4-flash"
context_window = 1000000            # 可选；不确定就删掉这行
price_in = 0.28                     # 可选；USD 每 1M tokens（输入）
price_out = 1.10                    # 可选；USD 每 1M tokens（输出）
source = "user"                     # seed | user | discovered（seed 不落盘）
```

模型配置了成对的 `price_in`/`price_out` 时，回合末的 usage 行会追加成本估算（`ctx ▮▮▯▯ 38% 52K/138K · in/out/cache · $0.013 req / $0.21 session`）：上下文占用按最后一次请求的实际计费输入（含缓存三项）对窗口取比例；`req` 是最近一次 API 请求的成本（工具循环一回合发多个请求），`session` 是累计口径；成本按全价口径（缓存折扣因厂商而异，不做臆测）。缺 `context_window` 则无进度条只显绝对值，缺价格则整段省略——配置缺失永远降级而不是显示陈旧数字。

### 终端配色（theme.toml）

配色以单一主题源为基准（内置色板取自黑泽明电影的实物取色，一角色一色相、暖冷协调，流式渲染与输入框共用同一色族），可按语义角色覆盖。文件位于 `~/.heartflow/theme.toml`（用户）与 `.heartflow/theme.toml`（项目，逐项胜出），与 `config.toml` 同优先级链。每个值取 `#RRGGBB`，坏值跳过并告警、绝不阻断启动；缺省沿用内置色板。改后于下一回合边界热重载生效（进程级缓存，中途换入无需重启）。`hf config export theme` 导出当前生效的完整色板作为可编辑模板。

```toml
[theme]
heading = "#e4613c"      # Markdown 标题（朱漆）
accent = "#5588ee"       # 提示符 / 活动 spinner / 补全高亮（群青）
muted = "#e8b44a"        # 次要文本（增量、空闲提示，金箔）
success = "#8fbf6a"      # 完成（苔）
error = "#e14b63"        # 失败（绯）
# 其余可选：emphasis / strong / inline_code / link / quote
```

### 键位（keymap.toml）

全屏 shell 的按键绑定以语义动作（而非物理键）为中心，可在磁盘上重映射。文件位于 `~/.heartflow/keymap.toml`（用户）与 `.heartflow/keymap.toml`（项目，逐动作胜出）。每个动作映射到一个键串（`"ctrl+c"`）或键串数组；空数组 `[]` 解绑该动作（按键回落到输入编辑器）。修饰键 `ctrl`/`alt`/`super` 参与匹配，`shift` 被忽略（大写字母是否带 shift 因终端而异，故字符大小写不敏感）；未知动作或非法键串跳过并告警，绝不阻断启动。改后于下一回合边界热重载生效。`hf config export keymap` 导出当前生效绑定作为模板。

```toml
[keymap]
submit = "enter"                # 提交输入（回合运行中则排队）
interrupt = "ctrl+c"            # 取消运行中的回合（双击）/ 空闲时退出
escape = "esc"                  # 关闭浮层 / 空闲时退出
toggle_fold = "tab"             # 折叠/展开最近一条过程项（思考或工具输出）
scroll_up = "pageup"            # 向上滚动转录
scroll_down = "pagedown"        # 向下滚动转录
guide = "ctrl+g"                # 打开引导浮层，预览零 token 的下一步任务草稿并发送（回合运行中则排队）
next_section = "ctrl+pagedown"  # 切换到下一个会话分区（标签页）；回合运行中不可切换
prev_section = "ctrl+pageup"    # 切换到上一个会话分区（标签页）
new_section = "ctrl+t"          # 新建一个独立会话分区（自带运行时、会话文件与队列）
help = "f1"                     # 打开/关闭按键参考浮层（列出每个动作的当前绑定键与说明，只读，回合运行中亦可查阅）
```

### Shell 行为（settings.toml）

若干此前为编译期常量的 shell 行为旋钮，可免重编调校。文件位于 `~/.heartflow/settings.toml`（用户）与 `.heartflow/settings.toml`（项目，逐项胜出）。每个字段可选，缺省复现内置行为；类型错或越界的值跳过并告警，绝不阻断启动。改后于下一回合边界热重载生效（`frame_budget_ms` 例外，仅启动时读取）。`hf config export settings` 导出当前生效值作为模板。

```toml
[settings]
scroll_step = 3          # 每次 PageUp/PageDown 滚动的行数
tool_inline_lines = 3    # 工具输出行数 ≤ 此值时默认展开，否则折叠为单行标记（0 = 全部折叠）
fold_thinking = true     # 流式思考是否默认折叠（过程而非产出，故默认折叠）
frame_budget_ms = 80     # 重绘节流窗口（毫秒）；启动时读取，会话中改动下次运行生效
```

### 终端伴侣（mascot）

REPL 内置一个纯几何、零素材、零第三方动画库的小机器形象（`crates/cli/src/mascot.rs`），呼应 agent 状态：启动横幅用 **braille 点阵**（每格 2×4 子像素，与 ratatui `Canvas`/`Marker::Braille` 同源编码）绘出会呼吸/浮动的圆脸 blob，随节律眨眼；右侧以同一 half-block 管线绘制项目标识「Hiraeth」（3×5 像素字体 @2× 光栅化，I 用窄形单列茎，纯点阵数据零字体依赖，整幅横幅 77 列内不折行）；空闲输入框右端有一枚单行眼睛伴侣（终端过窄时自动隐藏，从不挤占输入）；工具运行的状态行用扫描表情替代通用 spinner。渲染借鉴 TermAVG 的「像素缓冲 → 终端格点编码」分层，动画由一个临界阻尼弹簧积分器驱动（与所参考的 JS 实现同一类数学），仅在时钟或状态变化时重算，配合 ratatui diff 使静帧开销近零。造型全为自绘几何/点阵，不含任何外部素材/商标，配色沿用上面的主题。半块真彩合成（更高分辨率）作为 ratatui 全屏重构（P4）的升级路径预留。完整的 `idle/thinking/busy/done/error` 状态机与多行彩色投影是就绪的公共 API，随 ratatui 状态栏（P4-c.3）接入后全量点亮。

## Agent 资产

仓库指令文件以 `AGENTS.md`（含 `AGENTS.local.md`、逐级向上到仓库根）为主注入系统提示词；仅当同目录没有 `AGENTS.md` 时才回退读取旧名 `CLAUDE.md`（排他回退，避免双注入）；`hf init` / REPL `/init` 生成中性的 `AGENTS.md` 骨架。规则与技能分用户层与项目层，项目同名覆盖用户。

```text
AGENTS.md / CLAUDE.md    仓库指令（项目上下文，逐级向上聚合）
~/.agent/rules/*.md      全量注入（按名排序，上限 32 个，单个截断 32KB）
~/.agent/skills/*/SKILL.md  仅注入 name/description 元数据，正文按需读取
.agent/...               项目层同构
```

## 环境变量

完整清单（31 项）见文档站《环境变量》页 `docs/src/env-vars.md`。下表只列最常用的入口：

| 变量                                                          | 作用                                                                                                                                                                                                       |
|---------------------------------------------------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| ANTHROPIC_AUTH_TOKEN / ANTHROPIC_API_KEY / ANTHROPIC_BASE_URL | 环境型 provider 的密钥与基址                                                                                                                                                                               |
| DEEPSEEK_API_KEY                                              | 内置 deepseek provider 密钥                                                                                                                                                                                |
| HEARTFLOW_LOG                                                 | 日志级别门，默认 warn，输出至 stderr                                                                                                                                                                       |
| HEARTFLOW_PERMISSION_MODE                                     | 六值：read-only / workspace-write（交互式默认）/ full（非交互默认）/ plan / spec / loop；auto = full。REPL 内 /mode 热切换；完整列表与语义见《环境变量》页                                                        |
| HEARTFLOW_SHELL                                               | 覆盖 bash 工具的 shell 程序                                                                                                                                                                                |
| HEARTFLOW_PROXY / HEARTFLOW_PROXY_MODE / HEARTFLOW_NO_PROXY   | 传输代理：代理地址（如 http://127.0.0.1:7890）/ 模式（direct、global、auto）/ 绕过列表；未设时回退到系统代理（Windows 注册表）或直连，详见《配置说明》传输代理一节 |
| HEARTFLOW_AUTO_COMPACT_TOKENS                                 | 模型上下文窗口 tokens；设后即启用回合内 `>50%` 预压缩（越过半窗 summarize-then-compact），未设则回退到 `config.toml` 的 `[provider] context_window`，两者皆无则关闭。用 `hf --provider NAME models` 查窗口 |
| HEARTFLOW_REPLAY_VERBATIM_TAIL                                | 恢复回放时逐字保留的近期 tool_result 条数（默认 12）                                                                                                                                                       |
| HEARTFLOW_IMAGE_API_KEY / _BASE_URL / _MODEL / _SIZE          | 配置后启用并参数化 generate_image（OpenAI 兼容图像端点）                                                                                                                                                   |
| HEARTFLOW_COOKIE_JAR                                          | 指定文件即开启 web_fetch 的会话 cookie 复用                                                                                                                                                                |
| HEARTFLOW_CONFIG_HOME                                         | 覆盖用户配置根（默认 ~/.heartflow）的 config.toml 查找位置                                                                                                                                                 |
| HEARTFLOW_RESTART_DEPTH                                       | /restart 链式重启深度守卫，内部使用，勿手工设置                                                                                                                                                            |

## Workspace 结构

```text
crates/
├── proxy     传输代理解析：env / 系统注册表 / [proxy] 规则链、回环 bypass、死代理探测降级
├── api       传输层：Anthropic / OpenAI Chat / OpenAI Responses 客户端、SSE 解析、重试
├── runtime   会话循环：流消费、工具调度、compact、系统提示词、权限、doc_search
├── tools     原生工具实现与注册
├── mcp       MCP 客户端（stdio 与 Streamable-HTTP/SSE JSON-RPC 2.0）
├── commands  请求/响应数据结构
├── store     系统级 SQLite 历史库：FTS5 全文检索、用量聚合、事务写入、best-effort 镜像
├── provider  provider 配置解析与协议桥接（阻塞 api 客户端 → 异步 TurnStream）
└── cli       hf 入口：REPL、配置、渲染、输入编辑
```

## 未来路线图

以下方向已明确规划但**尚未实现**，仅作路线记录：

- **Browser use / computer use**：驱动浏览器与 Windows 桌面操作（点击、输入、截屏、表单填充）的原生工具。
- **长期记忆**：基于向量/embedding 检索的跨会话持久记忆，区别于当前的 FTS5 全文检索。
- **DeepSeek 服务端原生联网搜索**：Responses 方言已可用（`protocol = "openai-responses"`），尚未接的是 DeepSeek 服务端内置的 web search。
- **`hf logs` 子命令**：当前日志仅按 `HEARTFLOW_LOG` 走 stderr、不落盘；要支持一条命令直出历史日志需先引入文件 sink（`tracing-appender`）+ 存储目录 + 轮转策略，属新增子系统而非命令面修复，暂缓。
- **全局开关 `--no-confirm` / `--color`**：非交互危险命令的确认策略已在 `--help` 的 INTERACTION CONTRACT 文档化（默认沿用 `HEARTFLOW_PERMISSION_MODE`）；显式的 `--no-confirm`（拒绝而非放行）与 `--color=auto|always|never` 会改变安全/渲染语义，按需再评估。

## 质量门

日常迭代按效率优先：提交前保证下列四条绿。pedantic 级风格 clippy 仅作提示不阻断（一次性 strict 清扫已完成），但 `clippy::all` 正确性 lint 仍为阻断门。

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo build --release
cargo clippy --workspace --all-targets -- -D warnings -A clippy::pedantic   # 阻断正确性；pedantic 仅提示
```

## 致谢与第三方代码

本项目的部分工具脚本与设计取舍参考了 **[jcode](https://github.com/1jehuang/jcode)**（MIT License，Copyright (c) 2025 Jeremy Huang）。

具体来源：

- **`scripts/check_panic_budget.py`** —— 衍生自 jcode 的同名脚本：三模式棘轮骨架（`--list` / `--update` / 门禁比对）、以及「按花括号计数跳过内联 `#[cfg(test)]` 模块」的剔除手法，均沿袭自 jcode。本项目在其上扩展了 **`justified` 第三类**与 **`panic-ok: <理由>` 标注机制**，使「刻意的合理 panic」与「待消除的真债」可区分（判据与可达性审计见 `best.dev.md`）。
- 若干架构取舍（预算棘轮、命令风险分级、压缩两档阈值、隔离影子环境等）的比对与评估记录见 `best.dev.md`，其中引用的 jcode 源码均已标注 `文件:行号`。

jcode 的 MIT 许可全文随本仓库记录于 [NOTICE](NOTICE)；上游原文见 [1jehuang/jcode/LICENSE](https://github.com/1jehuang/jcode/blob/master/LICENSE)。

本项目自身以 Apache License 2.0 开源——两者不冲突：Apache-2.0 覆盖本项目代码，MIT 覆盖上述衍生部分。

## License

本项目以 [Apache License 2.0](LICENSE) 开源。
